use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::{LiveReplay, LiveTransport, Plan, TurnLease};
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedCasOutcome, HostedExecution, HostedLookup, HostedLookupKey, HostedObservation,
    HostedOwner, HostedRecord, HostedState, load_hosted_execution_pg, retire_pg,
};
use crate::services::agy_acp::{
    self,
    plan::{Driver, ExecutionPlan, RecordedStdio},
    relay::{
        launch::{PromptFailure, RecordedObserver, RecordedRequest, RelayLaunch, prompt_recorded},
        output::RecordedPrompt,
    },
};
use crate::services::cluster::intake_router_hook::owner_record::output::Origin;
use crate::services::herdr_launch::{
    self, HerdrLaunch, HerdrLaunchCommand, HerdrLaunchEndpoint, HerdrLaunchHost, HerdrLaunchOutcome,
};
use crate::services::provider::ProviderKind;
use crate::services::provider_cli::ProviderExecutionContext;
use crate::services::stream_json_cli::ProviderTurnRequest;
use crate::services::tui_o::{ownership::OwnershipGate, writer::DeliveryLease};
use crate::services::turn_host::{self, TurnHost};

pub struct Placement {
    execution: ExecutionPlan,
    launch: Arc<RelayLaunch>,
    host: Arc<dyn HerdrLaunchHost>,
    selector: Option<String>,
    reattach: bool,
}

impl Placement {
    pub fn nonce(&self) -> Uuid {
        self.launch.plan().execution_nonce
    }
}

fn lookup(owner: &HostedOwner, kind: SessionIdentityKind) -> HostedLookupKey<'_> {
    HostedLookupKey::Canonical {
        provider: &owner.provider,
        identity: CanonicalSessionIdentity {
            kind,
            discord_token_hash: &owner.discord_token_hash,
            channel_id: &owner.channel_id,
        },
    }
}

enum Resident {
    Same,
    Ended,
    Unknown,
}

fn resident(execution: &HostedExecution) -> Resident {
    use crate::services::session_host::{
        HostKind, HostRecover, HostRecovery, SocketHerdrReader, agy_process_ended, host_for,
    };
    if SocketHerdrReader::of(execution).is_some_and(|reader| {
        host_for(HostKind::Herdr).recover(HostRecover::herdr(execution, &reader))
            == HostRecovery::SameExecution
    }) {
        Resident::Same
    } else if agy_process_ended(execution) {
        Resident::Ended
    } else {
        Resident::Unknown
    }
}

pub async fn prepare_recorded(
    root: &Path,
    pool: &PgPool,
    (channel, logical_channel): (u64, u64),
    (session_key, token_hash): (&str, &str),
    request: &ProviderTurnRequest,
    context: ProviderExecutionContext,
) -> Result<(Placement, TurnHost), String> {
    let provider = ProviderKind::Antigravity;
    if request.provider != provider {
        return Err("agy recorded placement has another provider".into());
    }
    let owner = turn_host::expected_owner(&provider, channel, Some(session_key))
        .filter(|owner| {
            owner.discord_token_hash == token_hash && Path::new(&owner.runtime_root) == root
        })
        .ok_or("agy recorded owner is unavailable")?;
    let endpoint = turn_host::recorded_endpoint(channel, logical_channel)
        .ok_or("agy recorded endpoint is not local")?;
    let host = crate::services::claude::herdr_turn::boot_launch_host()
        .ok_or("agy recorded launch host is unavailable")?;
    let identity = SessionIdentityKind::DiscordChannel;
    let (current, execution_nonce, source, selector) =
        existing(root, pool, channel, &owner, &endpoint, resident).await?;
    let check = host.clone();
    let target = endpoint.clone();
    let witness = tokio::task::spawn_blocking(move || check.current_witness(&target))
        .await
        .map_err(problem)??;
    let place = RecordedStdio {
        logical_channel,
        endpoint,
        owner,
        identity,
        execution_nonce,
        witness,
    };
    let enabled = agy_acp::ENABLED.load(std::sync::atomic::Ordering::Relaxed);
    let execution =
        ExecutionPlan::select(enabled, request.provider == provider, Some(place.clone()));
    if execution.recorded.is_none() {
        return Err("agy recorded execution is not enabled".into());
    }
    let approved = turn_host::for_planned_turn(
        Some(pool),
        &execution,
        &provider,
        channel,
        Some(session_key),
    )
    .await;
    if !matches!(&approved, TurnHost::Herdr(plan) if plan.row.as_ref() == Some(&current)) {
        return Err("agy recorded placement changed before approval".into());
    }
    let reattach = source.is_some();
    let root = root.join("ar");
    let request = request.clone();
    let launch = tokio::task::spawn_blocking(move || {
        let provider = crate::services::platform::with_provider_execution_context(context, || {
            agy_acp::installed(&request, channel)
        })?;
        if let Some(source) = source {
            return RelayLaunch::reopen(&root, place, &source, &provider).map_err(problem);
        }
        let entry = std::env::current_exe().map_err(problem)?;
        let config_id = place.endpoint.config_key.clone();
        RelayLaunch::prepare(&root, place, &provider, config_id, &entry).map_err(problem)
    })
    .await
    .map_err(problem)??;
    Ok((
        Placement {
            execution,
            launch: Arc::new(launch),
            host,
            selector,
            reattach,
        },
        approved,
    ))
}

async fn existing(
    root: &Path,
    pool: &PgPool,
    channel: u64,
    owner: &HostedOwner,
    endpoint: &HerdrLaunchEndpoint,
    probe: fn(&HostedExecution) -> Resident,
) -> Result<(HostedObservation, Uuid, Option<String>, Option<String>), String> {
    let identity = SessionIdentityKind::DiscordChannel;
    let HostedLookup::Found(mut current) =
        load_hosted_execution_pg(pool, lookup(owner, identity)).await
    else {
        return Err("agy canonical recorded session unavailable".into());
    };
    let mut execution_nonce = Uuid::new_v4();
    let mut source = None;
    let mut selector = None;
    let mut retired = false;
    if let HostedRecord::Known(record) = &current.record {
        if record.owner != *owner || record.state == HostedState::Pending {
            return Err("agy recorded execution still holds its channel".into());
        }
        if record.source_ref.initial_source.is_some() {
            selector = current
                .provider_session_ids(pool)
                .await?
                .and_then(|row| row.raw_provider_session_id);
        }
        if record.state == HostedState::Bound {
            let exact = record.location.as_ref().is_some_and(|at| {
                at.execution_node == endpoint.execution_node
                    && at.endpoint_config_key == endpoint.config_key
                    && at.socket_addr == endpoint.socket_addr
                    && at.named_session == endpoint.herdr_session
            });
            let nonce = Uuid::parse_str(&record.execution_nonce).map_err(problem)?;
            if !exact || !super::recovery::can_reattach(root, channel, nonce, selector.is_none()) {
                return Err("agy recorded execution is still unsettled".into());
            }
            let expected = record.clone();
            match tokio::task::spawn_blocking(move || probe(&expected))
                .await
                .map_err(problem)?
            {
                Resident::Same => {
                    execution_nonce = nonce;
                    source = Some(
                        record
                            .source_ref
                            .initial_source
                            .clone()
                            .ok_or("agy relay source is missing")?,
                    );
                }
                Resident::Ended => {
                    if retire_pg(pool, &current, owner, &record.execution_nonce)
                        .await
                        .map_err(problem)?
                        != HostedCasOutcome::Written
                    {
                        return Err("agy ended execution changed before retirement".into());
                    }
                    crate::services::tui_prompt_dedupe::withhold_herdr_execution(
                        &owner.logical_key,
                        Some(&record.execution_nonce),
                    );
                    retired = true;
                }
                Resident::Unknown => {
                    return Err("agy recorded server or process is unverified".into());
                }
            }
        }
    } else if !matches!(current.record, HostedRecord::Legacy) {
        return Err("agy recorded session is unreadable".into());
    }
    if retired {
        let HostedLookup::Found(fresh) =
            load_hosted_execution_pg(pool, lookup(owner, identity)).await
        else {
            return Err("agy retired execution disappeared before approval".into());
        };
        if !matches!((&current.record, &fresh.record),
            (HostedRecord::Known(previous), HostedRecord::Known(record))
            if record.owner == *owner && record.state == HostedState::Retired
                && record.execution_nonce == previous.execution_nonce)
        {
            return Err("agy retired execution changed before approval".into());
        }
        current = fresh;
    }
    if selector
        .as_deref()
        .is_some_and(|selector| !agy_acp::session_files::is_native_session_id(selector))
    {
        return Err("agy recorded resume selector is invalid".into());
    }

    Ok((current, execution_nonce, source, selector))
}

pub struct ApprovedTurn<'a> {
    pub placement: Placement,
    pub request: &'a ProviderTurnRequest,
    pub pool: &'a PgPool,
    pub root: &'a Path,
    pub gate: &'a OwnershipGate,
    pub epoch: NonZeroU64,
    pub lease: TurnLease,
    pub origin: Option<&'a Origin>,
}

#[derive(Debug)]
pub enum ProduceFailure {
    Unreserved(String),
    Held(String),
}

pub async fn produce_recorded(
    turn: ApprovedTurn<'_>,
    port: &impl LiveTransport,
    delivery: &impl DeliveryLease,
) -> Result<Plan, ProduceFailure> {
    let plan = turn.placement.launch.plan();
    if turn.placement.execution.driver != Driver::Acp
        || turn.placement.execution.recorded.as_ref() != Some(plan)
        || plan.owner.channel_id != turn.lease.key.destination.to_string()
    {
        return Err(ProduceFailure::Unreserved(
            "agy recorded execution was not approved".into(),
        ));
    }
    let mut live = LiveReplay::reserve_recorded(
        turn.root,
        turn.gate,
        turn.epoch.get(),
        turn.lease,
        plan.execution_nonce,
        turn.origin,
    )
    .map_err(|error| ProduceFailure::Held(problem(error)))?;
    let channel = turn.lease.key.destination.get();
    let mut handed_off = false;
    match launch_and_prompt(turn, port, delivery, &mut live, &mut handed_off).await {
        Ok(plan) => Ok(plan),
        Err(error) if !handed_off => {
            tracing::warn!(channel, %error, "agy recorded prompt failed before send");
            live.seal_unsent()
                .map_err(|error| ProduceFailure::Held(problem(error)))
        }
        Err(error) => Err(ProduceFailure::Held(error)),
    }
}

async fn launch_and_prompt(
    turn: ApprovedTurn<'_>,
    port: &impl LiveTransport,
    delivery: &impl DeliveryLease,
    live: &mut LiveReplay<'_>,
    handed_off: &mut bool,
) -> Result<Plan, String> {
    if crate::services::provider::cancel_requested(turn.request.cancel.as_deref()) {
        return Err("agy recorded turn cancelled before launch".into());
    }
    let plan = turn.placement.launch.plan();
    let owner = &plan.owner;
    if !turn.placement.reattach {
        let relay = &turn.placement.launch;
        let create = herdr_launch::launch_herdr_session_as(
            turn.pool,
            HerdrLaunch {
                endpoint: Some(plan.endpoint.clone()),
                owner: owner.clone(),
                channel_id: Some(turn.lease.key.destination.get()),
                expected_native_session_id: None,
                resume: false,
                resume_start: None,
                provider_root: None,
                takeover_ended: noop_end,
            },
            (plan.identity, Some(relay.clone())),
            |_| {
                Ok(HerdrLaunchCommand {
                    cwd: relay.cwd().to_owned(),
                    command: relay.command().to_owned(),
                })
            },
            turn.placement.host,
        );
        let outcome = super::guarded(turn.gate, turn.epoch.get(), create, || Ok(()))
            .await
            .map_err(problem)?
            .map_err(problem)?;
        if !matches!(outcome, HerdrLaunchOutcome::Launched { execution_nonce, evidence: Ok(()), .. }
            if execution_nonce == plan.nonce())
        {
            return Err("agy launch is not bound to its approved execution".into());
        }
    }
    let HostedLookup::Found(row) =
        load_hosted_execution_pg(turn.pool, lookup(owner, plan.identity)).await
    else {
        return Err("agy recorded execution binding disappeared".into());
    };
    let raw = row
        .provider_session_ids(turn.pool)
        .await?
        .ok_or("agy selector row changed")?
        .raw_provider_session_id;
    let HostedRecord::Known(record) = row.record else {
        return Err("agy recorded execution binding unreadable".into());
    };
    if record.state != HostedState::Bound
        || record.owner != *owner
        || record.execution_nonce != plan.nonce()
    {
        return Err("agy recorded execution binding changed".into());
    }
    let mut observer = Writer {
        live,
        port,
        delivery,
        pool: turn.pool,
        record,
        raw,
        turn_nonce: turn.lease.key.nonce,
        cancel: turn.request.cancel.clone(),
        started: Utc::now(),
        plan: None,
    };
    let request = turn.request;
    let recorded = RecordedRequest {
        key: turn.lease.key,
        prompt: &request.prompt,
        system: request.system_prompt.as_deref(),
        model: request.model.as_deref(),
        resume: turn.placement.selector.as_deref(),
        cancel: request.cancel.as_deref(),
        budget: request.timeout,
    };
    prompt_recorded(
        &turn.placement.launch,
        recorded,
        (turn.gate, turn.epoch.get()),
        &mut observer,
    )
    .await
    .map_err(|error| match error {
        PromptFailure::Unsent(error) => error,
        PromptFailure::Held(error) => {
            *handed_off = true;
            error
        }
    })?;
    *handed_off = true;
    observer
        .plan
        .ok_or_else(|| "agy output awaits a terminal seal".into())
}

fn problem(error: impl std::fmt::Debug) -> String {
    format!("agy recorded custody held: {error:?}")
}

fn noop_end(_: u64, _: &str, _: &str) {}

struct Writer<'a, 'b, P, L> {
    live: &'a mut LiveReplay<'b>,
    port: &'a P,
    delivery: &'a L,
    pool: &'a PgPool,
    record: HostedExecution,
    raw: Option<String>,
    turn_nonce: Uuid,
    cancel: Option<Arc<crate::services::provider::CancelToken>>,
    started: DateTime<Utc>,
    plan: Option<Plan>,
}

impl<P: LiveTransport, L: DeliveryLease> RecordedObserver for Writer<'_, '_, P, L> {
    fn steering_enabled(&self) -> bool {
        true
    }

    fn steering_cancel(&self) -> Option<Arc<crate::services::provider::CancelToken>> {
        self.cancel.clone()
    }

    async fn bind(&mut self, session: &str) -> Result<(), String> {
        let owner = &self.record.owner;
        let saved = sqlx::query(
            "UPDATE sessions SET raw_provider_session_id=$1, status='turn_active',
                    active_turn_nonce=$7, last_heartbeat=NOW()
               WHERE provider='antigravity' AND identity_kind='discord_channel'
                 AND discord_token_hash=$2 AND channel_id=$3 AND instance_id=$4
                 AND hosted_execution=$5 AND (raw_provider_session_id IS NOT DISTINCT FROM $6 OR raw_provider_session_id=$1)
                 AND active_dispatch_id IS NULL
                 AND (active_turn_nonce IS NULL OR active_turn_nonce=$7 OR status IN ('idle','disconnected'))",
        )
        .bind(session).bind(&owner.discord_token_hash).bind(&owner.channel_id).bind(&owner.owner_node)
        .bind(sqlx::types::Json(&self.record)).bind(&self.raw).bind(self.turn_nonce.to_string()).execute(self.pool).await.map_err(problem)?;
        if saved.rows_affected() != 1 {
            return Err("agy recorded selector no longer belongs to the launch".into());
        }
        Ok(())
    }

    async fn observed(&mut self, prompt: &RecordedPrompt) -> Result<(), String> {
        if self.plan.is_some() {
            return Ok(());
        }
        for activity in prompt.output.render_activity() {
            self.live.queue(activity).map_err(problem)?;
        }
        let drained = self.live.drain_all(self.port, self.delivery).await;
        if let Err(error) = &drained {
            tracing::warn!(?error, "agy activity remains in custody");
        }
        if prompt.terminal.is_some() {
            let (key, execution) = prompt.ownership();
            let members = crate::services::agy_acp::steering::members(self.pool, key, execution)
                .await
                .map_err(problem)?;
            let plan = self
                .live
                .seal(prompt, Some((self.started, Utc::now())), &members)
                .map_err(problem)?;
            if !matches!(drained, Ok(super::Progress::Complete)) {
                return Err(problem(drained));
            }
            self.plan = Some(plan);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "pending_tests.rs"]
mod pending_tests;

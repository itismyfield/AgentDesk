use std::{cell::Cell, future::Future, num::NonZeroU64, path::PathBuf, sync::Arc, time::Duration};

use super::{
    CancelToken, ChannelId, InflightTurnState, MessageId, ProviderKind, SharedData, TurnKind,
    serenity,
};
use crate::services::cluster::intake_router_hook::owner_record::output::{self, Origin, Scope};
use crate::services::discord::inflight;
use crate::services::discord::outbound::o_writer_io::{
    ChannelLeases, GatewayPort, agy::AgyProjection,
};
use crate::services::discord::replay_policy::permit::EffectTarget;
use crate::services::discord::router::intake_dispatch::replay_admission::ReplayStart;
use crate::services::provider_cli::ProviderExecutionContext;
use crate::services::stream_json_cli::{ConfiguredToolPolicy, ProviderTurnRequest};
use crate::services::tui_o::writer::host::agy_host::AgyShadowHost;
use crate::services::tui_o::{
    cutover,
    ownership::{self, OwnershipGate},
    store::{agy_delivery::TurnKey, agy_spool::AgyTarget},
    writer::agy_delivery::{
        ApprovedTurn, Placement, TurnLease, finish_recorded, idle_scan_complete, prepare_recorded,
        produce_recorded,
    },
};
use crate::services::turn_host::{TurnHost, recorded_endpoint};

struct AdmissionInput {
    turn: (ChannelId, MessageId),
    source: (Option<MessageId>, TurnKind, bool),
}

tokio::task_local! {
    static INTAKE_ADMISSION: Cell<Option<AdmissionInput>>;
}

pub(super) async fn scope_admission<T>(turn: impl Future<Output = T>) -> T {
    INTAKE_ADMISSION.scope(Cell::new(None), turn).await
}

pub(super) fn capture_admission(
    turn: (ChannelId, MessageId),
    source: (Option<MessageId>, TurnKind, bool),
) {
    INTAKE_ADMISSION.with(|slot| slot.set(Some(AdmissionInput { turn, source })));
}

pub(super) fn allows_provider_unsupported(
    shared: &SharedData,
    provider: &ProviderKind,
    destination: ChannelId,
    owner: Option<&super::super::OwnerTurn>,
) -> bool {
    let input = INTAKE_ADMISSION.try_with(Cell::take).ok().flatten();
    owner.is_none()
        && input.is_some_and(|input| {
            input.turn.0 == destination
                && candidate(shared, provider, input.turn, input.source).is_some()
        })
}

pub(super) struct Candidate {
    root: PathBuf,
    gate: Arc<OwnershipGate>,
    epoch: NonZeroU64,
    destination: ChannelId,
    message: MessageId,
    target: AgyTarget,
}

pub(super) fn candidate(
    shared: &SharedData,
    provider: &ProviderKind,
    (destination, message): (ChannelId, MessageId),
    (source, kind, human): (Option<MessageId>, TurnKind, bool),
) -> Option<Candidate> {
    if *provider != ProviderKind::Antigravity
        || shared.provider != *provider
        || !crate::services::agy_acp::ENABLED.load(std::sync::atomic::Ordering::Relaxed)
        || source != Some(message)
        || !human
        || kind != TurnKind::Foreground
        || !crate::services::tui_input::input_key::is_discord_key(message.get())
        || crate::services::imsg_reply::agy_input::claimed().is_some()
        || shared.pg_pool.is_none()
        || !shared
            .restart
            .reconcile_done
            .load(std::sync::atomic::Ordering::Acquire)
    {
        return None;
    }
    recorded_endpoint(destination.get())?;
    let target = cutover::boot_snapshot()?.agy_target(destination.get())?;
    let root = crate::config::runtime_root()?;
    if !idle_scan_complete(&root) {
        return None;
    }
    let gate = ownership::gate(provider.as_str());
    let epoch = NonZeroU64::new(gate.current().epoch()?)?;
    Some(Candidate {
        root,
        gate,
        epoch,
        destination,
        message,
        target,
    })
}

pub(super) struct Input<'a> {
    pub(super) prompt: &'a str,
    pub(super) system: &'a str,
    pub(super) model: Option<&'a str>,
    pub(super) cwd: &'a str,
    pub(super) allowed_tools: &'a [String],
    pub(super) cancel: &'a Arc<CancelToken>,
    pub(super) context: &'a ProviderExecutionContext,
}

pub(super) struct Handoff {
    candidate: Candidate,
    placement: Placement,
    request: ProviderTurnRequest,
    lease: TurnLease,
    port: GatewayPort,
    origin: Option<Origin>,
}

impl Candidate {
    pub(super) async fn prepare(
        self,
        http: &Arc<serenity::Http>,
        shared: &Arc<SharedData>,
        state: &InflightTurnState,
        input: Input<'_>,
        start: &ReplayStart,
        ordinary: bool,
    ) -> Result<(Handoff, TurnHost), String> {
        let provider = ProviderKind::Antigravity;
        let channel = self.destination.get();
        if !ordinary
            || state.channel_id != channel
            || state.user_msg_id != self.message.get()
            || state.provider_kind() != Some(provider.clone())
            || state.logical_channel_id != Some(self.target.logical_channel())
            || self.gate.current().epoch() != Some(self.epoch.get())
            || state.turn_nonce.as_deref() != input.cancel.turn_nonce()
            || start.receipt_id().is_some()
            || crate::services::provider::cancel_requested(Some(input.cancel.as_ref()))
        {
            return Err("agy recorded handoff is no longer the original Discord turn".into());
        }
        let root = self.root.clone();
        let gate = self.gate.clone();
        let target = self.target;
        let handoff = tokio::task::spawn_blocking(move || {
            let settled =
                inflight::load_inflight_state_read_only_result(&ProviderKind::Antigravity, channel)
                    .is_ok_and(|state| state.is_none());
            AgyShadowHost::start(root, target, gate)?
                .map(|host| host.adopt(&Default::default(), settled))
                .transpose()
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
        if !handoff.is_some_and(|(permit, _)| permit.is_some()) {
            return Err("agy previous output still has custody".into());
        }
        let nonce = input
            .cancel
            .turn_nonce()
            .and_then(|nonce| uuid::Uuid::parse_str(nonce).ok())
            .filter(|nonce| !nonce.is_nil())
            .ok_or("agy prompt nonce is missing")?;
        let key = TurnKey {
            destination: self.destination.into(),
            id: NonZeroU64::new(state.user_msg_id).ok_or("agy original id is missing")?,
            nonce,
        };
        let pool = shared
            .pg_pool
            .as_ref()
            .ok_or("agy recorded PG is unavailable")?;
        let context = input.context.clone();
        let launch_context = context.clone();
        let (prompt, system, model, cwd, tools, cancel) = (
            input.prompt.to_owned(),
            (!input.system.is_empty()).then(|| input.system.to_owned()),
            input.model.map(str::to_owned),
            input.cwd.to_owned(),
            ConfiguredToolPolicy::from_legacy_allowed_tools(input.allowed_tools),
            input.cancel.clone(),
        );
        let request = tokio::task::spawn_blocking(move || {
            crate::services::platform::with_provider_execution_context(context, || {
                ProviderTurnRequest::for_discord_turn(
                    ProviderKind::Antigravity,
                    prompt,
                    system,
                    tools,
                    model,
                    cwd.into(),
                    None,
                    false,
                    Duration::from_secs(300),
                    Some(cancel),
                    Some(channel),
                )
            })
        })
        .await
        .map_err(|error| error.to_string())??;
        let scope = Scope {
            pool: pool.clone(),
            provider: provider.as_str().to_owned(),
        };
        let origin = output::source_origin(
            Some(pool),
            provider.as_str(),
            &channel.to_string(),
            &key.id.to_string(),
            state.intake_outbox_id(),
        )
        .await?;
        let artifact = origin.as_ref().map(|origin| origin.seal(""));
        drop(
            output::acquire(Some(&scope), &channel.to_string(), "", artifact.as_ref())
                .await
                .map_err(|error| error.to_string())?,
        );
        let bot = tokio::time::timeout(Duration::from_secs(5), http.get_current_user())
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        let port = GatewayPort::new(http.clone(), bot.id.get()).with_owner_scope(scope);
        let session = state
            .session_key
            .as_deref()
            .ok_or("agy recorded session key is unavailable")?;
        let (placement, host) = prepare_recorded(
            &self.root,
            pool,
            channel,
            (session, &shared.token_hash),
            &request,
            launch_context,
        )
        .await?;
        Ok((
            Handoff {
                candidate: self,
                placement,
                request,
                lease: TurnLease {
                    key,
                    revision: NonZeroU64::MIN,
                },
                port,
                origin,
            },
            host,
        ))
    }
}

impl Handoff {
    pub(super) fn stamp(&self, state: &mut InflightTurnState) {
        state.agy_recorded_output = true;
        state.hosted_execution_nonce = Some(self.placement.nonce().simple().to_string());
    }

    pub(super) async fn run(
        self,
        shared: Arc<SharedData>,
        start: ReplayStart,
    ) -> Result<(), String> {
        let channel = self.candidate.destination.get();
        let provider = ProviderKind::Antigravity;
        let cancel = self
            .request
            .cancel
            .as_deref()
            .ok_or("agy turn actor missing")?;
        let target = EffectTarget::ProviderStart {
            provider: provider.as_str().into(),
            channel: channel.to_string(),
        };
        start
            .spend(&target, &self.request.prompt, cancel)
            .map_err(|error| format!("{error:?}"))?;
        let leases = ChannelLeases::from_shared(shared.clone());
        let projection = AgyProjection(shared.clone());
        let pool = shared.pg_pool.as_ref().ok_or("agy recorded pool missing")?;
        let epoch = self.candidate.epoch;
        let root = &self.candidate.root;
        let gate = &self.candidate.gate;
        let plan = produce_recorded(
            ApprovedTurn {
                placement: self.placement,
                request: &self.request,
                root,
                pool,
                gate,
                epoch,
                lease: self.lease,
                origin: self.origin.as_ref(),
            },
            &self.port,
            &leases,
        )
        .await?;
        finish_recorded(
            root,
            gate,
            epoch.get(),
            &plan,
            &self.port,
            &leases,
            &projection,
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
        Ok(())
    }
}

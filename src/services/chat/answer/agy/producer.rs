use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::live::{LiveReplay, LiveTransport};
use super::plan::Plan;
use super::replay::{Entry, EntryPlace, Error, Progress, Projection, guarded};
use super::translate::Translations;
#[cfg(unix)]
use crate::config::session_hosts::ChannelEndpoint;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::conversation_folder_pg;
#[cfg(unix)]
use crate::db::dispatched_sessions::hosted_execution::HostedLocation;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedCasOutcome, HostedExecution, HostedLookup, HostedLookupKey, HostedObservation,
    HostedOwner, HostedRecord, HostedState, bind_pg, load_hosted_execution_pg,
};
use crate::domain::provider::ProviderKind;
use crate::domain::provider_error::FailureCause;
use crate::services::agy_acp::ProviderTurnRequest;
#[cfg(unix)]
use crate::services::agy_acp::plan::RelayCore;
pub use crate::services::agy_acp::relay::launch::PromptFailure as ProduceFailure;
use crate::services::agy_acp::{
    self, Settings,
    dialect::Dialect,
    plan::{Driver, ExecutionPlan, RecordedStdio},
    relay::{
        launch::{
            RecordedObserver, RecordedRequest, RelayLaunch, Screen, ScreenHost, last_model_options,
            prompt_on,
        },
        output::{RecordedPrompt, TurnOutput},
    },
    session_files::{Folder, homes},
};
use crate::services::chat::runtime_store::usage_footer;
use crate::services::cluster::intake_router_hook::owner_record::output::Origin;
#[cfg(unix)]
use crate::services::hosted_launch::{
    HostedLaunchCommand, HostedLaunchOutcome, HostedLaunchRequest,
};
use crate::services::hosted_launch::{direct, relay_spec, retire::Scope, unplaced};
use crate::services::session_host::{
    HostLiveness, HostMutation, HostStatusObservation,
    model::InterruptOutcome,
    registry,
    surface_policy::current_mode,
    terminal_choice::{Mode, registration, switch_mode, switch_resume},
    thread_host::{RecordedSeat, recorded_seat},
    thread_launch::placed_elsewhere,
};
#[cfg(unix)]
use crate::services::session_host::{
    hosted_turn_launch::Place, terminal_switch::forget_conversation,
};
use crate::services::tui_o::store::agy_delivery::{Journal, TranscriptSource, TurnKey, TurnLease};
use crate::services::tui_o::{ownership::OwnershipGate, writer::DeliveryLease};
use adk_engine::services::session_selector_validity::agy_profile;
use adk_runtime::services::provider_auth_profile::{DEFAULT_PROFILE_ID, ProviderAuthOverlay};
use adk_runtime::services::provider_cli::ProviderExecutionContext;

use crate::services::turn_host::{self, TurnHost};
use crate::services::turn_summary_line::quota::Quota;

pub struct Placement {
    pub(super) execution: ExecutionPlan,
    pub(super) launch: Arc<RelayLaunch>,
    pub(super) selector: Option<String>,
    pub(super) reattach: bool,
    pub(super) folder: Option<Folder>,
    pub(super) numbers: bool,
    pub(super) numbered: bool,
}

impl Placement {
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(launch: Arc<RelayLaunch>) -> Self {
        Self {
            execution: ExecutionPlan::select(true, true, Some(launch.plan().clone())),
            launch,
            selector: None,
            reattach: false,
            folder: None,
            numbers: false,
            numbered: false,
        }
    }

    pub fn resumes(&self) -> bool {
        self.selector.is_some() && !self.numbered
    }

    pub fn numbers(&self) -> bool {
        self.numbers
    }

    pub fn number(&mut self) -> Result<(), String> {
        self.numbered = self.launch.screen() && self.selector.is_some();
        let kept = self.numbered.then_some(());
        kept.ok_or_else(|| "agy conversation number was not kept".into())
    }

    pub fn nonce(&self) -> Uuid {
        self.launch.plan().execution_nonce
    }
}

pub(super) fn lookup(owner: &HostedOwner, kind: SessionIdentityKind) -> HostedLookupKey<'_> {
    HostedLookupKey::Canonical {
        provider: &owner.provider,
        identity: CanonicalSessionIdentity {
            kind,
            discord_token_hash: &owner.discord_token_hash,
            channel_id: &owner.channel_id,
        },
    }
}

pub fn recorded_conversation(record: &HostedExecution) -> Option<(String, String)> {
    relay_spec(record)?.conversation()
}

fn writer_active(record: &HostedExecution) -> Result<bool, String> {
    relay_spec(record)
        .ok_or("agy relay source is missing")?
        .writer_active()
        .map_err(problem)
}

pub(in crate::services::chat) fn resident_ready(
    provider: &ProviderKind,
    channel: u64,
    record: &HostedExecution,
) -> bool {
    record.state == HostedState::Bound
        && record.is_recorded()
        && Dialect::named(provider.as_str()).is_some_and(Dialect::streams)
        && current_mode(provider, channel, false) == Ok(Mode::Stream)
        && !crate::services::session_host::execution_closing(&record.execution_nonce)
        && writer_active(record) == Ok(true)
        && Uuid::parse_str(&record.execution_nonce).is_ok_and(|id| {
            super::recovery::idle_clear(Path::new(&record.owner.runtime_root), channel, id)
        })
}

pub fn can_reattach(
    root: &Path,
    channel: u64,
    execution: Uuid,
    setup_only: bool,
    record: &HostedExecution,
) -> bool {
    super::recovery::execution_complete(root, channel, execution, setup_only, || {
        !record.is_recorded()
            || relay_spec(record).is_some_and(|spec| spec.unadmitted_before_prompt())
    })
}

async fn home_of(pool: &PgPool, conversation: &str) -> Result<Option<Folder>, String> {
    let saved = conversation_folder_pg(pool, conversation).await;
    if let Some(folder) = saved.map_err(problem)? {
        return Ok(Folder::named(&folder));
    }
    let homes = agy_profile().map(|profile| homes(&profile, conversation));
    Ok(homes.unwrap_or_default().pop())
}

pub async fn keeps_own_conversation(pool: &PgPool, conversation: &str) -> bool {
    home_of(pool, conversation).await != Ok(Some(Folder::Shared))
}

struct Choice {
    selector: Option<String>,
    folder: Folder,
    screen: bool,
}

impl Choice {
    fn numbers(&self) -> bool {
        self.screen && self.selector.is_none()
    }

    fn opens(&self) -> bool {
        self.screen && !self.numbers()
    }

    fn fits(&self, record: &HostedExecution, settings: &Settings) -> bool {
        if record.is_recorded() {
            let folder = relay_spec(record).and_then(|spec| spec.folder());
            return !self.screen && folder.is_none_or(|folder| folder == self.folder);
        }
        let kept = record.launch.as_ref();
        let same = kept.is_some_and(|at| (&at.model, &at.effort) == (&settings.0, &settings.1));
        self.opens() && same
    }

    async fn settings(
        &self,
        at: (PathBuf, u64),
        asked: Settings,
        specified: bool,
    ) -> Result<Settings, String> {
        if !self.opens() || asked == Settings::default() {
            return Ok(Settings::default());
        }
        let read = tokio::task::spawn_blocking(move || {
            last_model_options(&at.0, Some(at.1))
                .or_else(|| last_model_options(&at.0, None))
                .map(|models| models.screen(asked.0.as_deref(), asked.1.as_deref()))
                .or_else(|| specified.then_some(asked))
        });
        Ok(read.await.map_err(problem)?.unwrap_or_default())
    }
}

async fn chosen(
    pool: &PgPool,
    channel: u64,
    record: Option<&HostedExecution>,
    selector: Option<String>,
) -> Result<Choice, String> {
    let provider = &ProviderKind::Antigravity;
    if let Some(intent) = registration(channel) {
        let id = intent.native_session;
        let profile = agy_profile().ok_or("agy profile unavailable")?;
        let folders = homes(&profile, &id);
        let [folder] = folders.as_slice() else {
            return Err("agy conversation folder unavailable".into());
        };
        let path = agy_acp::session_files::transcript_path(&profile, &id);
        if !intent
            .original
            .is_some_and(|at| at.path.is_file() && Some(at.path) == path)
        {
            return Err("agy bound conversation unavailable".into());
        }
        let screen = current_mode(provider, channel, false)? == Mode::Tui;
        if screen && *folder != Folder::Shared {
            return Err("agy screen cannot resume this conversation".into());
        }
        return Ok(Choice {
            selector: Some(id),
            folder: *folder,
            screen,
        });
    }
    let home = match &selector {
        Some(id) => home_of(pool, id).await?,
        None => None,
    };
    let selector = selector.filter(|_| home.is_some() || record.is_some_and(|r| r.is_recorded()));
    let shared = home == Some(Folder::Shared);
    let old = selector.is_some() && !shared;
    let screen = cfg!(unix) && current_mode(provider, channel, old) == Ok(Mode::Tui);
    Ok(Choice {
        selector: selector.filter(|_| shared || !screen),
        folder: match screen || shared {
            true => Folder::Shared,
            false => Folder::Own,
        },
        screen,
    })
}

pub(super) async fn screen_at_rest(record: &HostedExecution) -> bool {
    let expected = record.clone();
    let rests = move || {
        let core = registry::CoreExecution::of(&expected)?;
        let seen = core.host().observe_status(core.session());
        let quiet = matches!(seen, HostStatusObservation::Reported(now) if now.rests());
        Some(quiet || core.gone())
    };
    record.state == HostedState::Retired
        || matches!(tokio::task::spawn_blocking(rests).await, Ok(Some(true)))
}

async fn leave_screen(
    pool: &PgPool,
    current: &HostedObservation,
    record: &HostedExecution,
) -> Result<HostedObservation, ProduceFailure> {
    let expected = record.clone();
    let closed = tokio::task::spawn_blocking(move || {
        let core = registry::CoreExecution::of(&expected)?;
        core.end_scoped(true).ok()
    });
    if closed.await.map_err(problem)?.is_none() {
        return Err("activity_not_quiet".into());
    }
    Ok(retire(pool, current, record, Scope::Ended).await?)
}

pub async fn stop_screen(
    pool: &PgPool,
    token_hash: &str,
    channel: u64,
    execution: Uuid,
) -> Option<bool> {
    let key = HostedLookupKey::Canonical {
        provider: ProviderKind::Antigravity.as_str(),
        identity: CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: token_hash,
            channel_id: &channel.to_string(),
        },
    };
    let HostedLookup::Found(row) = load_hosted_execution_pg(pool, key).await else {
        return None;
    };
    let HostedRecord::Known(record) = row.record else {
        return None;
    };
    if record.is_recorded() || record.execution_nonce != execution.simple().to_string() {
        return None;
    }
    let stop = move || registry::CoreExecution::of(&record)?.interrupt().ok();
    let stopped = tokio::task::spawn_blocking(stop).await;
    Some(matches!(
        stopped,
        Ok(Some(InterruptOutcome::Stopped | InterruptOutcome::Exited))
    ))
}

pub(super) type PendingAdmission<'a> = (unplaced::BorrowedLease<'a>, (&'a Arc<OwnershipGate>, u64));

pub(super) async fn available(
    pool: &PgPool,
    owner: &HostedOwner,
    seat: Option<&RecordedSeat>,
    (transition, (gate, epoch)): PendingAdmission<'_>,
    expected: Option<&HostedExecution>,
) -> Result<HostedObservation, String> {
    let resolve = async {
        let HostedLookup::Found(current) =
            load_hosted_execution_pg(pool, lookup(owner, SessionIdentityKind::DiscordChannel))
                .await
        else {
            return Err("agy canonical recorded session unavailable".into());
        };
        let HostedRecord::Known(record) = &current.record else {
            return Ok(current);
        };
        if expected.is_some_and(|expected| *expected != **record) {
            return Err("agy boot execution changed".into());
        }
        if record.owner != *owner || !transition.covers(owner) {
            return Err("agy recorded execution still holds its channel".into());
        }
        let moved =
            expected.is_some() && placed_elsewhere(record, seat.and_then(RecordedSeat::core));
        if !moved && record.state != HostedState::Pending {
            return Ok(current);
        }
        if record.external().is_some() || unplaced::launch_in_flight(&record.execution_nonce) {
            return Err("agy recorded launch is unverified".into());
        }
        if moved {
            if registry::prove(&current)
                .await
                .is_ok_and(|proof| proof.ended)
            {
                return retire(pool, &current, record, Scope::Missing).await;
            }
            return Ok(current);
        }
        let seat = seat.ok_or("agy Pending endpoint is not local")?;
        let nonce = &record.execution_nonce;
        let quiet = if record.location.is_none() {
            let context = crate::services::tui_prompt_dedupe::binding_context::execution_context(
                &owner.provider,
                nonce,
            )?;
            unplaced::quiet_since(nonce, context.created_at.into(), unplaced::quiet())
        } else {
            Ok(())
        };
        let state = match seat {
            _ if record.direct => direct::settle(pool, record, quiet).await?,
            #[cfg(unix)]
            RecordedSeat::Core(endpoint) => {
                settle_in_core(pool, record, endpoint, (gate, epoch), quiet).await?
            }
            _ => return Err("agy pending launch belongs to a session host".into()),
        };
        if state == HostedState::Pending {
            return bind_settled(pool, record).await;
        }
        settled_row(pool, record, state).await
    };
    guarded(gate, epoch, resolve, || Ok(()))
        .await
        .map_err(problem)?
}

#[cfg(unix)]
async fn settle_in_core(
    pool: &PgPool,
    record: &HostedExecution,
    endpoint: &ChannelEndpoint,
    (gate, epoch): (&Arc<OwnershipGate>, u64),
    quiet: Result<(), String>,
) -> Result<HostedState, String> {
    let (db, pending, endpoint, gate) =
        (pool.clone(), record.clone(), endpoint.clone(), gate.clone());
    tokio::task::spawn_blocking(move || {
        let channel = pending.owner.channel_id.parse().map_err(problem)?;
        let kind = endpoint.host;
        let endpoint = turn_host::launch_endpoint(endpoint);
        let place = Place::recorded(
            &db,
            (channel, &pending.owner),
            (kind, &endpoint),
            None,
            (&gate, epoch),
        )?;
        place.settle_pending(&pending, quiet)
    })
    .await
    .map_err(problem)?
}

async fn bind_settled(
    pool: &PgPool,
    record: &HostedExecution,
) -> Result<HostedObservation, String> {
    let identity = (&record.owner, SessionIdentityKind::DiscordChannel);
    bind_placed(pool, identity, &record.execution_nonce, |now| {
        now.expected.is_some() && now.source_ref == record.source_ref
    })
    .await?;
    settled_row(pool, record, HostedState::Bound).await
}

pub(super) type BootHost = unplaced::OwnedLease;

pub(super) async fn recover_execution(
    pool: &PgPool,
    record: HostedExecution,
    (gate, epoch): (&Arc<OwnershipGate>, u64),
    transition: BootHost,
) -> Result<HostedState, String> {
    let channel = record
        .owner
        .channel_id
        .parse()
        .map_err(|_| "agy recorded destination is invalid")?;
    let target = crate::services::tui_o::cutover::boot_snapshot()
        .and_then(|boot| boot.relay_target(channel))
        .ok_or("agy recorded destination is not authorized")?;
    let seat = match record.direct {
        true => Some(RecordedSeat::Direct),
        false => recorded_seat(channel, target.logical_channel(), &record.owner.provider),
    };
    let resolved = available(
        pool,
        &record.owner,
        seat.as_ref(),
        (&transition, (gate, epoch)),
        Some(&record),
    )
    .await?;
    match resolved.record {
        HostedRecord::Known(next)
            if next.execution_nonce == record.execution_nonce && next.owner == record.owner =>
        {
            Ok(next.state)
        }
        _ => Err("agy boot execution changed".into()),
    }
}

async fn bind_placed(
    pool: &PgPool,
    (owner, identity): (&HostedOwner, SessionIdentityKind),
    nonce: &str,
    placed: impl Fn(&HostedExecution) -> bool,
) -> Result<(), String> {
    let HostedLookup::Found(row) = load_hosted_execution_pg(pool, lookup(owner, identity)).await
    else {
        return Err("agy recorded execution binding disappeared".into());
    };
    if !matches!(&row.record, HostedRecord::Known(record) if placed(record))
        || bind_pg(pool, &row, owner, nonce).await.map_err(problem)? != HostedCasOutcome::Written
    {
        return Err("agy recorded execution binding changed".into());
    }
    Ok(())
}

async fn retire(
    pool: &PgPool,
    current: &HostedObservation,
    record: &HostedExecution,
    scope: Scope,
) -> Result<HostedObservation, String> {
    retire_recorded(pool, current, record, scope).await?;
    settled_row(pool, record, HostedState::Retired).await
}

pub async fn retire_recorded(
    pool: &PgPool,
    current: &HostedObservation,
    record: &HostedExecution,
    scope: Scope,
) -> Result<(), String> {
    if record.is_recorded() && !agy_acp::close_relay(record).await.map_err(problem)? {
        return Err("recorded execution left its tools running".into());
    }
    if record.direct {
        let exit = std::time::Duration::from_secs(6);
        let _ = tokio::time::timeout(exit, registry::wait_ended(record)).await;
    }
    registry::retire(pool, current, scope)
        .await
        .map(drop)
        .map_err(problem)
}

async fn settled_row(
    pool: &PgPool,
    record: &HostedExecution,
    state: HostedState,
) -> Result<HostedObservation, String> {
    let (owner, nonce) = (&record.owner, &record.execution_nonce);
    if state == HostedState::Retired {
        let logical = &owner.logical_key;
        crate::services::tui_prompt_dedupe::withhold_hosted_execution(logical, Some(nonce));
    }
    match load_hosted_execution_pg(pool, lookup(owner, SessionIdentityKind::DiscordChannel)).await {
        HostedLookup::Found(row)
            if matches!(&row.record, HostedRecord::Known(next)
            if next.owner == *owner && next.state == state && next.execution_nonce == *nonce) =>
        {
            Ok(row)
        }
        _ => Err("agy settled execution changed before approval".into()),
    }
}

pub(super) async fn inspect_bound(
    pool: &PgPool,
    current: &HostedObservation,
    launch: &RelayLaunch,
    selector: Option<&str>,
) -> Result<Option<HostedObservation>, ProduceFailure> {
    match launch.inspect_resident_setup(selector).await {
        Ok(()) => Ok(None),
        Err(ProduceFailure::Unsent(reason))
            if matches!(reason.as_str(), "relay_ended" | "socket_unavailable") =>
        {
            let HostedRecord::Known(record) = &current.record else {
                return Err(reason.into());
            };
            let expected = record.clone();
            if !tokio::task::spawn_blocking(move || registry::relay_root_ended(&expected))
                .await
                .map_err(problem)?
            {
                return Err(reason.into());
            }
            retire(pool, current, record, Scope::Ended)
                .await
                .map(Some)
                .map_err(Into::into)
        }
        Err(reason) => Err(reason),
    }
}

fn moved_selector(dialect: Dialect, channel: u64) -> Option<String> {
    let official = switch_mode(channel) == Some(Mode::Stream);
    let moved = switch_resume(channel).filter(|_| official || !dialect.streams());
    moved.map(|moved| moved.native_session)
}

pub async fn recorded_resume_selector(
    pool: &PgPool,
    provider: &ProviderKind,
    (root, token_hash): (&Path, &str),
    (channel, session_key): (u64, Option<&str>),
) -> Option<String> {
    let dialect = Dialect::named(provider.as_str())?;
    let owner = turn_host::expected_owner(provider, channel, session_key).filter(|owner| {
        owner.discord_token_hash == token_hash && Path::new(&owner.runtime_root) == root
    })?;
    let HostedLookup::Found(current) =
        load_hosted_execution_pg(pool, lookup(&owner, SessionIdentityKind::DiscordChannel)).await
    else {
        return None;
    };
    let (record, selector) = match &current.record {
        HostedRecord::Known(record) if record.owner == owner => {
            let saved = current.provider_session_ids(pool).await.ok()??;
            let selector = moved_selector(dialect, channel)
                .or(saved.raw_provider_session_id)
                .filter(|id| dialect.is_session_id(id));
            (Some(record.as_ref()), selector)
        }
        HostedRecord::Legacy if dialect == Dialect::Agy => (None, None),
        _ => return None,
    };
    if dialect.streams() {
        return selector;
    }
    let choice = chosen(pool, channel, record, selector).await;
    choice.ok()?.selector
}

pub async fn replace_quiet(
    pool: &PgPool,
    current: &HostedObservation,
) -> Result<HostedObservation, ProduceFailure> {
    let HostedRecord::Known(record) = &current.record else {
        return Err("agy recorded session is unreadable".into());
    };
    if !agy_acp::leave_quiet(record).await.map_err(problem)? {
        return Err("activity_not_quiet".into());
    }
    Ok(retire(pool, current, record, Scope::Ended).await?)
}

#[cfg(unix)]
async fn relay_core(target: ChannelEndpoint) -> Result<RelayCore, String> {
    tokio::task::spawn_blocking(move || {
        let core = registry::core_host(target.host, &target.socket_path)?
            .ok_or("no local session core")?;
        core.answers().map_err(problem)?;
        let witness = Some(core.server_witness().map_err(problem)?);
        Ok(RelayCore {
            endpoint: turn_host::launch_endpoint(target),
            witness,
        })
    })
    .await
    .map_err(problem)?
}

pub async fn prepare_recorded(
    root: &Path,
    pool: &PgPool,
    (channel, logical_channel): (u64, u64),
    (session_key, token_hash, lane): (&str, &str, Option<bool>),
    (request, resume, resident): (&ProviderTurnRequest, Option<bool>, Option<&HostedExecution>),
    context: ProviderExecutionContext,
    admission: PendingAdmission<'_>,
) -> Result<(Placement, TurnHost), ProduceFailure> {
    let provider = request.provider.clone();
    let dialect =
        Dialect::named(provider.as_str()).ok_or("agy recorded placement has another provider")?;
    let owner = turn_host::expected_owner(&provider, channel, Some(session_key))
        .filter(|owner| {
            owner.discord_token_hash == token_hash && Path::new(&owner.runtime_root) == root
        })
        .ok_or("agy recorded owner is unavailable")?;
    let seat = recorded_seat(channel, logical_channel, provider.as_str())
        .ok_or("agy recorded endpoint is not local")?;
    let identity = SessionIdentityKind::DiscordChannel;
    let reconnect = || ProduceFailure::Held("resident relay needs host reconnect".into());
    if resident
        .is_some_and(|r| placed_elsewhere(r, seat.core()) || !resident_ready(&provider, channel, r))
    {
        return Err(reconnect());
    }
    let mut current = match available(pool, &owner, Some(&seat), admission, resident).await {
        Err(_) if resident.is_some() => return Err(reconnect()),
        result => result?,
    };
    let mut execution_nonce = Uuid::new_v4();
    let mut source = None;
    let mut selector = None;
    let mut running = false;
    let known = match &current.record {
        HostedRecord::Known(record) => Some(record.clone()),
        _ if resident.is_some() => return Err(reconnect()),
        HostedRecord::Legacy => None,
        _ => return Err("agy recorded session is unreadable".into()),
    };
    let screen = match known.as_deref() {
        Some(r) if super::recovery::screen_record(r) => Uuid::parse_str(&r.execution_nonce).ok(),
        None if dialect == Dialect::Agy => {
            registration(channel).and_then(|r| Uuid::parse_str(&r.native_session).ok())
        }
        _ => None,
    };
    if let Some(id) = screen {
        let turns = super::unfinished_all(root, channel).map_err(problem)?;
        let mut matching = turns.iter().filter(|t| t.execution == id);
        if matching.any(|t| t.lease.key.is_autonomous(id)) {
            return Err(ProduceFailure::TimerWoken);
        }
    }
    if let Some(record) = &known {
        let initial = &record.source_ref.initial_source;
        if !dialect.streams() || resume.is_some() {
            selector = current
                .provider_session_ids(pool)
                .await?
                .and_then(|row| row.raw_provider_session_id);
            selector = moved_selector(dialect, channel).or(selector);
        }
        if record.state == HostedState::Bound {
            let nonce = Uuid::parse_str(&record.execution_nonce).map_err(problem)?;
            let unsettled = "agy recorded execution is still unsettled";
            let seated = match (&seat, &record.location) {
                (RecordedSeat::Core(core), Some(at)) => {
                    at.is_at(core.location_fields(), &core.session_name)
                }
                (RecordedSeat::Direct, None) => record.direct,
                _ => false,
            };
            if !seated {
                return Err(unsettled.into());
            }
            let expected = record.clone();
            let active = resident.is_some() || (dialect.streams() && writer_active(record)?);
            running = active
                || match tokio::task::spawn_blocking(move || {
                    registry::recorded_root_liveness(&expected)
                })
                .await
                .map_err(problem)?
                {
                    HostLiveness::Live => true,
                    HostLiveness::DeadOrAbsent => false,
                    HostLiveness::ProbeError => {
                        return Err("agy recorded server or process is unverified".into());
                    }
                };
            if !can_reattach(root, channel, nonce, running && selector.is_none(), record) {
                return Err(unsettled.into());
            }
            if running {
                execution_nonce = nonce;
                if dialect.streams() || record.is_recorded() {
                    source = Some(initial.clone().ok_or("agy relay source is missing")?);
                }
            } else {
                if let Some(spec) = relay_spec(record) {
                    spec.report_ended(selector.as_deref());
                }
                current = retire(pool, &current, record, Scope::Ended).await?;
            }
        }
    }
    let (mut choice, mut settings) = (None, Settings::default());
    while !dialect.streams() && choice.is_none() {
        let found = chosen(pool, channel, known.as_deref(), selector.clone()).await?;
        let asked = (request.model.clone(), request.effort.clone());
        settings = found
            .settings(
                (root.into(), channel),
                asked,
                context.project_model_specified,
            )
            .await?;
        match known.as_deref().filter(|_| running) {
            Some(record) if !found.fits(record, &settings) => {
                current = match record.is_recorded() {
                    true => replace_quiet(pool, &current).await?,
                    false => leave_screen(pool, &current, record).await?,
                };
                (execution_nonce, source, running) = (Uuid::new_v4(), None, false);
            }
            _ => choice = Some(found),
        }
    }
    if let Some(choice) = &choice {
        selector = choice.selector.clone();
    }
    if selector
        .as_deref()
        .is_some_and(|selector| !dialect.is_session_id(selector))
    {
        return Err("agy recorded resume selector is invalid".into());
    }

    let core = match &seat {
        RecordedSeat::Direct => None,
        #[cfg(unix)]
        RecordedSeat::Core(target) if !dialect.streams() => Some(relay_core(target.clone()).await?),
        #[cfg(unix)]
        RecordedSeat::Core(target) => Some(RelayCore {
            endpoint: turn_host::launch_endpoint(target.clone()),
            witness: None,
        }),
        #[cfg(windows)]
        RecordedSeat::Core(_) => return Err("no local session core".into()),
    };
    let root = root.join("ar");
    let (launch_request, launch_context) = (request.clone(), context.clone());
    let mut provider_launch = tokio::task::spawn_blocking(move || {
        crate::services::platform::with_provider_execution_context(launch_context, || {
            agy_acp::installed(&launch_request, channel)
        })
    })
    .await
    .map_err(problem)?
    .map_err(|error| {
        tracing::warn!(channel, ?error, "agy CLI setup failed");
        match dialect.streams() {
            true => ProduceFailure::Refused(error),
            false => "cli_launch_failed".into(),
        }
    })?;
    let screen = choice.as_ref().is_some_and(Choice::opens);
    match &choice {
        Some(_) if screen => provider_launch.on_screen(selector.as_deref(), &settings),
        Some(choice) => provider_launch.open_in(choice.folder),
        None => {}
    }
    let mut place = RecordedStdio {
        logical_channel,
        core,
        owner,
        identity,
        execution_nonce,
    };
    let mut resident_launch = None;
    if running && screen {
        let resident =
            RelayLaunch::on_screen(place.clone(), &provider_launch, settings.clone(), true);
        resident_launch = Some(resident.map_err(problem)?);
    } else if let Some(source) = source {
        let (launch, changed) =
            RelayLaunch::resident(&root, place.clone(), &source, &provider_launch)
                .map_err(problem)?;
        #[cfg(unix)]
        if changed
            && resident.is_some()
            && let RecordedSeat::Core(target) = &seat
        {
            place.core = Some(relay_core(target.clone()).await.map_err(|_| reconnect())?);
        }
        let ended = if resident.is_some() {
            launch
                .inspect_resident_setup(selector.as_deref())
                .await
                .map_err(|_| reconnect())?;
            None
        } else {
            inspect_bound(pool, &current, &launch, selector.as_deref()).await?
        };
        let retired = match ended {
            None if changed && dialect.streams() => Some(replace_quiet(pool, &current).await?),
            None if changed => return Err("relay source differs from the launch".into()),
            retired => retired,
        };
        if let Some(retired) = retired {
            current = retired;
            place.execution_nonce = Uuid::new_v4();
        } else {
            resident_launch = Some(launch);
        }
    }
    #[cfg(unix)]
    if dialect.streams()
        && resident_launch.is_none()
        && place
            .core
            .as_ref()
            .is_none_or(|core| core.witness.is_none())
        && let RecordedSeat::Core(target) = seat
    {
        place.core = Some(relay_core(target).await?);
    }
    let enabled = dialect.streams() || agy_acp::ENABLED.load(std::sync::atomic::Ordering::Relaxed);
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
    let unchanged = match &approved {
        TurnHost::Hosted(plan) => plan.row.as_ref() == Some(&current),
        TurnHost::NonTerminal => {
            let row = turn_host::read_row(Some(pool), Some(session_key)).await?;
            place.core.is_none() && row.as_ref() == Some(&current)
        }
        TurnHost::Refused(reason) => {
            if let turn_host::HostedRefusal::RecordedPlanHeld { detail } = reason {
                tracing::warn!(channel, detail, "recorded plan held before launch");
            }
            return Err(reason.reason_code().into());
        }
    };
    if !unchanged {
        return Err("agy recorded placement changed before approval".into());
    }
    let reattach = resident_launch.is_some();
    if (screen || !dialect.streams()) && lane.is_some()
        || resident_launch
            .as_ref()
            .is_some_and(|l| l.header().lane_review != lane)
    {
        return Err("recorded lane policy mismatch".into());
    }
    let launch = match resident_launch {
        Some(launch) => launch,
        None => {
            let (request, resume) = (request.clone(), selector.clone());
            tokio::task::spawn_blocking(move || {
                if screen {
                    return RelayLaunch::on_screen(place, &provider_launch, settings, false)
                        .map_err(|error| ProduceFailure::from(problem(error)));
                }
                crate::services::platform::with_provider_execution_context(context, || {
                    provider_launch.start_new(&request, channel, resume.as_deref())
                })
                .map_err(ProduceFailure::Refused)?;
                let entry = std::env::current_exe().map_err(problem)?;
                let id = place
                    .endpoint()
                    .map_or("direct", |at| at.config_key.as_str())
                    .to_owned();
                RelayLaunch::prepare_for_turn(&root, place, &provider_launch, id, &entry, lane)
                    .map_err(|error| ProduceFailure::from(problem(error)))
            })
            .await
            .map_err(problem)??
        }
    };
    Ok((
        Placement {
            execution,
            launch: Arc::new(launch),
            selector,
            reattach,
            numbers: choice.as_ref().is_some_and(Choice::numbers),
            folder: choice.map(|choice| choice.folder),
            numbered: false,
        },
        approved,
    ))
}

pub async fn official_ready(
    provider: &ProviderKind,
    channel: u64,
    settings: &tokio::sync::RwLock<crate::services::chat::DiscordBotSettings>,
) -> Result<(), String> {
    let provider = provider.clone();
    let tools =
        agy_acp::ToolPolicy::from_legacy_allowed_tools(&settings.read().await.allowed_tools);
    tokio::task::spawn_blocking(move || {
        let request = for_discord_turn(
            (provider.clone(), Some(channel)),
            String::new(),
            None,
            tools,
            (None, None, None, None),
            std::env::temp_dir(),
            std::time::Duration::ZERO,
        )?;
        let dialect = Dialect::named(provider.as_str()).ok_or("no official protocol")?;
        agy_acp::installed(&request, channel)?.supported(dialect)
    })
    .await
    .map_err(|error| error.to_string())?
}

pub type PromptHandedOff<'a> = Box<dyn FnOnce() + Send + Sync + 'a>;

type LaunchOptions = (Option<String>, Option<String>, Option<bool>, Option<u64>);

pub fn for_discord_turn(
    (provider, channel_id): (ProviderKind, Option<u64>),
    prompt: String,
    system_prompt: Option<String>,
    tool_policy: agy_acp::ToolPolicy,
    (model, effort, fast, compact_percent): LaunchOptions,
    working_directory: std::path::PathBuf,
    timeout: std::time::Duration,
) -> Result<ProviderTurnRequest, String> {
    let auth_overlay =
        crate::services::chat::org_schema::spawn_auth_overlay(provider.clone(), channel_id)
            .map_err(|error| format!("provider auth profile resolution failed: {error}"))?;
    Ok(ProviderTurnRequest {
        provider,
        prompt,
        system_prompt,
        tool_policy,
        model,
        effort,
        fast,
        compact_percent,
        env: Vec::new(),
        code_mode: None,
        working_directory,
        timeout,
        auth_overlay,
    })
}

pub struct ApprovedTurn<'a> {
    pub heartbeat_interval: std::time::Duration,
    pub handoff: Option<PromptHandedOff<'a>>,
    pub placement: Placement,
    pub cancel: Option<Arc<crate::services::provider::CancelToken>>,
    pub request: &'a ProviderTurnRequest,
    pub pool: &'a PgPool,
    pub root: &'a Path,
    pub gate: &'a Arc<OwnershipGate>,
    pub epoch: NonZeroU64,
    pub lease: TurnLease,
    pub origin: Option<&'a Origin>,
    pub inputs: &'a [String],
    pub transcript: &'a TranscriptSource,
}

pub async fn produce_recorded<'a>(
    turn: ApprovedTurn<'a>,
    port: &impl LiveTransport,
    delivery: &impl DeliveryLease,
    projection: &(impl Projection + Sync),
) -> Result<(Plan, LiveReplay<'a>), ProduceFailure> {
    let plan = turn.placement.launch.plan();
    if turn.placement.execution.driver != Driver::Acp
        || turn.placement.execution.recorded.as_ref() != Some(plan)
        || plan.owner.channel_id != turn.lease.key.destination.to_string()
    {
        return Err(ProduceFailure::Unsent(
            "agy recorded execution was not approved".into(),
        ));
    }
    let streams = Dialect::named(&plan.owner.provider).is_some_and(Dialect::streams);
    let project = crate::services::project_engine::agent::project_input(turn.inputs).is_some();
    let source = (plan.execution_nonce, turn.inputs, Some(turn.transcript));
    let reserve = || {
        Journal::live_for(
            turn.root,
            turn.lease,
            source,
            turn.origin,
            Some(&plan.owner.provider),
        )
    };
    let mut live = LiveReplay::start(
        (turn.gate, turn.epoch.get()),
        (turn.lease, plan.execution_nonce),
        (turn.origin, turn.cancel.as_deref()),
        reserve,
    )
    .map_err(problem)?;
    let mode = (streams, project);
    let cancel = turn.cancel.clone();
    let failure = match launch_and_prompt(turn, (port, delivery, projection), &mut live).await {
        Ok(plan) => return Ok((plan, live)),
        Err(failure) => failure,
    };
    failed_recorded(failure, live, projection, cancel, mode).await
}

pub(super) async fn failed_recorded<'a>(
    failure: ProduceFailure,
    mut live: LiveReplay<'a>,
    projection: &(impl Projection + Sync),
    cancel: Option<Arc<crate::services::provider::CancelToken>>,
    (streams, project): (bool, bool),
) -> Result<(Plan, LiveReplay<'a>), ProduceFailure> {
    let login =
        matches!(&failure, ProduceFailure::Unsent(reason) if agy_acp::login_required(reason));
    let setting = matches!(failure, ProduceFailure::SettingRefused(_));
    let waiting = if (login || setting) && !project {
        projection.wait_for_login(live.lease).await?
    } else {
        None
    };
    let retry = match &failure {
        ProduceFailure::TimerWoken => true,
        ProduceFailure::Refused(_) | ProduceFailure::SettingRefused(_) => false,
        ProduceFailure::Unsent(_) if project => true,
        ProduceFailure::Unsent(_) if login => false,
        ProduceFailure::Unsent(_) if streams => true,
        ProduceFailure::Unsent(reason) => matches!(
            reason.as_str(),
            "relay_ended"
                | "socket_unavailable"
                | "pending_rpc"
                | "activity_not_quiet"
                | "session_mismatch"
                | "setup_incomplete"
                | "prompt_unsent"
                | "cli_launch_failed"
                | "agy recorded turn awaits custody recovery"
        ),
        ProduceFailure::Held(_) | ProduceFailure::Disconnected(_) => return Err(failure),
    };
    if login && waiting == Some(true)
        || cancel.as_deref().is_some_and(|token| token.user_stopped())
        || retry && !crate::services::provider::cancel_requested(cancel.as_deref())
    {
        live.discard_unsent().map_err(problem)?;
        return Err(failure);
    }
    let channel = live.lease.key.destination.get();
    tracing::warn!(channel, ?failure, "agy recorded prompt failed before send");
    let plan = match &failure {
        ProduceFailure::Refused(notice) | ProduceFailure::SettingRefused(notice) => live.seal_refused(notice),
        _ if login && waiting.is_none() => live.seal_unsent(FailureCause::Authentication),
        _ if login => live.seal_refused("계정 인증에 실패했어요. 계정에 다시 로그인한 뒤 새 글을 쓰거나 /node로 컴퓨터를 바꾸면 대기 중인 글부터 보내요."),
        _ => live.seal_unsent(FailureCause::Other),
    }
    .map_err(|error| ProduceFailure::Unsent(problem(error)))?;
    Ok((plan, live))
}

#[cfg(unix)]
fn launch_in_core(
    db: &PgPool,
    channel: u64,
    relay: &Arc<RelayLaunch>,
    endpoint: ChannelEndpoint,
    gate: (&OwnershipGate, u64),
) -> Result<HostedLocation, String> {
    let owner = &relay.plan().owner;
    let kind = endpoint.host;
    let endpoint = turn_host::launch_endpoint(endpoint);
    let place = Place::recorded(
        db,
        (channel, owner),
        (kind, &endpoint),
        Some(relay.clone()),
        gate,
    )?;
    let (model, effort) = relay.settings();
    let start = place.starter(model.as_deref(), effort.as_deref())?;
    let command = HostedLaunchCommand::relay(relay);
    let launched = start(
        HostedLaunchRequest::recorded(owner, Some(endpoint.clone())),
        Box::new(|_, _| Ok(command)),
        None,
    );
    match launched.map_err(problem)? {
        HostedLaunchOutcome::Launched {
            execution_nonce,
            location,
        } if execution_nonce == relay.plan().nonce() => Ok(location),
        _ => Err("agy launch is not bound to its approved execution".to_owned()),
    }
}

pub(super) async fn launch_bound(
    pool: &PgPool,
    channel: u64,
    relay: &Arc<RelayLaunch>,
    gate: &Arc<OwnershipGate>,
    epoch: u64,
) -> Result<(), String> {
    let plan = relay.plan();
    let owner = &plan.owner;
    #[cfg(unix)]
    if owner.provider == "antigravity" {
        let switch = crate::services::chat::external_sessions::binding::switch_window(
            pool,
            channel,
            relay.screen(),
        );
        guarded(gate, epoch, switch, || Ok(()))
            .await
            .map_err(problem)??;
    }
    let seat = recorded_seat(channel, plan.logical_channel, &owner.provider)
        .ok_or("agy recorded endpoint is not local")?;
    let bind = async {
        let (db, launch, gate) = (pool.clone(), relay.clone(), gate.clone());
        let location = tokio::task::spawn_blocking(move || match seat {
            RecordedSeat::Direct => direct::launch(&db, launch, (&gate, epoch)).map(|()| None),
            #[cfg(unix)]
            RecordedSeat::Core(endpoint) => {
                launch_in_core(&db, channel, &launch, endpoint, (&gate, epoch)).map(Some)
            }
            #[cfg(windows)]
            RecordedSeat::Core(_) => Err("no local session core".to_owned()),
        })
        .await
        .map_err(problem)??;
        let nonce = plan.nonce();
        bind_placed(pool, (owner, plan.identity), &nonce, |record| {
            record.location == location && record.source_ref.initial_source == relay.cancel_source()
        })
        .await
    };
    guarded(gate, epoch, bind, || Ok(()))
        .await
        .map_err(problem)?
}

async fn bound_execution(
    pool: &PgPool,
    channel: u64,
    placement: &Placement,
    (gate, epoch): (&Arc<OwnershipGate>, NonZeroU64),
) -> Result<(HostedExecution, Option<String>), ProduceFailure> {
    let plan = placement.launch.plan();
    let owner = &plan.owner;
    #[cfg(unix)]
    if placement.launch.screen()
        && let Some(id) = placement.selector.as_deref()
    {
        crate::services::chat::external_sessions::binding::screen_window(pool, channel, id).await?;
    }
    if !placement.reattach {
        launch_bound(pool, channel, &placement.launch, gate, epoch.get())
            .await
            .map_err(|error| {
                tracing::warn!(channel, %error, "agy binding failed");
                "setup_incomplete"
            })?;
    }
    let HostedLookup::Found(row) =
        load_hosted_execution_pg(pool, lookup(owner, plan.identity)).await
    else {
        return Err("agy recorded execution binding disappeared".into());
    };
    let raw = row
        .provider_session_ids(pool)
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
    Ok((*record, raw))
}

pub async fn number_conversation(
    placement: &Placement,
    request: &ProviderTurnRequest,
    at: (&PgPool, &Arc<OwnershipGate>, NonZeroU64),
    turn: (TurnKey, &crate::services::provider::CancelToken),
    projection: &(impl Projection + Sync),
) -> Result<(), ProduceFailure> {
    open_recorded(placement, request, at, turn, projection).await?;
    let plan = placement.launch.plan();
    let HostedLookup::Found(row) =
        load_hosted_execution_pg(at.0, lookup(&plan.owner, plan.identity)).await
    else {
        return Err("agy recorded execution binding disappeared".into());
    };
    replace_quiet(at.0, &row).await?;
    #[cfg(unix)]
    forget_conversation(at.0, turn.0.destination.get()).await?;
    Ok(())
}

fn screen_of(
    placement: &Placement,
    record: &HostedExecution,
    gate: &Arc<OwnershipGate>,
) -> Result<Option<Screen>, ProduceFailure> {
    if !placement.launch.screen() {
        return Ok(None);
    }
    hosted_screen(record, gate, None)
        .map(Some)
        .ok_or_else(|| "setup_incomplete".into())
}

type ScreenWatch = (u64, tokio::sync::watch::Receiver<bool>);

pub(super) fn hosted_screen(
    record: &HostedExecution,
    gate: &Arc<OwnershipGate>,
    _watch: Option<ScreenWatch>,
) -> Option<Screen> {
    let core = registry::CoreExecution::of(record)?;
    let host = Hosted(
        core,
        gate.clone(),
        record.clone(),
        #[cfg(unix)]
        _watch,
    );
    Some(Screen(Arc::new(host)))
}

struct Hosted(
    registry::CoreExecution,
    Arc<OwnershipGate>,
    HostedExecution,
    #[cfg(unix)] Option<ScreenWatch>,
);

impl ScreenHost for Hosted {
    fn status(&self) -> HostStatusObservation {
        let observed = self.0.observed_status(std::time::Instant::now());
        #[cfg(unix)]
        if let Ok(channel) = self.2.owner.channel_id.parse() {
            use crate::services::chat::watch::activity::choice_window;
            let status = match &observed {
                HostStatusObservation::Reported(r) => Some(r),
                HostStatusObservation::Unavailable(_) => return observed,
                _ => None,
            };
            let ownership = self.1.subscribe();
            let Some(epoch) = ownership.borrow().epoch() else {
                return observed;
            };
            let active = || {
                ownership.borrow().epoch() == Some(epoch)
                    && !matches!(&self.3, Some((e, open)) if *e != epoch || !*open.borrow())
                    && !crate::services::session_host::execution_closing(&self.2.execution_nonce)
            };
            if !active() {
                return observed;
            }
            let Ok(question) = choice_window::screen_question(&self.2, Some(&self.0), status)
            else {
                return observed;
            };
            if !active() {
                return observed;
            }
            choice_window::observe(
                channel,
                &self.2.owner,
                &self.2.location,
                &self.2.execution_nonce,
                false,
                status,
                question,
            );
        }
        observed
    }

    fn start(&self, text: &str, epoch: u64) -> bool {
        self.1.admit(|now| {
            now == epoch
                && !self.0.gone()
                && matches!(self.0.host().observe_status(self.0.session()), HostStatusObservation::Reported(now) if now.rests())
                && !matches!(self.submit(text), HostMutation::Refused(_))
        }) == Some(true)
    }

    fn submit(&self, text: &str) -> HostMutation {
        match self.0.submit(text) {
            Ok(sent) => sent.mutation,
            Err(error) => HostMutation::Indeterminate(problem(error)),
        }
    }

    fn merge(&self) {
        use crate::services::session_host::model::HostKey;
        let _ = self.0.press(&[HostKey::AltM]);
    }

    fn interrupt(&self) -> InterruptOutcome {
        self.0
            .interrupt()
            .unwrap_or_else(|error| InterruptOutcome::Indeterminate(problem(error)))
    }

    fn close(&self) -> Result<(), String> {
        self.0.close().map_err(problem)
    }
}

pub async fn open_recorded(
    placement: &Placement,
    request: &ProviderTurnRequest,
    (pool, gate, epoch): (&PgPool, &Arc<OwnershipGate>, NonZeroU64),
    (key, cancel): (TurnKey, &crate::services::provider::CancelToken),
    projection: &(impl Projection + Sync),
) -> Result<(), ProduceFailure> {
    let channel = key.destination.get();
    let (record, raw) = bound_execution(pool, channel, placement, (gate, epoch)).await?;
    let screen = screen_of(placement, &record, gate)?;
    let mut selected = Selected {
        folder: placement.folder,
        projection,
        pool,
        request,
        record,
        raw,
        turn_nonce: None,
    };
    selected.resuming(placement.selector.as_deref()).await?;
    let recorded = RecordedRequest {
        prompt: "",
        cancel: Some(cancel),
        ..recorded_request(key, request, placement.selector.as_deref())
    };
    prompt_on(
        (&placement.launch, screen.as_ref()),
        recorded,
        (gate, epoch.get()),
        &mut selected,
    )
    .await
}

pub(super) fn recorded_request<'a>(
    key: TurnKey,
    request: &'a ProviderTurnRequest,
    resume: Option<&'a str>,
) -> RecordedRequest<'a> {
    RecordedRequest {
        key,
        prompt: &request.prompt,
        system: request.system_prompt.as_deref(),
        model: request.model.as_deref(),
        effort: request.effort.as_deref(),
        fast: request.fast,
        cswap_account: request.auth_overlay.cswap_account.as_deref(),
        resume,
        cancel: None,
        budget: request.timeout,
    }
}

async fn launch_and_prompt(
    turn: ApprovedTurn<'_>,
    (port, delivery, projection): (
        &impl LiveTransport,
        &impl DeliveryLease,
        &(impl Projection + Sync),
    ),
    live: &mut LiveReplay<'_>,
) -> Result<Plan, ProduceFailure> {
    if crate::services::provider::cancel_requested(turn.cancel.as_deref()) {
        return Err("agy recorded turn cancelled before launch".into());
    }
    let channel = turn.lease.key.destination.get();
    let authority = (turn.gate, turn.epoch);
    let (record, raw) = bound_execution(turn.pool, channel, &turn.placement, authority).await?;
    let screen = screen_of(&turn.placement, &record, turn.gate)?;
    let selected = Selected {
        folder: turn.placement.folder,
        projection,
        pool: turn.pool,
        request: turn.request,
        record,
        raw,
        turn_nonce: Some(turn.lease.key.nonce.to_string()),
    };
    selected
        .resuming(turn.placement.selector.as_deref())
        .await?;
    let mut observer = Writer {
        origin: turn.origin,
        typing_bot: turn.transcript.typing_bot.as_deref(),
        inputs: turn.inputs,
        translations: Translations::default(),
        heartbeat_interval: turn.heartbeat_interval,
        root: turn.root,
        handoff: turn.handoff,
        live,
        port,
        delivery,
        selected,
        cancel: turn.cancel.clone(),
        started: Utc::now(),
        plan: None,
        channel,
    };
    let recorded = RecordedRequest {
        cancel: turn.cancel.as_deref(),
        ..recorded_request(
            turn.lease.key,
            turn.request,
            turn.placement.selector.as_deref(),
        )
    };
    prompt_on(
        (&turn.placement.launch, screen.as_ref()),
        recorded,
        (turn.gate, turn.epoch.get()),
        &mut observer,
    )
    .await?;
    observer
        .plan
        .ok_or_else(|| ProduceFailure::Held("agy output awaits a terminal seal".into()))
}

fn problem(error: impl std::fmt::Debug) -> String {
    format!("agy recorded custody held: {error:?}")
}

struct Selected<'a, J> {
    folder: Option<Folder>,
    projection: &'a J,
    pool: &'a PgPool,
    request: &'a ProviderTurnRequest,
    record: HostedExecution,
    raw: Option<String>,
    turn_nonce: Option<String>,
}

impl<J: Projection + Sync> Selected<'_, J> {
    fn place(&self) -> EntryPlace<'_> {
        let home = self.request.auth_overlay.home.as_deref();
        (self.request.working_directory.as_path(), home)
    }

    async fn enter(&self, conversation: &str, entry: Entry) -> Result<(), String> {
        let place = self.place();
        let enter = self
            .projection
            .enter_conversation(&self.record, conversation, place, entry);
        enter.await
    }

    async fn resuming(&self, selector: Option<&str>) -> Result<(), String> {
        match selector {
            Some(selector) => self.enter(selector, Entry::Resuming).await,
            None => Ok(()),
        }
    }
}

impl<J: Projection + Sync> RecordedObserver for Selected<'_, J> {
    async fn holds(&mut self, selector: &str) -> Result<bool, String> {
        let place = self.place();
        self.projection
            .holds_conversation(&self.record, selector, place)
            .await
    }

    async fn discard(&mut self, selector: &str) -> Result<(), String> {
        let owner = &self.record.owner;
        if owner.provider == "antigravity" && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM external_threads WHERE thread_id=$1 AND bind_state IN ('registered','managed'))"
        ).bind(&owner.channel_id).fetch_one(self.pool).await.map_err(problem)? {
            return Err("agy cannot discard a bound conversation".into());
        }
        let nonce = self.turn_nonce.as_deref();
        let discard = self.record.discard_selector_pg(self.pool, selector, nonce);
        if !discard.await.map_err(problem)? {
            return Err("agy rejected selector no longer belongs to the launch".into());
        }
        self.raw = None;
        Ok(())
    }

    async fn bind(&mut self, session: &str) -> Result<(), String> {
        let (nonce, raw) = (self.turn_nonce.as_deref(), self.raw.as_deref());
        let folder = self.folder.map(Folder::name);
        let bind = (self.record).bind_selector_pg(self.pool, session, raw, nonce, folder);
        if !bind.await.map_err(problem)? {
            return Err("agy recorded selector no longer belongs to the launch".into());
        }
        let entry = match raw == Some(session) {
            true => Entry::Resuming,
            false => Entry::Fresh,
        };
        self.enter(session, entry).await?;
        self.raw = Some(session.to_owned());
        Ok(())
    }

    async fn ready(&mut self) -> Result<(), String> {
        self.projection.conversation_ready(&self.record).await
    }

    async fn observed(&mut self, _: &RecordedPrompt) -> Result<(), String> {
        Err("agy opening sent no prompt".into())
    }
}

struct Writer<'a, 'b, P, L, J> {
    origin: Option<&'a Origin>,
    typing_bot: Option<&'a str>,
    inputs: &'a [String],
    translations: Translations,
    heartbeat_interval: std::time::Duration,
    root: &'a Path,
    handoff: Option<PromptHandedOff<'a>>,
    live: &'a mut LiveReplay<'b>,
    port: &'a P,
    delivery: &'a L,
    selected: Selected<'a, J>,
    cancel: Option<Arc<crate::services::provider::CancelToken>>,
    started: DateTime<Utc>,
    plan: Option<Plan>,
    channel: u64,
}

pub async fn footer_quota(
    pool: &PgPool,
    channel: u64,
    overlay: &ProviderAuthOverlay,
    output: &TurnOutput,
    now: DateTime<Utc>,
) -> Option<Quota> {
    use crate::services::turn_summary_line::quota;
    if !usage_footer::enabled(Some(pool), channel).await {
        return None;
    }
    if overlay.provider != ProviderKind::Antigravity {
        let profile = (overlay.provider.as_str(), Some(overlay.profile_id.as_str()));
        return output.stream_quota(profile, channel, now);
    }
    let profile = overlay.is_default().then_some(DEFAULT_PROFILE_ID)?;
    let model = output.model.as_ref().map(|model| model.id.as_str());
    quota::antigravity::for_prompt(Some(profile), model, now)
}

impl<P: LiveTransport, L: DeliveryLease, J: Projection + Sync> RecordedObserver
    for Writer<'_, '_, P, L, J>
{
    fn may_recover(&self) -> bool {
        self.plan.is_none() && self.live.may_recover()
    }

    #[cfg(unix)]
    fn screen_permission(&self) -> Option<String> {
        use crate::services::chat::watch::activity::choice_window::trust_window_text;
        trust_window_text(&self.selected.record)
    }

    fn on_handed_off(&mut self) {
        if let Some(handed_off) = self.handoff.take() {
            handed_off();
        }
    }

    fn steering_enabled(&self) -> bool {
        true
    }

    fn steering_cancel(&self) -> Option<Arc<crate::services::provider::CancelToken>> {
        self.cancel.clone()
    }

    async fn holds(&mut self, selector: &str) -> Result<bool, String> {
        self.selected.holds(selector).await
    }

    async fn discard(&mut self, selector: &str) -> Result<(), String> {
        self.selected.discard(selector).await
    }

    async fn bind(&mut self, session: &str) -> Result<(), String> {
        self.selected.bind(session).await
    }

    async fn ready(&mut self) -> Result<(), String> {
        self.selected.ready().await?;
        if let Some(origin) = self.origin.take() {
            let start = origin.start_prompt(self.selected.pool);
            start.await.map_err(problem)?;
        }
        Ok(())
    }

    fn heartbeat_interval(&self) -> std::time::Duration {
        self.heartbeat_interval
    }

    async fn heartbeat(&mut self) -> Result<(), String> {
        let Selected {
            pool,
            record,
            raw,
            turn_nonce,
            ..
        } = &self.selected;
        let nonce = turn_nonce.as_deref().unwrap_or_default();
        let beat = record.heartbeat_turn_pg(pool, raw.as_deref(), nonce);
        match beat.await {
            Ok(false) => Err("agy recorded heartbeat ownership changed".into()),
            Err(error) => {
                tracing::warn!(channel = self.channel, %error, "agy recorded heartbeat unavailable");
                Ok(())
            }
            Ok(true) => Ok(()),
        }
    }

    async fn background_ready(&mut self) {
        self.translations.ready().await;
    }

    async fn flush_background(&mut self) -> Result<(), String> {
        if self.plan.is_none()
            && self
                .live
                .apply_translations(&mut self.translations)
                .map_err(problem)?
        {
            match self.live.drain_all(self.port, self.delivery).await {
                Err(Error::Authority) => return Err(problem(Error::Authority)),
                Ok(Progress::Complete) => {}
                result => tracing::warn!(?result, "agy thinking edit remains in custody"),
            }
        }
        Ok(())
    }

    fn typing_bot(&self) -> Option<&str> {
        self.typing_bot
    }

    fn waits_for_commands(&self) -> bool {
        crate::services::agents::delegation::delegations_of(self.inputs)
            .next()
            .is_some()
    }
    async fn observed(&mut self, prompt: &RecordedPrompt) -> Result<(), String> {
        super::live::delegation_progress(self.selected.pool, self.inputs, prompt).await;
        if self.plan.is_some() {
            return Ok(());
        }
        let thoughts = self
            .live
            .capture(self.root, &prompt.output, prompt.terminal.as_ref())
            .map_err(problem)?;
        self.translations.start(thoughts);
        if prompt.terminal.is_none() {
            self.live
                .apply_translations(&mut self.translations)
                .map_err(problem)?;
            self.live
                .drain_all(self.port, self.delivery)
                .await
                .map_err(problem)?;
        } else {
            let steering = self.selected.projection.steering(prompt).await?;
            let ended = prompt.terminal_at.unwrap_or_else(Utc::now);
            let quota = footer_quota(
                self.selected.pool,
                self.channel,
                &self.selected.request.auth_overlay,
                &prompt.output,
                Utc::now(),
            )
            .await;
            let plan = self
                .live
                .seal_answer(
                    prompt,
                    Some((self.started, ended)),
                    steering,
                    quota,
                    self.port,
                )
                .await
                .map_err(problem)?;
            std::mem::take(&mut self.translations)
                .park(prompt.ownership(), plan.done_body().is_some());
            self.plan = Some(plan);
        }
        Ok(())
    }
}

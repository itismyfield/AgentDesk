//! A Claude turn on a Herdr pane behind the default-off `runtime.herdr_turn_enabled` switch: one
//! gated prompt after SessionStart, never resent or relaunched; an unclear send holds later ones.

pub mod first_input;
pub mod handoff;
pub mod hold_record;
pub(crate) mod hold_resolve;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use first_input::owned_pending_prompt_for_tests;
#[cfg(any(test, feature = "test-support"))]
pub use first_input::regression_tests::regression_attached;
#[cfg(any(test, feature = "test-support"))]
pub use first_input::{
    Notice, held_record_for_test, record_outcome_for_test, submit_for_test, submit_owned_for_test,
    write_for_test,
};
use handoff::launched_source;
#[cfg(any(test, feature = "test-support"))]
pub use handoff::launched_source_for_test;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use sqlx::PgPool;
use tokio::runtime::Handle;
use tokio::sync::broadcast::{self, error::RecvError};

use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedCasOutcome, HostedExecution, HostedLookup, HostedLookupKey,
    HostedOwner, HostedRecord, HostedState, HostedTransitionError, bind_published_source_pg,
    load_hosted_execution_pg,
};
use crate::domain::provider_auth_profile::ProviderAuthOverlay;
use crate::services::agent_protocol::{
    NativeTerminalKind, RuntimeHandoff, RuntimeHandoffKind, StreamMessage,
};
use crate::services::claude::session_handoff::{self, EarlierExecution, LegacyTmux};
use crate::services::claude_tui::hook_server::{HookEvent, HookEventKind};
use crate::services::claude_tui::host_input::InputRun;
use crate::services::claude_tui::input::{PromptReadinessSnapshot, TuiInputAction};
use crate::services::claude_tui::transcript_tail::claude_transcript_path;
use crate::services::cluster::stream_relay::SourceFileIdentity;
use crate::services::discord::session_transition::UnplacedLease;
use crate::services::herdr_launch::{
    EvidenceProbe, HerdrCreateOutcome, HerdrCreateRequest, HerdrLaunch, HerdrLaunchEndpoint,
    HerdrLaunchHost, HerdrLaunchOutcome, OwnerPort, clear_epoch,
    unplaced::{self, Resolution, Unplaced},
};
use crate::services::provider::cancel_token_claude_interrupt::{
    HerdrTurnStart, herdr_stop_settlement_available,
};
use crate::services::provider::herdr_before_start::{
    self as before_start, InputRun as HerdrInputRun, claude_observed_input as observed_input,
};
use crate::services::provider::{
    CancelToken, ProviderKind, ReadOutputResult, cancel_requested, herdr_provider_terminal_only,
    poll_output_file_until_result,
};
use crate::services::session_backend::{
    StreamLineState, process_claude_transcript_line,
    read_claude_tui_output_file_until_result_with_harvest as read_output_file_until_result_with_harvest,
};
use crate::services::session_host::{
    EvidenceGap, HerdrTarget, RestoreResume, SocketHerdrLaunchHost, herdr_endpoints,
};
use crate::services::tui_prompt_dedupe::TuiRuntimeBinding;
use crate::services::tui_prompt_dedupe::binding_context::{PreparedIncarnation, execution_context};
use crate::services::tui_prompt_dedupe::binding_events::{
    BindingCause, BindingEvent, BindingTarget, binding_events_since, claude_history,
};

const SESSION_START_WAIT: Duration = Duration::from_secs(30);

struct Boot<'a>(&'a SocketHerdrLaunchHost);
impl HerdrLaunchHost for Boot<'_> {
    fn mode(&self, endpoint: &HerdrLaunchEndpoint) -> crate::config::session_hosts::EndpointMode {
        self.0.mode(endpoint)
    }
    fn create_permit<'a>(
        &'a self,
        endpoint: &'a HerdrLaunchEndpoint,
    ) -> crate::services::herdr_launch::policy::PermitFuture<'a> {
        self.0.create_permit(endpoint)
    }
    fn remember_grant(
        &self,
        grant: crate::services::session_host::policy::permit::LaunchAdmissionGrant,
    ) {
        self.0.remember_grant(grant);
    }
    fn grants(&self) -> &dyn crate::services::herdr_launch::policy::LaunchGrantStore {
        self.0.grants()
    }
    fn current_witness(
        &self,
        endpoint: &HerdrLaunchEndpoint,
    ) -> Result<crate::services::session_host::ServerWitness, String> {
        self.0.current_witness(endpoint)
    }
    fn create_user_default(
        &self,
        request: &crate::services::herdr_launch::policy::UserDefaultCreateRequest,
    ) -> HerdrCreateOutcome {
        self.0.create_user_default(request)
    }
    fn restore_resume(&self, endpoint: &HerdrLaunchEndpoint) -> RestoreResume {
        self.0.restore_resume(endpoint)
    }
    fn create(&self, request: &HerdrCreateRequest) -> HerdrCreateOutcome {
        self.0.create(request)
    }
    fn launch_evidence(&self, probe: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
        self.0.launch_evidence(probe)
    }
    fn unplaced_witness(
        &self,
        endpoint: &HerdrLaunchEndpoint,
        nonce: &str,
    ) -> Result<crate::services::session_host::ServerWitness, String> {
        self.0.unplaced_witness(endpoint, nonce)
    }
    fn channel_panes(
        &self,
        endpoint: &HerdrLaunchEndpoint,
        logical_key: &str,
        witness: &crate::services::session_host::ServerWitness,
    ) -> Result<Vec<unplaced::ChannelPane>, String> {
        self.0.channel_panes(endpoint, logical_key, witness)
    }
    fn dispose_residue(
        &self,
        endpoint: &HerdrLaunchEndpoint,
        nonce: &str,
        residue: &unplaced::Residue,
        admission: Option<&crate::services::session_host::herdr::contract::WriteAdmission>,
    ) -> Result<(), String> {
        self.0.dispose_residue(endpoint, nonce, residue, admission)
    }
}

/// The boot registry's launch host, on its endpoints only.
pub fn boot_launch_host() -> Option<Arc<dyn HerdrLaunchHost>> {
    let host = herdr_endpoints().launch_host()?;
    Some(Arc::new(Boot(host)))
}

/// One turn; `row` is the record the turn host read for the channel's sessions row.
pub struct HerdrTurn<'a> {
    pub pool: &'a PgPool,
    pub owner: HostedOwner,
    pub channel_id: u64,
    pub endpoint: HerdrLaunchEndpoint,
    pub row: Option<&'a HostedRecord>,
    pub prompt: &'a str,
    pub working_dir: &'a str,
    /// The channel's provider session a launch resumes; `force_fresh` or none starts a new one.
    pub session_id: Option<&'a str>,
    pub force_fresh: bool,
    pub system_prompt: Option<&'a str>,
    pub model: Option<&'a str>,
    /// The saved ultra choice takes effect when a Herdr pane starts.
    pub effort: Option<&'a str>,
    /// The hook receiver a launch reports to; only a launch needs it.
    pub hook_endpoint: Option<String>,
    pub cancel: Option<Arc<CancelToken>>,
}

/// The stored execution whose launched session the turn asks to attach, and its pane gate.
pub struct AttachRequest<'a> {
    pub owner: &'a HostedOwner,
    pub record: &'a HostedExecution,
    pub session_id: &'a str,
    pub transcript: &'a Path,
    pub target: &'a HerdrTarget,
}

/// What a turn takes from its caller: launch host, hook events and the source reconcile.
pub trait HerdrTurnPorts {
    fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>>;
    fn hook_events(&self) -> broadcast::Receiver<HookEvent>;
    /// `Ok(bound)` once the launched source is published; `Err` attached nothing.
    fn attach(&self, request: &AttachRequest<'_>) -> Result<bool, String>;
    /// `Ok` only while the reconcile reads the Bound execution as a match.
    fn confirm_bound(
        &self,
        owner: &HostedOwner,
        record: &HostedExecution,
        target: &HerdrTarget,
    ) -> Result<(), String>;
    /// The legacy tmux execution a resume ends before its launch.
    fn earlier_tmux<'a>(&self, logical: &'a str) -> Box<dyn EarlierExecution + 'a> {
        Box::new(LegacyTmux(logical))
    }
    /// The account and home a launch on `logical` runs under.
    fn auth_overlay(&self, logical: &str) -> Result<ProviderAuthOverlay, String> {
        crate::services::discord::org_schema::overlay_from_tmux_session(
            ProviderKind::Claude,
            logical,
        )
    }
    /// The channel's transition lease for resolving `owner`'s unplaced Pending.
    fn unplaced_lease(&self, _owner: &HostedOwner) -> Result<UnplacedLease, String> {
        Err("no channel lease".into())
    }
    /// The owner runtime's side of this turn's launch and unplaced resolution.
    fn owner_port(&self) -> OwnerPort;
    /// Posts an input hold's one notice row; without it a hold that needs one is never released.
    fn hold_notice(&self) -> Option<Arc<HoldNotice>> {
        None
    }
    fn provider_exited(&self, record: &HostedExecution) -> bool {
        gate(record)
            .is_ok_and(|target| target.provider_absent() == Ok(true) && !target.execution_alive())
    }
}

/// Enqueues the notice of hold `(execution nonce, hold id)`; a repeat returns the same row.
pub type HoldNotice = dyn Fn(&str, &str) -> Result<i64, String> + Send + Sync;

#[cfg(not(any(test, feature = "test-support")))]
use attached::Attached;
#[cfg(any(test, feature = "test-support"))]
pub use attached::Attached;

/// Defined once here; the uses above name it only inside `herdr_turn` outside test builds.
mod attached {
    use super::{HerdrTarget, PathBuf};

    /// The source a prompt goes to.
    pub struct Attached {
        pub(super) nonce: String,
        pub(super) session_id: String,
        pub(super) transcript: PathBuf,
        pub(super) target: HerdrTarget,
        pub(super) bound: bool,
        /// The new process emitted its own SessionStart(resume) before this attachment.
        pub(super) resumed: bool,
        pub(super) awaiting_clear: bool,
        /// The record's socket and pane, which the gate fences as `socket#pane`.
        pub(super) physical: Option<(String, String)>,
    }
}

/// A test's attached Herdr execution handed to the owner hook on this thread, unobserved.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn owned_prompt_for_tests(
    turn: &HerdrTurn<'_>,
    record: &HostedExecution,
    (session_id, transcript): (&str, PathBuf),
    lineage: crate::services::claude_tui::owner_input::Lineage,
) -> Result<(), String> {
    let hook = crate::services::claude_tui::owner_input::launch_hook().ok_or("no owner hook")?;
    let attached = Attached {
        nonce: record.execution_nonce.clone(),
        session_id: session_id.into(),
        transcript,
        target: gate(record)?,
        bound: true,
        resumed: false,
        awaiting_clear: false,
        physical: physical(record),
    };
    let (sender, _receiver) = std::sync::mpsc::channel();
    first_input::submit_owned(turn, hook, (lineage, None), attached, &sender).map(drop)
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn observe_cold_prompt_for_tests(
    turn: &HerdrTurn<'_>,
    record: &HostedExecution,
    (session_id, transcript): (&str, PathBuf),
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    first_input::observe_cold_for_tests(
        turn,
        Attached {
            nonce: record.execution_nonce.clone(),
            session_id: session_id.into(),
            transcript,
            target: gate(record)?,
            bound: false,
            resumed: false,
            awaiting_clear: false,
            physical: physical(record),
        },
        sender,
    )
}

/// The socket and pane the gate of `record` writes to.
fn physical(record: &HostedExecution) -> Option<(String, String)> {
    let location = record.location.as_ref()?;
    Some((location.socket_addr.clone(), location.pane_id.clone()))
}

/// Runs one turn on a blocking thread inside the runtime; every error leaves the pane as it is.
pub fn execute(
    turn: HerdrTurn<'_>,
    ports: &dyn HerdrTurnPorts,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    crate::config::test_instance::environment::claude_launch_admission()?;
    let runtime = Handle::try_current().map_err(|error| format!("herdr turn: {error}"))?;
    let _launching = clear_epoch::Launching::enter(&turn.owner)?;
    // The turn takes its stop state before launch, so a stop is recorded whatever the switch says;
    // a stop that cancelled it first, or another turn's state, leaves it to write nothing.
    if (herdr_stop_settlement_available()
        || crate::services::tui_o::exact_submission::logical_key().is_some())
        && let Some(token) = turn.cancel.as_deref()
        && token
            .try_prepare_herdr_interrupt(ProviderKind::Claude, &turn.owner)
            .is_none()
    {
        return Err(
            match token.cancelled.load(std::sync::atomic::Ordering::Acquire) {
                true => {
                    crate::services::claude_tui::input::PROMPT_READY_CANCELLED_ERROR.to_string()
                }
                false => "herdr turn: the token holds another turn's stop state".to_string(),
            },
        );
    }
    before_start::observed_execution(turn.cancel.as_deref(), || {
        use crate::services::claude_tui::owner_input::Lineage;
        let (attached, lineage) = match turn.row {
            // An owner's write judges a hold right before its first key; a legacy writer refuses.
            Some(HostedRecord::Known(record)) if record.state == HostedState::Bound => {
                legacy_not_held(&record.execution_nonce)?;
                (bound_source(&turn, ports, record)?, Lineage::Existing)
            }
            Some(HostedRecord::Known(record)) if record.state == HostedState::Pending => {
                legacy_not_held(&record.execution_nonce)?;
                first_input::pending_handover(record, |record| {
                    pending_source(&turn, &runtime, ports, record)
                })?
            }
            Some(HostedRecord::Unknown(_)) => {
                return Err("herdr turn: unreadable hosted record".into());
            }
            _ => (launched_source(&turn, &runtime, ports)?, Lineage::Created),
        };
        if attached.bound {
            runtime.block_on(bind_once_logged(&turn, &attached.nonce));
        }
        if attached.resumed {
            let _ = sender.send(StreamMessage::ProviderProcessResumed {
                session_id: attached.session_id.clone(),
            });
        }
        let notice = ports.hold_notice();
        prompt_and_read(&turn, &runtime, attached, (lineage, notice), sender)
    })
}

/// A Bound execution keeps the source attached when it launched, or takes the session its own
/// clear awaits; a restart reattach is not here.
fn bound_source(
    turn: &HerdrTurn<'_>,
    ports: &dyn HerdrTurnPorts,
    record: &HostedExecution,
) -> Result<Attached, String> {
    let target = gate(record).inspect_err(|_| OWNER_BOUND_FAILURE.with(|flag| flag.set(true)))?;
    ports
        .confirm_bound(&turn.owner, record, &target)
        .inspect_err(|_| OWNER_BOUND_FAILURE.with(|flag| flag.set(true)))?;
    let logical = &turn.owner.logical_key;
    if let Some(awaited) = awaited_clear(turn.channel_id, logical, &record.execution_nonce) {
        return cleared_source(turn, record, target, awaited);
    }
    let binding = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(logical)
        .ok_or_else(|| format!("herdr turn: {logical} has no attached source"))?;
    let session_id = binding
        .session_id
        .ok_or_else(|| format!("herdr turn: {logical} source names no session"))?;
    Ok(Attached {
        nonce: record.execution_nonce.clone(),
        session_id,
        transcript: PathBuf::from(binding.output_path),
        target,
        bound: true,
        resumed: false,
        awaiting_clear: false,
        physical: physical(record),
    })
}

/// The clear Pending a Bound execution's next prompt goes to.
pub struct AwaitedClear {
    pub session_id: String,
    /// The transcript path the Pending's hook named.
    pub transcript: Option<String>,
}

/// Execution `nonce`'s latest own SessionStart(clear) Pending, when every record after the source
/// it logged last is such a Pending taken from that source and the canonical fold awaits it.
pub fn awaited_clear(channel: u64, logical: &str, nonce: &str) -> Option<AwaitedClear> {
    let events = binding_events_since(channel, 0).unwrap_or_default();
    let moved = |event: &BindingEvent| !matches!(event.new, BindingTarget::Rejected { .. });
    let pane = events
        .into_iter()
        .filter(|event| event.tmux_session == logical);
    let records: Vec<BindingEvent> = pane.filter(moved).collect();
    let own = |event: &BindingEvent| event.execution_nonce.as_deref() == Some(nonce);
    let clear = |event: &&BindingEvent| {
        own(event)
            && matches!(event.new, BindingTarget::Pending { .. })
            && event.cause == BindingCause::Clear
            && event.evidence.hook_event.as_deref() == Some("session_start")
    };
    let waiting = records.iter().rev().take_while(clear).count();
    let (earlier, chain) = records.split_at(records.len() - waiting);
    let from = earlier.last().filter(|event| own(event));
    let from = from.and_then(|event| match &event.new {
        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => Some(source),
        _ => None,
    })?;
    if chain
        .iter()
        .any(|pending| pending.old.as_ref() != Some(from))
    {
        return None;
    }
    let BindingTarget::Pending {
        payload_session_id,
        payload_transcript_path,
    } = &chain.last()?.new
    else {
        return None;
    };
    // The helper commits a clear only on this same fold's awaited session.
    let (_, history) = claude_history(channel, logical, Some(nonce)).ok()?;
    let awaited = history.awaiting.filter(|_| history.complete)?;
    (awaited.session == *payload_session_id).then(|| AwaitedClear {
        session_id: payload_session_id.clone(),
        transcript: payload_transcript_path.clone(),
    })
}

/// The cleared session of a Bound execution: nothing is attached until its first prompt writes
/// the transcript, whose registration then resolves the Pending.
fn cleared_source(
    turn: &HerdrTurn<'_>,
    record: &HostedExecution,
    target: HerdrTarget,
    awaited: AwaitedClear,
) -> Result<Attached, String> {
    let session_id = awaited.session_id;
    let home = launch_home(&record.execution_nonce)?;
    let working_dir = Path::new(turn.working_dir);
    let transcript = claude_transcript_path(working_dir, &session_id, home.as_deref())?;
    if awaited.transcript.as_deref().map(Path::new) != Some(transcript.as_path()) {
        return Err(format!(
            "herdr turn: the clear Pending of {session_id} names another transcript than {}",
            transcript.display()
        ));
    }
    let logical = &turn.owner.logical_key;
    crate::services::tui_prompt_dedupe::register_tmux_channel(logical, turn.channel_id);
    Ok(Attached {
        nonce: record.execution_nonce.clone(),
        session_id,
        transcript,
        target,
        bound: true,
        resumed: false,
        awaiting_clear: true,
        physical: physical(record),
    })
}

/// Whether the pane's latest logged record is execution `nonce`'s start of `session_id`.
pub(crate) fn start_logged(channel: u64, logical: &str, nonce: &str, session_id: &str) -> bool {
    start_log_read(channel, logical, nonce, session_id).unwrap_or(false)
}

/// As `start_logged`, but a log that cannot be read is an error rather than a missing start.
pub fn start_log_read(
    channel: u64,
    logical: &str,
    nonce: &str,
    session_id: &str,
) -> std::io::Result<bool> {
    Ok(latest_logged_read(channel, logical)?.is_some_and(|event| {
        event.execution_nonce.as_deref() == Some(nonce)
            && logged_session(&event.new) == Some(session_id)
    }))
}

/// The pane's latest logged record that moved it; refusal audits do not.
fn latest_logged(channel: u64, logical: &str) -> Option<BindingEvent> {
    latest_logged_read(channel, logical).ok().flatten()
}

fn latest_logged_read(channel: u64, logical: &str) -> std::io::Result<Option<BindingEvent>> {
    let events = binding_events_since(channel, 0)?;
    Ok(events
        .into_iter()
        .rev()
        .filter(|event| event.tmux_session == logical)
        .find(|event| !matches!(event.new, BindingTarget::Rejected { .. })))
}

fn logged_session(target: &BindingTarget) -> Option<&str> {
    match target {
        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => {
            Some(&source.session_id)
        }
        BindingTarget::Pending {
            payload_session_id, ..
        } => Some(payload_session_id),
        BindingTarget::Rejected { .. } => None,
    }
}

/// Where a prompt that may sit unsubmitted in execution `nonce`'s composer is recorded.
pub fn hold_path(nonce: &str) -> Result<PathBuf, String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if nonce.is_empty() || !nonce.chars().all(plain) {
        return Err(format!("herdr turn: unusable execution nonce {nonce:?}"));
    }
    Ok(holds_dir()?.join(nonce))
}

fn holds_dir() -> Result<PathBuf, String> {
    let root = crate::config::runtime_root().ok_or("herdr turn: no runtime root")?;
    Ok(root.join("runtime/herdr_input_holds"))
}

/// What releasing an input hold left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldRelease {
    /// Removed and synced, or there was none.
    Released,
    /// Removed, but the directory sync failed, so the removal may not survive a crash.
    NotDurable(String),
    /// The hold is still there.
    Kept(String),
}

/// Ends execution `nonce`'s hold; an absent hold is already ended. A confirmed retire calls it,
/// as does a Codex cold start once its launch's own source is bound.
pub fn release_hold(nonce: &str) -> HoldRelease {
    let (path, removed) = match unlink_hold(nonce) {
        Ok(unlinked) => unlinked,
        Err(error) => return HoldRelease::Kept(error),
    };
    if !removed {
        return HoldRelease::Released;
    }
    match crate::domain::file_sync::fsync_parent_dir(&path) {
        Ok(()) => HoldRelease::Released,
        Err(error) => HoldRelease::NotDurable(error.to_string()),
    }
}

/// Unlinks the same validated nonce path for ordinary and durable hold release.
pub fn unlink_hold(nonce: &str) -> Result<(PathBuf, bool), String> {
    let path = hold_path(nonce)?;
    unlink_path(&path).map(|removed| (path, removed))
}

/// Removes one hold-owned file; an absent file is already removed.
pub(crate) fn unlink_path(path: &Path) -> Result<bool, String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}

/// Logs, once per process, every input hold still in flight past its warning age.
pub fn warn_long_in_flight_holds() {
    hold_resolve::warn_long_in_flight();
}

/// Each held nonce and when its hold was recorded, from a v1 time or a v2 record.
pub fn input_holds() -> Result<Vec<(String, Option<String>)>, String> {
    let dir = holds_dir()?;
    let entries = match std::fs::read_dir(&dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => {
            entries.map_err(|error| format!("herdr turn: input holds unreadable: {error}"))?
        }
    };
    let mut holds = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("herdr turn: input holds unreadable: {error}"))?;
        // A record being rewritten is no hold of its own.
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let recorded = std::fs::read_to_string(entry.path()).ok().and_then(|text| {
            let v2 = serde_json::from_str::<serde_json::Value>(&text).ok();
            let at = v2.as_ref().and_then(|v2| v2["recorded_at"].as_str());
            chrono::DateTime::parse_from_rfc3339(at.unwrap_or(text.trim()))
                .ok()
                .map(|at| at.to_rfc3339())
        });
        holds.push((entry.file_name().to_string_lossy().into_owned(), recorded));
    }
    holds.sort();
    Ok(holds)
}

/// Whether an earlier prompt may sit in execution `nonce`'s composer; `Err` when unreadable.
pub fn input_held(nonce: &str) -> Result<bool, String> {
    match std::fs::symlink_metadata(hold_path(nonce)?) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Ok(_) => Ok(true),
        Err(error) => Err(format!(
            "herdr turn: input hold of {nonce} unreadable: {error}"
        )),
    }
}

/// Refuses the turn while an earlier prompt may sit in the composer; nothing here clears it.
pub fn not_held(nonce: &str) -> Result<(), String> {
    match input_held(nonce)? {
        false => Ok(()),
        true => Err(format!(
            "herdr turn: input held after an unclear prompt to {nonce}"
        )),
    }
}

fn legacy_not_held(nonce: &str) -> Result<(), String> {
    match crate::services::claude_tui::owner_input::launch_refuses_live() {
        Ok(()) => not_held(nonce),
        Err(_) => Ok(()),
    }
}

/// Recorded and synced before the first write, so even a crash mid-send leaves it.
pub fn hold(nonce: &str) -> Result<PathBuf, String> {
    use std::io::Write;
    let path = hold_path(nonce)?;
    let written = std::fs::create_dir_all(path.parent().unwrap_or(&path))
        .and_then(|()| std::fs::File::create(&path))
        .and_then(|mut file| {
            file.write_all(chrono::Utc::now().to_rfc3339().as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| crate::domain::file_sync::fsync_parent_dir(&path));
    written.map_err(|error| format!("herdr turn: input hold not recorded: {error}"))?;
    Ok(path)
}

fn launch(
    turn: &HerdrTurn<'_>,
    session_id: Option<String>,
    resume: bool,
    owner_port: OwnerPort,
) -> HerdrLaunch {
    HerdrLaunch {
        endpoint: Some(turn.endpoint.clone()),
        owner: turn.owner.clone(),
        channel_id: Some(turn.channel_id),
        expected_native_session_id: session_id,
        resume,
        provider_root: None,
        resume_start: None,
        takeover_ended: owner_port.takeover_ended,
    }
}

/// The nonce of a launch whose pane is recorded with its evidence; anything else stops the turn.
pub(crate) fn launched(
    outcome: Result<HerdrLaunchOutcome, crate::services::herdr_launch::HerdrLaunchError>,
) -> Result<String, String> {
    match outcome {
        Ok(HerdrLaunchOutcome::Launched {
            execution_nonce,
            evidence: Ok(()),
            ..
        }) => Ok(execution_nonce),
        other => Err(format!("herdr launch did not complete: {other:?}")),
    }
}

/// Waits for execution `nonce`'s SessionStart (a resume for its own `source=resume` start); a wait
/// that ran out, not one cancelled, is refused as this launch's own timeout.
fn session_started(
    turn: &HerdrTurn<'_>,
    runtime: &Handle,
    hooks: &mut broadcast::Receiver<HookEvent>,
    (session_id, nonce, resume): (&str, &str, bool),
    exited: &mut dyn FnMut() -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + SESSION_START_WAIT;
    let timed_out = |detail: &str| {
        let cause = crate::domain::retry_wait::RetryCause::OwnLaunchTimeout {
            nonce: nonce.to_owned(),
        };
        retry_probe::refused(turn, session_id, cause, detail)
    };
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let missing = || format!("herdr turn: no SessionStart of {session_id}");
        if cancel_requested(turn.cancel.as_deref()) {
            return Err(missing());
        }
        if left.is_zero() {
            return Err(timed_out(&missing()));
        }
        let poll = left.min(Duration::from_millis(200));
        match runtime.block_on(tokio::time::timeout(poll, hooks.recv())) {
            Ok(Ok(event))
                if event.provider == "claude"
                    && event.kind == HookEventKind::SessionStart
                    && event.session_id == session_id
                    && (!resume || session_handoff::resumed_start(&event, session_id, nonce)) =>
            {
                return Ok(());
            }
            Ok(Err(RecvError::Closed)) => return Err("herdr turn: hook events closed".into()),
            _ if exited() => {
                let detail =
                    format!("herdr turn: provider exited before SessionStart of {session_id}");
                return Err(timed_out(&detail));
            }
            _ => {}
        }
    }
}

/// The gated pane of a stored execution on this node's registered endpoint.
pub fn gate(record: &HostedExecution) -> Result<HerdrTarget, String> {
    herdr_endpoints()
        .target(record)
        .ok_or_else(|| "herdr turn: the execution is not on a registered endpoint".into())
}

pub async fn load(pool: &PgPool, owner: &HostedOwner) -> HostedLookup {
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: &owner.discord_token_hash,
        channel_id: &owner.channel_id,
    };
    let provider = &owner.provider;
    load_hosted_execution_pg(pool, HostedLookupKey::Canonical { provider, identity }).await
}

/// Attaches `nonce`'s session; a refused attach sends nothing.
fn attach(
    turn: &HerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn HerdrTurnPorts,
    nonce: &str,
    (session_id, resumed): (&str, bool),
) -> Result<Attached, String> {
    let record = match runtime.block_on(load(turn.pool, &turn.owner)) {
        HostedLookup::Found(found) => match found.record {
            HostedRecord::Known(record) if record.execution_nonce == nonce => record,
            other => return Err(format!("herdr turn: row moved on: {other:?}")),
        },
        other => return Err(format!("herdr turn: row unreadable: {other:?}")),
    };
    let target = gate(&record)?;
    let home = launch_home(nonce)?;
    let transcript =
        claude_transcript_path(Path::new(turn.working_dir), session_id, home.as_deref())?;
    let request = AttachRequest {
        owner: &turn.owner,
        record: &record,
        session_id,
        transcript: &transcript,
        target: &target,
    };
    let bound = ports.attach(&request)?;
    Ok(Attached {
        nonce: nonce.to_owned(),
        session_id: session_id.to_owned(),
        transcript,
        target,
        bound,
        resumed,
        awaiting_clear: false,
        physical: physical(&record),
    })
}

/// The Claude home execution `nonce`'s launch wrote its transcripts under.
fn launch_home(nonce: &str) -> Result<Option<PathBuf>, String> {
    let root = execution_context("claude", nonce)?.provider_root;
    Ok(root.and_then(|root| root.parent().map(Path::to_path_buf)))
}

/// One gated paste and Enter, then the transcript until the turn ends, then the watcher handoff.
/// Before its first prompt a cold start has no transcript; the prompt makes it.
fn prompt_and_read(
    turn: &HerdrTurn<'_>,
    runtime: &Handle,
    attached: Attached,
    (lineage, notice): (
        crate::services::claude_tui::owner_input::Lineage,
        Option<Arc<HoldNotice>>,
    ),
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    let submitted = with_input_admission(|| {
        match crate::services::claude_tui::owner_input::launch_hook() {
            // The owner waiting on this thread writes the prompt as its own effect.
            Some(hook) => {
                first_input::submit_owned(turn, hook, (lineage, notice), attached, &sender)
                    .map(Some)
            }
            None => first_input::submit(turn, attached, &sender),
        }
    })?;
    let Some(submitted) = submitted else {
        return Ok(());
    };
    first_input::observe(turn, runtime, submitted, sender)
}

/// A Herdr Claude turn's provider terminal and the record end the read stopped at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClaudeTurnTerminal {
    pub(crate) start: u64,
    pub(crate) kind: NativeTerminalKind,
    pub(crate) end: u64,
    pub(crate) result: String,
    pub(crate) session_id: Option<String>,
    /// The (dev, ino) of the descriptor the read used.
    pub(crate) file: (u64, u64),
}

impl ClaudeTurnTerminal {
    /// The typed frame only bridge admission turns into a terminal; no tmux generation names it.
    fn frame(self, transcript: &str, logical: &str, token: &Arc<CancelToken>) -> StreamMessage {
        StreamMessage::ClaudeTuiTerminalDone {
            result: self.result,
            session_id: self.session_id,
            transcript_path: transcript.to_owned(),
            tmux_session_name: logical.to_owned(),
            turn_nonce: token.turn_nonce().unwrap_or_default().to_owned(),
            source_start: self.start,
            complete_record_end: self.end,
            generation_mtime_ns: 0,
            source_file_dev: self.file.0,
            source_file_ino: self.file.1,
            actor: Arc::downgrade(token),
            kind: self.kind,
        }
    }
}

/// One Claude turn's records as the Herdr reader and bridge admission judge them alike: a
/// turn-end record counts only after this turn's own prompt, so an earlier turn's tail ends nothing.
#[derive(Default)]
pub struct HerdrTurnLines {
    stream: StreamLineState,
    prompt_seen: bool,
    /// Output before the prompt or a second prompt before the terminal: another turn's records.
    mixed: bool,
}

impl HerdrTurnLines {
    #[cfg(any(test, feature = "test-support"))]
    pub fn process_for_test(&mut self, line: &str, sender: &Sender<StreamMessage>) -> bool {
        self.process(line, sender)
    }

    pub(crate) fn process(&mut self, line: &str, sender: &Sender<StreamMessage>) -> bool {
        let json = serde_json::from_str::<serde_json::Value>(line).ok();
        if json
            .as_ref()
            .is_some_and(crate::services::tui_turn_state::claude_sidechain_record)
        {
            return false;
        }
        if json.as_ref().is_some_and(is_root_prompt) {
            if self.prompt_seen {
                self.mixed |= self.terminal().is_none();
            } else {
                self.prompt_seen = true;
                self.stream.turn_ended = false;
                self.stream.interrupted = false;
                self.stream.final_result = None;
            }
        } else if !self.prompt_seen {
            self.mixed |= json.as_ref().is_some_and(is_root_output);
        }
        process_claude_transcript_line(line, sender, &mut self.stream)
    }

    /// The turn's terminal: its interrupt marker is an abort, a result or turn end a completion.
    pub(crate) fn terminal(&self) -> Option<NativeTerminalKind> {
        let stream = &self.stream;
        if !self.prompt_seen || self.mixed || (stream.final_result.is_none() && !stream.turn_ended)
        {
            return None;
        }
        Some(match stream.interrupted && stream.final_result.is_none() {
            true => NativeTerminalKind::Aborted,
            false => NativeTerminalKind::Completed,
        })
    }

    pub(crate) fn result(&self) -> (String, Option<String>) {
        let result = self.stream.final_result.clone().unwrap_or_default();
        (result, self.stream.last_session_id.clone())
    }
}

/// The typed frame the Herdr reader would send for `transcript` read from `start`, for admission tests.
#[cfg(any(test, feature = "test-support"))]
pub fn herdr_terminal_frame(
    transcript: &str,
    start: u64,
    logical: &str,
    token: &Arc<CancelToken>,
) -> Option<StreamMessage> {
    let (tx, _rx) = std::sync::mpsc::channel();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let alive = move |_| (std::time::Instant::now() >= deadline).then(String::new);
    let read = read_to_provider_terminal(transcript, start, &tx, token, alive).ok()??;
    Some(read.frame(transcript, logical, token))
}

/// An assistant or result record: a turn's own output, never metadata.
fn is_turn_output(line: &str) -> bool {
    serde_json::from_str(line).is_ok_and(|json| is_root_output(&json))
}

fn is_root_output(json: &serde_json::Value) -> bool {
    !crate::services::tui_turn_state::claude_sidechain_record(json)
        && matches!(json["type"].as_str(), Some("assistant" | "result"))
}

/// A user record that is a prompt: text, not a tool result, a meta note, a compact summary or an
/// interrupt marker.
fn is_turn_prompt(line: &str) -> bool {
    serde_json::from_str(line).is_ok_and(|json| is_root_prompt(&json))
}

fn is_root_prompt(json: &serde_json::Value) -> bool {
    if crate::services::tui_turn_state::claude_sidechain_record(json)
        || json.get("type").and_then(|kind| kind.as_str()) != Some("user")
        || json.get("isMeta").and_then(|meta| meta.as_bool()) == Some(true)
        || crate::services::tui_prompt_dedupe::is_claude_compact_summary(json)
        || crate::services::tui_turn_state::envelope_is_turn_end_terminator(
            &ProviderKind::Claude,
            json,
        )
    {
        return false;
    }
    match json.pointer("/message/content") {
        Some(serde_json::Value::String(text)) => !text.trim().is_empty(),
        Some(serde_json::Value::Array(blocks)) => {
            let kind = |block: &serde_json::Value, named: &str| {
                block.get("type").and_then(serde_json::Value::as_str) == Some(named)
            };
            blocks.iter().any(|block| kind(block, "text"))
                && !blocks.iter().any(|block| kind(block, "tool_result"))
        }
        _ => false,
    }
}

/// The row turns Bound once the pane's latest logged source is this execution's, `true` when this
/// call bound it; until then it stays Pending and the next turn attaches it again.
async fn bind_once_logged(turn: &HerdrTurn<'_>, nonce: &str) -> bool {
    let logical = turn.owner.logical_key.as_str();
    let Some(event) = latest_logged(turn.channel_id, logical).filter(|event| {
        event.provider == "claude" && event.execution_nonce.as_deref() == Some(nonce)
    }) else {
        return false;
    };
    let (BindingTarget::Source(source) | BindingTarget::Resolved { source, .. }) = event.new else {
        return false;
    };
    let HostedLookup::Found(observed) = load(turn.pool, &turn.owner).await else {
        return false;
    };
    let proof = (
        source.session_id.as_str(),
        source.path.as_path(),
        (source.dev, source.ino),
    );
    let bound =
        bind_published_source_pg(turn.pool, &observed, &turn.owner, nonce, Some(proof)).await;
    let own_bound = matches!(
        bound,
        Ok(HostedCasOutcome::Written)
            | Err(HostedTransitionError::NotAllowed(Some(HostedState::Bound)))
    );
    if !own_bound {
        tracing::warn!(logical, ?bound, "herdr turn: row not bound");
    } else if let Err(error) = handoff::promote_auth(turn, observed.session_id(), nonce).await {
        tracing::warn!(logical, %error, "herdr turn: approved auth not published");
    }
    own_bound
}

mod dead_resume;
mod live_reader;
mod never_attached;
mod pending;
use pending::pending_source;
pub mod retry_probe;
use live_reader::read_to_provider_terminal;
pub use retry_probe::take as take_retry_probe;
pub mod start_offset;
mod terminal_replay;
pub use terminal_replay::closed_own_turn;
pub use terminal_replay::{
    EndedTurn, Terminal, TurnOutput, TurnRead, closed_turn_read, ended_turn, ended_turn_read,
    replay_herdr_turn,
};

#[cfg(test)]
mod provider_terminal_tests;

#[cfg(test)]
#[cfg(unix)]
mod coldstop_input_tests;

pub mod composer;

thread_local! { static OWNER_BOUND_FAILURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
pub fn take_owner_bound_failure() -> bool {
    OWNER_BOUND_FAILURE.with(|flag| flag.replace(false))
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub use super::tui_session_launch::prepare_herdr_for_login_test;

#[cfg(any(test, feature = "test-support"))]
pub fn with_input_admission_for_test<T>(
    send: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    with_input_admission(send)
}

/// Admission is checked on every first-input effect, including already attached executions.
pub(crate) fn with_input_admission<T>(
    send: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    crate::config::test_instance::environment::claude_launch_admission()?;
    send()
}

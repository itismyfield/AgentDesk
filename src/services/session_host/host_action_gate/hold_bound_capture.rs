use std::path::Path;

use super::HostedExecution;
use crate::domain::provider::ProviderKind;
use crate::services::{
    agent_protocol::RuntimeHandoffKind,
    claude_tui::activity::{self, Background},
    tui_prompt_dedupe::{binding_context, runtime_binding_for_tmux_session},
    tui_turn_state,
};

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum IdleCleanupRefusal {
        NonceMarker => "nonce_marker_unverified",
        Provider => "provider_unknown",
        Context => "context_unavailable",
        Binding => "binding_unavailable",
        Record => "record_time_unavailable",
        Witness => "witness_unavailable",
        Session => "context_session_mismatch",
        Root => "context_root_mismatch",
        Channel => "context_channel_unverified",
        TooRecent => "idle_threshold_not_met",
        RuntimeKind => "provider_binding_mismatch",
        ClaudeBackgroundUnknown => "claude_background_unknown",
        ClaudeChildPending => "claude_child_pending",
        ClaudeSchedulePending => "claude_schedule_pending",
        CodexBackgroundUnknown => "codex_background_unknown",
        CodexChildPending => "codex_child_pending",
        RecheckWitness => "witness_recheck_failed",
        RecheckNonce => "nonce_recheck_failed",
        RecheckBinding => "binding_recheck_failed",
        RecheckRecordUnavailable => "record_time_recheck_unavailable",
        RecheckRecordAdvanced => "record_time_recheck_advanced",
        RecheckRecordRegressed => "record_time_recheck_regressed",
    }
    pub fn as_str(self) -> &'static str
);

use IdleCleanupRefusal::*;

fn require(proven: bool, why: IdleCleanupRefusal) -> Result<(), IdleCleanupRefusal> {
    proven.then_some(()).ok_or(why)
}

use crate::services::session_host::{
    HostKind, InteractiveSessionHost, idle_cleanup::HostedIdleGuard, traits::ServerProbe,
};
use crate::services::tui_prompt_dedupe::{TuiRuntimeBinding, binding_events::SourceId};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

#[derive(PartialEq, Eq)]
struct Evidence {
    marker: binding_context::SpawnNonceMarker,
    context: Option<binding_context::BindingContext>,
    binding: Option<TuiRuntimeBinding>,
    pin: Option<SourceId>,
    files: Vec<Option<(SystemTime, u64)>>,
}

impl Evidence {
    fn observe(record: &HostedExecution) -> Self {
        let (owner, nonce) = (&record.owner, &record.execution_nonce);
        let session = &owner.logical_key;
        let context = binding_context::execution_context(&owner.provider, nonce).ok();
        let binding = runtime_binding_for_tmux_session(session);
        let pin = context
            .as_ref()
            .filter(|_| owner.provider == "claude")
            .and_then(|context| context.channel_id)
            .and_then(|channel| {
                binding_context::current_transcript_pin("claude", session, channel, nonce)
            })
            .map(|(_, pin)| pin);
        let pinned = pin.iter().map(|pin| pin.path.as_path());
        let bound = binding.iter().flat_map(|binding| {
            [binding.output_path.as_str(), binding.relay_output_path()].map(Path::new)
        });
        let files = pinned
            .chain(bound)
            .map(|path| {
                let meta = path.metadata().ok()?;
                Some((meta.modified().ok()?, meta.len()))
            })
            .collect();
        Self {
            marker: binding_context::observe_spawn_nonce_marker(session),
            context,
            binding,
            pin,
            files,
        }
    }
}

struct Refusal {
    guard: HostedIdleGuard,
    evidence: Evidence,
    why: IdleCleanupRefusal,
    delay: Duration,
    until: Instant,
}

const FIRST_DELAY: Duration = Duration::from_secs(10 * 60);
const MAX_DELAY: Duration = Duration::from_secs(60 * 60);
static REFUSALS: LazyLock<Mutex<HashMap<String, Refusal>>> = LazyLock::new(Default::default);

fn refusals() -> MutexGuard<'static, HashMap<String, Refusal>> {
    REFUSALS.lock().unwrap_or_else(PoisonError::into_inner)
}

impl HostedIdleGuard {
    pub async fn retry_deferred(&self, alive: fn(&HostedExecution) -> bool) -> bool {
        let session = &self.record.owner.logical_key;
        let waits = refusals()
            .get(session)
            .is_some_and(|last| last.guard == *self && Instant::now() < last.until);
        if !waits {
            return false;
        }
        let guard = self.clone();
        tokio::task::spawn_blocking(move || {
            let record = &guard.record;
            let evidence = Evidence::observe(record);
            alive(record)
                && refusals()
                    .get(&record.owner.logical_key)
                    .is_some_and(|last| last.guard == guard && last.evidence == evidence)
        })
        .await
        .unwrap_or(false)
    }

    pub fn prove_before_close(&self) -> Result<(), IdleCleanupRefusal> {
        let evidence = Evidence::observe(&self.record);
        let result = self.idle_execution(&evidence);
        let now = Instant::now();
        let mut refusals = refusals();
        refusals.retain(|_, last| last.until + MAX_DELAY > now);
        let session = &self.record.owner.logical_key;
        let previous = refusals.remove(session);
        let Err(why) = result else { return result };
        if why.needs_fresh_probe() {
            return result;
        }
        let (delay, until) = previous
            .filter(|last| last.guard == *self && last.evidence == evidence && last.why == why)
            .map_or((FIRST_DELAY, now + FIRST_DELAY), |last| {
                if now < last.until {
                    return (last.delay, last.until);
                }
                let delay = (last.delay * 2).min(MAX_DELAY);
                (delay, now + delay)
            });
        let refusal = Refusal {
            guard: self.clone(),
            evidence,
            why,
            delay,
            until,
        };
        refusals.insert(session.clone(), refusal);
        result
    }
}

impl IdleCleanupRefusal {
    fn needs_fresh_probe(self) -> bool {
        matches!(
            self,
            ClaudeBackgroundUnknown
                | CodexBackgroundUnknown
                | RecheckWitness
                | RecheckNonce
                | RecheckBinding
                | RecheckRecordUnavailable
                | RecheckRecordAdvanced
                | RecheckRecordRegressed
        )
    }
}

impl HostedIdleGuard {
    fn idle_execution(&self, evidence: &Evidence) -> Result<(), IdleCleanupRefusal> {
        let record = &self.record;
        let owner = &record.owner;
        let session = &owner.logical_key;
        let binding_context::SpawnNonceMarker::Known(marked) = &evidence.marker else {
            return Err(NonceMarker);
        };
        require(marked == &record.execution_nonce, NonceMarker)?;
        let provider = ProviderKind::from_str(&owner.provider).ok_or(Provider)?;
        let context = evidence.context.as_ref().ok_or(Context)?;
        let binding = evidence.binding.as_ref().ok_or(Binding)?;
        let path: &Path = match &evidence.pin {
            Some(pin) => &pin.path,
            None if binding.runtime_kind == RuntimeHandoffKind::CodexTui => {
                Path::new(&binding.output_path)
            }
            None => Path::new(binding.relay_output_path()),
        };
        let latest = || tui_turn_state::latest_provider_record_unix_nanos(&provider, path);
        let last = latest().ok_or(Record)?;
        let at = record.location.as_ref().ok_or(Witness)?;
        let kind = HostKind::from_persisted(&at.host).ok_or(Witness)?;
        let host = ServerProbe(kind, Some(Path::new(&at.socket_addr)));
        let server = || host.server_witness().ok();
        let witness = server().ok_or(Witness)?;
        require(context.tmux_session == *session, Session)?;
        require(context.owner_runtime_root == owner.runtime_root, Root)?;
        let channel = context.channel_id.map(|id| id.to_string());
        require(channel.as_ref() == Some(&owner.channel_id), Channel)?;
        let quiet = chrono::Utc::now() - chrono::DateTime::from_timestamp_nanos(last);
        let minutes = i64::try_from(self.minutes()).unwrap_or(i64::MAX);
        require(quiet.num_minutes() >= minutes, TooRecent)?;
        let pending = match (&provider, binding.runtime_kind) {
            (ProviderKind::Claude, RuntimeHandoffKind::ClaudeTui) => {
                let (background, schedule) = activity::work_for_idle_cleanup(session);
                match background {
                    Background::Unknown(reason) => {
                        tracing::warn!(session, reason, "claude_background_unknown");
                        return Err(ClaudeBackgroundUnknown);
                    }
                    _ if schedule.holds(quiet, chrono::Utc::now()) => {
                        return Err(ClaudeSchedulePending);
                    }
                    Background::ChildPending => Some(ClaudeChildPending),
                    Background::Clear => None,
                }
            }
            (ProviderKind::Codex, RuntimeHandoffKind::CodexTui) => {
                use crate::services::session_host::{HostLiveness, registry::process_liveness};
                let expected = record.expected.as_ref().ok_or(CodexBackgroundUnknown)?;
                let process = &expected.provider_process;
                let busy = crate::services::process::tree::has_command_session(process.pid)
                    .map_err(|_| CodexBackgroundUnknown)?;
                require(
                    process_liveness(process) == HostLiveness::Live,
                    CodexBackgroundUnknown,
                )?;
                busy.then_some(CodexChildPending)
            }
            _ => return Err(RuntimeKind),
        };
        if let Some(reason) = pending {
            let idle = quiet.min(chrono::Utc::now() - self.seen).num_minutes();
            let limit = crate::config::session_idle().close_minutes;
            require(
                self.finished_routine() && idle >= 0 && idle as u64 >= limit,
                reason,
            )?;
        }
        require(server().as_ref() == Some(&witness), RecheckWitness)?;
        let observed = latest();
        let current = Evidence::observe(record);
        require(current.marker == evidence.marker, RecheckNonce)?;
        require(
            current.binding == evidence.binding
                && current.pin == evidence.pin
                && current.context == evidence.context,
            RecheckBinding,
        )?;
        let unchanged = provider != ProviderKind::Claude || current.files == evidence.files;
        match observed {
            Some(now) if now == last && unchanged => Ok(()),
            Some(now) if now >= last => Err(RecheckRecordAdvanced),
            Some(_) => Err(RecheckRecordRegressed),
            None => Err(RecheckRecordUnavailable),
        }
    }
}

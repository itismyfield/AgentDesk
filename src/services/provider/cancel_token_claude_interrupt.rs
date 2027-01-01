use super::CancelToken;
use super::cancel_token_cleanup::authority::{self, KillAuthorization, SessionKillGuard};
use crate::domain::provider::ProviderKind;
use crate::services::agent_protocol::{codex_payload_turn_id, same_codex_turn};
use serde_json::Value;
use std::fs::File;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostedSubmission {
    Unsubmitted,
    Submitted,
    Unknown,
}

pub struct HostedInterruptState {
    pub owner: crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    pub submission: Mutex<super::hosted_before_start::HostedInputState>,
    pub user_stop: AtomicBool,
    pub stop_sent: std::sync::OnceLock<std::time::Instant>,
    pub unanswered_stop: std::sync::OnceLock<(u64, u64)>,
    pub release_unanswered: std::sync::OnceLock<ReleaseUnanswered>,
    pub turn_start: std::sync::OnceLock<HostedTurnStart>,
    pub(crate) own_start: Mutex<OwnStart>,
}

pub type LateStop = Box<dyn Fn() + Send>;
pub type ReleaseUnanswered = Box<dyn Fn() + Send + Sync>;

pub(crate) enum OwnStart {
    Unseen(Option<LateStop>),
    Seen {
        progress: u64,
        retry: Option<(LateStop, u64)>,
        turn_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HostedTurnStart {
    pub execution_nonce: String,
    pub source: std::path::PathBuf,
    pub file: Option<(u64, u64)>,
    pub offset: u64,
    pub prior_turn: Option<String>,
    pub submitted_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl HostedInterruptState {
    pub fn execution_nonce<'a>(
        &'a self,
        input: &'a super::hosted_before_start::HostedInputState,
    ) -> Option<&'a str> {
        let start = self
            .turn_start
            .get()
            .map(|turn| turn.execution_nonce.as_str());
        let submitted = input.execution.as_deref();
        if start.zip(submitted).is_some_and(|(a, b)| a != b) {
            return None;
        }
        start.or(submitted).filter(|nonce| !nonce.is_empty())
    }

    pub fn record_turn_start(&self, start: HostedTurnStart) -> bool {
        match self.turn_start.set(start) {
            Ok(()) => true,
            Err(start) => self.turn_start.get() == Some(&start),
        }
    }

    pub fn arm_late_stop(&self, stop: LateStop) -> bool {
        match &mut *self.own_start.lock().unwrap_or_else(|e| e.into_inner()) {
            OwnStart::Unseen(armed) => {
                armed.get_or_insert(stop);
                true
            }
            OwnStart::Seen { .. } => false,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn own_start_observed_for_test(&self, progress: u64, turn_id: &str) {
        self.own_start_observed(progress, turn_id)
    }

    pub(crate) fn own_start_observed(&self, progress: u64, turn_id: &str) {
        let mut slot = self.own_start.lock().unwrap_or_else(|e| e.into_inner());
        let run = match &mut *slot {
            OwnStart::Unseen(armed) => {
                let armed = armed.take();
                *slot = OwnStart::Seen {
                    progress,
                    retry: None,
                    turn_id: turn_id.to_owned(),
                };
                armed
            }
            OwnStart::Seen {
                progress: seen,
                retry,
                ..
            } => {
                *seen = (*seen).max(progress);
                match retry {
                    Some((_, after)) if progress > *after => retry.take().map(|(stop, _)| stop),
                    _ => None,
                }
            }
        };
        drop(slot);
        if let Some(stop) = run {
            stop();
        }
    }

    pub fn seen_progress(&self) -> Option<u64> {
        match &*self.own_start.lock().unwrap_or_else(|e| e.into_inner()) {
            OwnStart::Seen { progress, .. } => Some(*progress),
            OwnStart::Unseen(_) => None,
        }
    }

    pub fn seen_turn_id(&self) -> Option<String> {
        match &*self.own_start.lock().unwrap_or_else(|e| e.into_inner()) {
            OwnStart::Seen { turn_id, .. } => Some(turn_id.clone()),
            OwnStart::Unseen(_) => None,
        }
    }

    pub fn retry_late_stop(&self, stop: LateStop, after: u64) -> bool {
        if let OwnStart::Seen {
            retry, progress, ..
        } = &mut *self.own_start.lock().unwrap_or_else(|e| e.into_inner())
        {
            if *progress > after {
                return false;
            }
            retry.get_or_insert((stop, after));
        }
        true
    }

    pub fn retry_on_activity(&self, active: impl FnOnce(&str) -> bool) {
        let id = match &*self.own_start.lock().unwrap_or_else(|e| e.into_inner()) {
            OwnStart::Seen {
                retry: Some(_),
                turn_id,
                ..
            } => turn_id.clone(),
            _ => return,
        };
        if !active(&id) {
            return;
        }
        let run = match &mut *self.own_start.lock().unwrap_or_else(|e| e.into_inner()) {
            OwnStart::Seen { retry, .. } => retry.take(),
            _ => None,
        };
        if let Some((stop, _)) = run {
            stop();
        }
    }
}

impl HostedTurnStart {
    pub fn at_end_of(
        execution_nonce: &str,
        source: &std::path::Path,
        submitted_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Self {
        let meta = std::fs::metadata(source).ok();
        Self {
            execution_nonce: execution_nonce.to_owned(),
            source: source.to_owned(),
            file: meta.as_ref().and_then(file_identity),
            offset: meta.map_or(0, |meta| meta.len()),
            prior_turn: None,
            submitted_at,
        }
    }

    pub fn codex_own_turn(&self) -> Result<CodexOwnTurn, OwnTurnRead> {
        use std::io::{BufRead, Seek};
        let mut file = std::fs::File::open(&self.source).map_err(|_| OwnTurnRead::Unreadable)?;
        let opened = file.metadata().ok();
        if self.file.is_some() && opened.as_ref().and_then(file_identity) != self.file {
            return Err(OwnTurnRead::Foreign);
        }
        file.seek(std::io::SeekFrom::Start(self.offset))
            .map_err(|_| OwnTurnRead::Unreadable)?;
        let mut prior = self.file.and(self.prior_turn.clone());
        let mut reader = std::io::BufReader::new(file);
        let (mut line, mut offset) = (Vec::new(), self.offset);
        loop {
            line.clear();
            let read = reader
                .read_until(b'\n', &mut line)
                .map_err(|_| OwnTurnRead::Unreadable)?;
            if read == 0 {
                return Err(OwnTurnRead::NotYet);
            }
            if !line.ends_with(b"\n") {
                return Err(OwnTurnRead::Unreadable);
            }
            let record: Value =
                serde_json::from_slice(&line).map_err(|_| OwnTurnRead::Unreadable)?;
            let payload = &record["payload"];
            let kind = payload["type"].as_str().unwrap_or("");
            match record["type"].as_str() {
                Some("event_msg") if skip_prior_codex_end(&mut prior, payload) => {}
                Some("event_msg") if kind == "task_started" => {
                    let turn_id = codex_payload_turn_id(payload)
                        .ok_or(OwnTurnRead::Foreign)?
                        .to_owned();
                    return Ok(CodexOwnTurn {
                        started_at: offset,
                        turn_id,
                    });
                }
                Some("event_msg") if matches!(kind, "task_complete" | "turn_aborted") => {
                    return Err(OwnTurnRead::Foreign);
                }
                Some("response_item") if codex_turn_content(payload) => {
                    return Err(OwnTurnRead::Foreign);
                }
                _ => {}
            }
            offset += read as u64;
        }
    }
}

pub(crate) fn skip_prior_codex_end(prior: &mut Option<String>, payload: &Value) -> bool {
    let end = payload["type"] == "task_complete" || payload["type"] == "turn_aborted";
    end && same_codex_turn(prior.as_deref(), codex_payload_turn_id(payload))
        && prior.take().is_some()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexOwnTurn {
    pub started_at: u64,
    pub turn_id: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum OwnTurnRead {
    Unreadable,
    NotYet,
    Foreign,
}

fn codex_turn_content(payload: &serde_json::Value) -> bool {
    match payload["type"].as_str().unwrap_or("") {
        "message" => payload["role"].as_str() == Some("assistant"),
        "function_call" | "custom_tool_call" | "tool_search_call" | "reasoning" => true,
        "function_call_output" | "custom_tool_call_output" | "tool_search_output" => true,
        _ => false,
    }
}

pub(crate) fn opened_file_identity(
    source: Option<&crate::services::cluster::stream_relay::SourceFileIdentity>,
) -> (u64, u64) {
    #[cfg(unix)]
    if let Some(crate::services::cluster::stream_relay::SourceFileIdentity::Unix { dev, ino }) =
        source
    {
        return (*dev, *ino);
    }
    let _ = source;
    (0, 0)
}

#[cfg(unix)]
fn file_identity(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_identity(_: &std::fs::Metadata) -> Option<(u64, u64)> {
    None
}

impl CancelToken {
    pub(crate) fn codex_prior_at(&self, file: &File, offset: u64) -> Option<String> {
        let interrupt = self.hosted_interrupt_state()?;
        let start = interrupt.turn_start.get()?;
        let identity = file_identity(&file.metadata().ok()?)?;
        if start.offset == offset && start.file == Some(identity) {
            start.prior_turn.clone()
        } else {
            None
        }
    }

    pub fn turn_nonce(&self) -> Option<&str> {
        self.turn_nonce.as_deref()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn prepare_hosted_interrupt(
        &self,
        provider: ProviderKind,
        owner: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    ) -> Arc<HostedInterruptState> {
        let state = self.try_prepare_hosted_interrupt(provider, owner);
        state.expect("a test turn takes its Hosted stop state")
    }

    pub fn try_prepare_hosted_interrupt(
        &self,
        provider: ProviderKind,
        owner: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    ) -> Option<Arc<HostedInterruptState>> {
        let mut slot = self
            .hosted_interrupt
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(state) = slot.as_ref() {
            return (state.owner == *owner).then(|| state.clone());
        }
        let cancelled = self.cancelled.load(Ordering::Acquire);
        if cancelled {
            return None;
        }
        let state = Arc::new(HostedInterruptState {
            owner: owner.clone(),
            submission: Mutex::new(super::hosted_before_start::HostedInputState::default()),
            user_stop: AtomicBool::new(false),
            stop_sent: std::sync::OnceLock::new(),
            unanswered_stop: std::sync::OnceLock::new(),
            release_unanswered: std::sync::OnceLock::new(),
            turn_start: std::sync::OnceLock::new(),
            own_start: Mutex::new(OwnStart::Unseen(None)),
        });
        self.bind_interrupt_session(provider, &owner.logical_key);
        *slot = Some(state.clone());
        Some(state)
    }

    pub fn hosted_interrupt_state(&self) -> Option<Arc<HostedInterruptState>> {
        self.hosted_interrupt
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[derive(Clone)]
pub enum StopCancel {
    NotCurrent,
    AlreadyStopping(Arc<CancelToken>),
    Published(Arc<CancelToken>),
    Hosted(Arc<CancelToken>),
}

impl StopCancel {
    pub fn decide(token: Option<Arc<CancelToken>>, reason: String) -> Self {
        let Some(token) = token else {
            return Self::NotCurrent;
        };
        let native_admission = token.native_stop.admit();
        let settled = hosted_stop_settlement_available();
        let slot = settled.then(|| {
            token
                .hosted_interrupt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        });
        if token.cancelled.load(Ordering::Relaxed) {
            return Self::AlreadyStopping(token.clone());
        }
        if slot.as_ref().is_some_and(|slot| slot.is_some()) {
            return Self::Hosted(token.clone());
        }
        #[cfg(test)]
        run_decide_hook();
        token.publish_cancel(reason);
        #[cfg(test)]
        run_publish_hook();
        drop(slot);
        drop(native_admission);
        Self::Published(token)
    }
}

#[cfg(test)]
fn run_decide_hook() {
    DECIDE_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow().as_ref() {
            hook();
        }
    });
}

#[cfg(test)]
fn run_publish_hook() {
    PUBLISH_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow().as_ref() {
            hook();
        }
    });
}

pub fn hosted_stop_settlement_available() -> bool {
    #[cfg(all(any(test, feature = "test-support"), unix))]
    if !HOSTED_SETTLEMENT_OVERRIDE.with(|value| value.get()) {
        return false;
    }
    cfg!(unix)
}

pub fn session_cancel_enabled() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(enabled) = HOSTED_CANCEL_OVERRIDE.with(|value| value.get()) {
        return enabled && hosted_stop_settlement_available();
    }
    let enabled = cfg!(unix)
        && crate::config_live_reload::current()
            .is_some_and(|config| config.runtime.session_cancel_enabled != Some(false));
    if enabled && !hosted_stop_settlement_available() {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                event = "hosted_stop_settlement_unavailable",
                "hosted stop settlement not available; Escape disabled"
            );
        }
        return false;
    }
    enabled
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static HOSTED_CANCEL_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    #[cfg(unix)]
    pub static HOSTED_SETTLEMENT_OVERRIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

#[cfg(test)]
thread_local! {
    static DECIDE_HOOK: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
    static PUBLISH_HOOK: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
}

pub struct ClaudeInterruptDeliveryGuard<'a> {
    token: &'a CancelToken,
    _session: SessionKillGuard,
}

impl ClaudeInterruptDeliveryGuard<'_> {
    pub fn commit_success<R, E>(self, outcome: Result<R, E>) -> Result<R, E> {
        if outcome.is_ok() {
            self.token
                .claude_interrupt_claim
                .store(2, Ordering::Release);
        }
        outcome
    }
}

impl CancelToken {
    #[cfg(any(test, feature = "test-support"))]
    pub fn bind_claude_tmux_session(&self, tmux_session_name: &str) {
        self.bind_interrupt_session(ProviderKind::Claude, tmux_session_name);
    }
    pub(crate) fn bind_interrupt_session(&self, provider: ProviderKind, tmux_session_name: &str) {
        let tmux_session_name = tmux_session_name.trim();
        if tmux_session_name.is_empty() {
            return;
        }
        let Some(binding) = authority::publish(
            provider,
            tmux_session_name,
            self.claude_interrupt_generation,
        ) else {
            return;
        };
        *self
            .tmux_binding
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(binding);
    }

    pub fn lock_current_interrupt_session(
        &self,
        provider: ProviderKind,
        tmux_session_name: &str,
    ) -> Option<ClaudeInterruptDeliveryGuard<'_>> {
        let binding = self
            .tmux_binding
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let matches_requested_name = match binding.as_ref() {
            Some(authority::TmuxBinding::Published { key, .. }) => {
                *key == authority::SessionKey::new(provider, tmux_session_name.trim())
            }
            _ => false,
        };
        if !matches_requested_name {
            return None;
        }
        match authority::authorize(binding.as_ref()) {
            KillAuthorization::Current(session) => Some(ClaudeInterruptDeliveryGuard {
                token: self,
                _session: session,
            }),
            KillAuthorization::Unregistered | KillAuthorization::Stale { .. } => None,
        }
    }

    pub fn tmux_session_name(&self) -> Option<String> {
        self.tmux_binding
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .map(|binding| binding.name().to_string())
    }

    pub fn claim_claude_interrupt(&self) -> bool {
        self.claude_interrupt_claim
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn release_claude_interrupt_claim(&self) -> bool {
        self.claude_interrupt_claim
            .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn claude_interrupt_generation(&self) -> u64 {
        self.claude_interrupt_generation
    }
}

#[cfg(test)]
#[path = "claude_interrupt_tests.rs"]
mod tests;

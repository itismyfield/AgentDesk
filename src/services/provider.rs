use crate::services::provider::cancel_token_cleanup::target::CapturedProcess;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

pub mod cancel_token_claude_interrupt;
pub mod cancel_token_cleanup;
mod cancel_watchdog;
pub(crate) mod channel_rules;
pub mod herdr_before_start;
pub mod native_stop;
mod output_reader;
mod registry;
pub mod restart_report_env;
mod runtime;
pub mod session_probe;
pub mod session_prompt;
pub mod session_source;
pub use output_reader::herdr_provider_terminal_only;
pub use output_reader::poll_output_file_until_result;
#[cfg(any(test, feature = "test-support"))]
pub mod read_fault;
pub use registry::{
    ProviderCatalogEntry, ProviderExecutionAdapter, ProviderReadinessAdapter,
    ProviderRegistryEntry, StreamJsonDialectId, intern_provider_id, provider_registry,
    public_provider_catalog, supported_provider_ids,
};
pub use session_probe::SessionProbe;

pub use crate::domain::provider::naming::parse_thread_channel_name;
pub use crate::domain::provider::{ProviderCapabilities, ProviderDefaultBehavior, ProviderKind};
pub use runtime::{
    ProviderRuntimeExt, ProviderRuntimeProbe, probe_provider_login, provider_login_args,
};

pub use crate::domain::session_identity::naming::parse_provider_and_channel_from_tmux_name;

pub fn is_readonly_tool_policy(allowed_tools: Option<&[String]>) -> bool {
    let Some(allowed_tools) = allowed_tools.filter(|tools| !tools.is_empty()) else {
        return false;
    };

    allowed_tools.iter().all(|tool| {
        matches!(
            tool.trim().to_ascii_lowercase().as_str(),
            "read" | "grep" | "glob"
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CancelSource {
    ExplicitStop,
    SessionTeardown,
    WatchdogTimeout,
    Other,
}

impl CancelSource {
    pub fn as_label(self) -> &'static str {
        match self {
            CancelSource::ExplicitStop => "explicit_stop",
            CancelSource::SessionTeardown => "session_teardown",
            CancelSource::WatchdogTimeout => "watchdog_timeout",
            CancelSource::Other => "other",
        }
    }

    pub fn classify(label: &str) -> Self {
        let lower = label.to_ascii_lowercase();
        if lower.contains("watchdog") {
            return CancelSource::WatchdogTimeout;
        }
        if lower.contains("teardown") || lower.contains("shutdown") || lower.contains("restart") {
            return CancelSource::SessionTeardown;
        }
        if lower.contains("explicit_stop") || lower.contains("user_cancel") {
            return CancelSource::ExplicitStop;
        }
        CancelSource::Other
    }
}

pub struct CancelToken {
    pub input_created_at: std::time::Instant,
    pub cancelled: AtomicBool,
    pub(crate) prompt_capture: std::sync::OnceLock<std::sync::Arc<session_prompt::Capture>>,
    child_pid: Mutex<Option<CapturedProcess>>,
    child_pid_generation: AtomicU64,
    child_exited: tokio::sync::watch::Sender<u64>,
    cancel_source: Mutex<Option<String>>,
    cancel_source_kind: Mutex<Option<CancelSource>>,
    cancellation_publication: Mutex<()>,
    #[allow(dead_code)]
    pub ssh_cancel: Mutex<Option<std::sync::Arc<AtomicBool>>>,
    pub tmux_binding: Mutex<Option<cancel_token_cleanup::authority::TmuxBinding>>,
    completion_cleanup: AtomicBool,
    claude_interrupt_claim: AtomicU8,
    claude_interrupt_generation: u64,
    turn_nonce: Option<String>,
    herdr_interrupt:
        Mutex<Option<std::sync::Arc<cancel_token_claude_interrupt::HerdrInterruptState>>>,
    pub native_stop: native_stop::State,
    #[cfg(any(test, feature = "test-support"))]
    pub pid_kill_claim: AtomicU8,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) pid_kill_claim: AtomicU8,
    termination_requested: AtomicBool,
}

impl CancelToken {
    pub fn for_input(created_at: std::time::Instant) -> Self {
        Self {
            input_created_at: created_at,
            ..Self::new()
        }
    }

    pub fn new() -> Self {
        Self::with_turn_nonce(Some(uuid::Uuid::new_v4().to_string()))
    }

    pub fn from_persisted_turn_nonce(turn_nonce: Option<String>) -> Self {
        Self::with_turn_nonce(turn_nonce.filter(|nonce| !nonce.is_empty()))
    }

    fn with_turn_nonce(turn_nonce: Option<String>) -> Self {
        static NEXT_CLAUDE_INTERRUPT_GENERATION: AtomicU64 = AtomicU64::new(1);

        Self {
            input_created_at: std::time::Instant::now(),
            cancelled: AtomicBool::new(false),
            prompt_capture: std::sync::OnceLock::new(),
            child_pid: Mutex::new(None),
            child_pid_generation: AtomicU64::new(0),
            child_exited: tokio::sync::watch::Sender::new(0),
            cancel_source: Mutex::new(None),
            cancel_source_kind: Mutex::new(None),
            cancellation_publication: Mutex::new(()),
            ssh_cancel: Mutex::new(None),
            tmux_binding: Mutex::new(None),
            completion_cleanup: AtomicBool::new(false),
            claude_interrupt_claim: AtomicU8::new(0),
            claude_interrupt_generation: NEXT_CLAUDE_INTERRUPT_GENERATION
                .fetch_add(1, Ordering::Relaxed),
            turn_nonce,
            herdr_interrupt: Mutex::new(None),
            native_stop: Default::default(),
            pid_kill_claim: AtomicU8::new(0),
            termination_requested: AtomicBool::new(false),
        }
    }

    pub fn mark_completion_cleanup(&self) {
        let _publication = self
            .cancellation_publication
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.completion_cleanup.store(true, Ordering::Release);
    }

    pub fn is_completion_cleanup(&self) -> bool {
        self.completion_cleanup.load(Ordering::Acquire)
    }

    pub fn store_child_pid(&self, pid: u32) {
        let captured = CapturedProcess::capture(pid);
        let mut child = self.child_pid.lock().unwrap_or_else(|e| e.into_inner());
        self.child_pid_generation.fetch_add(1, Ordering::Relaxed);
        *child = Some(captured);
    }

    pub fn child_pid_value(&self) -> Option<u32> {
        self.child_pid
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|process| process.pid))
    }

    pub fn captured_child_process(&self) -> Option<CapturedProcess> {
        self.child_pid.lock().ok().and_then(|guard| guard.clone())
    }

    pub(crate) fn try_reap_child(
        &self,
        child: &mut std::process::Child,
        generation: u64,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        let mut published = match self.child_pid.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
        };
        let status = child.try_wait()?;
        if status.is_some()
            && self.child_pid_generation.load(Ordering::Relaxed) == generation
            && published
                .as_ref()
                .is_some_and(|target| target.pid == child.id())
        {
            *published = None;
            self.note_child_exit(generation);
        }
        Ok(status)
    }

    pub(crate) fn child_reap_generation(&self) -> u64 {
        self.child_pid_generation.load(Ordering::Relaxed)
    }

    pub(crate) fn note_child_exit(&self, generation: u64) {
        self.child_exited.send_if_modified(|latest| {
            if generation <= *latest {
                return false;
            }
            *latest = generation;
            true
        });
    }

    pub fn child_exit_watch(&self) -> Option<(u64, tokio::sync::watch::Receiver<u64>)> {
        let generation = self.child_reap_generation();
        (generation != 0 && self.unhosted_child())
            .then(|| (generation, self.child_exited.subscribe()))
    }

    pub fn child_exit_matches(&self, generation: u64) -> bool {
        self.unhosted_child()
            && self.child_reap_generation() == generation
            && *self.child_exited.borrow() == generation
    }

    fn unhosted_child(&self) -> bool {
        self.herdr_interrupt_state().is_none() && self.tmux_session_name().is_none()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn store_child_process_for_test(&self, process: CapturedProcess) {
        let mut child = self.child_pid.lock().unwrap_or_else(|e| e.into_inner());
        self.child_pid_generation.fetch_add(1, Ordering::Relaxed);
        *child = Some(process);
    }

    #[cfg(test)]
    pub(crate) fn store_child_pid_without_identity_for_test(&self, pid: u32) {
        self.store_child_process_for_test(CapturedProcess {
            pid,
            identity: None,
        });
    }

    pub(crate) fn clear_child_pid(&self) {
        *self.child_pid.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn cancel_with_tmux_cleanup(&self) {
        let _ = self.request_cleanup(cancel_token_cleanup::executor::CleanupRequest {
            cancel_source: "tmux_cleanup".to_string(),
            intent: cancel_token_cleanup::executor::TmuxCleanupIntent::CleanupSession,
            termination_reason: None,
            hard_stop_target: None,
        });
    }

    fn set_cancel_source_if_absent_locked(&self, source: impl Into<String>) {
        let label = source.into();
        let classified = CancelSource::classify(&label);
        let mut kind = self
            .cancel_source_kind
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut current_label = self.cancel_source.lock().unwrap_or_else(|e| e.into_inner());
        if current_label.is_none() {
            *current_label = Some(label);
            if kind.is_none() {
                *kind = Some(classified);
            }
        }
    }

    fn set_cancel_source_locked(&self, source: impl Into<String>) {
        let label = source.into();
        let classified = CancelSource::classify(&label);
        let mut kind = self
            .cancel_source_kind
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut current_label = self.cancel_source.lock().unwrap_or_else(|e| e.into_inner());
        if kind.is_none()
            || (*kind == Some(CancelSource::Other) && classified != CancelSource::Other)
        {
            *kind = Some(classified);
        }
        *current_label = Some(label);
    }

    pub fn set_cancel_source_kind(&self, kind: CancelSource) {
        let _publication = self
            .cancellation_publication
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.set_cancel_source_kind_transactional(kind, |_| {});
    }

    pub(crate) fn with_live_admission<R>(&self, admit: impl FnOnce() -> R) -> Option<R> {
        let publication = self
            .cancellation_publication
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let admitted = (!self.cancelled.load(Ordering::Acquire)).then(admit);
        drop(publication);
        admitted
    }

    pub fn publish_cancel(&self, source: impl Into<String>) {
        let _publication = self
            .cancellation_publication
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.set_cancel_source_locked(source);
        self.cancelled.store(true, Ordering::Release);
    }

    pub(crate) fn publish_cancel_if_source_absent(&self, source: impl Into<String>) {
        let _publication = self
            .cancellation_publication
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.set_cancel_source_if_absent_locked(source);
        self.cancelled.store(true, Ordering::Release);
    }

    fn set_cancel_source_kind_transactional(
        &self,
        kind: CancelSource,
        after_kind_write: impl FnOnce(&Self),
    ) {
        let mut current_kind = self
            .cancel_source_kind
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut label = self.cancel_source.lock().unwrap_or_else(|e| e.into_inner());
        let replace_provisional_cleanup_label =
            *current_kind == Some(CancelSource::Other) && label.as_deref() == Some("tmux_cleanup");
        *current_kind = Some(kind);
        after_kind_write(self);
        if label.is_none() || replace_provisional_cleanup_label {
            *label = Some(kind.as_label().to_string());
        }
    }

    #[cfg(test)]
    fn set_cancel_source_kind_with_interleaving(
        &self,
        kind: CancelSource,
        after_kind_write: impl FnOnce(&Self),
    ) {
        self.set_cancel_source_kind_transactional(kind, after_kind_write);
    }

    pub fn cancel_source(&self) -> Option<String> {
        self.cancel_source
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn cancel_source_kind(&self) -> Option<CancelSource> {
        *self
            .cancel_source_kind
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
}

pub fn cancel_requested(token: Option<&CancelToken>) -> bool {
    token.is_some_and(|token| token.cancelled.load(Ordering::Relaxed))
}

pub fn register_child_pid(token: Option<&CancelToken>, child_pid: u32) {
    if let Some(token) = token {
        token.store_child_pid(child_pid);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOutputResult {
    Completed { offset: u64 },
    SessionDied { offset: u64 },
    Cancelled { offset: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowupResult {
    Delivered,
    RecreateSession { error: String },
}

#[cfg(test)]
#[path = "provider/provider_conformance_invariant_tests.rs"]
mod provider_conformance_invariant_tests;

const READY_FOR_INPUT_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const READY_FOR_INPUT_IDLE_MIN_PROBES: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadyForInputIdleState {
    None,
    FreshIdle,
    PostWorkIdleTimeout,
}

#[derive(Debug, Default, Clone)]
pub struct ReadyForInputIdleTracker {
    first_ready_at: Option<std::time::Instant>,
    consecutive_ready_probes: u32,
}

impl ReadyForInputIdleTracker {
    pub fn record_output(&mut self) {
        self.reset();
    }

    pub fn observe_idle_state(
        &mut self,
        output_ever_grew: bool,
        ready_for_input: bool,
        post_work_observed: bool,
        now: std::time::Instant,
    ) -> ReadyForInputIdleState {
        if !output_ever_grew || !ready_for_input {
            self.reset();
            return ReadyForInputIdleState::None;
        }

        if self.first_ready_at.is_none() {
            self.first_ready_at = Some(now);
        }
        self.consecutive_ready_probes += 1;

        let timed_out = now.duration_since(
            self.first_ready_at
                .expect("first_ready_at set above before elapsed check"),
        ) >= READY_FOR_INPUT_IDLE_TIMEOUT
            && self.consecutive_ready_probes >= READY_FOR_INPUT_IDLE_MIN_PROBES;

        if !timed_out {
            return ReadyForInputIdleState::None;
        }

        if post_work_observed {
            ReadyForInputIdleState::PostWorkIdleTimeout
        } else {
            ReadyForInputIdleState::FreshIdle
        }
    }

    fn reset(&mut self) {
        self.first_ready_at = None;
        self.consecutive_ready_probes = 0;
    }
}

fn codex_model_context_window(model: &str) -> Option<u64> {
    let cache_path = dirs::home_dir()?.join(".codex/models_cache.json");
    let data = std::fs::read_to_string(cache_path).ok()?;
    codex_context_window_from_cache(&data, model)
}

fn codex_context_window_from_cache(data: &str, model: &str) -> Option<u64> {
    let json: serde_json::Value = serde_json::from_str(data).ok()?;
    let models = json.get("models")?.as_array()?;

    let mut max_window: Option<u64> = None;
    for entry in models {
        let Some(window) = entry.get("context_window").and_then(|v| v.as_u64()) else {
            continue;
        };
        if !model.is_empty() && entry.get("slug").and_then(|s| s.as_str()) == Some(model) {
            return Some(window);
        }
        max_window = Some(max_window.map_or(window, |m| m.max(window)));
    }
    max_window
}

#[cfg(test)]
mod codex_context_window_tests {
    use super::{ProviderKind, ProviderRuntimeExt, codex_context_window_from_cache, runtime};
    use crate::domain::provider::CODEX_FALLBACK_CONTEXT_WINDOW;

    const CACHE: &str = r#"{
        "models": [
            { "slug": "gpt-5.1-codex", "context_window": 200000 },
            { "slug": "gpt-5.5-codex", "context_window": 272000 }
        ]
    }"#;

    #[test]
    fn exact_slug_match_returns_that_window() {
        assert_eq!(
            codex_context_window_from_cache(CACHE, "gpt-5.5-codex"),
            Some(272_000)
        );
        assert_eq!(
            codex_context_window_from_cache(CACHE, "gpt-5.1-codex"),
            Some(200_000)
        );
    }

    #[test]
    fn cache_present_with_unknown_slug_returns_max_of_cache() {
        assert_eq!(
            codex_context_window_from_cache(CACHE, "gpt-6-codex-future"),
            Some(272_000)
        );
    }

    #[test]
    fn cache_present_with_empty_slug_returns_max_of_cache() {
        assert_eq!(codex_context_window_from_cache(CACHE, ""), Some(272_000));
    }

    #[test]
    fn blank_slug_entry_never_exact_matches_empty_model() {
        const CACHE_WITH_BLANK_SLUG: &str = r#"{
            "models": [
                { "slug": "", "context_window": 8000 },
                { "slug": "gpt-5.5-codex", "context_window": 272000 }
            ]
        }"#;
        assert_eq!(
            codex_context_window_from_cache(CACHE_WITH_BLANK_SLUG, ""),
            Some(272_000)
        );
        assert_eq!(
            codex_context_window_from_cache(CACHE_WITH_BLANK_SLUG, "gpt-x"),
            Some(272_000)
        );
        assert_eq!(
            codex_context_window_from_cache(CACHE_WITH_BLANK_SLUG, "gpt-5.5-codex"),
            Some(272_000)
        );
    }

    #[test]
    fn empty_or_unparseable_cache_returns_none() {
        assert_eq!(
            codex_context_window_from_cache(r#"{"models": []}"#, "anything"),
            None
        );
        assert_eq!(
            codex_context_window_from_cache(r#"{"models": []}"#, ""),
            None
        );
        assert_eq!(codex_context_window_from_cache("not json", "x"), None);
        assert_eq!(codex_context_window_from_cache("not json", ""), None);
        assert_eq!(codex_context_window_from_cache("{}", "x"), None);
        assert_eq!(codex_context_window_from_cache("{}", ""), None);
    }

    #[test]
    fn resolve_falls_back_to_documented_constant_when_cache_unusable() {
        assert_eq!(codex_context_window_from_cache("not json", ""), None);
        assert_eq!(
            codex_context_window_from_cache("not json", "gpt-5.5-codex"),
            None
        );

        assert_eq!(
            runtime::resolve_context_window_with(&ProviderKind::Codex, None),
            CODEX_FALLBACK_CONTEXT_WINDOW
        );

        assert_eq!(
            ProviderKind::Codex.default_context_window(),
            CODEX_FALLBACK_CONTEXT_WINDOW
        );
        assert_eq!(
            runtime::resolve_context_window_with(&ProviderKind::Codex, Some(123_456)),
            123_456
        );
    }

    #[test]
    fn resolve_is_cache_first_for_none_and_some_consistently() {
        let none_resolved = ProviderKind::Codex.resolve_context_window(None);
        let empty_resolved = ProviderKind::Codex.resolve_context_window(Some(""));
        assert_eq!(none_resolved, empty_resolved);

        assert!(none_resolved > 0);
    }
}

#[cfg(test)]
mod cancel_token_tests {
    use super::{CancelSource, CancelToken, cancel_requested, register_child_pid};
    use std::sync::{Arc, Barrier};
    use std::thread;

    #[test]
    fn cancel_token_helpers_register_source_and_state() {
        let token = CancelToken::new();
        assert!(!cancel_requested(Some(&token)));
        assert!(!cancel_requested(None));
        assert_eq!(token.cancel_source(), None);

        register_child_pid(Some(&token), 4242);
        assert_eq!(token.child_pid_value(), Some(4242));
        assert_eq!(
            token.captured_child_process().map(|process| process.pid),
            Some(4242)
        );

        token.publish_cancel("watchdog_timeout");
        assert_eq!(token.cancel_source().as_deref(), Some("watchdog_timeout"));
        assert!(cancel_requested(Some(&token)));
    }

    #[test]
    fn cancel_source_classifies_known_labels() {
        assert_eq!(
            CancelSource::classify("routine_explicit_stop"),
            CancelSource::ExplicitStop
        );
        assert_eq!(
            CancelSource::classify("dcserver_restart"),
            CancelSource::SessionTeardown
        );
        assert_eq!(
            CancelSource::classify("watchdog_timeout"),
            CancelSource::WatchdogTimeout
        );
        assert_eq!(
            CancelSource::classify("unknown_label_xyz"),
            CancelSource::Other
        );
    }

    #[test]
    fn publish_cancel_populates_kind() {
        let token = CancelToken::new();
        assert_eq!(token.cancel_source_kind(), None);
        token.publish_cancel("explicit_stop");
        assert_eq!(
            token.cancel_source_kind(),
            Some(CancelSource::ExplicitStop),
            "publish_cancel should auto-classify into the enum"
        );

        let token = CancelToken::new();
        token.set_cancel_source_kind(CancelSource::SessionTeardown);
        token.publish_cancel("explicit_stop");
        assert_eq!(
            token.cancel_source_kind(),
            Some(CancelSource::SessionTeardown),
            "explicit set_cancel_source_kind must win over later free-form auto-classification"
        );
        assert_eq!(token.cancel_source().as_deref(), Some("explicit_stop"));
    }

    #[test]
    fn cleanup_adapter_preserves_existing_cancel_source_and_kind() {
        let token = CancelToken::new();
        token.publish_cancel("explicit_stop");
        token.set_cancel_source_kind(CancelSource::ExplicitStop);

        token.cancel_with_tmux_cleanup();

        assert_eq!(token.cancel_source().as_deref(), Some("explicit_stop"));
        assert_eq!(token.cancel_source_kind(), Some(CancelSource::ExplicitStop));
    }

    #[test]
    fn cleanup_adapter_populates_source_for_fresh_token() {
        let token = CancelToken::new();

        token.cancel_with_tmux_cleanup();

        assert_eq!(token.cancel_source().as_deref(), Some("tmux_cleanup"));
        assert_eq!(token.cancel_source_kind(), Some(CancelSource::Other));
    }

    #[test]
    fn concurrent_cleanup_cannot_downgrade_primary_cancel_source() {
        let token = Arc::new(CancelToken::new());
        token.publish_cancel("explicit_stop");
        let barrier = Arc::new(Barrier::new(3));
        let mut cleaners = Vec::new();
        for _ in 0..2 {
            let token = Arc::clone(&token);
            let barrier = Arc::clone(&barrier);
            cleaners.push(thread::spawn(move || {
                barrier.wait();
                token.cancel_with_tmux_cleanup();
            }));
        }
        barrier.wait();
        for cleaner in cleaners {
            cleaner.join().unwrap();
        }

        assert_eq!(token.cancel_source().as_deref(), Some("explicit_stop"));
        assert_eq!(token.cancel_source_kind(), Some(CancelSource::ExplicitStop));
    }

    #[test]
    fn cleanup_first_upgrades_to_specific_source() {
        let token = CancelToken::new();
        token.cancel_with_tmux_cleanup();
        token.publish_cancel("explicit_stop");

        assert_eq!(token.cancel_source().as_deref(), Some("explicit_stop"));
        assert_eq!(token.cancel_source_kind(), Some(CancelSource::ExplicitStop));
    }

    #[test]
    fn concurrent_cleanup_and_specific_source_never_leave_provisional_kind() {
        for cleanup_first in [true, false] {
            let token = Arc::new(CancelToken::new());
            let cleanup_ready = Arc::new(Barrier::new(2));
            let source_ready = Arc::new(Barrier::new(2));
            let cleanup_token = Arc::clone(&token);
            let cleanup_ready_for_thread = Arc::clone(&cleanup_ready);
            let source_ready_for_thread = Arc::clone(&source_ready);
            let cleanup = thread::spawn(move || {
                if cleanup_first {
                    cleanup_token.cancel_with_tmux_cleanup();
                    cleanup_ready_for_thread.wait();
                    source_ready_for_thread.wait();
                } else {
                    cleanup_ready_for_thread.wait();
                    source_ready_for_thread.wait();
                    cleanup_token.cancel_with_tmux_cleanup();
                }
            });
            let source_token = Arc::clone(&token);
            if cleanup_first {
                cleanup_ready.wait();
                source_token.publish_cancel("explicit_stop");
                source_ready.wait();
            } else {
                source_token.publish_cancel("explicit_stop");
                cleanup_ready.wait();
                source_ready.wait();
            }
            cleanup.join().unwrap();

            assert_eq!(token.cancel_source().as_deref(), Some("explicit_stop"));
            assert_eq!(token.cancel_source_kind(), Some(CancelSource::ExplicitStop));
        }
    }

    #[test]
    fn explicit_kind_pair_update_excludes_cleanup_interleaving() {
        let token = CancelToken::new();

        token.set_cancel_source_kind_with_interleaving(CancelSource::ExplicitStop, |token| {
            assert!(
                token.cancel_source.try_lock().is_err(),
                "the label lock must remain held after the kind write"
            );
        });

        assert_eq!(token.cancel_source_kind(), Some(CancelSource::ExplicitStop));
        assert_eq!(token.cancel_source().as_deref(), Some("explicit_stop"));
    }
}

#[cfg(test)]
#[path = "provider_poll_output_file_tests.rs"]
mod poll_output_file_tests;

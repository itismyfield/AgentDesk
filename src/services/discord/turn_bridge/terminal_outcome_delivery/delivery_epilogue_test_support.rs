use super::*;
use crate::services::discord::{
    formatting::ReplaceLongMessageOutcome,
    gateway::{ClassifiedOutboundPostError, GatewayFuture},
};
use crate::services::tui_o::channel_policy::SinkOp;
use std::{
    future::Future,
    io::Write,
    pin::Pin,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};

/// Positive terminal fixtures include the input receipt that the provider emitted in this attempt.
pub fn prove_claude_input(root: &std::path::Path, row: &mut InflightTurnState) {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding};
    assert_eq!(row.runtime_kind, Some(RuntimeHandoffKind::ClaudeTui));
    let session = row.tmux_session_name.clone().unwrap();
    let path = row
        .output_path
        .clone()
        .unwrap_or_else(|| root.join("driver.jsonl").display().to_string());
    let sid = row
        .session_id
        .clone()
        .unwrap_or_else(|| "driver-input-sid".into());
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .unwrap();
    row.output_path = Some(path.clone());
    row.session_id = Some(sid.clone());
    let mut binding = tui_prompt_dedupe::runtime_binding_for_tmux_session(&session).unwrap_or(
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: path.clone(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: None,
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    binding.runtime_kind = RuntimeHandoffKind::ClaudeTui;
    binding.output_path = path.clone();
    tui_prompt_dedupe::register_tmux_runtime_binding(&session, binding);
    let capability = inflight::install_managed_submission_boundary(
        row,
        &crate::services::turn_host::TurnHost::Tmux,
    )
    .unwrap();
    inflight::clear_inflight_state(&ProviderKind::Claude, row.channel_id);
    inflight::save_inflight_state_create_new(row).unwrap();
    capability.observer().receipt(
        crate::services::claude_tui::input::UserReceipt::before(
            &session,
            &row.user_text,
            Some(&sid),
        )
        .unwrap(),
    );
    capability.fence().before_first_payload().unwrap();
    tui_prompt_dedupe::record_discord_originated_prompt("claude", &session, &row.user_text);
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(
        file,
        "{}",
        serde_json::json!({"type":"user", "sessionId":sid, "message":{"content":row.user_text}})
    )
    .unwrap();
    #[cfg(unix)]
    {
        let (sender, _rx) = std::sync::mpsc::channel();
        crate::services::claude::emit_claude_tui_watcher_handoff(
            &sender,
            &row.output_path.clone().unwrap(),
            &session,
            std::path::Path::new(row.output_path.as_ref().unwrap()),
        );
    }
    assert!(
        tui_prompt_dedupe::runtime_binding_for_tmux_session(&session)
            .is_some_and(|binding| binding.session_id.is_none()),
        "actual handoff clears the cache SID before input proof"
    );
    capability.observer().receipt_finished(&session);
    assert!(
        capability.exact_user_receipt(),
        "input proof is confirmed before any SID rehydration"
    );
}

/// Publish-shaped gateway calls the driver observes, in call order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverCall {
    Replace,
    Edit,
    Delete,
    Send,
}

/// Samples the watcher marker when a gateway call starts.
/// Successful publications are counted when the future completes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverObservation {
    pub call: DriverCall,
    pub marker_at_entry: bool,
    #[cfg(unix)]
    pub content: String,
}

/// What the driver's terminal replace resolves to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplaceBehaviour {
    Edited,
    /// The fallback POST publishes the body without committing delivery.
    FallbackAfterEditFailure,
    Failed,
    FailedPost,
    FailSecondPostOnce,
    LoseFirstNoticeAck,
    /// Discord permanently refuses every notice POST (e.g. missing permissions).
    ForbiddenNotice,
    /// Unwinds inside the production publish call to exercise rollback on drop.
    PanicMidPublish,
}

/// Suspends its caller `remaining` times before completing. This is what gives
/// a manual-poll drop sweep real suspension points INSIDE the production call
/// graph; `wake_by_ref` keeps the same future usable from a plain `.await`.
struct Yields(usize);

impl Future for Yields {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 == 0 {
            return Poll::Ready(());
        }
        self.0 -= 1;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

pub struct DriverGateway {
    #[cfg(unix)]
    pub published_census: Arc<Mutex<Vec<serde_json::Value>>>,
    pub chain_locally: bool,
    pub direct: bool,
    pub marker: Arc<AtomicBool>,
    pub observations: Arc<Mutex<Vec<DriverObservation>>>,
    /// Bumped only after a publishing call has RESOLVED to a success outcome —
    /// i.e. after the suspension, at the point the production code would learn
    /// the answer is on Discord. Kept apart from the entry observations above
    /// because the two are true at different polls, and conflating them
    /// overstates by exactly one suspension what the drop sweep has witnessed.
    pub completed_publications: Arc<AtomicUsize>,
    pub published_bodies: Arc<Mutex<Vec<String>>>,
    pub replace: ReplaceBehaviour,
    pub yields_per_call: usize,
    /// When set, each send, edit or replace is checked against the watched adoption on entry.
    pub check: Arc<std::sync::OnceLock<crate::services::tui_o::channel_policy::BodyCheck>>,
    /// `None` forbids queued dispatch; `Some(n)` counts each queued turn the epilogue starts.
    pub queued_dispatches: Arc<Mutex<Option<usize>>>,
    pub notice_nonces: Arc<Mutex<Vec<String>>>,
}

impl DriverGateway {
    fn sink(&self, channel: ChannelId, op: SinkOp, content: &str) {
        if let Some(check) = self.check.get() {
            check.sink(channel.get(), op, content);
        }
    }

    fn observe(&self, call: DriverCall, _content: &str) {
        self.observations
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(DriverObservation {
                call,
                marker_at_entry: self.marker.load(Ordering::Acquire),
                #[cfg(unix)]
                content: _content.to_owned(),
            });
    }
}

impl TurnGateway for DriverGateway {
    fn send_message<'a>(
        &'a self,
        channel_id: ChannelId,
        _content: &'a str,
    ) -> GatewayFuture<'a, Result<MessageId, String>> {
        self.observe(DriverCall::Send, _content);
        self.sink(channel_id, SinkOp::Post, _content);
        let yields = self.yields_per_call;
        let completed = Arc::clone(&self.completed_publications);
        let bodies = self.published_bodies.clone();
        #[cfg(unix)]
        let census = self.published_census.clone();
        let body = _content.to_owned();
        let failed = matches!(
            self.replace,
            ReplaceBehaviour::FailedPost | ReplaceBehaviour::ForbiddenNotice
        ) || (self.replace == ReplaceBehaviour::FailSecondPostOnce
            && self
                .observations
                .lock()
                .unwrap()
                .iter()
                .filter(|o| o.call == DriverCall::Send)
                .count()
                == 2);
        Box::pin(async move {
            Yields(yields).await;
            if failed {
                return Err("driver POST failed".into());
            }
            let index = completed.fetch_add(1, Ordering::Release);
            #[cfg(unix)]
            census.lock().unwrap().push(
                crate::services::legacy_body_census::request_context::current_census()
                    .unwrap_or(serde_json::Value::Null),
            );
            bodies.lock().unwrap().push(body);
            Ok(MessageId::new(DRIVER_FALLBACK_ANCHOR_MSG_ID + index as u64))
        })
    }

    fn send_notice_with_nonce<'a>(
        &'a self,
        channel_id: ChannelId,
        content: &'a str,
        nonce: &'a str,
    ) -> GatewayFuture<'a, Result<MessageId, ClassifiedOutboundPostError>> {
        let first_post = {
            let mut nonces = self.notice_nonces.lock().unwrap();
            nonces.push(nonce.to_owned());
            nonces.len() == 1
        };
        if self.replace == ReplaceBehaviour::ForbiddenNotice {
            self.observe(DriverCall::Send, content);
            return Box::pin(async {
                Err(ClassifiedOutboundPostError::Permanent(
                    "403 Missing Permissions".into(),
                ))
            });
        }
        let sent = TurnGateway::send_message(self, channel_id, content);
        let lose_ack = self.replace == ReplaceBehaviour::LoseFirstNoticeAck && first_post;
        Box::pin(async move {
            // Every POST creates a message, even when the nonce has already been seen.
            let id = sent.await.map_err(ClassifiedOutboundPostError::Transient)?;
            if lose_ack {
                Yields(1).await;
            }
            Ok(id)
        })
    }

    fn edit_message<'a>(
        &'a self,
        channel_id: ChannelId,
        _message_id: MessageId,
        _content: &'a str,
    ) -> GatewayFuture<'a, Result<(), String>> {
        self.observe(DriverCall::Edit, _content);
        self.sink(channel_id, SinkOp::Patch, _content);
        let yields = self.yields_per_call;
        Box::pin(async move {
            Yields(yields).await;
            Ok(())
        })
    }

    fn delete_message<'a>(
        &'a self,
        _channel_id: ChannelId,
        _message_id: MessageId,
    ) -> GatewayFuture<'a, Result<(), String>> {
        self.observe(DriverCall::Delete, "");
        let yields = self.yields_per_call;
        Box::pin(async move {
            Yields(yields).await;
            Ok(())
        })
    }

    fn replace_message_with_outcome<'a>(
        &'a self,
        channel_id: ChannelId,
        _message_id: MessageId,
        _content: &'a str,
    ) -> GatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
        self.observe(DriverCall::Replace, _content);
        self.sink(channel_id, SinkOp::Patch, _content);
        let (yields, behaviour) = (self.yields_per_call, self.replace);
        let completed = Arc::clone(&self.completed_publications);
        let bodies = self.published_bodies.clone();
        let body = _content.to_owned();
        Box::pin(async move {
            Yields(yields).await;
            match behaviour {
                ReplaceBehaviour::Edited
                | ReplaceBehaviour::FailSecondPostOnce
                | ReplaceBehaviour::LoseFirstNoticeAck
                | ReplaceBehaviour::ForbiddenNotice => {
                    completed.fetch_add(1, Ordering::Release);
                    bodies.lock().unwrap().push(body);
                    Ok(ReplaceLongMessageOutcome::EditedOriginal)
                }
                ReplaceBehaviour::FallbackAfterEditFailure => {
                    completed.fetch_add(1, Ordering::Release);
                    bodies.lock().unwrap().push(body);
                    Ok(ReplaceLongMessageOutcome::SentFallbackAfterEditFailure {
                        edit_error: "edit 500; fallback POST succeeded".to_string(),
                        replacement_anchor: Some(MessageId::new(DRIVER_FALLBACK_ANCHOR_MSG_ID)),
                    })
                }
                ReplaceBehaviour::Failed | ReplaceBehaviour::FailedPost => {
                    Err("driver terminal replace failed".to_string())
                }
                ReplaceBehaviour::PanicMidPublish => panic!("{DRIVER_PUBLISH_PANIC}"),
            }
        })
    }

    fn schedule_retry_with_history<'a>(
        &'a self,
        _channel_id: ChannelId,
        _user_message_id: MessageId,
        _user_text: &'a str,
    ) -> GatewayFuture<'a, ()> {
        panic!("terminal delivery driver must not schedule a retry")
    }

    fn dispatch_queued_turn<'a>(
        &'a self,
        _channel_id: ChannelId,
        _intervention: &'a Intervention,
        _request_owner_name: &'a str,
        _has_more_queued_turns: bool,
        _dispatch_lease: Option<Arc<crate::services::turn_orchestrator::DispatchLease>>,
    ) -> GatewayFuture<'a, Result<(), String>> {
        let mut count = self.queued_dispatches.lock().unwrap();
        *count
            .as_mut()
            .expect("terminal delivery driver must not dispatch a queued turn") += 1;
        Box::pin(async { Ok(()) })
    }

    fn validate_live_routing<'a>(
        &'a self,
        _channel_id: ChannelId,
    ) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn requester_mention(&self) -> Option<String> {
        None
    }

    fn can_chain_locally(&self) -> bool {
        self.chain_locally
    }

    fn can_deliver_directly(&self) -> bool {
        self.direct
    }

    fn bot_owner_provider(&self) -> Option<ProviderKind> {
        Some(ProviderKind::Claude)
    }
}

pub const DRIVER_CHANNEL_ID: u64 = 5_191_001;
pub const DRIVER_USER_MSG_ID: u64 = 5_191_002;
pub const DRIVER_CURRENT_MSG_ID: u64 = 5_191_003;
pub(super) const DRIVER_STALE_PREFIX_MSG_ID: u64 = 5_191_004;
pub const DRIVER_FALLBACK_ANCHOR_MSG_ID: u64 = 5_191_005;
pub const DRIVER_TMUX_SESSION: &str = "adk-5191-driver";
pub const DRIVER_BODY: &str = "terminal answer body for the #5191 delivery driver";
pub(super) const DRIVER_PUBLISH_PANIC: &str = "driver panic inside the terminal publish";
/// Wall-clock bound for delivery runs.
pub const DRIVER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Owns everything the driven future borrows for the length of a run.
pub struct TerminalDeliveryDriver {
    #[cfg(unix)]
    pub published_census: Arc<Mutex<Vec<serde_json::Value>>>,
    pub shared: Arc<SharedData>,
    pub gateway: Arc<dyn TurnGateway>,
    pub marker: Arc<AtomicBool>,
    pub observations: Arc<Mutex<Vec<DriverObservation>>>,
    pub completed_publications: Arc<AtomicUsize>,
    pub published_bodies: Arc<Mutex<Vec<String>>>,
    pub body_check: Arc<std::sync::OnceLock<crate::services::tui_o::channel_policy::BodyCheck>>,
    pub queued_dispatches: Arc<Mutex<Option<usize>>>,
    pub notice_nonces: Arc<Mutex<Vec<String>>>,
    pub inflight: InflightTurnState,
    pub body: String,
    pub _temp: tempfile::TempDir,
    _env_reset: crate::config::TestEnvVarGuard,
    _env_lock: std::sync::MutexGuard<'static, ()>,
    pub posted_restart_serialization: Option<std::sync::MutexGuard<'static, ()>>,
}

impl TerminalDeliveryDriver {
    #[cfg(unix)]
    pub fn isolate_tmux_env(
        &self,
        sockets: &std::path::Path,
    ) -> (
        crate::config::TestEnvVarGuard,
        crate::config::TestEnvVarGuard,
    ) {
        use crate::config::TestEnvVarGuard;

        let _guard = &self._env_lock;
        let tmpdir = TestEnvVarGuard::set_path_after_shared_test_env_lock("TMUX_TMPDIR", sockets);
        let tmux = TestEnvVarGuard::capture_after_shared_test_env_lock("TMUX");
        // SAFETY: The driver holds the shared test environment lock.
        unsafe { std::env::remove_var("TMUX") };
        (tmpdir, tmux)
    }

    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub fn input_fixture(
        &self,
    ) -> crate::services::tui_input::submission_tmux::guarded::transport_tests::Fixture {
        let _guard = &self._env_lock;
        crate::services::tui_input::submission_tmux::guarded::transport_tests::Fixture::after_shared_test_env_lock()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn new(replace: ReplaceBehaviour, yields_per_call: usize) -> Self {
        Self::new_on(
            crate::services::discord::make_shared_data_for_tests,
            replace,
            yields_per_call,
        )
    }

    /// Seeds the fixture before constructing shared state on the caller's ports.
    pub fn new_on(
        make_shared: fn() -> Arc<SharedData>,
        replace: ReplaceBehaviour,
        yields_per_call: usize,
    ) -> Self {
        let env_lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let temp = tempfile::TempDir::new().expect("driver runtime root");
        let env_reset = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            temp.path(),
        );
        let provider = ProviderKind::Claude;
        let mut inflight = InflightTurnState::new(
            provider.clone(),
            DRIVER_CHANNEL_ID,
            Some("terminal-delivery-driver".to_string()),
            1,
            DRIVER_USER_MSG_ID,
            DRIVER_CURRENT_MSG_ID,
            "driver prompt".to_string(),
            None,
            Some(DRIVER_TMUX_SESSION.to_string()),
            None,
            None,
            0,
        );
        inflight.full_response = String::new();
        crate::services::discord::inflight::save_inflight_state(&inflight)
            .expect("seed the driver's own inflight row");

        let shared = make_shared();
        let marker = Arc::new(AtomicBool::new(false));
        shared.tmux_watchers.insert(
            ChannelId::new(DRIVER_CHANNEL_ID),
            TmuxWatcherHandle {
                tmux_session_name: DRIVER_TMUX_SESSION.to_string(),
                output_path: temp.path().join("driver.jsonl").display().to_string(),
                paused: Arc::new(AtomicBool::new(false)),
                resume_offset: Arc::new(Mutex::new(None)),
                cancel: Arc::new(AtomicBool::new(false)),
                pause_epoch: Arc::new(AtomicU64::new(0)),
                turn_delivered: Arc::clone(&marker),
                last_heartbeat_ts_ms: Arc::new(AtomicI64::new(
                    crate::services::discord::tmux_watcher_registry::tmux_watcher_now_ms(),
                )),
            },
        );

        let observations = Arc::new(Mutex::new(Vec::new()));
        let completed_publications = Arc::new(AtomicUsize::new(0));
        let published_bodies = Arc::new(Mutex::new(Vec::new()));
        let body_check = Arc::new(std::sync::OnceLock::new());
        let queued_dispatches = Arc::new(Mutex::new(None));
        let notice_nonces = Arc::new(Mutex::new(Vec::new()));
        #[cfg(unix)]
        let published_census = Arc::new(Mutex::new(Vec::new()));
        let gateway: Arc<dyn TurnGateway> = Arc::new(DriverGateway {
            #[cfg(unix)]
            published_census: published_census.clone(),
            chain_locally: true,
            direct: true,
            marker: Arc::clone(&marker),
            observations: Arc::clone(&observations),
            completed_publications: Arc::clone(&completed_publications),
            published_bodies: published_bodies.clone(),
            replace,
            yields_per_call,
            check: body_check.clone(),
            queued_dispatches: queued_dispatches.clone(),
            notice_nonces: notice_nonces.clone(),
        });

        Self {
            #[cfg(unix)]
            published_census,
            shared,
            gateway,
            marker,
            observations,
            completed_publications,
            published_bodies,
            body_check,
            queued_dispatches,
            notice_nonces,
            inflight,
            body: DRIVER_BODY.to_string(),
            _temp: temp,
            _env_reset: env_reset,
            _env_lock: env_lock,
            posted_restart_serialization: None,
        }
    }

    /// Swap the answer body. A body that needs several Discord messages routes
    /// the same driver down the legacy long-chunk arm instead of the inline
    /// replace.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_body(mut self, body: String) -> Self {
        self.body = body;
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn marker(&self) -> bool {
        self.marker.load(Ordering::Acquire)
    }

    /// How many publishing calls have RESOLVED successfully. This — not the
    /// entry observations — is what "an answer is already on Discord" means.
    #[cfg(any(test, feature = "test-support"))]
    pub fn completed_publications(&self) -> usize {
        self.completed_publications.load(Ordering::Acquire)
    }

    pub fn observations(&self) -> Vec<DriverObservation> {
        self.observations
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// Entry observations for the inline replace. ORDERING evidence only — see
    /// [`DriverObservation`]. A non-empty result does not mean anything was
    /// published.
    pub fn publish_entries(&self) -> Vec<DriverObservation> {
        self.observations()
            .into_iter()
            .filter(|observed| observed.call == DriverCall::Replace)
            .collect()
    }

    /// The A5 inline terminal-replace arm: no watcher/standby output owner, a
    /// non-empty body, `can_chain_locally`, no admitted Codex frame (so the
    /// pinned macro no-ops), and `tmux_last_offset = None` so the short-replace
    /// cut-over decision stays false and the legacy inline replace runs.
    pub fn parts(&self) -> (TerminalOutcomeDeliveryContext, TerminalOutcomeDeliveryState) {
        let channel_id = ChannelId::new(DRIVER_CHANNEL_ID);
        (
            TerminalOutcomeDeliveryContext {
                preloop_receipt_confirmed: false,
                entry_was_rowless: false,
                watcher_delivery_pin: self
                    .shared
                    .tmux_watchers
                    .get(&channel_id)
                    .map(|h| WatcherClaimIncarnation::from_handle(channel_id, &h)),
                channel_id,
                user_msg_id: Some(MessageId::new(DRIVER_USER_MSG_ID)),
                current_msg_id: MessageId::new(DRIVER_CURRENT_MSG_ID),
                status_panel_msg_id: None,
                cancelled: false,
                transport_error: false,
                recovery_retry: false,
                rx_disconnected: false,
                tmux_last_offset: None,
                codex_tui_terminal_range: None,
                watcher_owner_channel_id: channel_id,
                watcher_handoff_claim_outcome: WatcherHandoffClaimOutcome::None,
                bridge_created_response_placeholder_msg_id: None,
                bridge_relay_delegated_to_watcher: false,
                bridge_output_owner: None,
                should_complete_work_dispatch_after_delivery: false,
                should_fail_dispatch_after_delivery: false,
                single_message_panel_footer_mode: false,
                is_prompt_too_long: false,
                claude_tui_followup_pre_submit_requeue_candidate: false,
                tui_error_classification: TuiErrorClassification::default(),
                had_prior_session_id_at_turn_start: false,
                session_handshake_seen: true,
                turn_start: std::time::Instant::now(),
                busy_attempt_cost: std::time::Duration::ZERO,
                #[cfg(unix)]
                bridge_tui_gate_outcome_early: Some(
                    crate::services::discord::tmux::TuiCompletionGateOutcome::NotGated,
                ),
                transcript_terminal_error: false,
            },
            TerminalOutcomeDeliveryState {
                shared_owned: Arc::clone(&self.shared),
                gateway: Arc::clone(&self.gateway),
                provider: ProviderKind::Claude,
                cancel_token: Arc::new(crate::services::provider::CancelToken::new()),
                turn_id: "terminal-delivery-driver-5191".to_string(),
                user_text_owned: "driver prompt".to_string(),
                adk_session_key: None,
                adk_cwd: None,
                dispatch_id: None,
                new_session_id: None,
                new_raw_provider_session_id: None,
                full_response: self.body.clone(),
                active_background_child_session_ids: Vec::new(),
                pending_long_running_open_after_state_save: None,
                pending_long_running_retarget_after_state_save: None,
                long_running_placeholder_active: None,
                inflight_state: self.inflight.clone(),
                api_friction_reports: Vec::new(),
                review_dispatch_warning: None,
                last_edit_text: String::new(),
                terminal_empty_response_notice: None,
                // Drives the epilogue's post-commit prefix drain, which is the
                // one production suspension point INSIDE the epilogue the drop
                // sweep can land on.
                terminal_full_replay_cleanup_msg_ids: vec![MessageId::new(
                    DRIVER_STALE_PREFIX_MSG_ID,
                )],
                resume_failure_detected: false,
                response_sent_offset: 0,
            },
        )
    }

    pub fn parts_for_long_delivery(
        &self,
        provider: ProviderKind,
        tmux_last_offset: Option<u64>,
        dispatch_id: Option<&str>,
    ) -> (TerminalOutcomeDeliveryContext, TerminalOutcomeDeliveryState) {
        let (mut ctx, mut state) = self.parts();
        ctx.user_msg_id = None;
        ctx.tmux_last_offset = tmux_last_offset;
        ctx.should_complete_work_dispatch_after_delivery = dispatch_id.is_some();
        state.provider = provider;
        state.dispatch_id = dispatch_id.map(str::to_string);
        if dispatch_id.is_none() {
            state.terminal_full_replay_cleanup_msg_ids.clear();
        }
        (ctx, state)
    }

    pub fn parts_after_streaming(
        &self,
        last_edit_text: &str,
    ) -> (TerminalOutcomeDeliveryContext, TerminalOutcomeDeliveryState) {
        let (ctx, mut state) = self.parts();
        state.terminal_full_replay_cleanup_msg_ids.clear();
        state.last_edit_text = last_edit_text.to_owned();
        (ctx, state)
    }
}

impl TerminalOutcomeDeliveryOutput {
    pub fn preserves_inflight(&self) -> bool {
        self.preserve_inflight_for_cleanup_retry
    }
    pub fn status_panel_terminal_committed(&self) -> bool {
        self.status_panel_terminal_committed
    }
    pub fn bridge_should_emit_completion(&self) -> bool {
        self.bridge_should_emit_completion
    }
    pub fn scheduled_outcome(
        &self,
    ) -> Option<crate::services::scheduled_messages::turn_completion::ScheduledTurnOutcome> {
        self.inflight_state.scheduled.outcome()
    }
}

/// One real bridge stream tick over `inflight`'s body; returns the tick's offset and row.
pub async fn drive_bridge_stream_tick(
    driver: &TerminalDeliveryDriver,
    mut inflight_state: InflightTurnState,
) -> (usize, String, InflightTurnState) {
    use crate::services::discord::turn_bridge::stream_tick::{
        BridgeStreamTickContext, BridgeStreamTickState, run_bridge_stream_tick,
    };
    let expected =
        crate::services::discord::inflight::InflightTurnIdentity::from_state(&inflight_state);
    let mut baseline = inflight_state.clone();
    let mut expected_current_message = (
        inflight_state.current_msg_id,
        inflight_state.current_msg_len,
    );
    let mut current_msg_id = crate::services::discord::turn_bridge::current_message_anchor::detached_current_msg_id_from_durable(
        inflight_state.current_msg_id,
    );
    let mut full_response = driver.body.clone();
    let (mut response_sent_offset, mut confirmed_offset) = (0usize, 0usize);
    let (mut state_dirty, mut status_panel_dirty, mut first_answer_relayed) = (false, false, true);
    let (mut watcher_owns, mut watcher_available, mut standby_owns) = (false, false, false);
    let (mut any_tool_used, mut has_post_tool_text) = (false, false);
    let now = tokio::time::Instant::now;
    let (mut lifecycle_refresh, mut panel_edit, mut status_edit) = (now(), now(), now());
    let (mut spin_idx, mut status_panel_generation) = (0usize, 0u64);
    let mut status_panel_msg_id: Option<MessageId> = None;
    let mut last_status_panel_text = String::new();
    let mut watcher_delivery_pin = None;
    let mut watcher_owner_channel_id = ChannelId::new(DRIVER_CHANNEL_ID);
    let mut frozen: Vec<MessageId> = Vec::new();
    let (mut pending_candidate, mut created_placeholder): (Option<MessageId>, Option<MessageId>) =
        (None, None);
    let mut last_edit_text = String::new();
    let (mut current_tool_line, mut prev_tool_status) = (None, None);
    let (mut last_tool_name, mut last_tool_summary) = (None, None);
    let mut tmux_last_offset: Option<u64> = None;
    let mut bridge_spans = crate::services::discord::turn_bridge::bridge_latency_spans::BridgeLatencySpans::starting_at(
        std::time::Instant::now(),
    );
    let (mut open_after_save, mut retarget_after_save, mut long_running_active) =
        (None, None, None);
    let (mut adk_heartbeat, mut long_run_heartbeat) = (
        crate::services::discord::turn_bridge::session_row_writer::SessionRowWriter::new(),
        std::time::Instant::now(),
    );
    let actor_nonce = baseline.turn_nonce.clone();
    let outcome = run_bridge_stream_tick(
        BridgeStreamTickContext {
            shared_owned: Arc::clone(&driver.shared),
            gateway: Arc::clone(&driver.gateway),
            channel_id: ChannelId::new(DRIVER_CHANNEL_ID),
            provider: &ProviderKind::Claude,
            turn_id: "terminal-delivery-driver-5191",
            expected_identity: &expected,
            captured_nonce: actor_nonce.as_deref(),
            status_interval: std::time::Duration::from_secs(3_600),
            single_message_panel_footer_mode: false,
            footer_owner:
                crate::services::discord::footer_view_reconciler::CompletionFooterOwner::new(
                    DRIVER_USER_MSG_ID,
                    0,
                ),
            status_panel_started_at: 0,
            done: false,
            dispatch_id: None,
            adk_session_key: None,
            adk_session_name: None,
            adk_session_info: None,
            adk_cwd: None,
            role_binding: None,
            spinner: &["|"],
            live_long_run_heartbeat_interval: std::time::Duration::from_secs(3_600),
        },
        BridgeStreamTickState {
            state_dirty: &mut state_dirty,
            last_session_panel_lifecycle_refresh: &mut lifecycle_refresh,
            status_panel_dirty: &mut status_panel_dirty,
            spin_idx: &mut spin_idx,
            last_status_panel_edit: &mut panel_edit,
            last_status_edit: &mut status_edit,
            status_panel_msg_id: &mut status_panel_msg_id,
            last_status_panel_text: &mut last_status_panel_text,
            watcher_owns_assistant_relay: &mut watcher_owns,
            watcher_relay_available_for_turn: &mut watcher_available,
            watcher_delivery_pin: &mut watcher_delivery_pin,
            standby_relay_owns_output: &mut standby_owns,
            watcher_owner_channel_id: &mut watcher_owner_channel_id,
            full_response: &mut full_response,
            response_sent_offset: &mut response_sent_offset,
            bridge_confirmed_response_sent_offset: &mut confirmed_offset,
            streaming_rollover_frozen_msg_ids: &mut frozen,
            current_msg_id: &mut current_msg_id,
            expected_current_message: &mut expected_current_message,
            pending_current_message_candidate: &mut pending_candidate,
            bridge_created_response_placeholder_msg_id: &mut created_placeholder,
            last_edit_text: &mut last_edit_text,
            first_answer_relayed: &mut first_answer_relayed,
            current_tool_line: &mut current_tool_line,
            prev_tool_status: &mut prev_tool_status,
            last_tool_name: &mut last_tool_name,
            last_tool_summary: &mut last_tool_summary,
            any_tool_used: &mut any_tool_used,
            has_post_tool_text: &mut has_post_tool_text,
            tmux_last_offset: &mut tmux_last_offset,
            persisted_inflight_baseline: &mut baseline,
            inflight_state: &mut inflight_state,
            bridge_spans: &mut bridge_spans,
            status_panel_generation: &mut status_panel_generation,
            pending_long_running_open_after_state_save: &mut open_after_save,
            pending_long_running_retarget_after_state_save: &mut retarget_after_save,
            long_running_placeholder_active: &mut long_running_active,
            session_row_writer: &mut adk_heartbeat,
            last_inflight_long_run_heartbeat: &mut long_run_heartbeat,
        },
    )
    .await;
    assert_eq!(
        outcome,
        crate::services::discord::turn_bridge::stream_tick::StreamTickOutcome::Continue,
        "the tick must run to its body section"
    );
    (response_sent_offset, full_response, inflight_state)
}

use super::injected_prompt_policy::slash_command_control_kind;
use super::*;
use crate::services::discord::gateway::TurnGateway;
use crate::services::discord::session_notice::observed_prompt_decision::is_local_only_slash_command_prompt;

#[cfg(unix)]
mod absent_tmux_host_tests;

fn compact_command_name_first_stub() -> &'static str {
    "<command-name>/compact</command-name>\n            <command-message>compact</command-message>\n            <command-args></command-args>"
}

// ====================================================================
// #3154 P2-2 (c) — the KEY residual risk: prove there is NO relay GAP
// (not merely no duplicate) on the deferred synthetic-start path.
//
// The relay of a turn's output must come from EXACTLY ONE owner. The
// deferred path has two participants:
//   * the OBSERVER's BridgeAdapter idle-response tail, and
//   * the deferred worker's claimed (watcher) owner.
// If the observer skips but the worker never adopts the watcher owner, the
// output is dropped (a GAP). If both run, it relays twice (a DUPLICATE).
// These tests pin BOTH production decisions against the REAL lease store.
// ====================================================================

/// The no-GAP invariant end-to-end against the REAL lease store. When the
/// synthetic start is deferred and the worker's claim resolves to the tmux
/// WATCHER, the adoption re-records the lease as watcher-owned. We then prove
/// EXACTLY ONE relayer remains:
///   (1) the observer stands down (deferred), AND
///   (2) a watcher relayer exists (the persisted lease is watcher-owned, so
///       the bridge-tail guard reads it and the watcher is the relay owner).
/// Together: not zero (no GAP) and not two (no duplicate).
#[test]
fn deferred_claim_adopts_watcher_owner_exactly_one_relayer_no_gap() {
    let provider = "claude";
    let tmux = "tmux-3154-p2-2-c";
    let channel_id: u64 = 770_000_000_000_001;

    // Worker rehydrates the lease as BridgeAdapter (the persisted pre-claim
    // owner), records it, then the claim resolves to the WATCHER.
    let mut lease = ExternalInputRelayLease::unassigned(Some(channel_id));
    lease.relay_owner = ExternalInputRelayOwner::BridgeAdapter;
    let lease =
        crate::services::tui_prompt_dedupe::record_external_input_turn_lease(provider, tmux, lease);

    let claimed_owner = ExternalInputRelayOwner::TmuxWatcher;
    let claimed = true;

    // PRODUCTION decision: should we adopt the claimed owner? (Mirrors the
    // real inline + deferred adoption call sites.)
    assert!(
        claim_should_adopt_relay_owner(claimed, lease.relay_owner, claimed_owner),
        "a successful claim that flips the owner MUST adopt — RED if adoption \
             is skipped, which would leave a stale BridgeAdapter lease and the \
             observer/bridge tail would relay a SECOND copy"
    );

    assert!(
        !claim_should_adopt_relay_owner(
            false,
            ExternalInputRelayOwner::BridgeAdapter,
            ExternalInputRelayOwner::TmuxWatcher,
        ),
        "a failed claim must not re-record a watcher owner (the turn was not \
             actually claimed) — RED if adoption ignores the `claimed` flag"
    );
    // No-op when the owner did not change.
    assert!(!claim_should_adopt_relay_owner(
        true,
        ExternalInputRelayOwner::TmuxWatcher,
        ExternalInputRelayOwner::TmuxWatcher,
    ));

    // Perform the adoption exactly as the deferred worker does: re-record the
    // lease with the claimed owner into the REAL store.
    let mut adopted = lease.clone();
    adopted.relay_owner = claimed_owner;
    crate::services::tui_prompt_dedupe::record_external_input_turn_lease(provider, tmux, adopted);

    // (2) The persisted lease now reads as watcher-owned: a relayer EXISTS.
    let stored =
        crate::services::tui_prompt_dedupe::external_input_relay_lease(provider, tmux, channel_id)
            .expect("lease present after adoption");
    assert_eq!(
        stored.relay_owner,
        ExternalInputRelayOwner::TmuxWatcher,
        "after adoption the watcher owns the relay — a relayer EXISTS (no GAP)"
    );

    // (1) With the watcher owning the lease, the observer stands down whether
    // or not we re-check the deferred flag — so the watcher is the SOLE
    // relayer. Count relayers explicitly: observer(0) + watcher(1) == 1.
    let observer_relays = observer_should_spawn_bridge_tail(true, stored.relay_owner);
    let watcher_relays = matches!(stored.relay_owner, ExternalInputRelayOwner::TmuxWatcher);
    let relayer_count = u8::from(observer_relays) + u8::from(watcher_relays);
    assert_eq!(
        relayer_count, 1,
        "EXACTLY ONE relayer on the deferred path: not zero (no GAP) and not \
             two (no duplicate). RED if adoption is dropped (relayer_count==0, GAP) \
             or if the observer ignores `deferred` (relayer_count==2, duplicate)."
    );

    // Hygiene: clear the test lease.
    let _ = crate::services::tui_prompt_dedupe::clear_external_input_relay_lease(
        provider, tmux, channel_id,
    );
}

// #3018: the tmux_watchers registry is the SINGLE authority for
// tmux-session→channel resolution. When the registry has a mapping it wins
// outright (the dedupe mirror is never consulted as a reverse authority).
#[test]
fn registry_is_authoritative_for_owner_channel_resolution() {
    let registry_channel = Some(ChannelId::new(123_000_000_000_000));
    for (pane, registry, mirror) in [
        ("tmux-a", registry_channel, None),
        ("tmux-a", registry_channel, Some(999_000_000_000_000)),
        ("tmux-drift", None, Some(456_000_000_000_000)),
        ("tmux-empty", None, None),
    ] {
        assert_eq!(
            resolve_owner_channel_authoritatively(pane, registry, mirror),
            registry,
            "{pane}: mirror {mirror:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn hard_probe_failure_preserves_dead_looking_session() {
    let is_dead = pane_is_confirmed_dead_orphaned(
        || Some(false),
        || Some(crate::services::platform::tmux::PaneLiveness::ProbeError),
        DEAD_ORPHANED_PANE_PROBE_SAMPLES,
        None,
    );
    assert!(
        is_dead == Some(false),
        "a failed hard probe is unknown and must not evict the runtime mirror"
    );
}

// #3153: a MACHINE slash-command control echo must classify as
// SlashCommandControl — the raw `/loop …` ScheduleWakeup echo (HALF A of the
// double-post), the Claude Code expanded `<command-*>` wrapper (HALF B), the
// raw `/compact` echo (whole-token, incl. bare no-arg), and the
// `<local-command-stdout>Compacted` stdout line. #3178 (codex fix): a machine
// slash turn is now a FULL active turn (NOT suppressed) so concurrent input
// queues; it gets a kind-only anchor + ⏳ + synthetic inflight + ✅, and the
// near-simultaneous duplicate half is collapsed by the 2s dedupe gate.
#[test]
fn classify_injected_prompt_slash_command_control() {
    // HALF A — raw /loop echo.
    assert_eq!(
        classify_injected_prompt("/loop 5m /foo"),
        InjectedPromptClass::SlashCommandControl,
    );
    // HALF B — Claude Code expanded <command-*> wrapper.
    let wrapper = "<command-message>loop is running…</command-message>\
                       <command-name>/loop</command-name><command-args>5m /foo</command-args>";
    assert_eq!(
        classify_injected_prompt(wrapper),
        InjectedPromptClass::SlashCommandControl,
    );
    // Raw /compact echo with args.
    assert_eq!(
        classify_injected_prompt("/compact focus on the relay"),
        InjectedPromptClass::SlashCommandControl,
    );
    // Bare no-arg /compact (whole-token, EOS).
    assert_eq!(
        classify_injected_prompt("/compact"),
        InjectedPromptClass::SlashCommandControl,
    );
    // /compact command stdout line.
    assert_eq!(
        classify_injected_prompt("<local-command-stdout>Compacted (12.3k tokens)"),
        InjectedPromptClass::SlashCommandControl,
    );
    // /model command stdout line: local command output is a machine echo, not
    // a human TUI-direct prompt that should mint a synthetic turn.
    assert_eq!(
        classify_injected_prompt(
            "<local-command-stdout>Set model to Fable 5</local-command-stdout>"
        ),
        InjectedPromptClass::SlashCommandControl,
    );
    let command_name_first = compact_command_name_first_stub();
    assert_eq!(command_name_first.chars().count(), 134);
    assert_eq!(
        classify_injected_prompt(command_name_first),
        InjectedPromptClass::SlashCommandControl,
    );
    assert_eq!(slash_command_control_kind(command_name_first), "/compact");
    assert!(is_local_only_slash_command_prompt(command_name_first));

    // #3178 (codex fix): a machine slash turn is a FULL active turn — NOT
    // suppressed from the user-turn lifecycle (so concurrent input queues),
    // yet it is not a HUMAN active turn (no raw render), and it still delivers
    // assistant output via the bridge tail.
    let ctrl = InjectedPromptClass::SlashCommandControl;
    assert!(
        !ctrl.suppresses_user_turn_lifecycle(),
        "a machine slash turn must NOT suppress the active-turn lifecycle (it claims a full active turn so concurrent input queues)"
    );
    assert!(!ctrl.is_human_active_turn());
    assert!(ctrl.still_delivers_assistant_output());
}

fn local_control_prompt(tmux: &str, body: &str, entry_id: &str) -> ObservedTuiPrompt {
    ObservedTuiPrompt {
        hosted_source: None,
        provider: "claude".to_string(),
        tmux_session_name: tmux.to_string(),
        prompt: body.to_string(),
        source_event_id: Some(entry_id.to_string()),
        observed_at: chrono::Utc::now(),
        external_input_lease_generation:
            crate::services::tui_prompt_dedupe::EXTERNAL_INPUT_RELAY_LEASE_GENERATION_UNRECORDED,
        ssh_direct_observation_generation:
            crate::services::tui_prompt_dedupe::SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED,
        hook_prompt_id: None,
        row_prompt_id: None,
        native_turn_id: None,
        steer_echo: false,
    }
}

#[test]
fn local_slash_control_note_path_dedupes_and_seals_dropped_half() {
    let sess = format!("local-control-note-path-{:p}", &0u8 as *const u8);
    let raw = local_control_prompt(&sess, "/compact", "compact-half-a");
    let envelope = local_control_prompt(&sess, compact_command_name_first_stub(), "compact-half-b");

    assert!(
        prepare_local_only_slash_control_note(&raw, "/compact").is_some(),
        "the first transcript half must render one Discord marker"
    );
    assert!(
        prepare_local_only_slash_control_note(&envelope, "/compact").is_none(),
        "the near-simultaneous envelope half must not render a second marker"
    );
    assert_eq!(
        crate::services::tui_prompt_dedupe::observe_prompt_by_tmux_with_entry_id_at(
            "claude",
            &sess,
            compact_command_name_first_stub(),
            Some("compact-half-b"),
            chrono::Utc::now(),
        ),
        crate::services::tui_prompt_dedupe::PromptObservation::SuppressedReplayedEntry,
        "the dropped half must be sealed against watermark-reset replay"
    );

    let loop_prompt = local_control_prompt(&sess, "/loop", "loop-entry");
    assert!(
        prepare_local_only_slash_control_note(&loop_prompt, "/loop").is_some(),
        "different command kinds must remain independent"
    );
}

#[cfg(unix)]
fn test_watcher_handle(
    tmux_session_name: &str,
    output_path: &Path,
) -> super::super::TmuxWatcherHandle {
    super::super::TmuxWatcherHandle {
        tmux_session_name: tmux_session_name.to_string(),
        output_path: output_path.display().to_string(),
        paused: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        resume_offset: Arc::new(std::sync::Mutex::new(None)),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        pause_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        turn_delivered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        last_heartbeat_ts_ms: Arc::new(std::sync::atomic::AtomicI64::new(
            super::super::tmux_watcher_now_ms(),
        )),
    }
}

// #3075 codex P1 #2: the exact-match guard must NOT clobber a newer turn's
// lease that reused the same provider/session/channel after the repeat
// recorded its lease.
#[test]
fn task_notification_repeat_lease_clear_preserves_newer_turn() {
    let _dedupe_guard = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmux = "AgentDesk-task-card-repeat-newer";
    let channel_id = ChannelId::new(950_000_000_000_002);
    let prompt = ObservedTuiPrompt {
        hosted_source: None,
        provider: ProviderKind::Claude.as_str().to_string(),
        tmux_session_name: tmux.to_string(),
        prompt: "<task-notification><task-id>repeat-y</task-id></task-notification>".to_string(),
        source_event_id: None,
        observed_at: chrono::Utc::now(),
        external_input_lease_generation:
            crate::services::tui_prompt_dedupe::EXTERNAL_INPUT_RELAY_LEASE_GENERATION_UNRECORDED,
        ssh_direct_observation_generation:
            crate::services::tui_prompt_dedupe::SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED,
        hook_prompt_id: None,
        row_prompt_id: None,
        native_turn_id: None,
        steer_echo: false,
    };
    let repeat_lease = ExternalInputRelayLease {
        hosted_source: None,
        channel_id: Some(channel_id.get()),
        turn_id: Some("external:claude:950000000000002:repeat:1".to_string()),
        session_key: Some("host:AgentDesk-task-card-repeat-newer".to_string()),
        relay_owner: ExternalInputRelayOwner::BridgeAdapter,
        runtime_kind: Some(RuntimeHandoffKind::ClaudeTui),
        generation:
            crate::services::tui_prompt_dedupe::EXTERNAL_INPUT_RELAY_LEASE_GENERATION_UNRECORDED,
    };
    let newer_lease = ExternalInputRelayLease {
        turn_id: Some("external:claude:950000000000002:repeat:2".to_string()),
        ..repeat_lease.clone()
    };
    let recorded_repeat = crate::services::tui_prompt_dedupe::record_external_input_turn_lease(
        ProviderKind::Claude.as_str(),
        tmux,
        repeat_lease.clone(),
    );
    // A newer turn overwrites the lease before the repeat's cleanup runs.
    let recorded_newer = crate::services::tui_prompt_dedupe::record_external_input_turn_lease(
        ProviderKind::Claude.as_str(),
        tmux,
        newer_lease.clone(),
    );
    assert_ne!(
        recorded_repeat.generation, recorded_newer.generation,
        "each recorded lease must get a distinct generation",
    );

    // The repeat's exact-match clear is a no-op against the newer lease.
    assert!(!clear_observed_external_turn_lease_if_current(
        &prompt,
        channel_id,
        &recorded_repeat,
    ));
    assert_eq!(
        crate::services::tui_prompt_dedupe::external_input_relay_lease(
            ProviderKind::Claude.as_str(),
            tmux,
            channel_id.get(),
        ),
        Some(recorded_newer),
        "exact-match clear must preserve a newer turn's lease",
    );
}

// #3089 A6b r2 [High]/#3998 S1-f2: the codex external-input bridge frame
// builder emits `OutputOffset` so the bridge has a real ordered range for the
// unconditional A5 controller route.

// ====================================================================
// #3256: stream-through of operator external-input prose. These tests pin
// the SINGLE-bridge-turn invariant (one terminal Done = one finalize) and
// prove that a LONG/multi-block response relays PROGRESSIVELY (more than one
// Text frame forwarded before the terminal Done) while a SHORT response
// still yields one finalized card — all WITHIN one bridge turn.
//
// These tests FAIL on the old code path: `bridge_adapter_stream_messages`
// always collapsed the whole response into a single `[Text{full}, Done]`,
// so the bridge only ever saw ONE Text frame regardless of how many prose
// blocks the turn produced (the bug). The stream-through forwards each
// reader frame, so multiple Text frames reach the bridge before Done.
// ====================================================================

#[cfg(unix)]
#[derive(Default)]
struct S3Gateway {
    local_delivery: bool,
    terminal_barrier: Option<Arc<synthetic_terminal_ordering_tests::TerminalBarrier>>,
    bodies: std::sync::Mutex<Vec<String>>,
    // #5965: parallel `--lib` sweeps report `bodies` assertions by count alone,
    // which names neither the caller nor the payload. Record the gateway method
    // behind each body at the same index so a failure can print both.
    sites: std::sync::Mutex<Vec<&'static str>>,
    deleted: std::sync::Mutex<Vec<MessageId>>,
}

#[cfg(unix)]
impl S3Gateway {
    fn record(&self, site: &'static str, content: &str) {
        self.bodies.lock().unwrap().push(content.to_string());
        self.sites.lock().unwrap().push(site);
    }

    /// Render every recorded send/edit as `#index via <method> (<len> bytes)`
    /// plus a bounded payload head, for assertion messages.
    pub(super) fn traffic_dump(&self) -> String {
        let bodies = self.bodies.lock().unwrap();
        let sites = self.sites.lock().unwrap();
        if bodies.is_empty() {
            return "<no gateway sends/edits>".to_string();
        }
        bodies
            .iter()
            .enumerate()
            .map(|(index, body)| {
                let site = sites.get(index).copied().unwrap_or("unrecorded");
                let head: String = body.chars().take(240).collect();
                let ellipsis = if body.chars().count() > 240 {
                    "…"
                } else {
                    ""
                };
                format!(
                    "\n  #{index} via {site} ({} bytes): {head:?}{ellipsis}",
                    body.len()
                )
            })
            .collect()
    }
}
#[cfg(unix)]
impl TurnGateway for S3Gateway {
    fn send_message<'a>(
        &'a self,
        _channel_id: ChannelId,
        content: &'a str,
    ) -> super::super::gateway::GatewayFuture<'a, Result<MessageId, String>> {
        Box::pin(async move {
            self.record("send_message", content);
            Ok(MessageId::new(880003))
        })
    }

    fn send_long_message_with_rollback<'a>(
        &'a self,
        _channel_id: ChannelId,
        _rollback_anchor_msg_id: MessageId,
        content: &'a str,
    ) -> super::super::gateway::GatewayFuture<'a, Result<Vec<MessageId>, String>> {
        Box::pin(async move {
            let chunks = super::super::formatting::split_message(content);
            let count = chunks.len().max(1);
            Ok((0..count).map(|_| MessageId::new(880003)).collect())
        })
    }

    fn edit_message<'a>(
        &'a self,
        _channel_id: ChannelId,
        _message_id: MessageId,
        content: &'a str,
    ) -> super::super::gateway::GatewayFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.record("edit_message", content);
            Ok(())
        })
    }

    fn replace_message_with_outcome<'a>(
        &'a self,
        _channel_id: ChannelId,
        _message_id: MessageId,
        content: &'a str,
    ) -> super::super::gateway::GatewayFuture<
        'a,
        Result<super::super::formatting::ReplaceLongMessageOutcome, String>,
    > {
        Box::pin(async move {
            if let Some(barrier) = self.terminal_barrier.as_ref() {
                barrier.entered.notify_one();
                barrier.release.notified().await;
            }
            self.record("replace_message_with_outcome", content);
            Ok(super::super::formatting::ReplaceLongMessageOutcome::EditedOriginal)
        })
    }

    fn delete_message<'a>(
        &'a self,
        _channel_id: ChannelId,
        _message_id: MessageId,
    ) -> super::super::gateway::GatewayFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.deleted.lock().unwrap().push(_message_id);
            Ok(())
        })
    }

    fn schedule_retry_with_history<'a>(
        &'a self,
        channel_id: ChannelId,
        _user_message_id: MessageId,
        user_text: &'a str,
    ) -> super::super::gateway::GatewayFuture<'a, ()> {
        Box::pin(async move {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] 📦 Headless retry suppressed for channel {}: {}",
                channel_id,
                user_text
            );
        })
    }

    fn dispatch_queued_turn<'a>(
        &'a self,
        _channel_id: ChannelId,
        _intervention: &'a super::super::Intervention,
        _request_owner_name: &'a str,
        _has_more_queued_turns: bool,
        _dispatch_lease: Option<std::sync::Arc<crate::services::turn_orchestrator::DispatchLease>>,
    ) -> super::super::gateway::GatewayFuture<'a, Result<(), String>> {
        Box::pin(
            async move { Err("headless turns do not dispatch queued turns locally".to_string()) },
        )
    }

    fn validate_live_routing<'a>(
        &'a self,
        _channel_id: ChannelId,
    ) -> super::super::gateway::GatewayFuture<'a, Result<(), String>> {
        Box::pin(async move { Ok(()) })
    }

    fn requester_mention(&self) -> Option<String> {
        None
    }

    fn can_chain_locally(&self) -> bool {
        self.local_delivery
    }

    fn bot_owner_provider(&self) -> Option<ProviderKind> {
        None
    }
}

#[cfg(unix)]
fn s3_completion_fixture(
    streamed: bool,
    signal: Option<bool>,
    owned: Option<u64>,
    durable: Option<u64>,
) {
    let temp = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(temp.path());
    // Match the established environment -> dedupe order; retain across awaits
    // so dedupe-only tests cannot reset this fixture's shared anchor.
    let _dedupe_guard = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(s3_completion_fixture_body(
            streamed, signal, owned, durable, &temp,
        ));
}

#[cfg(unix)]
async fn s3_completion_fixture_body(
    streamed: bool,
    signal: Option<bool>,
    owned: Option<u64>,
    durable: Option<u64>,
    temp: &tempfile::TempDir,
) {
    use crate::services::discord::turn_bridge::{
        BridgeCompletionSignal, spawn_turn_bridge_with_pin as spawn_fixture_bridge,
    };
    use crate::services::tui_prompt_dedupe::{prompt_anchor_for_response, record_prompt_anchor};
    let shared = super::super::make_shared_data_for_tests();
    let provider = if streamed {
        ProviderKind::Claude
    } else {
        ProviderKind::Codex
    };
    let channel = ChannelId::new(880001);
    let user = MessageId::new(880002);
    let current = MessageId::new(880003);
    let tmux = "s3-completion-fixture";
    let lease = ExternalInputRelayLease::unassigned(Some(channel.get()));
    let token = Arc::new(CancelToken::new());
    assert!(
        super::super::mailbox_try_start_turn(
            &shared,
            channel,
            token.clone(),
            serenity::UserId::new(TUI_DIRECT_SYNTHETIC_OWNER_USER_ID),
            MessageId::new(880004)
        )
        .await
    );
    let path = super::super::inflight::inflight_state_path(
        &super::super::inflight::inflight_runtime_root().unwrap(),
        &provider,
        channel.get(),
    );
    let before = durable.map(|id| {
        let mut row = build_tui_direct_bridge_inflight_state(
            provider.clone(),
            channel,
            MessageId::new(880004),
            MessageId::new(id),
            "successor",
            tmux,
            &temp.path().join("out.jsonl"),
            71,
            &lease,
        );
        row.turn_nonce = token.turn_nonce().map(str::to_owned);
        row.full_response = "후속 턴 바이트".into();
        super::super::inflight::save_inflight_state(&row).unwrap();
        std::fs::read(&path).unwrap()
    });
    record_prompt_anchor(provider.as_str(), tmux, channel.get(), user.get());
    let anchor = prompt_anchor_for_response(provider.as_str(), tmux, channel.get());
    let gateway = Arc::new(S3Gateway::default());
    let (tx, rx) = tokio::sync::oneshot::channel();
    if signal == Some(false) {
        let (stream_tx, stream_rx) = mpsc::channel();
        stream_tx
            .send(StreamMessage::Text {
                content: "한국어 응답 접두사".into(),
            })
            .unwrap();
        stream_tx
            .send(StreamMessage::Done {
                result: "한국어 응답 접두사".into(),
                session_id: None,
            })
            .unwrap();
        drop(stream_tx);
        let bridge = TurnBridgeContext {
            provider: provider.clone(),
            gateway: gateway.clone(),
            channel_id: channel,
            user_msg_id: Some(user),
            user_text_owned: "prior turn".into(),
            request_owner_name: "TUI direct".into(),
            role_binding: None,
            adk_session_key: lease.session_key.clone(),
            adk_session_name: Some(tmux.into()),
            adk_session_info: None,
            adk_cwd: None,
            dispatch_id: None,
            dispatch_kind: None,
            memory_recall_usage: TokenUsage::default(),
            context_window_tokens: 0,
            context_compact_percent: 0,
            current_msg_id: Some(current),
            response_sent_offset: 0,
            full_response: String::new(),
            tmux_last_offset: Some(0),
            new_session_id: None,
            defer_watcher_resume: false,
            reuse_status_panel_message: false,
            completion_tx: Some(tx),
            is_external_input_tui_direct: true,
            inflight_state: build_tui_direct_bridge_inflight_state(
                provider.clone(),
                channel,
                user,
                current,
                "prior turn",
                tmux,
                &temp.path().join("out.jsonl"),
                0,
                &lease,
            ),
        };
        spawn_fixture_bridge(
            shared.clone(),
            Arc::new(CancelToken::new()),
            stream_rx,
            bridge,
            None,
        );
    } else if signal == Some(true) {
        tx.send(BridgeCompletionSignal::Finalized).unwrap();
    } else {
        drop(tx);
    }
    let completion = tokio::time::timeout(Duration::from_secs(5), rx)
        .await
        .expect("bridge completes");
    if signal == Some(false) {
        assert_eq!(completion, Ok(BridgeCompletionSignal::EntryAborted));
    }
    let result = super::claude_idle_bridge::finish_idle_bridge_completion(
        Ok(completion),
        gateway.as_ref(),
        &provider,
        (channel, user, current),
        owned.map(MessageId::new),
        (tmux, &lease, anchor),
        streamed,
    )
    .await;
    assert_eq!(result.is_ok(), signal == Some(true));
    if signal != Some(true) {
        assert_eq!(
            result.unwrap_err(),
            "TUI-direct bridge entry aborted before authority"
        );
        assert_eq!(
            prompt_anchor_for_response(provider.as_str(), tmux, channel.get()),
            anchor
        );
    }
    if let Some(before) = before {
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
    assert!(!token.cancelled.load(Ordering::Relaxed));
    assert_eq!(
        super::super::mailbox_snapshot(&shared, channel)
            .await
            .active_user_message_id,
        Some(MessageId::new(880004))
    );
    // An entry abort may post its refusal notice, never a response body.
    assert!(
        gateway
            .bodies
            .lock()
            .unwrap()
            .iter()
            .all(|body| signal == Some(false)
                && body.starts_with("⚠️ 이번 턴을 시작하지 못했습니다")),
        "{}",
        gateway.traffic_dump()
    );
    let expected = if signal != Some(true) {
        owned
            .filter(|id| Some(*id) != durable && *id != 880004)
            .map(MessageId::new)
            .into_iter()
            .collect::<Vec<_>>()
    } else {
        vec![]
    };
    assert_eq!(*gateway.deleted.lock().unwrap(), expected);
}

#[cfg(unix)]
#[test]
fn s3t3_abort_deletes_only_owned_unreferenced_placeholder() {
    for owned in [Some(880003), Some(880005), Some(880004), None] {
        s3_completion_fixture(true, Some(false), owned, Some(880005));
    }
}

// #5464 S2 — the completion ACK partition, pinned by BEHAVIOR.
//
// `finish_idle_bridge_completion` accepts four completion dispositions, but
// has a fifth outcome when `Finalized` arrives with OUR uncommitted durable
// row: delivery validation returns `Err` and the prompt anchor must survive.
// `s3t1`/`s3t5` pin `EntryAborted`/`RecvError`, `s3t4` pins the absent/foreign
// `Finalized` acknowledgement, and `completion_timeout_is_not_an_ack...` pins
// `Err(Elapsed)`. The matching-own-row `Finalized` outcome is exercised in
// `bridge_completion::tests::tui_direct_bridge_completion_rejects_uncommitted_matching_inflight`;
// its retained-anchor assertion kills X6 (clearing before delivery validation).
// These checks keep the contract at `docs/relay-state-contract.md:41` — never
// use timeout-as-success, blind skip, or blind resend — executable on each
// completion path.
#[cfg(unix)]
#[test]
fn completion_timeout_is_not_an_ack_and_preserves_anchor() {
    let temp = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(temp.path());
    // Same environment -> dedupe order as `s3_completion_fixture`; held across
    // `block_on`, never across an `.await`, so no suppression is needed.
    let _dedupe_guard = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            use crate::services::discord::turn_bridge::BridgeCompletionSignal;
            use crate::services::tui_prompt_dedupe::{
                prompt_anchor_for_response, record_prompt_anchor,
            };
            let provider = ProviderKind::Claude;
            let channel = ChannelId::new(880_101);
            let user = MessageId::new(880_102);
            let current = MessageId::new(880_103);
            let tmux = "s2-completion-ack-partition";
            let lease = ExternalInputRelayLease::unassigned(Some(channel.get()));
            let gateway = Arc::new(S3Gateway::default());

            record_prompt_anchor(provider.as_str(), tmux, channel.get(), user.get());
            let anchor = prompt_anchor_for_response(provider.as_str(), tmux, channel.get());
            // PREMISE: without a recorded anchor every survival check below
            // would be `None == None` and this test would assert nothing.
            assert!(
                anchor.is_some(),
                "premise: the prompt anchor must exist before any disposition runs"
            );

            // A live sender keeps the receiver pending, so the zero deadline is
            // what resolves the timeout rather than a completion racing it.
            let (never_sent, pending_rx) = tokio::sync::oneshot::channel::<BridgeCompletionSignal>();
            let timed_out = tokio::time::timeout(Duration::ZERO, pending_rx).await;
            drop(never_sent);
            assert!(
                timed_out.is_err(),
                "premise: the fixture must produce a real Elapsed, not a completion"
            );
            let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel::<BridgeCompletionSignal>();
            drop(dropped_tx);
            let recv_error = dropped_rx.await;
            assert!(
                recv_error.is_err(),
                "premise: the dropped sender must produce a real RecvError"
            );

            // The ACK runs LAST: every non-ACK is checked against a live anchor.
            let dispositions = [
                (
                    "Err(Elapsed)",
                    timed_out,
                    Err(format!(
                        "TUI-direct bridge adapter timed out waiting for completion for provider {}",
                        provider.as_str()
                    )),
                ),
                (
                    "Ok(Ok(EntryAborted))",
                    Ok(Ok(BridgeCompletionSignal::EntryAborted)),
                    Err("TUI-direct bridge entry aborted before authority".to_string()),
                ),
                (
                    "Ok(Err(RecvError))",
                    Ok(recv_error),
                    Err("TUI-direct bridge entry aborted before authority".to_string()),
                ),
                (
                    "Ok(Ok(Finalized))",
                    Ok(Ok(BridgeCompletionSignal::Finalized)),
                    Ok(()),
                ),
            ];
            assert_eq!(
                dispositions
                    .iter()
                    .filter(|(_, _, expected)| expected.is_ok())
                    .count(),
                1,
                "expected table invariant: exactly one disposition must be Ok; production \
                 detection is handled by the per-arm assertion"
            );
            for (label, completion, expected) in dispositions {
                let is_ack = expected.is_ok();
                let result = super::claude_idle_bridge::finish_idle_bridge_completion(
                    completion,
                    gateway.as_ref(),
                    &provider,
                    (channel, user, current),
                    None,
                    (tmux, &lease, anchor),
                    true,
                )
                .await;
                assert_eq!(result, expected, "{label}: wrong completion disposition");
                assert_eq!(
                    prompt_anchor_for_response(provider.as_str(), tmux, channel.get()),
                    if is_ack { None } else { anchor },
                    "{label}: only the acknowledgement may clear the prompt anchor"
                );
            }
            assert!(
                gateway.deleted.lock().unwrap().is_empty(),
                "no disposition may delete a placeholder this adapter never created"
            );
        });
}

#[cfg(unix)]
fn drain_forwarded_idle_stream(
    prefix: Vec<StreamMessage>,
    rest: Vec<StreamMessage>,
) -> (Vec<StreamMessage>, usize) {
    let (reader_tx, reader_rx) = mpsc::channel();
    for message in rest {
        reader_tx.send(message).unwrap();
    }
    drop(reader_tx);
    let (bridge_tx, bridge_rx) = mpsc::channel();
    let text_frames = forward_idle_stream_into_bridge(prefix, reader_rx, bridge_tx);
    let forwarded: Vec<StreamMessage> = bridge_rx.into_iter().collect();
    (forwarded, text_frames)
}

#[cfg(unix)]
#[test]
fn idle_stream_finalizes_exactly_once_even_without_reader_done() {
    // Defensive: if the reader stream closes WITHOUT a terminal Done (e.g.
    // session died mid-stream), a synthetic Done is appended so the bridge
    // still finalizes — exactly once, never zero, never twice.
    let prefix = vec![StreamMessage::Text {
        content: "partial work".to_string(),
    }];
    let (forwarded, _) = drain_forwarded_idle_stream(prefix, Vec::new());

    let done_count = forwarded
        .iter()
        .filter(|m| matches!(m, StreamMessage::Done { .. }))
        .count();
    assert_eq!(
        done_count, 1,
        "missing reader Done must yield exactly one synthetic Done"
    );
    assert!(matches!(forwarded.last(), Some(StreamMessage::Done { .. })));
}

// ====================================================================
// #5833 S1 — `lease.turn_id` is the SAME-EXECUTION key. It already agrees
// across the runtime scanner, the observer and the claim log; S1 only makes
// it durable. These three tests pin the stamp, the wire compatibility of the
// new field, and the behaviour-equivalence of the builder's move into
// `synthetic_start/claim.rs`.
// ====================================================================

fn s1_lease_5833(turn_id: Option<&str>) -> ExternalInputRelayLease {
    ExternalInputRelayLease {
        hosted_source: None,
        channel_id: Some(42),
        turn_id: turn_id.map(str::to_string),
        session_key: Some("token:AgentDesk-claude-s1".to_string()),
        relay_owner: ExternalInputRelayOwner::BridgeAdapter,
        runtime_kind: Some(RuntimeHandoffKind::ClaudeTui),
        generation:
            crate::services::tui_prompt_dedupe::EXTERNAL_INPUT_RELAY_LEASE_GENERATION_UNRECORDED,
    }
}

/// S1T2: the new field is additive on the wire. A pre-#5833 row (no
/// `external_turn_id` key) still loads, with `None`, every other field intact;
/// a stamped row round-trips.
#[cfg(unix)]
#[test]
fn s5833_s1t2_legacy_rows_without_external_turn_id_still_deserialize() {
    let output_path = PathBuf::from("/tmp/adk-5833-s1.jsonl");
    let turn_id = "external:claude:42:AgentDesk-claude-s1:1788000000000";
    let stamped = build_tui_direct_synthetic_inflight_state(
        ProviderKind::Claude,
        ChannelId::new(42),
        MessageId::new(101),
        None,
        "typed in TUI",
        "AgentDesk-claude-s1",
        Some(&output_path),
        333,
        &s1_lease_5833(Some(turn_id)),
        RelayOwnerKind::None,
    );

    let round_tripped: InflightTurnState =
        serde_json::from_str(&serde_json::to_string(&stamped).expect("serialize stamped row"))
            .expect("stamped row round-trips");
    assert_eq!(round_tripped.external_turn_id.as_deref(), Some(turn_id));

    // Build the legacy shape by DELETING the key, so the fixture cannot drift
    // away from the real row schema the way a hand-written JSON blob would.
    let mut legacy: serde_json::Value =
        serde_json::to_value(&stamped).expect("serialize stamped row");
    assert!(
        legacy
            .as_object_mut()
            .expect("inflight rows serialize as JSON objects")
            .remove("external_turn_id")
            .is_some(),
        "the field must be present on a stamped row before removal"
    );
    let loaded: InflightTurnState =
        serde_json::from_value(legacy).expect("a pre-#5833 row must still deserialize");
    assert_eq!(
        loaded.external_turn_id, None,
        "a legacy row carries no execution key"
    );
    assert_eq!(loaded.session_key, stamped.session_key);
    assert_eq!(loaded.turn_source, stamped.turn_source);
    assert_eq!(loaded.user_msg_id, stamped.user_msg_id);
    assert_eq!(loaded.turn_nonce, stamped.turn_nonce);
    assert_eq!(loaded.output_path, stamped.output_path);
    assert_eq!(loaded.version, stamped.version);
}

// ====================================================================
// #4082 defect 1 — compact continuation records are neutral session notes.
// They must render through the existing classifier but must NOT select an
// external turn owner, start a synthetic inflight, or occupy the mailbox.
// Genuine typed TUI input keeps the existing synthetic-inflight path.
// ====================================================================

/// A rejected synthetic placeholder is deleted only when no committed or retry-pending terminal
/// cleanup owns it, and each decision is observed as a relay_delete event.
#[test]
fn failed_synthetic_placeholder_cleanup_spares_terminal_cleanup_protected_anchor() {
    use crate::services::discord::placeholder_cleanup::{
        PlaceholderCleanupOperation, PlaceholderCleanupOutcome, PlaceholderCleanupRecord,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};
    let _telemetry = crate::services::observability::lock_env_then_runtime();
    let temp = tempfile::tempdir().expect("temp runtime root");
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        temp.path(),
    );
    crate::services::observability::reset_for_tests();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(940_000_000_004_798);
    let rows = [
        (
            940_000_000_004_801,
            Some(PlaceholderCleanupOutcome::Succeeded),
            "skipped_committed_terminal",
        ),
        (
            940_000_000_004_802,
            Some(PlaceholderCleanupOutcome::failed("503 retry later")),
            "skipped_terminal_retry_pending",
        ),
        (940_000_000_004_803, None, "committed"),
    ];
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    let deletes = rt.block_on(async {
        let shared = super::super::make_shared_data_for_tests();
        let (log, _rest) = crate::services::discord::shared_state::test_rest::recording_mock(
            940_000_000_005_000,
            channel.get(),
        )
        .await;
        for (anchor, outcome, _) in rows.clone() {
            if let Some(outcome) = outcome {
                shared
                    .ui
                    .placeholder_cleanup
                    .record(PlaceholderCleanupRecord {
                        provider: provider.clone(),
                        channel_id: channel,
                        message_id: MessageId::new(anchor),
                        tmux_session_name: None,
                        operation: PlaceholderCleanupOperation::DeleteTerminal,
                        outcome,
                        source: "test",
                    });
            }
            await_within(
                synthetic_start_wiring::delete_failed_synthetic_owned_placeholder(
                    &shared,
                    &provider,
                    channel,
                    MessageId::new(anchor),
                    true,
                ),
                WAIT_CAP,
            )
            .await;
        }
        log.lock().unwrap().clone()
    });

    assert_eq!(deletes, vec![("DELETE".to_string(), rows[2].0)]);
    let observed: std::collections::HashMap<u64, String> =
        crate::services::observability::events::recent(500)
            .iter()
            .filter(|event| event.event_type == "relay_delete")
            .filter(|event| event.channel_id == Some(channel.get()))
            .map(|event| {
                (
                    event.payload["message_id"].as_u64().unwrap(),
                    event.payload["outcome"].as_str().unwrap().to_string(),
                )
            })
            .collect();
    let expected = rows
        .iter()
        .map(|(anchor, _, outcome)| (*anchor, outcome.to_string()))
        .collect();
    assert_eq!(observed, expected);
}

#[test]
fn claude_idle_transcript_scan_preserves_partial_trailing_jsonl() {
    let dir = tempfile::tempdir().expect("temp dir");
    let transcript = dir.path().join("transcript.jsonl");
    let complete = "{\"type\":\"system\",\"subtype\":\"init\",\"sessionId\":\"s1\"}\n";
    let partial = "{\"type\":\"user\",\"message\":{\"role\":\"user\"";
    std::fs::write(&transcript, format!("{complete}{partial}")).expect("write transcript");

    assert_eq!(
        scan_claude_idle_transcript_for_prompt(&transcript, 0).expect("scan partial"),
        ClaudeIdleTranscriptScan::NoPrompt {
            offset: complete.len() as u64,
        }
    );
}

/// #3540: the watermark-reset / jsonl-head-rotation re-scan must NOT mint a
/// phantom synthetic inflight. End-to-end at the scan→observe seam:
///   1. scan a transcript whose `user` entry carries a stable `uuid`;
///   2. feed (prompt, entry_id) to the relay observer → it relays
///      (`PublishedSshDirect`) and records the uuid;
///   3. simulate a head rotation: rewrite the transcript so the SAME entry
///      survives at a SHIFTED offset (head clipped) — its uuid is unchanged;
///   4. re-scan from offset 0 (watermark reset) and feed the same entry_id to
///      the observer → it is suppressed by IDENTITY
///      (`SuppressedReplayedEntry`), so the scanner's
///      `claude_idle_prompt_observation_should_tail_response` is FALSE and no
///      external-turn lease / synthetic claim is taken.
#[test]
fn watermark_reset_rescan_of_relayed_entry_does_not_resynthesize_turn() {
    let _dedupe_guard = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    crate::services::tui_prompt_dedupe::reset_state_for_tests();

    let dir = tempfile::tempdir().expect("temp dir");
    let transcript = dir.path().join("transcript.jsonl");
    let uuid = "1516634295270117460-uuid";
    let head = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"earlier answer\"}]},\"sessionId\":\"s1\"}\n";
    let prompt_line = format!(
        "{{\"type\":\"user\",\"uuid\":\"{uuid}\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"deploy to make=live\"}}]}},\"sessionId\":\"s1\"}}\n"
    );
    std::fs::write(&transcript, format!("{head}{prompt_line}")).expect("write transcript");

    // ---- (1)/(2): first scan + observe → relays, records uuid. ----
    let scan = scan_claude_idle_transcript_for_prompt(&transcript, 0).expect("first scan");
    let (prompt, entry_id) = match scan {
        ClaudeIdleTranscriptScan::Prompt {
            prompt, entry_id, ..
        } => (prompt, entry_id),
        other => panic!("expected Prompt, got {other:?}"),
    };
    assert_eq!(prompt, "deploy to make=live");
    assert_eq!(entry_id.as_deref(), Some(uuid));
    let first = crate::services::tui_prompt_dedupe::observe_prompt_by_tmux_with_entry_id_at(
        ProviderKind::Claude.as_str(),
        "tmux-3540",
        &prompt,
        entry_id.as_deref(),
        chrono::Utc::now(),
    );
    assert_eq!(
        first,
        crate::services::tui_prompt_dedupe::PromptObservation::PublishedSshDirect,
        "the freshly-typed prompt relays on first sighting"
    );
    assert!(
        claude_idle_prompt_observation_should_tail_response(first),
        "first sighting tails the response (mints the external turn)"
    );

    // ---- (3): head rotation — same entry survives at a SHIFTED offset. ----
    let new_head = "{\"type\":\"system\",\"subtype\":\"init\",\"sessionId\":\"s1\"}\n{\"type\":\"system\",\"subtype\":\"compact\",\"sessionId\":\"s1\"}\n";
    std::fs::write(&transcript, format!("{new_head}{prompt_line}"))
        .expect("rewrite transcript (rotation)");

    // ---- (4): watermark reset → re-scan from 0, same uuid → suppressed. ----
    let rescan = scan_claude_idle_transcript_for_prompt(&transcript, 0).expect("re-scan");
    let (re_prompt, re_entry_id) = match rescan {
        ClaudeIdleTranscriptScan::Prompt {
            prompt,
            entry_id,
            prompt_start_offset,
            ..
        } => {
            assert_eq!(
                prompt_start_offset,
                new_head.len() as u64,
                "the surviving entry is at a SHIFTED offset after head rotation"
            );
            (prompt, entry_id)
        }
        other => panic!("expected Prompt, got {other:?}"),
    };
    assert_eq!(
        re_entry_id.as_deref(),
        Some(uuid),
        "uuid survives the rotation"
    );
    let second = crate::services::tui_prompt_dedupe::observe_prompt_by_tmux_with_entry_id_at(
        ProviderKind::Claude.as_str(),
        "tmux-3540",
        &re_prompt,
        re_entry_id.as_deref(),
        chrono::Utc::now(),
    );
    assert_eq!(
        second,
        crate::services::tui_prompt_dedupe::PromptObservation::SuppressedReplayedEntry,
        "#3540: the already-relayed entry re-encountered after a watermark \
             reset / head rotation is suppressed by identity"
    );
    assert!(
        !claude_idle_prompt_observation_should_tail_response(second),
        "#3540 (the fix): a suppressed-replayed entry does NOT tail a \
             response, so no external-turn lease / synthetic claim is taken — the \
             phantom synthetic inflight is never created"
    );
    crate::services::tui_prompt_dedupe::reset_state_for_tests();
}

#[cfg(unix)]
#[test]
fn idle_response_tail_discord_send_failure_does_not_advance_runtime_binding_offset() {
    assert!(!tui_idle_tail_should_commit_runtime_binding_offset(
        "final answer",
        false
    ));
    assert!(tui_idle_tail_should_commit_runtime_binding_offset(
        "final answer",
        true
    ));
    assert!(tui_idle_tail_should_commit_runtime_binding_offset(
        "", false
    ));
}

/// #5833 DoD 4 — CONTENDING TURN IDENTITIES keep EXACTLY ONE relay owner.
///
/// Two identities race for one execution of `(claude, <tmux>)`: the EXTERNAL
/// SYNTHETIC turn, keyed `external:<provider>:<channel>:<tmux>:<epoch_ms>` by
/// `external_input_turn_id`, and the DISCORD ANCHOR turn for the same pane,
/// which mints its own key from a later observation timestamp. #5838 persisted
/// `lease.turn_id` as the same-execution key, so the store can now answer which
/// identity owns this execution's relay; this fixture asks it under contention.
///
/// The invariant is a relayer count of EXACTLY ONE — never zero (a GAP), never
/// two (a DUPLICATE) — pinned on three axes: (1) each production resolution
/// names one owner, and that owner yields one relayer under the production
/// spawn predicates; (2) the REGISTRY, not the identity's vantage point,
/// decides that owner, so the two cannot split it; (3) the single
/// `(provider, tmux)` lease slot then
/// names exactly one key, leaving the superseded identity unreadable as a
/// second live owner.
#[cfg(unix)]
#[test]
fn contending_turn_identities_keep_exactly_one_relay_owner() {
    let root = tempfile::tempdir().expect("isolated runtime root");
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let _dedupe = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());

    let shared = super::super::make_shared_data_for_tests();
    let channel = ChannelId::new(5_833_540_000_001);
    let tmux = "AgentDesk-5833-contending-identity";
    let output_path = root.path().join("transcript.jsonl");

    // The LIVE watcher covering this output is the registry state BOTH
    // contending identities observe; without it every resolution is trivially
    // BridgeAdapter and the contention has nothing it could split.
    shared
        .tmux_watchers
        .insert(channel, test_watcher_handle(tmux, &output_path));

    let observed_at = chrono::DateTime::from_timestamp_millis(1_788_000_000_000).unwrap();
    let turn_id = |at| {
        super::relay_ownership::external_input_turn_id(
            ProviderKind::Claude.as_str(),
            channel,
            tmux,
            at,
        )
    };
    let synthetic_turn_id = turn_id(observed_at);
    let anchor_turn_id = turn_id(observed_at + chrono::Duration::milliseconds(1));
    assert_ne!(
        synthetic_turn_id, anchor_turn_id,
        "the fixture must actually contend: two distinct identities, not one repeated"
    );

    // Relayers a resolved owner produces on the non-deferred path: the
    // observer's BridgeAdapter idle tail, plus the watcher when it owns.
    let live_relayer_count = |owner: ExternalInputRelayOwner| -> usize {
        usize::from(observer_should_spawn_bridge_tail(false, owner))
            + usize::from(owner == ExternalInputRelayOwner::TmuxWatcher)
    };

    // Axis 1: both production resolutions, on both sides of the session-bound
    // delivery switch, name one owner and leave exactly one relayer.
    //
    // Axis 2: the two identities meet that ONE registry from DIFFERENT vantage
    // points. The synthetic turn carries the transcript path its observation
    // resolved; the anchor turn contends before that resolution, and production
    // passes the absent path straight through (`relay_output_path.as_deref()`,
    // `record_observed_external_turn_lease`). The registry, not the vantage
    // point, must decide — a split IS the DUPLICATE, one identity standing the
    // watcher down while the other spawns a bridge tail beside it.
    let uncovered_path = root.path().join("superseded-transcript.jsonl");
    for session_bound in [false, true] {
        let owner = external_input_relay_owner_for_watchers(
            &shared.tmux_watchers,
            tmux,
            Some(&output_path),
            session_bound,
        );
        assert_eq!(
            live_relayer_count(owner),
            1,
            "session_bound={session_bound}: a resolved owner must leave exactly one relayer"
        );
        assert_eq!(
            external_input_relay_owner_for_watchers(
                &shared.tmux_watchers,
                tmux,
                None,
                session_bound,
            ),
            owner,
            "session_bound={session_bound}: an identity contending before its transcript \
             path resolves reads the same registry and must not split the owner"
        );
        assert_eq!(
            external_input_relay_owner_for_watchers(
                &shared.tmux_watchers,
                tmux,
                Some(&uncovered_path),
                session_bound,
            ),
            ExternalInputRelayOwner::BridgeAdapter,
            "session_bound={session_bound}: control — the resolution really reads the \
             registry, so an output this live watcher does not cover is not its to relay"
        );
    }
    let resolved = super::relay_ownership::external_input_relay_owner_for_output(
        &shared,
        tmux,
        Some(&output_path),
    );
    assert_eq!(
        live_relayer_count(resolved),
        1,
        "external_input_relay_owner_for_output must resolve to exactly one relayer"
    );

    // Axis 3: both identities record into the ONE `(provider, tmux)` slot.
    let contending_lease = |turn_id: &str| ExternalInputRelayLease {
        hosted_source: None,
        channel_id: Some(channel.get()),
        turn_id: Some(turn_id.to_string()),
        session_key: Some(format!("token:{tmux}")),
        relay_owner: resolved,
        runtime_kind: Some(RuntimeHandoffKind::ClaudeTui),
        generation:
            crate::services::tui_prompt_dedupe::EXTERNAL_INPUT_RELAY_LEASE_GENERATION_UNRECORDED,
    };
    let synthetic_lease = crate::services::tui_prompt_dedupe::record_external_input_turn_lease(
        ProviderKind::Claude.as_str(),
        tmux,
        contending_lease(&synthetic_turn_id),
    );
    let anchor_lease = crate::services::tui_prompt_dedupe::record_external_input_turn_lease(
        ProviderKind::Claude.as_str(),
        tmux,
        contending_lease(&anchor_turn_id),
    );
    assert_ne!(
        synthetic_lease.generation, anchor_lease.generation,
        "each record must be a distinguishable identity, not a value-equal reuse"
    );

    let live = crate::services::tui_prompt_dedupe::external_input_relay_lease(
        ProviderKind::Claude.as_str(),
        tmux,
        channel.get(),
    )
    .expect("the contended execution must still hold a lease (zero owners is the GAP)");
    assert_eq!(
        live.generation, anchor_lease.generation,
        "one slot, one live lease: the superseded identity is not separately readable"
    );
    assert_eq!(
        live.turn_id.as_deref(),
        Some(anchor_turn_id.as_str()),
        "the surviving same-execution key names exactly one contending identity"
    );
    assert_eq!(
        live_relayer_count(live.relay_owner),
        1,
        "the surviving lease must still name exactly one relayer"
    );
}

mod scenario_census_e2e;

#[cfg(all(test, unix))]
mod synthetic_bridge_handoff_pg_tests;

#[cfg(unix)]
#[path = "tests/native_pin_retry_tests.rs"]
mod native_pin_retry_tests;
#[cfg(unix)]
mod synthetic_terminal_ordering_tests;

#[cfg(unix)]
mod retired_pending_start_claim_tests;

#[cfg(unix)]
mod pending_start_worker_claim_tests;

#[cfg(unix)]
mod herdr_synthetic_claim_window_tests;

#[cfg(unix)]
mod relayerless_claim_tests {
    // #6210: a TUI-direct claim must leave a deliverer when the supervisor producer
    // outlives the tmux watcher.
    use super::*;
    use crate::services::discord::inflight;
    use crate::services::discord::session_relay_sink::tests::idle_relay_harness::{
        IdleRelayHarness, PAYLOAD, live_watcher,
    };

    fn enable_session_bound_delivery() {
        let health = Arc::new(crate::services::discord::health::HealthRegistry::new());
        crate::services::discord::session_relay_sink::SessionBoundDiscordRelaySink::new(health)
            .enable_delivery_for_test();
    }

    async fn claim(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        tmux: &str,
        anchor: u64,
    ) -> synthetic_start::TuiDirectSyntheticTurnClaim {
        synthetic_start::claim_tui_direct_synthetic_turn(
            shared,
            &ProviderKind::Claude,
            channel,
            tmux,
            "prompt",
            MessageId::new(anchor),
            &s1_lease_5833(Some(&format!("turn-6210-{anchor}"))),
        )
        .await
    }

    fn bind_transcript(tmux: &str, transcript: &Path) {
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
            tmux,
            crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: transcript.to_str().expect("utf8 path").to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: None,
                last_offset: 0,
                relay_last_offset: None,
            },
        );
    }

    fn reclaim(shared: &SharedData, channel: ChannelId) -> inflight::OrphanRelayReclaimOutcome {
        let pin = inflight::InflightEpisodePin::from_state(&row(channel));
        let claude = ProviderKind::Claude;
        inflight::reclaim_watcherless_session_bound_relay_owner(
            shared,
            &claude,
            channel.get(),
            &pin,
        )
    }

    /// `row` as if its last update was `secs` ago.
    fn aged(row: &inflight::InflightTurnState, secs: i64) -> inflight::InflightTurnState {
        let mut row = row.clone();
        let then = chrono::Local::now() - chrono::Duration::seconds(secs);
        row.updated_at = then.format("%Y-%m-%d %H:%M:%S").to_string();
        row
    }

    fn row(channel: ChannelId) -> inflight::InflightTurnState {
        inflight::load_inflight_state(&ProviderKind::Claude, channel.get()).expect("claimed row")
    }

    /// The watcher, on an alias of the transcript, dies between the owner decision and the save.
    /// The pinned reclaim recovers the row; the idle relay waits the 300 s age, then sends once.
    #[tokio::test(flavor = "current_thread")]
    async fn watcher_lost_between_owner_decision_and_save_is_sent_once_after_the_age() {
        let root = tempfile::tempdir().expect("isolated inflight root");
        let _env = crate::config::set_agentdesk_root_for_test(root.path());
        enable_session_bound_delivery();
        let channel = ChannelId::new(6_210_005);
        let tmux = "AgentDesk-claude-6210-race-a";
        let mut harness = IdleRelayHarness::start(root.path(), channel.get(), tmux).await;
        let shared = harness.shared.clone();
        bind_transcript(tmux, &harness.transcript);
        let alias = root.path().join("race-a-alias.jsonl");
        std::os::unix::fs::symlink(&harness.transcript, &alias).expect("transcript alias");
        let watcher = live_watcher(tmux, alias.to_str().expect("utf8 path"));
        let cancel = watcher.cancel.clone();
        shared.tmux_watchers.insert(channel, watcher);

        let entered = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        *synthetic_start::bridge_handoff::ADMISSION_PAUSE
            .lock()
            .unwrap() = Some((channel.get(), entered.clone(), resume.clone()));
        let claiming = tokio::spawn({
            let shared = shared.clone();
            async move { claim(&shared, channel, tmux, 6_210_105).await }
        });
        entered.notified().await;
        assert!(shared.tmux_watchers.remove(&channel).is_some());
        cancel.store(true, Ordering::Release);
        resume.notify_one();
        let claim = claiming.await.expect("claim task");
        assert!(claim.claimed);
        assert_eq!(
            claim.relay_owner,
            ExternalInputRelayOwner::SessionBoundRelay
        );
        assert!(!observer_should_spawn_bridge_tail(false, claim.relay_owner));

        let start = row(channel).turn_start_offset.expect("turn start");
        let mut transcript = std::fs::read(&harness.transcript).expect("transcript");
        transcript.extend_from_slice(PAYLOAD.as_bytes());
        std::fs::write(&harness.transcript, &transcript).expect("turn output");
        tokio::time::sleep(std::time::Duration::from_millis(11_000)).await;
        assert!(harness.sent().is_empty(), "black-holed until reclaimed");

        assert_eq!(
            reclaim(&shared, channel),
            inflight::OrphanRelayReclaimOutcome::Downgraded
        );
        let reclaimed = row(channel);
        assert_eq!(reclaimed.effective_relay_owner_kind(), RelayOwnerKind::None);
        let stale =
            |secs| inflight::ownerless_external_input_inflight_is_stale(&aged(&reclaimed, secs));
        assert!(
            !stale(0) && !stale(295) && stale(301),
            "300 s ownerless age"
        );
        tokio::time::sleep(std::time::Duration::from_millis(2_000)).await;
        assert!(
            harness.sent().is_empty(),
            "a fresh reclaimed row waits for the age"
        );

        // Age the row past the threshold, as 300 s of quiet would.
        let path = root.path().join(format!(
            "runtime/discord_inflight/claude/{}.json",
            channel.get()
        ));
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&aged(&reclaimed, 301)).unwrap(),
        )
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(3_000)).await;
        let sent = harness.sent();
        assert_eq!(sent.len(), 1, "exactly one send: {sent:?}");
        assert_eq!(sent[0].relay_range, Some((start, transcript.len() as u64)));
        harness.stop().await;
    }
}

#[cfg(unix)]
mod fenced_admission_tests;

#[cfg(unix)]
mod codex_direct_owner_tests;

#[cfg(unix)]
async fn observed_prompt_note_on_wire(active_loop: bool) -> serde_json::Value {
    use crate::services::discord::admin_host_guard::tests::Recorder;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let api = if active_loop {
        // A lost receipt ends the active path immediately after its real note POST.
        Recorder::start_with(Arc::new(|_, _| {
            Some(serde_json::json!({"receipt": "unreadable"}))
        }))
        .await
    } else {
        Recorder::start().await
    };
    let registry = Arc::new(super::super::health::HealthRegistry::new());
    let mut shared = super::super::make_shared_data_for_tests_with_storage(None);
    Arc::get_mut(&mut shared).unwrap().health_registry = (&registry).into();
    let channel = ChannelId::new(if active_loop { 74_190_202 } else { 74_190_201 });
    shared.settings.write().await.allowed_channel_ids = vec![channel.get()];
    registry.register("claude".into(), shared.clone()).await;
    let _http = super::super::shared_state::test_rest::install(api.http.clone());
    let tmux = format!("p2-mentions-{}", uuid::Uuid::new_v4());
    shared
        .tmux_watchers
        .restore_owner_channel_for_tmux_session(&tmux, channel);
    let body = if active_loop {
        "/loop @everyone @here <@&5678> <@1234> inspect relay"
    } else {
        "<local-command-stdout>@everyone @here <@&5678> <@1234> local result</local-command-stdout>"
    };
    let kind = if active_loop {
        "/loop"
    } else {
        "local-command-stdout"
    };
    let rendered = format_slash_command_control_note(&tmux, kind, body);
    assert!(rendered.contains("@everyone @here ‹@&5678› ‹@1234›"));
    let prompt = local_control_prompt(&tmux, body, "p2-mentions-entry");
    tokio::time::timeout(
        Duration::from_secs(5),
        relay_observed_prompt(&shared, prompt),
    )
    .await
    .expect("observed prompt reaches its POST boundary");

    if active_loop {
        assert!(
            super::super::inflight::load_inflight_state_read_only(
                &ProviderKind::Claude,
                channel.get()
            )
            .is_none(),
            "the invalid receipt must return before creating the synthetic inflight"
        );
    }
    let calls = api.take();
    assert_eq!(calls.len(), 1, "one actual observed note POST: {calls:?}");
    let prefix = format!("POST /api/v10/channels/{}/messages ", channel.get());
    let body: serde_json::Value = serde_json::from_str(
        calls[0]
            .strip_prefix(&prefix)
            .expect("actual observed note POST"),
    )
    .unwrap();
    assert_eq!(body["content"], rendered);
    body
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn local_stdout_note_p2_allowed_mentions_preserve_rendered_body() {
    for active_loop in [false, true] {
        let body = observed_prompt_note_on_wire(active_loop).await;
        assert_eq!(
            body["allowed_mentions"]["parse"],
            serde_json::json!(["users"])
        );
    }
}

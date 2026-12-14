use super::super::inflight::synthetic_claim::clear_external_input_bridge_lease_if_current;
use super::injected_prompt_policy::slash_command_control_kind;
use super::*;
#[cfg(unix)]
use crate::services::discord::gateway::TurnGateway;
use crate::services::discord::session_notice::observed_prompt_decision::is_local_only_slash_command_prompt;

fn compact_command_name_first_stub() -> &'static str {
    "<command-name>/compact</command-name>\n            <command-message>compact</command-message>\n            <command-args></command-args>"
}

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
             is skipped, which would leave a stale BridgeAdapter lease"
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

    assert!(!clear_external_input_bridge_lease_if_current(
        &ProviderKind::Claude,
        tmux,
        ChannelId::new(channel_id),
        &lease,
    ));
    assert!(!clear_external_input_bridge_lease_if_current(
        &ProviderKind::Claude,
        tmux,
        ChannelId::new(channel_id),
        &stored,
    ));
    assert_eq!(
        crate::services::tui_prompt_dedupe::external_input_relay_lease(provider, tmux, channel_id),
        Some(stored),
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

#[cfg(unix)]
#[derive(Default)]
struct S3Gateway {
    local_delivery: bool,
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

    let uncovered_path = root.path().join("superseded-transcript.jsonl");
    for session_bound in [false, true] {
        let owner = external_input_relay_owner_for_watchers(
            &shared.tmux_watchers,
            tmux,
            Some(&output_path),
            session_bound,
        );
        assert_eq!(
            owner,
            if session_bound {
                ExternalInputRelayOwner::BridgeAdapter
            } else {
                ExternalInputRelayOwner::TmuxWatcher
            },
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
    assert_eq!(live.relay_owner, resolved);
    assert!(!clear_external_input_bridge_lease_if_current(
        &ProviderKind::Claude,
        tmux,
        channel,
        &synthetic_lease,
    ));
    assert_eq!(
        crate::services::tui_prompt_dedupe::external_input_relay_lease(
            ProviderKind::Claude.as_str(),
            tmux,
            channel.get(),
        ),
        Some(live),
    );
}

#[cfg(unix)]
mod synthetic_terminal_ordering_tests;

#[cfg(unix)]
mod retired_pending_start_claim_tests;

#[cfg(unix)]
mod pending_start_worker_claim_tests;

#[cfg(unix)]
mod herdr_synthetic_claim_window_tests;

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
    if active_loop {
        synthetic_start::tests::install_covering_watcher(&shared, channel, &tmux, "");
    } else {
        shared
            .tmux_watchers
            .restore_owner_channel_for_tmux_session(&tmux, channel);
    }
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

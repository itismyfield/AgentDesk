use super::injected_prompt_policy::slash_command_control_kind;
use super::*;
use crate::services::discord::session_notice::observed_prompt_decision::is_local_only_slash_command_prompt;

fn compact_command_name_first_stub() -> &'static str {
    "<command-name>/compact</command-name>\n            <command-message>compact</command-message>\n            <command-args></command-args>"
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

/// S1T2: the new field is additive on the wire. A pre-#5833 row (no
/// `external_turn_id` key) still loads, with `None`, every other field intact;
/// a stamped row round-trips.
#[cfg(unix)]
#[test]
fn s5833_s1t2_legacy_rows_without_external_turn_id_still_deserialize() {
    let turn_id = "external:claude:42:agentdesk-claude-s1:1788000000000";
    let mut stamped = InflightTurnState::new(
        ProviderKind::Claude,
        42,
        None,
        TUI_DIRECT_SYNTHETIC_OWNER_USER_ID,
        101,
        101,
        "typed in TUI".into(),
        Some("native-s1".into()),
        Some("agentdesk-claude-s1".into()),
        Some("/tmp/adk-5833-s1.jsonl".into()),
        None,
        333,
    );
    stamped.turn_source = TurnSource::ExternalInput;
    stamped.external_turn_id = Some(turn_id.into());
    stamped.session_key = Some("token:agentdesk-claude-s1".into());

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

#[test]
fn watermark_reset_rescan_of_relayed_entry_does_not_resynthesize_turn() {
    let _dedupe_guard = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    crate::services::tui_prompt_dedupe::reset_state_for_tests();

    let dir = tempfile::tempdir().expect("temp dir");
    let transcript = dir.path().join("transcript.jsonl");
    let uuid = "1516934068966000000-uuid";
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
    crate::services::tui_prompt_dedupe::reset_state_for_tests();
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn approved_control_note_on_wire_preserves_mentions_without_claiming_a_turn() {
    use crate::services::discord::admin_host_guard::tests::Recorder;
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let api = Recorder::start().await;
    let shared = super::super::make_shared_data_for_tests_with_storage(None);
    let channel = ChannelId::new(74_190_201);
    let logical = format!("p2-mentions-{}", uuid::Uuid::new_v4());
    let body = "/clear @everyone @here <@&5678> <@1234>";
    let prompt = local_control_prompt(&logical, body, "p2-mentions-entry");
    let rendered = format_slash_command_control_note(&logical, "/clear", body);
    assert!(rendered.contains("@everyone @here ‹@&5678› ‹@1234›"));
    relay_observed_prompt(&shared, prompt.clone()).await;
    assert!(
        api.take().is_empty(),
        "an unowned observation cannot announce"
    );
    synthetic_start_wiring::post_suppressed_injection_note(
        &api.http,
        channel,
        &prompt,
        InjectedPromptClass::SlashCommandControl,
        Some("/clear"),
    )
    .await;
    let writes: Vec<_> = api
        .take()
        .into_iter()
        .filter(|call| !call.starts_with("GET "))
        .collect();
    let [post] = writes.as_slice() else {
        panic!("expected one approved note POST: {writes:?}");
    };
    let prefix = format!("POST /api/v10/channels/{}/messages ", channel.get());
    let posted: serde_json::Value =
        serde_json::from_str(post.strip_prefix(&prefix).unwrap()).unwrap();
    assert_eq!(posted["content"], rendered);
    assert_eq!(
        posted["allowed_mentions"]["parse"],
        serde_json::json!(["users"])
    );
    assert!(
        super::super::inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get())
            .is_none()
    );
    assert!(
        super::super::mailbox_snapshot(&shared, channel)
            .await
            .cancel_token
            .is_none()
    );
}

#[cfg(unix)]
mod fenced_admission_tests;

#[cfg(unix)]
mod codex_direct_owner_tests;

#[cfg(unix)]
#[test]
fn durable_channel_binding_wins_over_stale_rehydration_mirror() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let name = format!(
        "AgentDesk-claude-owner-binding-{}",
        uuid::Uuid::new_v4().simple()
    );
    crate::services::tui_prompt_dedupe::register_tmux_channel(&name, 456);
    assert_eq!(resolve_known_tmux_channel_id(&shared, &name), Some(456));

    crate::services::tmux_common::write_tmux_channel_binding(&name, 123).unwrap();
    assert_eq!(resolve_known_tmux_channel_id(&shared, &name), Some(123));

    let unknown = format!("{name}-unknown");
    assert_eq!(resolve_known_tmux_channel_id(&shared, &unknown), None);
}

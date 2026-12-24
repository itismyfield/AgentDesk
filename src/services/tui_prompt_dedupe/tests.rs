use super::*;

fn reset_state() {
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    *state = TuiPromptDedupeState::default();
    Instant::reset();
}

#[cfg(test)]
#[cfg(unix)]
mod continuation_tests {
    use super::*;

    /// Claude reports the continuation's transcript, here next to the one the pane is bound to.
    fn adopt(command: &str, payload: &str) -> Option<(String, String)> {
        let tmux = resolve_tmux_session_name("claude", command).unwrap();
        let bound = runtime_binding_for_tmux_session(&tmux).unwrap().output_path;
        let path = std::path::Path::new(&bound).with_file_name(format!("{payload}.jsonl"));
        let payload_json = serde_json::json!({ "transcript_path": path });
        let hook = binding_events::HookSignal::from_payload("stop", &payload_json);
        adopt_claude_continuation_session(command, payload, &hook)
            .expect("no binding event failure")
    }

    /// A Claude transcript's first line, which names its session.
    fn first_row(session: &str) -> String {
        format!(
            "{}\n",
            serde_json::json!({"type": "mode", "sessionId": session})
        )
    }

    #[test]
    fn claude_hook_payload_adopts_sibling_continuation_once_without_cursor_reset() {
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        reset_state();
        let tmp = tempfile::tempdir().unwrap();
        let old_session = uuid::Uuid::new_v4().to_string();
        let new_session = uuid::Uuid::new_v4().to_string();
        let old_path = tmp.path().join(format!("{old_session}.jsonl"));
        let new_path = tmp.path().join(format!("{new_session}.jsonl"));
        std::fs::write(&old_path, first_row(&old_session)).unwrap();
        std::fs::write(&new_path, first_row(&new_session)).unwrap();
        let tmux = format!("tmux-4423-continuation-{}", std::process::id());
        register_provider_session("claude", &old_session, &tmux);
        register_tmux_runtime_binding(
            &tmux,
            TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: old_path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(old_session.clone()),
                last_offset: 99,
                relay_last_offset: Some(99),
            },
        );

        let adopted =
            adopt(&old_session, &new_session).expect("safe sibling continuation adoption");
        assert_eq!(adopted.0, tmux);
        assert_eq!(adopted.1, new_path.display().to_string());
        let binding = runtime_binding_for_tmux_session(&tmux).unwrap();
        assert_eq!(binding.session_id.as_deref(), Some(new_session.as_str()));
        assert_eq!(binding.output_path, new_path.display().to_string());
        assert_eq!(binding.last_offset, 0);
        assert_eq!(
            provider_session_for_tmux("claude", &tmux).as_deref(),
            Some(old_session.as_str()),
            "future waits must keep using the live process's cached hook command UUID"
        );

        assert!(adopt(&old_session, &new_session).is_some());
        let mut progressed = runtime_binding_for_tmux_session(&tmux).unwrap();
        progressed.last_offset = 4;
        register_tmux_runtime_binding(&tmux, progressed);
        assert!(adopt(&old_session, &new_session).is_some());
        assert_eq!(
            runtime_binding_for_tmux_session(&tmux).unwrap().last_offset,
            4,
            "subsequent old-query/new-payload hooks must not rewind the adopted cursor"
        );
    }

    /// #5212. Every hook after the first one takes the "already adopted" early
    /// return, so that branch is the only thing keeping the adopted-session
    /// authority young. Without its write the authority is a write-once fact
    /// stamped at the first adoption: a pane outliving `ROTATION_RECORD_TTL` loses
    /// it to the prune while Claude still runs the adopted session, and rehydration
    /// reverts delivery to the launch script's stale UUID (#5188). The prune has
    /// one observable effect — the pane's authority is gone — so the test puts the
    /// store in that state through the production retirement path and re-reports.
    /// A branch that restates the authority writes the record back; one that only
    /// reads leaves it missing for the rest of the pane's life.
    #[test]
    fn hook_re_report_restates_the_adopted_session_authority() {
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let _rotations = lock_claude_session_rotations_for_tests();
        reset_state();
        let tmp = tempfile::tempdir().unwrap();
        let command_session = uuid::Uuid::new_v4().to_string();
        let payload_session = uuid::Uuid::new_v4().to_string();
        let adopted_path = tmp.path().join(format!("{payload_session}.jsonl"));
        std::fs::write(&adopted_path, first_row(&payload_session)).unwrap();
        let tmux = format!("tmux-5212-readopt-{}", std::process::id());
        // The pane already adopted `payload_session`; the live Claude process still
        // addresses hooks with its cached launch-time UUID.
        register_provider_session("claude", &command_session, &tmux);
        register_tmux_runtime_binding(
            &tmux,
            TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: adopted_path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(payload_session.clone()),
                last_offset: 12,
                relay_last_offset: Some(12),
            },
        );

        let adopted = adopt(&command_session, &payload_session)
            .expect("a re-report of the adopted session still resolves the pane");
        assert_eq!(adopted, (tmux.clone(), adopted_path.display().to_string()));
        assert!(
            claude_session_rotation_for_tmux(&tmux).is_none(),
            "this branch records no rotation, so its own authority write is the \
         only one on this path"
        );
        assert_eq!(
            hook_adopted_claude_session_id(&tmux).as_deref(),
            Some(payload_session.as_str()),
            "a hook that re-reports an already-adopted session must still state the \
         adopted-session authority"
        );

        // What ROTATION_RECORD_TTL leaves behind 12h after a write-once stamp.
        assert!(forget_hook_adopted_claude_session_id(&tmux));
        assert!(hook_adopted_claude_session_id(&tmux).is_none());

        // The pane is alive and keeps reporting, which is what makes 12h
        // unreachable in production.
        adopt(&command_session, &payload_session)
            .expect("a still-bound pane keeps adopting on every later hook");
        assert_eq!(
            hook_adopted_claude_session_id(&tmux).as_deref(),
            Some(payload_session.as_str()),
            "the re-report must RESTATE the authority with a fresh record, not read \
         it: an authority written once at adoption is pruned at \
         ROTATION_RECORD_TTL and rehydration reverts the pane to the launch \
         script's frozen transcript (#5188)"
        );
        assert_eq!(
            runtime_binding_for_tmux_session(&tmux).unwrap().last_offset,
            12,
            "and the refresh must not rewind the adopted continuation cursor"
        );
    }
}

/// A running turn's input opens with `[User:` yet is never a new turn's relay echo or a machine
/// event, whatever its body quotes.
#[test]
fn an_inject_header_is_neither_a_relayed_prompt_nor_a_machine_event() {
    use crate::services::tui_input::human_frame::{history, plain_inject};
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let transcript = tempfile::NamedTempFile::new().unwrap();
    let inject = |nonce: &str, body: &str| {
        let frame = plain_inject("", "100000000000000072", "0hbujang", nonce, body);
        let who = ("claude", "inject-pane", nonce, "100000000000000072");
        history::register(who, transcript.path(), 0, &frame).unwrap();
        frame
    };
    let quoting = inject("abcdef12", "see [User: bob (ID: 5)] above");
    assert!(!is_discord_relayed_user_prompt(&quoting));
    let xml = "<subagent_notification>{\"status\":{\"completed\":\"x\"}}</subagent_notification>";
    assert!(!is_user_prefixed_subagent_notification_machine_event(
        &inject("0123abcd", xml)
    ));
}

#[test]
fn context_prefixed_relays_do_not_inherit_a_plain_frames_injection_history() {
    use crate::services::tui_input::human_frame::{history, idle};

    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let transcript = tempfile::NamedTempFile::new().unwrap();
    let pane = "context-prefixed-relay";
    let plain = idle("ann", "7", "same body");
    let paste =
        |text: &str| format!("<pasted_content id=\"dfd9\">\n{text}\n</pasted_content id=\"dfd9\">");
    let observe = |prompt: &str| observe_prompt_by_tmux("claude", pane, prompt);
    assert!(is_discord_relayed_user_prompt(&plain));
    assert_eq!(observe(&plain), PromptObservation::Ignored);

    history::register(
        ("claude", pane, "abcdef12", "7"),
        transcript.path(),
        0,
        &plain,
    )
    .unwrap();
    assert!(!is_discord_relayed_user_prompt(&plain));
    assert_eq!(observe(&plain), PromptObservation::InjectedSteer);
    assert_eq!(observe(&paste(&plain)), PromptObservation::InjectedSteer);
    for prefix in [
        "[File uploaded] photo.png → /tmp/photo.png (24 bytes)",
        "[Reply context — replied-to message]\nAuthor: ann\nprior text",
    ] {
        let prompt = format!("{prefix}\n\n{plain}");
        for form in [&prompt, &paste(&prompt)] {
            assert!(is_discord_relayed_user_prompt(form), "{form}");
            assert_eq!(observe(form), PromptObservation::Ignored, "{form}");
        }
    }
}

#[test]
fn observe_skips_discord_relayed_user_line_without_ledger_3527() {
    // #3527: a re-observed `[User:]` relay line WITHOUT a discord-originated
    // ledger entry (simulating a quiescence-timeout re-observation after the
    // entry was consumed/expired) must NOT publish an SSH-direct turn and must
    // not record an ExternalInput lease — otherwise it posts a spurious 직접
    // 주입 notice + orphan placeholder panel.
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    assert_eq!(
        observe_prompt_by_tmux(
            "claude",
            "tmux-3527",
            "[User: 0hbujang (ID: 900000000004865321)] A부턱ㄱ"
        ),
        PromptObservation::Ignored
    );
}

#[test]
fn observe_publishes_user_prefixed_subagent_notification_machine_event_3818() {
    // #3818 regression: Codex subagent completions can be wrapped by
    // Provider Session Reuse and the Discord author prefix before the TUI
    // observer sees them. The #3527 self-relay filter must not swallow these
    // terminal machine events, or the card renderer never gets a chance to
    // hide the raw XML envelope from Discord.
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let prompt = "[Provider Session Reuse]\n\
The prior authoritative Discord, role, and tool instructions already present in this \
Codex thread still apply. Treat only this turn's user request, reply context, uploaded \
files, and memory recall below as new actionable input.\n\n\
[User: 0hbujang (ID: 100000000000000072)] No response requested.\n\
<subagent_notification>{\"agent_path\":\"/tmp/private\",\"status\":{\"completed\":\"Review complete.\"}}</subagent_notification>";

    assert_eq!(
        observe_prompt_by_tmux("codex", "tmux-3818", prompt),
        PromptObservation::PublishedSshDirect,
        "start-anchored subagent_notification must bypass the [User:] duplicate filter"
    );

    let chrome_before_user = "[Provider Session Reuse]\n\
The prior authoritative Discord, role, and tool instructions already present in this \
Codex thread still apply. Treat only this turn's user request, reply context, uploaded \
files, and memory recall below as new actionable input.\n\n\
No response requested.\n\
[User: 0hbujang (ID: 100000000000000072)] \
<subagent_notification>{\"agent_path\":\"/tmp/private\",\"status\":{\"completed\":\"Review complete.\"}}</subagent_notification>";
    assert_eq!(
        observe_prompt_by_tmux("codex", "tmux-3818-chrome-first", chrome_before_user),
        PromptObservation::PublishedSshDirect,
        "TUI chrome before the Discord author prefix must not re-enable the [User:] duplicate filter"
    );
}

#[test]
fn publishes_unmatched_prompt() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();

    assert_eq!(
        observe_prompt_by_tmux("claude", "tmux-a", "typed over ssh"),
        PromptObservation::PublishedSshDirect
    );
}

#[test]
fn local_compact_entry_id_is_recorded_only_after_a_successful_note_delivery() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let now = Utc::now();

    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "claude",
            "tmux-local-compact",
            "/compact",
            Some("compact-entry-1"),
            now,
        ),
        PromptObservation::PublishedSshDirect,
    );
    // This test deliberately has no subscriber. A broadcast miss, absent
    // owner/channel/http, or Discord send error never calls the delivery
    // acknowledgement helper, so an exact later replay must still publish.
    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "claude",
            "tmux-local-compact",
            "/compact",
            Some("compact-entry-1"),
            now,
        ),
        PromptObservation::PublishedSshDirect,
        "without a confirmed note delivery, an exact local entry replay is not suppressed"
    );

    // The relay calls this only from the successful `channel.say` branch.
    record_local_only_entry_id_after_note_delivery(&ObservedTuiPrompt {
        provider: "claude".to_string(),
        tmux_session_name: "tmux-local-compact".to_string(),
        prompt: "/compact".to_string(),
        source_event_id: Some("compact-entry-1".to_string()),
        observed_at: now,
        ssh_direct_observation_generation: SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED,
        hook_prompt_id: None,
        native_turn_id: None,
        steer_echo: false,
        hosted_source: None,
    });
    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "claude",
            "tmux-local-compact",
            "/compact",
            Some("compact-entry-1"),
            now,
        ),
        PromptObservation::SuppressedReplayedEntry,
        "only a successfully delivered note records the exact local entry identity"
    );
}

#[test]
fn task_notification_is_status_only_and_next_prompt_publishes() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let task =
        "<task-notification><status>killed</status><task-id>stop-1</task-id></task-notification>";
    assert_eq!(
        observe_prompt_by_tmux("claude", "tmux-stop-task", task),
        PromptObservation::PublishedTaskNotification
    );
    assert_eq!(
        observe_prompt_by_tmux("claude", "tmux-stop-task", "the next real prompt"),
        PromptObservation::PublishedSshDirect
    );
}

#[test]
fn ignores_claude_interrupt_marker() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();

    assert_eq!(
        observe_prompt_by_tmux("claude", "tmux-stop", "[Request interrupted by user]"),
        PromptObservation::Ignored
    );
}

#[test]
fn codex_distinct_message_entry_ids_publish_distinct_direct_prompts() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let first = serde_json::json!({
        "type": "response_item",
        "id": "codex-turn-container",
        "payload": {
            "id": "codex-message-entry-1",
            "type": "message",
            "role": "user",
            "content": [{ "type": "input_text", "text": "first direct prompt" }]
        }
    });
    let second = serde_json::json!({
        "type": "response_item",
        "id": "codex-turn-container",
        "payload": {
            "id": "codex-message-entry-2",
            "type": "message",
            "role": "user",
            "content": [{ "type": "input_text", "text": "second direct prompt" }]
        }
    });
    let (first_prompt, first_entry_id) =
        extract_codex_rollout_user_prompt_with_entry_id(&first).expect("first codex prompt");
    let (second_prompt, second_entry_id) =
        extract_codex_rollout_user_prompt_with_entry_id(&second).expect("second codex prompt");
    assert_eq!(first_entry_id.as_deref(), Some("codex-message-entry-1"));
    assert_eq!(second_entry_id.as_deref(), Some("codex-message-entry-2"));

    let now = Utc::now();
    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "codex",
            "tmux-codex-distinct-ids",
            &first_prompt,
            first_entry_id.as_deref(),
            now,
        ),
        PromptObservation::PublishedSshDirect
    );
    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "codex",
            "tmux-codex-distinct-ids",
            &second_prompt,
            second_entry_id.as_deref(),
            now,
        ),
        PromptObservation::PublishedSshDirect,
        "distinct Codex message item ids must not collapse separate direct prompts \
         even when the top-level response_item id is shared"
    );
    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "codex",
            "tmux-codex-distinct-ids",
            &first_prompt,
            first_entry_id.as_deref(),
            now,
        ),
        PromptObservation::SuppressedReplayedEntry,
        "only the exact already-relayed Codex message item id is replay-suppressed"
    );
}

fn codex_user_record(texts: &[&str], kinds: Option<&[&str]>) -> serde_json::Value {
    let content: Vec<_> = texts
        .iter()
        .map(|text| serde_json::json!({ "type": "input_text", "text": text }))
        .collect();
    let mut payload = serde_json::json!({ "type": "message", "role": "user", "content": content });
    if let Some(kinds) = kinds {
        payload["internal_chat_message_metadata_passthrough"] =
            serde_json::json!({ "content_item_kinds": kinds });
    }
    serde_json::json!({ "type": "response_item", "payload": payload })
}

/// Codex writes AGENTS.md instructions with its environment as a user record before the prompt;
/// only that exact record is context, never a typed input that looks like it.
#[test]
fn codex_agents_md_context_record_is_not_a_user_prompt() {
    let agents =
        "# AGENTS.md instructions\n\n<INSTRUCTIONS>\n# Global\n\n- dummy rule\n</INSTRUCTIONS>";
    let nested =
        "# AGENTS.md instructions for /tmp/project\n\n<INSTRUCTIONS>\nnested rule\n</INSTRUCTIONS>";
    let env = "<environment_context>\n  <cwd>/tmp/project</cwd>\n</environment_context>";
    let typed = "[User: tester (ID: 1)] first prompt after clear";
    let (doc, ctx, text) = (
        "agents_md.instructions",
        "environments.environment_context",
        "user.text",
    );
    let context = [
        // Named items decide even where the text shape alone would not.
        (vec![agents, env], Some(vec![doc, ctx])),
        (vec![agents, nested, env], Some(vec![doc, doc, ctx])),
        // Writers without item kinds are known by the exact text shape.
        (vec![agents, env], None),
        (vec![nested], None),
    ];
    for (texts, kinds) in context {
        let record = codex_user_record(&texts, kinds.as_deref());
        assert_eq!(extract_codex_rollout_user_prompt(&record), None, "{record}");
    }
    let joined = format!("{agents}\n{env}");
    let inputs = [
        (vec![typed], Some(vec![text])),
        (vec![joined.as_str()], Some(vec![text])),
        (vec![agents, typed], Some(vec![doc, text])),
        (vec![agents, env, typed], None),
        (vec![agents, "and my question"], None),
        (
            vec!["# AGENTS.md instructions\n\nplease review my AGENTS.md"],
            None,
        ),
        (
            vec!["# AGENTS.md instructions\n<INSTRUCTIONS>\nx\n</INSTRUCTIONS>"],
            None,
        ),
        (
            vec!["# AGENTS.md instructions for\n\n<INSTRUCTIONS>\nx\n</INSTRUCTIONS>"],
            None,
        ),
    ];
    for (texts, kinds) in inputs {
        let record = codex_user_record(&texts, kinds.as_deref());
        assert_eq!(
            extract_codex_rollout_user_prompt(&record),
            Some(texts.join("\n")),
            "{record}"
        );
    }
}

// Live #3304 reproduction. The duplicate did NOT come from the isMeta
// skill-expansion entry (that is already filtered to None below): the two
// observation paths see ASYMMETRIC text for one submission — the hook path
// records the raw `/loop <args>` invocation echo a ScheduleWakeup writes
// into the terminal, while the idle transcript relay later extracts the
// string-content `<command-*>` wrapper entry. Before the slash canonical
// key their fuzzy keys diverged and the wrapper published a second
// synthetic turn (2026-06-11 05:15 incident).
#[test]
fn suppresses_transcript_command_xml_after_raw_invocation_echo() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let command_args = "매 주기마다: (1) sonnet 모델 서브에이전트를 스폰해 \
        **adk-cc 채널(100000000000000031)만** 조사시키고 보고받는다";

    // 1st observation (hook path): raw invocation echo, published normally.
    let invocation_echo = format!("/loop {command_args}");
    assert_eq!(
        observe_prompt_by_tmux("claude", "tmux-loop", &invocation_echo),
        PromptObservation::PublishedSshDirect
    );

    // 2nd observation (idle transcript relay): the same submission as a
    // command-XML wrapper. Without the slash canonical key this fuzzy-
    // mismatched the echo and published a duplicate synthetic turn.
    let wrapper = format!(
        "<command-message>loop</command-message>\n\
         <command-name>/loop</command-name>\n\
         <command-args>{command_args}</command-args>"
    );
    let command_json = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": wrapper,
        },
        "timestamp": "2026-06-10T20:15:20.334Z",
    });
    let prompt = extract_claude_transcript_user_prompt(&command_json).expect("command prompt");
    assert_eq!(
        observe_prompt_by_tmux("claude", "tmux-loop", &prompt),
        PromptObservation::SuppressedRecentDuplicate,
        "#3304: the XML wrapper form must attribute to the raw invocation echo"
    );

    // The isMeta:true skill-expansion entry is machine context and never
    // reaches dedupe at all (pre-existing filter, unrelated to the bug).
    let skill_expansion_json = serde_json::json!({
        "type": "user",
        "isMeta": true,
        "message": {
            "role": "user",
            "content": [{
                "type": "text",
                "text": format!(
                    "# /loop — schedule a recurring or self-paced prompt\n\n\
                     Parse the input below into `[interval] <prompt…>` and schedule it.\n\n\
                     ## Input\n\n{command_args}"
                ),
            }],
        },
        "timestamp": "2026-06-10T20:15:20.334Z",
    });
    assert_eq!(
        extract_claude_transcript_user_prompt(&skill_expansion_json),
        None,
        "Claude records slash-command skill expansion as isMeta=true machine context"
    );
}

// ----------------------------------------------------------------------
// #3540: stable JSONL entry-id (uuid) dedup — root-cause prevention of the
// phantom synthetic inflight on watermark reset / jsonl head rotation.
// ----------------------------------------------------------------------

/// #3540: the SAME entry uuid observed twice (the watermark-reset re-scan)
/// publishes once and is then suppressed by IDENTITY — so the second sighting
/// never mints a synthetic turn. This is the bound the 30s content window
/// could not provide.
#[test]
fn replayed_entry_id_is_suppressed_on_second_observe() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let now = Utc::now();
    for (pane, prompt, id, expected) in [
        (
            "tmux-3540",
            "deploy to make=live",
            "uuid-A",
            PromptObservation::PublishedSshDirect,
        ),
        (
            "tmux-3540",
            "deploy to make=live",
            "uuid-A",
            PromptObservation::SuppressedReplayedEntry,
        ),
        (
            "tmux-3540-new",
            "first prompt",
            "uuid-1",
            PromptObservation::PublishedSshDirect,
        ),
        (
            "tmux-3540-new",
            "second prompt",
            "uuid-2",
            PromptObservation::PublishedSshDirect,
        ),
        (
            "tmux-3540-new",
            "third prompt",
            "uuid-3",
            PromptObservation::PublishedSshDirect,
        ),
    ] {
        assert_eq!(
            observe_prompt_by_tmux_with_entry_id_at("claude", pane, prompt, Some(id), now),
            expected,
            "{pane} {id}"
        );
    }
}

/// A late withdrawal by an earlier observation keeps a newer reservation of another turn or of the
/// same turn.
#[test]
fn withdrawing_an_earlier_native_reservation_keeps_the_newer_one() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let tmux = "AgentDesk-codex-native-reservation";
    let mut rx = subscribe_observed_prompts();
    let mut observe = |prompt: &str, turn: &str| {
        let observation =
            observe_codex_prompt_in_turn_at(tmux, prompt, None, Some(turn), Utc::now());
        let event = std::iter::from_fn(|| rx.try_recv().ok())
            .find(|event| event.tmux_session_name == tmux && event.prompt == prompt);
        (observation, event.expect("observation published"))
    };
    let joined = PromptObservation::JoinedNativeTurn;
    let (_, first) = observe("first input", "turn-1");
    let (_, second) = observe("second input", "turn-2");
    withdraw_unowned_native_turn(&first);
    assert_eq!(observe("steer of the second", "turn-2").0, joined);
    withdraw_unowned_native_turn(&second);
    let (reopened, third) = observe("input after the withdrawal", "turn-2");
    assert_eq!(reopened, PromptObservation::PublishedSshDirect);
    withdraw_unowned_native_turn(&second);
    assert_eq!(
        observe("steer after a stale withdrawal", "turn-2").0,
        joined
    );
    withdraw_unowned_native_turn(&third);
    assert_eq!(
        observe("input after its own withdrawal", "turn-2").0,
        PromptObservation::PublishedSshDirect
    );
}

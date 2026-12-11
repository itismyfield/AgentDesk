use super::common::{
    EVENT_LINE_MAX_CHARS, STATUS_PANEL_MAX_CHARS, STATUS_PANEL_SUBAGENT_LIMIT, truncate_chars,
};
use super::*;
use crate::config::ToolActivityDisplay::Class;
use serde_json::json;

fn sanitize_for_code_fence(raw: &str) -> String {
    raw.replace('`', "")
}

impl RecentPlaceholderEvent {
    fn render_line(&self) -> String {
        // The summary may span several lines. Keep the prefix on the first line
        // and indent continuation lines, sanitizing and clamping each line.
        let mut lines = self.summary.lines();
        let first = lines.next().unwrap_or("");
        let head = truncate_chars(
            &sanitize_for_code_fence(format!("{} {first}", self.prefix).trim()),
            EVENT_LINE_MAX_CHARS,
        );
        let mut out = head;
        for cont in lines {
            let cont = truncate_chars(&sanitize_for_code_fence(cont.trim()), EVENT_LINE_MAX_CHARS);
            if cont.is_empty() {
                continue;
            }
            out.push_str("\n  ");
            out.push_str(&cont);
        }
        out
    }
}

#[test]
fn shared_char_truncation_preserves_console_and_panel_output() {
    use super::super::formatting::truncate_chars;

    let text = "한😀글나다라";
    for (input, limit, expected) in [
        (text, 7, text),
        (text, 6, text),
        (text, 5, "한😀..."),
        (text, 2, "..."),
        (text, 1, "..."),
        (text, 0, "..."),
        ("", 0, ""),
    ] {
        assert_eq!(truncate_chars(input, limit).as_bytes(), expected.as_bytes());
    }

    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_892_402);
    let input = json!({"todos": [{"content": format!("한😀{}끝", "가".repeat(98))}]});
    events.push_status_events(
        channel_id,
        status_events_from_tool_use("TodoWrite", &input.to_string()),
    );
    let panel = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    let expected = format!("한😀{}...", "가".repeat(95));
    assert!(panel.contains(&expected), "{panel}");
}

#[test]
fn raw_codex_exec_command_reaches_single_message_footer_as_bash() {
    use crate::services::agent_protocol::StreamMessage;
    use crate::services::codex_tui::rollout_tail::replay_rollout_file;
    use std::sync::mpsc;
    let raw_command = "printf parser-bridge-secret";
    let rollout = tempfile::NamedTempFile::new().expect("raw Codex rollout fixture");
    std::fs::write(
        rollout.path(),
        format!(
            r#"{{"type":"response_item","payload":{{"type":"function_call","name":"exec_command","arguments":"{{\"cmd\":\"{raw_command}\"}}","call_id":"call-footer"}}}}
"#,
        ),
    )
    .expect("write raw Codex rollout fixture");
    let (tx, rx) = mpsc::channel();
    replay_rollout_file(rollout.path(), 0, &tx).expect("parse raw Codex rollout");
    drop(tx);
    let events = PlaceholderLiveEvents::with_tool_activity_display(Class);
    let channel_id = ChannelId::new(4_892_401);
    let mut bridged_tool_uses = 0;
    for message in rx {
        if let StreamMessage::ToolUse {
            name,
            input,
            tool_use_id,
        } = message
        {
            bridged_tool_uses += 1;
            assert_eq!(
                name, "exec_command",
                "parser must preserve the function name"
            );
            assert_eq!(
                tool_use_id.as_deref(),
                Some("call-footer"),
                "parser must preserve the function call id"
            );
            assert!(
                input.contains(raw_command) && input.contains("parser-bridge-secret"),
                "parser must preserve the raw function arguments before display redaction: {input}"
            );
            events.push_status_events(
                channel_id,
                status_events_from_tool_use_with_id(&name, &input, tool_use_id.as_deref()),
            );
        }
    }
    assert_eq!(
        bridged_tool_uses, 1,
        "raw rollout must produce exactly one bridgeable ToolUse"
    );
    let panel = events.render_status_panel(channel_id, &ProviderKind::Codex, 1_700_000_000);
    let footer = super::super::single_message_panel::compose_footer_status_block("⠸", &panel);
    assert!(
        footer.contains("마지막 도구 ([Bash])"),
        "raw Codex exec_command must survive parser and status handoff: {footer}"
    );
    assert!(
        !footer.contains(raw_command) && !footer.contains("parser-bridge-secret"),
        "single-message footer must not expose raw Codex command input: {footer}"
    );
}

#[test]
fn compact_events_render_only_closed_labels_for_untrusted_tool_names() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_892_400);
    for name in [
        "mcp__vault-prod",
        "mcp__a__b__c",
        "mcp__hr__lookup_employee_alice",
        "tenant_secret_custom_tool",
    ] {
        events.push_event(
            channel_id,
            RecentPlaceholderEvent::tool_use(name, r#"{"value":"safe summary"}"#).unwrap(),
        );
    }

    let block = events
        .render_block(channel_id)
        .expect("compact event block");
    assert!(block.contains("[MCP]") && block.contains("[Tool]"));
    for private_fragment in [
        "vault-prod",
        "a__b__c",
        "hr",
        "lookup_employee_alice",
        "tenant_secret_custom_tool",
    ] {
        assert!(
            !block.contains(private_fragment),
            "untrusted tool names must not reach compact rendering: {block}"
        );
    }
}

#[test]
fn events_from_json_redacts_and_normalizes_tool_use() {
    let events = events_from_json(&json!({
        "type": "assistant",
        "message": {
            "content": [{
                "type": "tool_use",
                "name": "Bash",
                "input": {"command": "curl -H 'Authorization: Bearer abc123' https://example.test?token=secret"}
            }]
        }
    }));

    assert_eq!(events.len(), 1);
    let line = events[0].render_line();
    assert!(line.starts_with("[Bash]"));
    assert!(line.contains("Bearer ***"));
    assert!(line.contains("token=***"));
    assert!(!line.contains("abc123"));
    assert!(!line.contains("secret"));
}

#[test]
fn events_from_json_redacts_cookie_headers_without_leaking_the_first_token() {
    let events = events_from_json(&json!({
        "type": "assistant",
        "message": {
            "content": [{
                "type": "tool_use",
                "name": "Bash",
                "input": {"command": "Cookie: sessionSecret trailing-data"}
            }]
        }
    }));

    assert_eq!(events.len(), 1);
    let line = events[0].render_line();
    assert!(line.contains("Cookie: ***"), "rendered line: {line}");
    assert!(!line.contains("sessionSecret"));
    assert!(!line.contains("trailing-data"));
}

#[test]
fn events_from_json_filters_internal_cancellation_tool_error() {
    let events = events_from_json(&json!({
        "type": "user",
        "message": {
            "content": [{
                "type": "tool_result",
                "is_error": true,
                "content": "Cancelled: parallel tool call Bash(echo hi)"
            }]
        }
    }));

    assert!(
        events.is_empty(),
        "internal cancellation diagnostics must not reach the Recent mirror"
    );
}

#[test]
fn events_from_json_keeps_genuine_cancelled_prefixed_tool_error() {
    // A real tool/dispatch failure whose summary merely begins with
    // "Cancelled:" (but is not the harness parallel-tool-call diagnostic) must
    // still surface so the Recent mirror preserves real failure visibility.
    let events = events_from_json(&json!({
        "type": "user",
        "message": {
            "content": [{
                "type": "tool_result",
                "is_error": true,
                "content": "Cancelled: terminal card cleanup"
            }]
        }
    }));

    assert_eq!(events.len(), 1);
    let line = events[0].render_line();
    assert!(line.starts_with("[tool error]"));
    assert!(line.contains("terminal card cleanup"));
}

fn status_for(events: &PlaceholderLiveEvents, channel_id: ChannelId) -> DerivedStatus {
    events
        .status_by_channel
        .get(&channel_id)
        .expect("status panel state")
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .status
        .clone()
}

#[test]
fn status_panel_turn_completed_renders_foreground_completion() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(171);
    events.push_status_events(
        channel_id,
        status_events_from_tool_use("Bash", &json!({"command": "cargo test"}).to_string()),
    );
    events.push_status_event(
        channel_id,
        StatusEvent::TurnCompleted {
            background: false,
            background_agent_pending: false,
        },
    );

    assert_eq!(
        status_for(&events, channel_id),
        DerivedStatus::Completed {
            kind: CompletedKind::Foreground
        }
    );
    let rendered = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    assert!(rendered.starts_with("-# ✅ 완료"));
    assert!(!rendered.contains("🟢 진행 중"));
}

#[test]
fn multiline_activity_marker_stays_on_first_header_and_out_of_answer_footer() {
    use super::super::{
        placeholder_sweeper::is_message_still_placeholder as probe,
        single_message_panel::compose_footer_status_block as compose,
    };
    let marker = super::super::formatting::PLACEHOLDER_PROBE_MARKER;
    for (index, panel) in multiline_panels_for_probe_tests().into_iter().enumerate() {
        let prefix = ["🧵 subagent 실행 중", "🧬 workflow 실행 중"][index % 2];
        let first_line = panel.lines().next().unwrap();
        assert!(first_line.ends_with(marker), "{panel:?}");
        assert_eq!(panel.matches(marker).count(), 1);
        assert!(probe(&panel));
        let visible = format!("-# {prefix} (first\n-# second)\n-# time");
        assert_eq!(panel.replace(marker, ""), visible);
        let footer = compose("⠸", &panel);
        assert!(!footer.contains(marker), "{footer:?}");
        assert!(!probe(&footer));
        assert!(!probe(&format!("실제 답변\n{footer}")));
    }
}

#[test]
fn status_panel_marker_uses_snapshot_before_codex_task_projection() {
    use super::super::{
        formatting::PLACEHOLDER_PROBE_MARKER, placeholder_sweeper::is_message_still_placeholder,
    };
    for kind in [CompletedKind::Foreground, CompletedKind::Background] {
        for stale_task in [false, true] {
            let mut snapshot = StatusPanelState::default();
            snapshot.status = DerivedStatus::Completed { kind };
            if stale_task {
                snapshot.last_tool = Some(super::status_panel::LastToolCall {
                    name: "Task".into(),
                    summary: None,
                });
            }
            let panel = render_status_panel(snapshot, &ProviderKind::Codex, "time".into(), None);
            assert!(!panel.contains(PLACEHOLDER_PROBE_MARKER), "{panel:?}");
            assert!(!is_message_still_placeholder(&panel), "{panel:?}");
            assert!(
                panel.starts_with(if stale_task {
                    "-# 🔧 마지막 도구"
                } else {
                    "-# ✅"
                }),
                "{panel:?}"
            );
        }
    }
    for status in [
        DerivedStatus::Running,
        DerivedStatus::ToolRunning {
            name: "Bash".into(),
            summary: None,
        },
    ] {
        let mut snapshot = StatusPanelState::default();
        snapshot.status = status;
        let panel = render_status_panel(snapshot, &ProviderKind::Codex, "time".into(), None);
        assert!(
            panel
                .lines()
                .next()
                .unwrap()
                .ends_with(PLACEHOLDER_PROBE_MARKER)
        );
        assert!(is_message_still_placeholder(&panel));
    }
}

#[test]
fn status_panel_marker_survives_utf16_truncation_and_costs_four_units() {
    use super::super::formatting::{PLACEHOLDER_PROBE_MARKER, discord_message_units};
    let mut snapshot = StatusPanelState::default();
    snapshot.task = Some(TaskPanelSnapshot {
        dispatch_id: "fixture".into(),
        card_id: None,
        dispatch_type: None,
        owner_instance_id: None,
        card_title: None,
        dispatch_title: None,
        github_issue_number: None,
    });
    let short = render_status_panel(snapshot.clone(), &ProviderKind::Claude, "τ".into(), None);
    let unmarked = short.replace(PLACEHOLDER_PROBE_MARKER, "");
    assert_eq!(
        discord_message_units(&short) - discord_message_units(&unmarked),
        4
    );
    let time = format!(
        "τ{}",
        "x".repeat(STATUS_PANEL_MAX_CHARS - discord_message_units(&unmarked))
    );
    assert_eq!(
        discord_message_units(&unmarked.replace("τ", &time)),
        STATUS_PANEL_MAX_CHARS
    );
    let panel = render_status_panel(snapshot.clone(), &ProviderKind::Claude, time.clone(), None);
    assert!(
        !panel.contains("Task"),
        "four marker units must drop the trailing task section"
    );
    snapshot.task = None;
    assert_eq!(
        panel,
        render_status_panel(snapshot.clone(), &ProviderKind::Claude, time, None)
    );
    for (time, trigger) in [
        ("😀".repeat(2_100), None),
        (
            "time".into(),
            Some(format!("턴 트리거: {}", "😀".repeat(2_100))),
        ),
    ] {
        let panel = render_status_panel(snapshot.clone(), &ProviderKind::Claude, time, trigger);
        assert!(discord_message_units(&panel) <= STATUS_PANEL_MAX_CHARS);
        assert!(
            panel
                .lines()
                .next()
                .unwrap()
                .ends_with(PLACEHOLDER_PROBE_MARKER)
        );
        assert_eq!(panel.matches(PLACEHOLDER_PROBE_MARKER).count(), 1);
        assert!(panel.lines().all(|line| line.starts_with("-# ")));
    }
}

#[test]
fn status_panel_turn_completed_after_monitor_wait_renders_background_completion() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(172);
    events.push_status_event(channel_id, StatusEvent::MonitorWait);
    events.push_status_event(
        channel_id,
        StatusEvent::TurnCompleted {
            background: true,
            background_agent_pending: false,
        },
    );

    assert_eq!(
        status_for(&events, channel_id),
        DerivedStatus::Completed {
            kind: CompletedKind::Background
        }
    );
    let rendered = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    assert!(rendered.starts_with("-# ✅ 백그라운드 완료"));
    assert!(!rendered.contains("💤 monitor 대기"));
}

/// #3087 — when a new session INSTANCE begins (a new tmux spawn → new
/// `.generation` mtime → new `session_instance_key`), the status panel must
/// drop the previous session's accumulated subagents and task-tool slots while
/// preserving the context/token usage snapshot. Then, re-firing the SAME
/// instance key + provider id must NOT wipe same-session accumulation (no
/// spurious reset on unrelated field churn).
#[test]
fn status_panel_resets_subagents_and_tasks_on_new_provider_session() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3087);

    // Session A: instance key A, established provider session, accumulate content.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some("AgentDesk-claude-ch3087#100"),
        "session_resumed",
        &json!({ "provider_session_id": "session-A", "tmux_reused": true }),
    ));
    events.push_status_events(
        channel_id,
        status_events_from_tool_use(
            "Task",
            &json!({"subagent_type": "explorer", "description": "Inspect bridge"}).to_string(),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_use(
            "TaskCreate",
            &json!({"taskId": "task-A", "subject": "session A task"}).to_string(),
        ),
    );
    assert!(events.set_context_panel_usage(channel_id, None, 4000, 80, 10, 1000, 60));

    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(guard.subagents.len(), 1);
        assert_eq!(guard.tasks.len(), 1);
        assert!(guard.context.is_some());
    }

    // Session B: a NEW spawn → NEW instance key (and a new provider id). Content
    // slots must be cleared, but the context/token snapshot must survive.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some("AgentDesk-claude-ch3087#200"),
        "session_fresh",
        &json!({ "provider_session_id": "session-B", "tmux_reused": false }),
    ));
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(
            guard.subagents.is_empty(),
            "subagents must reset on a new provider session"
        );
        assert!(
            guard.tasks.is_empty(),
            "tasks must reset on a new provider session"
        );
        assert!(
            guard.context.is_some(),
            "context/token usage must be preserved across the boundary"
        );
    }

    // Re-accumulate within session B, then refresh the same instance key and
    // provider ID with a changed legacy tmux value. The slots must be retained.
    events.push_status_events(
        channel_id,
        status_events_from_tool_use(
            "Task",
            &json!({"subagent_type": "explorer", "description": "Session B work"}).to_string(),
        ),
    );
    assert!(!events.set_session_panel_lifecycle_event(
        channel_id,
        Some("AgentDesk-claude-ch3087#200"),
        "session_fresh",
        &json!({ "provider_session_id": "session-B", "tmux_reused": true }),
    ));
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            guard.subagents.len(),
            1,
            "same provider session must NOT reset accumulated subagents"
        );
        assert_eq!(
            guard.subagents.first().map(|slot| slot.desc.as_str()),
            Some("Session B work")
        );
    }
}

/// #3087 (codex P1-A — false per-turn RESET) — the prior `turn_id`-keyed design
/// reset on EVERY status tick / turn of a no-provider-id session, because each
/// turn carries a new `turn_id`. The redesign keys the boundary on the STABLE
/// per-INSTANCE `session_instance_key` (the `.generation` spawn marker), which
/// is invariant across every tick AND every TURN of one session. This test
/// asserts that a no-provider-id session running MULTIPLE turns (the
/// `set_session_panel_*` lifecycle re-loaded each tick/turn, with field churn
/// modelling distinct turns) does NOT reset its mid-session accumulation.
#[test]
fn status_panel_preserves_accumulation_across_ticks_of_same_fresh_session() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(30872);
    // One spawn → one stable instance key across all of this session's turns.
    let instance_key = "AgentDesk-claude-ch30872#100";

    // First tick of the fresh session (no provider id) — establishes the marker.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some(instance_key),
        "session_fresh",
        &json!({ "reason": "idle_timeout", "tmux_reused": false }),
    ));

    // Accumulate mid-session content.
    events.push_status_events(
        channel_id,
        status_events_from_tool_use(
            "Task",
            &json!({"subagent_type": "explorer", "description": "Mid-session work"}).to_string(),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_use(
            "TaskCreate",
            &json!({"taskId": "task-mid", "subject": "mid task"}).to_string(),
        ),
    );

    // Subsequent TICKS AND TURNS of the SAME session instance: the same stable
    // instance key, still None provider id, only unrelated field churn (tmux /
    // recovery count). Even though these model >=2 distinct turns, the instance
    // key is unchanged, so there must be NO reset.
    for details in [
        json!({ "reason": "idle_timeout", "tmux_reused": true }),
        json!({ "reason": "idle_timeout", "tmux_reused": true, "recoveryMessageCount": 3 }),
        json!({ "reason": "no_cached_provider_session", "tmux_reused": true }),
    ] {
        events.set_session_panel_lifecycle_event(
            channel_id,
            Some(instance_key),
            "session_fresh",
            &details,
        );
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            guard.subagents.len(),
            1,
            "ticks/turns of the same session instance must NOT reset accumulated subagents"
        );
        assert_eq!(
            guard.subagents.first().map(|slot| slot.desc.as_str()),
            Some("Mid-session work")
        );
        assert_eq!(
            guard.tasks.len(),
            1,
            "ticks/turns of the same session instance must NOT reset accumulated tasks"
        );
    }
}

/// #3087 (codex P1-B — false mid-session RESET) — when a fresh session's
/// `provider_session_id` is assigned mid-session (`None`→`Some`, the
/// `StreamMessage::Init` handshake), the spawn marker is untouched, so the
/// `session_instance_key` is unchanged and the panel MUST NOT reset. This is
/// the case the old provider-id-delta gate got wrong; the redesign gates that
/// delta on the old id being `Some` too, so `None`→`Some` within one instance
/// is never a boundary.
#[test]
fn status_panel_preserves_accumulation_on_none_to_some_provider_id_same_instance() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(30874);
    let instance_key = "AgentDesk-claude-ch30874#100";

    // Fresh session begins with NO provider id yet.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some(instance_key),
        "session_fresh",
        &json!({ "reason": "first_turn", "tmux_reused": false }),
    ));
    events.push_status_events(
        channel_id,
        status_events_from_tool_use(
            "Task",
            &json!({"subagent_type": "explorer", "description": "Pre-init work"}).to_string(),
        ),
    );

    // Mid-session: the provider id is assigned (None→Some) on the SAME instance.
    // The lifecycle now renders `session_resumed` with the id, but the spawn
    // marker (instance key) is unchanged — there must be NO reset.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some(instance_key),
        "session_resumed",
        &json!({ "provider_session_id": "late-bound-id", "tmux_reused": true }),
    ));
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            guard.subagents.len(),
            1,
            "None→Some provider id on the same instance must NOT reset accumulation"
        );
        assert_eq!(
            guard.subagents.first().map(|slot| slot.desc.as_str()),
            Some("Pre-init work")
        );
    }

    // A subsequent tick re-firing the SAME id on the SAME instance must also
    // not reset (idempotent within the instance).
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some(instance_key),
        "session_resumed",
        &json!({ "provider_session_id": "late-bound-id", "tmux_reused": true, "recoveryMessageCount": 2 }),
    ));
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            guard.subagents.len(),
            1,
            "re-firing the same id on the same instance must NOT reset accumulation"
        );
    }
}

/// #3087 — two CONSECUTIVE distinct fresh sessions, both with
/// `provider_session_id == None` but different `session_instance_key`s (each a
/// new tmux spawn → new `.generation` mtime, e.g. back-to-back `/clear`s), must
/// EACH reset. The boundary is keyed on the instance-key change, so each new
/// spawn drops the prior session's accumulation.
#[test]
fn status_panel_resets_on_each_of_two_distinct_none_id_fresh_sessions() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(30873);

    // Fresh session #1 (instance key #1, no provider id) → accumulate.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some("AgentDesk-claude-ch30873#100"),
        "session_fresh",
        &json!({ "reason": "first_turn", "tmux_reused": false }),
    ));
    events.push_status_events(
        channel_id,
        status_events_from_tool_use(
            "Task",
            &json!({"subagent_type": "explorer", "description": "Session 1 work"}).to_string(),
        ),
    );
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(guard.subagents.len(), 1);
    }

    // Fresh session #2 (new spawn → instance key #2, still no provider id) → reset.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some("AgentDesk-claude-ch30873#200"),
        "session_fresh",
        &json!({ "reason": "goal_fresh", "tmux_reused": false }),
    ));
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(
            guard.subagents.is_empty(),
            "a second distinct None-id fresh session must reset the first session's content"
        );
    }

    // Accumulate in session #2, then a THIRD distinct spawn → reset again.
    events.push_status_events(
        channel_id,
        status_events_from_tool_use(
            "Task",
            &json!({"subagent_type": "explorer", "description": "Session 2 work"}).to_string(),
        ),
    );
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some("AgentDesk-claude-ch30873#300"),
        "session_fresh",
        &json!({ "reason": "turn_cap", "tmux_reused": false }),
    ));
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(
            guard.subagents.is_empty(),
            "a third distinct None-id fresh session must reset again"
        );
    }
}

/// #3087 (codex Edge 5 — false RESET on key AVAILABILITY transition) — the
/// `session_instance_key` can become available mid-session (`None`→`Some`)
/// purely because `tmux_session_name` resolved or the `.spawn_nonce` marker
/// became readable. That is NOT a session change. The boundary must be gated on
/// the OLD key being `Some` too (mirroring the provider-id gate), so a
/// `None`→`Some` key transition PRESERVES the same-session accumulation.
#[test]
fn status_panel_preserves_accumulation_on_none_to_some_instance_key_availability() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(30875);

    // First tick: no instance key yet (e.g. tmux name / nonce marker not yet
    // resolved). Establishes a session with a `None` key, same provider id.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        None,
        "session_resumed",
        &json!({ "provider_session_id": "stable-id", "tmux_reused": true }),
    ));
    events.push_status_events(
        channel_id,
        status_events_from_tool_use(
            "Task",
            &json!({"subagent_type": "explorer", "description": "Pre-key work"}).to_string(),
        ),
    );

    // Second tick of the SAME session: the instance key is now AVAILABLE
    // (`None`→`Some`), same provider id. This is an availability transition,
    // not a new session — there must be NO reset.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some("AgentDesk-claude-ch30875#nonce-aaaa"),
        "session_resumed",
        &json!({ "provider_session_id": "stable-id", "tmux_reused": true }),
    ));
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            guard.subagents.len(),
            1,
            "None→Some instance-key availability transition must NOT reset accumulation"
        );
        assert_eq!(
            guard.subagents.first().map(|slot| slot.desc.as_str()),
            Some("Pre-key work")
        );
    }

    // A subsequent genuinely-new spawn (key Some(a)→Some(b)) still resets.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some("AgentDesk-claude-ch30875#nonce-bbbb"),
        "session_fresh",
        &json!({ "reason": "clear", "tmux_reused": false }),
    ));
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(
            guard.subagents.is_empty(),
            "a Some(a)→Some(b) instance-key change (new spawn) must reset"
        );
    }
}

/// #3087 (codex Edge 3 — missing-nonce same-name respawn must NOT suppress a
/// real reset) — the prior mtime design folded a missing marker into a
/// `{name}#0` key, so two back-to-back respawns reusing the same tmux session
/// name both produced `{name}#0` → identical key → NO reset (the bug
/// persisted). The nonce design yields `None` when the marker is unavailable,
/// so a respawn whose nonce is missing never collides with a stored key; the
/// provider-session delta then remains the reset boundary instead of a
/// suppressed reset. This test models a same-name respawn where the FIRST
/// session had a real nonce and the respawn's nonce is unavailable (key `None`)
/// but the provider session genuinely changed — the panel MUST still reset.
#[test]
fn status_panel_resets_on_same_name_respawn_with_missing_nonce_via_provider_delta() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(30876);

    // Session #1: real nonce key + provider id A → accumulate.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some("AgentDesk-claude-ch30876#nonce-1111"),
        "session_resumed",
        &json!({ "provider_session_id": "session-A", "tmux_reused": true }),
    ));
    events.push_status_events(
        channel_id,
        status_events_from_tool_use(
            "Task",
            &json!({"subagent_type": "explorer", "description": "Session A work"}).to_string(),
        ),
    );

    // Respawn reusing the SAME tmux name, but the `.spawn_nonce` marker is
    // unavailable this tick → instance key is `None`. The provider session
    // genuinely changed (A→B). Under the OLD mtime design both would key to
    // `{name}#0` and NOT reset; here the `None` key does not collide, and the
    // Some(a)→Some(b) provider delta drives the reset.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        None,
        "session_fresh",
        &json!({ "provider_session_id": "session-B", "tmux_reused": false }),
    ));
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(
            guard.subagents.is_empty(),
            "same-name respawn with a missing nonce must STILL reset via the provider-session delta (no #0 collision)"
        );
    }
}

/// #3087 P2-2 — a TUI-direct spawn path (Claude-TUI / Codex-TUI) now stamps a
/// `.spawn_nonce` via `write_spawn_nonce`, exactly like the main provider spawn
/// sites. This drives the panel through the REAL filesystem chain those paths
/// use at runtime: each TUI-direct spawn writes a fresh nonce, the panel derives
/// its instance key from `session_panel_instance_key` (which reads that nonce),
/// and a second TUI-direct spawn mints a DISTINCT nonce → distinct instance key
/// → reset — even with no provider-session signal at all.
// Exercises `write_spawn_nonce` / `session_panel_instance_key`, both unix-only
// (tmux/TUI-direct paths are unix-only).
#[cfg(unix)]
#[test]
fn status_panel_resets_across_two_tui_direct_spawns_via_stamped_nonce() {
    use crate::config::test_env::panic_probe::checkpoint;

    let _lock = match crate::config::shared_test_env_lock().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let _root_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        tmp.path(),
    );
    checkpoint(&[("AGENTDESK_ROOT_DIR", tmp.path().as_os_str())]);

    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(30872);

    let tmux_name = format!(
        "AgentDesk-claude-tui-issue-3087-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    if let Some(parent) = std::path::Path::new(&crate::services::tmux_common::session_temp_path(
        &tmux_name,
        "spawn_nonce",
    ))
    .parent()
    {
        std::fs::create_dir_all(parent).expect("runtime dir");
    }

    // TUI-direct spawn #1 stamps a nonce (the exact call the Claude/Codex
    // TUI-direct paths now make right after `create_session`).
    crate::services::tmux_common::spawn_markers::write_spawn_nonce(&tmux_name)
        .expect("tui spawn 1 nonce");
    let key1 = crate::services::discord::tmux::session_panel_instance_key(&tmux_name)
        .expect("tui spawn 1 must produce an instance key");
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some(&key1),
        "session_fresh",
        &json!({ "reason": "first_turn", "tmux_reused": false }),
    ));
    events.push_status_events(
        channel_id,
        status_events_from_tool_use(
            "Task",
            &json!({"subagent_type": "explorer", "description": "TUI spawn 1 work"}).to_string(),
        ),
    );

    // TUI-direct spawn #2 (same tmux name) mints a DISTINCT nonce → distinct key.
    crate::services::tmux_common::spawn_markers::write_spawn_nonce(&tmux_name)
        .expect("tui spawn 2 nonce");
    let key2 = crate::services::discord::tmux::session_panel_instance_key(&tmux_name)
        .expect("tui spawn 2 must produce an instance key");
    assert_ne!(
        key1, key2,
        "a new TUI-direct spawn must change the instance key (fresh nonce)"
    );
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some(&key2),
        "session_fresh",
        &json!({ "reason": "clear", "tmux_reused": false }),
    ));
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(
            guard.subagents.is_empty(),
            "a fresh TUI-direct spawn (distinct stamped nonce) must reset the panel"
        );
    }
}

/// #3055 — a watcher-direct turn that has no session lifecycle event of its own
/// must not reuse the per-channel session panel snapshot left behind by a prior
/// turn's `session_fresh(recoveryMessageCount=N)`. The watcher completion path
/// re-derives the snapshot for the current turn; when the current turn has no
/// lifecycle row it clears the panel (mirroring the bridge), so the stale
/// `🆕 새 세션 시작 (최근 대화 N개…)` line is gone.
#[test]
fn status_panel_clears_stale_session_line_for_watcher_turn_without_lifecycle() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3055);

    // Turn A: a fresh-session/recovery event sets the channel-scoped snapshot.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        None,
        "session_fresh",
        &json!({
            "reason": "no_cached_provider_session",
            "recoveryMessageCount": 33,
        }),
    ));
    // Turn A: the one-shot banner renders the fresh-session/recovery line once;
    // the every-tick footer never carries it (#3983 item4).
    let turn_a = events
        .claim_session_banner_line(channel_id, &ProviderKind::Claude)
        .expect("fresh session yields a one-shot banner");
    assert!(turn_a.contains("🆕 새 세션 시작"));
    assert!(turn_a.contains("(최근 대화 33개를 읽어들였습니다)"));
    assert!(
        !events
            .render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000)
            .contains("🆕 새 세션 시작")
    );

    // Turn B (watcher-direct, no lifecycle row): the completion path clears the
    // session panel. The cleared snapshot has no session to banner, so a
    // subsequent claim yields nothing — the stale new-session/recovery line can
    // never re-post.
    assert!(events.clear_session_panel(channel_id));
    assert!(
        events
            .claim_session_banner_line(channel_id, &ProviderKind::Claude)
            .is_none()
    );
    let turn_b = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    assert!(!turn_b.contains("🆕 새 세션 시작"));
    assert!(!turn_b.contains("최근 대화"));

    // Idempotent: clearing an already-cleared panel reports no change.
    assert!(!events.clear_session_panel(channel_id));
}

/// The sink claims the banner without a session ID before
/// the watcher refreshes the same session with a different legacy tmux value.
#[test]
fn session_banner_claimed_exactly_once_sink_first() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(39831);
    let refresh = |reused| {
        events.set_session_panel_lifecycle_event(
            channel_id,
            None,
            "session_fresh",
            &json!({ "tmux_reused": reused }),
        )
    };
    assert!(refresh(false));
    let sink = events.claim_session_banner_line(channel_id, &ProviderKind::Claude);
    assert!(
        sink.as_deref()
            .is_some_and(|line| line.contains("🆕 새 세션 시작") && !line.contains("tmux new")),
        "unexpected sink banner: {sink:?}"
    );
    refresh(true);
    assert!(
        events
            .claim_session_banner_line(channel_id, &ProviderKind::Claude)
            .is_none(),
        "the second (watcher) claim for the same session must not double-post"
    );
}

/// #3983 item4 — a genuine new-session boundary (new spawn nonce → new
/// `session_instance_key`) re-arms the claim, so the NEXT session gets its own
/// one-shot banner exactly once, while unrelated field churn within the same
/// session never re-posts.
#[test]
fn session_banner_reemits_once_on_new_session_boundary() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(39833);

    // Session A → one banner, then deduped.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some("AgentDesk-claude-ch39833#100"),
        "session_fresh",
        &json!({ "provider_session_id": "session-A", "tmux_reused": false }),
    ));
    assert!(
        events
            .claim_session_banner_line(channel_id, &ProviderKind::Claude)
            .is_some()
    );
    assert!(
        events
            .claim_session_banner_line(channel_id, &ProviderKind::Claude)
            .is_none()
    );

    // Session B (new spawn nonce) → a fresh one-shot banner.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some("AgentDesk-claude-ch39833#200"),
        "session_fresh",
        &json!({ "provider_session_id": "session-B", "tmux_reused": false }),
    ));
    assert!(
        events
            .claim_session_banner_line(channel_id, &ProviderKind::Claude)
            .is_some(),
        "a new session INSTANCE re-arms the one-shot banner"
    );
    // Field churn within session B (same instance key + provider id) → no re-post.
    assert!(!events.set_session_panel_lifecycle_event(
        channel_id,
        Some("AgentDesk-claude-ch39833#200"),
        "session_fresh",
        &json!({ "provider_session_id": "session-B", "tmux_reused": true }),
    ));
    assert!(
        events
            .claim_session_banner_line(channel_id, &ProviderKind::Claude)
            .is_none(),
        "unrelated field churn within the same session must not re-post the banner"
    );
}

/// #4451 — stall-watchdog recovery can perform the normal turn cleanup every
/// 30 seconds while the tmux/provider session remains alive. That cleanup must
/// not discard the session-scoped banner claim and re-post the same banner on
/// every lifecycle refresh.
#[test]
fn session_banner_claim_survives_repeated_turn_cleanup_redrive() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(44_510);
    let instance_key = "AgentDesk-codex-ch4451#stable-spawn";
    let details = json!({
        "provider_session_id": "session-stable",
        "tmux_reused": true
    });

    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some(instance_key),
        "session_resumed",
        &details,
    ));
    assert!(
        events
            .claim_session_banner_line(channel_id, &ProviderKind::Codex)
            .is_some(),
        "the live session gets its initial one-shot banner"
    );

    // Match the incident's repeated 30-second cleanup/redrive cadence. Each
    // refresh restores the same lifecycle snapshot after turn-local state was
    // cleared; none may re-arm the already-claimed session banner.
    for redrive in 1..=12 {
        events.clear_channel_preserving_footer_residuals(channel_id);
        let _ = events.set_session_panel_lifecycle_event(
            channel_id,
            Some(instance_key),
            "session_resumed",
            &details,
        );
        assert!(
            events
                .claim_session_banner_line(channel_id, &ProviderKind::Codex)
                .is_none(),
            "same-session redrive #{redrive} must not re-post the banner"
        );
    }

    // The retained claim must not suppress a genuine new session identity.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some("AgentDesk-codex-ch4451#new-spawn"),
        "session_fresh",
        &json!({
            "provider_session_id": "session-new",
            "tmux_reused": false
        }),
    ));
    assert!(
        events
            .claim_session_banner_line(channel_id, &ProviderKind::Codex)
            .is_some(),
        "a genuine new session identity still re-arms the banner"
    );
    assert!(
        events
            .claim_session_banner_line(channel_id, &ProviderKind::Codex)
            .is_none(),
        "the new session remains one-shot"
    );
}

#[test]
fn issue_4451_full_channel_clear_drops_the_session_banner_claim() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(44_511);
    let instance_key = "AgentDesk-codex-ch4451#full-clear";
    let details = json!({
        "provider_session_id": "session-full-clear",
        "tmux_reused": true
    });

    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some(instance_key),
        "session_resumed",
        &details,
    ));
    assert!(
        events
            .claim_session_banner_line(channel_id, &ProviderKind::Codex)
            .is_some()
    );

    events.clear_channel(channel_id);
    assert!(
        events.status_by_channel.get(&channel_id).is_none(),
        "a full generation clear must remove the channel-scoped claim"
    );
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        Some(instance_key),
        "session_resumed",
        &details,
    ));
    assert!(
        events
            .claim_session_banner_line(channel_id, &ProviderKind::Codex)
            .is_some(),
        "after a full clear the next lifecycle snapshot owns a fresh claim"
    );
}

/// #3983 item4 — with no live tmux marker (`session_instance_key == None`) the
/// dedup falls back to the provider session id, so a headless session still
/// banners exactly once and a genuinely different provider session re-arms it.
#[test]
fn session_banner_dedup_falls_back_to_provider_session_id() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(39834);

    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        None, // no instance key → provider-session-id fallback
        "session_resumed",
        &json!({ "provider_session_id": "prov-A", "tmux_reused": true }),
    ));
    assert!(
        events
            .claim_session_banner_line(channel_id, &ProviderKind::Claude)
            .is_some()
    );
    assert!(
        events
            .claim_session_banner_line(channel_id, &ProviderKind::Claude)
            .is_none()
    );

    // A genuinely different provider session (still no instance key) re-arms.
    assert!(events.set_session_panel_lifecycle_event(
        channel_id,
        None,
        "session_resumed",
        &json!({ "provider_session_id": "prov-B", "tmux_reused": true }),
    ));
    assert!(
        events
            .claim_session_banner_line(channel_id, &ProviderKind::Claude)
            .is_some(),
        "a different provider session re-arms the one-shot banner"
    );
}

#[test]
fn status_panel_clamps_codex_context_usage_display_to_window() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(189);
    assert!(events.set_context_panel_usage(channel_id, None, 2_300_000, 0, 0, 272_000, 60));

    let rendered = events.render_status_panel(channel_id, &ProviderKind::Codex, 1_700_000_000);

    assert!(rendered.contains("⚠️ 272.0k / 272.0k (100%) · auto-compact 60%"));
    assert!(!rendered.contains("2.3M"));
}

#[test]
fn completion_footer_keeps_background_agent_pending_payload_open() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(1901);
    events.push_status_event(
        channel_id,
        StatusEvent::TurnCompleted {
            background: false,
            background_agent_pending: true,
        },
    );

    assert_eq!(
        status_for(&events, channel_id),
        DerivedStatus::Completed {
            kind: CompletedKind::Foreground
        },
        "the turn still finalizes even when background agents remain pending"
    );
    let rendered = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let block = rendered.block.expect("pending background agent line");

    assert!(rendered.has_unfinished_entries);
    assert!(block.contains("Background agents"));
    assert!(block.contains("Waiting for background agents ⠸"));
}

#[test]
fn waiting_block_above_tasks_renders_exactly_once_4860() {
    // Case 2: a terminal (non-background) task section is present but shows no
    // unfinished background entry — the waiting block is prepended ABOVE the
    // Tasks section exactly once.
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(1905);
    events.push_status_event(
        channel_id,
        StatusEvent::TaskToolUpdate {
            name: "TaskUpdate".to_string(),
            task_id: Some("t-4860".to_string()),
            summary: Some("done work".to_string()),
            status: Some("completed".to_string()),
        },
    );
    events.push_status_event(
        channel_id,
        StatusEvent::TurnCompleted {
            background: false,
            background_agent_pending: true,
        },
    );
    let rendered = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let block = rendered.block.expect("pending footer with tasks");
    assert!(rendered.has_unfinished_entries);
    assert_eq!(
        block.matches("Waiting for background agents").count(),
        1,
        "the waiting block must not be double-inserted around the clamp: {block:?}"
    );
    assert_eq!(block.matches("Background agents").count(), 1);
    assert!(block.contains("Tasks"));
}

#[test]
fn background_bash_notification_finalizes_only_exact_tool_use_id() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_089_101);
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id_for_footer_mode(
            "Bash",
            &json!({
                "command": "codex exec",
                "description": "Launch codex for voice S2",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_voice"),
            true,
        ),
    );

    events.push_status_events(
        channel_id,
        status_events_from_task_notification_with_tool_use_id(
            "background",
            "completed",
            "Background command \"Launch codex for other\" completed (exit code 0)",
            Some("toolu_other"),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_task_notification_with_tool_use_id(
            "background",
            "completed",
            "Background command without id completed (exit code 0)",
            None,
        ),
    );

    let still_running =
        events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    let running_line = still_running
        .lines()
        .find(|line| line.contains("Bash Launch codex for voice S2"))
        .unwrap_or_else(|| panic!("background Bash task slot missing in: {still_running}"));
    assert!(
        !running_line.contains('✓') && !running_line.contains('✗'),
        "non-matching or id-less notification must not finalize: {running_line}"
    );

    events.push_status_events(
        channel_id,
        status_events_from_task_notification_with_tool_use_id(
            "background",
            "completed",
            "Background command \"Launch codex for voice S2\" completed (exit code 0)",
            Some("toolu_voice"),
        ),
    );

    // #4093: completed tasks are hidden from the live panel, so verify the ✓ on
    // the completion footer, which still renders terminal marks.
    let done = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let done_block = done
        .block
        .expect("completed background task should render in the completion footer");
    let done_line = footer_line_containing(&done_block, "Bash Launch codex for voice S2");
    assert!(
        done_line.contains('✓'),
        "matching notification must mark ✓: {done_line}"
    );
}

#[test]
fn background_bash_record_reconstruction_ack_does_not_finalize_then_notification_flips() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_089_103);
    events.push_status_events(
        channel_id,
        status_events_from_json_for_footer_mode(
            &json!({
                "type": "assistant",
                "message": {
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_record_bash",
                        "name": "Bash",
                        "input": {
                            "command": "cd /tmp/adk && codex exec",
                            "description": "Launch codex for SharedData S4",
                            "run_in_background": true
                        }
                    }]
                }
            }),
            true,
        ),
    );

    let ack_events = status_events_from_json_for_footer_mode(
        &json!({
            "type": "user",
            "message": {
                "content": [{
                    "tool_use_id": "toolu_record_bash",
                    "type": "tool_result",
                    "content": "Command running in background with ID: bdri3xti5. Output is being written to: /tmp/tasks/bdri3xti5.output.",
                    "is_error": false
                }]
            },
            "toolUseResult": {
                "stdout": "",
                "stderr": "",
                "interrupted": false,
                "isImage": false,
                "noOutputExpected": false,
                "backgroundTaskId": "bdri3xti5"
            }
        }),
        true,
    );
    assert!(
        !ack_events
            .iter()
            .any(|event| matches!(event, StatusEvent::BackgroundTaskEnd { .. })),
        "background Bash launch ACK must not synthesize BackgroundTaskEnd: {ack_events:?}"
    );
    events.push_status_events(channel_id, ack_events);

    let running = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    let running_line = running
        .lines()
        .find(|line| line.contains("Bash Launch codex for SharedData S4"))
        .unwrap_or_else(|| panic!("background Bash task slot missing in: {running}"));
    assert!(
        !running_line.contains('✓') && !running_line.contains('✗'),
        "launch ACK must leave reconstructed slot running: {running_line}"
    );

    events.push_status_events(
        channel_id,
        status_events_from_json_for_footer_mode(
            &json!({
                "type": "system",
                "subtype": "task_notification",
                "task_notification_kind": "background",
                "task_id": "bdri3xti5",
                "tool_use_id": "toolu_record_bash",
                "status": "completed",
                "summary": "Background command \"Launch codex for SharedData S4\" completed (exit code 0)"
            }),
            true,
        ),
    );

    // #4093: completed tasks are hidden from the live panel; verify the flipped
    // ✓ on the completion footer, which still renders terminal marks.
    let done = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let done_block = done
        .block
        .expect("reconstructed completed task should render in the completion footer");
    let done_line = footer_line_containing(&done_block, "Bash Launch codex for SharedData S4");
    assert!(
        done_line.contains('✓'),
        "matching reconstructed notification must flip ✓: {done_line}"
    );
}

fn push_background_bash_task(
    events: &PlaceholderLiveEvents,
    channel_id: ChannelId,
    summary: &str,
    tool_use_id: &str,
) {
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id_for_footer_mode(
            "Bash",
            &json!({
                "command": "sleep 1",
                "description": summary,
                "run_in_background": true
            })
            .to_string(),
            Some(tool_use_id),
            true,
        ),
    );
}

// #3391: a background task's slot identity keys on its `tool_use_id`.
fn bg_task_id(tool_use_id: &str) -> super::completion_footer::TerminalSlotId {
    super::completion_footer::TerminalSlotId::Task(super::completion_footer::SlotKey::ToolUseId(
        tool_use_id.to_string(),
    ))
}

// #3391: a subagent slot keyed on its launching `tool_use_id`.
fn subagent_id(tool_use_id: &str) -> super::completion_footer::TerminalSlotId {
    super::completion_footer::TerminalSlotId::Subagent(
        super::completion_footer::SlotKey::ToolUseId(tool_use_id.to_string()),
    )
}

fn complete_background_bash_task(
    events: &PlaceholderLiveEvents,
    channel_id: ChannelId,
    tool_use_id: &str,
) {
    events.push_status_events(
        channel_id,
        status_events_from_task_notification_with_tool_use_id(
            "background",
            "completed",
            "Background command completed (exit code 0)",
            Some(tool_use_id),
        ),
    );
}

#[test]
fn completion_footer_undelivered_terminal_task_keeps_rendering_and_inflight_never_evicts() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_391_002);
    push_background_bash_task(&events, channel_id, "Stay running", "toolu_3391_stay");
    push_background_bash_task(
        &events,
        channel_id,
        "Retry my checkmark",
        "toolu_3391_retry",
    );
    complete_background_bash_task(&events, channel_id, "toolu_3391_retry");

    // A failed Discord edit never acks the render, so the ✓ renders again.
    let first = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    assert_eq!(first.delivered_terminal_ids.len(), 1);
    let retry = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠼");
    assert!(
        retry
            .block
            .expect("undelivered terminal task should re-render")
            .contains("Bash Retry my checkmark ✓")
    );
    assert_eq!(retry.delivered_terminal_ids, first.delivered_terminal_ids);

    // Stale/unknown identities and the in-flight slot's id never evict anything.
    events.evict_delivered_terminal_footer_tasks(
        channel_id,
        &[bg_task_id("toolu_3391_stay"), bg_task_id("toolu_unknown")],
    );
    let after = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let after_block = after.block.expect("both tasks should still render");
    assert!(after_block.contains("Bash Retry my checkmark ✓"));
    assert!(after_block.contains("Bash Stay running ⠸"));
}

// #3391 Finding 1(a) collision pin: two slots render the IDENTICAL terminal
// line but only ONE survives the 600B clamp. Slot-identity eviction must drop
// EXACTLY the render-reported candidate; the clamped-out duplicate keeps its ✓ and
// re-renders. The old line-string eviction dropped BOTH (matched the shared
// line), permanently swallowing the clamped-out mark, so this FAILS on HEAD.
#[test]
fn completion_footer_identical_terminal_lines_evict_only_the_delivered_slot() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_391_201);
    const DUP_SUMMARY: &str = "Wait until CI settles";

    // Push dup_a first, then padding, then dup_b. Newest renders first (`.rev()`),
    // so render order is [Tasks, dup_b, ...padding, dup_a]: dup_b survives the
    // clamp while dup_a is pushed past the 600B budget.
    push_background_bash_task(&events, channel_id, DUP_SUMMARY, "toolu_dup_a");
    complete_background_bash_task(&events, channel_id, "toolu_dup_a");
    for i in 0..8 {
        let id = format!("toolu_pad_{i:02}");
        push_background_bash_task(
            &events,
            channel_id,
            &format!("Padding job {i:02} {}", "y".repeat(80)),
            &id,
        );
        complete_background_bash_task(&events, channel_id, &id);
    }
    push_background_bash_task(&events, channel_id, DUP_SUMMARY, "toolu_dup_b");
    complete_background_bash_task(&events, channel_id, "toolu_dup_b");

    let first = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let first_block = first.block.expect("clamped task section should render");
    let dup_line = format!("└ Bash {DUP_SUMMARY} ✓");
    assert!(
        first_block.contains(&dup_line),
        "the surviving duplicate's line should render: {first_block}"
    );
    // dup_b survives into the render-local candidate set; dup_a is clamped out.
    assert!(
        first
            .delivered_terminal_ids
            .contains(&bg_task_id("toolu_dup_b"))
    );
    assert!(
        !first
            .delivered_terminal_ids
            .contains(&bg_task_id("toolu_dup_a")),
        "the clamped-out duplicate must NOT be reported delivered"
    );

    events.evict_delivered_terminal_footer_tasks(channel_id, &first.delivered_terminal_ids);

    // After eviction, non-candidate dup_a is still terminal and re-renders
    // its identical ✓ line. With the old line-string eviction both vanished.
    let second = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠼");
    let second_block = second.block.expect("clamped-out duplicate must re-render");
    assert!(
        second_block.contains(&dup_line),
        "the clamped-out duplicate's ✓ must survive eviction of its twin: {second_block}"
    );
    assert!(
        second
            .delivered_terminal_ids
            .contains(&bg_task_id("toolu_dup_a"))
    );
    assert!(
        !second
            .delivered_terminal_ids
            .contains(&bg_task_id("toolu_dup_b")),
        "the already-evicted slot must not re-appear"
    );
}

// #3391 Finding 1(b) race pin: a running slot turns terminal AFTER its render
// snapshot but BEFORE ack, and the reported mark belonged to a DIFFERENT slot
// whose line is identical. The newly-terminal slot must NOT be evicted — its
// own mark was absent from that source block. The old line-string eviction matched the shared
// line and dropped it, so this FAILS on HEAD.
#[test]
fn completion_footer_slot_turning_terminal_before_ack_is_not_evicted_on_twin_line() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_391_202);
    const TWIN_SUMMARY: &str = "Bash Wait until CI settles";

    // Candidate: completed twin whose mark is in this renderer's source block.
    push_background_bash_task(&events, channel_id, TWIN_SUMMARY, "toolu_delivered");
    complete_background_bash_task(&events, channel_id, "toolu_delivered");
    // racing: identical summary, still RUNNING at render time.
    push_background_bash_task(&events, channel_id, TWIN_SUMMARY, "toolu_racing");

    let delivered = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    // Only the completed twin's id is reported; the running slot is in-flight.
    assert_eq!(
        delivered.delivered_terminal_ids,
        vec![bg_task_id("toolu_delivered")]
    );

    // The edit is in flight; before the ack lands the racing slot completes and
    // now renders the IDENTICAL terminal line as the reported twin.
    complete_background_bash_task(&events, channel_id, "toolu_racing");

    events.evict_delivered_terminal_footer_tasks(channel_id, &delivered.delivered_terminal_ids);

    // The racing slot's ✓ was absent from the acknowledged source block, so it
    // must still render next time; only the reported twin is gone.
    let next = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠼");
    next.block.expect("racing slot's mark must still render");
    assert_eq!(
        next.delivered_terminal_ids,
        vec![bg_task_id("toolu_racing")],
        "only the racing slot's never-delivered mark should remain"
    );
}

// #3391 round 3 helper: pull the single rendered footer line that contains
// `needle` so a test can assert what its TAIL looks like after truncation.
fn footer_line_containing<'a>(block: &'a str, needle: &str) -> &'a str {
    block
        .lines()
        .find(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("no footer line contains {needle:?}: {block}"))
}

// #3391 Finding 2 migration filter: the #3386 carry-over (clear-preserving
// residuals) must drop an EVICTED terminal subagent. A background subagent that
// completed and was evicted from the reported candidate set must not re-appear in the carried
// footer; an in-flight background subagent does carry over.
#[test]
fn completion_footer_evicted_subagent_does_not_survive_migration_carry_over() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_391_204);
    events.push_status_event(
        channel_id,
        StatusEvent::SubagentStart {
            subagent_type: Some("bgworker".to_string()),
            desc: Some("Finished bg agent".to_string()),
            agent_id: None,
            tool_use_id: Some("toolu_bg_done".to_string()),
            background: true,
        },
    );
    events.push_status_event(
        channel_id,
        StatusEvent::SubagentStart {
            subagent_type: Some("bgworker".to_string()),
            desc: Some("Running bg agent".to_string()),
            agent_id: None,
            tool_use_id: Some("toolu_bg_run".to_string()),
            background: true,
        },
    );
    events.push_status_event(
        channel_id,
        StatusEvent::SubagentEnd {
            success: true,
            agent_id: None,
            desc: None,
            tool_use_id: Some("toolu_bg_done".to_string()),
            summary: None,
            ack_only: false,
        },
    );

    let delivered = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    assert_eq!(
        delivered.delivered_terminal_ids,
        vec![subagent_id("toolu_bg_done")]
    );
    events.evict_delivered_terminal_footer_tasks(channel_id, &delivered.delivered_terminal_ids);

    // #3386 migration carry-over: only unfinished background residuals survive.
    events.clear_channel_preserving_footer_residuals(channel_id);
    let carried = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠼");
    let carried_block = carried
        .block
        .expect("running residual subagent carries over");
    assert!(
        !carried_block.contains("Finished bg agent"),
        "an evicted terminal subagent must not carry over: {carried_block}"
    );
    assert!(carried_block.contains("Running bg agent"));
}

#[test]
fn footer_residual_entries_carry_to_next_turn_and_finished_entries_do_not() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_089_107);
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id_for_footer_mode(
            "Bash",
            &json!({
                "command": "codex exec carry",
                "description": "Carry bash task",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_carry_bash"),
            true,
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id_for_footer_mode(
            "Bash",
            &json!({
                "command": "codex exec done",
                "description": "Finished bash task",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_done_bash"),
            true,
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_task_notification_with_tool_use_id(
            "background",
            "completed",
            "Background command completed",
            Some("toolu_done_bash"),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({
                "subagent_type": "bgworker",
                "description": "Carry agent task",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_carry_agent"),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_result_with_id(Some("Task"), false, Some("toolu_carry_agent")),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({
                "subagent_type": "bgworker",
                "description": "Finished agent task",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_done_agent"),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_result_with_id(Some("Task"), false, Some("toolu_done_agent")),
    );
    events.push_status_events(
        channel_id,
        status_events_from_task_notification_with_tool_use_id(
            "subagent",
            "completed",
            "finished agent done",
            Some("toolu_done_agent"),
        ),
    );

    events.clear_channel_preserving_footer_residuals(channel_id);

    let live = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    assert!(live.contains("Bash Carry bash task"));
    assert!(live.contains("bgworker Carry agent task"));
    assert!(!live.contains("Finished bash task"));
    assert!(!live.contains("Finished agent task"));

    let footer = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let footer_block = footer.block.expect("carried residual footer should render");
    assert!(footer.has_unfinished_entries);
    assert!(footer_block.contains("Bash Carry bash task ⠸"));
    assert!(footer_block.contains("bgworker Carry agent task ⠸"));
    assert!(!footer_block.contains("Finished bash task"));
    assert!(!footer_block.contains("Finished agent task"));

    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id_for_footer_mode(
            "Bash",
            &json!({
                "command": "codex exec carry replay",
                "description": "Carry bash task replay",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_carry_bash"),
            true,
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({
                "subagent_type": "bgworker",
                "description": "Carry agent task replay",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_carry_agent"),
        ),
    );

    let deduped = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    let slot_lines = deduped
        .lines()
        .filter(|line| line.starts_with("-# └ "))
        .collect::<Vec<_>>();
    assert_eq!(deduped.matches("toolu_carry_bash").count(), 0);
    assert_eq!(
        slot_lines
            .iter()
            .filter(|line| line.contains("Carry bash task"))
            .count(),
        1
    );
    assert_eq!(
        slot_lines
            .iter()
            .filter(|line| line.contains("Carry agent task"))
            .count(),
        1
    );
}

#[test]
fn carried_residual_entries_finalize_by_exact_tool_use_id_on_latest_state() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_089_108);
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id_for_footer_mode(
            "Bash",
            &json!({
                "command": "codex exec exact",
                "description": "Exact carried bash",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_exact_bash"),
            true,
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({
                "subagent_type": "bgworker",
                "description": "Exact carried agent",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_exact_agent"),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_result_with_id(Some("Task"), false, Some("toolu_exact_agent")),
    );
    events.clear_channel_preserving_footer_residuals(channel_id);

    events.push_status_events(
        channel_id,
        status_events_from_task_notification_with_tool_use_id(
            "background",
            "completed",
            "wrong bash complete",
            Some("toolu_other_bash"),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_task_notification_with_tool_use_id(
            "subagent",
            "completed",
            "wrong agent complete",
            Some("toolu_other_agent"),
        ),
    );
    let still_running = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let still_running_block = still_running.block.expect("carried entries should render");
    assert!(still_running.has_unfinished_entries);
    assert!(still_running_block.contains("Exact carried bash ⠸"));
    assert!(still_running_block.contains("Exact carried agent ⠸"));
    assert!(!still_running_block.contains('✓'));

    events.push_status_events(
        channel_id,
        status_events_from_task_notification_with_tool_use_id(
            "background",
            "completed",
            "exact bash complete",
            Some("toolu_exact_bash"),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_task_notification_with_tool_use_id(
            "subagent",
            "completed",
            "exact agent complete",
            Some("toolu_exact_agent"),
        ),
    );
    let done = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠼");
    let done_block = done.block.expect("finished carried entries should render");
    assert!(!done.has_unfinished_entries);
    assert!(done_block.contains("Exact carried bash ✓"));
    assert!(done_block.contains("Exact carried agent — exact agent complete ✓"));
    assert!(!done_block.contains('⠼'));
}

#[test]
fn newer_panel_cache_invalidation_survives_stale_clear() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_340_004);
    let message_id = 94;

    events.invalidate_panel_cache(channel_id, message_id);
    let first_epoch = events
        .panel_cache_invalidation_epoch(channel_id, message_id)
        .expect("first epoch");
    events.invalidate_panel_cache(channel_id, message_id);
    let second_epoch = events
        .panel_cache_invalidation_epoch(channel_id, message_id)
        .expect("second epoch");
    assert_ne!(first_epoch, second_epoch);
    assert!(!events.clear_panel_cache_invalidation_if_epoch(channel_id, message_id, first_epoch,));
    assert_eq!(
        events.panel_cache_invalidation_epoch(channel_id, message_id),
        Some(second_epoch)
    );
}

#[test]
fn failed_panel_edit_keeps_invalidation_for_retry() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_340_005);
    let message_id = 95;

    events.invalidate_panel_cache(channel_id, message_id);
    let epoch = events
        .panel_cache_invalidation_epoch(channel_id, message_id)
        .expect("retry epoch");
    let edit_succeeded = false;
    if edit_succeeded {
        events.clear_panel_cache_invalidation_if_epoch(channel_id, message_id, epoch);
    }
    assert_eq!(
        events.panel_cache_invalidation_epoch(channel_id, message_id),
        Some(epoch)
    );
}

#[test]
fn background_bash_command_only_slot_hides_raw_command_3806() {
    let events = PlaceholderLiveEvents::with_tool_activity_display(Class);
    let channel_id = ChannelId::new(3_806_002);
    let raw_command = "codex exec --skip-git-repo-check -m gpt-5.5";
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id_for_footer_mode(
            "Bash",
            &json!({
                "command": raw_command,
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_raw_command_hidden"),
            true,
        ),
    );

    let rendered = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    assert!(rendered.contains("Tasks"));
    assert!(
        rendered.contains("└ Bash"),
        "background Bash class should remain visible: {rendered}"
    );
    assert!(
        rendered.contains("🔧 마지막 도구 ([Bash]"),
        "background Bash class must remain visible as the latest tool: {rendered}"
    );
    assert!(
        !rendered.contains(raw_command),
        "background Bash slot must not leak raw command detail: {rendered}"
    );
}

// #3084: a long-running Task subagent returns its result AFTER intervening
// short foreground tools. With FIFO pairing the wrong tool was popped and the
// real subagent's SubagentEnd never fired, leaving a ghost "running" marker
// (no ✓/✗). With tool_use_id pairing the delayed result must still close the
// correct slot as done.
#[test]
fn status_panel_pairs_subagent_by_tool_use_id_despite_interleaving() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(384);

    // Task A starts (long-running), id "task-a".
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({"subagent_type": "explorer", "description": "Investigate #3084"}).to_string(),
            Some("task-a"),
        ),
    );
    // Foreground Bash use + result resolves first (id "bash-1").
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Bash",
            &json!({"command": "cargo test"}).to_string(),
            Some("bash-1"),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_result_with_id(Some("Bash"), false, Some("bash-1")),
    );
    // An ID-less foreground Read resolves next.
    events.push_status_events(
        channel_id,
        status_events_from_tool_use("Read", &json!({"file_path": "/tmp/x"}).to_string()),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_result(Some("Read"), false),
    );
    // Finally Task A's own delayed result arrives, paired by id "task-a".
    events.push_status_events(
        channel_id,
        status_events_from_tool_result_with_id(Some("Task"), false, Some("task-a")),
    );

    // #4367: the completed subagent is hidden from the live panel; verify the ✓
    // pairing on the completion footer, which still renders terminal marks.
    let footer = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let block = footer
        .block
        .expect("completed subagent should render in the completion footer");
    assert!(block.contains("Subagents"));
    assert!(block.contains("explorer Investigate #3084"));
    // The subagent must be marked done — no ghost running marker.
    assert!(
        block.contains('✓'),
        "subagent should be closed as done, got: {block}"
    );
    assert!(
        !block.contains('✗'),
        "successful subagent must not show failure marker, got: {block}"
    );
}

// #3086 P1 #1: a `user` record carrying the subagent `toolUseResult` aggregate
// PLUS multiple `tool_result` blocks (the finished subagent's Task result + an
// unrelated foreground tool result) while ANOTHER subagent is still running must
// attribute the Done summary ONLY to the matching subagent slot. The unrelated
// block must NOT emit a Done/summary, and the aggregate must NOT mis-route to
// the still-running slot via the last-unfinished fallback.
#[test]
fn status_panel_subagent_summary_attaches_only_to_matching_slot() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(389);

    // Two subagents start in parallel: "done" (will finish) and "running"
    // (stays running). A foreground Bash also runs concurrently.
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({"subagent_type": "finisher", "description": "Finishing work"}).to_string(),
            Some("toolu_done"),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({"subagent_type": "worker", "description": "Still running"}).to_string(),
            Some("toolu_running"),
        ),
    );

    // One `user` record carries the subagent aggregate (for toolu_done) AND a
    // second, unrelated foreground tool_result in the same batch.
    events.push_status_events(
        channel_id,
        status_events_from_json(&json!({
            "type": "user",
            "message": {
                "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": "toolu_done",
                        "is_error": false
                    },
                    {
                        "type": "tool_result",
                        "tool_use_id": "toolu_bash_unrelated",
                        "is_error": false
                    }
                ]
            },
            "toolUseResult": {
                "agentId": "afinisher00000000",
                "totalToolUseCount": 12,
                "totalTokens": 5000,
                "totalDurationMs": 30_000
            }
        })),
    );

    // #4367: the finished subagent is hidden from the live panel, but the footer
    // renders BOTH the finished (finisher) and still-running (worker) slots, so
    // verify summary attribution there.
    let footer = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let block = footer
        .block
        .expect("subagents should render in the completion footer");
    let finisher_line = footer_line_containing(&block, "finisher Finishing work");
    let worker_line = footer_line_containing(&block, "worker Still running");

    // The matching subagent gets the Done summary and is marked done.
    assert!(
        finisher_line.contains("Done (12 tools · 5k tokens · 30s)"),
        "matching subagent must carry the Done summary, got: {finisher_line}"
    );
    assert!(
        finisher_line.contains('✓'),
        "matching subagent must be marked done, got: {finisher_line}"
    );

    // The still-running subagent must NOT be touched: no Done summary, no
    // done/fail marker. The unrelated block + the aggregate must never mis-route
    // here via the last-unfinished fallback.
    assert!(
        !worker_line.contains("Done ("),
        "running subagent must not get a stray Done summary, got: {worker_line}"
    );
    assert!(
        !worker_line.contains('✓') && !worker_line.contains('✗'),
        "running subagent must stay running (no marker), got: {worker_line}"
    );
}

// Status-panel premature-✓ bug: a subagent launched with `run_in_background`
// returns its Task `tool_result` immediately (a launch ack) while the subagent
// keeps running and outlives the launching turn. The panel must NOT mark such a
// background subagent ✓ on that ack-only end; it stays running until a GENUINE
// completion (terminal task_notification) arrives.
#[test]
fn status_panel_background_subagent_not_marked_done_on_launch_ack() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(871);

    // Background subagent launched.
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({
                "subagent_type": "bgworker",
                "description": "Long background job",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_bg"),
        ),
    );
    // The Task tool_result fires immediately — only a launch ack. For a
    // background dispatch the subagent is still running, so this MUST NOT
    // finalize the slot.
    events.push_status_events(
        channel_id,
        status_events_from_tool_result_with_id(Some("Task"), false, Some("toolu_bg")),
    );

    let rendered_running =
        events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    let bg_line = rendered_running
        .lines()
        .find(|line| line.contains("bgworker Long background job"))
        .unwrap_or_else(|| panic!("background subagent slot missing in: {rendered_running}"));
    assert!(
        !bg_line.contains('✓') && !bg_line.contains('✗'),
        "background subagent must stay running on the launch ack (no ✓), got: {bg_line}"
    );

    // A terminal task_notification is the real completion → now it is ✓.
    events.push_status_events(
        channel_id,
        status_events_from_task_notification("subagent", "completed", "all done"),
    );
    // #4367: the now-completed subagent is hidden from the live panel; verify the
    // ✓ on the completion footer.
    let footer = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let block = footer
        .block
        .expect("completed background subagent should render in the completion footer");
    let bg_done_line = footer_line_containing(&block, "bgworker Long background job");
    assert!(
        bg_done_line.contains('✓'),
        "background subagent must be ✓ after a terminal task_notification, got: {bg_done_line}"
    );
}

// #3368: the raw JSONL stream may contain an async launch-ack `toolUseResult`
// with an agentId but no accounting. That is dispatch acknowledgment, not a
// completion, so status_events_from_json must not synthesize SubagentEnd.
#[test]
fn status_events_json_async_launch_ack_does_not_close_background_subagent() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(875);

    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({
                "subagent_type": "bgworker",
                "description": "Launch ack record reconstruction",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_launch_ack"),
        ),
    );

    let reconstructed = status_events_from_json(&json!({
        "type": "user",
        "message": {
            "content": [{
                "type": "tool_result",
                "tool_use_id": "toolu_launch_ack",
                "is_error": false
            }]
        },
        "toolUseResult": {
            "isAsync": true,
            "status": "async_launched",
            "agentId": "a31353d794c259eb9",
            "description": "...",
            "prompt": "...",
            "outputFile": "...",
            "canReadOutputFile": true
        }
    }));
    assert!(
        !reconstructed
            .iter()
            .any(|event| matches!(event, StatusEvent::SubagentEnd { .. })),
        "launch ack must not synthesize SubagentEnd: {reconstructed:?}"
    );

    events.push_status_events(channel_id, reconstructed);
    let rendered = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    let line = rendered
        .lines()
        .find(|line| line.contains("bgworker Launch ack record reconstruction"))
        .unwrap_or_else(|| panic!("background subagent slot missing in: {rendered}"));
    assert!(
        !line.contains('✓') && !line.contains('✗') && !line.contains("Done ("),
        "background subagent must stay running on async launch ack, got: {line}"
    );
}

// #3920: a modern async `Agent` launch carries NO `run_in_background` in the
// tool INPUT — its async-ness is known only from the launch-ack `toolUseResult`
// (`isAsync`/`status: async_launched`). The slot therefore starts foreground
// (`background: false`); before #3920 it was dropped at the very next turn
// boundary, so a long-running background Agent subagent spawned in a prior turn
// never showed on the status panel (only Bash `run_in_background` tasks did).
// The launch-ack must PROMOTE the slot to a background subagent so it SURVIVES
// turn-boundary resets and stays observable for parallel-work monitoring.
#[test]
fn status_panel_async_agent_subagent_survives_turn_boundary_after_launch_ack() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_920_001);

    // Spawning turn: Agent tool_use WITHOUT `run_in_background` → foreground slot.
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Agent",
            &json!({
                "subagent_type": "general-purpose",
                "description": "Implement #3897 r4"
            })
            .to_string(),
            Some("toolu_agent_3897"),
        ),
    );

    // The async launch-ack (record-level `isAsync`/`async_launched`, no
    // accounting) arrives as a `user` record on the watcher/json path.
    events.push_status_events(
        channel_id,
        status_events_from_json(&json!({
            "type": "user",
            "message": {
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_agent_3897",
                    "is_error": false
                }]
            },
            "toolUseResult": {
                "isAsync": true,
                "status": "async_launched",
                "agentId": "aee5241a0000000",
                "description": "Implement #3897 r4",
                "prompt": "...",
                "outputFile": "...",
                "canReadOutputFile": true
            }
        })),
    );

    let spawning = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    assert!(spawning.contains("Subagents"));
    assert!(
        spawning.contains("general-purpose Implement #3897 r4"),
        "async Agent subagent should render during the spawning turn: {spawning}"
    );

    // Turn boundary: the next turn resets per-turn content, preserving only
    // unfinished BACKGROUND residuals (#3386). The promoted slot must survive.
    events.clear_channel_preserving_footer_residuals(channel_id);

    let next_turn = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_300);
    let line = next_turn
        .lines()
        .find(|line| line.contains("general-purpose Implement #3897 r4"))
        .unwrap_or_else(|| {
            panic!("background Agent subagent must survive the turn boundary: {next_turn}")
        });
    assert!(
        next_turn.contains("Subagents"),
        "the carried background subagent must still render under Subagents: {next_turn}"
    );
    assert!(
        !line.contains('✓') && !line.contains('✗') && !line.contains("Done ("),
        "the carried background subagent is still running (no terminal marker): {line}"
    );
}

#[test]
fn status_panel_async_completion_with_accounting_still_finalizes_subagent() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(876);

    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({
                "subagent_type": "asyncworker",
                "description": "Completion accounting"
            })
            .to_string(),
            Some("toolu_async_done"),
        ),
    );

    events.push_status_events(
        channel_id,
        status_events_from_json(&json!({
            "type": "user",
            "message": {
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_async_done",
                    "is_error": false
                }]
            },
            "toolUseResult": {
                "agentId": "aasyncdone000000",
                "totalToolUseCount": 12,
                "totalTokens": 5000,
                "totalDurationMs": 30_000
            }
        })),
    );

    // #4367: the completed subagent is hidden from the live panel; verify the Done
    // summary + ✓ on the completion footer.
    let footer = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let block = footer
        .block
        .expect("completed subagent should render in the completion footer");
    let line = footer_line_containing(&block, "asyncworker Completion accounting");
    assert!(
        line.contains("Done (12 tools · 5k tokens · 30s)") && line.contains('✓'),
        "completion with accounting must still finalize, got: {line}"
    );
}

// #3359: an ack-only Task result with a non-matching tool_use_id must be
// ignored, not routed through the last-unfinished fallback. The later
// summary-bearing completion with the matching id is the first event allowed to
// mark the still-running background subagent done.
#[test]
fn status_panel_background_ack_only_unmatched_id_waits_for_matching_completion() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(874);

    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({
                "subagent_type": "bgworker",
                "description": "Background fallback guard",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_bg_real"),
        ),
    );
    events.push_status_events(
        channel_id,
        vec![StatusEvent::SubagentEnd {
            success: true,
            agent_id: None,
            desc: None,
            tool_use_id: Some("toolu_other".to_string()),
            summary: None,
            ack_only: true,
        }],
    );

    let rendered_running =
        events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    let running_line = rendered_running
        .lines()
        .find(|line| line.contains("bgworker Background fallback guard"))
        .unwrap_or_else(|| panic!("background subagent slot missing in: {rendered_running}"));
    assert!(
        !running_line.contains('✓') && !running_line.contains('✗'),
        "unmatched ack-only end must leave background slot running, got: {running_line}"
    );

    events.push_status_events(
        channel_id,
        vec![StatusEvent::SubagentEnd {
            success: true,
            agent_id: None,
            desc: None,
            tool_use_id: Some("toolu_bg_real".to_string()),
            summary: Some(crate::services::agent_protocol::SubagentSummary {
                tool_count: Some(3),
                tokens: Some(1_200),
                duration_secs: Some(42),
            }),
            ack_only: false,
        }],
    );

    // #4367: the now-completed subagent is hidden from the live panel; verify the
    // Done summary + ✓ on the completion footer.
    let footer = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let block = footer
        .block
        .expect("completed background subagent should render in the completion footer");
    let done_line = footer_line_containing(&block, "bgworker Background fallback guard");
    assert!(
        done_line.contains("Done (3 tools · 1.2k tokens · 42s)"),
        "matching summary completion must attach accounting, got: {done_line}"
    );
    assert!(
        done_line.contains('✓'),
        "matching summary completion must mark the slot done, got: {done_line}"
    );
}

// #3086 P1: a single `user` record may BATCH multiple finished subagents, each
// `tool_result` block carrying its OWN `toolUseResult` aggregate. Each Done
// summary must land on ITS OWN slot (keyed by that block's tool_use_id), not all
// on the first id-bearing block. Subagent A (tuA, summaryA) and subagent B (tuB,
// summaryB) both finish in one batched record: A's summary → slot tuA, B's → tuB.
#[test]
fn status_panel_batched_multi_subagent_summaries_land_on_own_slots() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(392);

    // Two subagents start in parallel.
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({"subagent_type": "alpha", "description": "Task A"}).to_string(),
            Some("toolu_a"),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({"subagent_type": "beta", "description": "Task B"}).to_string(),
            Some("toolu_b"),
        ),
    );

    // ONE `user` record batches BOTH finished subagents. Each `tool_result`
    // block carries its OWN `toolUseResult` aggregate (its own agentId/total*).
    events.push_status_events(
        channel_id,
        status_events_from_json(&json!({
            "type": "user",
            "message": {
                "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": "toolu_a",
                        "is_error": false,
                        "toolUseResult": {
                            "agentId": "aalpha00000000000",
                            "totalToolUseCount": 12,
                            "totalTokens": 5000,
                            "totalDurationMs": 30_000
                        }
                    },
                    {
                        "type": "tool_result",
                        "tool_use_id": "toolu_b",
                        "is_error": false,
                        "toolUseResult": {
                            "agentId": "abeta000000000000",
                            "totalToolUseCount": 81,
                            "totalTokens": 28824,
                            "totalDurationMs": 1_140_000
                        }
                    }
                ]
            }
        })),
    );

    // #4367: both completed subagents are hidden from the live panel; verify the
    // per-slot Done summaries on the completion footer (still terminal-aware).
    let footer = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let block = footer
        .block
        .expect("completed subagents should render in the completion footer");
    let alpha_line = footer_line_containing(&block, "alpha Task A");
    let beta_line = footer_line_containing(&block, "beta Task B");

    // A's aggregate lands on A's slot (tuA), B's on B's slot (tuB) — NOT both on
    // the first block.
    assert!(
        alpha_line.contains("Done (12 tools · 5k tokens · 30s)"),
        "alpha must carry its OWN summary, got: {alpha_line}"
    );
    assert!(
        alpha_line.contains('✓'),
        "alpha must be marked done, got: {alpha_line}"
    );
    assert!(
        beta_line.contains("Done (81 tools · 28.8k tokens · 19m)"),
        "beta must carry its OWN summary, got: {beta_line}"
    );
    assert!(
        beta_line.contains('✓'),
        "beta must be marked done, got: {beta_line}"
    );
}

// #4396: a single batched `user` record may complete N parallel subagents while
// carrying only ONE record-level `toolUseResult` aggregate (no per-block
// aggregates). The aggregate is owned by the FIRST id-bearing block; the other
// Task results must STILL close their slots (summary-less `SubagentEnd`), not
// fall through to a bare `ToolEnd` that leaves them permanently unfinished —
// the exact #4396 symptom: no footer ✓/✗ and the #4367 live filter never hides
// them. An unrelated ordinary tool result batched into the same record must
// stay a no-op (its id matches no subagent slot).
#[test]
fn status_panel_batched_record_level_aggregate_closes_all_parallel_subagents() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4396);

    // Three subagents launched in parallel.
    for (subagent_type, desc, id) in [
        ("alpha", "Scout A", "toolu_4396_a"),
        ("beta", "Scout B", "toolu_4396_b"),
        ("gamma", "Scout C", "toolu_4396_c"),
    ] {
        events.push_status_events(
            channel_id,
            status_events_from_tool_use_with_id(
                "Task",
                &json!({"subagent_type": subagent_type, "description": desc}).to_string(),
                Some(id),
            ),
        );
    }

    // ONE `user` record batches ALL THREE Task results (plus an unrelated
    // ordinary tool result) with only a RECORD-level aggregate.
    events.push_status_events(
        channel_id,
        status_events_from_json(&json!({
            "type": "user",
            "message": {
                "content": [
                    { "type": "tool_result", "tool_use_id": "toolu_4396_a", "is_error": false },
                    { "type": "tool_result", "tool_use_id": "toolu_4396_b", "is_error": false },
                    { "type": "tool_result", "tool_use_id": "toolu_4396_c", "is_error": false },
                    { "type": "tool_result", "tool_use_id": "toolu_4396_bash", "is_error": false }
                ]
            },
            "toolUseResult": {
                "agentId": "aalpha4396000000",
                "totalToolUseCount": 7,
                "totalTokens": 4200,
                "totalDurationMs": 21_000
            }
        })),
    );

    // Every parallel subagent is terminal: the completion footer marks ALL
    // THREE ✓ (the record aggregate's Done summary belongs to the first
    // id-bearing block only).
    let footer = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let block = footer
        .block
        .expect("completed subagents should render in the completion footer");
    for needle in ["alpha Scout A", "beta Scout B", "gamma Scout C"] {
        let line = footer_line_containing(&block, needle);
        assert!(
            line.contains('✓'),
            "every batched parallel subagent must be marked done, got: {line}"
        );
    }
    assert!(
        footer_line_containing(&block, "alpha Scout A").contains("Done (7 tools"),
        "record-level aggregate belongs to the first id-bearing block, got: {block}"
    );
    // The unrelated ordinary tool result must not fabricate a subagent entry.
    assert_eq!(
        block.matches('✓').count(),
        3,
        "exactly the three launched subagents close — no ghost from the \
         unrelated tool result, got: {block}"
    );

    // #4367 live filter: all three are terminal, so the live panel hides the
    // whole Subagents section (this is what stayed stuck before the fix).
    let rendered = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    assert!(
        !rendered.contains("Subagents"),
        "all-terminal subagents must vanish from the live panel, got: {rendered}"
    );
}

#[test]
fn status_panel_async_completion_agent_id_e2e_pairs_launch_ack_and_task_notification_xml() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_177_013);
    let launch_tool_use_id = "toolu_agent_4177_launch";
    let mismatched_tool_use_id = "toolu_agent_4177_mismatched";
    let agent_id = "a09e45d12a68015a5";
    let launch_desc = "Async #4177 primary slot";
    let xml_desc = "Different #4177 terminal caption";

    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Agent",
            &json!({
                "subagent_type": "general-purpose",
                "description": launch_desc
            })
            .to_string(),
            Some(launch_tool_use_id),
        ),
    );

    let launch_ack = json!({
        "type": "user",
        "message": {
            "content": [{
                "type": "tool_result",
                "tool_use_id": launch_tool_use_id,
                "is_error": false
            }]
        },
        "toolUseResult": {
            "isAsync": true,
            "status": "async_launched",
            "agentId": agent_id,
            "description": launch_desc,
            "prompt": "...",
            "outputFile": "/private/tmp/claude-4177/sess/tasks/a09e45d12a68015a5.output",
            "canReadOutputFile": true
        }
    });
    let launch_blocks = launch_ack["message"]["content"]
        .as_array()
        .expect("launch ack content blocks");
    let promotion_events =
        super::subagent_rollout::async_launch_promote_events(&launch_ack, launch_blocks, 0, false)
            .expect("async launch ack should promote the slot");
    assert!(
        promotion_events.iter().any(|event| matches!(
            event,
            StatusEvent::SubagentStart {
                agent_id: Some(extracted_agent_id),
                tool_use_id: Some(extracted_tool_use_id),
                background: true,
                ..
            } if extracted_agent_id.as_str() == agent_id
                && extracted_tool_use_id.as_str() == launch_tool_use_id
        )),
        "launch ack promotion must carry toolUseResult.agentId: {promotion_events:?}"
    );
    events.push_status_events(channel_id, promotion_events);

    let raw = format!(
        "<task-notification>\n\
        <task-id>{agent_id}</task-id>\n\
        <tool-use-id>{mismatched_tool_use_id}</tool-use-id>\n\
        <output-file>/private/tmp/claude-4177/sess/tasks/{agent_id}.output</output-file>\n\
        <status>completed</status>\n\
        <summary>Agent \"{xml_desc}\" completed</summary>\n\
        <result>Done.</result>\n\
        </task-notification>"
    );
    let completion_events = status_events_from_task_notification_xml_for_footer_mode(&raw, true);
    assert!(
        completion_events.iter().any(|event| matches!(
            event,
            StatusEvent::SubagentEnd {
                success: true,
                agent_id: Some(extracted_agent_id),
                desc: Some(extracted_desc),
                tool_use_id: Some(extracted_tool_use_id),
                ack_only: false,
                ..
            } if extracted_agent_id.as_str() == agent_id
                && extracted_tool_use_id.as_str() == mismatched_tool_use_id
                && extracted_desc.as_str() == xml_desc
        )),
        "task-notification XML must extract task-id as SubagentEnd agent_id: {completion_events:?}"
    );
    events.push_status_events(channel_id, completion_events);

    let status_entry = events
        .status_by_channel
        .get(&channel_id)
        .expect("status panel state");
    let guard = status_entry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let slot = guard
        .subagents
        .iter()
        .find(|slot| slot.tool_use_id.as_deref() == Some(launch_tool_use_id))
        .unwrap_or_else(|| panic!("launched subagent slot missing: {:?}", guard.subagents));
    assert_eq!(slot.desc.as_str(), launch_desc);
    assert_eq!(
        slot.finished,
        Some(true),
        "mismatched tool-use-id and mismatched desc must finalize only via the aligned agent_id fallback"
    );
}

#[test]
fn status_panel_unmatched_completion_ambiguous_auxiliary_match_is_noop() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_177_011);

    for desc in ["First duplicate", "Second duplicate"] {
        events.push_status_event(
            channel_id,
            StatusEvent::SubagentStart {
                subagent_type: Some("agent".to_string()),
                desc: Some(desc.to_string()),
                agent_id: Some("agent-ambiguous-4177".to_string()),
                tool_use_id: None,
                background: true,
            },
        );
    }
    events.push_status_event(
        channel_id,
        StatusEvent::SubagentEnd {
            success: true,
            agent_id: Some("agent-ambiguous-4177".to_string()),
            desc: Some("First duplicate".to_string()),
            tool_use_id: Some("toolu_mismatched_ambiguous".to_string()),
            summary: None,
            ack_only: false,
        },
    );

    let rendered = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    for expected in ["agent First duplicate", "agent Second duplicate"] {
        let line = rendered
            .lines()
            .find(|line| line.contains(expected))
            .unwrap_or_else(|| panic!("subagent slot missing in: {rendered}"));
        assert!(
            !line.contains('✓') && !line.contains('✗'),
            "ambiguous fallback must leave {expected} unfinished, got: {line}"
        );
    }
}

#[test]
fn status_panel_trim_subagents_evicts_finished_before_unfinished() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_177_012);

    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({"subagent_type": "agent", "description": "unfinished 0"}).to_string(),
            Some("toolu_unfinished_0"),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({"subagent_type": "agent", "description": "finished middle"}).to_string(),
            Some("toolu_finished_middle"),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_result_with_id(Some("Task"), false, Some("toolu_finished_middle")),
    );
    for idx in 1..STATUS_PANEL_SUBAGENT_LIMIT {
        events.push_status_events(
            channel_id,
            status_events_from_tool_use_with_id(
                "Task",
                &json!({"subagent_type": "agent", "description": format!("unfinished {idx}")})
                    .to_string(),
                Some(&format!("toolu_unfinished_{idx}")),
            ),
        );
    }

    let status_entry = events
        .status_by_channel
        .get(&channel_id)
        .expect("status panel state");
    let guard = status_entry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    assert_eq!(guard.subagents.len(), STATUS_PANEL_SUBAGENT_LIMIT);
    assert!(
        guard
            .subagents
            .iter()
            .any(|slot| slot.desc == "unfinished 0"),
        "oldest unfinished slot must survive finished-first trim"
    );
    assert!(
        guard
            .subagents
            .iter()
            .all(|slot| slot.desc != "finished middle"),
        "finished slot should be evicted before unfinished slots"
    );
}

#[test]
fn subagent_tool_inputs_never_become_channel_visible_descriptions() {
    let secret = "hvs.CAES.private-token";
    let endpoint = "https://vault-prod.internal.example";

    for (index, name, input) in [
        (
            0_u64,
            "Task",
            json!({"prompt": format!("inspect {secret} at {endpoint}")}),
        ),
        (
            1,
            "Agent",
            json!({"request": format!("inspect {secret} at {endpoint}")}),
        ),
        (
            2,
            "SpawnAgent",
            json!({
                "credentials": {"token": secret},
                "endpoint": endpoint
            }),
        ),
    ] {
        let events = PlaceholderLiveEvents::default();
        let channel_id = ChannelId::new(4_892_310 + index);
        events.push_status_events(
            channel_id,
            status_events_from_tool_use(name, &input.to_string()),
        );

        let status_entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = status_entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            guard
                .last_tool
                .as_ref()
                .and_then(|tool| tool.summary.as_deref()),
            None,
            "subagent tool input must not be retained as args_summary for {name}"
        );
        assert_eq!(
            guard.subagents.first().map(|slot| slot.desc.as_str()),
            Some("subagent"),
            "non-allowlisted subagent input must not become a slot description for {name}"
        );
        drop(guard);
        drop(status_entry);

        let rendered = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
        assert!(
            !rendered.contains(secret) && !rendered.contains(endpoint),
            "subagent tool input must not reach status descriptions for {name}: {rendered}"
        );
        assert!(
            !rendered.contains("credentials") && !rendered.contains("private-token"),
            "subagent input structure must not reach status descriptions for {name}: {rendered}"
        );
    }
}

#[test]
fn tool_use_toolsearch_pretty_json_renders_query_not_bare_brace() {
    // #2847: tool input arrives as serde_json::to_string_pretty (multi-line).
    // Before the fix the live-event line collapsed to a bare "[ToolSearch] {".
    let pretty = serde_json::to_string_pretty(&json!({
        "query": "select:Read,Edit",
        "max_results": 5
    }))
    .unwrap();
    let line = RecentPlaceholderEvent::tool_use("ToolSearch", &pretty)
        .expect("non-empty summary")
        .render_line();
    assert!(line.starts_with("[ToolSearch]"), "got: {line}");
    assert!(line.contains("select:Read,Edit"), "got: {line}");
    assert!(line.contains("limit 5"), "got: {line}");
    assert_ne!(line.trim(), "[ToolSearch] {");
    assert!(!line.trim_end().ends_with('{'), "got: {line}");
}

#[test]
fn tool_use_monitor_pretty_json_renders_summary_not_bare_brace() {
    let pretty = serde_json::to_string_pretty(&json!({
        "description": "watch CI for PR 2850",
        "command": "gh pr checks 2850"
    }))
    .unwrap();
    let line = RecentPlaceholderEvent::tool_use("Monitor", &pretty)
        .expect("non-empty summary")
        .render_line();
    assert!(line.starts_with("[Monitor]"), "got: {line}");
    assert!(line.contains("watch CI for PR 2850"), "got: {line}");
    assert_ne!(line.trim(), "[Monitor] {");
    assert!(!line.trim_end().ends_with('{'), "got: {line}");
}

#[test]
fn compact_json_tool_summaries_redact_cookie_header_map_and_pair_values() {
    let pretty = serde_json::to_string_pretty(&json!({
        "headers": {
            "Cookie": "map-secret-one",
            "Set-Cookie": ["map-secret-two"],
            "X-Cookie": "visible"
        },
        "header_pairs": [
            ["Cookie", "pair-secret-three"],
            ["Set-Cookie", ["pair-secret-four"]],
            ["X-Cookie", "pair-visible"]
        ]
    }))
    .unwrap();

    for tool_name in ["SomeUnknownTool", "mcp__vault__inspect"] {
        let line = RecentPlaceholderEvent::tool_use(tool_name, &pretty)
            .expect("non-empty summary")
            .render_line();
        assert!(line.contains("***"), "got: {line}");
        assert!(line.contains("X-Cookie"), "got: {line}");
        assert!(line.contains("pair-visible"), "got: {line}");
        assert!(!line.contains("map-secret"), "got: {line}");
        assert!(!line.contains("pair-secret"), "got: {line}");
    }
}

#[test]
fn command_tool_summaries_redact_curl_header_and_cookie_option_spellings() {
    let commands = [
        "curl -sHCookie:cluster-secret https://example.test",
        "curl --header 'Cookie: long-header-secret' https://example.test",
        "curl --cookie cookie-option-secret https://example.test",
        "curl -sb$'ansi-cookie-secret' https://example.test",
    ];

    for command in commands {
        let input = json!({ "command": command }).to_string();
        let line = RecentPlaceholderEvent::tool_use("Bash", &input)
            .expect("non-empty summary")
            .render_line();
        assert!(line.contains("***"), "got: {line}");
        assert!(line.contains("https://example.test"), "got: {line}");
        assert!(!line.contains("secret"), "got: {line}");
    }
}

#[test]
fn monitor_tool_summaries_redact_command_fields_before_markdown() {
    let inputs = [
        json!({ "command": "Cookie: session=monitor-one" }).to_string(),
        json!({
            "description": "Cookie: session=monitor-description",
            "command": "curl --cookie session=monitor-two https://example.test"
        })
        .to_string(),
    ];

    for input in inputs {
        let line = RecentPlaceholderEvent::tool_use("Monitor", &input)
            .expect("non-empty summary")
            .render_line();
        assert!(line.starts_with("[Monitor]"), "got: {line}");
        assert!(line.contains("***"), "got: {line}");
        assert!(!line.contains("monitor-"), "got: {line}");
    }
}

// ---------------------------------------------------------------------------
// #3393: user-record `<task-notification>` XML → live panel terminal StatusEvents.
//
// Subagent completions reach the transcript ONLY as this XML (never the
// stream-json `system` record the panel's `system_status_events` parses).
// These tests drive the FULL ingestion: real-shape XML text (incl. the
// hyphenated `<tool-use-id>` from the live transcript) → bridge parse → push →
// `render_completion_footer` shows ✓/✗. #4097 keeps that bridge for matching
// background Bash slots, but suppresses the duplicate notify-card surface.
// ---------------------------------------------------------------------------

#[test]
fn task_notification_xml_background_flips_matching_slot_but_suppresses_card() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_393_001);
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id_for_footer_mode(
            "Bash",
            &json!({
                "command": "gh run watch",
                "description": "Wait until PR 3392 CI settles",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_01Ls2svfdnzcn9uGwA7aHjHW"),
            true,
        ),
    );
    let raw_background = "<task-notification>\n\
        <task-id>b5gr0v9xj</task-id>\n\
        <tool-use-id>toolu_01Ls2svfdnzcn9uGwA7aHjHW</tool-use-id>\n\
        <output-file>/private/tmp/claude-501/sess/tasks/b5gr0v9xj.output</output-file>\n\
        <status>killed</status>\n\
        <summary>Background command \"Wait until PR 3392 CI settles\" killed</summary>\n\
        </task-notification>";

    let bridged = status_events_from_task_notification_xml_for_footer_mode(raw_background, true);
    assert!(
        bridged
            .iter()
            .any(|event| matches!(event, StatusEvent::BackgroundTaskEnd { success: false, .. })),
        "matching kind=background XML must still bridge terminal slot events: {bridged:?}"
    );
    assert!(
        events.task_notification_completion_visible_in_footer_for_mode(
            channel_id,
            raw_background,
            true,
        ),
        "background lifecycle XML should be consumed quietly instead of posting a notify card"
    );
    assert!(
        events.task_notification_completion_visible_in_footer_for_mode(
            channel_id,
            raw_background,
            false,
        ),
        "background lifecycle XML should stay quiet even when footer mode is off"
    );
    // Push the footer-mode-injected bridge output asserted above rather than the
    // flag-reading `bridge_task_notification_xml` wrapper. That wrapper resolves
    // footer mode from `AGENTDESK_SINGLE_MESSAGE_PANEL`, whose documented opt-out
    // (`0`/`false`, #3560) correctly makes the bridge emit nothing so the legacy
    // separate-panel path stays untouched — so reading it here made this
    // footer-mode assertion depend on the ambient environment. Every sibling XML
    // bridge test injects the mode explicitly; this seam was the only one left.
    events.push_status_events(channel_id, bridged);

    let failed = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠼");
    let failed_block = failed
        .block
        .expect("finished background Bash should remain visible");
    assert!(!failed.has_unfinished_entries);
    assert!(
        failed_block.contains("Bash Wait until PR 3392 CI settles ✗"),
        "background XML must flip the matching slot to failure: {failed_block}"
    );
    assert!(!failed_block.contains('⠼'));

    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({
                "subagent_type": "scout",
                "description": "Scout issues #3275 #3276"
            })
            .to_string(),
            Some("toolu_user_facing_subagent"),
        ),
    );
    let raw_subagent = "<task-notification>\n\
        <task-id>a09e45d12a68015a5</task-id>\n\
        <tool-use-id>toolu_user_facing_subagent</tool-use-id>\n\
        <status>completed</status>\n\
        <summary>Agent \"Scout issues #3275 #3276\" completed</summary>\n\
        <result>Done.</result>\n\
        </task-notification>";
    let subagent_events =
        status_events_from_task_notification_xml_for_footer_mode(raw_subagent, true);
    assert!(
        subagent_events
            .iter()
            .any(|e| matches!(e, StatusEvent::SubagentEnd { .. })),
        "user-facing subagent XML must still bridge: {subagent_events:?}"
    );
    events.push_status_events(channel_id, subagent_events);

    let done = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let done_block = done.block.expect("subagent completion should render");
    assert!(
        done_block.contains("Scout issues #3275 #3276") && done_block.contains('✓'),
        "user-facing XML notification must still flip ✓: {done_block}"
    );
}

#[test]
fn task_notification_xml_subagent_flips_footer_slot_to_done() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_393_002);
    // A running Task subagent slot keyed by its launch tool-use id.
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({
                "subagent_type": "scout",
                "description": "Scout issues #3275 #3276",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_018F3HtbweDDNEbi44HKAhhi"),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_result_with_id(
            Some("Task"),
            false,
            Some("toolu_018F3HtbweDDNEbi44HKAhhi"),
        ),
    );
    let running = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let running_block = running.block.expect("running subagent should render");
    assert!(running.has_unfinished_entries);
    assert!(running_block.contains("Subagents"));
    assert!(!running_block.contains('✓'));

    // Real-shape subagent variant: summary prefix `Agent "…" completed`, the
    // SAME hyphenated `<tool-use-id>` as the launch — bridges to `SubagentEnd`.
    let raw = "<task-notification>\n\
        <task-id>a09e45d12a68015a5</task-id>\n\
        <tool-use-id>toolu_018F3HtbweDDNEbi44HKAhhi</tool-use-id>\n\
        <output-file>/private/tmp/claude-501/sess/tasks/a09e45d12a68015a5.output</output-file>\n\
        <status>completed</status>\n\
        <summary>Agent \"Scout issues #3275 #3276\" completed</summary>\n\
        <result>Done.</result>\n\
        </task-notification>";
    let bridged = status_events_from_task_notification_xml_for_footer_mode(raw, true);
    assert!(
        bridged.iter().any(|e| matches!(
            e,
            StatusEvent::SubagentEnd {
                ack_only: false,
                ..
            }
        )),
        "subagent XML must bridge to a finalizing SubagentEnd: {bridged:?}"
    );
    events.push_status_events(channel_id, bridged);

    let done = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠼");
    let done_block = done.block.expect("finished subagent should stay visible");
    assert!(!done.has_unfinished_entries);
    assert!(
        done_block.contains("Scout issues #3275 #3276") && done_block.contains('✓'),
        "matching subagent XML notification must flip ✓: {done_block}"
    );
}

#[test]
fn task_notification_xml_unknown_id_and_duplicate_and_nonterminal_are_safe() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_393_003);
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id_for_footer_mode(
            "Bash",
            &json!({
                "command": "deploy.sh",
                "description": "Deploy runtime",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_known"),
            true,
        ),
    );

    // (a) Unknown tool-use-id: terminal End for a slot we never opened — no-op.
    let unknown = "<task-notification><task-id>x1</task-id>\
        <tool-use-id>toolu_unknown</tool-use-id><status>completed</status>\
        <summary>Background command \"Other\" completed (exit code 0)</summary></task-notification>";
    events.push_status_events(
        channel_id,
        status_events_from_task_notification_xml_for_footer_mode(unknown, true),
    );
    let after_unknown = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let block = after_unknown.block.expect("known slot still renders");
    assert!(
        block.contains("Bash Deploy runtime ⠸") && !block.contains('✓'),
        "unknown-id notification must not flip the known slot: {block}"
    );

    // (b) Non-terminal status: produces NO terminal End event.
    let nonterminal = "<task-notification><task-id>x2</task-id>\
        <tool-use-id>toolu_known</tool-use-id><status>running</status>\
        <summary>Background command \"Deploy runtime\" running</summary></task-notification>";
    let nonterminal_events =
        status_events_from_task_notification_xml_for_footer_mode(nonterminal, true);
    assert!(
        !nonterminal_events
            .iter()
            .any(|e| matches!(e, StatusEvent::BackgroundTaskEnd { .. })),
        "non-terminal status must not bridge a BackgroundTaskEnd: {nonterminal_events:?}"
    );
    events.push_status_events(channel_id, nonterminal_events);
    let still_running = events
        .render_completion_footer(channel_id, &ProviderKind::Claude, "⠸")
        .block
        .expect("slot still renders");
    assert!(
        !still_running.contains('✓'),
        "non-terminal must not flip ✓: {still_running}"
    );

    // (c) Terminal match flips ✓; a DUPLICATE terminal notification must not flip
    // the slot back to running.
    let done_xml = "<task-notification><task-id>x3</task-id>\
        <tool-use-id>toolu_known</tool-use-id><status>completed</status>\
        <summary>Background command \"Deploy runtime\" completed (exit code 0)</summary></task-notification>";
    events.push_status_events(
        channel_id,
        status_events_from_task_notification_xml_for_footer_mode(done_xml, true),
    );
    events.push_status_events(
        channel_id,
        status_events_from_task_notification_xml_for_footer_mode(done_xml, true),
    );
    let done = events
        .render_completion_footer(channel_id, &ProviderKind::Claude, "⠼")
        .block
        .expect("done slot renders");
    assert!(
        done.contains("Bash Deploy runtime ✓") && !done.contains('⠼'),
        "duplicate terminal notification must stay ✓, not flip back: {done}"
    );
}

// #4338 rework — CARD mode counterpart + path exclusivity: the notify card and
// the footer bridge each decode their OWN fresh parse of the same raw payload
// (neither consumes the other's output), so each surface strips exactly one
// layer and running both never compounds.
#[test]
fn task_notification_card_and_footer_bridge_each_decode_once() {
    let raw = "<task-notification><task-id>e4338bb</task-id>\
        <tool-use-id>toolu_4338_card</tool-use-id><status>completed</status>\
        <summary>Agent \"probe &amp;provider &lt;T&gt;\" completed</summary>\
        <result>Touches &amp;provider and &lt;T&gt; refs.</result></task-notification>";

    // Card mode: escaped prose decoded once in the posted card.
    let parsed = super::super::tui_task_card::parse_task_notification(raw);
    let card = super::super::tui_task_card::format_task_notification_card(&parsed, 1);
    assert!(
        card.contains("&provider") && card.contains("<T>"),
        "card must decode the harness-escaped prose: {card}"
    );
    assert!(
        !card.contains("&amp;") && !card.contains("&lt;"),
        "card must not leak entities: {card}"
    );

    // Footer mode on the SAME payload: bridge decodes its own parse, one layer.
    let bridged = status_events_from_task_notification_xml_for_footer_mode(raw, true);
    let end_desc = bridged
        .iter()
        .find_map(|e| match e {
            StatusEvent::SubagentEnd { desc, .. } => desc.clone(),
            _ => None,
        })
        .expect("subagent XML must bridge a SubagentEnd with a desc");
    assert_eq!(end_desc, "probe &provider <T>");

    // Exclusivity: running the bridge does not perturb the card render (both are
    // pure functions of the raw payload) — re-render stays byte-identical.
    let card_again = super::super::tui_task_card::format_task_notification_card(
        &super::super::tui_task_card::parse_task_notification(raw),
        1,
    );
    assert_eq!(
        card, card_again,
        "card and bridge decode independently; no compounding across surfaces"
    );
}

#[test]
fn confirmed_task_notification_card_evicts_only_exact_terminal_footer_slot() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_055_001);
    for (tool_use_id, description) in [
        ("toolu_4055_target", "Target task"),
        ("toolu_4055_decoy", "Decoy task"),
    ] {
        events.push_status_events(
            channel_id,
            status_events_from_tool_use_with_id_for_footer_mode(
                "Bash",
                &json!({
                    "command": "true",
                    "description": description,
                    "run_in_background": true
                })
                .to_string(),
                Some(tool_use_id),
                true,
            ),
        );
        events.push_status_events(
            channel_id,
            status_events_from_task_notification_with_tool_use_id(
                "background",
                "completed",
                &format!("Background command \"{description}\" completed (exit code 0)"),
                Some(tool_use_id),
            ),
        );
    }

    assert!(
        !events.claim_terminal_slot_for_card(channel_id, "background", Some("toolu_4055_wrong"),),
        "a non-matching card identity must not guess a footer slot"
    );
    assert!(
        !events.claim_terminal_slot_for_card(channel_id, "subagent", Some("toolu_4055_target"),),
        "the same tool id in a different terminal-slot kind must not evict"
    );
    let before = events
        .render_completion_footer(channel_id, &ProviderKind::Claude, "⠸")
        .block
        .expect("both terminal footer slots remain after wrong-id claim");
    assert!(before.contains("Target task") && before.contains("Decoy task"));

    assert!(events.claim_terminal_slot_for_card(
        channel_id,
        "background",
        Some("toolu_4055_target"),
    ));
    let after = events
        .render_completion_footer(channel_id, &ProviderKind::Claude, "⠸")
        .block
        .expect("decoy footer slot remains");
    assert!(
        !after.contains("Target task"),
        "exact target must be evicted: {after}"
    );
    assert!(
        after.contains("Decoy task"),
        "wrong slot must be preserved: {after}"
    );
}

#[test]
fn success_subagent_completion_takes_card_path_symmetric_with_failure() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_654_002);
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({
                "subagent_type": "scout",
                "description": "Scout issue #3654",
                "run_in_background": true
            })
            .to_string(),
            Some("toolu_subagent_match"),
        ),
    );
    events.push_status_events(
        channel_id,
        status_events_from_tool_result_with_id(Some("Task"), false, Some("toolu_subagent_match")),
    );

    let completed = "<task-notification><task-id>sub1</task-id>\
        <tool-use-id>toolu_subagent_match</tool-use-id><status>completed</status>\
        <summary>Agent \"Scout issue #3654\" completed</summary></task-notification>";
    assert!(
        !events
            .task_notification_completion_visible_in_footer_for_mode(channel_id, completed, true,),
        "successful subagent completion takes the card path (CardRequired), symmetric with failures"
    );

    let idless = "<task-notification><task-id>sub2</task-id><status>completed</status>\
        <summary>Agent \"Scout issue #3654\" completed</summary></task-notification>";
    assert!(
        !events.task_notification_completion_visible_in_footer_for_mode(channel_id, idless, true),
        "id-less subagent completion cannot safely map to a footer slot"
    );
}

// #4396 point 2: an id-less terminal subagent `<task-notification>` (async
// completions frequently omit `<tool-use-id>`) closes the UNIQUELY matching
// slot — paired here by the launch ack's agentId — and must NOT touch the
// newest unfinished slot (the pre-#3393 "last unfinished" guess). Reverting the
// bridge filter to drop all id-less terminal ends leaves the async slot
// unfinished (first assert); reverting the panel's unique-match gate to the
// last-unfinished guess closes the decoy (second assert).
#[test]
fn task_notification_xml_idless_terminal_closes_unique_agent_id_slot() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_396_001);
    let agent_id = "a4396idless01";

    // Async background slot in its post-launch-ack shape: launch tool-use id +
    // toolUseResult.agentId + background promotion (#3920).
    events.push_status_event(
        channel_id,
        StatusEvent::SubagentStart {
            subagent_type: Some("agent".to_string()),
            desc: Some("Async 4396 worker".to_string()),
            agent_id: Some(agent_id.to_string()),
            tool_use_id: Some("toolu_4396_async".to_string()),
            background: true,
        },
    );
    // Decoy: the NEWEST unfinished foreground slot — a last-unfinished fallback
    // would (wrongly) land here.
    events.push_status_events(
        channel_id,
        status_events_from_tool_use_with_id(
            "Task",
            &json!({"subagent_type": "scout", "description": "Decoy newest slot"}).to_string(),
            Some("toolu_4396_decoy"),
        ),
    );

    // Real async completion shape: terminal, `<task-id>` only, NO
    // `<tool-use-id>`; the XML caption differs from every launch desc so ONLY
    // the agent_id can pair it.
    let raw = format!(
        "<task-notification>\n\
        <task-id>{agent_id}</task-id>\n\
        <status>completed</status>\n\
        <summary>Agent \"Different 4396 terminal caption\" completed</summary>\n\
        <result>Done.</result>\n\
        </task-notification>"
    );
    let bridged = status_events_from_task_notification_xml_for_footer_mode(&raw, true);
    assert!(
        bridged.iter().any(|e| matches!(
            e,
            StatusEvent::SubagentEnd {
                tool_use_id: None,
                agent_id: Some(id),
                ack_only: false,
                ..
            } if id.as_str() == agent_id
        )),
        "keyed id-less terminal end must pass the bridge filter: {bridged:?}"
    );
    events.push_status_events(channel_id, bridged);

    let entry = events
        .status_by_channel
        .get(&channel_id)
        .expect("status panel state");
    let guard = entry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let async_slot = guard
        .subagents
        .iter()
        .find(|slot| slot.tool_use_id.as_deref() == Some("toolu_4396_async"))
        .unwrap_or_else(|| panic!("async slot missing: {:?}", guard.subagents));
    assert_eq!(
        async_slot.finished,
        Some(true),
        "the unique agent_id match must close the async slot"
    );
    let decoy = guard
        .subagents
        .iter()
        .find(|slot| slot.tool_use_id.as_deref() == Some("toolu_4396_decoy"))
        .unwrap_or_else(|| panic!("decoy slot missing: {:?}", guard.subagents));
    assert_eq!(
        decoy.finished, None,
        "the newest unfinished slot must never be guessed closed"
    );
}

// #4396 point 2 safety guard: an id-less terminal end whose only key (desc)
// matches MULTIPLE unfinished slots is dropped at the panel — ambiguity must
// never finalize (or #3391-evict) either candidate. Weakening
// `unique_unfinished_subagent`'s ambiguity bail (returning the first match)
// closes one of the duplicates and fails this test.
#[test]
fn task_notification_xml_idless_terminal_ambiguous_desc_is_dropped() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_396_002);
    for tool_use_id in ["toolu_4396_dup_a", "toolu_4396_dup_b"] {
        events.push_status_event(
            channel_id,
            StatusEvent::SubagentStart {
                subagent_type: Some("agent".to_string()),
                desc: Some("Duplicate 4396 desc".to_string()),
                agent_id: None,
                tool_use_id: Some(tool_use_id.to_string()),
                background: true,
            },
        );
    }
    // Terminal, no `<task-id>`, no `<tool-use-id>`: desc is the only key and it
    // is ambiguous across both slots.
    let raw = "<task-notification>\n\
        <status>completed</status>\n\
        <summary>Agent \"Duplicate 4396 desc\" completed</summary>\n\
        </task-notification>";
    let bridged = status_events_from_task_notification_xml_for_footer_mode(raw, true);
    assert!(
        bridged.iter().any(|e| matches!(
            e,
            StatusEvent::SubagentEnd {
                tool_use_id: None,
                desc: Some(_),
                ..
            }
        )),
        "desc-keyed id-less terminal end must pass the bridge filter: {bridged:?}"
    );
    events.push_status_events(channel_id, bridged);

    let entry = events
        .status_by_channel
        .get(&channel_id)
        .expect("status panel state");
    let guard = entry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert_eq!(guard.subagents.len(), 2, "no slot may be evicted");
    for slot in guard.subagents.iter() {
        assert_eq!(
            slot.finished, None,
            "an ambiguous desc match must not close any slot: {:?}",
            guard.subagents
        );
    }
}

// #4396 r3 (codex review repro): the r2 finished-slot conflict guard only holds
// while the finished slot is still IN the state. Here A is TTL-forced ✗ by the
// render-tick sweep, the completion footer reports it and the #3391 eviction
// REMOVES it from the state, a same-desc B respawns live, and A's real
// completion finally arrives (id-less, desc-keyed). Without the tombstone the
// evicted A is invisible and B becomes the unique live match → wrong-kill. The
// tombstone ring must drop the end and leave B running. Removing the
// `contains_fresh` check in
// `unique_live_owner` (or the eviction-path `push_slot_keys`) closes B and
// fails this test.
#[test]
fn idless_end_after_finished_slot_eviction_never_closes_the_live_respawn() {
    let _clock = test_clock::Guard::new();
    use super::completion_footer::{SlotKey, TerminalSlotId};
    use super::task_panel::STUCK_BACKGROUND_TASK_TTL;

    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_396_009);
    // Instance A: background, then TTL-forced ✗ by the periodic render tick.
    events.push_status_event(
        channel_id,
        StatusEvent::SubagentStart {
            subagent_type: Some("agent".to_string()),
            desc: Some("research foo".to_string()),
            agent_id: None,
            tool_use_id: Some("toolu_4396_r3_a".to_string()),
            background: true,
        },
    );
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let mut guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.subagents[0].started_at = test_clock::aged_stamp(
            &mut guard,
            STUCK_BACKGROUND_TASK_TTL + std::time::Duration::from_secs(60),
        );
    }
    let _ = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);

    // Evicting terminal A's reported candidate removes it from state (#3391).
    events.evict_delivered_terminal_footer_tasks(
        channel_id,
        &[TerminalSlotId::Subagent(SlotKey::ToolUseId(
            "toolu_4396_r3_a".to_string(),
        ))],
    );
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(
            guard.subagents.is_empty(),
            "precondition: evicted A must have left the state: {:?}",
            guard.subagents
        );
    }

    // Instance B: same-desc live respawn.
    events.push_status_event(
        channel_id,
        StatusEvent::SubagentStart {
            subagent_type: Some("agent".to_string()),
            desc: Some("research foo".to_string()),
            agent_id: None,
            tool_use_id: Some("toolu_4396_r3_b".to_string()),
            background: true,
        },
    );

    // A's real completion, late: id-less, desc is the only key.
    let raw = "<task-notification>\n\
        <status>completed</status>\n\
        <summary>Agent \"research foo\" completed</summary>\n\
        </task-notification>";
    events.push_status_events(
        channel_id,
        status_events_from_task_notification_xml_for_footer_mode(raw, true),
    );

    let entry = events
        .status_by_channel
        .get(&channel_id)
        .expect("status panel state");
    let guard = entry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let slot_b = guard
        .subagents
        .iter()
        .find(|slot| slot.tool_use_id.as_deref() == Some("toolu_4396_r3_b"))
        .expect("live respawn B");
    assert_eq!(
        slot_b.finished, None,
        "the live same-desc respawn must NOT be closed by evicted A's late completion"
    );
}

// #4407 codex repro: a late workflow-A completion XML must not close the only
// live workflow-B slot just because the completion reached the bridge without
// a usable id. Main closes wf-b here; the fixed path preserves wf-a's task-id
// and appends a separate finished wf-a slot.
#[test]
fn issue_4407_workflow_xml_completion_with_mismatched_task_id_never_closes_live_workflow() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_407_001);

    events.push_status_event(
        channel_id,
        StatusEvent::WorkflowStart {
            task_id: Some("wf-b".to_string()),
            name: Some("workflow B".to_string()),
        },
    );

    let raw = "<task-notification><task-id>wf-a</task-id><status>completed</status>\
        <summary>Dynamic workflow \"workflow A\" completed</summary></task-notification>";
    events.push_status_events(
        channel_id,
        status_events_from_task_notification_xml_for_footer_mode(raw, true),
    );

    let entry = events
        .status_by_channel
        .get(&channel_id)
        .expect("status panel state");
    let guard = entry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let wf_b = guard
        .workflows
        .iter()
        .find(|slot| slot.task_id.as_deref() == Some("wf-b"))
        .unwrap_or_else(|| panic!("live wf-b slot missing: {:?}", guard.workflows));
    assert_eq!(
        wf_b.finished, None,
        "late wf-a completion XML must not close live wf-b: {:?}",
        guard.workflows
    );
    assert!(
        guard
            .workflows
            .iter()
            .any(|slot| slot.task_id.as_deref() == Some("wf-a") && slot.finished == Some(true)),
        "late wf-a completion must render as its own finished slot: {:?}",
        guard.workflows
    );
}

#[test]
fn issue_4407_idless_workflow_end_for_unique_id_bearing_slot_drops_without_status_transition() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_407_006);
    events.push_status_event(
        channel_id,
        StatusEvent::WorkflowStart {
            task_id: Some("wf-live".to_string()),
            name: Some("live workflow".to_string()),
        },
    );

    events.push_status_event(
        channel_id,
        StatusEvent::WorkflowEnd {
            task_id: None,
            success: true,
            summary: Some("legacy completion".to_string()),
        },
    );

    let entry = events
        .status_by_channel
        .get(&channel_id)
        .expect("status panel state");
    let guard = entry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert_eq!(
        guard.workflows.len(),
        1,
        "drop must not add a ghost workflow"
    );
    assert_eq!(guard.workflows[0].task_id.as_deref(), Some("wf-live"));
    assert_eq!(
        guard.workflows[0].finished, None,
        "id-less end must not close the only id-bearing workflow"
    );
    assert!(
        matches!(guard.status, DerivedStatus::WorkflowRunning { .. }),
        "drop must not transition WorkflowRunning back to Running: {:?}",
        guard.status
    );
}

#[test]
fn workflow_completion_card_never_suppressed_because_footer_lacks_workflow_section() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_654_003);

    let completed = "<task-notification><task-id>wf-visible</task-id><status>completed</status>\
        <summary>Dynamic workflow \"probe\" completed</summary></task-notification>";
    assert!(
        !events
            .task_notification_completion_visible_in_footer_for_mode(channel_id, completed, true,),
        "completion footers do not render Workflow sections, so workflow completion cards must stay"
    );
    assert!(
        !events
            .task_notification_completion_visible_in_footer_for_mode(channel_id, completed, false,),
        "footer-off/legacy mode must keep workflow completion cards"
    );

    let running = "<task-notification><task-id>wf-running</task-id><status>running</status>\
        <summary>Dynamic workflow \"probe\" running</summary></task-notification>";
    assert!(
        !events.task_notification_completion_visible_in_footer_for_mode(channel_id, running, true),
        "non-terminal workflow notifications are not duplicate completion cards"
    );

    let failed = "<task-notification><task-id>wf-failed</task-id><status>failed</status>\
        <summary>Dynamic workflow \"probe\" failed</summary></task-notification>";
    assert!(
        !events.task_notification_completion_visible_in_footer_for_mode(channel_id, failed, true),
        "failed workflow notifications keep their card for details"
    );
}

// #3394: fence-safe truncation regression coverage.

fn fence_count(text: &str) -> usize {
    text.matches("```").count()
}

#[test]
fn worktree_warning_preserves_literal_fence_path_and_suffix_5325() {
    use crate::services::discord::inflight::InflightTurnState;
    use crate::services::git::GitCommand;

    if GitCommand::new().arg("--version").run_output().is_err() {
        return;
    }
    let temp = tempfile::tempdir().expect("literal-fence worktree root");
    let workspace = temp.path().join("```").join("repo");
    std::fs::create_dir_all(&workspace).expect("literal-fence worktree");
    GitCommand::new()
        .repo(&workspace)
        .arg("init")
        .run_output()
        .expect("git init");
    std::fs::write(workspace.join("untracked.txt"), "dirty\n").expect("dirty fixture");
    let mut state = InflightTurnState::new(
        ProviderKind::Claude,
        42,
        None,
        1,
        2,
        3,
        "test".into(),
        None,
        None,
        None,
        None,
        0,
    );
    state.worktree_path = Some(workspace.display().to_string());

    let warning =
        crate::services::discord::turn_end_wip_warning::turn_end_wip_warning_text(Some(&state))
            .expect("dirty worktree warning");
    let escaped_path = workspace.display().to_string().replace('`', "\\`");
    assert!(warning.contains(&format!("작업공간: `{escaped_path}`")));
    assert!(warning.contains("파일 수:"));
    assert!(warning.contains("커밋하거나 명시적으로 폐기하세요"));
    assert!(
        super::super::formatting::discord_message_units(&warning)
            < crate::domain::message_split::DISCORD_MSG_LIMIT
    );

    let merged = crate::services::discord::turn_end_wip_warning::merge_bounded_turn_end_wip_warning(
        "x".repeat(2_000),
        &warning,
    );
    assert!(
        merged.ends_with(&warning),
        "warning suffix was altered: {merged}"
    );
}

/// #3394 (3): the in-turn LIVE panel routes through the protected truncation
/// path. With bloated Tasks/Subagents PLUS a fenced Recent live block (the
/// reported screenshot shape), the rendered panel stays under the limit and never
/// exposes a dangling fence (the ``` count is always even, balanced or dropped).
#[test]
fn live_status_panel_never_leaks_dangling_fence_when_bloated() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3394);

    for idx in 0..STATUS_PANEL_SUBAGENT_LIMIT {
        events.push_status_events(
            channel_id,
            status_events_from_tool_use(
                "Task",
                &json!({
                    "subagent_type": "explorer",
                    "description": format!("subagent {idx} {}", "d".repeat(180))
                })
                .to_string(),
            ),
        );
    }
    // Fenced Recent live block (mirrors recent_events.rs ```text fence).
    for idx in 0..6 {
        events.push_event(
            channel_id,
            RecentPlaceholderEvent::tool_use("Bash", &format!(r#"{{"command":"echo {idx}"}}"#))
                .unwrap(),
        );
    }

    let rendered = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);

    assert!(rendered.chars().count() <= STATUS_PANEL_MAX_CHARS);
    assert_eq!(
        fence_count(&rendered) % 2,
        0,
        "live panel leaked an unterminated fence: {rendered}"
    );
}

// ---------------------------------------------------------------------------
// #3402: transcript-driven footer-panel slot rehydration after a restart.
// ---------------------------------------------------------------------------

/// A Claude `assistant` tool_use record launching a (foreground) subagent.
fn transcript_subagent_start(tool_use_id: &str, desc: &str) -> String {
    json!({
        "type": "assistant",
        "message": {
            "content": [{
                "type": "tool_use",
                "id": tool_use_id,
                "name": "Task",
                "input": { "subagent_type": "explorer", "description": desc }
            }]
        }
    })
    .to_string()
}

/// A Claude `assistant` tool_use record launching a background Bash task.
fn transcript_background_bash_start(tool_use_id: &str, desc: &str) -> String {
    json!({
        "type": "assistant",
        "message": {
            "content": [{
                "type": "tool_use",
                "id": tool_use_id,
                "name": "Bash",
                "input": { "command": "sleep 600", "description": desc, "run_in_background": true }
            }]
        }
    })
    .to_string()
}

/// A `<task-notification>` `user` record (the #3393 XML path) marking a subagent
/// completed, keyed by its launching tool-use-id.
fn transcript_subagent_completion(tool_use_id: &str) -> String {
    let xml = format!(
        "<task-notification><tool-use-id>{tool_use_id}</tool-use-id>\
         <status>completed</status><summary>Agent \"explorer\" completed</summary>\
         </task-notification>"
    );
    json!({
        "type": "user",
        "message": { "role": "user", "content": [{ "type": "text", "text": xml }] }
    })
    .to_string()
}

/// A compaction boundary record (`isCompactSummary: true`).
fn transcript_compact_boundary() -> String {
    json!({
        "type": "user",
        "isCompactSummary": true,
        "message": { "role": "user", "content": "This session is being continued from a previous conversation" }
    })
    .to_string()
}

fn write_transcript(lines: &[String]) -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut body = lines.join("\n");
    body.push('\n');
    std::fs::write(file.path(), body).unwrap();
    file
}

/// #3436: a watcher reconnect (`record_tmux_watcher_reconnect`) purges the
/// channel footer via `clear_channel`, so background task / subagent slots whose
/// terminal events died with the prior generation do not linger as zombie
/// spinners. Both unfinished-background slot kinds must be dropped.
#[test]
fn clear_channel_purges_unfinished_background_zombie_slots_3436() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_436_001);
    push_background_bash_task(&events, channel_id, "tailing logs", "toolu_bg_zombie");
    events.push_status_event(
        channel_id,
        StatusEvent::SubagentStart {
            subagent_type: Some("reviewer".to_string()),
            desc: Some("never finishes".to_string()),
            agent_id: None,
            tool_use_id: Some("toolu_sub_zombie".to_string()),
            background: true,
        },
    );
    let before = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    assert!(
        before
            .block
            .is_some_and(|block| block.contains("tailing logs")),
        "unfinished background task should render as live before the reconnect"
    );

    // The prior generation owning these slots is dead; reconnect purges them.
    events.clear_channel(channel_id);

    assert!(
        events
            .render_completion_footer(channel_id, &ProviderKind::Claude, "⠸")
            .block
            .is_none(),
        "post-reconnect footer must drop the dead generation's zombie slots"
    );
}

#[test]
fn rehydration_restores_only_unmatched_starts_after_restart() {
    // Slots present in the live process, then a restart wipes them.
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_402_001);
    push_background_bash_task(&events, channel_id, "running bg", "toolu_bg_run");
    // Simulate the restart by resetting (clearing) the channel registry.
    events.clear_channel(channel_id);
    assert!(
        events
            .render_completion_footer(channel_id, &ProviderKind::Claude, "⠸")
            .block
            .is_none(),
        "post-restart footer should start empty"
    );

    // Fixture transcript: one completed subagent (matched pair), one still-running
    // subagent (unmatched), and one still-running background Bash (unmatched).
    let transcript = write_transcript(&[
        transcript_subagent_start("toolu_done", "finished work"),
        transcript_subagent_completion("toolu_done"),
        transcript_subagent_start("toolu_live", "still exploring"),
        transcript_background_bash_start("toolu_bg_live", "tailing logs"),
    ]);

    let outcome = events.rehydrate_slots_from_transcript_tail_for_footer_mode(
        channel_id,
        transcript.path(),
        true,
    );
    assert_eq!(outcome.subagents, 1, "only the unmatched subagent restored");
    assert_eq!(outcome.background_tasks, 1, "the bg task restored");

    let render = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let block = render
        .block
        .expect("rehydrated slots should render a footer");
    assert!(
        block.contains("still exploring"),
        "unmatched subagent present: {block}"
    );
    assert!(
        block.contains("tailing logs"),
        "unmatched bg task present: {block}"
    );
    assert!(
        !block.contains("finished work"),
        "completed pair absent: {block}"
    );
    assert!(render.has_unfinished_entries);
}

#[test]
fn rehydration_end_after_rehydrate_flips_check_and_evicts() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_402_002);
    let transcript = write_transcript(&[
        transcript_subagent_start("toolu_sa", "long subagent"),
        transcript_background_bash_start("toolu_bg", "bg worker"),
    ]);
    events.rehydrate_slots_from_transcript_tail_for_footer_mode(
        channel_id,
        transcript.path(),
        true,
    );

    // The #3393 bridge delivers terminal Ends for the rehydrated ids.
    events.push_status_events(
        channel_id,
        status_events_from_task_notification_with_tool_use_id(
            "subagent",
            "completed",
            "Agent done",
            Some("toolu_sa"),
        ),
    );
    complete_background_bash_task(&events, channel_id, "toolu_bg");

    let delivered = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    let block = delivered.block.expect("terminal slots should render");
    assert!(block.contains("✓"), "rehydrated slots flipped ✓: {block}");
    assert!(
        delivered
            .delivered_terminal_ids
            .contains(&subagent_id("toolu_sa")),
        "subagent terminal id delivered: {:?}",
        delivered.delivered_terminal_ids
    );
    assert!(
        delivered
            .delivered_terminal_ids
            .contains(&bg_task_id("toolu_bg")),
        "bg task terminal id delivered: {:?}",
        delivered.delivered_terminal_ids
    );

    // #3391 eviction works on rehydrated slots: after report-and-ack, they drop.
    events.evict_delivered_terminal_footer_tasks(channel_id, &delivered.delivered_terminal_ids);
    let after = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠼");
    assert!(
        after.block.is_none(),
        "both terminal slots evicted: {after:?}"
    );
}

#[test]
fn rehydration_is_idempotent() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_402_003);
    let transcript = write_transcript(&[
        transcript_subagent_start("toolu_sa", "one subagent"),
        transcript_background_bash_start("toolu_bg", "one bg"),
    ]);

    let first = events.rehydrate_slots_from_transcript_tail_for_footer_mode(
        channel_id,
        transcript.path(),
        true,
    );
    assert_eq!((first.subagents, first.background_tasks), (1, 1));
    // Re-running adds nothing (live slots already track both ids).
    let second = events.rehydrate_slots_from_transcript_tail_for_footer_mode(
        channel_id,
        transcript.path(),
        true,
    );
    assert_eq!(
        (second.subagents, second.background_tasks),
        (0, 0),
        "no duplicate restore"
    );

    let block = events
        .render_completion_footer(channel_id, &ProviderKind::Claude, "⠸")
        .block
        .expect("slots should render");
    assert_eq!(
        block.matches("one subagent").count(),
        1,
        "single subagent slot: {block}"
    );
    assert_eq!(
        block.matches("one bg").count(),
        1,
        "single bg slot: {block}"
    );
}

#[test]
fn rehydration_bound_skips_records_before_compact_boundary() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_402_004);
    // The pre-compaction subagent must NOT be scanned; only the post-boundary one.
    let transcript = write_transcript(&[
        transcript_subagent_start("toolu_pre", "before compaction"),
        transcript_compact_boundary(),
        transcript_subagent_start("toolu_post", "after compaction"),
    ]);

    let outcome = events.rehydrate_slots_from_transcript_tail_for_footer_mode(
        channel_id,
        transcript.path(),
        true,
    );
    assert_eq!(
        outcome.subagents, 1,
        "only the post-boundary subagent restored"
    );

    let block = events
        .render_completion_footer(channel_id, &ProviderKind::Claude, "⠸")
        .block
        .expect("post-boundary slot should render");
    assert!(
        block.contains("after compaction"),
        "post-boundary present: {block}"
    );
    assert!(
        !block.contains("before compaction"),
        "pre-boundary skipped: {block}"
    );
}

// Live Tasks/Subagents sections hide completed slots. The separate tool
// activity list can still show those tools' completion history.

// Representative "several completed" backlog size for the hide-completed tests.
// (Formerly aliased the removed #3404 `LIVE_PANEL_TERMINAL_RENDER_CAP`; the live
// panel no longer caps terminal rows, so this is now just an arbitrary count.)
const COMPLETED_SAMPLE: usize = 3;

// Completed Tasks cannot crowd out running slots. Keep the section header and
// every running title while excluding completed titles from that section.
#[test]
fn live_panel_hides_completed_tasks_keeping_running_and_header() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_404_001);
    let completed = COMPLETED_SAMPLE + 4;
    for i in 0..completed {
        let id = format!("toolu_3404_done_{i:02}");
        push_background_bash_task(&events, channel_id, &format!("Completed job {i:02}"), &id);
        complete_background_bash_task(&events, channel_id, &id);
    }
    push_background_bash_task(&events, channel_id, "Still running", "toolu_3404_run");

    let panel = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    assert!(!panel.contains("completed)"), "{panel}");
    assert!(panel.contains("Tasks"), "Tasks header survives: {panel}");
    assert!(panel.contains("Still running"), "{panel}");
    assert!(
        panel
            .lines()
            .filter(|line| !line.is_empty())
            .all(|line| line.starts_with("-# ")),
        "separate live-panel output must keep every Tasks line in subtext: {panel}"
    );
    let tasks = panel
        .split("\n\n")
        .find(|section| section.contains("Tasks"))
        .unwrap_or("");
    assert!(!tasks.contains("Completed job"), "{panel}");
}

// #4367 (supersedes #3404 for the Subagents section, mirroring #4093 for Tasks):
// during a long turn the LIVE panel used to accumulate completed Subagents —
// #3404 capped the display at a few completions plus a `… (+N completed)`
// summary. #4367 goes further: completed subagent slots are hidden from the live
// panel entirely so they can never mask or crowd out in-progress work, while the
// running entry and the section header stay. (The completion footer still renders
// the ✓ result summary.)
#[test]
fn live_panel_hides_completed_subagents_keeping_running_and_header() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_404_002);
    for i in 0..(COMPLETED_SAMPLE + 5) {
        let id = format!("toolu_3404_sub_{i:02}");
        events.push_status_event(
            channel_id,
            StatusEvent::SubagentStart {
                subagent_type: Some("reviewer".to_string()),
                desc: Some(format!("Audit chunk {i:02}")),
                agent_id: None,
                tool_use_id: Some(id.clone()),
                background: false,
            },
        );
        events.push_status_event(
            channel_id,
            StatusEvent::SubagentEnd {
                success: true,
                agent_id: None,
                desc: None,
                tool_use_id: Some(id),
                summary: None,
                ack_only: false,
            },
        );
    }
    events.push_status_event(
        channel_id,
        StatusEvent::SubagentStart {
            subagent_type: Some("reviewer".to_string()),
            desc: Some("Live inspection".to_string()),
            agent_id: None,
            tool_use_id: Some("toolu_3404_sub_live".to_string()),
            background: false,
        },
    );

    let panel = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    assert!(
        panel.contains("Subagents"),
        "Subagents header survives: {panel}"
    );
    assert!(
        panel.contains("Live inspection"),
        "the running subagent stays visible: {panel}"
    );
    assert!(
        panel
            .lines()
            .filter(|line| !line.is_empty())
            .all(|line| line.starts_with("-# ")),
        "separate live-panel output must keep every Subagents line in subtext: {panel}"
    );
    assert_eq!(
        panel.matches('✓').count(),
        0,
        "live panel must hide all completed subagents: {panel}"
    );
    assert!(
        !panel.contains("completed)"),
        "no compaction summary when completed subagents are hidden: {panel}"
    );
    assert!(
        !panel.contains("Audit chunk"),
        "no completed subagent line renders in the live panel: {panel}"
    );
}

// #3404 SAFETY (still holds after #4093 + #4367): the live path must NEVER mutate
// slot state — hiding a completed slot from the live RENDER must leave it in state
// so the Ok-gated completion-footer eviction (#3391) stays authoritative. After
// a live render that hides every completed slot, the completion renderer still
// sees and reports each as a candidate; final-wire visibility is tracked by #5348.
#[test]
fn live_panel_render_preserves_state_for_footer_eviction() {
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_404_003);
    let completed = COMPLETED_SAMPLE + 3;
    let mut ids = Vec::new();
    for i in 0..completed {
        let id = format!("toolu_3404_state_{i:02}");
        push_background_bash_task(&events, channel_id, &format!("Job {i:02}"), &id);
        complete_background_bash_task(&events, channel_id, &id);
        ids.push(id);
    }

    // The live render hides the completed slots but must not touch state.
    let _ = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);

    // The completion footer still reports EVERY completed slot as a render-local
    // candidate — none were silently evicted by the live render.
    let footer = events.render_completion_footer(channel_id, &ProviderKind::Claude, "⠸");
    assert_eq!(
        footer.delivered_terminal_ids.len(),
        completed,
        "live render must not remove slots from state: {:?}",
        footer.delivered_terminal_ids
    );
}

// ===========================================================================
// #3477 / #3473 — live panel terminal block reorder/blank/multiline + TTL.
// ===========================================================================

// #3477 item 1: multi-line tool output stays readable in the Recent/terminal
// block (multiple lines preserved) instead of collapsing to one run-on line.
#[test]
fn recent_block_preserves_multiline_tool_output() {
    let multiline =
        "error[E0308]: mismatched types\n  expected `u64`, found `i64`\n  at src/main.rs:10";
    let event = RecentPlaceholderEvent::tool_error(multiline).expect("event");
    let rendered = event.render_line();
    let line_count = rendered.lines().count();
    assert!(
        line_count >= 2,
        "multi-line output must keep multiple lines, got {line_count}: {rendered:?}"
    );
    assert!(
        rendered.contains("E0308"),
        "first line preserved: {rendered:?}"
    );
    assert!(
        rendered.contains("expected"),
        "continuation line preserved: {rendered:?}"
    );
}

// #3477 item 1: the task-card summary preserves newlines (Discord renders
// multi-line bold), while still neutralizing the ``` fence hazard.
#[test]
fn task_card_summary_preserves_newlines() {
    let card = super::super::tui_task_card::format_task_notification_card(
        &super::super::tui_task_card::TaskNotification {
            status: Some("completed".to_string()),
            summary: Some("line one\nline two\n```danger```".to_string()),
            ..Default::default()
        },
        1,
    );
    assert!(
        card.contains("line one\nline two"),
        "newlines preserved: {card}"
    );
    assert!(
        !card.contains("```danger```"),
        "fence hazard escaped: {card}"
    );
}

// #3473: the turn-boundary reconciliation (the production call site) drops the
// stuck slot — it is no longer retained as an unfinished-background residual —
// while a fresh background slot survives as a residual.
#[test]
fn stuck_background_task_slot_dropped_on_turn_boundary_reconciliation() {
    let _clock = test_clock::Guard::new();
    use super::task_panel::STUCK_BACKGROUND_TASK_TTL;

    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(3_473_002);
    events.push_status_event(
        channel_id,
        StatusEvent::BackgroundTaskStart {
            name: "Bash".to_string(),
            summary: "stuck job".to_string(),
            tool_use_id: "stuck-2".to_string(),
        },
    );
    events.push_status_event(
        channel_id,
        StatusEvent::BackgroundTaskStart {
            name: "Bash".to_string(),
            summary: "fresh job".to_string(),
            tool_use_id: "fresh-2".to_string(),
        },
    );
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let mut guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let stale_at = test_clock::aged_stamp(
            &mut guard,
            STUCK_BACKGROUND_TASK_TTL + std::time::Duration::from_secs(60),
        );
        guard
            .tasks
            .iter_mut()
            .find(|slot| slot.tool_use_id.as_deref() == Some("stuck-2"))
            .expect("stuck slot")
            .created_at = stale_at;
    }

    // Turn boundary: the production reconciliation site.
    events.clear_channel_preserving_footer_residuals(channel_id);

    let entry = events
        .status_by_channel
        .get(&channel_id)
        .expect("residual state survives because the fresh slot is preserved");
    let guard = entry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(
        guard
            .tasks
            .iter()
            .all(|slot| slot.tool_use_id.as_deref() != Some("stuck-2")),
        "stuck slot must be dropped at the turn boundary: {:?}",
        guard.tasks
    );
    assert!(
        guard
            .tasks
            .iter()
            .any(|slot| slot.tool_use_id.as_deref() == Some("fresh-2")),
        "fresh background slot must survive as a residual: {:?}",
        guard.tasks
    );
}

// #4177: a background subagent slot stuck past the TTL is force-aborted to a
// terminal failed state, then the reset retain filter drops it before footer
// delivery.
#[test]
fn stuck_background_subagent_slot_force_aborted_and_evicted() {
    let _clock = test_clock::Guard::new();
    use super::status_panel::force_abort_stuck_subagent_slots;
    use super::task_panel::STUCK_BACKGROUND_TASK_TTL;

    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_177_001);
    events.push_status_event(
        channel_id,
        StatusEvent::SubagentStart {
            subagent_type: Some("bgworker".to_string()),
            desc: Some("stuck subagent".to_string()),
            agent_id: None,
            tool_use_id: Some("toolu_stuck_subagent".to_string()),
            background: true,
        },
    );

    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let mut guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let stale_at = test_clock::aged_stamp(
            &mut guard,
            STUCK_BACKGROUND_TASK_TTL + std::time::Duration::from_secs(60),
        );
        let now = panel_now();
        let slot = guard
            .subagents
            .iter_mut()
            .find(|slot| slot.tool_use_id.as_deref() == Some("toolu_stuck_subagent"))
            .expect("stuck subagent slot");
        slot.started_at = stale_at;

        let swept = force_abort_stuck_subagent_slots(&mut guard.subagents, now);
        assert_eq!(swept, 1, "only the stale subagent is swept");
        assert_eq!(
            guard
                .subagents
                .iter()
                .find(|slot| slot.tool_use_id.as_deref() == Some("toolu_stuck_subagent"))
                .and_then(|slot| slot.finished),
            Some(false)
        );

        let has_residuals = guard.reset_turn_content_preserving_unfinished_footer_residuals();
        assert!(
            !has_residuals,
            "terminal stuck subagent must not count as a residual"
        );
        assert!(
            guard.subagents.is_empty(),
            "swept terminal subagent must be dropped by the reset retain filter: {:?}",
            guard.subagents
        );
    }
}

// #4396 point 2: the #4177 stuck-subagent TTL sweep must also run on the
// periodic panel render tick — a long single turn never crosses a turn-boundary
// reset, so without this the stuck slot survives for hours. Removing the sweep
// call from `render_status_panel_with_heartbeat` leaves the stale slot
// unfinished and fails this test; the fresh slot proves the sweep stays scoped.
#[test]
fn stuck_background_subagent_swept_on_periodic_panel_render_tick() {
    let _clock = test_clock::Guard::new();
    use super::task_panel::STUCK_BACKGROUND_TASK_TTL;

    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_396_004);
    for (desc, tool_use_id) in [
        ("stuck subagent", "toolu_4396_tick_stuck"),
        ("fresh subagent", "toolu_4396_tick_fresh"),
    ] {
        events.push_status_event(
            channel_id,
            StatusEvent::SubagentStart {
                subagent_type: Some("bgworker".to_string()),
                desc: Some(desc.to_string()),
                agent_id: None,
                tool_use_id: Some(tool_use_id.to_string()),
                background: true,
            },
        );
    }
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let mut guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .subagents
            .iter_mut()
            .find(|slot| slot.tool_use_id.as_deref() == Some("toolu_4396_tick_stuck"))
            .expect("stuck subagent slot")
            .started_at = test_clock::aged_stamp(
            &mut guard,
            STUCK_BACKGROUND_TASK_TTL + std::time::Duration::from_secs(60),
        );
    }

    // The periodic panel edit tick (NOT a turn boundary).
    let _ = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);

    let entry = events
        .status_by_channel
        .get(&channel_id)
        .expect("status panel state");
    let guard = entry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let stuck = guard
        .subagents
        .iter()
        .find(|slot| slot.tool_use_id.as_deref() == Some("toolu_4396_tick_stuck"))
        .expect("stuck subagent slot");
    assert_eq!(
        stuck.finished,
        Some(false),
        "the render tick must force-abort the TTL-expired stuck slot"
    );
    let fresh = guard
        .subagents
        .iter()
        .find(|slot| slot.tool_use_id.as_deref() == Some("toolu_4396_tick_fresh"))
        .expect("fresh subagent slot");
    assert_eq!(
        fresh.finished, None,
        "an in-TTL background slot must survive the render-tick sweep"
    );
}

// #4396 point 2 liveness guard: observed slot activity refreshes the TTL clock,
// so a background subagent that is demonstrably ALIVE (its activity/heartbeat
// notifications keep arriving) is never force-aborted by the render-tick sweep
// mid-run. Removing either refresh (`SubagentActivity` id-keyed path or the
// id-less `SubagentEvent` path) lets the sweep kill a live slot and fails this
// test.
#[test]
fn subagent_activity_refreshes_ttl_clock_so_live_slots_survive_render_sweep() {
    let _clock = test_clock::Guard::new();
    use super::task_panel::STUCK_BACKGROUND_TASK_TTL;

    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(4_396_005);
    for (desc, tool_use_id) in [
        ("id-keyed live worker", "toolu_4396_live_a"),
        ("event-touched live worker", "toolu_4396_live_b"),
    ] {
        events.push_status_event(
            channel_id,
            StatusEvent::SubagentStart {
                subagent_type: Some("bgworker".to_string()),
                desc: Some(desc.to_string()),
                agent_id: None,
                tool_use_id: Some(tool_use_id.to_string()),
                background: true,
            },
        );
    }
    {
        let entry = events
            .status_by_channel
            .get(&channel_id)
            .expect("status panel state");
        let mut guard = entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let stale_at = test_clock::aged_stamp(
            &mut guard,
            STUCK_BACKGROUND_TASK_TTL + std::time::Duration::from_secs(60),
        );
        for slot in guard.subagents.iter_mut() {
            slot.started_at = stale_at;
        }
    }

    // Both slots are silent past the TTL, then show life: slot A via its
    // id-keyed nested-record activity, slot B (the last unfinished slot) via an
    // id-less SubagentEvent.
    events.push_status_event(
        channel_id,
        StatusEvent::SubagentActivity {
            tool_use_id: Some("toolu_4396_live_a".to_string()),
            summary: "[Bash]".to_string(),
        },
    );
    events.push_status_event(
        channel_id,
        StatusEvent::SubagentEvent {
            summary: "still working".to_string(),
        },
    );

    let _ = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);

    let entry = events
        .status_by_channel
        .get(&channel_id)
        .expect("status panel state");
    let guard = entry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for slot in guard.subagents.iter() {
        assert_eq!(
            slot.finished, None,
            "a slot with fresh activity must survive the render-tick sweep: {:?}",
            guard.subagents
        );
    }
}

// A fixture snowflake below the 8e18 synthetic-headless floor.
const ANCHOR_TEST_USER_MSG_ID: u64 = 900_000_000_000_038_112;

#[test]
fn turn_request_anchor_survives_turn_reset() {
    // #3811 lifecycle: an intake-set anchor must survive the bridge's same-turn
    // reset (no footer residuals), otherwise the entry+anchor would be dropped
    // before the turn renders its request link.
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(38111);
    events.set_turn_request_anchor(
        channel_id,
        Some(ANCHOR_TEST_USER_MSG_ID),
        Some("900000000000038111".into()),
    );
    events.clear_channel_preserving_footer_residuals(channel_id);
    let panel = events.render_status_panel(channel_id, &ProviderKind::Claude, 1_700_000_000);
    assert!(
        panel.contains("/channels/900000000000038111/38111/900000000000038112"),
        "anchor must be preserved across the turn-content reset"
    );
}

#[test]
fn turn_request_anchor_cleared_on_tui_direct() {
    // The TUI-direct path passes `None` so a prior interactive link can never leak
    // onto a later id-0 synthetic turn.
    let events = PlaceholderLiveEvents::default();
    let channel_id = ChannelId::new(38112);
    events.set_turn_request_anchor(
        channel_id,
        Some(ANCHOR_TEST_USER_MSG_ID),
        Some("900000000000038111".into()),
    );
    events.set_turn_request_anchor(channel_id, None, None);
    assert_eq!(events.request_user_msg_id_for_test(channel_id), None);
}

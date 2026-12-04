use super::*;

#[tokio::test]
async fn launch_runtime_refresh_preserves_pending_reset_when_path_is_stale() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel_id = serenity::ChannelId::new(4_794_003);
    {
        let mut data = shared.core.lock().await;
        data.sessions.insert(
            channel_id,
            DiscordSession {
                session_id: None,
                memento_context_loaded: false,
                memento_reflected: false,
                current_path: Some("/missing/resume-worktree".to_string()),
                history: Vec::new(),
                pending_uploads: Vec::new(),
                cleared: false,
                channel_id: Some(channel_id.get()),
                channel_name: Some("resume-reset".to_string()),
                category_name: None,
                last_active: tokio::time::Instant::now(),
                worktree: None,
                born_generation: 0,
            },
        );
    }

    let current = (
        "/previous/launch-path".to_string(),
        Some("01234567-89ab-cdef-0123-456789abcdef".to_string()),
        true,
        "runtime_cached_provider_session",
    );
    let runtime =
        resolve_channel_runtime_for_launch(&shared, &ProviderKind::Claude, channel_id, current)
            .await;

    assert_eq!(runtime.0, "/previous/launch-path");
    assert_eq!(runtime.1, None);
    assert!(!runtime.2);
    assert_eq!(runtime.3, "explicit_provider_reset");
}

#[tokio::test]
async fn claimed_runtime_refresh_adopts_late_resume_binding() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel_id = serenity::ChannelId::new(4_794_007);
    let prior_cwd = tempfile::tempdir().expect("prior cwd");
    let rebound_cwd = tempfile::tempdir().expect("rebound cwd");
    let prior_session_id = "55555555-5555-5555-5555-555555555555";
    let rebound_session_id = "66666666-6666-6666-6666-666666666666";
    {
        let mut data = shared.core.lock().await;
        data.sessions.insert(
            channel_id,
            DiscordSession {
                session_id: Some(rebound_session_id.to_string()),
                memento_context_loaded: false,
                memento_reflected: false,
                current_path: Some(rebound_cwd.path().display().to_string()),
                history: Vec::new(),
                pending_uploads: Vec::new(),
                cleared: false,
                channel_id: Some(channel_id.get()),
                channel_name: Some("resume-late-binding".to_string()),
                category_name: None,
                last_active: tokio::time::Instant::now(),
                worktree: None,
                born_generation: 0,
            },
        );
    }
    let mut current_path = prior_cwd.path().display().to_string();
    let mut session_id = Some(prior_session_id.to_string());
    let mut loaded = true;
    let mut reason = "runtime_cached_provider_session";

    refresh_claimed_runtime_for_launch(
        &shared,
        &ProviderKind::Claude,
        channel_id,
        true,
        (&mut current_path, &mut session_id, &mut loaded, &mut reason),
    )
    .await;

    assert_eq!(current_path, rebound_cwd.path().display().to_string());
    assert_eq!(session_id.as_deref(), Some(rebound_session_id));
    assert!(!loaded);
    assert_eq!(reason, "runtime_session_rebound");
}

#[test]
fn herdr_restart_classifies_reconnect_without_restore_banner() {
    use crate::services::discord::placeholder_live_events::PlaceholderLiveEvents;
    use crate::services::discord::router::turn_start::planned_session_strategy_event;
    use crate::services::discord::turn_bridge::process_resumed_event;
    use crate::services::observability::turn_lifecycle::TurnEvent;

    let selected = "provider-session-123";
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        for activity in ["idle", "busy"] {
            let events = PlaceholderLiveEvents::default();
            let channel = serenity::ChannelId::new(3_654);
            let render = |event: Option<&TurnEvent>| {
                if let Some(event) = event {
                    events.set_session_panel_lifecycle_event(
                        channel,
                        None,
                        event.meta().kind,
                        &event.details_json_for_test(),
                    );
                }
                events.claim_session_banner_line(channel, &provider)
            };
            let selected_event =
                planned_session_strategy_event(true, Some(selected), "selector_loaded", true, None);
            assert!(
                render(selected_event.as_ref()).is_none(),
                "{provider:?} {activity}: selector on the reconnected execution must not produce a banner"
            );
            assert!(selected_event.is_none());
            let banner = render(Some(&process_resumed_event(selected, "nonce-1")))
                .expect("confirmed successor resume produces the existing banner");
            assert!(banner.contains("기존 세션 복원"));
            assert!(
                events
                    .claim_session_banner_line(channel, &provider)
                    .is_none()
            );
        }
    }
}

// #8280: a Herdr turn start keeps its fresh lifecycle, with its recovery count; only a stored
// selector, which the new process has yet to prove it resumed, records nothing here.
#[cfg(unix)]
#[tokio::test]
async fn herdr_turn_start_keeps_fresh_lifecycle_and_defers_selector_resume_pg() {
    use crate::services::turn_host::{HerdrTurnPlan, TurnHost};
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let endpoint = crate::services::herdr_launch::HerdrLaunchEndpoint {
        execution_node: "node".into(),
        config_key: "herdr".into(),
        socket_addr: "/tmp/herdr.sock".into(),
        herdr_session: "agentdesk".into(),
    };
    let plan = HerdrTurnPlan {
        endpoint,
        row: None,
        bootstrap: false,
    };
    let host = TurnHost::Herdr(Box::new(plan));
    let channel = serenity::ChannelId::new(4_794_011);
    let selector = Some("provider-session-123".to_string());
    let cases = [
        ("fresh", (None, "new_provider_session", None), Some(None)),
        (
            "recovery",
            (None, "new_provider_session", Some(3)),
            Some(Some(3)),
        ),
        ("selector", (selector, "selector_loaded", None), None),
    ];
    for (turn, selection, expected) in cases {
        emit_planned_session_strategy(
            &shared,
            channel,
            turn,
            Some("key"),
            None,
            (&selection, &host, None),
        )
        .await;
        let rows: Vec<(String, Option<i64>)> = sqlx::query_as(
            "SELECT kind, (details_json->>'recoveryMessageCount')::bigint FROM turn_lifecycle_events
             WHERE channel_id = $1 AND turn_id = $2",
        )
        .bind(channel.get().to_string())
        .bind(turn)
        .fetch_all(&pool)
        .await
        .unwrap();
        let expected: Vec<_> = expected
            .into_iter()
            .map(|count| ("session_fresh".to_string(), count))
            .collect();
        assert_eq!(rows, expected, "{turn}");
    }
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[test]
fn claude_tui_structured_busy_followup_blocks_before_prompt_submit() {
    const WATCHER_OWNER_CHANNEL_ID: u64 = 42;

    let snapshot = HostedTuiPromptReadinessSnapshot {
        prompt_marker_detected: false,
        prompt_draft_detected: false,
        tmux_pane_alive: true,
        capture_available: true,
        pane_tail: "Thinking...\nRunning tool".to_string(),
    };

    let diagnostic = classify_claude_tui_followup_submission(
        &snapshot,
        "attached",
        Some(WATCHER_OWNER_CHANNEL_ID),
        "missing",
        crate::services::tui_turn_state::TuiTurnState::Streaming,
        "AgentDesk-claude-adk-cdx-direct",
    )
    .expect("structured busy TUI turn should block follow-up submission");

    assert!(diagnostic.previous_tui_turn_still_running);
    assert!(!diagnostic.prompt_marker_detected);
    assert_eq!(diagnostic.watcher_state, "attached");
    assert_eq!(diagnostic.inflight_state, "missing");
    assert!(
        diagnostic.watcher_owner_channel_id == Some(WATCHER_OWNER_CHANNEL_ID),
        "busy follow-up diagnostic should report the fixture watcher channel"
    );
}

#[cfg(unix)]
#[test]
fn claude_tui_unknown_transcript_with_prompt_draft_reaches_provider_recovery() {
    let snapshot = HostedTuiPromptReadinessSnapshot {
        prompt_marker_detected: false,
        prompt_draft_detected: true,
        tmux_pane_alive: true,
        capture_available: true,
        pane_tail: "❯ [TUI-REL-F815-CC-5] stranded draft".to_string(),
    };

    assert!(
        classify_claude_tui_followup_submission(
            &snapshot,
            "missing",
            None,
            "missing",
            crate::services::tui_turn_state::TuiTurnState::Unknown,
            "AgentDesk-claude-ready",
        )
        .is_none(),
        "unknown transcript plus draft is a provider recovery case, not a router busy block"
    );
    assert!(
        classify_claude_tui_followup_submission(
            &snapshot,
            "cancelled",
            Some(43),
            "missing",
            crate::services::tui_turn_state::TuiTurnState::Unknown,
            "AgentDesk-claude-ready",
        )
        .is_none(),
        "cancelled watcher plus draft has no active relay evidence; let provider recovery handle it"
    );
}

#[cfg(unix)]
#[test]
fn codex_tui_visible_prompt_draft_reaches_provider_recovery() {
    let snapshot = HostedTuiPromptReadinessSnapshot {
            prompt_marker_detected: true,
            prompt_draft_detected: true,
            tmux_pane_alive: true,
            capture_available: true,
            pane_tail: "› Run /review on my current changes\n\n  gpt-5.5 · gpt-5.5 xhigh · ~/repo · repo · main".to_string(),
        };

    assert!(hosted_tui_draft_should_enter_provider_recovery(
        &ProviderKind::Codex,
        &snapshot
    ));
    assert!(
        !hosted_tui_draft_should_enter_provider_recovery(&ProviderKind::Claude, &snapshot),
        "Claude keeps transcript-busy authority; only Codex compact drafts bypass router busy preflight"
    );
}

#[cfg(unix)]
#[test]
fn claude_tui_unknown_transcript_with_stranded_draft_ignores_persistent_watcher() {
    let snapshot = HostedTuiPromptReadinessSnapshot {
        prompt_marker_detected: false,
        prompt_draft_detected: true,
        tmux_pane_alive: true,
        capture_available: true,
        pane_tail: "❯ possible redraw".to_string(),
    };

    assert!(
        classify_claude_tui_followup_submission(
            &snapshot,
            "attached",
            Some(1),
            "missing",
            crate::services::tui_turn_state::TuiTurnState::Unknown,
            "AgentDesk-claude-active",
        )
        .is_none(),
        "a persistent attached watcher is idle coverage, not active-turn evidence by itself"
    );
}

#[cfg(unix)]
const CODEX_COMPLETED_TURNS_WITH_LATE_ITEM: [&str; 8] = [
    r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"old"}}"#,
    r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"recent"}}"#,
    r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"recent","item":{"type":"UserMessage"}}}"#,
    r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"recent","item":{"type":"UserMessage"}}}"#,
    r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"recent","item":{"type":"Reasoning"}}}"#,
    r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"recent","item":{"type":"AgentMessage"}}}"#,
    r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"recent"}}"#,
    r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"old","item":{"type":"CommandExecution"}}}"#,
];

#[cfg(unix)]
fn assert_codex_late_item_followup(
    lines: &[&str],
    expected: crate::services::tui_turn_state::TuiTurnState,
) {
    use crate::services::tui_turn_state::{
        TuiReadyState, jsonl_ready_for_input, observe_codex_jsonl_turn_state,
    };
    let cwd = tempfile::tempdir().unwrap();
    let file = tempfile::NamedTempFile::new().unwrap();
    let meta =
        serde_json::json!({"type":"session_meta", "payload":{"id":"bound", "cwd":cwd.path()}});
    std::fs::write(file.path(), format!("{meta}\n{}\n", lines.join("\n"))).unwrap();
    let eof = file.as_file().metadata().unwrap().len();
    let binding = crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
        runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
        output_path: file.path().display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: Some("bound".to_owned()),
        last_offset: eof,
        relay_last_offset: None,
    };
    let followup_state = observe_codex_tui_rollout_state_for_cwd_with_sessions(
        cwd.path().to_str(),
        Some("bound"),
        None,
        Some(&binding),
    );
    let diagnostic = classify_claude_tui_followup_submission(
        &HostedTuiPromptReadinessSnapshot::jsonl_authoritative(true),
        "attached",
        None,
        "present",
        followup_state,
        "isolated-codex-fixture",
    );
    let actual = (
        observe_codex_jsonl_turn_state(file.path()),
        followup_state,
        diagnostic.is_some(),
        jsonl_ready_for_input(
            &ProviderKind::Codex,
            Some(binding.runtime_kind),
            file.path(),
            Some(eof),
        ),
    );
    assert_eq!(
        actual,
        (
            expected,
            expected,
            expected.is_busy(),
            Some(TuiReadyState::from_turn_state_for_test(expected))
        )
    );
}

#[cfg(unix)]
#[test]
fn codex_late_item_completed_turn_allows_followup() {
    let mut lines = CODEX_COMPLETED_TURNS_WITH_LATE_ITEM;
    for item in [
        CODEX_COMPLETED_TURNS_WITH_LATE_ITEM[7],
        r#"{"type":"event_msg","payload":{"type":"item_started","turn_id":"old"}}"#,
        r#"{"type":"item.started","turn_id":"old","item":{"type":"command_execution"}}"#,
        r#"{"type":"item.completed","turn_id":"old","item":{"type":"command_execution"}}"#,
    ] {
        lines[7] = item;
        assert_codex_late_item_followup(
            &lines,
            crate::services::tui_turn_state::TuiTurnState::Idle,
        );
    }
}

#[cfg(unix)]
#[test]
fn successful_busy_wait_recaptures_offset_past_previous_turn_bytes() {
    use std::io::Write;

    let dir = tempfile::tempdir().expect("create temp dir");
    let output_path = dir.path().join("claude-tui-transcript.jsonl");
    std::fs::write(&output_path, b"already delivered\n").expect("write initial transcript");
    let stale_offset = std::fs::metadata(&output_path).unwrap().len();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&output_path)
        .unwrap()
        .write_all(b"previous turn bytes appended during busy wait\n")
        .expect("append previous-turn bytes");

    let corrected_offset =
        recapture_inflight_offset_after_successful_busy_wait(output_path.to_str(), stale_offset);
    let transcript = std::fs::read(&output_path).expect("read transcript");
    let stale_window = &transcript[stale_offset as usize..];
    let corrected_window = &transcript[corrected_offset as usize..];

    assert!(
        String::from_utf8_lossy(stale_window).contains("previous turn bytes"),
        "test setup must prove the stale offset would recover previous-turn bytes"
    );
    assert_eq!(
        corrected_window, b"",
        "corrected new-turn offset must skip bytes appended while waiting"
    );
}

#[test]
fn provider_worktree_isolation_policy_honors_override_false() {
    assert!(!should_force_provider_worktree_isolation(
        true,
        Some(false),
        None,
    ));
}

// #3208 — helper: write a Claude JSONL transcript for `<cwd>` under a temp
// claude_home, returning the resolved transcript path. The transcript ends with
// a `system/turn_duration` terminator → `observe_*` classifies it as `Idle`.
#[cfg(unix)]
fn write_idle_claude_transcript(
    claude_home: &std::path::Path,
    cwd: &std::path::Path,
    session_id: &str,
) -> std::path::PathBuf {
    let path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        cwd,
        session_id,
        Some(claude_home),
    )
    .expect("resolve transcript path");
    std::fs::create_dir_all(path.parent().expect("transcript parent"))
        .expect("create transcript parent");
    std::fs::write(
        &path,
        concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]},"timestamp":"2026-06-07T07:29:12Z"}"#,
            "\n",
            r#"{"type":"system","subtype":"turn_duration","durationMs":142231,"pendingBackgroundAgentCount":5,"timestamp":"2026-06-07T07:29:13Z"}"#,
            "\n",
        ),
    )
    .expect("write transcript");
    path
}

// #3208 (B): the resolved worktree transcript (turn ended; background agents
// still running) must observe as Idle — a genuinely-idle TUI must never be
// classified busy. This is the false-busy that produced the 45s timeout.
#[cfg(unix)]
#[test]
fn claude_idle_worktree_transcript_observes_idle_not_busy() {
    let claude_home = tempfile::tempdir().expect("create temp claude home");
    let worktree = tempfile::tempdir().expect("create temp worktree cwd");
    let transcript = write_idle_claude_transcript(
        claude_home.path(),
        worktree.path(),
        "6a053a02-fd2d-4329-b421-9f49eb7d5683",
    );

    let provider = ProviderKind::Claude;
    let probe = crate::services::tui_turn_state::JsonlTurnStateProbe::new(&provider, &transcript);
    let state = crate::services::tui_turn_state::TuiTurnStateProbe::observe(&probe);
    assert_eq!(
        state,
        crate::services::tui_turn_state::TuiTurnState::Idle,
        "turn_duration terminator with pending background agents is Idle, not busy"
    );
    assert!(!state.is_busy());
}

// #3208 (A): when the prior turn is genuinely in-flight (authoritative JSONL
// Streaming/UserSubmitted), the follow-up classifier flags a busy diagnostic
// with `previous_tui_turn_still_running=true`. The intake layer routes this to
// the queue-defer path WITHOUT entering the 45s readiness poll (gated on
// `transcript_turn_state.is_busy()`), so no readiness-timeout error surfaces.
#[cfg(unix)]
#[test]
fn claude_busy_followup_defers_to_queue_without_readiness_poll() {
    for busy in [
        crate::services::tui_turn_state::TuiTurnState::Streaming,
        crate::services::tui_turn_state::TuiTurnState::UserSubmitted,
    ] {
        assert!(
            busy.is_busy(),
            "{busy:?} must be the gate that skips the 45s readiness poll"
        );
        let snapshot = HostedTuiPromptReadinessSnapshot::jsonl_authoritative(true);
        let diagnostic = classify_claude_tui_followup_submission(
            &snapshot,
            "attached",
            None,
            "missing",
            busy,
            "AgentDesk-claude-adk-cc",
        )
        .expect("busy turn must yield a defer diagnostic");
        assert!(
            diagnostic.previous_tui_turn_still_running,
            "genuine busy turn must mark previous_tui_turn_still_running"
        );
        assert_eq!(diagnostic.transcript_turn_state, busy);
    }
}

// #3212 — helper: write a BUSY Claude JSONL transcript (last meaningful
// envelope is `assistant` with no terminator) → `observe_*` classifies it as
// `Streaming` (busy). Used to model a concurrent still-running session.
#[cfg(unix)]
fn write_busy_claude_transcript(
    claude_home: &std::path::Path,
    cwd: &std::path::Path,
    session_id: &str,
) -> std::path::PathBuf {
    let path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        cwd,
        session_id,
        Some(claude_home),
    )
    .expect("resolve transcript path");
    std::fs::create_dir_all(path.parent().expect("transcript parent"))
        .expect("create transcript parent");
    std::fs::write(
        &path,
        concat!(
            r#"{"type":"user","message":{"content":[{"type":"text","text":"go"}]},"timestamp":"2026-06-07T07:30:00Z"}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]},"timestamp":"2026-06-07T07:30:01Z"}"#,
            "\n",
        ),
    )
    .expect("write busy transcript");
    path
}

#[cfg(unix)]
fn pin_mtime(path: &std::path::Path, mtime: std::time::SystemTime) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open transcript for mtime pin")
        .set_modified(mtime)
        .expect("set transcript mtime");
}

#[cfg(unix)]
fn claude_runtime_binding(
    output_path: &std::path::Path,
) -> crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
    crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
        runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        output_path: output_path.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: None,
        last_offset: 0,
        relay_last_offset: None,
    }
}

// #3212 (codex P1) RED→GREEN: two distinct-UUID Claude transcripts live in the
// SAME cwd (two concurrent same-cwd sessions). With no per-session identity the
// old resolver returned the newest-mtime transcript — the OTHER session's. The
// runtime binding pins this session's transcript, so the resolver MUST return
// the bound one even though it is the OLDER of the two.
#[cfg(unix)]
#[test]
fn resolver_runtime_binding_beats_newer_same_cwd_other_session() {
    let claude_home = tempfile::tempdir().expect("claude home");
    let cwd = tempfile::tempdir().expect("cwd");

    // THIS session's transcript (bound) — older mtime.
    let mine = write_busy_claude_transcript(
        claude_home.path(),
        cwd.path(),
        "11111111-1111-1111-1111-111111111111",
    );
    // OTHER concurrent session in the same cwd — NEWER mtime, and Idle (finished).
    let other = write_idle_claude_transcript(
        claude_home.path(),
        cwd.path(),
        "22222222-2222-2222-2222-222222222222",
    );
    let base = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    pin_mtime(&mine, base);
    pin_mtime(&other, base + std::time::Duration::from_secs(60));

    let binding = claude_runtime_binding(&mine);
    let resolved = resolve_claude_followup_transcript_path_with_identity(
        cwd.path().to_str(),
        None,
        Some(cwd.path()),
        Some(claude_home.path()),
        Some(&binding),
        Some(std::time::SystemTime::UNIX_EPOCH),
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        resolved.as_deref(),
        Some(mine.as_path()),
        "runtime binding identity must win over the newer other-session transcript"
    );

    // And the resolved (this-session) transcript observes BUSY — so a follow-up
    // is correctly deferred, NOT injected because the other session went idle.
    let provider = ProviderKind::Claude;
    let probe = crate::services::tui_turn_state::JsonlTurnStateProbe::new(
        &provider,
        resolved.as_ref().unwrap(),
    );
    let state = crate::services::tui_turn_state::TuiTurnStateProbe::observe(&probe);
    assert!(
        state.is_busy(),
        "this session is still busy; resolving the idle other-session transcript would false-ready"
    );
}

// #3212 RED→GREEN: a NEWER stale/other-session transcript whose mtime predates
// this session's launch must be rejected by the launch-mtime cutoff. With no
// runtime binding and only a stale candidate, the resolver returns None rather
// than adopting the prior session's transcript.
#[cfg(unix)]
#[test]
fn resolver_rejects_pre_launch_stale_transcript_via_cutoff() {
    let claude_home = tempfile::tempdir().expect("claude home");
    let cwd = tempfile::tempdir().expect("cwd");

    let stale = write_idle_claude_transcript(
        claude_home.path(),
        cwd.path(),
        "33333333-3333-3333-3333-333333333333",
    );
    let base = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    pin_mtime(&stale, base);
    // Session launched AFTER the stale transcript was last written.
    let launch_cutoff = base + std::time::Duration::from_secs(300);

    let resolved = resolve_claude_followup_transcript_path_with_identity(
        cwd.path().to_str(),
        None,
        Some(cwd.path()),
        Some(claude_home.path()),
        None,
        Some(launch_cutoff),
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        resolved, None,
        "a transcript older than this session's launch belongs to a prior session and must not be adopted"
    );

    // Sanity: WITHOUT the cutoff (UNIX_EPOCH), the single candidate is adopted —
    // proving the None above is the cutoff guard, not a missing project dir.
    let resolved_no_cutoff = resolve_claude_followup_transcript_path_with_identity(
        cwd.path().to_str(),
        None,
        Some(cwd.path()),
        Some(claude_home.path()),
        None,
        Some(std::time::SystemTime::UNIX_EPOCH),
        &std::collections::HashSet::new(),
    );
    assert_eq!(resolved_no_cutoff.as_deref(), Some(stale.as_path()));
}

// #3212 RED→GREEN: an EXISTING stale transcript at the exact
// (current_path, session_id) path must NOT short-circuit the happy path when a
// runtime binding points at the real (different) live transcript. The binding's
// per-session identity is authoritative and must beat the stale exact-match.
#[cfg(unix)]
#[test]
fn resolver_runtime_binding_beats_stale_exact_session_id_match() {
    let claude_home = tempfile::tempdir().expect("claude home");
    let cwd = tempfile::tempdir().expect("cwd");
    let session_id = "44444444-4444-4444-4444-444444444444";

    // Stale transcript at the exact (cwd, session_id) location (a prior run that
    // reused this session_id, now finished/idle).
    let stale_exact = write_idle_claude_transcript(claude_home.path(), cwd.path(), session_id);
    // The actual live transcript the watcher is bound to (different UUID, busy).
    let live = write_busy_claude_transcript(
        claude_home.path(),
        cwd.path(),
        "55555555-5555-5555-5555-555555555555",
    );
    let base = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    // Make the stale exact-match the NEWER file to stress that mtime alone is wrong.
    pin_mtime(&live, base);
    pin_mtime(&stale_exact, base + std::time::Duration::from_secs(60));

    let binding = claude_runtime_binding(&live);
    let resolved = resolve_claude_followup_transcript_path_with_identity(
        cwd.path().to_str(),
        Some(session_id),
        Some(cwd.path()),
        Some(claude_home.path()),
        Some(&binding),
        Some(std::time::SystemTime::UNIX_EPOCH),
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        resolved.as_deref(),
        Some(live.as_path()),
        "runtime binding must beat the stale exact (current_path, session_id) match"
    );
}

// #3212 (codex P1-2) RED→GREEN: the pane_cwd holds TWO qualifying transcripts
// (ambiguous concurrent sessions) while a DIFFERENT current_path holds a single
// candidate. The old per-cwd `continue` fell through past the ambiguous pane_cwd
// and adopted the lone current_path transcript. The hard ambiguity guard must
// instead collect candidates across BOTH cwds and return None — never guess.
#[cfg(unix)]
#[test]
fn resolver_pane_cwd_ambiguous_must_not_fall_through_to_current_path() {
    let claude_home = tempfile::tempdir().expect("claude home");
    let pane = tempfile::tempdir().expect("pane cwd");
    let workspace = tempfile::tempdir().expect("workspace cwd");

    // Two concurrent same-cwd transcripts under the pane cwd → ambiguous.
    let pane_a = write_busy_claude_transcript(
        claude_home.path(),
        pane.path(),
        "88888888-8888-8888-8888-888888888888",
    );
    let pane_b = write_idle_claude_transcript(
        claude_home.path(),
        pane.path(),
        "99999999-9999-9999-9999-999999999999",
    );
    // A single (lone) candidate under the configured workspace cwd.
    let ws_only = write_idle_claude_transcript(
        claude_home.path(),
        workspace.path(),
        "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
    );
    let base = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    pin_mtime(&pane_a, base);
    pin_mtime(&pane_b, base + std::time::Duration::from_secs(60));
    pin_mtime(&ws_only, base + std::time::Duration::from_secs(120));

    let resolved = resolve_claude_followup_transcript_path_with_identity(
        workspace.path().to_str(),
        None,
        Some(pane.path()),
        Some(claude_home.path()),
        None,
        Some(std::time::SystemTime::UNIX_EPOCH),
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        resolved, None,
        "ambiguous pane_cwd must hard-stop, not fall through and adopt the lone current_path candidate"
    );
}

// #3212 (codex P1-1) RED→GREEN: when the launch cutoff CANNOT be obtained
// (`None`), the cwd-mtime fallback is disabled entirely — an unverified single
// candidate must NOT be adopted (accept false-busy over false-ready). Stronger
// identities are absent here, so the resolver returns None.
#[cfg(unix)]
#[test]
fn resolver_conservative_none_when_launch_cutoff_unavailable() {
    let claude_home = tempfile::tempdir().expect("claude home");
    let cwd = tempfile::tempdir().expect("cwd");

    let candidate = write_idle_claude_transcript(
        claude_home.path(),
        cwd.path(),
        "cccccccc-cccc-cccc-cccc-cccccccccccc",
    );
    let base = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    pin_mtime(&candidate, base);

    let resolved = resolve_claude_followup_transcript_path_with_identity(
        cwd.path().to_str(),
        None,
        Some(cwd.path()),
        Some(claude_home.path()),
        None,
        None,
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        resolved, None,
        "no reliable launch time → must not adopt an unverified cwd candidate (false-ready guard)"
    );

    // Sanity: WITH a permissive cutoff the same single candidate IS adopted —
    // proving the None above is the conservative-cutoff guard, not a missing dir.
    let resolved_with_cutoff = resolve_claude_followup_transcript_path_with_identity(
        cwd.path().to_str(),
        None,
        Some(cwd.path()),
        Some(claude_home.path()),
        None,
        Some(std::time::SystemTime::UNIX_EPOCH),
        &std::collections::HashSet::new(),
    );
    assert_eq!(resolved_with_cutoff.as_deref(), Some(candidate.as_path()));
}

#[cfg(unix)]
#[test]
fn verified_codex_followup_rejects_missing_identity_before_legacy_observation_or_pane_probe() {
    use crate::services::tui_prompt_dedupe::{
        self as dedupe, binding_context::PreparedIncarnation,
    };
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _state_lock = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (root, _env) = dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
    dedupe::reset_state_for_tests();
    let channel = serenity::ChannelId::new(584_530);
    let tmux = ProviderKind::Codex.build_tmux_session_name("verified-followup");
    let prepared = PreparedIncarnation::prepare_pinned(
        "codex",
        &tmux,
        Some(channel.get()),
        None,
        false,
        Some(root.path().join("sessions")),
        (None, Some("verified".to_owned())),
    )
    .unwrap();
    let nonce_path = crate::services::tmux_common::session_temp_path(&tmux, "spawn_nonce");
    std::fs::create_dir_all(std::path::Path::new(&nonce_path).parent().unwrap()).unwrap();
    std::fs::write(nonce_path, &prepared.context.execution_nonce).unwrap();
    dedupe::register_tmux_channel(&tmux, channel.get());
    let shared = crate::services::discord::make_shared_data_for_tests();
    for (cwd, id) in [
        (None, None),
        (root.path().to_str(), None),
        (
            root.path().to_str(),
            Some("01234567-89ab-cdef-0123-456789abcdef"),
        ),
    ] {
        assert_eq!(
            observe_codex_tui_rollout_state_for_cwd(cwd, Some(&tmux), id),
            crate::services::tui_turn_state::TuiTurnState::Unknown
        );
        let diagnostic = tui_busy_followup_diagnostic(
            &shared,
            &ProviderKind::Codex,
            channel,
            Some(&tmux),
            cwd,
            id,
        )
        .expect("verified permission must block before endpoint and pane probes");
        assert_eq!(diagnostic.watcher_state, "verified_source_unavailable");
        assert_eq!(
            diagnostic.transcript_turn_state,
            crate::services::tui_turn_state::TuiTurnState::Unknown
        );
        assert!(!diagnostic.capture_available);
    }
    assert!(
        tui_busy_followup_diagnostic(
            &shared,
            &ProviderKind::Codex,
            channel,
            Some("legacy-no-pane"),
            None,
            None
        )
        .is_none()
    );
    dedupe::reset_state_for_tests();
}

#[cfg(unix)]
#[test]
fn verified_codex_queued_followup_waits_before_dequeue_with_unknown_permission() {
    use crate::services::tui_prompt_dedupe::{
        self as dedupe, binding_context::PreparedIncarnation,
    };
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _state_lock = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (root, _env) = dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
    dedupe::reset_state_for_tests();
    // Host and composer admission are ready; only the source permission may hold the queue.
    let _ready = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "ADK_TEST_CODEX_PROMOTE_READY",
        std::ffi::OsStr::new("1"),
    );
    let channel = serenity::ChannelId::new(584_531);
    let provider = ProviderKind::Codex;
    let name = "verified-followup-queue";
    let tmux = provider.build_tmux_session_name(name);
    let prepared = PreparedIncarnation::prepare_pinned(
        "codex",
        &tmux,
        Some(channel.get()),
        None,
        false,
        Some(root.path().join("sessions")),
        (None, Some("verified".to_owned())),
    )
    .unwrap();
    let nonce_path = crate::services::tmux_common::session_temp_path(&tmux, "spawn_nonce");
    std::fs::create_dir_all(std::path::Path::new(&nonce_path).parent().unwrap()).unwrap();
    std::fs::write(&nonce_path, &prepared.context.execution_nonce).unwrap();
    dedupe::register_tmux_channel(&tmux, channel.get());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let shared = crate::services::discord::make_shared_data_for_tests();
        shared.core.lock().await.sessions.insert(
            channel,
            DiscordSession {
                session_id: None,
                memento_context_loaded: false,
                memento_reflected: false,
                current_path: None,
                history: Vec::new(),
                pending_uploads: Vec::new(),
                cleared: false,
                channel_id: Some(channel.get()),
                channel_name: Some(name.to_owned()),
                category_name: None,
                last_active: tokio::time::Instant::now(),
                worktree: None,
                born_generation: 0,
            },
        );
        let queued = build_race_requeued_intervention(
            serenity::UserId::new(584_531_001),
            serenity::MessageId::new(584_531_002),
            "keep queued until source permission is known",
            false,
            None,
            false,
            false,
            Vec::new(),
        );
        let persistence =
            crate::services::discord::queue_persistence_context(&shared, &provider, channel);
        shared
            .mailbox(channel)
            .replace_queue(vec![queued], persistence)
            .await;
        let before = crate::services::discord::mailbox_snapshot(&shared, channel).await;
        assert!(hosted_tui_promote_readiness_blocked(&shared, &provider, channel).await);
        assert!(hosted_tui_promote_readiness_blocked(&shared, &provider, channel).await);
        let after = crate::services::discord::mailbox_snapshot(&shared, channel).await;
        assert_eq!(after.intervention_queue.len(), 1);
        assert_eq!(
            after.intervention_queue[0].message_id,
            before.intervention_queue[0].message_id
        );
        assert_eq!(
            after.intervention_queue[0].text,
            before.intervention_queue[0].text
        );
        dedupe::reset_state_for_tests();
        std::fs::remove_file(&nonce_path).unwrap();
        assert!(!hosted_tui_promote_readiness_blocked(&shared, &provider, channel).await);
        std::fs::write(&nonce_path, &prepared.context.execution_nonce).unwrap();
        dedupe::register_tmux_channel(&tmux, channel.get());
        assert!(hosted_tui_promote_readiness_blocked(&shared, &provider, channel).await);
    });
    dedupe::reset_state_for_tests();
}

#[cfg(unix)]
#[path = "s1_entry_tests.rs"]
mod s1_entry_tests;

//! The real watcher loop on Legacy and O channels: only a session the keyed host gate admits
//! is killed, and only a local tmux death ends a turn or clears its row.

use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::discord::host_teardown_gate::test_support::{Stored, channel_key, seed};
use crate::services::session_host::session_temp_path;
use crate::services::tmux_common::session_dead_marker_path;

const T0: &str = "ADK-P4B2 T0 delivered before the watcher attached";
const STREAMING: &str = "ADK-P4B2 T1 streaming when the pane dies";
const RESET: &str = "세션을 초기화했습니다";
const NOT_RESET: &str = "세션을 초기화하지 않았습니다";
const LEGACY_BASE: u64 = 40;
const O_BASE: u64 = 60;
const PER_GROUP: u64 = 20;

fn turn(prompt: &str, body: &str) -> String {
    format!("{}{}{}", user(prompt), said(body), stop())
}

fn o_channels() -> String {
    let ids: Vec<String> = (O_BASE..O_BASE + PER_GROUP)
        .map(|case| format!("[{},\"claude_tui\"]", 6_284_100 + case))
        .collect();
    format!("[{}]", ids.join(","))
}

/// The host evidence the `.host_kind` marker and the inflight row carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Host {
    /// No marker and no row locator.
    Local,
    /// A Herdr marker.
    Marker,
    /// A row bound to a Herdr pane.
    Locator,
    /// A row bound to a Herdr pane that names no tmux session.
    Nameless,
}

/// A watcher attached past a delivered T0 with its row, on an O-bound session when `o`.
/// `stored` is the sessions row when `pool` is given; `exit` is the recorded exit reason.
async fn attached(
    case: u64,
    o: bool,
    host: Host,
    db: Option<(&sqlx::PgPool, Stored)>,
    exit: Option<&str>,
) -> (
    Harness,
    Option<crate::services::tui_o::cutover::test_override::TuiSessionGuard>,
) {
    let seed_text = turn("T0", T0);
    let mut h = Harness::on(case, &seed_text, db.map(|(pool, _)| pool.clone())).await;
    if let Some((pool, stored)) = db {
        let key = channel_key(&h.shared, &h.tmux);
        seed(pool, &key, &h.tmux, h.channel.get(), stored).await;
    }
    let f = seed_text.len() as u64;
    h.commit(0, f);
    let bound = o.then(|| {
        crate::services::tui_o::cutover::test_override::bind_claude_tui_session(&h.tmux, &h.path)
    });
    let marker = match host {
        Host::Marker => Some("herdr"),
        _ => None,
    };
    if let Some(marker) = marker {
        std::fs::write(session_temp_path(&h.tmux, "host_kind"), marker).unwrap();
    }
    if let Some(exit) = exit {
        crate::services::tmux_diagnostics::record_tmux_exit_reason(&h.tmux, exit);
    }
    let mut row = serde_json::to_value(h.row_at(f)).unwrap();
    let herdr = serde_json::json!({"host_kind": "herdr", "host_session_id": "w1", "pane": "w1-1"});
    match host {
        Host::Locator | Host::Nameless => row["host_locator"] = herdr,
        Host::Local | Host::Marker => {}
    }
    if host == Host::Nameless {
        row["tmux_session_name"] = serde_json::Value::Null;
    }
    if row["host_locator"].is_object() {
        row["hosted_record_id"] = serde_json::json!(7);
        row["hosted_execution_nonce"] = serde_json::json!("p4b2-nonce");
        h.save(&serde_json::from_value(row).unwrap());
        assert!(
            h.row().unwrap().host_locator.is_some(),
            "the binding is stored"
        );
    }
    h.spawn(f);
    (h, bound)
}

/// Removal reasons this channel's inflight row logged.
fn removals(h: &Harness) -> Vec<String> {
    let removed = h.events("inflight state row removal");
    removed.iter().filter_map(|l| field(l, "reason")).collect()
}

#[derive(Clone, Copy, Debug)]
enum End {
    Death,
    Cancel,
}

// The post-stream clear and kill run only past the keyed host gate (sessions row, marker and
// inflight row) and only on a pane tmux or the wrapper confirms dead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watcher_exit_tears_down_only_a_confirmed_local_tmux_death_pg() {
    let channels = o_channels();
    let o = crate::services::tui_o::cutover::test_override::CHANNELS_ENV;
    if !isolated_in(
        "post_stream_exit_host_tests",
        "watcher_exit_tears_down_only_a_confirmed_local_tmux_death_pg",
        &[(o, &channels)],
    ) {
        return;
    }
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    use End::{Cancel, Death};
    use Stored::{Future, Hosted, Legacy, Missing};
    // (sessions row, local host, pane, `.pane_dead`, how the watcher ends, row kept, kills)
    let cases = [
        (Missing, Host::Local, "deadpane", false, Death, false, 1),
        (Legacy, Host::Local, "deadpane", false, Death, false, 1),
        (Hosted, Host::Local, "deadpane", false, Cancel, true, 0),
        (Future, Host::Local, "deadpane", false, Death, true, 0),
        (Missing, Host::Local, "unanswered", false, Cancel, true, 0),
        (Missing, Host::Local, "unanswered", true, Death, false, 0),
        (Missing, Host::Local, "listfail", false, Cancel, true, 0),
        (Missing, Host::Marker, "deadpane", true, Cancel, true, 0),
        (Missing, Host::Locator, "deadpane", false, Cancel, true, 0),
        (Missing, Host::Nameless, "deadpane", false, Cancel, true, 0),
    ];
    for (base, o) in [(LEGACY_BASE, false), (O_BASE, true)] {
        for (n, (stored, host, pane, pane_dead, end, row_kept, kills)) in
            cases.into_iter().enumerate()
        {
            let db = Some((&pool, stored));
            let done = Some("turn completed");
            let (mut h, bound) = attached(base + n as u64, o, host, db, done).await;
            // The pane changes first: a `.pane_dead` beside a live pane is cleared as stale.
            h.pane(pane);
            if pane_dead {
                std::fs::write(session_dead_marker_path(&h.tmux), "dead").unwrap();
            }
            if let Cancel = end {
                h.cancel();
            }
            let label = format!("o={o} {stored:?} {host:?} {pane} pane_dead={pane_dead}");
            h.exited(&label).await;
            assert_eq!((h.row().is_some(), h.kills()), (row_kept, kills), "{label}");
            let binding = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session;
            assert_eq!(binding(&h.tmux).is_some(), bound.is_some(), "{label}");
        }
    }
    pool.close().await;
    db.drop().await;
}

// The prompt-too-long and stale-resume kills run only past the keyed host gate; a refused
// prompt-too-long kill says the session was not reset and leaves the restart handoff armed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abort_kills_take_the_keyed_host_verdict_pg() {
    if !isolated_in(
        "post_stream_exit_host_tests",
        "abort_kills_take_the_keyed_host_verdict_pg",
        &[],
    ) {
        return;
    }
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let result = |text: &str| {
        let line = serde_json::json!({"type": "result", "subtype": "error_during_execution",
            "is_error": true, "result": text});
        format!("{}{line}\n", user("T1"))
    };
    let prompt_too_long = result("Prompt is too long");
    let stale = result("No conversation found with session ID: adk-p4b2");
    use Stored::{Future, Hosted, Legacy, Missing};
    let stores = [
        (Missing, Host::Local),
        (Legacy, Host::Local),
        (Hosted, Host::Local),
        (Future, Host::Local),
        (Missing, Host::Marker),
    ];
    let mut case = LEGACY_BASE;
    for line in [&prompt_too_long, &stale] {
        for (stored, host) in stores {
            let admitted = matches!(stored, Missing | Legacy) && host == Host::Local;
            let label = format!("{stored:?} {host:?} {line}");
            let (mut h, _) = attached(case, false, host, Some((&pool, stored)), None).await;
            case += 1;
            if line == &stale {
                // The next turn's frame is read only after the abort line was handled.
                h.append(format!("{line}{}", turn("T2", "ADK-P4B2 T2 body")).as_bytes());
                h.drained("next turn frame").await;
                assert_eq!(h.kills(), admitted as usize, "{label}");
                continue;
            }
            h.append(line.as_bytes());
            let notice = if admitted { RESET } else { NOT_RESET };
            h.until(&label, |h| h.showing(notice)).await;
            assert_eq!(h.kills(), admitted as usize, "{label}");
            assert!(
                !h.showing(if admitted { NOT_RESET } else { RESET }),
                "{label}"
            );
            // A Herdr row takes no tmux death; elsewhere an abnormal death hands the
            // turn off only when no kill ran.
            if host != Host::Local || stored == Hosted {
                continue;
            }
            h.pane("dead");
            h.exited(&label).await;
            let handoff = removals(&h).contains(&"clear_inflight_state".to_owned());
            assert_eq!(handoff, !admitted, "{label}: {:?}", removals(&h));
        }
    }
    pool.close().await;
    db.drop().await;
}

// On a Herdr-configured channel whose stored row is legacy, the watcher's own prompt-too-long
// and stale-resume exits kill nothing and keep the session's selectors; the notice says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_configured_channel_keeps_its_session_through_the_watcher_abort_exits_pg() {
    if !isolated_in(
        "post_stream_exit_host_tests",
        "a_configured_channel_keeps_its_session_through_the_watcher_abort_exits_pg",
        &[],
    ) {
        return;
    }
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (too_long, stale) = (LEGACY_BASE + 50, LEGACY_BASE + 51);
    let configured = [
        (6_284_100 + too_long, "mac-mini"),
        (6_284_100 + stale, "mac-mini"),
    ];
    crate::config::session_hosts::install_for_test(Some("mac-mini"), &configured);
    let result = |text: &str| {
        let line = serde_json::json!({"type": "result", "subtype": "error_during_execution",
            "is_error": true, "result": text});
        format!("{}{line}\n", user("T1"))
    };
    let legacy = Some((&pool, Stored::Legacy));

    let (h, _) = attached(too_long, false, Host::Local, legacy, None).await;
    h.append(result("Prompt is too long").as_bytes());
    // The notice follows the kill decision, so the kill count is read once either notice shows.
    let noticed = |h: &Harness| h.showing(NOT_RESET) || h.showing(RESET);
    h.until("prompt too long notice", noticed).await;
    assert_eq!(h.kills(), 0, "prompt too long: no kill");
    assert!(
        h.showing(NOT_RESET),
        "prompt too long: reported as not reset"
    );
    assert!(!h.showing(RESET), "prompt too long: not reported as reset");

    let (h, _) = attached(stale, false, Host::Local, legacy, None).await;
    let key = channel_key(&h.shared, &h.tmux);
    let sql = "UPDATE sessions SET claude_session_id = 'p9b1-sid' WHERE session_key = $1";
    sqlx::query(sql).bind(&key).execute(&pool).await.unwrap();
    let session = crate::services::discord::DiscordSession {
        session_id: Some("p9b1-sid".into()),
        memento_context_loaded: false,
        memento_reflected: false,
        current_path: None,
        history: Vec::new(),
        pending_uploads: Vec::new(),
        cleared: false,
        channel_id: None,
        channel_name: None,
        category_name: None,
        last_active: tokio::time::Instant::now(),
        worktree: None,
        born_generation: 0,
    };
    h.shared
        .core
        .lock()
        .await
        .sessions
        .insert(h.channel, session);
    let line = result("No conversation found with session ID: adk-p9b1");
    h.append(format!("{line}{}", turn("T2", "ADK-P9B1 T2 body")).as_bytes());
    h.drained("next turn frame").await;
    assert_eq!(h.kills(), 0, "stale resume: no kill");
    let core = h.shared.core.lock().await;
    let selector = core.sessions[&h.channel].session_id.clone();
    drop(core);
    assert_eq!(
        selector.as_deref(),
        Some("p9b1-sid"),
        "stale resume: memory selector kept"
    );
    let sql = "SELECT claude_session_id FROM sessions WHERE session_key = $1";
    let stored = sqlx::query_scalar::<_, Option<String>>(sql).bind(&key);
    let stored = stored.fetch_one(&pool).await.unwrap();
    assert_eq!(
        stored.as_deref(),
        Some("p9b1-sid"),
        "stale resume: stored selector kept"
    );
    pool.close().await;
    db.drop().await;
}

fn set_mode(path: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Waits for `n` more "watcher kept" verdicts, so the exit the caller set up ran at least once.
async fn kept_again(h: &Harness, what: &str, n: usize) {
    let kept = || Harness::logged("watcher kept the session").len();
    let before = kept();
    h.until(what, |_| kept() >= before + n).await;
}

// A session only its sessions row places on Herdr is never probed, captured or ended as tmux at
// any exit; at a death an unverified row is read again and keeps the session only if it names Herdr.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_herdr_sessions_row_keeps_every_watcher_exit_off_tmux_pg() {
    if !isolated_in(
        "post_stream_exit_host_tests",
        "a_herdr_sessions_row_keeps_every_watcher_exit_off_tmux_pg",
        &[],
    ) {
        return;
    }
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let herdr = Some((&pool, Stored::Hosted));
    let (mut h, _) = attached(LEGACY_BASE, false, Host::Local, herdr, None).await;
    h.pane("dead");
    h.take_tmux_calls();
    kept_again(&h, "end of output", 1).await;
    set_mode(&h.path, 0o000);
    kept_again(&h, "unreadable output", 2).await;
    set_mode(&h.path, 0o644);
    let paused = h
        .shared
        .tmux_watchers
        .get(&h.channel)
        .unwrap()
        .paused
        .clone();
    paused.store(true, Ordering::Release);
    kept_again(&h, "paused", 2).await;
    paused.store(false, Ordering::Release);
    h.append(format!("{}{}", user("T1"), said(STREAMING)).as_bytes());
    h.until("streaming preview", |h| h.showing(STREAMING)).await;
    kept_again(&h, "streaming turn", 1).await;
    h.append(stop().as_bytes());
    h.drained("terminal frame").await;
    let seen = crate::services::discord::tmux_watcher_now_ms();
    h.until("still polling", |h| h.heartbeat() > seen).await;
    assert!(!h.watcher_finished(), "no exit ended the watcher");
    h.cancel();
    h.exited("watcher exit").await;
    assert_eq!(h.take_tmux_calls(), Vec::<String>::new());
    assert_eq!(h.kills(), 0);

    for (n, now, death) in [(1, Stored::Hosted, false), (2, Stored::Future, true)] {
        let unread = Some((&pool, Stored::Future));
        let (mut h, _) = attached(LEGACY_BASE + n, false, Host::Local, unread, None).await;
        let seen = crate::services::discord::tmux_watcher_now_ms();
        h.until("start read done", |h| h.heartbeat() > seen).await;
        let key = channel_key(&h.shared, &h.tmux);
        seed(&pool, &key, &h.tmux, h.channel.get(), now).await;
        h.pane("dead");
        if death {
            h.exited("death on an unreadable row").await;
            continue;
        }
        let reread = || Harness::logged("its sessions row names Herdr").len();
        h.until("row read again", |_| reread() > 0).await;
        let seen = crate::services::discord::tmux_watcher_now_ms();
        h.until("still polling", |h| h.heartbeat() > seen).await;
        assert!(!h.watcher_finished(), "the re-read kept the session");
        h.cancel();
        h.exited("watcher exit").await;
        assert_eq!(h.kills(), 0);
    }
    pool.close().await;
    db.drop().await;
}

// A rowless watcher keeps its delivery handles until the turn supplying the activity ends.
#[tokio::test]
async fn claude_orphan_requires_same_turn_evidence() {
    use crate::services::claude_tui::{activity, hook_server::HookEventKind};
    use crate::services::cluster::stream_relay::SourceFileIdentity;
    use crate::services::discord::tui_direct_pending_start::turn_retirement::confirm_at_boot;
    use crate::services::tui_o::{cutover::test_override, shadow::tap::TuiOConfig};
    use crate::services::tui_prompt_dedupe::binding_context as binding;
    use serde_json::json;
    use std::sync::atomic::AtomicBool;

    // Confirm the writer channels at boot so legacy recovery leaves the row absent.
    let module = "post_stream_exit_host_tests";
    let test = "claude_orphan_requires_same_turn_evidence";
    let channels = r#"[[6284190,"claude_tui"],[6284191,"claude_tui"]]"#;
    let writer_channels = (test_override::CHANNELS_ENV, channels);
    if !isolated_in(module, test, &[writer_channels]) {
        let marks = tempfile::NamedTempFile::new().unwrap();
        isolated_in(
            module,
            test,
            &[
                writer_channels,
                (test_override::AS_CHILD_ENV, marks.path().to_str().unwrap()),
            ],
        );
        assert!(!std::fs::read_to_string(marks.path()).unwrap().is_empty());
        return;
    }
    let confirmed = confirm_at_boot(&CLAUDE, Some(&TuiOConfig::default()));
    for (case, herdr) in [(90, false), (91, true)] {
        let mut h = Harness::new(case, "").await;
        assert!(confirmed.contains(&h.channel.get()));
        if herdr {
            std::fs::write(session_temp_path(&h.tmux, "host_kind"), "herdr").unwrap();
        }
        let floor = h.bind_claude_transcript();
        let nonce = std::fs::read_to_string(session_temp_path(&h.tmux, "spawn_nonce")).unwrap();
        let ctx = binding::execution_context("claude", &nonce).unwrap();
        let prompt = json!({"type":"user","uuid":"tool-turn","timestamp":chrono::Utc::now(),
            "message":{"role":"user","content":"work"}});
        let tool = json!({"type":"assistant","message":{"role":"assistant","content":
            [{"type":"tool_use","id":"tool-a","name":"Bash","input":{}}]}});
        h.append(format!("{prompt}\n{tool}\n").as_bytes());
        let mut headers = axum::http::HeaderMap::new();
        let envelope = binding::HookBindingEnvelope {
            context: binding::CapturedContext::Captured(ctx.clone().into()),
            observed: binding::ObservedHookProcess::default(),
        };
        headers.insert(
            binding::BINDING_HEADER,
            envelope.encode().unwrap().parse().unwrap(),
        );
        headers.insert(
            "x-agentdesk-relay-published-at",
            chrono::Utc::now().to_rfc3339().parse().unwrap(),
        );
        activity::note_hook(
            true,
            &headers,
            "claude",
            &HookEventKind::PreToolUse,
            &json!({"session_id":ctx.expected_native_session_id,"transcript_path":h.path,
                "tool_use_id":"tool-a","prompt_id":"tool-turn"}),
            false,
        );
        assert_eq!(
            activity::observe(&h.tmux).foreground,
            activity::Foreground::Tool
        );
        h.pane("unanswered");
        h.take_tmux_calls();
        let panel = h.channel.say(&h.http, "Working").await.unwrap().id;
        let placeholder = h.channel.say(&h.http, "⠋ Processing...").await.unwrap().id;
        let host = HostSnapshot::read(&h.shared, &CLAUDE, h.channel, &h.tmux).await;
        assert_eq!(
            host.refresh_sync(&h.tmux),
            if herdr {
                WatchHost::Herdr
            } else {
                WatchHost::Legacy
            }
        );
        let authority = WatcherSourceAuthority {
            source_file: SourceFileIdentity::from_open_file(&std::fs::File::open(&h.path).unwrap()),
            generation_mtime_ns: read_generation_file_mtime_ns(&h.tmux),
            reset_incarnation: 0,
            source_stamp: None,
            claude_read: ClaudeWatcherRead::capture(&CLAUDE, &h.tmux, h.channel),
        };

        let observe = async |end, terminal| {
            let mut panel_id = Some(panel);
            let mut placeholder_id = Some(placeholder);
            if terminal {
                run_terminal_preflight_prepare(
                    &TerminalPreflightContext {
                        http: &h.http,
                        shared: &h.shared,
                        channel_id: h.channel,
                        watcher_provider: &CLAUDE,
                        tmux_session_name: &h.tmux,
                        output_path: &h.path,
                        host: &host,
                    },
                    TerminalPreflightLocals {
                        source_authority: authority,
                        current_offset: end,
                        single_message_panel_footer_mode: false,
                        all_data: &String::new(),
                        terminal_kind: Some(WatcherTerminalKind::SoftStopHookSummary),
                        fresh_assistant_text_seen: false,
                        tool_state: &WatcherToolState::new(),
                        turn_is_external_input_for_session: true,
                        task_notification_kind: None,
                        data_start_offset: floor,
                        turn_identity_for_panel: &None,
                    },
                    &mut TerminalPreflightState {
                        watcher_streaming_rollover_frozen_msg_ids: &mut Vec::new(),
                        placeholder_msg_id: &mut placeholder_id,
                        placeholder_from_restored_inflight: &mut false,
                        status_panel_msg_id: &mut panel_id,
                        full_response: &mut String::new(),
                        response_sent_offset: &mut 0,
                        last_edit_text: &mut "⠋ Processing...".to_owned(),
                        restored_response_seed: &mut RestoredResponseSeed::default(),
                    },
                )
                .await;
                return (panel_id, placeholder_id);
            }
            update_streaming_status_tick(
                &StreamingStatusTickContext {
                    http: &h.http,
                    shared: &h.shared,
                    channel_id: h.channel,
                    watcher_provider: &CLAUDE,
                    tmux_session_name: &h.tmux,
                    output_path: &h.path,
                    source_authority: authority,
                    turn_identity: None,
                    turn_nonce: None,
                    turn_delivered: &Arc::new(AtomicBool::new(false)),
                    host: &host,
                },
                StreamingStatusTickTurn {
                    data_start_offset: floor,
                    current_offset: end,
                    full_response: &String::new(),
                    tool_state: &WatcherToolState::new(),
                    task_notification_kind: None,
                    status_panel_started_at: 0,
                    single_message_panel_footer_mode: false,
                    restored_injected_prompt_message_id: None,
                },
                &mut StreamingRenderState {
                    last_status_update: &mut (tokio::time::Instant::now()
                        - crate::services::discord::status_update_interval()
                        - std::time::Duration::from_secs(1)),
                    spin_idx: &mut 0,
                    placeholder_msg_id: &mut placeholder_id,
                    placeholder_from_restored_inflight: &mut false,
                    last_edit_text: &mut "⠋ Processing...".to_owned(),
                    response_sent_offset: &mut 0,
                    watcher_streaming_rollover_frozen_msg_ids: &mut Vec::new(),
                },
                &mut StatusPanelState {
                    status_panel_msg_id: &mut panel_id,
                    last_status_panel_text: &mut String::new(),
                },
                &mut StreamingSuppressState {
                    suppress_tui_body: &mut false,
                    turn_is_external_input_for_session: &mut true,
                    turn_identity_for_panel: &mut None,
                    streaming_suppressed_by_recent_stop: &mut false,
                    streaming_suppressed_by_missing_inflight: &mut false,
                    active_stream_inflight_reacquire_logged: &mut false,
                },
            )
            .await;
            (panel_id, placeholder_id)
        };
        assert!(h.row().is_none());
        if herdr {
            h.append(stop().as_bytes());
        }
        let kept = (Some(panel), Some(placeholder));
        assert_eq!(
            observe(h.transcript_len(), herdr).await,
            kept,
            "a live turn keeps both handles"
        );
        {
            let discord = h.discord.lock().unwrap();
            assert!(discord.visible.contains_key(&panel.get()));
            assert!(discord.visible.contains_key(&placeholder.get()));
        }
        assert!(
            !h.take_tmux_calls()
                .iter()
                .any(|call| call.starts_with("capture-pane")),
            "the orphan decision did not read a screen"
        );
        assert!(h.row().is_none());
        if herdr {
            let end = h.transcript_len();
            h.append(b"{");
            assert_eq!(
                observe(end, true).await,
                kept,
                "a partial transcript yields Unknown"
            );
            crate::services::discord::tmux::tmux_kill_policy::record_recent_turn_stop(
                h.channel,
                Some(&h.tmux),
                "same-turn regression stop",
            )
            .await;
        } else {
            h.append(b"{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n");
        }
        assert_eq!(observe(h.transcript_len(), true).await, (None, None));
        assert!(h.discord.lock().unwrap().visible.is_empty());
        assert!(h.row().is_none());
        assert!(
            !h.take_tmux_calls()
                .iter()
                .any(|call| call.starts_with("capture-pane"))
        );
    }
}

// The abandonment check shared by the status tick and terminal preflight re-reads the host: a
// marked non-Claude Herdr pane is not captured, and only the turn's own stop tombstone abandons it.
#[tokio::test]
async fn a_marked_herdr_pane_is_abandoned_only_by_its_stop_tombstone() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = crate::services::discord::host_defer_gate::tests::ScriptedTmux::install();
    let channel = ChannelId::new(6_284_193);
    let provider = ProviderKind::Codex;
    let name = provider.build_tmux_session_name("p8-abandon");
    let host = HostSnapshot::new(WatchHost::Legacy);
    let abandoned = || {
        watcher_external_input_turn_abandoned(
            &provider,
            channel,
            &name,
            "/absent",
            None,
            &host,
            OrphanTurnEvidence {
                range: 0..1,
                source: WatcherSourceAuthority::for_test(
                    crate::services::cluster::stream_relay::SourceFileIdentity::Unavailable,
                    read_generation_file_mtime_ns(&name),
                    0,
                    None,
                ),
                terminal_without_response: false,
            },
        )
    };
    let calls = || {
        let calls = tmux.take_calls().into_iter();
        calls.filter(|call| call.contains(&name)).count()
    };
    assert!(
        abandoned(),
        "a Legacy pane that cannot be captured reads idle"
    );
    assert!(calls() > 0, "Legacy captures the pane");
    let marker = session_temp_path(&name, "host_kind");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, "herdr").unwrap();
    assert!(!abandoned(), "an unknown pane is no abandonment evidence");
    std::fs::write(session_temp_path(&name, "generation"), "p8").unwrap();
    crate::services::discord::tmux::tmux_kill_policy::record_recent_turn_stop(
        channel,
        Some(&name),
        "p8 test stop",
    )
    .await;
    assert!(abandoned(), "the turn's own stop tombstone abandons it");
    assert_eq!(calls(), 0, "no capture once the marker says Herdr");
}

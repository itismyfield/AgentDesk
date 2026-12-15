//! The real status tick, terminal preflight and missing-inflight fallback on a session that moves
//! to Herdr mid-turn or is Herdr by its row only: no tmux call, no cleanup without a tombstone.

use std::sync::mpsc;

use super::*;
use crate::services::discord::inflight::{RelayOwnerKind, TurnSource};
use crate::services::session_host::session_temp_path;

const T0: &str = "ADK-P8-3 T0 delivered before the watcher attached";
const S1: &str = "ADK-P8-3 S1 streamed while the row exists";
const S2: &str = "ADK-P8-3 S2 streamed when the row lapses";
const PANEL: &str = "ADK-P8-3 status panel";
const BASE: u64 = 90;
/// The separate status-panel path, whose orphan cleanup deletes the panel message.
const SEPARATE_PANEL: [(&str, &str); 1] = [("AGENTDESK_SINGLE_MESSAGE_PANEL", "0")];

fn turn(prompt: &str, body: &str) -> String {
    format!("{}{}{}", user(prompt), said(body), stop())
}

/// A watcher past a delivered T0 whose external-input row owns a posted status panel, with
/// `body` appended as the turn the collector starts on that row.
async fn panel_turn(case: u64, body: &str) -> (Harness, serenity::MessageId) {
    let seed_text = turn("T0", T0);
    let mut h = Harness::new(case, &seed_text).await;
    let f = seed_text.len() as u64;
    h.commit(0, f);
    h.spawn(f);
    let seen = crate::services::discord::tmux_watcher_now_ms();
    h.until("started on Legacy", |h| h.heartbeat() > seen).await;
    let panel = crate::services::discord::http::send_channel_message(&h.http, h.channel, PANEL);
    let panel = panel.await.unwrap().id;
    let mut row = h.row_at(f);
    row.turn_source = TurnSource::ExternalInput;
    row.set_relay_owner_kind(RelayOwnerKind::Watcher);
    row.status_message_id = Some(panel.get());
    h.save(&row);
    h.append(body.as_bytes());
    (h, panel)
}

/// Parks the next abandonment check reached from `site`.
fn park_check_at(site: &'static str) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (paused_tx, paused_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    *panel_decisions::ABANDON_PAUSE.lock().unwrap() = Some((site, paused_tx, resume_rx));
    (paused_rx, resume_tx)
}

/// At the parked check: the row lapses, the pane reads `pane` to tmux, and a launch puts the
/// session on Herdr; on its own tmux snapshot an idle pane drops the panel, a busy one re-acquires.
fn lapse_onto_herdr_while_parked(h: &Harness, paused: &mpsc::Receiver<()>, pane: &str) {
    paused
        .recv_timeout(Duration::from_secs(30))
        .expect("abandonment check parked");
    let root = crate::services::discord::inflight::inflight_runtime_root().unwrap();
    let row =
        crate::services::discord::inflight::inflight_state_path(&root, &CLAUDE, h.channel.get());
    std::fs::remove_file(row).unwrap();
    h.pane(pane);
    h.take_tmux_calls();
    std::fs::write(session_temp_path(&h.tmux, "host_kind"), "herdr").unwrap();
    crate::services::tui_prompt_dedupe::install_herdr_execution(&h.tmux, "p8-entry");
}

/// Waits for `polls` watcher polls from now; the watcher beats only between reads, so a batch
/// appended before the first of them has been read and handled by the last.
async fn polled_since_now(h: &Harness, polls: usize) {
    for _ in 0..polls {
        let seen = h.heartbeat();
        h.until("watcher poll", |h| h.heartbeat() > seen).await;
    }
}

fn panel_kept(h: &Harness, panel: serenity::MessageId) -> bool {
    h.discord.lock().unwrap().visible.contains_key(&panel.get())
}

// A Claude status tick preserves the panel without capturing the pane when its row lapses
// during a move to Herdr.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claude_status_tick_preserves_the_panel_after_a_move_to_herdr() {
    let test = "a_claude_status_tick_preserves_the_panel_after_a_move_to_herdr";
    if !isolated_in("herdr_entry_host_tests", test, &SEPARATE_PANEL) {
        return;
    }
    let (mut h, panel) = panel_turn(BASE, &format!("{}{}", user("T1"), said(S1))).await;
    let streamed = |h: &Harness| h.row().is_some_and(|row| row.full_response.contains(S1));
    h.until("panel turn streaming on its row", streamed).await;
    let (paused, resume) = park_check_at("streaming_status_tick");
    h.append(said(S2).as_bytes());
    lapse_onto_herdr_while_parked(&h, &paused, "idle");
    resume.send(()).unwrap();
    polled_since_now(&h, 1).await;
    h.settle().await;
    assert!(
        panel_kept(&h, panel),
        "no cleanup without the turn's stop tombstone"
    );
    assert!(
        h.row().is_none(),
        "no row re-acquired from a pane tmux cannot see"
    );
    assert_eq!(h.take_tmux_calls(), Vec::<String>::new());
    h.cancel();
    h.exited("watcher exit").await;
}

/// A tool call with no assistant text, so the turn's placeholder still reads as a placeholder.
fn tool_only() -> String {
    let line = serde_json::json!({"type": "assistant", "message": {"role": "assistant",
        "content": [{"type": "tool_use", "id": "p8-4-tool", "name": "Bash",
            "input": {"command": "ls"}}]}});
    format!("{line}\n")
}

// Claude terminal preflight preserves the panel without capturing the pane when the row
// lapses during a move to Herdr. A following tool call must leave the row absent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claude_terminal_preflight_preserves_the_panel_after_a_move_to_herdr() {
    let test = "a_claude_terminal_preflight_preserves_the_panel_after_a_move_to_herdr";
    // Let terminal preflight reach the abandonment check before the status tick.
    let slow_ticks = [
        SEPARATE_PANEL[0],
        ("AGENTDESK_STATUS_INTERVAL_SECS", "3600"),
    ];
    if !isolated_in("herdr_entry_host_tests", test, &slow_ticks) {
        return;
    }
    // Per pane: (panel kept with no stop tombstone, no row re-acquired, tmux calls).
    let mut seen = Vec::new();
    for (case, pane) in [(BASE + 1, "idle"), (BASE + 4, "busy")] {
        let (paused, resume) = park_check_at("terminal_preflight");
        let (mut h, panel) = panel_turn(case, &turn("T1", S1)).await;
        lapse_onto_herdr_while_parked(&h, &paused, pane);
        resume.send(()).unwrap();
        h.drained("terminal frame").await;
        // A row-less tool call after the relayed terminal is where a busy pane re-acquires a row,
        // and with no text to relay nothing clears it again.
        h.append(tool_only().as_bytes());
        polled_since_now(&h, 3).await;
        seen.push((
            pane,
            panel_kept(&h, panel),
            h.row().is_none(),
            h.take_tmux_calls(),
        ));
        h.cancel();
        h.exited("watcher exit").await;
    }
    let none = Vec::<String>::new;
    assert_eq!(
        seen,
        [("idle", true, true, none()), ("busy", true, true, none())]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_herdr_claude_footer_waits_for_the_child_subagent_stop() {
    use crate::services::claude_tui::{activity, hook_server::HookEventKind};
    use crate::services::tui_prompt_dedupe::binding_context as binding;
    use serde_json::json;
    let test = "a_herdr_claude_footer_waits_for_the_child_subagent_stop";
    if !isolated_in("herdr_entry_host_tests", test, &[]) {
        return;
    }
    let mut h = Harness::new(BASE + 7, "").await;
    std::fs::write(session_temp_path(&h.tmux, "host_kind"), "herdr").unwrap();
    h.bind_claude_transcript();
    let nonce = std::fs::read_to_string(session_temp_path(&h.tmux, "spawn_nonce")).unwrap();
    let ctx = binding::execution_context("claude", &nonce).unwrap();
    let now = chrono::Utc::now();
    let child = std::path::Path::new(&h.path)
        .with_extension("")
        .join("subagents/agent-child-a.jsonl");
    std::fs::create_dir_all(child.parent().unwrap()).unwrap();
    let working = json!({"type":"assistant","timestamp":now,"sessionId":ctx.expected_native_session_id,
        "agentId":"child-a","isSidechain":true,"message":{"content":[{"type":"text","text":"working"}]}});
    std::fs::write(&child, format!("{working}\n")).unwrap();
    let rows = [
        json!({"type":"user","uuid":"parent-turn","timestamp":now,
            "message":{"role":"user","content":"delegate"}}),
        json!({"type":"assistant","timestamp":now,"message":{"role":"assistant","content":
            [{"type":"tool_use","id":"task-a","name":"Agent","input":{"description":"a"}}]}}),
        json!({"type":"user","timestamp":now,"message":{"content":[{"type":"tool_result",
            "tool_use_id":"task-a","content":"launched"}]},
            "toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"child-a"}}),
        json!({"type":"system","subtype":"turn_duration","timestamp":now}),
    ];
    for row in rows {
        h.append(format!("{row}\n").as_bytes());
    }
    let host = HostSnapshot::read(&h.shared, &CLAUDE, h.channel, &h.tmux).await;
    assert_eq!(host.refresh_sync(&h.tmux), WatchHost::Herdr);
    let host = std::sync::Arc::new(host);
    h.take_tmux_calls();
    let root = std::path::PathBuf::from(std::env::var_os("AGENTDESK_ROOT_DIR").unwrap());
    let tmux = h.tmux.clone();
    let pending = || {
        let (root, tmux, host) = (root.clone(), tmux.clone(), host.clone());
        let worker = std::thread::spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .on_thread_start(move || {
                    crate::services::tui_prompt_dedupe::binding_events::set_test_root(Some(&root))
                })
                .build()
                .unwrap()
                .block_on(host_gate::background_agent_pending(
                    &CLAUDE,
                    &host,
                    Some(tmux),
                ))
        });
        crate::test_support::wait::join_within(worker, crate::test_support::wait::WAIT_CAP)
    };
    let parent_done = pending();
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
        &HookEventKind::SubagentStop,
        &json!({"session_id":ctx.expected_native_session_id,"transcript_path":h.path,
            "hook_event_name":"SubagentStop","agent_id":"child-a","agent_transcript_path":child}),
        false,
    );
    let child_done = pending();
    assert_eq!(
        (parent_done, child_done, h.take_tmux_calls()),
        (true, false, Vec::<String>::new())
    );
}

//! A user stop's Escape targets only the token's own verified native input, judged at `!stop`.
use super::native_contract::running;
use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::turn_bridge::tmux_runtime::NativeStop;
use crate::services::discord::turn_bridge::tmux_runtime::stop_host::tests::unpinned_generating_turn;
use std::io::Write;

fn append(path: &std::path::Path, line: serde_json::Value) {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(file, "{line}").unwrap();
}

/// A human queued prompt as Claude records a busy paste it absorbs mid-turn.
fn queued(uuid: &str, prompt: &str) -> serde_json::Value {
    serde_json::json!({"type":"attachment","uuid":uuid,"isSidechain":false,
        "attachment":{"type":"queued_command","prompt":prompt,"commandMode":"prompt",
        "origin":{"kind":"human"},"humanTurn":true}})
}

/// Registers a busy frame in the ledger as the owner's busy paste does, before its row lands.
fn ledger(session: &str, attempt: &str, path: &std::path::Path, prompt: &str) -> String {
    let frame =
        crate::services::claude_tui::busy_inject::frame("discord", "7", "owner", attempt, prompt);
    let offset = std::fs::metadata(path).unwrap().len();
    crate::services::tui_input::human_frame::history::register(
        ("claude", session, attempt, "7"),
        path,
        offset,
        &frame,
    )
    .unwrap();
    frame
}

fn escapes(fx: &Fixture) -> usize {
    let calls = fx.take_calls();
    let escape = |call: &&String| call.starts_with("send-keys") && call.ends_with("Escape");
    calls.iter().filter(escape).count()
}

#[test]
fn all_65_busy_children_keep_their_pin_but_an_external_input_does_not() {
    let fx = Fixture::new();
    run(async {
        fx.serve(Server::Live);
        fx.pane(&running());
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = ChannelId::new(7_757_100);
        let session = "native-identity-65";
        let (token, path) = generating_turn(&fx, session);
        start(&shared, channel, &token).await;
        native_inflight_row(channel, &token, session);
        for child in 0..65 {
            let attempt = format!("busy-{child}");
            let frame = ledger(session, &attempt, &path, &format!("follow up {child}"));
            token.native_stop.register_busy_child(&attempt);
            append(&path, queued(&format!("row-{child}"), &frame));
        }
        append(&path, tool_use("tool-65"));
        for external in [false, true] {
            if external {
                let frame = ledger(session, "external", &path, "another input");
                append(&path, queued("row-external", &frame));
                append(&path, tool_use("tool-external"));
            }
            let _ = fx.take_calls();
            let result =
                begin_user_stop(&shared, &ProviderKind::Claude, channel, true, "!stop").await;
            assert!(matches!(result, CommandStop::Native(_)));
            assert_eq!(escapes(&fx), usize::from(!external), "external={external}");
            assert!(!token.cancelled.load(Ordering::Acquire));
            assert!(mailbox_holds(&shared, channel, &token).await);
            assert_eq!(tombstone(channel), None);
        }
        crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(session);
    });
}

/// Neutral and own busy rows after the pinned input keep the Escape; any other prompt, a missing
/// pin or a changed pane or file sends none and never falls back to a raw cancel.
#[test]
fn a_stop_escapes_only_the_turn_its_own_input_still_owns() {
    let fx = Fixture::new();
    run(async {
        for (n, (case, sent)) in [
            ("neutral-rows", 1),
            ("own-busy-input", 1),
            ("long-turn", 1),
            ("later-user-prompt", 0),
            ("unregistered-human-prompt", 0),
            ("busy-input-of-another-token", 0),
            ("busy-input-of-another-session", 0),
            ("no-pin", 0),
            ("respawned-pane", 0),
            ("replaced-file", 0),
        ]
        .into_iter()
        .enumerate()
        {
            fx.serve(Server::Live);
            fx.pane(&running());
            let shared = crate::services::discord::make_shared_data_for_tests();
            let channel = ChannelId::new(7_212_600 + n as u64);
            let session = format!("native-identity-{case}");
            let (token, path) = match case {
                "no-pin" => unpinned_generating_turn(&fx, &session),
                _ => generating_turn(&fx, &session),
            };
            start(&shared, channel, &token).await;
            native_inflight_row(channel, &token, &session);
            let tool = serde_json::json!({"type":"assistant","message":{"content":[
                {"type":"tool_use","id":"tool-d","name":"Bash","input":{"command":"sleep 60"}}]}});
            append(&path, tool);
            match case {
                "neutral-rows" => {
                    append(
                        &path,
                        serde_json::json!({"type":"user","isMeta":true,"message":{"content":"meta"}}),
                    );
                    append(
                        &path,
                        serde_json::json!({"type":"user","isSidechain":true,"uuid":"side",
                            "message":{"role":"user","content":"subagent prompt"}}),
                    );
                    let mut notice =
                        queued("notice", "<task-notification>done</task-notification>");
                    notice["attachment"]["commandMode"] = "task-notification".into();
                    append(&path, notice);
                }
                "own-busy-input" => {
                    let frame = ledger(&session, "busy-own", &path, "follow up");
                    token.native_stop.register_busy_child("busy-own");
                    append(&path, queued("row-own", &frame));
                }
                "long-turn" => append(
                    &path,
                    serde_json::json!({"type":"assistant","message":{"content":[
                        {"type":"text","text":"x".repeat(300_000)}]}}),
                ),
                "later-user-prompt" => append(
                    &path,
                    serde_json::json!({"type":"user","uuid":"later","sessionId":"fixture-sid",
                        "message":{"role":"user","content":"typed into the pane"}}),
                ),
                "unregistered-human-prompt" => append(&path, queued("row-typed", "typed")),
                "busy-input-of-another-token" => {
                    let frame = ledger(&session, "busy-other", &path, "follow up");
                    append(&path, queued("row-other", &frame));
                }
                "busy-input-of-another-session" => {
                    let frame = ledger("another-session", "busy-elsewhere", &path, "follow up");
                    token.native_stop.register_busy_child("busy-elsewhere");
                    append(&path, queued("row-elsewhere", &frame));
                }
                "respawned-pane" => std::fs::write(
                    crate::services::tmux_common::session_temp_path(&session, "spawn_nonce"),
                    "another-pane",
                )
                .unwrap(),
                "replaced-file" => {
                    let replacement = path.with_extension("replacement");
                    std::fs::copy(&path, &replacement).unwrap();
                    std::fs::rename(replacement, &path).unwrap();
                }
                _ => {}
            }
            // Claude keeps generating after each judged row, as the running pane shows.
            append(
                &path,
                serde_json::json!({"type":"assistant","message":{"content":[
                    {"type":"tool_use","id":"tool-e","name":"Bash","input":{"command":"sleep 60"}}]}}),
            );
            let _ = fx.take_calls();
            let result =
                begin_user_stop(&shared, &ProviderKind::Claude, channel, true, "!stop").await;
            assert!(matches!(result, CommandStop::Native(_)), "{case}");
            assert_eq!(escapes(&fx), sent, "{case}");
            assert!(
                !token.cancelled.load(Ordering::Acquire),
                "{case}: no raw cancel"
            );
            assert!(mailbox_holds(&shared, channel, &token).await, "{case}");
            assert_eq!(tombstone(channel), None, "{case}");
            crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&session);
        }
    });
}

fn tool_use(id: &str) -> serde_json::Value {
    serde_json::json!({"type":"assistant","message":{"content":[
        {"type":"tool_use","id":id,"name":"Bash","input":{"command":"sleep 60"}}]}})
}

/// An acknowledged Escape alone publishes no stop; the pinned turn's own end does.
async fn stops_at_its_own_end(stop: &NativeStop, path: &std::path::Path, case: &str) {
    let early = tokio::time::timeout(std::time::Duration::from_millis(200), stop.finish()).await;
    assert!(
        early.is_err(),
        "{case}: an acknowledged Escape publishes nothing"
    );
    append(
        path,
        serde_json::json!({"type":"system","subtype":"turn_duration"}),
    );
    assert!(
        stop.finish().await.token.is_some(),
        "{case}: the turn's end publishes the stop"
    );
}

fn bind_pane(session: &str, path: &std::path::Path) {
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
        session,
        crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: None,
            last_offset: 0,
            relay_last_offset: None,
        },
    );
}

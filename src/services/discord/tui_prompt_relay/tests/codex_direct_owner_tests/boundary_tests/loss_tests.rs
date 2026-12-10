//! Codex direct answers that end around another source's signal: a Stop hook ahead of the
//! rollout terminal, a turn Codex queued behind a `!cmd` shell turn, a steer into a Discord turn.
use super::*;

fn event_line(payload: serde_json::Value) -> String {
    rollout_line(serde_json::json!({"type": "event_msg", "payload": payload}))
}

/// A user record of `turn` as codex-cli 0.160 writes it, its items all of `kind`.
fn user_line_of_kind(text: &str, turn: &str, kind: &str) -> String {
    rollout_line(serde_json::json!({"type": "response_item", "payload": {
        "type": "message", "role": "user", "content": [{"type": "input_text", "text": text}],
        "internal_chat_message_metadata_passthrough": {
            "turn_id": turn, "content_item_kinds": [kind]}}}))
}

/// A direct input's turn with its prompt, the tail reading at the rollout end, its anchor.
async fn claimed_turn(fx: &mut Fixture, t1: &str) -> u64 {
    if fx.automatic {
        fx.append(&(model_opening(t1, PROMPT) + &item_completed_line_for(t1)));
        fx.send_hook(PROMPT, t1);
        assert!(
            wait_for(Duration::from_secs(5), || fx.codex.row().is_some()).await,
            "automatic A claim"
        );
    } else {
        let first = fx.hook(PROMPT, t1).await;
        fx.append(&(model_opening(t1, PROMPT) + &item_completed_line_for(t1)));
        super::super::super::super::relay_observed_prompt(&fx.shared, first).await;
    }
    let anchor = fx.codex.row().expect("claim").user_msg_id;
    fx.append(&rollout_line(
        serde_json::json!({"type": "response_item", "payload": {
        "type": "message", "role": "assistant",
        "content": [{"type": "output_text", "text": RESPONSE}]}}),
    ));
    assert!(
        wait_for(Duration::from_secs(10), || tail_starts(fx.codex.channel)
            == 1)
        .await,
        "no tail"
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    anchor
}

fn model_opening(turn: &str, prompt: &str) -> String {
    event_line(serde_json::json!({"type": "task_started", "turn_id": turn, "root_turn_id": turn}))
        + &rollout_line(serde_json::json!({"type": "turn_context", "payload": {
            "turn_id": turn, "sandbox_policy": {"type": "danger-full-access"}}}))
        + &user_line_of_kind(prompt, turn, "user.text")
}

/// The Stop hook lands before its turn's `task_complete` record: the answer still reaches its
/// anchor once the record is read, and the turn ends cleanly.
#[test]
fn codex_direct_answer_survives_a_stop_hook_ahead_of_task_complete() {
    run(|root| {
        Box::pin(async move {
            let _live_pane = live_pane_tmux(&root);
            let tmux = "AgentDesk-codex-6708-early-stop";
            let mut fx = Fixture::start(&root, 5_706_810, tmux).await;
            let t1 = turn(1);
            let anchor = claimed_turn(&mut fx, &t1).await;
            publish_stop(tmux, &t1);
            tokio::time::sleep(Duration::from_secs(1)).await;
            fx.append(&event_line(serde_json::json!({"type": "task_complete",
                "turn_id": t1, "last_agent_message": RESPONSE})));
            assert!(
                fx.delivered(RESPONSE).await,
                "answer never reached Discord: {:?}",
                fx.requests.lock().unwrap()
            );
            tokio::time::sleep(Duration::from_secs(2)).await;
            fx.assert_answer(RESPONSE, anchor);
            assert_eq!(receipt_anchors(fx.codex.channel), vec![anchor]);
            assert_eq!(tail_starts(fx.codex.channel), 1);
            fx.assert_released().await;
            fx.finish();
        })
    });
}

fn timestamped(records: &str, at: chrono::DateTime<chrono::Utc>) -> String {
    records
        .lines()
        .map(|line| {
            let mut record: serde_json::Value = serde_json::from_str(line).unwrap();
            record["timestamp"] =
                serde_json::json!(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
            rollout_line(record)
        })
        .collect()
}

/// B is observed while A still owns its reader; both native boundaries arrive in one append.
#[test]
fn codex_model_turn_queued_eight_ms_after_completion_delivers_both_answers() {
    run(|root| {
        Box::pin(async move {
            let _pane = live_pane_tmux(&root);
            let mut fx = Fixture::start(&root, 5_845_241, "AgentDesk-codex-5845-model-next").await;
            let (a, b) = (turn(1), turn(2));
            let anchor_a = claimed_turn(&mut fx, &a).await;
            let next = fx.hook(PROMPT2, &b).await;
            assert!(!next.steer_echo);
            assert_eq!(fx.codex.row().unwrap().user_msg_id, anchor_a);
            super::super::super::super::relay_observed_prompt(&fx.shared, next).await;
            let pending = fx.pending_starts();
            assert_eq!(
                pending.len(),
                1,
                "B waits before A is released: {pending:?}"
            );
            let anchor_b = pending[0].1;
            let completed = chrono::Utc::now();
            fx.append(
                &(timestamped(
                    &event_line(serde_json::json!({"type": "task_complete",
            "turn_id": a, "last_agent_message": RESPONSE})),
                    completed,
                ) + &timestamped(
                    &(model_opening(&b, PROMPT2)
                        + &item_completed_line_for(&b)
                        + &answer_for(&b, RESPONSE2)),
                    completed + chrono::Duration::milliseconds(8),
                )),
            );
            assert!(
                wait_for(Duration::from_secs(20), || fx.codex.row().is_some_and(
                    |row| {
                        row.full_response == RESPONSE
                            && row.requires_pinned_terminal_recovery()
                            && !row.terminal_delivery_committed
                    }
                ))
                .await,
                "A's answer stays retained for recovery: {:?}",
                fx.codex.row()
            );
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(
                fx.sent(RESPONSE).is_empty() && fx.sent(RESPONSE2).is_empty(),
                "the live bridge posts no TUI body: {:?}",
                fx.requests.lock().unwrap()
            );
            let retained = fx.codex.row().expect("A's row is retained");
            assert_eq!(retained.user_msg_id, anchor_a);
            assert_eq!(retained.full_response, RESPONSE);
            assert_eq!(
                fx.pending_starts(),
                vec![(PROMPT2.to_string(), anchor_b)],
                "B waits behind A without loss"
            );
            assert!(receipt_anchors(fx.codex.channel).is_empty());
            fx.finish();
        })
    });
}

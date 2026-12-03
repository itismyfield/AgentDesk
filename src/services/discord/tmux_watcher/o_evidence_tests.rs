pub(super) use super::fixture_test_support::flush_dlq_tasks;
use super::fixture_test_support::{EvidenceFrame, plan};
use super::*;
use crate::services::discord::inflight::{
    InflightTurnIdentity, load_inflight_state, save_inflight_state,
};
use crate::services::discord::outbound::o_delivery_evidence::tests::{
    Fixture, bounded, force_seam_stall,
};
use std::sync::atomic::Ordering;

#[tokio::test(flavor = "current_thread")]
async fn i7441b_actual_o_terminal_denials_and_true_orphans_pg() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "i7441b_terminal",
        "O terminal coverage",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    for (provider_index, provider) in [ProviderKind::Claude, ProviderKind::Codex]
        .into_iter()
        .enumerate()
    {
        for denial in 0..3 {
            for delivered in [true, false] {
                let mut f = Fixture::new(
                    744120 + provider_index as u64 * 100 + denial * 2 + u64::from(delivered),
                    provider.clone(),
                    &["preserved tail"],
                )
                .await;
                let kind = if provider == ProviderKind::Claude {
                    crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui
                } else {
                    crate::services::agent_protocol::RuntimeHandoffKind::CodexTui
                };
                let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
                    f.row.channel_id,
                    kind,
                )]);
                let (http, _http) = f.http().await;
                let shared = crate::services::discord::make_shared_data_for_tests_with_storage(
                    Some(pool.clone()),
                );
                save_inflight_state(&f.row).unwrap();
                let before = match denial {
                    0 => {
                        crate::services::discord::inflight::clear_inflight_state_for_captured_episode(
                        &provider,
                        f.row.channel_id,
                        &InflightTurnIdentity::from_state(&f.row),
                        f.row.turn_nonce.as_deref(),
                    );
                        assert!(load_inflight_state(&provider, f.row.channel_id).is_none());
                        None
                    }
                    1 => {
                        let mut b = f.row.clone();
                        b.turn_start_offset = Some(f.row.last_offset + 1);
                        save_inflight_state(&b).unwrap();
                        Some(b)
                    }
                    _ => {
                        let mut b = f.row.clone();
                        b.turn_nonce = Some("successor".into());
                        b.relay_owner_kind =
                            crate::services::discord::inflight::RelayOwnerKind::Watcher;
                        save_inflight_state(&b).unwrap();
                        Some(b)
                    }
                };
                if !delivered {
                    f.port.messages.lock().unwrap()[0].content = "wrong payload".into();
                }
                let frontier = shared
                    .tmux_relay_coord(ChannelId::new(f.row.channel_id))
                    .confirmed_end_offset
                    .load(Ordering::Acquire);
                plan(&f, &shared, &http, before, None, &mut None, false, (0, 0)).await;
                assert_eq!(
                    shared
                        .tmux_relay_coord(ChannelId::new(f.row.channel_id))
                        .confirmed_end_offset
                        .load(Ordering::Acquire),
                    frontier
                );
                let rows: Vec<(String, String)> =
                    tokio::time::timeout(std::time::Duration::from_secs(2), async {
                        loop {
                            let rows = sqlx::query_as(
                                "SELECT content,reason FROM relay_dead_letter WHERE channel_id=$1",
                            )
                            .bind(f.row.channel_id.to_string())
                            .fetch_all(&pool)
                            .await
                            .unwrap();
                            if delivered || !rows.is_empty() {
                                break rows;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        }
                    })
                    .await
                    .expect("DLQ must contain the preserved orphan tail");
                assert_eq!(rows.len(), usize::from(!delivered));
                if delivered {
                    assert!(f.get_calls.load(Ordering::SeqCst) > 0, "exact GET must run");
                }
                if !delivered {
                    assert_eq!(rows[0].0, f.body);
                    assert!(rows[0].1.contains(
                        [
                            "no_inflight_row",
                            "turn_start_outside_frame",
                            "turn_nonce_mismatch"
                        ][denial as usize]
                    ));
                }
                assert_eq!(f.writer.store().ledger().violation(), None);
            }
        }
    }
    pool.close().await;
    db.drop().await;
}

pub(in crate::services::discord) async fn assert_receipted_fixture_suppressed(
    f: &Fixture,
    pool: &sqlx::PgPool,
) {
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        f.row.channel_id,
        f.row.runtime_kind.unwrap(),
    )]);
    let (http, _http_guard) = f.http().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    for denial in 0..3 {
        let provider = f.row.provider_kind().unwrap();
        save_inflight_state(&f.row).unwrap();
        let before = if denial == 0 {
            crate::services::discord::inflight::clear_inflight_state_for_captured_episode(
                &provider,
                f.row.channel_id,
                &InflightTurnIdentity::from_state(&f.row),
                f.row.turn_nonce.as_deref(),
            );
            assert!(load_inflight_state(&provider, f.row.channel_id).is_none());
            None
        } else {
            let mut b = f.row.clone();
            if denial == 1 {
                b.turn_start_offset = Some(f.row.last_offset + 1);
            } else {
                b.turn_nonce = Some("next input".into());
                b.relay_owner_kind = crate::services::discord::inflight::RelayOwnerKind::Watcher;
            }
            save_inflight_state(&b).unwrap();
            Some(b)
        };
        let reads = f.get_calls.load(Ordering::SeqCst);
        plan(
            f,
            &shared,
            &http,
            before,
            None,
            &mut None,
            false,
            (
                f.row.turn_start_offset.unwrap_or(0),
                f.row.turn_start_offset.unwrap_or(0),
            ),
        )
        .await;
        assert!(f.get_calls.load(Ordering::SeqCst) > reads);
    }

    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM relay_dead_letter WHERE channel_id=$1")
            .bind(f.row.channel_id.to_string())
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        count, 0,
        "shared receipt must reach the production terminal seam"
    );
}

#[tokio::test]
async fn i7441b_watcher_delegated_capture_survives_foreign_row_clear() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let f = Fixture::new(744183, ProviderKind::Claude, &["whole prefix. ", "tail"]).await;
    let (http, _guard) = f.http().await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        f.row.channel_id,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    let mut b = f.row.clone();
    b.user_msg_id += 99;
    b.turn_nonce = Some("B".into());
    save_inflight_state(&b).unwrap();
    let identity = InflightTurnIdentity::from_state(&f.row);
    let mut generation = None;
    super::o_delegated_arm::consume_delegated_terminal(super::o_delegated_arm::DelegatedTerminal {
        http: &http,
        shared: &shared,
        provider: &ProviderKind::Claude,
        channel_id: ChannelId::new(f.row.channel_id),
        tmux_session_name: f.row.tmux_session_name.as_deref().unwrap(),
        placeholder_msg_id: None,
        inflight_before_relay: Some(&f.row),
        inflight_identity_before_relay: Some(&identity),
        consumed_end: f.row.last_offset,
        response_sent_offset: f.body.len(),
        last_edit_text: &f.body,
        turn_data_start_offset: 0,
        observed_generation_mtime_ns: &mut generation,
        task_card: None,
    })
    .await
    .unwrap();
    crate::services::discord::outbound::completed_turn_ledger::o_pending::project(
        &shared,
        &ProviderKind::Claude,
        f.row.channel_id,
    )
    .await;
    let ids = crate::services::discord::outbound::completed_turn_ledger::settled_user_msg_ids(
        &ProviderKind::Claude,
        f.row.channel_id,
    );
    assert!(ids.contains(&f.row.user_msg_id));
    assert!(!ids.contains(&b.user_msg_id));
    assert_eq!(
        load_inflight_state(&ProviderKind::Claude, f.row.channel_id)
            .unwrap()
            .turn_nonce,
        b.turn_nonce
    );
}

/// Records Claude writes after an injected turn's Stop hook summary; none carries a body.
fn append_after_stop_hook(f: &mut Fixture) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&f.source.path)
        .unwrap();
    for record in [
        serde_json::json!({"type":"system","subtype":"turn_duration","durationMs":1200}),
        serde_json::json!({"type":"attachment","attachment":{"type":"queued_command"}}),
        serde_json::json!({"type":"last-prompt","lastPrompt":"monitor"}),
    ] {
        let line = format!("{record}\n");
        file.write_all(line.as_bytes()).unwrap();
        f.row.last_offset += line.len() as u64;
    }
}

async fn residual_frame(replayed: bool, delivered: bool, large: bool) {
    residual_frame_with_duration(replayed, delivered, large, false).await;
}

async fn residual_frame_with_duration(
    replayed: bool,
    delivered: bool,
    large: bool,
    duration: bool,
) {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "i7441r_large_frame",
        "long terminal evidence frame",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let mut f = Fixture::continued_frame(
        744500
            + u64::from(replayed)
            + 2 * u64::from(delivered)
            + 4 * u64::from(large)
            + 8 * u64::from(duration),
        large,
        duration,
    )
    .await;
    assert_eq!(f.port.messages.lock().unwrap().len(), 2);
    append_after_stop_hook(&mut f);
    let raw = std::fs::read(&f.source.path).unwrap();
    let turn_start = f.row.turn_start_offset.unwrap();
    let start_after_prompt = turn_start
        + raw[turn_start as usize..]
            .iter()
            .position(|b| *b == b'\n')
            .unwrap() as u64
        + 1;
    let mut buffer = String::from_utf8(raw[start_after_prompt as usize..].to_vec()).unwrap();
    let mut parsed = String::new();
    let outcome = crate::services::discord::tmux::process_watcher_lines_for_turn(
        &mut buffer,
        &mut crate::services::session_backend::StreamLineState::new(),
        &mut parsed,
        &mut WatcherToolState::new(),
        Some(start_after_prompt),
        Some(turn_start),
    );
    assert!(outcome.soft_terminal_candidate && !outcome.found_result);
    assert_eq!(
        parsed, f.body,
        "the watcher includes the late body after the soft Stop hint"
    );
    let tail = if replayed {
        let tail = format!(
            "{}\n",
            serde_json::json!({"type":"user","uuid":"next-turn","message":{"content":"next input"}})
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(&f.source.path)
            .unwrap()
            .write_all(tail.as_bytes())
            .unwrap();
        tail
    } else {
        String::new()
    };
    let batch_start = if replayed {
        f.row.last_offset + tail.len() as u64
    } else {
        start_after_prompt
    };
    let mut before = f.row.clone();
    before.turn_start_offset = Some(turn_start);
    save_inflight_state(&before).unwrap();
    let authority = watcher_soft_terminal_has_turn_authority(
        Some(&before),
        f.row.tmux_session_name.as_deref().unwrap(),
        batch_start,
        before.turn_nonce.as_deref(),
    );
    assert_eq!(
        authority
            .authorize_pre_relay_inflight(Some(&before), f.row.last_offset + tail.len() as u64),
        Err(SoftTerminalAuthorityDenial::TurnStartOutsideFrame)
    );
    assert_eq!(
        f.row.last_offset - start_after_prompt > 2 * 1024 * 1024,
        large
    );
    if !delivered {
        if replayed && !duration {
            f.port.messages.lock().unwrap().clear();
        } else {
            let mut messages = f.port.messages.lock().unwrap();
            let missing = messages.pop().unwrap();
            assert!(missing.content.contains("monitor followup"));
            assert_eq!(messages.len(), 1);
            assert!(messages[0].content.contains("background task finished."));
        }
    }
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        f.row.channel_id,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    let (http, _http_guard) = f.http().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let reads = f.get_calls.load(Ordering::SeqCst);
    plan(
        &f,
        &shared,
        &http,
        Some(before),
        None,
        &mut None,
        false,
        EvidenceFrame {
            turn_start: if replayed {
                turn_start
            } else {
                start_after_prompt
            },
            batch_start,
            tail,
            ..EvidenceFrame::from((0, 0))
        },
    )
    .await;
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT content, reason FROM relay_dead_letter WHERE channel_id=$1")
            .bind(f.row.channel_id.to_string())
            .fetch_all(&pool)
            .await
            .unwrap();
    eprintln!(
        "RESIDUAL replayed={replayed} delivered={delivered} large={large} duration={duration} frame_bytes={} jsonl_start={batch_start} jsonl_end={} rows={} gets={}",
        f.row.last_offset - start_after_prompt,
        f.row.last_offset,
        rows.len(),
        f.get_calls.load(Ordering::SeqCst) - reads
    );
    if delivered {
        assert!(
            rows.is_empty(),
            "already posted body was recorded: {rows:?}"
        );
        assert!(f.get_calls.load(Ordering::SeqCst) > reads);
    } else {
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, f.body);
        assert!(rows[0].1.contains("denial=turn_start_outside_frame"));
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn i7441r_restart_replay_posted_large_frame_has_no_dead_letter_pg() {
    residual_frame(true, true, true).await;
}

#[tokio::test(flavor = "current_thread")]
async fn i7441r_unposted_large_frames_remain_recorded_pg() {
    for large in [true, false] {
        residual_frame(true, false, large).await;
        residual_frame(false, false, large).await;
    }
}


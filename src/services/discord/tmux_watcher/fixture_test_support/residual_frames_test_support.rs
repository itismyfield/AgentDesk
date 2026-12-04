use std::io::Write;

use super::*;
use crate::config::{TestEnvVarGuard, TestRuntimeRootGuard, test_env_lock};
use crate::dispatch::test_support::DispatchPostgresTestDb;
use crate::services::discord::inflight::save_inflight_state_create_new;

/// Records Claude writes after an injected turn's Stop hook summary; none carries a body.
pub(in super::super) fn append_after_stop_hook(f: &mut Fixture) {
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

pub(in super::super) async fn residual_frame(replayed: bool, delivered: bool, large: bool) {
    residual_frame_with_duration(replayed, delivered, large, false).await;
}

pub(in super::super) async fn residual_frame_with_duration(
    replayed: bool,
    delivered: bool,
    large: bool,
    duration: bool,
) {
    let _root = TestRuntimeRootGuard::new();
    with_pool(async |pool| {
        residual_frame_case(pool, replayed, delivered, large, duration).await;
    })
    .await;
}

pub(in super::super) async fn unposted_residual_frames() {
    // Take the environment lock before the database lifecycle lock, including between cases.
    let _environment = test_env_lock::acquire_shared_test_env_lock();
    with_pool(async |pool| {
        for (large, replayed) in [(true, true), (true, false), (false, true), (false, false)] {
            let root = tempfile::tempdir().unwrap();
            let _root = TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                root.path(),
            );
            residual_frame_case(pool, replayed, false, large, false).await;
        }
    })
    .await;
}

async fn with_pool(run: impl AsyncFnOnce(&sqlx::PgPool)) {
    let db =
        DispatchPostgresTestDb::create("i7441r_large_frame", "long terminal evidence frame").await;
    let pool = db.connect_and_migrate().await;
    run(&pool).await;
    pool.close().await;
    db.drop().await;
}

async fn residual_frame_case(
    pool: &sqlx::PgPool,
    replayed: bool,
    delivered: bool,
    large: bool,
    duration: bool,
) {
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
    save_inflight_state_create_new(&before).unwrap();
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
            .fetch_all(pool)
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
}

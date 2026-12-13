//! Actual restart scan: a durable hold preserves the episode while delivering its saved debt.

use std::sync::Arc;

use crate::services::discord::inflight;
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::{self as serenity, MessageId};

#[path = "replay_hold_tests/routine_presentation_tests.rs"]
mod routine_presentation_tests;

use crate::services::discord::catch_up::classification_order_tests::i7441_tests::assert_aged_delivery_settled;
use crate::services::discord::host_teardown_fixture_test_host::shared_on;
use crate::services::discord::host_teardown_gate::test_support::{Stored, channel_key, seed};
use crate::services::discord::outbound::{
    completed_turn_ledger, o_delivery_evidence::tests::Fixture,
    restart_report_types::RestartReportContext,
};
use crate::services::discord::recovery_engine::o_cut_recorder;
use crate::services::discord::recovery_engine::restore_inflight;
use crate::services::discord::recovery_engine::restore_inflight_turns;
use crate::services::discord::replay_policy::activation::test_activation;
use crate::services::discord::restart_report;
use crate::services::session_host::test_support::{InjectedLivenessGuard, InjectedPresenceGuard};
use crate::services::session_host::{HostLiveness, HostPresence, HostSessionRef};
use crate::services::tui_o::cutover::test_override::force_channels;
use poise::serenity_prelude::ChannelId;

async fn fixture() -> (crate::db::test_postgres_db::TestPostgresDb, sqlx::PgPool) {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let version: String = sqlx::query_scalar("SELECT version()")
        .fetch_one(&pool)
        .await
        .expect("actual PostgreSQL must answer");
    eprintln!("replay restore real-PG fixture: {version}");
    (db, pool)
}

async fn receipt(
    pool: &sqlx::PgPool,
    state: &inflight::InflightTurnState,
    disposition: &str,
) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO intake_outbox (target_instance_id, forwarded_by_instance_id, channel_id,
             user_msg_id, request_owner_id, user_text, turn_kind, agent_id, provider, status,
             replay_only, replay_disposition, replay_source_message_ids, replay_episode_nonce,
             replay_hold_reason, replay_preserved)
         VALUES ('worker', 'leader', $1, $2, '7', $3, 'standard', 'agent', 'claude', 'unknown',
             TRUE, $4, $5, $6, 'activity observed', $7) RETURNING id",
    )
    .bind(state.channel_id.to_string())
    .bind(state.user_msg_id.to_string())
    .bind(&state.user_text)
    .bind(disposition)
    .bind(vec![state.user_msg_id.to_string()])
    .bind(&state.turn_nonce)
    .bind(serde_json::json!({"body": state.full_response}))
    .fetch_one(pool)
    .await
    .expect("seed durable receipt on actual postgres")
}

fn row(channel: u64, name: String) -> inflight::InflightTurnState {
    let mut state = inflight::InflightTurnState::new(
        ProviderKind::Claude,
        channel,
        None,
        7,
        channel + 1,
        channel + 2,
        "original user request".into(),
        Some("original-provider-session".into()),
        Some(name),
        None,
        None,
        321,
    );
    state.full_response =
        "already published prefix\ncurrent anchor prefix\nsaved partial result".into();
    state.response_sent_offset = "already published prefix\n".len();
    state.current_msg_len = "current anchor prefix\n".len();
    state.streaming_rollover_frozen_msg_ids = vec![channel + 3, channel + 4];
    state.any_tool_used = true;
    state.born_generation = 0;
    state
}

#[tokio::test]
async fn replay_hold_restore_delivers_debt_without_finalizing_or_readopting_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let (db, pool) = fixture().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let mut originals = Vec::new();
    let mut probes = Vec::new();
    let transcripts = tempfile::tempdir().unwrap();
    for (n, (disposition, projected)) in [
        ("withheld", true),
        ("started_unclassified", true),
        ("startup_failed_no_effect", true),
        ("withheld", false),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 1_479_671_301_387_170_000 + n as u64;
        let name = provider.build_tmux_session_name(&format!("replay-held-{n}"));
        let key = channel_key(&shared, &name);
        seed(&pool, &key, &name, channel, Stored::Legacy).await;
        probes.push((
            InjectedLivenessGuard::set(HostSessionRef::tmux(&name), HostLiveness::DeadOrAbsent),
            InjectedPresenceGuard::set(HostSessionRef::tmux(&name), HostPresence::Missing),
        ));
        let mut state = row(channel, name);
        let output = transcripts.path().join(format!("{n}.jsonl"));
        std::fs::write(
            &output,
            "{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"saved partial result\"}\n",
        )
        .unwrap();
        state.output_path = Some(output.display().to_string());
        let mut receipt_state = state.clone();
        if !projected {
            receipt_state.user_msg_id = channel + 11;
            state.source_message_ids.push(receipt_state.user_msg_id);
        }
        let id = receipt(&pool, &receipt_state, disposition).await;
        state.replay_receipt_id = projected.then_some(id);
        inflight::save_inflight_state_create_new(&state).unwrap();
        originals.push((state, id, disposition));
    }
    let discord = o_cut_recorder::start(originals[0].0.channel_id).await;
    for (original, ..) in &originals {
        crate::services::discord::http::edit_channel_message(
            &discord.http,
            ChannelId::new(original.channel_id),
            MessageId::new(original.current_msg_id),
            "current anchor prefix\n",
        )
        .await
        .unwrap();
    }

    restore_inflight_turns(&discord.http, &shared, &provider).await;

    for (original, id, disposition) in &originals {
        let state = inflight::load_inflight_state(&provider, original.channel_id)
            .expect("held episode must remain after body delivery");
        if *disposition != "withheld" {
            assert_eq!(state.response_sent_offset, original.response_sent_offset);
            assert!(!state.terminal_delivery_completed());
            assert_eq!(state.user_text, original.user_text);
            let kept: (String, serde_json::Value) = sqlx::query_as(
                "SELECT replay_disposition,replay_preserved FROM intake_outbox WHERE id=$1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(
                kept,
                (
                    disposition.to_string(),
                    serde_json::json!({"body": original.full_response})
                )
            );
            continue;
        }
        assert!(state.replay_rerun_blocked());
        assert_eq!(state.replay_receipt_id, Some(*id));
        assert_eq!(state.full_response, original.full_response);
        assert_eq!(state.user_text, original.user_text);
        assert_eq!(state.session_id, original.session_id);
        assert_eq!(state.output_path, original.output_path);
        assert_eq!(state.tmux_session_name, original.tmux_session_name);
        assert_eq!(state.input_fifo_path, original.input_fifo_path);
        assert_eq!(state.turn_nonce, original.turn_nonce);
        assert_eq!(
            state.streaming_rollover_frozen_msg_ids,
            original.streaming_rollover_frozen_msg_ids
        );
        assert_eq!(state.last_offset, original.last_offset);
        assert!(state.any_tool_used);
        assert!(
            state.terminal_delivery_completed(),
            "saved suffix should reach Discord"
        );
        assert_eq!(state.response_sent_offset, state.full_response.len());
        assert!(
            !shared
                .core
                .lock()
                .await
                .sessions
                .contains_key(&ChannelId::new(original.channel_id))
        );
        assert!(
            !shared
                .tmux_watchers
                .contains_key(&ChannelId::new(original.channel_id))
        );
        let durable: (String, String, serde_json::Value) = sqlx::query_as(
            "SELECT replay_disposition, user_text, replay_preserved FROM intake_outbox WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(durable.0, *disposition);
        assert_eq!(durable.1, original.user_text);
        assert_eq!(durable.2["body"], original.full_response);
    }
    let delivered = discord.contents();
    assert_eq!(
        delivered
            .iter()
            .filter(|body| body.contains("saved partial result"))
            .count(),
        2
    );
    assert!(
        delivered
            .iter()
            .filter(|body| body.contains("saved partial result"))
            .all(|body| body.contains("current anchor prefix"))
    );
    assert!(
        delivered
            .iter()
            .all(|body| !body.contains("already published prefix"))
    );
    let sends = delivered.len();
    restore_inflight_turns(&discord.http, &shared, &provider).await;
    assert_eq!(
        discord.contents().len(),
        sends,
        "delivery receipt prevents another body send"
    );
    drop(probes);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn replay_hold_restore_missing_receipt_keeps_request_and_frozen_state_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let (db, pool) = fixture().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let mut original = row(1_479_671_301_387_171_000, "missing-receipt".into());
    original.replay_receipt_id = Some(i64::MAX);
    original.response_sent_offset = original.full_response.len();
    inflight::save_inflight_state_create_new(&original).unwrap();
    let path = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &provider,
        original.channel_id,
    );
    let before = std::fs::read(&path).unwrap();
    let discord = o_cut_recorder::start(original.channel_id).await;

    restore_inflight_turns(&discord.http, &shared, &provider).await;

    let state = inflight::load_inflight_state(&provider, original.channel_id)
        .expect("missing authority must keep debt");
    assert!(state.replay_hold_reasons.is_empty());
    assert_eq!(state.replay_receipt_id, original.replay_receipt_id);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(state.full_response, original.full_response);
    assert_eq!(state.user_text, original.user_text);
    assert_eq!(state.session_id, original.session_id);
    assert_eq!(
        state.streaming_rollover_frozen_msg_ids,
        original.streaming_rollover_frozen_msg_ids
    );
    assert_eq!(state.response_sent_offset, original.response_sent_offset);
    assert!(!state.terminal_delivery_completed());
    assert!(discord.contents().is_empty());
    assert!(shared.core.lock().await.sessions.is_empty());
    assert_eq!(shared.tmux_watchers.len(), 0);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn replay_hold_restore_failed_delivery_retains_the_original_debt_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let (db, pool) = fixture().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let mut original = row(1_479_671_301_387_172_000, "failed-held-delivery".into());
    original.replay_receipt_id = Some(receipt(&pool, &original, "withheld").await);
    inflight::save_inflight_state_create_new(&original).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build(),
    );
    let app = axum::Router::new().fallback(axum::routing::any(|| async {
        (
            axum::http::StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({"message":"Missing Permissions","code":50013})),
        )
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    restore_inflight_turns(&http, &shared, &provider).await;

    let state = inflight::load_inflight_state(&provider, original.channel_id)
        .expect("failed relay keeps debt");
    assert!(state.replay_rerun_blocked());
    assert_eq!(state.full_response, original.full_response);
    assert_eq!(state.user_text, original.user_text);
    assert_eq!(state.session_id, original.session_id);
    assert_eq!(
        state.streaming_rollover_frozen_msg_ids,
        original.streaming_rollover_frozen_msg_ids
    );
    assert_eq!(state.response_sent_offset, original.response_sent_offset);
    assert!(!state.terminal_delivery_completed());
    assert!(state.recovery_relay_attempts > original.recovery_relay_attempts);
    assert!(shared.core.lock().await.sessions.is_empty());
    assert_eq!(shared.tmux_watchers.len(), 0);
    server.abort();
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn replay_hold_restore_projected_read_errors_keep_bytes_until_authority_recovers_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let (db, pool) = fixture().await;
    let provider = ProviderKind::Claude;
    let shared = shared_on(&pool).await;
    let closed = sqlx::PgPool::connect(&db.database_url).await.unwrap();
    closed.close().await;
    let unavailable = [
        shared_on(&closed).await,
        crate::services::discord::make_shared_data_for_tests_with_storage(None),
    ];
    let mut rows = Vec::new();
    let mut probes = Vec::new();
    for n in 0..2 {
        let channel = 1_479_671_301_387_179_000 + n;
        let name = provider.build_tmux_session_name(&format!("replay-projected-read-error-{n}"));
        seed(
            &pool,
            &channel_key(&shared, &name),
            &name,
            channel,
            Stored::Legacy,
        )
        .await;
        probes.push((
            InjectedLivenessGuard::set(HostSessionRef::tmux(&name), HostLiveness::DeadOrAbsent),
            InjectedPresenceGuard::set(HostSessionRef::tmux(&name), HostPresence::Missing),
        ));
        let mut original = row(channel, name);
        original.replay_receipt_id =
            Some(receipt(&pool, &original, "registered_not_started").await);
        inflight::save_inflight_state_create_new(&original).unwrap();
        let path = inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &provider,
            channel,
        );
        let bytes = std::fs::read(&path).unwrap();
        rows.push((original, path, bytes));
    }
    let discord = o_cut_recorder::start(rows[0].0.channel_id).await;
    for unavailable in unavailable {
        unavailable.settings.write().await.provider = provider.clone();
        restore_inflight_turns(&discord.http, &unavailable, &provider).await;
        for (original, path, bytes) in &rows {
            let kept = inflight::load_inflight_state(&provider, original.channel_id).unwrap();
            assert_eq!(kept.replay_receipt_id, original.replay_receipt_id);
            assert!(kept.replay_hold_reasons.is_empty());
            assert_eq!(&std::fs::read(path).unwrap(), bytes);
        }
        assert!(discord.contents().is_empty());
        assert!(unavailable.core.lock().await.sessions.is_empty());
        assert_eq!(unavailable.tmux_watchers.len(), 0);
    }
    restore_inflight_turns(&discord.http, &shared, &provider).await;
    for (original, ..) in rows {
        assert!(inflight::load_inflight_state(&provider, original.channel_id).is_none());
    }
    assert_eq!(
        discord
            .contents()
            .iter()
            .filter(|body| body.contains("saved partial result"))
            .count(),
        2,
        "read recovery must resume the existing dormant disposal"
    );
    assert!(shared.core.lock().await.sessions.is_empty());
    assert_eq!(shared.tmux_watchers.len(), 0);
    drop(probes);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn replay_hold_restore_keeps_already_visible_prefix_at_the_same_anchor_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let (db, pool) = fixture().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let mut original = row(1_479_671_301_387_176_000, "held-current-anchor".into());
    original.streaming_rollover_frozen_msg_ids.clear();
    original.full_response = "current anchor prefix\nsaved partial result".into();
    original.response_sent_offset = "current anchor prefix\n".len();
    original.replay_receipt_id = Some(receipt(&pool, &original, "withheld").await);
    inflight::save_inflight_state_create_new(&original).unwrap();
    let discord = o_cut_recorder::start(original.channel_id).await;
    crate::services::discord::http::edit_channel_message(
        &discord.http,
        ChannelId::new(original.channel_id),
        MessageId::new(original.current_msg_id),
        "current anchor prefix\n",
    )
    .await
    .unwrap();

    restore_inflight_turns(&discord.http, &shared, &provider).await;

    let bodies = discord.contents();
    let replaced = bodies
        .last()
        .expect("the held debt should replace its captured anchor");
    assert!(
        replaced.contains("current anchor prefix"),
        "replacing the current anchor must retain its visible prefix"
    );
    assert!(replaced.contains("saved partial result"));
    let state = inflight::load_inflight_state(&provider, original.channel_id)
        .expect("held episode must remain");
    assert_eq!(state.full_response, original.full_response);
    assert_eq!(state.current_msg_id, original.current_msg_id);
    assert!(state.terminal_delivery_completed());
    assert!(state.streaming_rollover_frozen_msg_ids.is_empty());
    pool.close().await;
    db.drop().await;
}

/// Replay debt on a confirmed TUI channel O has not adopted is no restart settlement: nothing is
/// sent over its anchor and the row keeps its cursor and undelivered debt.
#[tokio::test]
async fn replay_hold_restore_keeps_unadopted_tui_debt_unsent_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let (db, pool) = fixture().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let mut original = row(9_425_021, "held-unadopted-tui".into());
    original.streaming_rollover_frozen_msg_ids.clear();
    original.full_response = "current anchor prefix\nsaved partial result".into();
    original.response_sent_offset = "current anchor prefix\n".len();
    original.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    original.replay_receipt_id = Some(receipt(&pool, &original, "withheld").await);
    inflight::save_inflight_state_create_new(&original).unwrap();
    let discord = o_cut_recorder::start(original.channel_id).await;

    restore_inflight_turns(&discord.http, &shared, &provider).await;

    assert_eq!(discord.contents(), Vec::<String>::new());
    let state = inflight::load_inflight_state(&provider, original.channel_id)
        .expect("held episode must remain");
    assert!(state.replay_rerun_blocked());
    assert_eq!(state.full_response, original.full_response);
    assert_eq!(state.response_sent_offset, original.response_sent_offset);
    assert!(!state.terminal_delivery_committed);
    assert!(!state.terminal_delivery_completed());
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn p3_restart_backfills_old_withheld_without_readopting_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let (db, pool) = fixture().await;
    let shared = shared_on(&pool).await;
    let channel = 1_479_671_301_387_171_100;
    let _active = test_activation::activate(channel);
    let mut state = row(channel, "p3-old-held".into());
    state.full_response.clear();
    state.response_sent_offset = 0;
    let id = receipt(&pool, &state, "withheld").await;
    state.replay_receipt_id = Some(id);
    inflight::save_inflight_state_create_new(&state).unwrap();
    let discord = o_cut_recorder::start(channel).await;
    for _ in 0..2 {
        restore_inflight_turns(&discord.http, &shared, &ProviderKind::Claude).await;
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_outbox WHERE reason_code='stale_replay_withheld'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        count, 1,
        "restart must supplement exactly one durable notice"
    );
    assert!(
        shared.core.lock().await.sessions.is_empty(),
        "recovery cannot adopt a provider"
    );
    let preserved: serde_json::Value =
        sqlx::query_scalar("SELECT replay_preserved FROM intake_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        preserved["recovery_snapshot"]["channel_id"], state.channel_id,
        "local recovery must capture its episode before the PG-only sweep"
    );
    assert_eq!(preserved["recovery_snapshot"]["user_text"], state.user_text);

    assert!(
        !shared.tmux_watchers.contains_key(&ChannelId::new(channel)),
        "recovery cannot restart the wrapper"
    );
    let stored: (String, Option<String>, String) = sqlx::query_as("SELECT replay_disposition,replay_owner_incarnation,user_text FROM intake_outbox WHERE id=$1")
        .bind(id).fetch_one(&pool).await.unwrap();
    assert_eq!(stored, ("withheld".into(), None, state.user_text));
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn recovery_malformed_notice_retains_raw_episode_and_has_a_healthy_control_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = fixture().await;
    let shared = shared_on(&pool).await;
    let mut guards = Vec::new();
    let mut damaged = None;
    for (n, malformed) in [true, false].into_iter().enumerate() {
        let channel = 1_479_671_301_387_181_000 + n as u64 * 10;
        guards.push(test_activation::activate(channel));
        let mut state = row(channel, "malformed-no-runtime".into());
        state.full_response.clear();
        state.response_sent_offset = 0;
        let id = receipt(
            &pool,
            &state,
            if malformed {
                "started_unclassified"
            } else {
                "withheld"
            },
        )
        .await;
        if malformed {
            sqlx::query("UPDATE intake_outbox SET replay_disposition='withheld',replay_preserved='[]'::jsonb WHERE id=$1").bind(id).execute(&pool).await.unwrap();
        }
        state.replay_receipt_id = Some(id);
        inflight::save_inflight_state_create_new(&state).unwrap();
        if malformed {
            damaged = Some((
                state.clone(),
                std::fs::read(inflight::inflight_state_path(
                    &inflight::inflight_runtime_root().unwrap(),
                    &ProviderKind::Claude,
                    channel,
                ))
                .unwrap(),
            ));
        }
    }
    let discord = o_cut_recorder::start(1_479_671_301_387_181_000).await;
    restore_inflight_turns(&discord.http, &shared, &ProviderKind::Claude).await;
    let (state, bytes) = damaged.unwrap();
    assert_eq!(
        std::fs::read(inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &ProviderKind::Claude,
            state.channel_id
        ))
        .unwrap(),
        bytes
    );
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM message_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 1,
        "healthy control must publish; malformed row cannot become no debt"
    );
    assert!(matches!(
        crate::db::replay_disposition::hold_notice::read(&pool, state.replay_receipt_id.unwrap())
            .await,
        Err(crate::db::replay_disposition::hold_notice::NoticeReadError::Malformed)
    ));
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn recovery_history_retry_reads_the_canonical_fence_before_and_after_http_pg() {
    use crate::services::discord::turn_bridge::recovery_text::{
        auto_retry_with_history, release_retry_pending,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let (db, pool) = fixture().await;
    let shared = shared_on(&pool).await;
    let reached = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let hits = Arc::new(AtomicUsize::new(0));
    let (on_reach, on_release, on_hit) = (reached.clone(), release.clone(), hits.clone());
    let app = axum::Router::new().fallback(move || {
        let (r, g, h) = (on_reach.clone(), on_release.clone(), on_hit.clone());
        async move {
            h.fetch_add(1, Ordering::SeqCst);
            r.notify_one();
            g.notified().await;
            axum::Json(serde_json::json!([]))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build(),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for (n, when) in ["before", "during", "unprotected"].into_iter().enumerate() {
        let channel = 1_479_671_301_387_182_000 + n as u64 * 10;
        let _active = test_activation::activate(channel);
        let state = row(channel, "canonical-history-no-runtime".into());
        if when == "before" {
            receipt(&pool, &state, "withheld").await;
        }
        let task = {
            let (http, shared) = (http.clone(), shared.clone());
            let text = state.user_text.clone();
            tokio::spawn(async move {
                auto_retry_with_history(
                    &http,
                    &shared,
                    &ProviderKind::Claude,
                    ChannelId::new(channel),
                    MessageId::new(channel + 1),
                    &text,
                )
                .await
            })
        };
        if when != "before" {
            tokio::time::timeout(std::time::Duration::from_secs(10), reached.notified())
                .await
                .unwrap();
            if when == "during" {
                receipt(&pool, &state, "withheld").await;
            }
            release.notify_one();
        }
        tokio::time::timeout(std::time::Duration::from_secs(10), task)
            .await
            .unwrap()
            .unwrap();
        let mailbox = shared.mailbox(ChannelId::new(channel)).snapshot().await;
        assert_eq!(
            mailbox
                .intervention_queue
                .iter()
                .any(|entry| entry.message_id.get() == state.user_msg_id),
            when == "unprotected",
            "{when}: canonical fence must win even with an empty memory map"
        );
        release_retry_pending(ChannelId::new(channel));
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "blocked-before case does not fetch HTTP; healthy control actually enqueues"
    );
    server.abort();
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn recovery_unprojected_lookup_failure_retains_bytes_until_authority_returns_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = fixture().await;
    let channel = 1_479_671_301_387_184_000;
    let _active = test_activation::activate(channel);
    let mut state = row(channel, "read-error-no-runtime".into());
    state.full_response.clear();
    state.response_sent_offset = 0;
    let id = receipt(&pool, &state, "withheld").await;
    assert_eq!(state.replay_receipt_id, None);
    inflight::save_inflight_state_create_new(&state).unwrap();
    let path = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        channel,
    );
    let before = std::fs::read(&path).unwrap();
    let unavailable = sqlx::PgPool::connect(&db.database_url).await.unwrap();
    unavailable.close().await;
    let failed = shared_on(&unavailable).await;
    let discord = o_cut_recorder::start(channel).await;
    restore_inflight_turns(&discord.http, &failed, &ProviderKind::Claude).await;
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "unverified cannot mean no protected request"
    );
    assert!(failed.core.lock().await.sessions.is_empty());
    let healthy = shared_on(&pool).await;
    restore_inflight_turns(&discord.http, &healthy, &ProviderKind::Claude).await;
    assert_eq!(
        inflight::load_inflight_state(&ProviderKind::Claude, channel)
            .unwrap()
            .replay_receipt_id,
        Some(id)
    );
    let notices: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM message_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        notices, 1,
        "a transient failure must recover to one durable event"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn i7441b_restore_marker_three_completion_paths_then_aged_scan_pg() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "i7441b_restore",
        "O marker recovery",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    use crate::services::discord::{runtime_bootstrap::commit_restart_for_tests, runtime_store};
    use completed_turn_ledger::o_pending;
    let claude = ProviderKind::Claude;
    let mut first_database = None;
    for mode in 0..3 {
        for variant in 0..5 {
            let root = tempfile::tempdir().unwrap();
            let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                root.path(),
            );
            let database: String = sqlx::query_scalar("SELECT current_database()::text")
                .fetch_one(&pool)
                .await
                .unwrap();
            let first = first_database.get_or_insert_with(|| database.clone());
            assert_eq!(
                database, *first,
                "all recovery cases share the same test DB"
            );
            let covered = variant == 0;
            let _birth = crate::services::discord::runtime_store::allocate_and_publish_process_generation_for_tests(true);
            let f = Fixture::new(
                744140 + mode * 10 + variant,
                ProviderKind::Claude,
                &["restored prefix. ", "tail"],
            )
            .await;
            let (http, _http) = f.http().await;
            let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
            {
                let mut settings = shared.settings.write().await;
                settings.allow_all_users = true;
                settings.owner_user_id = Some(7);
            }
            let _o = force_channels(&[(
                f.row.channel_id,
                crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
            )]);
            let mut row = f.row.clone();
            // The snowflake timestamp can be identical across cases using the shared pool.
            row.user_msg_id |= mode * 5 + variant;
            row.last_offset = 0;
            if mode == 2 {
                row.full_response.clear();
            }
            match variant {
                1 => f.port.messages.lock().unwrap().clear(),
                2 => {
                    f.port.messages.lock().unwrap().remove(0);
                }
                3 => row.user_text = "another episode".into(),
                4 => row.tui_terminal_source_file_identity = Some((f.source.dev, f.source.ino + 1)),
                _ => {}
            }
            use std::io::Write;
            let terminal = serde_json::json!({"type":"result","subtype":"success","is_error":false,"result":f.body,"session_id":"native-session"});
            writeln!(
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&f.source.path)
                    .unwrap(),
                "{terminal}"
            )
            .unwrap();
            if mode == 0 {
                row.input_origin_ids = vec![format!("origin-{}", row.channel_id)];
            }
            inflight::save_inflight_state(&row).unwrap();
            let context = restart_report::RestartReportContext::from_bridge(
                claude.clone(),
                row.channel_id,
                None,
                None,
            );
            if mode == 0 {
                commit_restart_for_tests(&shared, &context, uuid::Uuid::new_v4().to_string())
                    .await
                    .unwrap();
            }
            let _restart = crate::services::discord::runtime_store::allocate_and_publish_process_generation_for_tests(true);
            let session = HostSessionRef::tmux(row.tmux_session_name.as_ref().unwrap());
            let _live = InjectedLivenessGuard::set(session.clone(), HostLiveness::Live);
            let _present = InjectedPresenceGuard::set(session, HostPresence::Present);
            if mode == 0 {
                restore_inflight_turns(&http, &shared, &ProviderKind::Claude).await;
                assert!(!sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM turns WHERE turn_id=$1 AND terminal_outcome IS NOT NULL)")
                    .bind(crate::db::turns::discord_turn_id(row.channel_id, row.user_msg_id))
                    .fetch_one(&pool).await.unwrap());
            } else {
                restore_inflight::restore_inflight_states(
                    &http,
                    &shared,
                    &ProviderKind::Claude,
                    vec![row.clone()],
                    &mut Default::default(),
                )
                .await;
            }
            assert!(
                inflight::load_inflight_state(&ProviderKind::Claude, row.channel_id).is_none(),
                "restore mode {mode} must clear its captured row"
            );
            assert!(
                completed_turn_ledger::read_ledger(&ProviderKind::Claude, row.channel_id).is_none(),
                "marker is not whole-body proof"
            );
            if covered {
                let pending = crate::services::discord::runtime_store::runtime_root()
                    .unwrap()
                    .join("discord_pending_o_deliveries/claude")
                    .join(format!("{}.json", row.channel_id));
                if mode == 0 {
                    let messages = std::mem::take(&mut *f.port.messages.lock().unwrap());
                    let original = std::fs::read(&pending).unwrap();
                    o_pending::project(&shared, &claude, row.channel_id).await;
                    assert_eq!(std::fs::read(&pending).unwrap(), original);
                    *f.port.messages.lock().unwrap() = messages;
                    sqlx::query("ALTER TABLE turns ADD CONSTRAINT reject_receipt CHECK (terminal_outcome <> 'completed') NOT VALID")
                        .execute(&pool).await.unwrap();
                    o_pending::project(&shared, &claude, row.channel_id).await;
                    let retained: serde_json::Value =
                        serde_json::from_slice(&std::fs::read(&pending).unwrap()).unwrap();
                    assert_eq!(retained[0]["origins"][0], row.input_origin_ids[0]);
                    let mut earlier = row.clone();
                    earlier.output_path = None;
                    for n in 1..500 {
                        earlier.user_msg_id = row.user_msg_id + n;
                        earlier.turn_nonce = Some(format!("unsettled-{n}"));
                        earlier.input_origin_ids = vec![format!("origin-{n}")];
                        assert!(o_pending::capture(&claude, &earlier).await);
                    }
                    let before = std::fs::read(&pending).unwrap();
                    let mut next = row.clone();
                    next.user_msg_id += 500;
                    next.turn_nonce = Some("next-episode".into());
                    next.user_text = "next input".into();
                    next.input_origin_ids = vec!["origin-B".into()];
                    next.born_generation = runtime_store::process_generation();
                    inflight::save_inflight_state_create_new(&next).unwrap();
                    commit_restart_for_tests(&shared, &context, uuid::Uuid::new_v4().to_string())
                        .await
                        .unwrap();
                    let _boot =
                        runtime_store::allocate_and_publish_process_generation_for_tests(true);
                    restore_inflight_turns(&http, &shared, &claude).await;
                    assert!(
                        inflight::load_inflight_state_read_only(&claude, row.channel_id).is_some(),
                        "full pending ledger released B"
                    );
                    assert!(std::fs::read(&pending).unwrap() == before);
                    sqlx::query("ALTER TABLE turns DROP CONSTRAINT reject_receipt")
                        .execute(&pool)
                        .await
                        .unwrap();
                    o_pending::project(&shared, &claude, row.channel_id).await;
                    restore_inflight_turns(&http, &shared, &claude).await;
                    assert!(
                        inflight::load_inflight_state_read_only(&claude, row.channel_id).is_none()
                    );
                    let accepted: serde_json::Value =
                        serde_json::from_slice(&std::fs::read(&pending).unwrap()).unwrap();
                    assert_eq!(accepted[499]["origins"][0], "origin-B");
                }
                assert_aged_delivery_settled(
                    root.path(),
                    &shared,
                    &ProviderKind::Claude,
                    ChannelId::new(row.channel_id),
                    MessageId::new(row.user_msg_id),
                )
                .await;
            } else {
                completed_turn_ledger::o_pending::project(
                    &shared,
                    &ProviderKind::Claude,
                    row.channel_id,
                )
                .await;
                assert!(
                    completed_turn_ledger::read_ledger(&ProviderKind::Claude, row.channel_id)
                        .is_none()
                );
                crate::services::discord::catch_up::classification_order_tests::i7441_tests::assert_aged_o_unsettled(root.path(),&shared,ChannelId::new(row.channel_id),MessageId::new(row.user_msg_id)).await;
            }
            let turn = crate::db::turns::discord_turn_id(row.channel_id, row.user_msg_id);
            if mode == 0 && covered {
                let receipt: (Vec<String>, String) = sqlx::query_as(
                    "SELECT consumed_origin_ids,terminal_outcome FROM turns WHERE turn_id=$1",
                )
                .bind(&turn)
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(
                    receipt
                        .0
                        .iter()
                        .filter(|id| **id == row.input_origin_ids[0])
                        .count(),
                    1
                );
                assert_eq!(receipt.1, "completed");
            }
            let delivered = crate::db::turns::delivered_discord_turn_ids(&pool, &[&turn])
                .await
                .unwrap();
            assert_eq!(
                delivered.contains(&turn),
                covered,
                "restore mode {mode} variant {variant}: shared proof requires the whole body"
            );
        }
    }
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
async fn restore_without_send_permission(
    shared: &std::sync::Arc<crate::services::discord::SharedData>,
    provider: &ProviderKind,
) -> usize {
    use axum::http::{Method, StatusCode};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let writes = Arc::new(AtomicUsize::new(0));
    let count = writes.clone();
    let app = axum::Router::new().fallback(move |method: Method| {
        if method == Method::POST || method == Method::PATCH {
            count.fetch_add(1, Ordering::SeqCst);
        }
        async {
            (
                StatusCode::FORBIDDEN,
                axum::Json(serde_json::json!({"message":"Missing Permissions","code":50013})),
            )
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = Arc::new(
        poise::serenity_prelude::HttpBuilder::new("sibling")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build(),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    restore_inflight_turns(&http, shared, provider).await;
    server.abort();
    writes.load(Ordering::SeqCst)
}

#[cfg(unix)]
#[tokio::test]
async fn downtime_tui_interrupts_without_reposting_and_hands_off_the_original_once_pg() {
    use crate::domain::lifecycle::InflightRestartMode;
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::discord::outbound::completed_turn_ledger::settled_user_msg_ids;
    use crate::services::discord::queue_io::cancel_backstop_test_support::{
        owner_wakes, set_owner_wake_for_tests,
    };
    use crate::services::discord::queue_io::input_owner::{
        admission::{Admission, AdmissionTicket, admit},
        drive::{self, Drive},
        effect::{Completion, PreparedPayload},
        pump,
    };
    use crate::services::discord::recovery_engine::interrupted_recovery_message_for_test;
    use crate::services::discord::{runtime_bootstrap, runtime_store};
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use crate::test_support::wait::{WAIT_CAP, poll_within};
    use poise::serenity_prelude::ChannelId;
    use runtime_store::allocate_and_publish_process_generation_for_tests as next_boot;
    use serde_json::json;
    use std::sync::Arc;

    let env = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let mut violations = Vec::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let transcripts = tempfile::tempdir().unwrap();
    for (case, (provider, kind, result, published)) in [
        (ProviderKind::Claude, ClaudeTui, "cancelled", false),
        (ProviderKind::Claude, ClaudeTui, "old wrapper answer", false),
        (ProviderKind::Codex, CodexTui, "", false),
        (ProviderKind::Claude, ClaudeTui, "already delivered", true),
    ]
    .into_iter()
    .enumerate()
    {
        let root_dir = tempfile::tempdir_in(env.path()).unwrap();
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root_dir.path(),
        );
        let cancelled = case == 0;
        let _birth = next_boot(true);
        let mut shared = shared_on(&pool).await;
        shared.settings.write().await.provider = provider.clone();
        let id = 1_479_765_100_000_000_100 + case as u64;
        let channel = ChannelId::new(id);
        let name = provider.build_tmux_session_name(&format!("downtime-{id}"));
        let key = crate::services::discord::adk_session::build_namespaced_session_key(
            &shared.token_hash,
            &provider,
            &name,
        );
        seed(&pool, &key, &name, id, Stored::Legacy).await;
        let session = HostSessionRef::tmux(&name);
        let _dead = InjectedLivenessGuard::set(session, HostLiveness::DeadOrAbsent);
        let _missing = InjectedPresenceGuard::set(session, HostPresence::Missing);
        let output = transcripts.path().join(format!("{id}.jsonl"));
        let terminal = json!({"type":"result","subtype":"success","result":result});
        std::fs::write(&output, format!("{terminal}\n")).unwrap();
        let mut row = inflight::InflightTurnState::new(
            provider.clone(),
            id,
            None,
            7,
            id + 10,
            0,
            "prompt".into(),
            None,
            Some(name),
            Some(output.display().to_string()),
            None,
            0,
        );
        if provider == ProviderKind::Claude {
            let did = format!("work-{id}");
            let mut config = crate::config::Config::default();
            config.policies.dir = transcripts.path().to_owned();
            config.policies.hot_reload = false;
            Arc::get_mut(&mut shared).unwrap().policy.engine = Some(
                crate::engine::PolicyEngine::new_with_pg(
                    &config,
                    Some(pool.clone()),
                    crate::services::discord::health::slot_row_host_refusal,
                )
                .unwrap(),
            );
            sqlx::query("INSERT INTO task_dispatches (id, status, dispatch_type, thread_id) VALUES ($1, 'pending', 'implementation', $2)")
                .bind(&did).bind(id.to_string()).execute(&pool).await.unwrap();
            row.user_text = format!("DISPATCH:{did} - prompt");
            row.thread_id = Some(id);
            row.dispatch_id = Some(did);
        }
        row.runtime_kind = Some(kind);
        row.channel_name = Some(
            if provider == ProviderKind::Claude {
                "adk-cc"
            } else {
                "adk-cdx"
            }
            .into(),
        );
        let turn_id = format!("discord:{id}:{}", row.user_msg_id);
        if published {
            use crate::db::session_transcripts::{PersistSessionTranscript, persist_turn_db};
            assert!(
                persist_turn_db(
                    Some(&pool),
                    PersistSessionTranscript {
                        turn_id: &turn_id,
                        channel_id: Some(&id.to_string()),
                        provider: Some(provider.as_str()),
                        dispatch_id: row.dispatch_id.as_deref(),
                        user_message: &row.user_text,
                        assistant_message: result,
                        session_key: Some("published-session"),
                        agent_id: None,
                        duration_ms: Some(77),
                        events: &[],
                        turn_started_at_millis: None,
                    }
                )
                .await
                .unwrap()
            );
        }
        row.full_response = "old captured answer".into();
        row.input_origin_ids = vec![format!("origin-{id}")];
        inflight::save_inflight_state_create_new(&row).unwrap();
        let context = RestartReportContext::from_bridge(provider.clone(), id, None, None);
        let attempt = uuid::Uuid::new_v4().to_string();
        let root = runtime_store::agentdesk_root().unwrap();
        let ack = root.join(format!("restart_persisted.{attempt}"));
        let commit = runtime_bootstrap::commit_restart_for_tests;
        if cancelled {
            let fault = runtime_store::rename_fault::Armed::new(&ack);
            assert!(commit(&shared, &context, attempt.clone()).await.is_err());
            let (renames, errors) = fault.evidence();
            assert_eq!((renames, errors.len()), (1, 1));
            assert_eq!(
                inflight::load_inflight_state_read_only(&provider, id)
                    .unwrap()
                    .restart_attempt
                    .as_ref(),
                Some(&attempt)
            );
            assert!(
                std::process::Command::new("bash")
                    .args([
                        "-c",
                        r#"source "$1" && clear_restart_drain_mode "$2" "$3""#,
                        "cancel"
                    ])
                    .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/_defaults.sh"))
                    .arg(&root)
                    .arg(&attempt)
                    .env("BASH_ENV", "/dev/null")
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(root.join(format!("restart_cancelled.{attempt}")).is_file());
            let beta = RestartReportContext::from_bridge(provider.clone(), id + 100, None, None);
            commit(&shared, &beta, uuid::Uuid::new_v4().to_string())
                .await
                .unwrap();
            assert!(!ack.exists());
        } else {
            commit(&shared, &context, attempt.clone()).await.unwrap();
        }

        let report_path = runtime_store::discord_restart_reports_root()
            .unwrap()
            .join(provider.as_str())
            .join(format!("{id}.{attempt}.json"));
        assert!(report_path.is_file());
        let _restart = next_boot(true);
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = runtime_store::process_generation();

        let next = id + 20;
        let persistence = crate::services::discord::queue_dispatch::persistence_context(
            &shared, &provider, channel,
        );
        {
            let before = ChannelMailboxRegistry::default();
            let owner = before.handle(channel);
            owner
                .v2_ensure_channel(&persistence, channel)
                .await
                .unwrap();
            let original = serde_json::from_value(json!({
                "author_id":7, "message_id":next, "channel_id":id, "source_message_ids":[next],
                "queued_generation":row.born_generation, "text":"waiting original"
            }))
            .unwrap();
            assert!(matches!(
                admit(&owner, &original, AdmissionTicket::new()).await,
                Admission::Accepted(_)
            ));
        }
        let mailbox = shared.mailbox(channel);
        assert!(
            mailbox
                .v2_adopt_kept_file(&persistence, channel)
                .await
                .unwrap()
        );
        let (sent, mut submissions) = tokio::sync::mpsc::unbounded_channel::<(u64, String)>();
        let target = provider.as_str().to_owned();
        let drive = Arc::new(Drive {
            channel: id,
            mailbox: mailbox.clone(),
            notice: None,
            settled: None,
            handoff: Arc::new(move |front| {
                let (mailbox, sent, target) = (mailbox.clone(), sent.clone(), target.clone());
                Box::pin(async move {
                    let message = front.1.message_id;
                    let claim = drive::claim_turn(&mailbox, message, &front)
                        .await?
                        .expect("queue front");
                    let payload = PreparedPayload {
                        frame: front.1.text,
                        sources: vec![],
                        attempt: json!({"nonce":"next","provider":target,
                            "target":{"host":"tmux","owner":"next","root":"/fixture","execution_nonce":"next"},
                            "source":{"kind":"pre_source","expected_session_id":null,
                                "expected_transcript":null,"binding_watermark":null}}),
                    };
                    let leaf = Box::new(move |frame| {
                        sent.send((message, frame)).unwrap();
                        Ok(Completion::Submitted)
                    });
                    pump::submit_front(&mailbox, Some(claim), payload, Arc::new(|| 10_000), leaf)
                        .await?;
                    Ok(())
                })
            }),
        });
        let wake = drive.clone();
        let previous =
            set_owner_wake_for_tests(channel, Some(Arc::new(move || drive::wake(wake.clone()))));
        let discord = o_cut_recorder::start(id).await;
        let dispatch_state = async |did: &str| {
            sqlx::query_as::<_, (String, i64)>(
                "SELECT status, (SELECT count(*) FROM dispatch_outbox WHERE dispatch_id = $1 AND action = 'followup') FROM task_dispatches WHERE id = $1",
            ).bind(did).fetch_one(&pool).await.unwrap()
        };
        if !published {
            let mut sibling = shared_on(&pool).await;
            Arc::get_mut(&mut sibling).unwrap().token_hash = "sibling".to_owned();
            {
                let mut settings = sibling.settings.write().await;
                settings.provider = provider.clone();
                settings.allowed_channel_ids = vec![id + 1];
            }
            let denied = provider == ProviderKind::Codex;
            let posts = if denied {
                restore_without_send_permission(&sibling, &provider).await
            } else {
                let bot = if cancelled { &shared } else { &sibling };
                restore_inflight_turns(&discord.http, bot, &provider).await;
                discord.contents().len()
            };
            let reserved = crate::config::runtime_root()
                .unwrap()
                .join("o_restart_notices")
                .join(id.to_string())
                .exists();
            let receipt = sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM turns WHERE turn_id=$1 AND terminal_outcome IS NOT NULL)")
                .bind(&turn_id).fetch_one(&pool).await.unwrap();
            let dispatched = if let Some(did) = row.dispatch_id.as_deref() {
                dispatch_state(did).await != ("pending".into(), 0)
                    || sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(SELECT FROM session_transcripts WHERE dispatch_id=$1)",
                    )
                    .bind(did)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            } else {
                false
            };
            let cleared = inflight::load_inflight_state_read_only(&provider, id).is_none();
            let wakes = owner_wakes(channel);
            let effects = (posts, reserved, receipt, dispatched, cleared, wakes);
            if effects != (0, false, false, false, false, 0)
                || !submissions.is_empty()
                || !report_path.is_file()
            {
                eprintln!(
                    "cancelled={cancelled} denied={denied} (POST, reserved, receipt, dispatch, clear, wake)={effects:?}"
                );
                violations.push((cancelled, denied, effects));
                set_owner_wake_for_tests(channel, previous);
                continue;
            }
            assert!(drive.mailbox.v2_holds_source(next).await.unwrap());
            if cancelled {
                set_owner_wake_for_tests(channel, previous);
                continue;
            }
        }
        if provider == ProviderKind::Codex {
            let blocked = crate::config::runtime_root()
                .unwrap()
                .join("o_restart_notices")
                .join(id.to_string());
            std::fs::create_dir_all(blocked.parent().unwrap()).unwrap();
            std::fs::write(&blocked, b"fault").unwrap();
            restore_inflight_turns(&discord.http, &shared, &provider).await;
            assert!(discord.contents().is_empty() && submissions.is_empty());
            assert!(
                inflight::load_inflight_state_read_only(&provider, id).is_some()
                    && report_path.exists()
            );
            assert!(!sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM turns WHERE turn_id=$1 AND terminal_outcome IS NOT NULL)")
                .bind(&turn_id).fetch_one(&pool).await.unwrap());
            std::fs::remove_file(blocked).unwrap();
        }
        if let Some(did) = row.dispatch_id.as_deref() {
            sqlx::query("ALTER TABLE task_dispatches ADD CONSTRAINT reject_completion CHECK (status <> 'completed') NOT VALID")
                .execute(&pool).await.unwrap();
            restore_inflight_turns(&discord.http, &shared, &provider).await;
            assert_eq!(dispatch_state(did).await, ("pending".into(), 0));
            let evidence: (String, bool) = sqlx::query_as(
                "SELECT assistant_message, channel_context FROM session_transcripts WHERE dispatch_id = $1",
            ).bind(did).fetch_one(&pool).await.unwrap();
            assert_eq!(evidence, (result.to_owned(), published));
            if published {
                let duration: i64 = sqlx::query_scalar(
                    "SELECT duration_ms::bigint FROM session_transcripts WHERE turn_id=$1",
                )
                .bind(&turn_id)
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(duration, 77);
            }
            let retained = inflight::load_inflight_state_read_only(&provider, id).unwrap();
            assert_eq!(retained.restart_attempt.as_deref(), Some(attempt.as_str()));
            assert!(report_path.exists());
            let receipt: (Vec<String>, String) = sqlx::query_as(
                "SELECT consumed_origin_ids,terminal_outcome FROM turns WHERE turn_id=$1",
            )
            .bind(&turn_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(receipt, (row.input_origin_ids.clone(), "failed".into()));
            if !published {
                let gateway = o_cut_recorder::start(id).await;
                restart_report::flush_restart_reports(&gateway.http, &shared, &provider).await;
                assert_eq!(gateway.contents().len(), 1);
                assert!(!report_path.exists());
                let proof = std::fs::read(&ack).unwrap();
                commit(&shared, &context, uuid::Uuid::new_v4().to_string())
                    .await
                    .unwrap();
                let carried = inflight::load_inflight_state_read_only(&provider, id).unwrap();
                assert_eq!(carried.restart_generation, retained.restart_generation);
                assert_eq!(carried.restart_attempt, retained.restart_attempt);
                assert_eq!(std::fs::read(&ack).unwrap(), proof);
            }
            assert!(submissions.is_empty());
            sqlx::query("ALTER TABLE task_dispatches DROP CONSTRAINT reject_completion")
                .execute(&pool)
                .await
                .unwrap();
        }
        let _retry = next_boot(true);
        let resumed = inflight::load_channel_inflight_for_probe(&provider, id)
            .unwrap()
            .expect("unsettled restart must survive the next boot");
        assert_eq!(
            resumed.restart_mode,
            Some(InflightRestartMode::DrainRestart)
        );
        assert_eq!(resumed.restart_attempt.as_deref(), Some(attempt.as_str()));
        let marker = interrupted_recovery_message_for_test(&resumed, "");
        restore_inflight_turns(&discord.http, &shared, &provider).await;
        if let Some(did) = row.dispatch_id.as_deref() {
            assert_eq!(dispatch_state(did).await, ("completed".into(), 1));
        }
        let observed = poll_within(
            async || {
                let writes: Vec<_> = discord
                    .calls()
                    .into_iter()
                    .filter(|call| {
                        call.route.starts_with("POST ") || call.route.starts_with("PATCH ")
                    })
                    .collect();
                let unexpected = writes
                    .iter()
                    .any(|call| call.content.as_ref() != Some(&marker));
                let handed_off = !submissions.is_empty() && !drive::running_for_test(id);
                (unexpected || (!writes.is_empty() && handed_off))
                    .then_some(writes)
                    .ok_or_else(|| format!("waiting for notice and handoff on {id}"))
            },
            WAIT_CAP,
            "downtime restore",
        )
        .await;
        set_owner_wake_for_tests(channel, previous);
        assert_eq!(owner_wakes(channel), 1);
        let writes = observed.unwrap();
        assert_eq!(writes.len(), 1, "{writes:?}");
        let notice = &writes[0];
        assert_eq!(notice.content.as_ref(), Some(&marker), "legacy body POST");
        assert!(
            notice.route.starts_with("POST ")
                && notice.route.ends_with(&format!("/channels/{id}/messages")),
            "{notice:?}"
        );
        assert_eq!(
            submissions.try_recv().unwrap(),
            (next, "waiting original".to_owned())
        );
        assert!(submissions.try_recv().is_err());
        let queue = drive
            .mailbox
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap();
        assert_eq!(queue["items"], json!([]));
        assert!(queue["head_injection"].is_null());
        assert!(!settled_user_msg_ids(&provider, id).contains(&row.user_msg_id));
        assert!(inflight::load_inflight_state_read_only(&provider, id).is_none());
        assert!(!report_path.exists());
        let receipt: (Vec<String>, String) = sqlx::query_as(
            "SELECT consumed_origin_ids, terminal_outcome FROM turns WHERE turn_id = $1",
        )
        .bind(format!("discord:{id}:{}", row.user_msg_id))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(receipt, (row.input_origin_ids, "failed".into()));
    }
    pool.close().await;
    db.drop().await;
    assert!(
        violations.is_empty(),
        "cancelled, denied, (POST, reserved, receipt, dispatch, clear, wake): {violations:?}"
    );
}

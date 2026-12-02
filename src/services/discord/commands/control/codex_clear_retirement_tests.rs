//! Retirement changes only cold-launch admission, and only after a confirmed canary end.
#![cfg(unix)]

use super::codex_clear_relaunch_tests::{
    CanaryFixture,
    absent_launch_tests::{auxiliary_tests::recorder, isolated},
};
use super::{ClearReport, clear_channel_session_state};
use crate::services::codex_tui::canary::{CANARY_CHANNEL, CANARY_TMUX};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::tui_prompt_dedupe::{self as dedupe, clear_relaunch};
use poise::serenity_prelude::{ChannelId, Http};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

fn watermark() -> PathBuf {
    crate::config::runtime_root()
        .unwrap()
        .join("runtime/codex_clear_retired")
        .join(format!("{CANARY_CHANNEL}.json"))
}

fn vacate(fixture: &CanaryFixture) {
    fixture.fake.mark_missing();
    let _ = crate::services::session_backend::remove_process_session(CANARY_TMUX);
    crate::services::tmux_common::cleanup_session_temp_files(CANARY_TMUX);
}

fn assert_launch_held() {
    assert!(!clear_relaunch::relaunch_open(CANARY_TMUX));
    assert!(clear_relaunch::launch_blocked(CANARY_TMUX));
    assert!(dedupe::codex_verified_requires_proof(CANARY_TMUX));
    assert!(dedupe::codex_verified_input_blocked(CANARY_TMUX));
    let cancel = Arc::new(CancelToken::new());
    cancel.cancelled.store(true, Ordering::SeqCst);
    assert!(
        crate::services::codex_tui::verified_hold::preflight(CANARY_TMUX, Some(&cancel)).is_some()
    );
}

async fn clear(fixture: &CanaryFixture, provider: &ProviderKind, channel: u64) -> ClearReport {
    clear_channel_session_state(
        &Arc::new(Http::new("")),
        &fixture.shared,
        provider,
        ChannelId::new(channel),
        "/clear",
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn clear_commits_watermark_only_after_confirmed_end_pg() {
    let fixture = CanaryFixture::new().await;
    let before = fs::read(fixture.history()).unwrap();
    fixture.fake.fail_kills();
    let refused = clear(&fixture, &ProviderKind::Codex, CANARY_CHANNEL).await;
    assert!(refused.end_unconfirmed);
    assert!(!watermark().exists());

    fixture.fake.lose_kill_ack_after_exit();
    let lost_ack = clear(&fixture, &ProviderKind::Codex, CANARY_CHANNEL).await;
    assert!(lost_ack.end_unconfirmed);
    assert_eq!(
        crate::services::platform::tmux::session_presence(CANARY_TMUX),
        crate::services::platform::tmux::SessionPresence::Missing,
        "vacancy alone must not replace the failed kill acknowledgement"
    );
    assert!(
        !watermark().exists(),
        "unconfirmed end must not commit retirement"
    );
    assert_eq!(fs::read(fixture.history()).unwrap(), before);
}

#[tokio::test(flavor = "current_thread")]
async fn unretired_pin_in_shadow_mode_parks_restored_input_until_clear_pg() {
    let test = concat!(
        module_path!(),
        "::unretired_pin_in_shadow_mode_parks_restored_input_until_clear_pg"
    );
    if isolated(test) {
        parked_until_clear(crate::services::codex::CodexSourceMode::Shadow).await;
    }
}

/// A dead pinned canary with no core session and no clear since: the restored input is parked,
/// never taken into a launch that would wait on the pin, and the next clear discards and reopens.
async fn parked_until_clear(mode: crate::services::codex::CodexSourceMode) {
    use crate::services::turn_orchestrator::QueueIdentity;
    let mut fixture = CanaryFixture::new_in(mode).await;
    let api = recorder(&mut fixture).await;
    let _hook = crate::services::claude_tui::hook_server::publish_hook_endpoint(format!(
        "http://127.0.0.1:{}",
        api.port
    ));
    let _cli = fixture.cold_cli();
    vacate(&fixture);
    let channel = ChannelId::new(CANARY_CHANNEL);
    fixture.shared.core.lock().await.sessions.remove(&channel);
    // An earlier clear's boundary is no explicit clear of this incarnation.
    let ended =
        crate::services::tui_prompt_dedupe::binding_events::binding_events_since(CANARY_CHANNEL, 0)
            .unwrap()
            .last()
            .unwrap()
            .committed_at;
    sqlx::query(
        "INSERT INTO channel_session_clear_boundaries (channel_id, cleared_at, clear_generation)
         VALUES ($1, $2, 1)",
    )
    .bind(CANARY_CHANNEL.to_string())
    .bind(ended + chrono::Duration::seconds(1))
    .execute(fixture.shared.pg_pool.as_ref().unwrap())
    .await
    .unwrap();
    super::clear_persist_failure_tests::seed_backlog(
        &fixture.shared,
        &ProviderKind::Codex,
        channel,
    )
    .await;
    let before = fixture.shared.mailbox(channel).snapshot().await;
    let identity = QueueIdentity::of(&before.intervention_queue[0]);
    api.take();
    let deps = crate::services::discord::router::IntakeDeps {
        http: &api.http,
        cache: None,
        ctx_for_chained_dispatch: None,
        shared: &fixture.shared,
        token: "e51-isolated-test-bot",
    };
    let kick = crate::services::discord::queue_dispatch::kickoff::kickoff_idle_queues_with_deps;
    let started = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        kick(&deps, &ProviderKind::Codex),
    )
    .await
    .expect("a parked kickoff returns at once");
    assert_eq!(started, 0, "the pinned canary must not launch");
    let after = fixture.shared.mailbox(channel).snapshot().await;
    assert_eq!(after.intervention_queue.len(), 1);
    assert_eq!(QueueIdentity::of(&after.intervention_queue[0]), identity);
    assert!(after.pending_user_dispatch.is_none() && after.cancel_token.is_none());
    assert!(
        !fixture
            .fake
            .take_calls()
            .iter()
            .any(|call| call.starts_with("new-session ")),
    );
    assert_launch_held();

    let report = clear_channel_session_state(
        &api.http,
        &fixture.shared,
        &ProviderKind::Codex,
        channel,
        "!clear",
    )
    .await
    .unwrap();
    assert_eq!(
        report.reply().lines().nth(1),
        Some("대기 메시지 1건을 비웠어요.")
    );
    assert!(
        !report
            .failed
            .iter()
            .any(|what| what.starts_with("codex_retirement")),
        "{report:?}"
    );
    let retired: Value = serde_json::from_slice(&fs::read(watermark()).unwrap()).unwrap();
    assert_eq!(retired["origin"], "explicit_clear");
    assert!(clear_relaunch::relaunch_open(CANARY_TMUX));
    assert!(!clear_relaunch::launch_blocked(CANARY_TMUX));
    let readiness = crate::services::discord::router::hosted_tui_promote_readiness_blocked;
    assert!(!readiness(&fixture.shared, &ProviderKind::Codex, channel).await);
}


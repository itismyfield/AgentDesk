//! The watchdog entry point on an O-owned channel left open the way 10-23 01:51Z was.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use poise::serenity_prelude::UserId;

use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::health::transcript_binding_stall as binding_stall;
use crate::services::provider::CancelToken;
use crate::services::tui_o::shadow::{SourceId, capture::file_identity};
use crate::services::tui_o::writer::progress::{ChannelProgress, Publisher};

#[derive(Clone, Default)]
pub(super) struct Captured(pub(super) Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

pub(super) fn watcher(tmux: &str, output: &std::path::Path) -> discord::TmuxWatcherHandle {
    discord::TmuxWatcherHandle {
        tmux_session_name: tmux.to_string(),
        output_path: output.to_string_lossy().into_owned(),
        paused: Arc::new(AtomicBool::new(false)),
        resume_offset: Arc::new(std::sync::Mutex::new(None)),
        cancel: Arc::new(AtomicBool::new(false)),
        pause_epoch: Arc::new(AtomicU64::new(0)),
        turn_delivered: Arc::new(AtomicBool::new(false)),
        last_heartbeat_ts_ms: Arc::new(AtomicI64::new(0)),
    }
}

async fn pass_on_a_drained_o_turn(
    channel: ChannelId,
    turn_age_secs: u64,
    still_secs: u64,
    expect_page: bool,
    o_caught_up: bool,
) {
    let _absence = watcher_respawn::lock_watcher_absence_for_test().await;
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let tempdir = tempfile::tempdir().expect("runtime root");
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        tempdir.path(),
    );
    if !crate::services::platform::tmux::is_available() {
        eprintln!("SOFT_SKIP: tmux unavailable");
        return;
    }
    let provider = ProviderKind::Codex;
    let user_msg = MessageId::new(channel.get() + 1);
    let owner = 900_000_000_000_084_760;
    let previous_owner = 900_000_000_000_084_761;
    // A per-run name whose pane exits on its own, so the fixture never kills a session.
    let tmux = format!(
        "AgentDesk-codex-7333-o-stall-{}-{}",
        channel.get(),
        std::process::id()
    );
    assert!(
        crate::services::platform::tmux::create_session(&tmux, None, "sleep 30")
            .expect("start tmux fixture")
            .status
            .success()
    );
    let _owned = crate::services::tui_o::cutover::test_override::force_channels(&[(
        channel.get(),
        RuntimeHandoffKind::CodexTui,
    )]);

    let mut registry = HealthRegistry::new();
    registry.started_at_unix = chrono::Utc::now().timestamp() - 3_600;
    let Some(db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
        "agentdesk_o_stall_predecessor",
        "O watchdog predecessor regression",
    )
    .await
    else {
        return;
    };
    let pool = db.connect_and_migrate().await;
    let shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    registry
        .register(provider.as_str().to_string(), shared.clone())
        .await;
    let token = Arc::new(CancelToken::new());
    token.bind_unmanaged_session_name(&tmux);
    assert!(
        discord::mailbox_try_start_turn(
            &shared,
            channel,
            token.clone(),
            UserId::new(owner),
            user_msg
        )
        .await
    );
    let mailbox = shared.mailbox_peek(channel).expect("mailbox actor");
    mailbox
        .age_active_turn_for_test(Duration::from_secs(turn_age_secs))
        .await;

    let rollout = tempdir.path().join("rollout-7333.jsonl");
    let progressed = chrono::Utc::now() - chrono::Duration::seconds(still_secs as i64 + 5);
    std::fs::write(
        &rollout,
        format!(
            "{}\n",
            serde_json::json!({
                "timestamp": progressed.to_rfc3339(), "type": "event_msg",
                "payload": {"type": "task_complete"},
            })
        ),
    )
    .expect("rollout fixture");
    let rollout_meta = std::fs::metadata(&rollout).unwrap();
    let (dev, ino) = file_identity(&rollout_meta);
    let captured = if o_caught_up { rollout_meta.len() } else { 0 };
    let previous = tempdir.path().join("previous-rollout.jsonl");
    std::fs::write(&previous, "").unwrap();
    let old = filetime::FileTime::from_unix_time(chrono::Utc::now().timestamp() - 3_600, 0);
    filetime::set_file_mtime(&previous, old).unwrap();
    let mut row = discord::inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        previous_owner,
        user_msg.get() - 1,
        user_msg.get() + 10,
        "previous turn".to_string(),
        Some("previous-session".to_string()),
        Some("AgentDesk-codex-previous-execution".to_string()),
        Some(previous.to_string_lossy().into_owned()),
        None,
        0,
    );
    let row_age = if expect_page { 90 } else { 1_800 };
    row.started_at = (chrono::Local::now() - chrono::Duration::seconds(row_age))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    discord::inflight::save_inflight_state(&row).expect("persist previous execution");
    shared
        .tmux_watchers
        .insert(channel, watcher(&tmux, &rollout));

    let actor = Publisher::new(channel.get());
    actor.publish_source(
        ChannelProgress {
            serial: 96,
            ..ChannelProgress::default()
        },
        Some((
            SourceId {
                session_id: "current-session".into(),
                path: rollout,
                dev,
                ino,
            },
            captured,
        )),
    );
    binding_stall::o_witness_backdate_for_tests(channel.get(), 96, still_secs);

    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .without_time()
        .with_writer(captured.clone())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let guard = tracing::subscriber::set_default(subscriber);
    let cleaned = run_stall_watchdog_pass(&registry, &provider).await;
    drop(guard);
    let logs = String::from_utf8_lossy(&captured.0.lock().unwrap()).into_owned();

    let verdict = if o_caught_up {
        "o_drained_turn_open"
    } else {
        "o_delivery_stalled"
    };
    assert!(logs.contains(verdict), "{verdict}:\n{logs}");
    assert_eq!(logs.contains("o_drained_turn_open"), o_caught_up, "{logs}");
    assert!(
        !logs.contains("STALL-WATCHDOG: shadow_verdict"),
        "the capture axis is not judged for an O-owned channel:\n{logs}"
    );
    assert_eq!(cleaned, 0);
    let current = discord::mailbox_snapshot(&shared, channel).await;
    assert_eq!(current.active_user_message_id, Some(user_msg));
    assert!(
        current
            .cancel_token
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &token))
    );
    let previous =
        discord::inflight::load_inflight_state_read_only(&provider, channel.get()).unwrap();
    assert_eq!(previous.user_msg_id, row.user_msg_id);
    let pages: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT concat(content, ' ', session_notice->>'content'), reason_code, session_key
         FROM message_outbox WHERE source = 'stall_watchdog'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    if expect_page {
        let [(content, reason, key)] = pages.as_slice() else {
            panic!("expected one page: {pages:?}")
        };
        assert!(
            content.contains(&format!("턴 {user_msg}이 {}분째", turn_age_secs / 60)),
            "{content}"
        );
        assert!(content.contains(&format!("<@{owner}>")), "{content}");
        assert!(
            !content.contains(&format!("<@{previous_owner}>")),
            "{content}"
        );
        assert_eq!(
            reason,
            &format!("stall_watchdog_suspected_stall:{user_msg}")
        );
        assert_eq!(
            key,
            &discord::adk_session::build_namespaced_session_key(
                &shared.token_hash,
                &provider,
                &tmux
            )
        );
    } else {
        assert!(pages.is_empty(), "{pages:?}");
    }
}

#[tokio::test]
async fn a_drained_o_turn_pages_without_the_capture_axis_despite_a_self_refreshed_row() {
    pass_on_a_drained_o_turn(ChannelId::new(7_333_401), 1_800, 400, true, true).await;
}

#[tokio::test]
async fn a_drained_o_turn_younger_than_the_page_threshold_does_not_page_on_an_old_row() {
    pass_on_a_drained_o_turn(ChannelId::new(7_333_411), 450, 350, false, true).await;
}

#[tokio::test]
async fn an_o_turn_whose_transcript_end_o_never_captured_is_not_drained() {
    pass_on_a_drained_o_turn(ChannelId::new(7_333_421), 900, 400, true, false).await;
}

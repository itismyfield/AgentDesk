//! A watcher ending a managed execution on the real loop commits its receipt before the row
//! goes; a watcher cancelled for a replacement hands the turn over and records nothing.

use crate::services::discord::InflightTurnState;
use crate::services::discord::inflight::TurnSource;
use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::tmux::tmux_watcher::fixture_test_support::streaming_harness_tests::{
    CLAUDE, Harness, field, isolated_in_module, said, stop, user,
};
use poise::serenity_prelude::{self as serenity, ChannelId};
use std::sync::{Arc, atomic::Ordering};

const T0: &str = "I7340 T0 delivered before the watcher started";
const BODY: &str = "I7340 answer the restored watcher relays";
const ORIGIN: &str = "G-watcher-origin";

async fn receipt(
    pool: &sqlx::PgPool,
    user_msg_id: u64,
    channel: ChannelId,
) -> Option<(Vec<String>, String)> {
    sqlx::query_as(
        "SELECT consumed_origin_ids, terminal_outcome FROM turns
         WHERE turn_id = $1 AND terminal_outcome IS NOT NULL",
    )
    .bind(format!("discord:{}:{user_msg_id}", channel.get()))
    .fetch_optional(pool)
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_watcher_records_nothing_and_the_ending_one_commits_before_the_row_goes_pg() {
    let test =
        "a_replaced_watcher_records_nothing_and_the_ending_one_commits_before_the_row_goes_pg";
    if !isolated_in_module(module_path!(), test, &[]) {
        return;
    }
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let seed = format!("{}{}{}", user("T0"), said(T0), stop());
    let mut h = Harness::on_shared(75, &seed, make(Some(pool.clone()))).await;
    let f = seed.len() as u64;
    h.commit(0, f);
    let placeholder = crate::services::discord::http::send_channel_message(&h.http, h.channel, "…")
        .await
        .unwrap()
        .id;
    let mut row = h.row_at(f);
    row.turn_source = TurnSource::Managed;
    row.user_msg_id = 7_340_000_101;
    row.current_msg_id = placeholder.get();
    row.input_origin_ids = vec![ORIGIN.to_string()];
    h.save(&row);

    let restored =
        crate::services::discord::tmux::restored_watcher_turn_from_inflight(&row, &h.tmux, true);
    h.spawn_restoring(f, restored);
    h.cancel();
    h.exited("replaced watcher exit").await;
    assert_eq!(
        receipt(&pool, row.user_msg_id, h.channel).await,
        None,
        "custody moved, no ending"
    );
    assert!(h.row().is_some(), "the row stays for the next watcher");

    let restored =
        crate::services::discord::tmux::restored_watcher_turn_from_inflight(&row, &h.tmux, true);
    h.spawn_restoring(f, restored);
    h.append(format!("{}{}{}", user("T1"), said(BODY), stop()).as_bytes());
    h.drained("terminal frame").await;
    assert!(h.showing(BODY), "the watcher delivered the answer");
    assert!(h.row().is_none(), "the watcher ended the execution");
    assert_eq!(
        receipt(&pool, row.user_msg_id, h.channel).await,
        Some((vec![ORIGIN.to_string()], "completed".to_string()))
    );
    h.cancel();
    h.exited("watcher exit").await;
    pool.close().await;
    db.drop().await;
}

/// Points the session's runtime output, where a stop reads its offset, at the transcript.
fn link_runtime_output(h: &Harness) {
    let runtime = crate::services::tmux_common::session_temp_path(&h.tmux, "jsonl");
    std::fs::hard_link(&h.path, runtime).unwrap();
}

/// The harness turn's runtime force stop, on its own task.
async fn force_stop(h: &Harness) -> tokio::task::JoinHandle<()> {
    let registry = crate::services::discord::health::HealthRegistry::new();
    registry
        .register("claude".to_string(), h.shared.clone())
        .await;
    let target = crate::services::turn_lifecycle::TurnLifecycleTarget {
        provider: Some(CLAUDE),
        channel_id: Some(h.channel),
        tmux_name: h.tmux.clone(),
    };
    tokio::spawn(async move {
        let kill = crate::services::turn_lifecycle::force_kill_turn;
        kill(Some(&registry), &target, "i7340 stop", "i7340_test").await;
    })
}

/// Waits for the channel's stop record and returns its output offset.
async fn stop_recorded(h: &Harness) -> Option<u64> {
    let recorded = crate::services::discord::tmux::recent_turn_stop_for_channel;
    h.until("the stop record", |h| recorded(h.channel).is_some())
        .await;
    recorded(h.channel).and_then(|stop| stop.stop_output_offset)
}

/// A stop of the execution the mailbox runs, before its first byte: the stop's offset is that
/// execution's start, inside no output range, and its pane death still ends it cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_before_the_first_byte_ends_the_execution_cancelled_pg() {
    let test = "a_stop_before_the_first_byte_ends_the_execution_cancelled_pg";
    if !isolated_in_module(module_path!(), test, &[]) {
        return;
    }
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    // (case, the stop): the runtime force stop, which commits its own receipt first, or a mailbox
    // cancel, whose live token is all the watcher reads.
    for (case, via) in [(83, "force"), (89, "mailbox")] {
        let (mut h, row) = zero_byte_turn(case, &pool).await;
        let stop = match via {
            "force" => Some(force_stop(&h).await),
            _ => {
                let cancel = crate::services::discord::mailbox_cancel_active_turn;
                assert!(cancel(&h.shared, h.channel).await.token.is_some());
                None
            }
        };
        let stopped_at = stop_recorded(&h).await;
        assert_eq!(
            stopped_at, row.turn_start_offset,
            "case {case}: no byte since the start"
        );
        h.pane("dead");
        h.exited("death after the stop").await;
        let cancelled = Some((vec![ORIGIN.to_string()], "cancelled".to_string()));
        let ended = receipt(&pool, row.user_msg_id, h.channel).await;
        assert_eq!(ended, cancelled, "case {case} ({via})");
        assert!(h.row().is_none(), "case {case}: the dead pane's turn ended");
        if let Some(stop) = stop {
            stop.await.unwrap();
        }
    }
    pool.close().await;
    db.drop().await;
}

/// A managed execution at EOF with no byte of its own, watched and running as the mailbox turn on
/// a token of its own nonce.
async fn zero_byte_turn(case: u64, pool: &sqlx::PgPool) -> (Harness, InflightTurnState) {
    let seed = format!("{}{}{}", user("T0"), said(T0), stop());
    let mut h = Harness::on_shared(case, &seed, make(Some(pool.clone()))).await;
    let f = seed.len() as u64;
    h.commit(0, f);
    link_runtime_output(&h);
    let mut row = h.row_at(f);
    row.turn_source = TurnSource::Managed;
    row.user_msg_id = 7_340_000_100 + case;
    row.input_origin_ids = vec![ORIGIN.to_string()];
    h.save(&row);
    let restored =
        crate::services::discord::tmux::restored_watcher_turn_from_inflight(&row, &h.tmux, true);
    h.spawn_restoring(f, restored);
    let seen = crate::services::discord::tmux_watcher_now_ms();
    h.until("watching", |h| h.heartbeat() > seen).await;
    assert!(row.turn_nonce.is_some(), "the row names its execution");
    start_live_turn(&h, &row, row.turn_nonce.clone()).await;
    (h, row)
}

/// Starts `row`'s mailbox turn on a token of `nonce`.
async fn start_live_turn(
    h: &Harness,
    row: &InflightTurnState,
    nonce: Option<String>,
) -> Arc<crate::services::provider::CancelToken> {
    let token = crate::services::provider::CancelToken::from_persisted_turn_nonce(nonce);
    let token = Arc::new(token);
    token.bind_claude_tmux_session(&h.tmux);
    let author = serenity::UserId::new(7);
    let user_msg = serenity::MessageId::new(row.user_msg_id);
    let begin = crate::services::discord::mailbox_try_start_turn;
    assert!(begin(&h.shared, h.channel, token.clone(), author, user_msg).await);
    token
}

mod committed_placeholder_cleanup {
    use crate::services::discord::outbound::delivery_record as dr;
    use crate::services::provider::ProviderKind;
    use poise::serenity_prelude::{ChannelId, MessageId};
    use std::sync::Arc;

    /// After an edit failure on a committed range, the placeholder is deleted only when another
    /// message is proven to hold the delivered body; otherwise it and its tracking stay.
    #[test]
    fn committed_edit_failure_deletes_placeholder_only_with_delivered_elsewhere_proof() {
        use crate::services::discord::tmux::tmux_watcher::terminal_long_chunks::{
            GuardedWatcherDeliveryResult, record_watcher_terminal_delivery, watcher_delivery_identity,
        };
        use crate::services::discord::tmux::tmux_watcher::terminal_send::committed_placeholder_cleanup::{
            CommittedEditFailureReconcileCtx, reconcile_already_committed_after_edit_failure,
        };
        use crate::services::discord::test_fixtures::discord_http::MockDiscord;
        use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
        let root = tempfile::tempdir().expect("runtime root");
        let _root_guard = crate::config::set_agentdesk_root_for_test(root.path());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("current-thread runtime");
        for (index, delivered_elsewhere) in [(0u64, true), (1, false)] {
            let shared = crate::services::discord::make_shared_data_for_tests();
            let channel = ChannelId::new(4_508_100 + index);
            let (placeholder, delivered) = (MessageId::new(4_508_200), 4_508_300);
            let tmux = format!("committed-edit-failure-{index}");
            let generation = crate::services::tmux_common::session_temp_path(&tmux, "generation");
            std::fs::create_dir_all(std::path::Path::new(&generation).parent().unwrap()).unwrap();
            std::fs::write(&generation, b"1").unwrap();
            let transcript = root.path().join(format!("{tmux}.jsonl"));
            std::fs::File::create(&transcript)
                .and_then(|file| file.set_len(1_000))
                .expect("transcript");
            shared.tmux_watchers.insert(
                channel,
                crate::services::discord::TmuxWatcherHandle {
                    tmux_session_name: tmux.clone(),
                    output_path: transcript.to_string_lossy().into_owned(),
                    paused: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    resume_offset: Arc::new(std::sync::Mutex::new(None)),
                    cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    pause_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    turn_delivered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    last_heartbeat_ts_ms: Arc::new(std::sync::atomic::AtomicI64::new(
                        crate::services::discord::tmux_watcher_now_ms(),
                    )),
                },
            );
            if delivered_elsewhere {
                let identity = watcher_delivery_identity(
                    dr::current_generation_mtime_ns(&tmux),
                    shared.relay_frontier_token(channel).reset_incarnation,
                    None,
                );
                let recorded = record_watcher_terminal_delivery(
                    crate::services::discord::tmux::WatcherDeliveryTarget {
                        shared: &shared,
                        provider: &ProviderKind::Claude,
                        channel_id: channel,
                        tmux_session_name: &tmux,
                    },
                    identity,
                    (100, 300),
                    Some(delivered),
                    "delivered body",
                );
                assert_eq!(recorded, GuardedWatcherDeliveryResult::Persisted);
            }
            let mut placeholder_msg_id = Some(placeholder);
            let (mut direct_send_delivered, mut anchor_visible, mut restored) = (false, true, true);
            let mut last_edit_text = String::new();
            let calls = rt.block_on(async {
                let discord = MockDiscord::start().await;
                await_within(
                    reconcile_already_committed_after_edit_failure(
                        CommittedEditFailureReconcileCtx {
                            http: &discord.http,
                            shared: &shared,
                            provider: &ProviderKind::Claude,
                            channel_id: channel,
                            tmux_session_name: &tmux,
                            msg_id: placeholder,
                            inflight_before_relay: None,
                            range: (150, 300),
                            response_sent_offset: 0,
                            edit_error: "500 edit failed".to_string(),
                            direct_send_delivered: &mut direct_send_delivered,
                            tui_direct_anchor_terminal_body_visible: &mut anchor_visible,
                            placeholder_msg_id: &mut placeholder_msg_id,
                            placeholder_from_restored_inflight: &mut restored,
                            last_edit_text: &mut last_edit_text,
                            cleanup_source: "committed_edit_failure_test",
                            record_source: "committed_edit_failure_test",
                        },
                    ),
                    WAIT_CAP,
                )
                .await;
                discord.calls_for(channel.get())
            });

            let deletes: Vec<&String> = calls.iter().filter(|c| c.starts_with("DELETE")).collect();
            let expected_delete =
                format!("DELETE /api/v10/channels/{channel}/messages/{placeholder}");
            assert_eq!(
                deletes,
                if delivered_elsewhere {
                    vec![&expected_delete]
                } else {
                    Vec::new()
                },
                "delivered_elsewhere={delivered_elsewhere}"
            );
            assert_eq!(
                (placeholder_msg_id, restored),
                if delivered_elsewhere {
                    (None, false)
                } else {
                    (Some(placeholder), true)
                },
                "tracking clears only after the delete commits"
            );
        }
    }
}

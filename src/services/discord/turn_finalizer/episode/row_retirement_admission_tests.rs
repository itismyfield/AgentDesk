//! Turns admitted around a drifted-row retirement.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use poise::serenity_prelude::ChannelId;
use serenity::model::id::{MessageId, UserId};

use crate::services::discord::SharedData;
use crate::services::discord::inflight::{
    self, GuardedSaveOutcome, InflightTurnState, load_inflight_state, save_inflight_state,
};
use crate::services::discord::turn_finalizer::episode::row_retirement::set_before_cas;
use crate::services::discord::turn_finalizer::test_support::with_isolated_runtime_root;
use crate::services::discord::turn_finalizer::{FinalizeOutcome, TurnKey};
use crate::services::provider::{CancelToken, ProviderKind};

const TMUX: &str = "adk-codex-retire";

async fn busy(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    nonce: Option<&str>,
) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::from_persisted_turn_nonce(
        nonce.map(str::to_owned),
    ));
    shared
        .mailbox(channel)
        .restore_active_turn(token.clone(), UserId::new(7), MessageId::new(123))
        .await;
    shared.restart.global_active.fetch_add(1, Ordering::Relaxed);
    token
}

/// The episode's row with its finalizer id drifted from the mailbox key 123.
fn drifted_row(channel: ChannelId, nonce: Option<&str>) -> InflightTurnState {
    let mut row = InflightTurnState::new(
        ProviderKind::Codex,
        channel.get(),
        None,
        7,
        124,
        124,
        "prompt".to_string(),
        None,
        Some(TMUX.to_string()),
        None,
        None,
        0,
    );
    row.turn_nonce = nonce.map(str::to_owned);
    save_inflight_state(&row).expect("seed row");
    load_inflight_state(&ProviderKind::Codex, channel.get()).expect("seeded row")
}

fn row_path(channel: ChannelId) -> std::path::PathBuf {
    inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Codex,
        channel.get(),
    )
}

fn row_bytes(channel: ChannelId) -> Option<Vec<u8>> {
    std::fs::read(row_path(channel)).ok()
}

fn key(shared: &SharedData, channel: ChannelId, nonce: Option<&str>) -> TurnKey {
    TurnKey::new(channel, 123, shared.restart.current_generation).with_episode_nonce(nonce)
}

/// An intake turn's start up to its row create; `None` once that create met a durable row.
async fn start_turn(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    message: u64,
) -> (Arc<CancelToken>, InflightTurnState, bool) {
    let token = Arc::new(CancelToken::new());
    let id = MessageId::new(message);
    let claimed = crate::services::discord::mailbox_try_start_turn(
        shared,
        channel,
        token.clone(),
        UserId::new(7),
        id,
    )
    .await;
    assert!(claimed, "the mailbox admits turn {message}");
    let mut state = InflightTurnState::new(
        ProviderKind::Codex,
        channel.get(),
        None,
        7,
        message,
        0,
        "turn b".to_string(),
        None,
        None,
        None,
        None,
        0,
    );
    state.turn_nonce = token.turn_nonce().map(str::to_owned);
    state.source_message_ids = vec![message];
    state.busy_followup_retry_user_msg_id = message;
    state.set_followup_requeue_context(None, false, false, Vec::new(), true);
    let created = inflight::save_inflight_state_create_new(&state).is_ok();
    (token, state, created)
}

/// B admitted between A's release and retirement is deferred once (headless: Conflict) and
/// then starts once; a B admitted after it is untouched by A's late duplicate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turns_admitted_around_the_retirement_keep_their_input_and_row() {
    with_isolated_runtime_root(|| async {
        for (index, headless) in [false, true].into_iter().enumerate() {
            let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
            let provider = ProviderKind::Codex;
            let channel = ChannelId::new(648_540 + index as u64);
            busy(&shared, channel, Some("episode-a")).await;
            drifted_row(channel, Some("episode-a"));
            let deferred = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let (hook_shared, hook_deferred) = (shared.clone(), deferred.clone());
            let runtime = tokio::runtime::Handle::current();
            set_before_cas(
                channel.get(),
                Box::new(move || {
                    tokio::task::block_in_place(|| {
                        runtime.block_on(async {
                            let (token, state, created) =
                                start_turn(&hook_shared, channel, 648_601).await;
                            assert!(!created, "A's row still holds the channel");
                            if headless {
                                crate::services::discord::mailbox_finish::unwind_unstarted_turn(
                                    &hook_shared,
                                    channel,
                                    &token,
                                )
                                .await;
                                return;
                            }
                            let reason = "foreign_row_start_deferred";
                            let queued =
                                crate::services::discord::live_bridge::defer_unstarted_turn(
                                    &hook_shared,
                                    &ProviderKind::Codex,
                                    &state,
                                    &token,
                                    true,
                                    reason,
                                )
                                .await;
                            assert!(queued);
                            hook_deferred.fetch_add(1, Ordering::Relaxed);
                        })
                    })
                }),
            );
            let key = key(&shared, channel, Some("episode-a"));
            shared
                .turn_finalizer
                .submit_stale_busy_cancel(
                    key,
                    provider.clone(),
                    Some("episode-a".to_string()),
                    TMUX.to_string(),
                    shared.clone(),
                )
                .await;
            assert_eq!(row_bytes(channel), None, "A's row retired");
            let snapshot = crate::services::discord::mailbox_snapshot(&shared, channel).await;
            assert!(snapshot.cancel_token.is_none(), "B's claim was released");
            if headless {
                assert!(
                    snapshot.intervention_queue.is_empty(),
                    "the caller keeps the input"
                );
                continue;
            }
            assert_eq!(deferred.load(Ordering::Relaxed), 1);
            let taken = crate::services::discord::idle_queue_take_next_soft_if_ready(
                &shared, &provider, channel,
            )
            .await;
            let (item, _, _lease) = taken.into_intervention().expect("B requeued");
            assert_eq!(item.message_id.get(), 648_601);
            let (b_token, mut b_row, created) = start_turn(&shared, channel, 648_601).await;
            assert!(created, "B starts once after the retirement");
            let entry = b_row.clone();
            assert_eq!(
                inflight::patch_bridge_entry_state_if_identity_unchanged(
                    &entry, &mut b_row, "test"
                ),
                GuardedSaveOutcome::Saved
            );
            let b_bytes = row_bytes(channel);
            let late = shared
                .turn_finalizer
                .submit_stale_busy_cancel(
                    key,
                    provider.clone(),
                    Some("episode-a".to_string()),
                    TMUX.to_string(),
                    shared.clone(),
                )
                .await;
            assert!(matches!(late, FinalizeOutcome::AlreadyFinalized));
            let live = crate::services::discord::mailbox_snapshot(&shared, channel).await;
            assert!(Arc::ptr_eq(live.cancel_token.as_ref().unwrap(), &b_token));
            assert!(!b_token.cancelled.load(Ordering::Acquire));
            assert_eq!(row_bytes(channel), b_bytes, "B's row bytes unchanged");
            assert!(live.intervention_queue.is_empty());
        }
    })
    .await;
}

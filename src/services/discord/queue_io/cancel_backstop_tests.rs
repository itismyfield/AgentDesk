use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use poise::serenity_prelude::{ChannelId, HttpBuilder, MessageId, UserId};

use crate::services::discord::bot_runtime::saturating_decrement_global_active;
use crate::services::discord::queue_io::backstop::{
    BackstopSlot, DEFERRED_IDLE_QUEUE_KICKOFF_INITIAL_DELAY,
};
use crate::services::discord::queue_io::*;
use crate::services::discord::{
    SharedData, increment_global_active, make_shared_data_for_tests, queue_persistence_context,
};
use crate::services::provider::ProviderKind;

use crate::services::discord::health::{HealthRegistry, schedule_pending_queue_drain_after_cancel};
use crate::services::discord::inflight::{
    InflightTurnState, inflight_runtime_root, inflight_state_path, save_inflight_state,
};
use crate::services::discord::turn_finalizer::test_support::missing_tmux_fixture;
use crate::services::provider::CancelToken;
use crate::services::turn_orchestrator::{Intervention, InterventionMode};

fn queued(message: MessageId) -> Intervention {
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: false,
        message_id: message,
        queued_generation: crate::services::discord::runtime_store::process_generation(),
        source_message_ids: vec![message],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: "preserved source after cancellation".into(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

async fn yield_tasks() {
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn cancelled_anchor_is_rechecked_on_later_slow_backstop_cycle() {
    let root = tempfile::tempdir().expect("isolated runtime root");
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let _tmux = missing_tmux_fixture(&root);
    let channel = ChannelId::new(6_016_201_000);
    let provider = ProviderKind::Claude;
    let shared = make_shared_data_for_tests();
    let registry = HealthRegistry::new();
    registry.register("claude".into(), shared.clone()).await;
    let token = Arc::new(CancelToken::new());
    token.bind_unmanaged_session_name("AgentDesk-claude-cancel-backstop-terminal");
    assert!(
        shared
            .mailbox(channel)
            .try_start_turn(
                token.clone(),
                UserId::new(7),
                MessageId::new(channel.get() + 1)
            )
            .await
    );
    token.cancelled.store(true, Ordering::Relaxed);
    increment_global_active(&shared, "cancel_backstop_fixture");
    shared
        .mailbox(channel)
        .replace_queue(
            vec![queued(MessageId::new(channel.get() + 2))],
            queue_persistence_context(&shared, &provider, channel),
        )
        .await;
    let mut inflight = InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        7,
        channel.get() + 1,
        0,
        "source owner still holds its row".into(),
        None,
        token.tmux_session_name(),
        None,
        None,
        0,
    );
    inflight.turn_nonce = token.turn_nonce().map(str::to_owned);
    save_inflight_state(&inflight).expect("persist isolated source owner");
    let row_path = inflight_state_path(
        &inflight_runtime_root().expect("isolated inflight root"),
        &provider,
        channel.get(),
    );
    let row_before = std::fs::read(&row_path).unwrap();
    let kicks_after_release = Arc::new(AtomicUsize::new(0));
    let witnessed_kicks = kicks_after_release.clone();
    let _hook = set_idle_queue_kick_hook_for_tests(Arc::new(move |runtime, _, candidate, _| {
        let witnessed_kicks = witnessed_kicks.clone();
        Box::pin(async move {
            if candidate == channel
                && runtime
                    .mailbox(candidate)
                    .snapshot()
                    .await
                    .cancel_token
                    .is_none()
            {
                witnessed_kicks.fetch_add(1, Ordering::SeqCst);
            }
            None
        })
    }));

    let drain = schedule_pending_queue_drain_after_cancel(
        &registry,
        "claude",
        channel,
        "cancel_backstop_fixture",
    )
    .await;
    assert!(
        drain.scheduled,
        "the real cancellation drain owns the queued backlog"
    );
    assert_eq!(drain.queue_depth_after, Some(1));
    let queue_before = format!(
        "{:?}",
        shared.mailbox(channel).snapshot().await.intervention_queue
    );
    yield_tasks().await;
    tokio::time::advance(DEFERRED_IDLE_QUEUE_KICKOFF_INITIAL_DELAY).await;
    wait_observation("the real initial cancellation kickoff completed", || {
        support::backstop_waiting(channel)
    })
    .await;
    fire(channel).await;
    let held = shared.mailbox(channel).snapshot().await;
    assert!(
        held.cancel_token
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &token)),
        "the first slow cycle cannot bypass the inflight source owner"
    );
    assert_eq!(std::fs::read(&row_path).unwrap(), row_before);
    assert_eq!(format!("{:?}", held.intervention_queue), queue_before);
    assert_eq!(kicks_after_release.load(Ordering::SeqCst), 0);

    // Only the isolated source owner's record disappears; the measured pane is still missing.
    std::fs::remove_file(&row_path).expect("remove isolated source-owner fixture row");
    fire(channel).await;
    let after = shared.mailbox(channel).snapshot().await;
    assert!(
        after.cancel_token.is_none(),
        "a later slow cycle must re-evaluate and release the cancelled anchor after its inflight owner disappears"
    );
    assert_eq!(format!("{:?}", after.intervention_queue), queue_before);
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
    assert!(
        kicks_after_release.load(Ordering::SeqCst) > 0,
        "the existing kickoff path is reached only after the guarded anchor release"
    );
    assert!(
        std::fs::read_to_string(root.path().join("tmux.calls"))
            .unwrap()
            .contains("has-session"),
        "terminal evidence came from a measured local tmux probe"
    );
}

use crate::services::discord::inflight::RelayOwnerKind;
use crate::services::discord::queue_io::cancel_backstop_test_support as support;
use crate::services::discord::turn_finalizer::{GuardedFinishResidue, TurnKey};
use crate::services::discord::zombie_foreground_release::cancel_backstop_test_support as release_support;
use std::time::Duration;

async fn wait_observation(label: &str, mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {label}"
        );
        tokio::task::yield_now().await;
    }
}

async fn wait_idle(shared: &Arc<SharedData>, channel: ChannelId) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while shared
        .mailbox(channel)
        .snapshot()
        .await
        .cancel_token
        .is_some()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for guarded mailbox release"
        );
        tokio::task::yield_now().await;
    }
}

async fn anchor_fixture(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    cancelled: bool,
    inflight: bool,
) -> (Arc<CancelToken>, Option<std::path::PathBuf>) {
    let token = Arc::new(CancelToken::new());
    token.bind_unmanaged_session_name(&format!("AgentDesk-claude-cancel-unit-{}", channel.get()));
    assert!(
        shared
            .mailbox(channel)
            .try_start_turn(
                token.clone(),
                UserId::new(7),
                MessageId::new(channel.get() + 1)
            )
            .await
    );
    token.cancelled.store(cancelled, Ordering::Relaxed);
    increment_global_active(shared, "cancel_backstop_unit_fixture");
    shared
        .mailbox(channel)
        .replace_queue(
            vec![queued(MessageId::new(channel.get() + 2))],
            queue_persistence_context(shared, &ProviderKind::Claude, channel),
        )
        .await;
    let row = if inflight {
        let mut row = InflightTurnState::new(
            ProviderKind::Claude,
            channel.get(),
            None,
            7,
            channel.get() + 1,
            0,
            "held source owner".into(),
            None,
            token.tmux_session_name(),
            None,
            None,
            0,
        );
        row.turn_nonce = token.turn_nonce().map(str::to_owned);
        save_inflight_state(&row).unwrap();
        Some(inflight_state_path(
            &inflight_runtime_root().unwrap(),
            &ProviderKind::Claude,
            channel.get(),
        ))
    } else {
        None
    };
    (token, row)
}

async fn arm(shared: &Arc<SharedData>, channel: ChannelId) -> Arc<BackstopSlot> {
    assert!(
        arm_slow_idle_queue_backstop_if_queue_nonempty(
            shared,
            &ProviderKind::Claude,
            channel,
            "cancel_backstop_unit_fixture"
        )
        .await
    );
    wait_observation("backstop sleep registration", || {
        support::backstop_waiting(channel)
    })
    .await;
    shared
        .restart
        .deferred_hook_channels
        .get(&channel)
        .expect("one armed slot")
        .clone()
}

async fn fire(channel: ChannelId) {
    let before = support::completed_fires(channel);
    tokio::time::advance(DEFERRED_IDLE_QUEUE_BACKSTOP_DELAY).await;
    wait_observation("actual slow cycle completion", || {
        support::completed_fires(channel) > before
    })
    .await;
}

async fn assert_owner_kept(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    token: &Arc<CancelToken>,
    queue: &str,
) {
    let snapshot = shared.mailbox(channel).snapshot().await;
    assert!(
        snapshot
            .cancel_token
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, token))
    );
    assert_eq!(
        snapshot.active_user_message_id,
        Some(MessageId::new(channel.get() + 1))
    );
    assert_eq!(format!("{:?}", snapshot.intervention_queue), queue);
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
}

fn record_kicks(channel: ChannelId) -> (Arc<AtomicUsize>, IdleQueueKickHookResetForTests) {
    let count = Arc::new(AtomicUsize::new(0));
    let captured = count.clone();
    let hook = set_idle_queue_kick_hook_for_tests(Arc::new(move |_, _, candidate, _| {
        let count = captured.clone();
        Box::pin(async move {
            if candidate == channel {
                count.fetch_add(1, Ordering::SeqCst);
            }
            None
        })
    }));
    (count, hook)
}

async fn routing_http(
    channel: ChannelId,
) -> (
    Arc<AtomicUsize>,
    crate::services::discord::shared_state::test_rest::Guard,
    tokio::task::JoinHandle<()>,
) {
    let requests = Arc::new(AtomicUsize::new(0));
    let captured = requests.clone();
    let app = axum::Router::new().fallback(move |method: axum::http::Method, uri: axum::http::Uri| {
        captured.fetch_add(1, Ordering::SeqCst);
        async move {
            assert_eq!(method, axum::http::Method::GET, "the live guard must not post queued input");
            assert!(uri.path().starts_with("/api/v10/channels/"));
            axum::Json(serde_json::json!({
                "id": channel.get().to_string(), "type": 0, "name": "queue-claude", "guild_id": "6016200",
                "position": 0, "permission_overwrites": [], "nsfw": false, "parent_id": null,
            }))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = Arc::new(
        HttpBuilder::new("cancel-test-token")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build(),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let rest = crate::services::discord::shared_state::test_rest::install(http);
    (requests, rest, server)
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn live_foreground_consumes_its_real_guard_skip_request_without_rearming() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(6_016_202_100);
    let (token, _) = anchor_fixture(&shared, channel, false, false).await;
    shared.settings.write().await.allowed_channel_ids = vec![channel.get()];
    shared
        .http
        .cached_bot_token
        .set("cancel-test-token".into())
        .unwrap();
    let (requests, _rest, server) = routing_http(channel).await;
    let queue_before = format!(
        "{:?}",
        shared.mailbox(channel).snapshot().await.intervention_queue
    );
    schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        ProviderKind::Claude,
        channel,
        "real_guard_skip_fixture",
    );
    wait_observation("real initial kickoff completed before slow sleep", || {
        support::backstop_waiting(channel)
    })
    .await;
    assert!(
        requests.load(Ordering::SeqCst) > 0,
        "actual Discord REST routing precedes the mailbox guard"
    );
    let slot = shared
        .restart
        .deferred_hook_channels
        .get(&channel)
        .unwrap()
        .clone();
    assert!(
        slot.pending_request.load(Ordering::Acquire),
        "actual guard-skip armed the occupied slot"
    );
    let fired_before = support::completed_fires(channel);
    fire(channel).await;
    wait_observation("live completion owner retires the slow task", || {
        !shared.restart.deferred_hook_channels.contains_key(&channel)
    })
    .await;
    assert!(
        !slot.pending_request.load(Ordering::Acquire),
        "the real guard's own arm request was evaluated once"
    );
    assert_owner_kept(&shared, channel, &token, &queue_before).await;
    assert!(!token.cancelled.load(Ordering::Relaxed));
    assert_eq!(
        shared.restart.deferred_hook_backlog.load(Ordering::Relaxed),
        0
    );
    let requests_after = requests.load(Ordering::SeqCst);
    for _ in 0..5 {
        tokio::time::advance(DEFERRED_IDLE_QUEUE_BACKSTOP_DELAY).await;
        yield_tasks().await;
    }
    assert_eq!(
        support::completed_fires(channel),
        fired_before + 1,
        "a self-request cannot create a live-turn retry loop"
    );
    assert_eq!(requests.load(Ordering::SeqCst), requests_after);
    server.abort();
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn cancelled_live_inflight_is_preserved_for_five_actual_slow_cycles() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let _tmux = missing_tmux_fixture(&root);
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(6_016_202_200);
    let (token, row) = anchor_fixture(&shared, channel, true, true).await;
    let row = row.unwrap();
    let row_before = std::fs::read(&row).unwrap();
    let queue_before = format!(
        "{:?}",
        shared.mailbox(channel).snapshot().await.intervention_queue
    );
    let (kicks, _hook) = record_kicks(channel);
    let slot = arm(&shared, channel).await;
    let before = support::completed_fires(channel);
    for index in 1..=5 {
        fire(channel).await;
        wait_observation("held source owner retained its slow retry", || {
            support::backstop_waiting(channel)
        })
        .await;
        assert_eq!(support::completed_fires(channel), before + index);
        assert_owner_kept(&shared, channel, &token, &queue_before).await;
        assert_eq!(std::fs::read(&row).unwrap(), row_before);
        assert!(Arc::ptr_eq(
            shared
                .restart
                .deferred_hook_channels
                .get(&channel)
                .unwrap()
                .value(),
            &slot
        ));
        assert_eq!(
            shared.restart.deferred_hook_backlog.load(Ordering::Relaxed),
            1
        );
        assert_eq!(
            kicks.load(Ordering::SeqCst),
            0,
            "a retained inflight owner cannot reach kickoff"
        );
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn matching_residue_keeps_release_priority_over_the_cancel_backstop() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let _tmux = missing_tmux_fixture(&root);
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(6_016_205_000);
    let (token, _) = anchor_fixture(&shared, channel, true, false).await;
    let snapshot = shared.mailbox(channel).snapshot().await;
    let queue_before = format!("{:?}", snapshot.intervention_queue);
    let residue = GuardedFinishResidue {
        expected_user_msg_id: channel.get() + 1,
        active_user_msg_id: channel.get() + 1,
        generation: 0,
        provider: ProviderKind::Claude,
        terminal_turn_nonce: snapshot.active_turn_nonce.clone(),
        active_turn_nonce: snapshot.active_turn_nonce.clone(),
        observed_before: std::time::Instant::now(),
        allow_completion_cleanup: false,
        terminal_was_cancel: true,
    };
    assert!(residue.matches_observed_owner(&snapshot));
    shared
        .turn_finalizer
        .guarded_finish_residues()
        .insert(channel, residue);
    let (kicks, _hook) = record_kicks(channel);
    arm(&shared, channel).await;
    fire(channel).await;
    assert_owner_kept(&shared, channel, &token, &queue_before).await;
    assert!(
        shared
            .turn_finalizer
            .guarded_finish_residues()
            .contains_key(&channel)
    );
    assert_eq!(kicks.load(Ordering::SeqCst), 0);
    assert!(
        !root.path().join("tmux.calls").exists(),
        "matching residue is judged before zombie terminal probes"
    );

    shared.turn_finalizer.register_start(
        TurnKey::new(channel, channel.get() + 1, 0).with_episode_nonce(token.turn_nonce()),
        ProviderKind::Claude,
        RelayOwnerKind::None,
        &shared,
    );
    yield_tasks().await;
    tokio::time::advance(Duration::from_secs(1)).await;
    wait_idle(&shared, channel).await;
    wait_observation("existing reconciler consumed its matching residue", || {
        !shared
            .turn_finalizer
            .guarded_finish_residues()
            .contains_key(&channel)
    })
    .await;
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
    assert_eq!(
        format!(
            "{:?}",
            shared.mailbox(channel).snapshot().await.intervention_queue
        ),
        queue_before
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn matching_residue_inserted_after_terminal_evidence_preserves_its_owner() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let _tmux = missing_tmux_fixture(&root);
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(6_016_205_100);
    let (token, _) = anchor_fixture(&shared, channel, true, false).await;
    let queue_before = format!(
        "{:?}",
        shared.mailbox(channel).snapshot().await.intervention_queue
    );
    assert!(
        !shared
            .turn_finalizer
            .guarded_finish_residues()
            .contains_key(&channel),
        "no earlier residue check can mask the mutation boundary"
    );
    let barrier = release_support::install_release_pause(channel);
    let (kicks, _hook) = record_kicks(channel);
    let slot = arm(&shared, channel).await;
    let before = support::completed_fires(channel);
    tokio::time::advance(DEFERRED_IDLE_QUEUE_BACKSTOP_DELAY).await;
    barrier.wait(Duration::from_secs(10)).await;
    assert!(
        std::fs::read_to_string(root.path().join("tmux.calls"))
            .unwrap()
            .contains("has-session"),
        "the residue arrives only after the actual terminal Release evidence"
    );
    let observed = shared.mailbox(channel).snapshot().await;
    assert!(
        observed
            .cancel_token
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &token))
    );
    let residue = GuardedFinishResidue {
        expected_user_msg_id: channel.get() + 1,
        active_user_msg_id: channel.get() + 1,
        generation: 0,
        provider: ProviderKind::Claude,
        terminal_turn_nonce: observed.active_turn_nonce.clone(),
        active_turn_nonce: observed.active_turn_nonce.clone(),
        observed_before: std::time::Instant::now(),
        allow_completion_cleanup: false,
        terminal_was_cancel: true,
    };
    assert!(residue.matches_observed_owner(&observed));
    let residue_before = format!("{residue:?}");
    shared
        .turn_finalizer
        .guarded_finish_residues()
        .insert(channel, residue);
    barrier.release();
    wait_observation("late-residue candidate completed", || {
        support::completed_fires(channel) > before
    })
    .await;
    wait_observation("late residue retained the recovery owner", || {
        support::backstop_waiting(channel)
    })
    .await;
    assert_owner_kept(&shared, channel, &token, &queue_before).await;
    assert_eq!(release_support::finish_status(channel), None);
    assert_eq!(kicks.load(Ordering::SeqCst), 0);
    assert_eq!(
        format!(
            "{:?}",
            shared
                .turn_finalizer
                .guarded_finish_residues()
                .get(&channel)
                .expect("the existing residue retains release responsibility")
                .value()
        ),
        residue_before
    );
    assert!(Arc::ptr_eq(
        shared
            .restart
            .deferred_hook_channels
            .get(&channel)
            .unwrap()
            .value(),
        &slot
    ));
    assert_eq!(
        shared.restart.deferred_hook_backlog.load(Ordering::Relaxed),
        1
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn external_arm_at_shutdown_is_inherited_by_the_original_backstop_task() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(6_016_215_000);
    let (token, _) = anchor_fixture(&shared, channel, false, false).await;
    let queue_before = format!(
        "{:?}",
        shared.mailbox(channel).snapshot().await.intervention_queue
    );
    let (kicks, _hook) = record_kicks(channel);
    let barrier = support::ShutdownRace::install(channel);
    let slot = arm(&shared, channel).await;
    tokio::time::advance(DEFERRED_IDLE_QUEUE_BACKSTOP_DELAY).await;
    assert!(
        barrier.wait(Duration::from_secs(10)).await,
        "the live-owner cycle reached its actual shutdown boundary"
    );
    let before = support::completed_fires(channel);
    assert_eq!(before, 1);
    assert!(!slot.pending_request.load(Ordering::Acquire));
    let finished = crate::services::discord::mailbox_finish::mailbox_finish_judged_turn(
        &shared,
        &ProviderKind::Claude,
        channel,
        Some(&token),
        crate::services::discord::mailbox_finish::MailboxLookup::Peek,
    )
    .await;
    assert!(matches!(
        finished,
        crate::services::turn_orchestrator::TokenFinish::Finished(_)
    ));
    saturating_decrement_global_active(&shared);
    assert!(
        !arm_slow_idle_queue_backstop_if_queue_nonempty(
            &shared,
            &ProviderKind::Claude,
            channel,
            "external_shutdown_arm_fixture"
        )
        .await,
        "external arm coalesces into the task that has not shut down yet"
    );
    assert!(slot.pending_request.load(Ordering::Acquire));
    barrier.release();
    wait_observation(
        "inherited request evaluated without another 60s delay",
        || support::completed_fires(channel) > before,
    )
    .await;
    wait_observation("inherited request retained queued work", || {
        support::backstop_waiting(channel)
    })
    .await;
    assert!(Arc::ptr_eq(
        shared
            .restart
            .deferred_hook_channels
            .get(&channel)
            .unwrap()
            .value(),
        &slot
    ));
    assert!(!slot.pending_request.load(Ordering::Acquire));
    assert_eq!(
        shared.restart.deferred_hook_backlog.load(Ordering::Relaxed),
        1
    );
    assert!(kicks.load(Ordering::SeqCst) > 0);
    assert_eq!(
        format!(
            "{:?}",
            shared.mailbox(channel).snapshot().await.intervention_queue
        ),
        queue_before
    );
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);

    shared
        .mailbox(channel)
        .replace_queue(
            Vec::new(),
            queue_persistence_context(&shared, &ProviderKind::Claude, channel),
        )
        .await;
    slot.wake.notify_one();
    wait_observation("empty queue retired original task", || {
        !shared.restart.deferred_hook_channels.contains_key(&channel)
    })
    .await;
    assert_eq!(
        shared.restart.deferred_hook_backlog.load(Ordering::Relaxed),
        0
    );
}

/// The HTTP queued-input cancel against the `/cancel-queued` functions on a busy V2 mailbox.
mod waiting_input_cancel {
    use super::*;
    use crate::services::discord::health::register_inject_runtime;
    use crate::services::discord::health::waiting_inputs::WaitingCancelReport;
    use crate::services::provider::CancelToken;
    use crate::services::turn_orchestrator::queued_head::v2::Owner;
    use crate::services::turn_orchestrator::{
        ActiveTurnKind, QueueExitKind, pending_queue_item_to_intervention, v2_queue,
    };
    use axum::http::StatusCode;

    const ACTIVE: u64 = 1_000_000_000_000_849_700;
    const ITEMS: [(u64, u64, bool); 3] = [
        (7, 1_000_000_000_000_849_701, false),
        (9, 1_000_000_000_000_849_702, true),
        (1, 1_000_000_000_000_849_703, false),
    ];

    struct Rig {
        registry: Arc<HealthRegistry>,
        shared: Arc<SharedData>,
        channel: ChannelId,
        token: Arc<CancelToken>,
    }

    /// A V2 mailbox mid-turn on `ACTIVE`, with a user, a bot and a synthetic input waiting.
    async fn busy_rig(channel: u64, pool: Option<sqlx::PgPool>) -> Rig {
        busy_rig_of(channel, pool, &ITEMS).await
    }

    /// `busy_rig` with `items` waiting instead; a repeated ID gets its own ticket.
    async fn busy_rig_of(
        channel: u64,
        pool: Option<sqlx::PgPool>,
        items: &[(u64, u64, bool)],
    ) -> Rig {
        let registry = Arc::new(HealthRegistry::new());
        let shared = register_inject_runtime(&registry, &[channel], pool).await;
        let _ = shared.http.cached_bot_token.set("Bot test-token".into());
        let channel = ChannelId::new(channel);
        let persistence = queue_persistence_context(&shared, &ProviderKind::Claude, channel);
        let (path, namespace) = v2_queue(&persistence, channel).unwrap();
        let handle = shared.mailbox(channel);
        handle.v2_adopt(path, namespace).await.unwrap();
        let token = Arc::new(CancelToken::new());
        let (owner, active) = (UserId::new(7), MessageId::new(ACTIVE));
        let kind = ActiveTurnKind::UserOrAgent;
        let start =
            handle.try_start_turn_adopting(token.clone(), owner, active, kind, None, persistence);
        assert!(start.await.started);
        for (n, &(author, id, bot)) in items.iter().enumerate() {
            let item = serde_json::from_value(serde_json::json!({"author_id": author,
                "author_is_bot": bot, "message_id": id, "source_message_ids": [id],
                "channel_id": channel.get(), "queued_generation": 5,
                "text": format!("input {id} #{n}")}));
            let context = serde_json::json!({"origin": "headless"});
            let repeated = items[..n].iter().any(|earlier| earlier.1 == id);
            let ticket = if repeated {
                format!("t-{id}-{n}")
            } else {
                format!("t-{id}")
            };
            let admitted = handle.v2_admit_ticket_with_context(item.unwrap(), ticket, context);
            admitted.await.unwrap();
        }
        Rig {
            registry,
            shared,
            channel,
            token,
        }
    }

    impl Rig {
        async fn ids(&self) -> Vec<u64> {
            let inputs = self.registry.waiting_inputs(self.channel, None).await;
            let Ok((_, inputs)) = inputs else {
                panic!("waiting inputs unreadable")
            };
            inputs.iter().map(|input| input.message_id).collect()
        }

        async fn cancel(&self, target: Option<u64>) -> WaitingCancelReport {
            let target = target.map(MessageId::new);
            let report = self
                .registry
                .cancel_waiting_inputs(self.channel, None, target)
                .await;
            report.unwrap_or_else(|_| panic!("cancel refused"))
        }

        /// Message IDs that got the 🚫 queue-exit reaction.
        fn banned(&self) -> Vec<u64> {
            let ops = self.shared.turn_view_reconciler.ops().into_iter();
            let ops =
                ops.filter(|op| op.target.channel_id == self.channel && op.add && op.emoji == '🚫');
            ops.map(|op| op.target.message_id.get()).collect()
        }

        async fn assert_turn_runs(&self) {
            let snapshot = self.shared.mailbox(self.channel).snapshot().await;
            assert!(
                !self
                    .token
                    .cancelled
                    .load(std::sync::atomic::Ordering::SeqCst)
            );
            assert_eq!(
                snapshot.active_user_message_id,
                Some(MessageId::new(ACTIVE))
            );
        }
    }

    /// The HTTP cancel removes exactly what `/cancel-queued`'s functions remove, with the same 🚫
    /// reactions, and leaves the running turn alone, on a tmux channel and on a Herdr channel.
    #[tokio::test(flavor = "current_thread")]
    async fn http_cancel_matches_the_slash_command_on_both_hosts() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let [(_, user, _), (_, bot, _), (_, synthetic, _)] = ITEMS;
        for (herdr, base) in [(false, 7_849_710), (true, 7_849_720)] {
            let _host = crate::services::turn_host::force_switch_for_test(Some(herdr));
            let (api, slash) = (busy_rig(base, None).await, busy_rig(base + 1, None).await);

            let (provider, listed) = api
                .registry
                .waiting_inputs(api.channel, None)
                .await
                .ok()
                .unwrap();
            assert_eq!(provider.as_deref(), Some("claude"));
            let listed: Vec<_> = (listed.iter())
                .map(|input| (input.message_id, input.author_kind, input.source))
                .collect();
            let expected = [(synthetic, "synthetic"), (bot, "bot"), (user, "user")];
            assert_eq!(
                listed,
                expected.map(|(id, kind)| (id, kind, "queued")),
                "herdr={herdr}"
            );

            let one = api.cancel(Some(bot)).await;
            assert_eq!(
                (one.outcome, one.removed_count, one.remaining),
                ("cancelled", 1, Some(2))
            );
            assert_eq!(one.removed[0].message_id, bot);
            let shared = &slash.shared;
            let removed = mailbox_cancel_queued_primary_message(
                shared,
                &ProviderKind::Claude,
                slash.channel,
                MessageId::new(bot),
            );
            assert!(removed.await.removed.is_some());
            assert_eq!(api.ids().await, [synthetic, user]);
            assert_eq!(slash.ids().await, api.ids().await);
            assert_eq!((api.banned(), slash.banned()), (vec![bot], vec![bot]));

            for gone in [bot, 1_000_000_000_000_849_799, ACTIVE] {
                let none = api.cancel(Some(gone)).await;
                assert_eq!(
                    (none.outcome, none.removed_count, none.remaining),
                    ("not_waiting", 0, Some(2))
                );
            }

            let all = api.cancel(None).await;
            let cleared =
                mailbox_cancel_all_waiting(shared, &ProviderKind::Claude, slash.channel).await;
            assert_eq!(
                (all.outcome, all.removed_count, all.remaining),
                ("cancelled", 2, Some(0))
            );
            assert_eq!(
                all.removed_count,
                cleared.queued.len() + cleared.retained.len()
            );
            assert!(api.ids().await.is_empty() && slash.ids().await.is_empty());
            assert_eq!(
                (api.banned(), slash.banned()),
                (vec![bot, user], vec![bot, user])
            );
            api.assert_turn_runs().await;
            slash.assert_turn_runs().await;
        }
    }

    /// Every input a queued-input cancel removes leaves a `cancel_queue_discard` row.
    #[tokio::test(flavor = "current_thread")]
    async fn queued_input_cancel_records_cancel_queue_discard_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let rig = busy_rig(7_849_730, Some(pool.clone())).await;
        rig.cancel(Some(ITEMS[0].1)).await;
        rig.cancel(None).await;
        let sql = "SELECT message_id FROM relay_dead_letter WHERE kind = 'cancel_queue_discard' \
                   AND channel_id = $1 ORDER BY message_id";
        let rows: Vec<String> = sqlx::query_scalar(sql)
            .bind(rig.channel.get().to_string())
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(rows, ITEMS.map(|item| item.1.to_string()));
        rig.assert_turn_runs().await;
        pool.close().await;
        db.drop().await;
    }

    const MERGED: [u64; 2] = [1_000_000_000_000_849_711, 1_000_000_000_000_849_712];

    /// A mailbox without a V2 owner mid-turn on `ACTIVE`, holding one input merged from `MERGED`.
    async fn legacy_rig(channel: u64, pool: Option<sqlx::PgPool>) -> Rig {
        legacy_rig_in(Arc::new(HealthRegistry::new()), channel, pool).await
    }

    /// `legacy_rig` on a runtime registered in `registry`, beside any runtimes already there.
    async fn legacy_rig_in(
        registry: Arc<HealthRegistry>,
        channel: u64,
        pool: Option<sqlx::PgPool>,
    ) -> Rig {
        let shared = register_inject_runtime(&registry, &[channel], pool).await;
        let _ = shared.http.cached_bot_token.set("Bot test-token".into());
        let channel = ChannelId::new(channel);
        let handle = shared.mailbox(channel);
        let token = Arc::new(CancelToken::new());
        let started = handle.try_start_turn(token.clone(), UserId::new(7), MessageId::new(ACTIVE));
        assert!(started.await);
        for id in MERGED {
            let item = serde_json::from_value(serde_json::json!({"author_id": 7,
                "message_id": id, "source_message_ids": [id], "channel_id": channel.get(),
                "queued_generation": 5, "merge_consecutive": true, "text": format!("part {id}")}));
            let (now, instant) = (std::time::SystemTime::now(), std::time::Instant::now());
            let input = pending_queue_item_to_intervention(item.unwrap(), now, instant);
            let persistence = queue_persistence_context(&shared, &ProviderKind::Claude, channel);
            assert!(handle.enqueue(input, persistence).await.enqueued);
        }
        let rig = Rig {
            registry,
            shared,
            channel,
            token,
        };
        assert_eq!(rig.queued().await, [MERGED.to_vec()], "fixture must merge");
        rig
    }

    impl Rig {
        /// Source IDs of each input in the mailbox's own queue.
        async fn queued(&self) -> Vec<Vec<u64>> {
            let snapshot = self.shared.mailbox(self.channel).snapshot().await;
            let queue = snapshot.intervention_queue.iter();
            queue
                .map(|i| i.source_message_ids.iter().map(|id| id.get()).collect())
                .collect()
        }

        async fn post(&self, pool: &sqlx::PgPool, body: &str) -> (StatusCode, serde_json::Value) {
            self.post_as(pool, body, Some("application/json")).await
        }

        async fn post_as(
            &self,
            pool: &sqlx::PgPool,
            body: &str,
            content_type: Option<&str>,
        ) -> (StatusCode, serde_json::Value) {
            let uri = format!("/channels/{}/queued-inputs/cancel", self.channel.get());
            self.call(pool, "POST", uri, body, content_type).await
        }

        async fn call(
            &self,
            pool: &sqlx::PgPool,
            method: &str,
            uri: String,
            body: &str,
            content_type: Option<&str>,
        ) -> (StatusCode, serde_json::Value) {
            use tower::ServiceExt;
            let registry = Some(self.registry.clone());
            let app =
                crate::server::routes::herdr_terminate_test_app(None, registry, Some(pool.clone()));
            let request = axum::http::Request::builder().method(method).uri(uri);
            let request = match content_type {
                Some(value) => request.header("content-type", value),
                None => request,
            };
            let mut request = request
                .body(axum::body::Body::from(body.to_owned()))
                .unwrap();
            let peer: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
            request
                .extensions_mut()
                .insert(axum::extract::ConnectInfo(peer));
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20);
            let body = serde_json::from_slice(&bytes.await.unwrap());
            (status, body.unwrap_or_default())
        }

        async fn discarded_rows(&self, pool: &sqlx::PgPool) -> Vec<u64> {
            let sql = "SELECT message_id FROM relay_dead_letter WHERE kind = \
                       'cancel_queue_discard' AND channel_id = $1 ORDER BY message_id";
            let rows: Vec<String> = sqlx::query_scalar(sql)
                .bind(self.channel.get().to_string())
                .fetch_all(pool)
                .await
                .unwrap();
            rows.iter().map(|id| id.parse().unwrap()).collect()
        }
    }

    fn removed_ids(body: &serde_json::Value) -> Vec<u64> {
        let removed = body["removed"].as_array().cloned().unwrap_or_default();
        let ids = removed.iter().map(|input| input["message_id"].as_str());
        ids.map(|id| id.unwrap_or_default().parse().unwrap_or(0))
            .collect()
    }

    /// A body-less clear through the protected router gives each original of a merged input on a
    /// queue without a V2 owner its 🚫 and audit row, and the running turn goes on.
    #[tokio::test(flavor = "current_thread")]
    async fn http_clear_marks_each_merged_original_on_a_legacy_queue_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let legacy = legacy_rig(7_849_760, Some(pool.clone())).await;
        let (status, body) = legacy.post(&pool, "{}").await;
        assert_eq!(
            (status, &body["outcome"], &body["removed_count"]),
            (
                StatusCode::OK,
                &serde_json::json!("cancelled"),
                &serde_json::json!(2)
            ),
            "{body}"
        );
        assert_eq!(removed_ids(&body), MERGED);
        assert!(legacy.queued().await.is_empty());
        let mut banned = legacy.banned();
        banned.sort_unstable();
        assert_eq!(banned, MERGED);
        assert_eq!(legacy.discarded_rows(&pool).await, MERGED);
        legacy.assert_turn_runs().await;
        pool.close().await;
        db.drop().await;
    }

    /// A body-less clear through the protected router gives each input of a V2 file the mailbox has
    /// not adopted its 🚫 and audit row, and the running turn goes on.
    #[tokio::test(flavor = "current_thread")]
    async fn http_clear_marks_each_input_of_an_unadopted_v2_queue_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let v2 = busy_rig(7_849_770, Some(pool.clone())).await;
        let handle = v2.shared.mailbox(v2.channel);
        let detached = handle.v2_request(|slot| Ok(slot.take().is_some()));
        assert!(
            detached.await.unwrap(),
            "fixture must leave the V2 file unadopted"
        );
        let (status, body) = v2.post(&pool, "{}").await;
        let ids = ITEMS.map(|item| item.1);
        assert_eq!(
            (status, &body["outcome"], &body["removed_count"]),
            (
                StatusCode::OK,
                &serde_json::json!("cancelled"),
                &serde_json::json!(3)
            ),
            "{body}"
        );
        assert_eq!(removed_ids(&body), ids);
        let mut banned = v2.banned();
        banned.sort_unstable();
        assert_eq!(
            banned,
            [ids[0], ids[1]],
            "a synthetic author gets no reaction"
        );
        assert_eq!(v2.discarded_rows(&pool).await, ids);
        v2.assert_turn_runs().await;
        pool.close().await;
        db.drop().await;
    }

    /// An explicit `null` ID is refused instead of clearing, and the queue keeps every input.
    #[tokio::test(flavor = "current_thread")]
    async fn http_cancel_refuses_a_null_message_id_and_keeps_the_queue_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let legacy = legacy_rig(7_849_780, Some(pool.clone())).await;
        let (status, refused) = legacy.post(&pool, r#"{"message_id":null}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(legacy.queued().await, [MERGED.to_vec()]);
        assert!(legacy.banned().is_empty());
        legacy.assert_turn_runs().await;
        pool.close().await;
        db.drop().await;
    }

    /// A legacy clear answered through the protected router: every merged original removed, each
    /// with its 🚫 and audit row, and the running turn left alone.
    async fn assert_cleared(
        rig: &Rig,
        pool: &sqlx::PgPool,
        reply: (StatusCode, serde_json::Value),
    ) {
        let (status, body) = reply;
        assert_eq!(
            (status, &body["outcome"], &body["removed_count"]),
            (
                StatusCode::OK,
                &serde_json::json!("cancelled"),
                &serde_json::json!(2)
            ),
            "{body}"
        );
        assert_eq!(removed_ids(&body), MERGED);
        assert!(rig.queued().await.is_empty());
        let mut banned = rig.banned();
        banned.sort_unstable();
        assert_eq!(banned, MERGED);
        assert_eq!(rig.discarded_rows(pool).await, MERGED);
        rig.assert_turn_runs().await;
    }

    /// A POST with no body, with only whitespace, or with `{}` clears every waiting input, as
    /// `/cancel-queued` without an ID does.
    #[tokio::test(flavor = "current_thread")]
    async fn http_clear_accepts_an_empty_or_blank_body_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let cases = [
            (7_849_790, "", None),
            (7_849_791, " \n\t", Some("application/json")),
            (7_849_792, "{}", Some("application/json")),
        ];
        for (channel, body, content_type) in cases {
            let rig = legacy_rig(channel, Some(pool.clone())).await;
            let reply = rig.post_as(&pool, body, content_type).await;
            assert_cleared(&rig, &pool, reply).await;
        }
        pool.close().await;
        db.drop().await;
    }

    /// A runtime of the same bot started on the queue file `before` left, with no mailbox for the
    /// channel yet, as a restart finds it; `before` keeps running without its V2 owner.
    async fn restarted(before: &Rig, pool: &sqlx::PgPool) -> Rig {
        let registry = Arc::new(HealthRegistry::new());
        let channels = [before.channel.get()];
        let shared = register_inject_runtime(&registry, &channels, Some(pool.clone())).await;
        let _ = shared.http.cached_bot_token.set("Bot test-token".into());
        assert!(shared.mailboxes.peek(before.channel).is_none());
        Rig {
            registry,
            shared,
            channel: before.channel,
            token: Arc::new(CancelToken::new()),
        }
    }

    /// `busy_rig`'s V2 queue after `shape` ran on its owner, left on disk only: the owner is taken
    /// off, and the old runtime, a restarted one and the snapshot `shape` left are returned.
    async fn kept_on_disk(
        channel: u64,
        pool: &sqlx::PgPool,
        shape: impl FnOnce(&mut Owner) -> Result<(), String> + Send + 'static,
    ) -> (Rig, Rig, serde_json::Value) {
        let before = busy_rig(channel, Some(pool.clone())).await;
        let handle = before.shared.mailbox(before.channel);
        let left = handle.v2_request(move |slot| {
            let mut owner = slot.take().ok_or("fixture needs the V2 owner")?;
            shape(&mut owner)?;
            owner.json()
        });
        let left = left.await.unwrap();
        let after = restarted(&before, pool).await;
        (before, after, left)
    }

    /// An armed head over the user input on `pane`, the bot and synthetic inputs waiting behind it.
    fn arm_user_input(owner: &mut Owner, pane: &str) -> Result<(), String> {
        let attempt = serde_json::from_value(serde_json::json!({"nonce": "armed-849701",
            "provider": "claude", "target": {"host": "tmux", "owner": pane,
            "root": "/test", "execution_nonce": "execution"}, "source": {"kind": "existing",
            "session_id": "native", "transcript": "/test/log", "file": [1, 2], "offset": 0}}));
        let attempt = attempt.map_err(|error| error.to_string())?;
        let user = ITEMS[0].1;
        let prepared = move |item: &crate::services::turn_orchestrator::PendingQueueItem| {
            (item.message_id == user).then(|| (String::new(), item.text.clone()))
        };
        let key = owner.reserve_unit(attempt, prepared)?;
        owner.arm(&key, 0).map(drop)
    }

    impl Rig {
        async fn get(&self, pool: &sqlx::PgPool) -> (StatusCode, serde_json::Value) {
            let uri = format!("/channels/{}/queued-inputs", self.channel.get());
            self.call(pool, "GET", uri, "", None).await
        }

        fn listed(body: &serde_json::Value) -> Vec<u64> {
            let inputs = body["inputs"].as_array().cloned().unwrap_or_default();
            let ids = inputs.iter().map(|input| input["message_id"].as_str());
            ids.map(|id| id.unwrap_or_default().parse().unwrap_or(0))
                .collect()
        }

        async fn owner_json(&self) -> serde_json::Value {
            let handle = self.shared.mailbox(self.channel);
            let json = handle.v2_request(|slot| slot.as_ref().ok_or("no V2 owner")?.json());
            json.await.unwrap()
        }
    }

    /// Bound admission records a snapshot holds against an attempt rather than a queue slot.
    fn attempt_binds(snapshot: &serde_json::Value) -> Vec<serde_json::Value> {
        let binds = snapshot["admission_binds"].as_array().cloned();
        let binds = binds.unwrap_or_default().into_iter();
        binds
            .filter(|bind| bind["at"].to_string().contains("attempt"))
            .collect()
    }

    /// A restarted runtime with only the queue file lists every input in it, cancels one by ID with
    /// its 🚫 and audit row, and a later restart does not bring that input back.
    #[tokio::test(flavor = "current_thread")]
    async fn http_lists_and_cancels_one_input_of_a_queue_kept_only_on_disk_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (before, after, _) = kept_on_disk(7_849_800, &pool, |_| Ok(())).await;
        let [(_, user, _), (_, bot, _), (_, synthetic, _)] = ITEMS;
        let (status, listed) = after.get(&pool).await;
        assert_eq!(
            (status, &listed["count"]),
            (StatusCode::OK, &serde_json::json!(3)),
            "{listed}"
        );
        assert_eq!(Rig::listed(&listed), [synthetic, bot, user]);
        let one = format!(r#"{{"message_id":"{bot}"}}"#);
        let (status, body) = after.post(&pool, &one).await;
        assert_eq!(
            (status, &body["outcome"], &body["removed_count"]),
            (
                StatusCode::OK,
                &serde_json::json!("cancelled"),
                &serde_json::json!(1)
            ),
            "{body}"
        );
        assert_eq!(removed_ids(&body), [bot]);
        assert_eq!(body["remaining"], serde_json::json!(2), "{body}");
        assert_eq!(after.banned(), [bot]);
        assert_eq!(after.discarded_rows(&pool).await, [bot]);
        let (_, listed) = after.get(&pool).await;
        assert_eq!(Rig::listed(&listed), [synthetic, user]);
        let again = restarted(&after, &pool).await;
        let (_, listed) = again.get(&pool).await;
        assert_eq!(Rig::listed(&listed), [synthetic, user], "{listed}");
        drop(before);
        pool.close().await;
        db.drop().await;
    }

    /// The same queue left on disk, cleared without an ID, removes every input in the file.
    #[tokio::test(flavor = "current_thread")]
    async fn http_clear_cancels_a_queue_kept_only_on_disk_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (before, after, _) = kept_on_disk(7_849_805, &pool, |_| Ok(())).await;
        let (status, body) = after.post(&pool, "{}").await;
        let ids = ITEMS.map(|item| item.1);
        assert_eq!(
            (status, &body["outcome"], &body["removed_count"]),
            (
                StatusCode::OK,
                &serde_json::json!("cancelled"),
                &serde_json::json!(3)
            ),
            "{body}"
        );
        assert_eq!(removed_ids(&body), ids);
        assert_eq!(body["remaining"], serde_json::json!(0), "{body}");
        let mut banned = after.banned();
        banned.sort_unstable();
        assert_eq!(banned, [ids[0], ids[1]]);
        assert_eq!(after.discarded_rows(&pool).await, ids);
        drop(before);
        pool.close().await;
        db.drop().await;
    }

    /// A V2 file left holding only a retained input an earlier clear already cancelled: a clear on
    /// the restarted runtime removes nothing and reports nothing removed.
    #[tokio::test(flavor = "current_thread")]
    async fn http_clear_skips_retained_inputs_an_earlier_clear_cancelled_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (before, after, left) = kept_on_disk(7_849_806, &pool, |owner| {
            arm_user_input(owner, "cancel-pane-retained")?;
            owner.tick(u64::MAX / 4)?;
            owner.clear_waiting().map(drop)
        })
        .await;
        let retained = left["retained_inputs"].as_array().cloned();
        let retained = retained.unwrap_or_default();
        assert_eq!(
            retained.len(),
            1,
            "fixture must retain the user input: {left}"
        );
        assert_eq!(retained[0]["notice"]["kind"], "cleared", "{left}");
        assert_eq!(left["items"], serde_json::json!([]), "{left}");
        let (status, body) = after.post(&pool, "{}").await;
        assert_eq!(
            (status, &body["outcome"], &body["removed_count"]),
            (
                StatusCode::OK,
                &serde_json::json!("not_waiting"),
                &serde_json::json!(0)
            ),
            "{body}"
        );
        assert!(after.banned().is_empty());
        assert!(after.discarded_rows(&pool).await.is_empty());
        drop(before);
        pool.close().await;
        db.drop().await;
    }

    /// A V2 file left with an armed head and inputs waiting behind it: a clear on the restarted
    /// runtime removes only the waiting inputs and keeps the head, its attempt and its binds.
    #[tokio::test(flavor = "current_thread")]
    async fn http_clear_keeps_the_armed_head_of_an_unadopted_queue_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (before, after, left) = kept_on_disk(7_849_807, &pool, |owner| {
            arm_user_input(owner, "cancel-pane-armed")
        })
        .await;
        let [(_, user, _), (_, bot, _), (_, synthetic, _)] = ITEMS;
        assert_eq!(
            left["head_injection"]["original"]["message_id"], user,
            "{left}"
        );
        let (status, body) = after.post(&pool, "{}").await;
        assert_eq!(
            (status, &body["outcome"], &body["removed_count"]),
            (
                StatusCode::OK,
                &serde_json::json!("cancelled"),
                &serde_json::json!(2)
            ),
            "{body}"
        );
        assert_eq!(removed_ids(&body), [bot, synthetic]);
        assert_eq!(after.banned(), [bot]);
        let kept = after.owner_json().await;
        assert_eq!(kept["head_injection"], left["head_injection"], "{kept}");
        assert_eq!(attempt_binds(&kept), attempt_binds(&left), "{kept}");
        drop(before);
        pool.close().await;
        db.drop().await;
    }

    /// Two providers serve the channel; one holds a waiting input and the other only a V2 file left
    /// empty. A request naming no provider is answered by the one with the input.
    #[tokio::test(flavor = "current_thread")]
    async fn http_list_picks_the_provider_with_an_input_over_an_empty_queue_file_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let registry = Arc::new(HealthRegistry::new());
        let channel = 7_849_808;
        let codex = crate::services::discord::health::register_inject_runtime_for_provider(
            &registry,
            &[channel],
            Some(pool.clone()),
            ProviderKind::Codex,
        )
        .await;
        let persistence =
            queue_persistence_context(&codex, &ProviderKind::Codex, ChannelId::new(channel));
        let (path, namespace) = v2_queue(&persistence, ChannelId::new(channel)).unwrap();
        let handle = codex.mailbox(ChannelId::new(channel));
        handle.v2_adopt(path.clone(), namespace).await.unwrap();
        let item = serde_json::from_value(serde_json::json!({"author_id": 7,
            "message_id": ITEMS[0].1, "source_message_ids": [ITEMS[0].1],
            "channel_id": channel, "queued_generation": 5, "text": "codex input"}));
        let context = serde_json::json!({"origin": "headless"});
        let admitted =
            handle.v2_admit_ticket_with_context(item.unwrap(), "t-codex".into(), context);
        admitted.await.unwrap();
        let emptied = handle.v2_request(|slot| {
            let mut owner = slot.take().ok_or("no V2 owner")?;
            owner.clear_waiting().map(drop)
        });
        emptied.await.unwrap();
        assert!(path.exists(), "fixture must leave an empty V2 file");
        let claude = legacy_rig_in(registry, channel, Some(pool.clone())).await;
        let (status, listed) = claude.get(&pool).await;
        assert_eq!(
            (status, &listed["provider"], &listed["count"]),
            (
                StatusCode::OK,
                &serde_json::json!("claude"),
                &serde_json::json!(1)
            ),
            "{listed}"
        );
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn waiting_input_clear_closes_unsubmitted_effort_continuation_pg() {
        use crate::services::turn_orchestrator::queued_head::effort_intent::Request;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let rig = busy_rig_of(7_849_840, Some(pool.clone()), &[]).await;
        let mailbox = rig.shared.mailbox(rig.channel);
        let request = Request {
            operation: "effort-before-submit".into(),
            native_session: "effort-native".into(),
            interrupted_episode: Some("effort-interrupted".into()),
            desired_revision: 1,
            ready: false,
            cut: None,
        };
        let staged = request.clone();
        let channel = rig.channel.get();
        assert!(
            mailbox
                .v2_request(move |slot| {
                    let owner = slot.as_mut().unwrap();
                    owner
                        .prepare_effort(Some(staged), channel, 5)
                        .map(|intent| intent.pending().is_some())
                })
                .await
                .unwrap()
        );
        let (status, body) = rig.post(&pool, "{}").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let ready = Request {
            ready: true,
            ..request
        };
        let reopened = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().unwrap();
                Ok(owner.prepare_effort(Some(ready), channel, 5).err())
            })
            .await
            .unwrap();
        assert_eq!(reopened.as_deref(), Some("effort continuation cancelled"));
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn waiting_input_owner_conflict_is_visible_on_get_and_post_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let rig = legacy_rig(7_849_841, Some(pool.clone())).await;
        let _other =
            register_inject_runtime(&rig.registry, &[rig.channel.get()], Some(pool.clone())).await;
        let path = format!(
            "/channels/{}/queued-inputs?provider=claude",
            rig.channel.get()
        );
        let (get_status, get_body) = rig.call(&pool, "GET", path, "", None).await;
        let (post_status, post_body) = rig.post(&pool, r#"{"provider":"claude"}"#).await;
        assert_eq!(rig.queued().await, [MERGED.to_vec()]);
        assert_eq!(
            (get_status, post_status),
            (StatusCode::CONFLICT, StatusCode::CONFLICT),
            "GET {get_body}, POST {post_body}"
        );
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn waiting_input_clear_reports_failed_audit_insert_for_one_and_all_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::query("ALTER TABLE relay_dead_letter ADD CHECK (kind <> 'cancel_queue_discard')")
            .execute(&pool)
            .await
            .unwrap();
        let [first, second] = MERGED;
        let inputs = [(7, first, false), (8, second, false)];
        let rig = busy_rig_of(7_849_842, Some(pool.clone()), &inputs).await;
        let single = format!(r#"{{"message_id":"{first}"}}"#);
        let (single_status, one) = rig.post(&pool, &single).await;
        assert_eq!(rig.ids().await, [second]);
        let (clear_status, rest) = rig.post(&pool, "{}").await;
        assert!(rig.ids().await.is_empty());
        assert!(rig.discarded_rows(&pool).await.is_empty());
        for (status, body, id) in [(single_status, &one, first), (clear_status, &rest, second)] {
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["outcome"], "cancelled", "{body}");
            assert_eq!(removed_ids(body), [id], "{body}");
        }
        assert_eq!(
            (&one["audit_missing"], &rest["audit_missing"]),
            (
                &serde_json::json!([first.to_string()]),
                &serde_json::json!([second.to_string()])
            )
        );
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn waiting_input_slash_clear_preserves_corrupt_v1_queue() {
        use crate::services::turn_orchestrator::pending_queue_persistence::pending_queue_file_path;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let rig = legacy_rig(7_849_843, None).await;
        let queued_before = rig.queued().await;
        assert!(!queued_before.is_empty());
        let path =
            pending_queue_file_path(&rig.shared.provider, &rig.shared.token_hash, rig.channel);
        let path = path.unwrap();
        std::fs::write(&path, b"[{").unwrap();
        let cleared =
            mailbox_cancel_all_waiting(&rig.shared, &rig.shared.provider, rig.channel).await;
        assert!(cleared.error.is_some());
        assert!(cleared.count_unknown);
        assert!(cleared.queued.is_empty() && cleared.retained.is_empty());
        assert_eq!(rig.queued().await, queued_before);
        assert_eq!(std::fs::read(path).unwrap(), b"[{");
    }

    /// Two runtimes under one provider name both hold a mailbox for the channel; the one whose
    /// channels include it is cancelled through, not refused as ambiguous.
    #[tokio::test(flavor = "current_thread")]
    async fn http_clear_picks_the_owning_runtime_of_two_with_one_name_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let registry = Arc::new(HealthRegistry::new());
        let other = register_inject_runtime(&registry, &[7_849_811], Some(pool.clone())).await;
        let rig = legacy_rig_in(registry, 7_849_810, Some(pool.clone())).await;
        let probe = other.mailbox(rig.channel);
        let held = other.mailboxes.peek(rig.channel);
        assert!(held.is_some_and(|held| held.same_actor(&probe)));
        let reply = rig.post(&pool, "{}").await;
        assert_cleared(&rig, &pool, reply).await;
        pool.close().await;
        db.drop().await;
    }

    /// HTTP clears `api`, the shared `/cancel-queued` function clears its twin `slash`: same removals,
    /// 🚫 and audit rows, and a second clear takes nothing. Returns both snapshots after the first.
    async fn clear_like_the_slash_command(
        api: &Rig,
        slash: &Rig,
        pool: &sqlx::PgPool,
        expected: &[u64],
    ) -> (serde_json::Value, serde_json::Value) {
        let (status, body) = api.post(pool, "{}").await;
        assert_eq!(
            (status, &body["outcome"], &body["removed_count"]),
            (
                StatusCode::OK,
                &serde_json::json!("cancelled"),
                &serde_json::json!(expected.len())
            ),
            "{body}"
        );
        assert_eq!(removed_ids(&body), expected);
        let cleared =
            mailbox_cancel_all_waiting(&slash.shared, &ProviderKind::Claude, slash.channel);
        let cleared = cleared.await;
        let ids: Vec<u64> = (cleared.queued.iter().chain(&cleared.retained))
            .map(|input| input.id)
            .collect();
        assert_eq!(ids, expected);
        let (mut banned, mut twin) = (api.banned(), slash.banned());
        banned.sort_unstable();
        twin.sort_unstable();
        assert_eq!(banned, twin);
        let rows = api.discarded_rows(pool).await;
        assert_eq!(rows, slash.discarded_rows(pool).await);
        assert!(rows.iter().all(|id| expected.contains(id)), "{rows:?}");
        let snapshots = (api.owner_json().await, slash.owner_json().await);
        let (status, again) = api.post(pool, "{}").await;
        assert_eq!(
            (status, &again["outcome"], &again["removed_count"]),
            (
                StatusCode::OK,
                &serde_json::json!("not_waiting"),
                &serde_json::json!(0)
            ),
            "{again}"
        );
        let again = mailbox_cancel_all_waiting(&slash.shared, &ProviderKind::Claude, slash.channel);
        let again = again.await;
        assert_eq!(again.queued.len() + again.retained.len(), 0);
        snapshots
    }

    /// Arms the user input and lets its delivery window lapse, so it is held back as `Unconfirmed`.
    async fn retain_unconfirmed(rig: &Rig) -> serde_json::Value {
        let handle = rig.shared.mailbox(rig.channel);
        let left = handle.v2_request(|slot| {
            let owner = slot.as_mut().ok_or("fixture needs the V2 owner")?;
            arm_user_input(owner, "cancel-pane-unconfirmed")?;
            owner.tick(u64::MAX / 4)?;
            owner.json()
        });
        let left = left.await.unwrap();
        let retained = left["retained_inputs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            retained.len(),
            1,
            "fixture must retain the user input: {left}"
        );
        assert_eq!(retained[0]["reason"]["kind"], "unconfirmed", "{left}");
        assert_ne!(retained[0]["notice"]["kind"], "cleared", "{left}");
        assert_eq!(left["items"], serde_json::json!([]), "{left}");
        retained[0].clone()
    }

    /// Only an `Unconfirmed` retained input, which the picker never offers: the HTTP clear takes it
    /// as the slash clear does and keeps its attempt for a late delivery confirmation.
    #[tokio::test(flavor = "current_thread")]
    async fn http_clear_takes_an_unconfirmed_retained_input_like_the_slash_clear_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let only_user = [ITEMS[0]];
        let api = busy_rig_of(7_849_820, Some(pool.clone()), &only_user).await;
        let slash = busy_rig_of(7_849_821, Some(pool.clone()), &only_user).await;
        let held = retain_unconfirmed(&api).await;
        retain_unconfirmed(&slash).await;
        let user = ITEMS[0].1;
        let (after, twin) = clear_like_the_slash_command(&api, &slash, &pool, &[user]).await;
        assert_eq!(api.banned(), [user]);
        assert_eq!(api.discarded_rows(&pool).await, [user]);
        api.assert_turn_runs().await;
        slash.assert_turn_runs().await;
        for snapshot in [&after, &twin] {
            let retained = snapshot["retained_inputs"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            assert_eq!(retained.len(), 1, "the evidence stays: {snapshot}");
            assert_eq!(retained[0]["notice"]["kind"], "cleared", "{snapshot}");
            assert_eq!(retained[0]["reason"], held["reason"], "{snapshot}");
        }
        assert_eq!(after["retained_inputs"][0]["input"], held["input"]);
        pool.close().await;
        db.drop().await;
    }

    /// Two inputs admitted under one synthetic primary ID (the namespace the source fence leaves
    /// open), which the picker hides as ambiguous: the HTTP clear takes both as the slash clear does.
    #[tokio::test(flavor = "current_thread")]
    async fn http_clear_takes_inputs_sharing_one_primary_id_like_the_slash_clear_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared_id = crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE + 849_721;
        let twice = [(7, shared_id, false), (7, shared_id, false)];
        let api = busy_rig_of(7_849_822, Some(pool.clone()), &twice).await;
        let slash = busy_rig_of(7_849_823, Some(pool.clone()), &twice).await;
        for rig in [&api, &slash] {
            let handle = rig.shared.mailbox(rig.channel);
            let shape = handle.v2_request(|slot| {
                let owner = slot.as_ref().ok_or("fixture needs the V2 owner")?;
                Ok((owner.snapshot.items.len(), owner.cancelable().len()))
            });
            assert_eq!(
                shape.await.unwrap(),
                (2, 0),
                "both wait, the picker offers neither"
            );
        }
        let expected = [shared_id, shared_id];
        clear_like_the_slash_command(&api, &slash, &pool, &expected).await;
        assert!(api.banned().is_empty(), "a synthetic ID gets no reaction");
        api.assert_turn_runs().await;
        slash.assert_turn_runs().await;
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn waiting_input_clear_takes_v1_marker_during_restore_grace_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (rig, lease) = reserved_rig(7_849_844, Some(pool.clone())).await;
        let marker = dispatch_marker_path(&rig);
        assert!(marker.is_file());
        drop(lease);
        let mailbox = rig.shared.mailbox(rig.channel);
        mailbox
            .age_inbound_waits_for_test(Duration::from_secs(60))
            .await;
        for id in 1..=5 {
            let attempt = mailbox_try_start_turn_kinded_with_feedback(
                &rig.shared,
                rig.channel,
                Arc::new(CancelToken::new()),
                UserId::new(7),
                MessageId::new(id),
                ActiveTurnKind::Background,
            )
            .await;
            assert!(!attempt);
        }
        assert!(mailbox.snapshot().await.pending_user_dispatch.is_none());
        assert!(marker.is_file());
        let (status, body) = rig.post(&pool, "{}").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(removed_ids(&body), [RESERVED]);
        assert!(!marker.exists());
        assert_eq!(rig.discarded_rows(&pool).await, [RESERVED]);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn waiting_input_clear_reports_unreadable_v1_marker_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (mut rig, lease) = reserved_rig(7_849_845, Some(pool.clone())).await;
        let marker = dispatch_marker_path(&rig);
        assert!(marker.is_file());
        drop(lease);
        // A symlink loop fails the open while leaving an entry the clear can unlink.
        std::fs::remove_file(&marker).unwrap();
        std::os::unix::fs::symlink(marker.file_name().unwrap(), &marker).unwrap();
        let restarted = Arc::new(HealthRegistry::new());
        rig.shared =
            register_inject_runtime(&restarted, &[rig.channel.get()], Some(pool.clone())).await;
        rig.registry = restarted;
        assert_eq!(dispatch_marker_path(&rig), marker);
        assert!(rig.shared.mailboxes.peek(rig.channel).is_none());
        let (status, body) = rig.post(&pool, "{}").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["outcome"], "unconfirmed", "{body}");
        assert!(std::fs::symlink_metadata(marker).is_err());
        pool.close().await;
        db.drop().await;
    }

    fn dispatch_marker_path(rig: &Rig) -> std::path::PathBuf {
        use crate::services::turn_orchestrator::pending_queue_persistence::pending_queue_file_path;
        pending_queue_file_path(&rig.shared.provider, &rig.shared.token_hash, rig.channel)
            .unwrap()
            .with_extension("dispatch")
    }

    /// A V1 mailbox whose last input was dequeued for dispatch but not yet claimed, holding only the
    /// reservation; the lease is returned so the reservation outlives the fixture.
    async fn reserved_rig(
        channel: u64,
        pool: Option<sqlx::PgPool>,
    ) -> (Rig, Arc<crate::services::turn_orchestrator::DispatchLease>) {
        let registry = Arc::new(HealthRegistry::new());
        let shared = register_inject_runtime(&registry, &[channel], pool).await;
        let _ = shared.http.cached_bot_token.set("Bot test-token".into());
        let channel = ChannelId::new(channel);
        let handle = shared.mailbox(channel);
        let item = serde_json::from_value(serde_json::json!({"author_id": 7,
            "message_id": RESERVED, "source_message_ids": [RESERVED], "channel_id": channel.get(),
            "queued_generation": 5, "text": "reserved input"}));
        let (now, instant) = (std::time::SystemTime::now(), std::time::Instant::now());
        let input = pending_queue_item_to_intervention(item.unwrap(), now, instant);
        let persistence = queue_persistence_context(&shared, &ProviderKind::Claude, channel);
        assert!(handle.enqueue(input, persistence.clone()).await.enqueued);
        let taken = handle.take_next_soft(persistence).await;
        let id = taken
            .intervention
            .as_ref()
            .map(|item| item.message_id.get());
        assert_eq!(id, Some(RESERVED), "fixture must dequeue the input");
        let snapshot = handle.snapshot().await;
        assert!(snapshot.intervention_queue.is_empty());
        assert_eq!(
            snapshot.pending_user_dispatch,
            Some(MessageId::new(RESERVED))
        );
        let rig = Rig {
            registry,
            shared,
            channel,
            token: Arc::new(CancelToken::new()),
        };
        let lease = taken
            .dispatch_lease
            .expect("a dequeue hands out its dispatch lease");
        (rig, lease)
    }

    const RESERVED: u64 = 1_000_000_000_000_849_731;

    /// An input dequeued for dispatch but not yet claimed by a turn: the HTTP clear takes its
    /// reservation as the slash clear does, and both mailboxes are left without one.
    #[tokio::test(flavor = "current_thread")]
    async fn http_clear_takes_a_dequeued_unclaimed_input_like_the_slash_clear_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (api, api_lease) = reserved_rig(7_849_825, Some(pool.clone())).await;
        let (slash, slash_lease) = reserved_rig(7_849_826, Some(pool.clone())).await;
        clear_like_the_slash_command_v1(&api, &slash, &pool).await;
        for rig in [&api, &slash] {
            let snapshot = rig.shared.mailbox(rig.channel).snapshot().await;
            assert_eq!(
                snapshot.pending_user_dispatch, None,
                "the reservation is released"
            );
            assert!(snapshot.intervention_queue.is_empty());
        }
        drop((api_lease, slash_lease));
        pool.close().await;
        db.drop().await;
    }

    /// `clear_like_the_slash_command` for a V1 mailbox, which has no V2 owner snapshot to return.
    async fn clear_like_the_slash_command_v1(api: &Rig, slash: &Rig, pool: &sqlx::PgPool) {
        let (status, body) = api.post(pool, "{}").await;
        assert_eq!(
            (status, &body["outcome"], &body["removed_count"]),
            (
                StatusCode::OK,
                &serde_json::json!("cancelled"),
                &serde_json::json!(1)
            ),
            "{body}"
        );
        assert_eq!(removed_ids(&body), [RESERVED]);
        let cleared =
            mailbox_cancel_all_waiting(&slash.shared, &ProviderKind::Claude, slash.channel);
        let cleared = cleared.await;
        let ids: Vec<u64> = (cleared.queued.iter().chain(&cleared.retained))
            .map(|input| input.id)
            .collect();
        assert_eq!(ids, [RESERVED]);
        assert_eq!(api.banned(), slash.banned());
        let rows = api.discarded_rows(pool).await;
        assert_eq!(rows, slash.discarded_rows(pool).await);
        let (status, again) = api.post(pool, "{}").await;
        assert_eq!(
            (status, &again["outcome"], &again["removed_count"]),
            (
                StatusCode::OK,
                &serde_json::json!("not_waiting"),
                &serde_json::json!(0)
            ),
            "{again}"
        );
        let again = mailbox_cancel_all_waiting(&slash.shared, &ProviderKind::Claude, slash.channel);
        assert_eq!(again.await.queued.len(), 0);
    }

    /// A misspelt key is refused, not read as an ID-less clear: the queue, its reactions and its
    /// audit rows stay as they were.
    #[tokio::test(flavor = "current_thread")]
    async fn http_cancel_refuses_an_unknown_key_and_keeps_the_queue_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let rig = legacy_rig(7_849_824, Some(pool.clone())).await;
        let (status, refused) = rig.post(&pool, r#"{"messageId":"42"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(rig.queued().await, [MERGED.to_vec()]);
        assert!(rig.banned().is_empty());
        assert!(rig.discarded_rows(&pool).await.is_empty());
        rig.assert_turn_runs().await;
        pool.close().await;
        db.drop().await;
    }

    const INJECTED: u64 = 1_000_000_000_000_849_741;

    /// A V1 mailbox holding only a busy-injection reservation, named for `message` or unnamed, the
    /// way an inject reserves the mailbox order before its paste; the reservation is returned.
    async fn injection_rig(
        channel: u64,
        pool: Option<sqlx::PgPool>,
        message: Option<MessageId>,
    ) -> (Rig, crate::services::turn_orchestrator::ReserveOutcome) {
        let registry = Arc::new(HealthRegistry::new());
        let shared = register_inject_runtime(&registry, &[channel], pool).await;
        let _ = shared.http.cached_bot_token.set("Bot test-token".into());
        let channel = ChannelId::new(channel);
        let persistence = queue_persistence_context(&shared, &ProviderKind::Claude, channel);
        let mailbox = shared.mailbox(channel);
        let reserved = mailbox.reserve_injection(message, None, persistence);
        let reserved = reserved.await;
        assert!(
            matches!(
                reserved,
                crate::services::turn_orchestrator::ReserveOutcome::Reserved(_)
            ),
            "fixture must hold an actual reservation: {reserved:?}"
        );
        let snapshot = shared.mailbox(channel).snapshot().await;
        assert!(snapshot.intervention_queue.is_empty() && snapshot.pending_user_dispatch.is_none());
        let rig = Rig {
            registry,
            shared,
            channel,
            token: Arc::new(CancelToken::new()),
        };
        (rig, reserved)
    }

    /// A pane that refused the paste hands the input back after the clear; the clear's discard
    /// supersedes it and the queue stays empty.
    async fn hand_back_late(
        rig: &Rig,
        reserved: crate::services::turn_orchestrator::ReserveOutcome,
        named: bool,
    ) {
        use crate::services::turn_orchestrator::{
            InjectionSettlement, ReserveOutcome, SettleOutcome,
        };
        let ReserveOutcome::Reserved(ticket) = reserved else {
            panic!("fixture holds a reservation")
        };
        let item = serde_json::from_value(serde_json::json!({"author_id": 7,
            "message_id": INJECTED, "source_message_ids": [INJECTED],
            "channel_id": rig.channel.get(), "queued_generation": 5, "text": "late handback"}));
        let (now, instant) = (std::time::SystemTime::now(), std::time::Instant::now());
        let input = pending_queue_item_to_intervention(item.unwrap(), now, instant);
        let persistence =
            queue_persistence_context(&rig.shared, &ProviderKind::Claude, rig.channel);
        let handle = rig.shared.mailbox(rig.channel);
        let settled = handle.settle_injected_input(
            ticket,
            InjectionSettlement::HandBack(Box::new(input)),
            persistence,
        );
        let SettleOutcome::Committed { queue_exit_events } = settled.await else {
            panic!("a superseded handback ends without retrying")
        };
        let kinds: Vec<_> = queue_exit_events.iter().map(|event| event.kind).collect();
        let expected = if named {
            QueueExitKind::Cancelled
        } else {
            QueueExitKind::Superseded
        };
        assert_eq!(kinds, [expected]);
        assert!(handle.snapshot().await.intervention_queue.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn waiting_input_clear_does_not_count_injection_that_was_delivered_pg() {
        use crate::services::discord::inject_disposition::InjectionOutcome;
        use crate::services::turn_orchestrator::{
            InjectionSettlement, ReserveOutcome, SettleOutcome,
        };

        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (rig, ReserveOutcome::Reserved(ticket)) = injection_rig(
            7_849_846,
            Some(pool.clone()),
            Some(MessageId::new(INJECTED)),
        )
        .await
        else {
            panic!("the paste needs a reservation");
        };
        let (status, body) = rig.post(&pool, "{}").await;
        let persistence = queue_persistence_context(&rig.shared, &rig.shared.provider, rig.channel);
        let mailbox = rig.shared.mailbox(rig.channel);
        let settle = mailbox.settle_injected_input(
            ticket,
            InjectionSettlement::Delivered(InjectionOutcome::Observed),
            persistence,
        );
        assert!(matches!(settle.await, SettleOutcome::Committed { .. }));
        assert!(
            removed_ids(&body).is_empty(),
            "delivered input was counted: {status} {body}"
        );
        assert_eq!(body["removed_count"], 0);
        assert!(rig.discarded_rows(&pool).await.is_empty());
        pool.close().await;
        db.drop().await;
    }

    /// HTTP and slash both release a busy-injection reservation. A named reservation stays
    /// unconfirmed in the HTTP response until the paste settles.
    #[tokio::test(flavor = "current_thread")]
    async fn http_clear_takes_a_busy_injection_reservation_like_the_slash_clear_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        for (channel, message) in [
            (7_849_830, Some(MessageId::new(INJECTED))),
            (7_849_832, None),
        ] {
            let (api, api_reserved) = injection_rig(channel, Some(pool.clone()), message).await;
            let (slash, slash_reserved) =
                injection_rig(channel + 1, Some(pool.clone()), message).await;
            let (status, body) = api.post(&pool, "{}").await;
            let cleared =
                mailbox_cancel_all_waiting(&slash.shared, &ProviderKind::Claude, slash.channel);
            let cleared = cleared.await;
            let slash_ids: Vec<u64> = cleared.queued.iter().map(|input| input.id).collect();
            if message.is_some() {
                assert_eq!(
                    (status, &body["outcome"], &body["removed_count"]),
                    (
                        StatusCode::OK,
                        &serde_json::json!("not_waiting"),
                        &serde_json::json!(0)
                    ),
                    "{body}"
                );
                assert!(removed_ids(&body).is_empty());
                assert_eq!(
                    body["unconfirmed_reservations"],
                    serde_json::json!([INJECTED.to_string()])
                );
                assert_eq!((slash_ids, cleared.count_unknown), (vec![INJECTED], false));
            } else {
                assert_eq!(
                    (status, &body["outcome"], &body["removed_count"]),
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        &serde_json::json!("unconfirmed"),
                        &serde_json::json!(0)
                    ),
                    "an unnamed reservation leaves the count unknown: {body}"
                );
                assert_eq!(body["error"], "waiting input count is unknown");
                assert_eq!((slash_ids, cleared.count_unknown), (Vec::new(), true));
            }
            hand_back_late(&api, api_reserved, message.is_some()).await;
            hand_back_late(&slash, slash_reserved, message.is_some()).await;
            assert_eq!(api.banned(), slash.banned());
            assert_eq!(
                api.discarded_rows(&pool).await,
                slash.discarded_rows(&pool).await
            );
        }
        pool.close().await;
        db.drop().await;
    }
}

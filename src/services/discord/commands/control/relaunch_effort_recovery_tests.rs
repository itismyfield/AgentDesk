//! What an effort restart leaves for the launch and for a restarted server.

use super::*;
use crate::services::discord::commands::config::provider_settings::ProviderSettingsExt;
use crate::services::discord::commands::effort_restart::resume_owed;

impl Fixture {
    /// The not-ready intent a restart stores before it ends the pane: the cut turn's ticket and
    /// the process the pane bound.
    async fn record_prepared(&self) {
        let request = serde_json::json!({"operation":"crashed-restart","native_session":SESSION,
            "interrupted_episode":OLD_TURN,"desired_revision":1,"ready":false,
            "cut":{"tmux":self.name,"bind_nonce":BOUND}});
        let request = serde_json::from_value(request).unwrap();
        let channel = self.channel.get();
        let generation = crate::services::discord::runtime_store::process_generation();
        let mailbox = self.shared.mailbox(self.channel);
        let record = mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            owner
                .prepare_effort(Some(request), channel, generation)
                .map(drop)
        });
        record.await.unwrap();
    }
}

// A server stopped before the end owes nothing on restart; stopped after it, row kept or settled,
// it admits the one continuation ahead of the user and tells the turn once, never the original.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_stopped_at_any_step_owes_its_continuation_once_pg() {
    let test = "services::discord::commands::control::relaunch_tests::restart_tests::recovery_tests::a_restart_stopped_at_any_step_owes_its_continuation_once_pg";
    if !api_child(test) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    for (n, cut) in [
        (46, "before the end"),
        (47, "row kept"),
        (48, "row settled"),
    ] {
        let fx = Fixture::new(n, RuntimeHandoffKind::ClaudeTui).await;
        ingress::ADOPTS
            .scope(true, async {
                fx.open_transcript();
                fx.waiting_user(101).await;
                if cut == "row kept" {
                    test_turn::start(&fx.shared, fx.channel, 9_001, OLD_TURN).await;
                }
                fx.record_prepared().await;
                if cut != "before the end" {
                    fx.tmux.mark_missing();
                }
                assert_eq!(fx.front().await, None, "{cut}: the barrier holds");
                for _ in 0..2 {
                    resume_owed(&fx.shared, fx.channel).await;
                }
                let owner = fx.owner().await;
                assert!(!owner["items"].to_string().contains("do the long work"));
                if cut == "before the end" {
                    assert_eq!(owner["effort_restart"]["cancelled"], true, "{owner}");
                    assert_eq!(continuations(&owner), 0, "{cut}: {owner}");
                    assert_eq!(fx.front().await, Some(101), "{cut}");
                    assert!(fx.ends().is_empty(), "{cut}: nothing ended");
                    assert_eq!(notices(&fx).await, 0, "{cut}");
                    return;
                }
                assert_eq!(owner["effort_restart"]["ready"], true, "{cut}: {owner}");
                assert_eq!(continuations(&owner), 1, "{cut}: {owner}");
                let order = queued(&owner, &[CONTINUE, "user-101"]);
                assert_eq!(order, [Some(0), Some(1)], "{cut}: {owner}");
                assert_eq!(fx.ends().len(), 1, "{cut}");
                assert_eq!(notices(&fx).await, 1, "{cut}");
            })
            .await;
        tc::cleanup_session_temp_files(&fx.name);
    }
}

// The pendings a restart's launch reflects are spent by that restart, so the continuation's turn
// start resets nothing and keeps the session; a change saved after it keeps its own pending.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_spends_the_pending_resets_its_launch_reflects_pg() {
    let test = "services::discord::commands::control::relaunch_tests::restart_tests::recovery_tests::a_restart_spends_the_pending_resets_its_launch_reflects_pg";
    if !api_child(test) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let fx = Fixture::new(51, RuntimeHandoffKind::ClaudeTui).await;
    ingress::ADOPTS
        .scope(true, async {
            fx.busy().await;
            let overrides = &fx.shared.overrides;
            let key = fast_mode_reset_pending_key(fx.channel, &ProviderKind::Claude);
            let owner = fx.own(None).await;
            let _ = fx.shared.http.cached_bot_token.set(TOKEN.to_string());
            overrides
                .fast_mode_session_reset_pending
                .insert(key.clone());
            overrides.model_session_reset_pending.insert(fx.channel);
            let provider = &ProviderKind::Claude;
            let said = effort_save_notice(&fx.shared, TOKEN, fx.channel, provider, "high").await;
            fx.own(Some(owner)).await;
            assert!(said.contains("지금 다시 시작"), "{said}");
            assert!(!overrides.fast_mode_session_reset_pending.contains(&key));
            assert!(!overrides.model_session_reset_pending.contains(&fx.channel));

            let reset = fx.consume().await;
            assert!(reset.is_none(), "the continuation's start resets nothing");
            assert_eq!(fx.session_id().await.as_deref(), Some(SESSION));

            overrides.model_session_reset_pending.insert(fx.channel);
            resume_owed(&fx.shared, fx.channel).await;
            assert!(
                overrides.model_session_reset_pending.contains(&fx.channel),
                "a later change keeps its pending"
            );
        })
        .await;
    tc::cleanup_session_temp_files(&fx.name);
}

/// A runtime whose workers read the binding log, as the drive's wake does on any worker.
fn bound_runtime() -> tokio::runtime::Runtime {
    let root = crate::config::runtime_root().unwrap();
    let bind = crate::services::tui_prompt_dedupe::binding_events::set_test_root;
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || bind(Some(&root)))
        .build()
        .unwrap()
}

// A prepared intent whose save is unconfirmed holds the queue without a committed intent; once the
// store recovers, the owner's next wake alone finds it, cancels it and wakes the drive for the user.
#[test]
fn an_unconfirmed_prepared_intent_is_cancelled_on_the_next_wake_pg() {
    let test = "services::discord::commands::control::relaunch_tests::restart_tests::recovery_tests::an_unconfirmed_prepared_intent_is_cancelled_on_the_next_wake_pg";
    if !api_child(test) {
        return;
    }
    use crate::services::discord::queue_io::cancel_backstop_test_support::owner_wakes;
    use crate::services::discord::runtime_store::durable_probe::{Plan, Step, Watch};
    let _root = crate::config::TestRuntimeRootGuard::new();
    bound_runtime().block_on(async {
        let fx = Fixture::new(52, RuntimeHandoffKind::ClaudeTui).await;
        ingress::ADOPTS
            .scope(true, async {
                fx.busy().await;
                fx.tmux.take_calls();
                let queues = crate::services::discord::runtime_store::discord_pending_queue_root();
                let plan = Plan {
                    fail: vec![Step::ParentSync],
                    ..Default::default()
                };
                let watch = Watch::new(&queues.unwrap(), plan);
                let said = fx.effort_now("high").await;
                assert!(said.contains("미리 기록하지 못했습니다"), "{said}");
                assert!(!called(&fx.tmux.take_calls(), "kill-session"));
                let owner = fx.owner().await;
                assert!(owner["effort_restart"].is_null(), "uncommitted: {owner}");
                assert_eq!(fx.front().await, None, "its barrier holds the user");
                drop(watch);

                let woken = owner_wakes(fx.channel);
                let wake = crate::services::discord::router::message_handler::owner_wake;
                wake(&fx.shared, fx.channel);
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                let owner = loop {
                    let owner = fx.owner().await;
                    let closed = owner["effort_restart"]["cancelled"] == true;
                    if closed && owner_wakes(fx.channel) >= woken + 2 {
                        break owner;
                    }
                    let late = std::time::Instant::now() > deadline;
                    assert!(!late, "never released: {owner}");
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                };
                assert_eq!(continuations(&owner), 0, "{owner}");
                assert!(owner.to_string().contains("user-101"), "{owner}");
                assert!(!called(&fx.tmux.take_calls(), "kill-session"));
            })
            .await;
        tc::cleanup_session_temp_files(&fx.name);
    });
}

// In a thread that reads its parent's fast setting, the restart spends the parent's pending its
// launch reflects; another provider's pending and one saved after the restart stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_restart_spends_its_parents_fast_pending_pg() {
    let test = "services::discord::commands::control::relaunch_tests::restart_tests::recovery_tests::a_thread_restart_spends_its_parents_fast_pending_pg";
    if !api_child(test) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let fx = Fixture::new(53, RuntimeHandoffKind::ClaudeTui).await;
    ingress::ADOPTS
        .scope(true, async {
            fx.busy().await;
            let parent = ChannelId::new(fx.channel.get() + 777);
            let (claude, codex) = (&ProviderKind::Claude, &ProviderKind::Codex);
            let pending = &fx.shared.overrides.fast_mode_session_reset_pending;
            pending.clear();
            {
                let mut settings = fx.shared.settings.write().await;
                let thread = fx.channel.get().to_string();
                settings.channel_fast_modes.remove(&thread);
                let parent_key = parent.get().to_string();
                settings.channel_fast_modes.insert(parent_key, true);
                let marker = fast_mode_reset_pending_key(parent, claude);
                settings.channel_fast_mode_reset_pending.insert(marker);
            }
            let read = fx
                .shared
                .feature_settings_channel_id(claude, fx.channel, Some(parent));
            assert_eq!(
                read.await,
                parent,
                "the thread reads its parent's fast setting"
            );
            let (on_parent, other) = (
                fast_mode_reset_pending_key(parent, claude),
                fast_mode_reset_pending_key(parent, codex),
            );
            pending.insert(on_parent.clone());
            pending.insert(other.clone());

            let owner = fx.own(None).await;
            let _ = fx.shared.http.cached_bot_token.set(TOKEN.to_string());
            let said = effort_save_notice(&fx.shared, TOKEN, fx.channel, claude, "high").await;
            fx.own(Some(owner)).await;
            assert!(said.contains("지금 다시 시작"), "{said}");
            assert!(!pending.contains(&on_parent), "the launch reflects it");
            let markers = fx.shared.settings.read().await;
            let kept = markers.channel_fast_mode_reset_pending.contains(&on_parent);
            assert!(!kept, "its saved marker goes too");
            drop(markers);
            assert!(pending.contains(&other), "another provider's stays");

            pending.insert(on_parent.clone());
            resume_owed(&fx.shared, fx.channel).await;
            assert!(pending.contains(&on_parent), "a later save stays");
        })
        .await;
    tc::cleanup_session_temp_files(&fx.name);
}

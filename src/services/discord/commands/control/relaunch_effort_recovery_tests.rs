//! What an effort restart leaves for the launch and for a restarted server.

use super::*;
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


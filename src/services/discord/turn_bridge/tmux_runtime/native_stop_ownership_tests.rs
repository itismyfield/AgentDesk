use super::native_contract::paused_bridge;
use super::*;
use crate::services::discord::turn_finalizer::{FinalizeContext, TerminalEvent, TurnKey};
use crate::services::discord::{self as discord, inflight::RelayOwnerKind};
use std::time::Duration;

async fn native_finished(shared: &Arc<SharedData>, channel: ChannelId, token: &Arc<CancelToken>) {
    let result = begin_user_stop(shared, &ProviderKind::Claude, channel, true, "!stop").await;
    let CommandStop::Native(stop) = result else {
        panic!("natural completion must remain Native, never publish Stopped");
    };
    assert_eq!(stop.lifecycle_path(), "native-stop-completed");
    assert!(stop.finish().await.token.is_none());
    assert!(!token.cancelled.load(Ordering::Acquire));
    assert!(mailbox_holds(shared, channel, token).await);
    assert_eq!(tombstone(channel), None);
}

#[test]
fn a3b_actor_replaced_during_last_token_probe_never_receives_escape() {
    let fx = Fixture::new();
    fx.pane(&native_contract::running());
    run(async {
        let shared = discord::make_shared_data_for_tests();
        let channel = ChannelId::new(7_212_560);
        let session = "ownership-actor-probe-race";
        let (token, _) = generating_turn(&fx, session);
        start(&shared, channel, &token).await;
        native_inflight_row(channel, &token, session);
        let (other_shared, other_token) = (shared.clone(), token.clone());
        crate::services::discord::turn_bridge::tmux_runtime::native_stop_probe_test_support::AFTER_TOKEN_PROBE.with_borrow_mut(|step| {
            *step = Some(Box::pin(async move {
                crate::services::discord::turn_bridge::tmux_runtime::native_stop_probe_test_support::AFTER_TOKEN_PROBE.with_borrow_mut(|step| {
                    *step = Some(Box::pin(async move {
                        other_shared.mailboxes.remove_fixture_for_test(channel);
                        start(&other_shared, channel, &other_token).await;
                    }));
                });
            }));
        });
        native_finished(&shared, channel, &token).await;
        assert!(
            !fx.take_calls()
                .iter()
                .any(|call| call.starts_with("send-keys")),
            "a replacement actor must not receive Escape after the token reply"
        );
        crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(session);
    });
}

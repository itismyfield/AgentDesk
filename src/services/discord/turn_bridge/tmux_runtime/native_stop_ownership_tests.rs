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
fn a2b_committed_terminal_protects_only_its_exact_episode() {
    let fx = Fixture::new();
    run(async {
        for same in [true, false] {
            let shared = discord::make_shared_data_for_tests();
            let channel = ChannelId::new(7_212_330 + u64::from(same));
            let session = format!("ownership-committed-{same}");
            let (token, _) = generating_turn(&fx, &session);
            start(&shared, channel, &token).await;
            native_inflight_row(channel, &token, &session);
            let mut row =
                inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get())
                    .unwrap();
            row.terminal_delivery_committed = true;
            if !same {
                row.turn_nonce = Some("successor-episode".into());
            }
            inflight::save_inflight_state(&row).unwrap();
            token.native_stop.completed();
            if same {
                native_finished(&shared, channel, &token).await;
            } else {
                assert!(matches!(
                    begin_user_stop(&shared, &ProviderKind::Claude, channel, true, "!stop").await,
                    CommandStop::Stop(_)
                ));
                assert!(token.cancelled.load(Ordering::Acquire));
            }
            crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&session);
        }
    });
}

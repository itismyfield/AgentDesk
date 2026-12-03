use super::*;
use crate::services::discord::queue_io::cancel_backstop_test_support::{
    KickoffCompletion, set_owner_wake_for_tests,
};

struct WakeTrace {
    channel: ChannelId,
    count: Arc<AtomicUsize>,
    completion: KickoffCompletion,
}

impl WakeTrace {
    fn install(case: &Case, channel: ChannelId) -> Self {
        Self::install_for_provider(case, channel, &ProviderKind::Claude)
    }

    fn install_for_provider(case: &Case, channel: ChannelId, provider: &ProviderKind) -> Self {
        let completion = KickoffCompletion::install(channel);
        let count = Arc::new(AtomicUsize::new(0));
        let wakes = count.clone();
        let shared = case.shared.clone();
        assert!(
            set_owner_wake_for_tests(
                channel,
                Some(Arc::new(move || {
                    assert!(
                        shared
                            .session_transition_locks
                            .lock(channel)
                            .try_lock_owned()
                            .is_ok(),
                        "completion wake must run after the recovery transition lease releases"
                    );
                    wakes.fetch_add(1, Ordering::SeqCst);
                })),
            )
            .is_none()
        );
        case.fx.rt.block_on(async {
            let persistence = crate::services::discord::queue_dispatch::persistence_context(
                &case.shared,
                provider,
                channel,
            );
            case.shared
                .mailbox(channel)
                .v2_ensure_channel(&persistence, channel)
                .await
                .unwrap();
        });
        Self {
            channel,
            count,
            completion,
        }
    }

    fn processed(&self, case: &Case) -> usize {
        case.fx.rt.block_on(
            self.completion
                .processed(0, std::time::Duration::from_secs(5)),
        );
        self.count.load(Ordering::SeqCst)
    }
}

impl Drop for WakeTrace {
    fn drop(&mut self) {
        assert!(set_owner_wake_for_tests(self.channel, None).is_some());
    }
}

#[test]
fn rr_wake_held_to_retired_wakes_owner_once_pg() {
    let case = Case::launched("rr-wake-held");
    let wake = WakeTrace::install(&case, ChannelId::new(CHANNEL));
    let effects = case.effects();
    case.fx.rig.exists(PROVIDER, true);
    case.pass();
    assert_eq!(case.fx.row(), Some(HostedState::Bound));
    assert_eq!(case.cleanups(), 0);
    assert_eq!(wake.processed(&case), 0, "Held has no completion wake");
    case.fx.rig.exists(PROVIDER, false);
    case.pass();
    assert_eq!(case.fx.row(), Some(HostedState::Retired));
    assert_eq!(case.cleanups(), 1);
    assert_eq!(
        wake.processed(&case),
        1,
        "completed recovery wakes its owner"
    );
    case.pass();
    assert_eq!(wake.processed(&case), 1, "a completed row wakes only once");
    assert_eq!(case.effects(), effects);
}

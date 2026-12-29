use super::super::SharedData;
use super::supervisor::{LiveEffects, Supervisor, TICK};
use crate::domain::provider::ProviderKind;
use crate::services::tui_o::cutover::{intake_route::relay_gate, with_boot_channels};
use adk_runtime::services::agy_acp::relay::launch::{TYPING_CHANGED, recorded_typing};
use std::sync::Arc;
use tokio::time::Instant;

pub(super) fn active(effects: &LiveEffects, channel: u64) -> Option<(uuid::Uuid, u64)> {
    let gate = with_boot_channels(|boot| relay_gate(boot?, effects.provider.as_str(), channel))?;
    recorded_typing(channel, &gate, &effects.shared.token_hash)
}

pub(in crate::services::chat) fn spawn(shared: &Arc<SharedData>, provider: &ProviderKind) {
    let effects = Arc::new(LiveEffects {
        shared: shared.clone(),
        provider: provider.clone(),
    });
    super::super::task_supervisor::spawn_observed("recorded_typing", async move {
        let mut changed = TYPING_CHANGED.subscribe();
        let mut sender = Supervisor::new(effects.clone());
        loop {
            changed.borrow_and_update();
            let now = Instant::now();
            sender.sync_recorded(now, |channel| active(&effects, channel));
            let next = now + TICK;
            let due = sender.earliest_deadline().map_or(next, |due| due.min(next));
            tokio::select! {
                _ = changed.changed() => {}
                _ = tokio::time::sleep_until(due) => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[tokio::test]
    async fn recorded_typing_belongs_only_to_the_live_controller() {
        use super::super::supervisor::tests::{Fake, IDLE};
        use super::*;
        use adk_runtime::services::agy_acp::relay::launch::{
            prompt_recorded,
            recorded_fixture::{Observation, TestRelay},
        };
        use adk_runtime::services::tui_o::ownership::OwnershipGate;
        use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
        let root = tempfile::tempdir().unwrap();
        let channel = 808317;
        let relay = TestRelay::scripted_on(
            channel,
            root.path(),
            r#"while IFS= read -r frame; do
  case "$frame" in
    *'"method":"initialize"'*) echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}' ;;
    *'"method":"session/new"'*) echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7"}}' ;;
  esac
done"#,
            [],
        );
        let gate = OwnershipGate::default();
        let written = Arc::new(tokio::sync::Notify::new());
        let mut seen = Observation {
            written: Some(written.clone()),
            ..Observation::default()
        };
        let mut drive = Box::pin(prompt_recorded(
            &relay.launch,
            relay.request(None),
            (&gate, gate.acquired()),
            &mut seen,
        ));
        tokio::select! {
            stopped = &mut drive => panic!("early stop: {stopped:?}"),
            () = await_within(written.notified(), WAIT_CAP) => {}
        }

        let other = OwnershipGate::default();
        other.acquired();
        let fake = Fake::new(&[channel], IDLE);
        let mut sender = Supervisor::new(fake.clone());
        let now = Instant::now();
        for (owner, bot) in [(&other, "fixture"), (&gate, "foreign")] {
            sender.sync_recorded(now, |c| recorded_typing(c, owner, bot));
            tokio::task::yield_now().await;
            assert!(fake.typed_secs(channel).is_empty());
        }
        sender.sync_recorded(now, |c| recorded_typing(c, &gate, "fixture"));
        tokio::task::yield_now().await;
        assert_eq!(fake.typed_secs(channel).len(), 1);
        drop(drive);
        sender.sync_recorded(now + std::time::Duration::from_secs(10), |c| {
            recorded_typing(c, &gate, "fixture")
        });
        tokio::task::yield_now().await;
        assert_eq!(fake.typed_secs(channel).len(), 1, "controller gone");
    }
}

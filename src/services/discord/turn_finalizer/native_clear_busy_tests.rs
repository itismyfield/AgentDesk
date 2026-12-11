use super::*;
use crate::services::discord::runtime_store::durable_publish::flush_probe::{Gate, Plan, Watch};
use crate::services::discord::turn_finalizer::native_prepare::Handle;
use adk_test_support::test_support::wait::{WAIT_CAP, await_within, join_within};

struct ReleasePublish(Arc<Gate>);

impl Drop for ReleasePublish {
    fn drop(&mut self) {
        self.0.release();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn i8720_clear_counts_waiting_while_another_channel_publishes_history() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let path = runtime.path().join("runtime/i8720-frames.json");
    let cleared = Fixture::at(path.clone(), 87200101, true);
    let publishing = Fixture::at(path.clone(), 87200102, true);
    let shared = b2b_shared(None);
    let (key, actor) = b2b_active(&cleared, &shared).await;
    b2b_row(&cleared);
    shared
        .turn_finalizer
        .register_start(key, ProviderKind::Claude, RelayOwnerKind::None, &shared);
    let custody = await_within(
        Handle::prepare(
            &shared,
            key,
            Some(actor.clone()),
            cleared.history.clone(),
            "native-fixture".into(),
            cleared.ticket.clone(),
        ),
        WAIT_CAP,
    )
    .await
    .unwrap();
    cleared
        .history
        .note_native_any_key("native-fixture", &cleared.ticket)
        .unwrap();

    let gate = Arc::new(Gate::default());
    let watch = Watch::new(
        &path,
        Plan {
            block: Some(gate.clone()),
            ..Plan::default()
        },
    );
    let release = ReleasePublish(gate.clone());
    let history = cleared.history.clone();
    let other = publishing.ticket.clone();
    let writer =
        std::thread::spawn(move || history.try_native_not_sent_for_test("native-fixture", &other));
    let entered = gate.clone();
    let entered = tokio::task::spawn_blocking(move || entered.wait_entered(WAIT_CAP));
    assert!(await_within(entered, WAIT_CAP).await.unwrap());

    let result = await_within(
        crate::services::discord::mailbox_clear_channel(
            &shared,
            &ProviderKind::Claude,
            key.channel_id,
        ),
        WAIT_CAP,
    )
    .await;
    drop(release);
    let _ = join_within(writer, WAIT_CAP);
    drop(watch);
    assert!(
        !result.persistence.failed.contains(&"native_input"),
        "another channel's history publish refused the clear: {:?}",
        result.persistence.failed
    );
    assert!(
        !result.persistence.count_unknown,
        "the clear could not count the waiting messages it discarded"
    );
    drop(custody);
}

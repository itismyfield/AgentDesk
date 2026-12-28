use super::*;

#[tokio::test(start_paused = true)]
async fn a_resolution_logged_before_a_crash_is_applied_without_a_second_entry() {
    let h = Harness::new();
    h.gate.acquired();
    let provider = ShadowProvider::Codex;
    let body = message(provider, "assistant", "held", "held reply");
    let (_, source) = transcript(&h._runtime.path().join("init"), "old.jsonl", "old", &body);
    let bindings = Arc::new(FakeBindings::new());
    let mut event = bound(
        1,
        None,
        BindingTarget::Source(source.clone()),
        BindingCause::Unknown,
        None,
    );
    event.provider = provider;
    bindings.commit(event);
    let run = || spawn_with(h.writer(), provider, bindings.clone());
    let (stop, task) = run();
    polls(3).await;
    halt(stop, task).await;
    assert!(h.port.posts().is_empty());
    h.store.seed_boundary_resolved(CHANNEL, &source, 0).unwrap();
    for _ in 0..2 {
        let (stop, task) = run();
        polls(3).await;
        halt(stop, task).await;
        assert_eq!(h.port.posts(), ["held reply"]);
    }
    let ledger = h
        ._runtime
        .path()
        .join("o_store")
        .join(CHANNEL.to_string())
        .join("ledger.jsonl");
    let text = std::fs::read_to_string(ledger).unwrap();
    assert_eq!(text.matches("\"boundary_resolved\"").count(), 1);
}

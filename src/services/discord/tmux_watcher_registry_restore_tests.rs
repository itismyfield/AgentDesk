use super::tmux_watcher_registry::{TerminalDeliveryFence, capture_watcher_identity_fence};
use super::{
    Arc, ChannelId, DeliveryLeaseCell, DeliveryLeaseKey, TmuxWatcherHandle, TmuxWatcherRegistry,
    tmux_watcher_now_ms,
};
fn live_watcher_handle(tmux_session_name: &str) -> TmuxWatcherHandle {
    TmuxWatcherHandle {
        tmux_session_name: tmux_session_name.to_string(),
        output_path: format!("/tmp/{tmux_session_name}.jsonl"),
        paused: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        resume_offset: Arc::new(std::sync::Mutex::new(None)),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        pause_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        turn_delivered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        last_heartbeat_ts_ms: Arc::new(std::sync::atomic::AtomicI64::new(tmux_watcher_now_ms())),
    }
}

#[test]
fn delivery_fence_judgment_and_destruction_are_atomic_against_a_racing_acquire() {
    use super::tmux_watcher_registry::set_delivery_fence_permitted_hook_for_tests;
    use crate::config::ExecutionIdentityMode;
    use std::sync::atomic::{AtomicBool, Ordering};

    const SITE: &str = "s4_r2_delivery_fence_atomicity";
    // Long enough that a lost race is a loud failure rather than a flake: the
    // acquirer would have to be descheduled for the whole window to look atomic
    // by accident.
    const HELD_OPEN: std::time::Duration = std::time::Duration::from_millis(300);

    let registry = Arc::new(TmuxWatcherRegistry::new_with_coords(std::sync::Arc::new(
        dashmap::DashMap::new(),
    )));
    let tmux = "AgentDesk-5071-s4r2-toctou";
    let owner = ChannelId::new(5_071_000_000_000_000_042);

    let handle = live_watcher_handle(tmux);
    let pinned_cancel = handle.cancel.clone();
    registry.insert(owner, handle);

    // Unleased at the judgment, so the conjunct permits and the removal is the
    // expected outcome. The race is about WHEN, not whether.
    let lease = Arc::new(DeliveryLeaseCell::new(owner));
    let contended_key = DeliveryLeaseKey::new(owner, 1, 5_071_000_042, None, None);

    let judged = Arc::new(AtomicBool::new(false));
    let racer = std::thread::spawn({
        let lease = Arc::clone(&lease);
        let registry = Arc::clone(&registry);
        let key = contended_key.clone();
        let judged = Arc::clone(&judged);
        let tmux = tmux.to_string();
        move || {
            while !judged.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }
            let acquired = lease.try_acquire(
                key,
                super::LeaseHolder::Sink,
                0,
                128,
                super::lease_now_ms().saturating_add(super::DELIVERY_LEASE_DEADLINE_MS),
            );
            // Read the registry the instant the lease is ours. Under r1 the row
            // is still there; under r2 the removal already happened.
            (acquired, registry.owner_channel_for_tmux_session(&tmux))
        }
    });

    let hook_judged = Arc::clone(&judged);
    let _hook = set_delivery_fence_permitted_hook_for_tests(Arc::new(move |site| {
        if site != SITE {
            return;
        }
        hook_judged.store(true, Ordering::Release);
        std::thread::sleep(HELD_OPEN);
    }));

    // `Legacy` reads no `.spawn_nonce` marker and pins no binding, so the
    // identity conjunct cannot be what decides this run.
    let identity_fence = capture_watcher_identity_fence(ExecutionIdentityMode::Legacy, SITE, tmux);
    let delivery_fence =
        TerminalDeliveryFence::capture(Arc::clone(&lease), contended_key.clone(), SITE);
    let removed = registry
        .under_identity_fence(identity_fence)
        .with_terminal_delivery_fence(delivery_fence)
        .remove_tmux_session_if_current(tmux, &pinned_cancel);
    assert!(
        removed.is_some(),
        "the cell was Unleased at the judgment, so the conjunct must permit"
    );

    let (acquired, owner_seen_by_racer) = racer.join().expect("racing acquirer thread");
    assert!(
        acquired,
        "the fence must not consume or block the lease itself; the racer takes it \
         once the destruction is done"
    );
    assert_eq!(
        owner_seen_by_racer, None,
        "a delivery lease taken under the judged key must never become live while \
         the destruction it was judged against is still pending"
    );
}

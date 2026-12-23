use super::*;

pub(super) async fn settle(
    settled: &mut HashMap<TurnKey, SettledTurn>,
    released: &mut HashMap<TurnKey, Instant>,
    key: TurnKey,
    provider: &ProviderKind,
    actor: Weak<CancelToken>,
    shared: &Arc<SharedData>,
) -> FinalizeOutcome {
    #[cfg(unix)]
    if shared.holds_native_finalizer(provider, key) {
        return FinalizeOutcome::Deferred;
    }
    released.remove(&key);
    if settled.contains_key(&key) {
        return FinalizeOutcome::AlreadyFinalized;
    }
    let turn = settled.entry(key).or_insert(SettledTurn {
        queue_eligible_published: false,
        at: Instant::now(),
    });
    #[cfg(any(test, feature = "test-support"))]
    test_panic_hook::maybe_panic_in_finalize();
    let Some(actor) = actor.upgrade() else {
        return FinalizeOutcome::AlreadyFinalized;
    };
    let Ok(removed_token) = episode::claim(shared, provider, key, actor).await else {
        return FinalizeOutcome::AlreadyFinalized;
    };
    cleanup::schedule_input_reaction(shared, key, "turn_finalizer_cleanup");
    episode::publish_released(shared, key);
    let decremented = crate::services::discord::saturating_decrement_global_active(shared);
    let global_active = shared
        .restart
        .global_active
        .load(std::sync::atomic::Ordering::Relaxed);
    tracing::debug!(
        target: "agentdesk::global_active",
        channel_id = key.channel_id.get(),
        user_msg_id = key.user_msg_id,
        global_active,
        decremented,
        "global_active decrement"
    );
    turn.publish_queue_eligible(shared, key);
    FinalizeOutcome::Finalized { removed_token }
}

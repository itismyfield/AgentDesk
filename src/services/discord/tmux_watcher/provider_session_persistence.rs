//! #3479 item-2: provider-session persistence helpers for the tmux watcher.
//!
//! Verbatim extraction (zero logic change) of the watcher provider-session
//! selector resolution/persistence helpers from `tmux_watcher.rs`. Items are
//! `pub(super)` here and re-imported by the parent so the watcher loop's call
//! sites stay byte-identical.

use super::*;

pub(super) fn thread_channel_id_for_watched_session(
    provider: &ProviderKind,
    tmux_session_name: &str,
) -> Option<u64> {
    let (observed_provider, channel) =
        parse_provider_and_channel_from_tmux_name(tmux_session_name)?;
    if &observed_provider != provider {
        return None;
    }
    crate::services::discord::adk_session::parse_thread_channel_id_from_name(&channel)
}

/// Resolve the provider session selector to durably persist at turn end.
///
/// #3095: a TUI resume turn frequently does NOT re-emit the provider session id
/// in its pane output, so `observed_session_id` (`state.last_session_id`) is
/// `None` on most committed turns even though resume is working off the durable
/// in-memory selector. Falling back to the cached `session.session_id` keeps the
/// DB selector in sync on every committed turn so resume survives an in-memory
/// cache loss (idle-expiry / dcserver restart). The fallback is guarded against
/// empty values so a stale/blank selector never overwrites a good DB row.
pub(super) fn resolve_persistable_provider_session_id(
    observed_session_id: Option<&str>,
    cached_session_id: Option<&str>,
) -> Option<String> {
    let nonempty = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    nonempty(observed_session_id).or_else(|| nonempty(cached_session_id))
}

/// Returns the selector persisted under this tmux session's own key.
pub(super) async fn persist_watcher_provider_session_id(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    provider: &ProviderKind,
    tmux_session_name: &str,
    session_id: Option<&str>,
    effects: crate::services::discord::channel_effects::ChannelEffects,
) -> Option<String> {
    // #3095: when the TUI did not re-emit a session id this turn, fall back to
    // the durable in-memory selector so the DB row is refreshed on every
    // committed turn — not only on the rare turns that print the id.
    let isolated = effects.suppressed();
    let session_id = {
        let mut data = shared.core.lock().await;
        let session = data
            .sessions
            .get_mut(&channel_id)
            .filter(|s| !s.cleared && !isolated);
        let cached_session_id = session.as_ref().and_then(|s| s.session_id.clone());
        let Some(session_id) =
            resolve_persistable_provider_session_id(session_id, cached_session_id.as_deref())
        else {
            return None;
        };
        if let Some(session) = session {
            session.restore_provider_session(Some(session_id.clone()));
        }
        session_id
    };

    let session_key = crate::services::discord::adk_session::build_namespaced_session_key(
        &shared.token_hash,
        provider,
        tmux_session_name,
    );
    crate::services::discord::adk_session::save_provider_session_id(
        &session_key,
        &session_id,
        Some(&session_id),
        provider,
        channel_id,
        shared.api_port,
    )
    .await;

    // #3053: persisting a provider selector is live runtime activity — emit an
    // auditable heartbeat touch so idle-kill's COALESCE(last_heartbeat,
    // created_at) row is refreshed and the candidate-key match is logged.
    // (hook_session already sets last_heartbeat; this adds the audit trail and
    // covers any divergent/legacy session_key the upsert did not reach.)
    touch_session_activity(
        shared.pg_pool.as_ref(),
        &shared.token_hash,
        provider,
        tmux_session_name,
        thread_channel_id_for_watched_session(provider, tmux_session_name),
        "provider_selector_persisted",
        "tmux_watcher.rs:persist_provider_session_selector",
    )
    .await;

    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] 👁 watcher persisted provider session selector for {} channel {}",
        tmux_session_name,
        channel_id.get()
    );
    Some(session_id)
}

#[cfg(test)]
#[path = "provider_session_persistence_tests.rs"]
mod isolation_tests;

#[cfg(test)]
mod tests {
    use super::resolve_persistable_provider_session_id;

    // #3095 core fix: a resume turn whose TUI output did NOT re-emit a session id
    // must still persist the durable in-memory selector so the DB row is kept in
    // sync and resume survives idle-expiry / dcserver restart.
    #[test]
    fn persistable_provider_session_falls_back_to_cached_selector_on_resume_turn() {
        assert_eq!(
            resolve_persistable_provider_session_id(None, Some("cached-sid")),
            Some("cached-sid".to_string())
        );
    }

    #[test]
    fn watcher_thread_id_requires_a_provider_matched_legacy_thread_segment() {
        let codex = super::ProviderKind::Codex;
        for (name, expected) in [
            ("dm-100000000000000081", None),
            ("lane-100000000000000081", None),
            ("lane-t100000000000000081", Some(100000000000000081)),
        ] {
            let session = codex.build_tmux_session_name(name);
            assert_eq!(
                super::thread_channel_id_for_watched_session(&codex, &session),
                expected
            );
            assert_eq!(
                super::thread_channel_id_for_watched_session(
                    &super::ProviderKind::Claude,
                    &session
                ),
                None
            );
        }
    }
}

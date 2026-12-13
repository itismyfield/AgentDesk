use super::*;

pub const DRAFT_RELEASE_POLL: std::time::Duration = std::time::Duration::from_secs(5);

const DRAFT_RELEASE_WATCH: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

use crate::services::discord::busy_followup_retry_store::draft_release_watch::OBSERVED_HINTS;
pub use crate::services::discord::busy_followup_retry_store::draft_release_watch::draft_release_watches;

pub(super) fn watch_draft_release(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel_id: ChannelId,
    session: String,
) {
    let key = (channel_id.get(), session.clone());
    {
        let mut watches = draft_release_watches();
        if !watches.insert(key.clone()) {
            return;
        }
        OBSERVED_HINTS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&key);
    }
    tokio::spawn(async move {
        let binding_key = crate::services::claude_tui::input::PaneIdentity::capture;
        let mut binding = binding_key(&session);
        let started = tokio::time::Instant::now();
        let mut any_released = false;
        let mut last_hint = None;
        while started.elapsed() < DRAFT_RELEASE_WATCH {
            tokio::time::sleep(DRAFT_RELEASE_POLL).await;
            if binding.is_none() {
                binding = binding_key(&session);
            }
            if binding.is_none() || binding_key(&session) != binding {
                continue;
            }
            if shared
                .tmux_watchers
                .channel_binding(&channel_id)
                .is_some_and(|current| current.tmux_session_name != session)
            {
                continue;
            }
            let released = draft_lifted(&session).await;
            #[cfg(unix)]
            let hint = if !released
                && crate::services::claude_tui::busy_inject::stash_enabled(Some(channel_id.get()))
            {
                let session = session.clone();
                tokio::task::spawn_blocking(move || {
                    crate::services::claude_tui::input::submission::wake_hint(&session)
                })
                .await
                .unwrap_or(None)
            } else {
                None
            };
            #[cfg(not(unix))]
            let hint: Option<String> = None;
            if !released && (hint.is_none() || hint == last_hint) {
                continue;
            }
            let snapshot = super::super::mailbox_snapshot(&shared, channel_id).await;
            let live_ids = snapshot
                .intervention_queue
                .iter()
                .flat_map(|input| {
                    std::iter::once(input.message_id.get())
                        .chain(input.source_message_ids.iter().map(|id| id.get()))
                })
                .collect();
            if binding_key(&session) != binding {
                continue;
            }
            let pass = super::super::busy_followup_retry_store::release_draft_holds(
                &provider,
                channel_id.get(),
                &session,
                &live_ids,
            );
            any_released |= pass.released > 0;
            tracing::info!(
                provider = %provider.as_str(),
                channel_id = channel_id.get(),
                released = pass.released,
                retry = pass.retry,
                "claude_tui draft protection lifted; releasing held follow-ups"
            );

            if pass.retry {
                continue;
            }
            if any_released {
                let reason = "claude_tui_draft_hold_released";
                let (shared, provider) = (shared.clone(), provider.clone());
                if hint.is_some() {
                    super::super::queue_io::schedule_deferred_idle_queue_kickoff_immediate(
                        shared, provider, channel_id, reason,
                    );
                } else {
                    super::super::schedule_deferred_idle_queue_kickoff(
                        shared, provider, channel_id, reason,
                    );
                }
            }
            if released {
                break;
            }
            last_hint = hint;
            if let Some(hint) = &last_hint {
                OBSERVED_HINTS
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(key.clone(), hint.clone());
            }
            any_released = false;
        }
        let mut watches = draft_release_watches();
        OBSERVED_HINTS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&key);
        watches.remove(&key);
    });
}

async fn draft_lifted(session: &str) -> bool {
    use crate::services::claude_tui::composer_lock::{draft_guarded, draft_released};
    if !draft_guarded(session) {
        return true;
    }
    let session = session.to_string();
    let released = tokio::task::spawn_blocking(move || draft_released(&session)).await;
    released.unwrap_or(false)
}

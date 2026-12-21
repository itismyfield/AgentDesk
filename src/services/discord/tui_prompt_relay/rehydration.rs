use super::*;
use crate::services::session_host::with_tmux_source_authority;
#[cfg(test)]
use std::collections::HashMap;
pub(in crate::services::discord) mod codex_marker;
use codex_marker::codex_rollout_session_id;

/// A newly published source wakes through its channel's existing runtime and owner drive.
#[cfg(unix)]
pub(crate) fn observer_binding_published(
    tmux: String,
    published: crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
) {
    #[cfg(test)]
    if let Some(published) = OBSERVER_PUBLICATION_FOR_TESTS
        .lock()
        .unwrap()
        .get(&tmux)
        .cloned()
    {
        published();
    }
    let binding_root = super::super::turn_presence::supervisor::binding_read_root();
    let Some(registry) = crate::services::discord::health::runtime_registry::runtime_registry()
    else {
        return;
    };
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let provider = match published.runtime_kind {
        RuntimeHandoffKind::ClaudeTui => ProviderKind::Claude,
        RuntimeHandoffKind::CodexTui => ProviderKind::Codex,
        _ => return,
    };
    runtime.spawn(async move {
        // Publication keeps source authority until its channel mapping is installed too.
        let attached = tokio::task::spawn_blocking(move || {
            with_tmux_source_authority(&tmux, |authority| {
                let current = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session_under_source_authority(authority)?;
                if (current.runtime_kind, &current.session_id, &current.output_path)
                    != (published.runtime_kind, &published.session_id, &published.output_path)
                {
                    return None;
                }
                let channel = crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(&tmux)?;
                Some((tmux.clone(), channel, current))
            })
        }).await;
        let Ok(Some((tmux, channel, binding))) = attached else {
            return;
        };
        let shared = registry.shared_for_provider_on_channel(&provider, ChannelId::new(channel)).await;
        if let Some(shared) = shared
            && let Some(wake) = wake_observed_source(&shared, &provider, tmux, channel, binding,
                binding_root,
            )
        {
            let _ = wake.await;
        }
    });
}

#[cfg(unix)]
fn wake_observed_source(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    tmux: String,
    channel: u64,
    binding: crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
    binding_root: Option<std::path::PathBuf>,
) -> Option<tokio::task::JoinHandle<()>> {
    if binding.session_id.as_deref().is_none_or(str::is_empty)
        || std::fs::metadata(&binding.output_path).is_err()
    {
        return None;
    }
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    let (shared, provider) = (shared.clone(), provider.clone());
    Some(runtime.spawn(async move {
        let channel_id = ChannelId::new(channel);
        let mailbox = shared.mailbox(channel_id);
        let finished = shared.mailboxes.turn_finished(channel_id);
        let pending = mailbox
            .v2_request(|slot| Ok(slot.as_ref().is_some_and(|owner| owner.front().is_some())));
        if pending.await != Ok(true) {
            return;
        }
        // An idle refusal answers its drive before its bridge releases the turn token.
        if mailbox.has_active_turn().await == Ok(true) {
            #[cfg(test)]
            if let Some(waiting) = OBSERVER_WAITING_FOR_TESTS
                .lock()
                .unwrap()
                .get(&channel)
                .cloned()
            {
                waiting();
            }
            finished.wait().await;
        }
        let pending = mailbox
            .v2_request(|slot| Ok(slot.as_ref().is_some_and(|owner| owner.front().is_some())));
        if pending.await != Ok(true) {
            return;
        }
        let published = super::super::turn_presence::supervisor::observe_source_busy(
            &shared,
            &provider,
            channel,
            &tmux,
            &binding,
            binding_root,
        )
        .await;
        if published.unwrap_or_else(|| {
            crate::services::tui_turn_state::observe_provider_jsonl_turn_state(
                &provider,
                Path::new(&binding.output_path),
            )
            .is_busy()
        }) {
            #[cfg(test)]
            observer_busy_seen_for_tests(channel);
            return;
        }
        let pending = mailbox
            .v2_request(|slot| Ok(slot.as_ref().is_some_and(|owner| owner.front().is_some())));
        if pending.await != Ok(true) {
            return;
        }
        #[cfg(test)]
        let kickoff = OBSERVER_KICKOFF_FOR_TESTS
            .lock()
            .unwrap()
            .get(&channel)
            .cloned();
        #[cfg(test)]
        if let Some(kickoff) = kickoff {
            kickoff();
            return;
        }
        // The existing drive coalesces a source attaching during its refused handoff.
        super::super::schedule_deferred_idle_queue_kickoff_immediate(
            shared,
            provider,
            channel_id,
            "idle_observer_attached",
        );
    }))
}

#[cfg(all(test, unix))]
type ObserverKickoff = Arc<dyn Fn() + Send + Sync>;
#[cfg(all(test, unix))]
pub(in crate::services::discord) static OBSERVER_KICKOFF_FOR_TESTS: std::sync::LazyLock<
    std::sync::Mutex<HashMap<u64, ObserverKickoff>>,
> = std::sync::LazyLock::new(Default::default);
#[cfg(all(test, unix))]
pub(in crate::services::discord) static OBSERVER_WAITING_FOR_TESTS: std::sync::LazyLock<
    std::sync::Mutex<HashMap<u64, ObserverKickoff>>,
> = std::sync::LazyLock::new(Default::default);
#[cfg(all(test, unix))]
pub(in crate::services::discord) static OBSERVER_BUSY_FOR_TESTS: std::sync::LazyLock<
    std::sync::Mutex<HashMap<u64, ObserverKickoff>>,
> = std::sync::LazyLock::new(Default::default);
#[cfg(all(test, unix))]
fn observer_busy_seen_for_tests(channel: u64) {
    let seen = OBSERVER_BUSY_FOR_TESTS
        .lock()
        .unwrap()
        .get(&channel)
        .cloned();
    if let Some(seen) = seen {
        seen();
    }
}

#[cfg(all(test, unix))]
pub(in crate::services::discord) static OBSERVER_PUBLICATION_FOR_TESTS: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, ObserverKickoff>>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(unix)]
pub(in crate::services::discord) fn codex_tui_rehydrated_binding_from_rollout_path(
    tmux_session_name: &str,
    rollout_path: &Path,
    session_id: Option<String>,
) -> Option<crate::services::tui_prompt_dedupe::TuiRuntimeBinding> {
    if !rollout_path.exists()
        || crate::services::codex_tui::rollout_index::rollout_is_subagent(rollout_path)
    {
        return None;
    }
    let (relay_output_path, relay_last_offset) =
        codex_marker::relay_checkpoint(tmux_session_name, rollout_path);
    let session_id = session_id.or_else(|| codex_rollout_session_id(rollout_path));
    let input_start = codex_marker::bootstrap(tmux_session_name, rollout_path, session_id.clone())?;
    Some(crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
        runtime_kind: RuntimeHandoffKind::CodexTui,
        output_path: rollout_path.display().to_string(),
        relay_output_path,
        input_fifo_path: None,
        session_id,
        last_offset: input_start,
        relay_last_offset,
    })
}

#[cfg(all(test, unix))]
#[path = "rehydration/idempotency_tests.rs"]
mod idempotency_tests;

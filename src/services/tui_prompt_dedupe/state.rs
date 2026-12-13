use super::*;
use crate::services::session_host::{TmuxSourceAuthority, try_with_tmux_source_authority};

impl TuiPromptDedupeState {
    pub(super) fn record_recent_observed_prompt(
        &mut self,
        provider: &str,
        tmux_session_name: &str,
        prompt: &str,
    ) {
        self.recent_observed_by_tmux
            .entry(PromptKey::new(provider, tmux_session_name))
            .or_default()
            .push_back(TimedValue {
                value: prompt.to_string(),
                recorded_at: Instant::now(),
            });
    }

    pub(super) fn purge_expired(&mut self) {
        let now = Instant::now();
        self.pending_by_tmux.retain(|_, queue| {
            while queue
                .front()
                .is_some_and(|entry| now.duration_since(entry.recorded_at) > PENDING_PROMPT_TTL)
            {
                queue.pop_front();
            }
            !queue.is_empty()
        });
        self.recent_observed_by_tmux.retain(|_, queue| {
            while queue
                .front()
                .is_some_and(|entry| now.duration_since(entry.recorded_at) > RECENT_OBSERVED_TTL)
            {
                queue.pop_front();
            }
            !queue.is_empty()
        });
        self.channel_by_tmux
            .retain(|_, entry| now.duration_since(entry.recorded_at) <= SESSION_MAPPING_TTL);
        #[rustfmt::skip]
        let expired = self.runtime_by_tmux.iter().filter(|(_, entry)| now.duration_since(entry.recorded_at) > SESSION_MAPPING_TTL).map(|(tmux, _)| tmux.clone()).collect::<Vec<_>>();
        for tmux in expired {
            #[rustfmt::skip]
            let _ = try_with_tmux_source_authority(&tmux, |authority| { authority.invalidate(); self.runtime_by_tmux.remove(&tmux) });
        }
        // #3885 follow-up: anchors live `PROMPT_ANCHOR_SUBMIT_TTL` (4h) so a long
        // streaming turn's anchor is not purged mid-stream (see the constant). The
        // relayed-entry ledger below intentionally keeps the 30min
        // `PROMPT_ANCHOR_TTL`.
        self.prompt_anchor_by_tmux
            .retain(|_, entry| now.duration_since(entry.recorded_at) <= PROMPT_ANCHOR_SUBMIT_TTL);
        self.native_turn_by_tmux
            .retain(|_, entry| now.duration_since(entry.recorded_at) <= PROMPT_ANCHOR_SUBMIT_TTL);
        self.ssh_direct_observation_by_tmux
            .retain(|_, entry| now.duration_since(entry.recorded_at) <= SSH_DIRECT_OBSERVATION_TTL);
        self.external_input_relay_lease_by_tmux.retain(|_, entry| {
            now.duration_since(entry.recorded_at) <= EXTERNAL_INPUT_RELAY_LEASE_TTL
        });
        self.deferred_anchor_completion_by_tmux.retain(|_, entry| {
            now.duration_since(entry.recorded_at) <= DEFERRED_ANCHOR_COMPLETION_TTL
        });
        // #3540: relayed-entry-id ledger — purge ids older than PROMPT_ANCHOR_TTL
        // (30min), long enough to span a watermark-reset / jsonl-rotation +
        // self-loop window while bounding memory growth.
        self.relayed_entry_ids_by_tmux.retain(|_, queue| {
            while queue
                .front()
                .is_some_and(|entry| now.duration_since(entry.recorded_at) > PROMPT_ANCHOR_TTL)
            {
                queue.pop_front();
            }
            !queue.is_empty()
        });
        self.purge_expired_injected_steers(now);
        self.expire_handoffs(now);
        // Prompt ids wait for the scanner, which reaches a row only after the turn
        // ends; 4h is the observation-delay budget, not a guaranteed turn bound.
        self.relayed_prompt_ids_by_tmux.retain(|_, queue| {
            while queue.front().is_some_and(|entry| {
                now.duration_since(entry.recorded_at) > PROMPT_ANCHOR_SUBMIT_TTL
            }) {
                queue.pop_front();
            }
            !queue.is_empty()
        });
    }

    pub(super) fn purge_expired_runtime_binding_under_authority(
        &mut self,
        authority: &TmuxSourceAuthority<'_>,
    ) {
        let tmux_session_name = authority.session();
        if self
            .runtime_by_tmux
            .get(tmux_session_name)
            .is_some_and(|entry| entry.recorded_at.elapsed() > SESSION_MAPPING_TTL)
        {
            authority.invalidate();
        }
        #[rustfmt::skip]
        self.runtime_by_tmux.retain(|key, entry| key != tmux_session_name || entry.recorded_at.elapsed() <= SESSION_MAPPING_TTL);
    }

    pub(super) fn remove_provider_session_mappings_for_tmux(
        &mut self,
        tmux_session_name: &str,
    ) -> bool {
        let before = self.tmux_by_provider_session.len();
        self.tmux_by_provider_session
            .retain(|_, entry| entry.value != tmux_session_name);
        before != self.tmux_by_provider_session.len()
    }
}

/// Whether a live response-anchor slot of `provider` names this exact channel message.
pub fn prompt_anchor_names(provider: &str, channel_id: u64, message_id: u64) -> bool {
    let provider = normalize_provider(provider);
    let state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    state.prompt_anchor_by_tmux.iter().any(|(key, entry)| {
        key.provider == provider
            && entry.value.channel_id == channel_id
            && entry.value.message_id == message_id
            && entry.recorded_at.elapsed() <= PROMPT_ANCHOR_SUBMIT_TTL
    })
}

#[cfg(test)]
thread_local! {
    // Binding publications open on this thread; other test threads may hold STATE meanwhile.
    static BINDING_PUBLICATION_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) struct BindingPublicationHeld;

#[cfg(test)]
impl BindingPublicationHeld {
    pub(super) fn enter() -> Self {
        BINDING_PUBLICATION_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

#[cfg(test)]
impl Drop for BindingPublicationHeld {
    fn drop(&mut self) {
        BINDING_PUBLICATION_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

#[cfg(test)]
pub(crate) fn assert_marker_publication_unlocked_for_tests() {
    assert!(
        BINDING_PUBLICATION_DEPTH.with(std::cell::Cell::get) == 0,
        "binding cache mutex must not cover marker IO"
    );
    crate::services::cluster::stream_relay::source_read_proof::assert_revision_unlocked_for_tests();
}

/// Test-only raw view of one tmux session's runtime-binding and channel entries; nothing is purged.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn with_tmux_entries_for_tests<R>(
    tmux_session_name: &str,
    edit: impl FnOnce(&mut Option<(TuiRuntimeBinding, Instant)>, &mut Option<(u64, Instant)>) -> R,
) -> R {
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    let binding = state.runtime_by_tmux.remove(tmux_session_name);
    let mut binding = binding.map(|entry| (entry.value, entry.recorded_at));
    let channel = state.channel_by_tmux.remove(tmux_session_name);
    let mut channel = channel.map(|entry| (entry.value, entry.recorded_at));
    let result = edit(&mut binding, &mut channel);
    let key = tmux_session_name.to_string();
    if let Some((value, recorded_at)) = binding {
        let entry = TimedValue { value, recorded_at };
        state.runtime_by_tmux.insert(key.clone(), entry);
    }
    if let Some((value, recorded_at)) = channel {
        let entry = TimedValue { value, recorded_at };
        state.channel_by_tmux.insert(key, entry);
    }
    result
}

/// Test-only: ages every stamp past the session-mapping TTL and returns an already expired stamp.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn expired_session_mapping_stamp_for_tests() -> Instant {
    let past_ttl = SESSION_MAPPING_TTL + Duration::from_secs(1);
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    let _ = state.aged_stamp_for_tests(past_ttl);
    Instant::now() - past_ttl
}

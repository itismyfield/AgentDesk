//! #5957: arm a watcher absence from the routing registry, which outlives the
//! watcher, instead of from the mailbox/inflight authorities that an idle
//! channel empties. See the PR body for the 2026-09-16 forensics.

use std::collections::HashSet;
use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use super::super::e2e_cells::E2eCells;
use super::{
    WATCHER_ABSENCE, WatcherAbsenceKey, WatcherAbsenceState, runtime_owning_watcher,
    saturating_age_secs,
};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;

/// Four STALL-WATCHDOG ticks. Normal recovery takes one, so this WARN only ever
/// means "recovery is not happening"; it sits below
/// [`super::WATCHER_ABSENCE_DEADMAN_SECS`] so the two form a ladder.
pub(super) const IDLE_RELAY_ABSENCE_WARN_SECS: u64 = 120;

/// A live TUI session whose routing survived its watcher.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RoutableUnwatchedSession {
    pub(super) channel_id: ChannelId,
    pub(super) tmux_session: String,
}

/// The TUI runtime kind a provider's idle relay binds under; `None` providers
/// have no idle relay to lose.
pub(super) fn tui_runtime_kind_for(provider: &ProviderKind) -> Option<RuntimeHandoffKind> {
    match provider {
        ProviderKind::Claude => Some(RuntimeHandoffKind::ClaudeTui),
        ProviderKind::Codex => Some(RuntimeHandoffKind::CodexTui),
        _ => None,
    }
}

pub(super) fn excluded_legacy_watcher(
    provider: &ProviderKind,
    channel: ChannelId,
    cells: &E2eCells,
) -> bool {
    cells.contains(channel)
        || crate::services::tui_o::cutover::owns_output(channel.get())
        || crate::services::session_host::thread_host::execution_for(channel.get(), provider)
            .endpoint()
            .is_some()
}

/// PURE arming decision: a session qualifies only when it is a live session of
/// this provider, carries a TUI binding of the matching kind, resolves to an
/// authoritative owner channel (never the dedupe mirror — #3018) and no runtime
/// owns a watcher for it. `already_seen` keeps one channel from arming twice.
pub(super) fn routable_unwatched_sessions(
    provider: &ProviderKind,
    live_sessions: &[String],
    tui_binding_kind: impl Fn(&str) -> Option<RuntimeHandoffKind>,
    authoritative_owner: impl Fn(&str) -> Option<ChannelId>,
    watcher_present: impl Fn(ChannelId) -> bool,
    already_seen: &HashSet<ChannelId>,
) -> Vec<RoutableUnwatchedSession> {
    use crate::services::provider::session_source::tmux_session_provider;
    routable_unwatched_sessions_reading(
        provider,
        live_sessions,
        tui_binding_kind,
        authoritative_owner,
        watcher_present,
        already_seen,
        tmux_session_provider,
    )
}

/// [`routable_unwatched_sessions`] over a given provider reader. The reader can ask tmux, so
/// it runs last: a session with no binding, no owner or a live watcher never reaches it.
fn routable_unwatched_sessions_reading(
    provider: &ProviderKind,
    live_sessions: &[String],
    tui_binding_kind: impl Fn(&str) -> Option<RuntimeHandoffKind>,
    authoritative_owner: impl Fn(&str) -> Option<ChannelId>,
    watcher_present: impl Fn(ChannelId) -> bool,
    already_seen: &HashSet<ChannelId>,
    session_provider: impl Fn(&str) -> Option<ProviderKind>,
) -> Vec<RoutableUnwatchedSession> {
    let Some(expected_kind) = tui_runtime_kind_for(provider) else {
        return Vec::new();
    };
    let mut seen = already_seen.clone();
    let mut candidates = Vec::new();
    for tmux_session in live_sessions {
        if tui_binding_kind(tmux_session) != Some(expected_kind) {
            continue;
        }
        let Some(channel_id) = authoritative_owner(tmux_session) else {
            continue;
        };
        if watcher_present(channel_id) || seen.contains(&channel_id) {
            continue;
        }
        // One host runs Claude and Codex sessions side by side and each provider's watchdog
        // pass sweeps only its own.
        if session_provider(tmux_session).as_ref() != Some(provider) {
            continue;
        }
        seen.insert(channel_id);
        candidates.push(RoutableUnwatchedSession {
            channel_id,
            tmux_session: tmux_session.clone(),
        });
    }
    candidates
}

/// PURE: one WARN per absence episode, not one per 30 s tick.
pub(super) fn idle_relay_absence_warn_due(absence_secs: u64, announced: bool) -> bool {
    !announced && absence_secs >= IDLE_RELAY_ABSENCE_WARN_SECS
}

/// Arm the absences whose only surviving evidence is the routing registry.
/// Grounds are that entry, never the watcher-stop event: a deliberate
/// `cancel=true` shutdown of a session that is really gone drops out once tmux
/// stops listing it, while one that leaves a live adopted TUI pane behind is
/// exactly the case that must recover. Returns how many absences it observed.
pub(super) async fn observe_routable_unwatched_tui_sessions(
    provider: &ProviderKind,
    runtimes: &[Arc<SharedData>],
    watcher_derived: &std::collections::HashSet<ChannelId>,
    now_unix_secs: i64,
) -> usize {
    if tui_runtime_kind_for(provider).is_none() {
        return 0;
    }
    // One `tmux list-sessions` per pass, off the executor: listing is both the
    // enumeration and the liveness proof. An unavailable tmux yields no
    // candidates rather than a false absence.
    let Ok(Ok(live_sessions)) =
        tokio::task::spawn_blocking(crate::services::platform::tmux::list_session_names).await
    else {
        return 0;
    };
    // The arming decision leaves the executor too: a bound session's provider can ask tmux.
    let (pass_provider, pass_runtimes) = (provider.clone(), runtimes.to_vec());
    let pass_seen = watcher_derived.clone();
    let armed = tokio::task::spawn_blocking(move || {
        let runtimes = pass_runtimes.as_slice();
        routable_unwatched_sessions(
            &pass_provider,
            &live_sessions,
            |tmux_session| {
                crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(tmux_session)
                    .map(|binding| binding.runtime_kind)
            },
            |tmux_session| {
                runtimes.iter().find_map(|runtime| {
                    runtime
                        .tmux_watchers
                        .owner_channel_for_tmux_session(tmux_session)
                })
            },
            |channel_id| runtime_owning_watcher(runtimes, channel_id).is_some(),
            &pass_seen,
        )
    })
    .await;
    let Ok(candidates) = armed else {
        return 0;
    };
    let cells = E2eCells::new();
    let mut absent = 0usize;
    for candidate in candidates {
        if observe_routable_unwatched_session(provider, &candidate, now_unix_secs, &cells) {
            absent += 1;
        }
    }
    absent
}

/// Record one routable-but-unwatched session and announce it past
/// [`IDLE_RELAY_ABSENCE_WARN_SECS`]. The entry lands in the same
/// [`super::WATCHER_ABSENCE`] map the relay-work path uses, so the respawn retry
/// later in this very tick picks it up — recovery within one 30 s tick instead
/// of a process restart. Returns whether the channel is now tracked as absent.
pub(super) fn observe_routable_unwatched_session(
    provider: &ProviderKind,
    candidate: &RoutableUnwatchedSession,
    now_unix_secs: i64,
    cells: &E2eCells,
) -> bool {
    if excluded_legacy_watcher(provider, candidate.channel_id, cells) {
        return false;
    }
    let key = WatcherAbsenceKey::new(provider, candidate.channel_id);
    // A channel the relay-work sweep already observed on this tick carries the
    // richer evidence (and the dead-man ERROR); do not double-observe it.
    if observed_on_this_tick(&key, now_unix_secs) {
        return true;
    }
    let mut entry = WATCHER_ABSENCE
        .entry(key)
        .or_insert_with(|| WatcherAbsenceState::newly_absent(now_unix_secs));
    entry.last_seen_unix_secs = now_unix_secs;
    let absence_secs = saturating_age_secs(entry.first_seen_unix_secs, now_unix_secs);
    if idle_relay_absence_warn_due(absence_secs, entry.idle_relay_announced || entry.escalated) {
        entry.idle_relay_announced = true;
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::warn!(
            channel_id = candidate.channel_id.get(),
            provider = provider.as_str(),
            tmux_session = %candidate.tmux_session,
            absence_secs,
            warn_after_secs = IDLE_RELAY_ABSENCE_WARN_SECS,
            "  [{ts}] STALL-WATCHDOG: channel {} has a live TUI tmux session with authoritative routing but no watcher for {absence_secs}s",
            candidate.channel_id.get(),
        );
    }
    true
}

/// Both sweeps stamp `last_seen_unix_secs` with the pass's single `now`, so
/// equality is the same-tick test.
pub(super) fn observed_on_this_tick(key: &WatcherAbsenceKey, now_unix_secs: i64) -> bool {
    WATCHER_ABSENCE
        .get(key)
        .is_some_and(|state| state.last_seen_unix_secs == now_unix_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(name: &str) -> String {
        name.to_string()
    }

    #[test]
    fn only_committed_o_excludes_a_matching_legacy_watcher() {
        use crate::services::tui_o::cutover::test_override::{force_candidates, force_channels};

        let _absence = super::super::blocking_lock_watcher_absence_for_test();
        let provider = ProviderKind::Claude;
        for (id, owned) in [(51_012, false), (51_013, true)] {
            let bindings = [(id, RuntimeHandoffKind::ClaudeTui)];
            let _boot = if owned {
                force_channels(&bindings)
            } else {
                force_candidates(&bindings)
            };
            let channel_id = ChannelId::new(id);
            let session = RoutableUnwatchedSession {
                channel_id,
                tmux_session: format!("idle-{id}"),
            };
            let logs = crate::logging::tests::capture_logs_with_default_filter(|| {
                for now in [1, 1 + IDLE_RELAY_ABSENCE_WARN_SECS as i64] {
                    observe_routable_unwatched_session(
                        &provider,
                        &session,
                        now,
                        &E2eCells::default(),
                    );
                }
            });
            super::super::clear_watcher_absence(&provider, channel_id);
            assert_eq!(
                logs.lines()
                    .any(|line| line.contains("WARN") && line.contains(&session.tmux_session)),
                !owned,
                "{logs}"
            );
        }
    }

    const ADK_CC_CHANNEL: u64 = 51_001;

    /// Ten personal sessions and a watched one cost no provider read; the one bound,
    /// unwatched session costs exactly one.
    #[test]
    fn only_a_bound_unwatched_session_has_its_provider_read() {
        let mut sessions: Vec<String> = (0..10).map(|n| format!("work-notes-{n}")).collect();
        sessions.extend([session("스마트홈-cc"), session("스마트홈-watched")]);
        let reads = std::cell::RefCell::new(Vec::new());
        let armed = routable_unwatched_sessions_reading(
            &ProviderKind::Claude,
            &sessions,
            |name| {
                name.starts_with("스마트홈")
                    .then_some(RuntimeHandoffKind::ClaudeTui)
            },
            |name| match name {
                "스마트홈-cc" => Some(ChannelId::new(ADK_CC_CHANNEL)),
                "스마트홈-watched" => Some(ChannelId::new(ADK_CC_CHANNEL + 1)),
                _ => None,
            },
            |channel_id| channel_id.get() != ADK_CC_CHANNEL,
            &HashSet::new(),
            |name| {
                reads.borrow_mut().push(name.to_string());
                Some(ProviderKind::Claude)
            },
        );
        assert_eq!(reads.into_inner(), vec!["스마트홈-cc".to_string()]);
        assert_eq!(armed.len(), 1);
        assert_eq!(armed[0].tmux_session, "스마트홈-cc");
        assert!(
            armed[0].channel_id.get() == 51_001,
            "unexpected channel for the unwatched session"
        );
    }
}

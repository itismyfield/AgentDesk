//! Which effect the owner runs for an attempt and the writer lane it waits on, both read from the
//! verified execution and the target's observed phase, never from a request label.
#![cfg(unix)]
use super::origin::{Execution, InputOrigin};
use super::refusal::{Cause, NoKey};

/// One logical writer (host, root, history's session), nonce left out; a Herdr pane itself is
/// held by the owner's physical writer lease, so two sessions never write one pane at once.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TargetKey {
    host: String,
    root: String,
    pane: String,
}

impl TargetKey {
    /// The attempt's own target fields, unaltered; an attempt missing any of them, its execution
    /// nonce included, has no lane.
    pub(crate) fn of(attempt: &serde_json::Value) -> Result<Self, String> {
        let target = &attempt["target"];
        let field = |name: &str| {
            (target[name].as_str())
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .ok_or_else(|| format!("attempt target lacks {name}"))
        };
        field("execution_nonce")?;
        Ok(Self {
            host: field("host")?,
            root: field("root")?,
            pane: field("owner")?,
        })
    }
}

/// What the target was observed doing when the attempt was prepared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// No live execution: only an actual create may take the input as its first prompt.
    Absent,
    Idle,
    Busy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    ClaudeBusy,
    ClaudeIdle,
    /// A busy Codex tmux pane: main's Codex busy transaction aimed at the open model turn.
    CodexBusy,
    /// An idle Codex tmux pane: the owner's pinned paste and Enter after one composer read.
    CodexIdle,
    /// A busy Codex pane hosted on Herdr: the owner's adapter of that transaction on the gate.
    CodexHerdrBusy,
    /// The first prompt of an execution the provider's launch creates.
    Cold,
    /// An idle Herdr pane's next prompt, written by its driver on the bound execution.
    HerdrIdle,
    /// The owner keeps the original and sends nothing; no other path takes it either.
    Held(Cause),
}

/// `None` when the owner does not take the input at all; every owned input gets a route.
pub fn route(
    execution: Execution,
    origin: InputOrigin,
    provider: &str,
    host: &str,
    phase: Phase,
) -> Option<Route> {
    if !execution.owner_takes(origin) {
        return None;
    }
    if execution == Execution::RemoteTui {
        return Some(Route::Held(Cause::RemotePlacement));
    }
    // Machine starts and Decisions complete on their own turn; people join the one running.
    if !origin.joins_running_turn() && phase == Phase::Busy {
        return Some(Route::Held(Cause::StartWaiting));
    }
    Some(match (provider, host, phase) {
        ("claude" | "codex", "tmux" | "herdr", Phase::Absent) => Route::Cold,
        ("claude", "tmux" | "herdr", Phase::Busy) => Route::ClaudeBusy,
        ("claude", "tmux", Phase::Idle) => Route::ClaudeIdle,
        ("codex", "tmux", Phase::Busy) => Route::CodexBusy,
        ("codex", "tmux", Phase::Idle) => Route::CodexIdle,
        ("codex", "herdr", Phase::Busy) => Route::CodexHerdrBusy,
        ("claude" | "codex", "herdr", Phase::Idle) => Route::HerdrIdle,
        _ => Route::Held(Cause::ProviderUnsupported),
    })
}

pub(in crate::services::discord) fn held(cause: Cause) -> NoKey {
    NoKey::new(
        cause,
        match cause {
            Cause::RemotePlacement => "remote_placement",
            Cause::StartWaiting => "synthetic_waits_idle",
            Cause::ProviderUnsupported => "provider_unsupported",
            _ => "owner_route_held",
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A start or routine waits on any busy pane; only a Discord front joins a running turn.
    #[test]
    fn a_synthetic_origin_is_held_on_every_busy_pane() {
        for origin in [InputOrigin::HttpStart, InputOrigin::Routine] {
            for (provider, host) in [
                ("claude", "tmux"),
                ("claude", "herdr"),
                ("codex", "tmux"),
                ("codex", "herdr"),
            ] {
                let held = route(Execution::LocalTui, origin, provider, host, Phase::Busy);
                assert_eq!(held, Some(Route::Held(Cause::StartWaiting)), "{origin:?}");
                let idle = route(Execution::LocalTui, origin, provider, host, Phase::Idle);
                assert!(!matches!(idle, Some(Route::Held(_))), "{origin:?} {idle:?}");
            }
        }
    }
    /// A Decision is a person's input and still never takes a busy route.
    #[test]
    fn a_decision_is_held_on_every_busy_pane_and_runs_on_an_idle_one() {
        let origin = InputOrigin::Decision;
        assert!(origin.is_person() && !origin.joins_running_turn());
        for provider in ["claude", "codex"] {
            for host in ["tmux", "herdr"] {
                let route_at = |phase| route(Execution::LocalTui, origin, provider, host, phase);
                assert_eq!(
                    route_at(Phase::Busy),
                    Some(Route::Held(Cause::StartWaiting))
                );
                for phase in [Phase::Idle, Phase::Absent] {
                    assert_eq!(
                        route_at(phase),
                        route(
                            Execution::LocalTui,
                            InputOrigin::Discord,
                            provider,
                            host,
                            phase
                        )
                    );
                }
            }
        }
        for origin in [InputOrigin::Discord, InputOrigin::Imessage] {
            assert!(origin.joins_running_turn(), "{origin:?}");
        }
    }

    #[test]
    fn imessage_joins_busy_panes_as_discord_does() {
        for provider in ["claude", "codex"] {
            for host in ["tmux", "herdr"] {
                let route_for =
                    |origin| route(Execution::LocalTui, origin, provider, host, Phase::Busy);
                assert_eq!(
                    route_for(InputOrigin::Imessage),
                    route_for(InputOrigin::Discord)
                );
                assert!(!matches!(
                    route_for(InputOrigin::Imessage),
                    Some(Route::Held(_))
                ));
            }
        }
    }
}

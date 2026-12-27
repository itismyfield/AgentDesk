#![cfg(unix)]
use super::origin::{Execution, InputOrigin};
use super::refusal::{Cause, NoKey};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TargetKey {
    host: String,
    root: String,
    pane: String,
}

impl TargetKey {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Absent,
    Idle,
    Busy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    ClaudeBusy,
    CodexHostedBusy,
    Cold,
    HostedIdle,
    Held(Cause),
}

pub fn route(
    execution: Execution,
    origin: InputOrigin,
    provider: &str,
    phase: Phase,
) -> Option<Route> {
    if !execution.owner_takes(origin) {
        return None;
    }
    if execution == Execution::RemoteTui {
        return Some(Route::Held(Cause::RemotePlacement));
    }
    Some(match (provider, phase) {
        ("claude" | "codex", Phase::Absent) => Route::Cold,
        ("claude", Phase::Busy) => Route::ClaudeBusy,
        ("codex", Phase::Busy) => Route::CodexHostedBusy,
        ("claude" | "codex", Phase::Idle) => Route::HostedIdle,
        _ => Route::Held(Cause::ProviderUnsupported),
    })
}

pub fn held(cause: Cause) -> NoKey {
    NoKey::new(
        cause,
        match cause {
            Cause::RemotePlacement => "remote_placement",
            Cause::ProviderUnsupported => "provider_unsupported",
            _ => "owner_route_held",
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_and_decision_inputs_use_the_same_busy_route_as_a_discord_input() {
        for origin in [
            InputOrigin::HttpStart,
            InputOrigin::Routine,
            InputOrigin::Decision,
        ] {
            for (provider, busy) in [
                ("claude", Route::ClaudeBusy),
                ("codex", Route::CodexHostedBusy),
            ] {
                assert_eq!(
                    route(Execution::LocalTui, origin, provider, Phase::Busy),
                    Some(busy)
                );
            }
        }
    }

    #[test]
    fn imessage_joins_busy_panes_as_discord_does() {
        for provider in ["claude", "codex"] {
            let route_for = |origin| route(Execution::LocalTui, origin, provider, Phase::Busy);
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

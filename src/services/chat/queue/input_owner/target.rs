use super::drive::Front;
use super::origin::{Execution, InputOrigin};
use super::refusal::{Cause, NoKey};
use crate::services::turn_orchestrator::ChannelMailboxHandle;

#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TargetKey {
    host: String,
    root: String,
    pane: String,
}

#[cfg(unix)]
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

pub async fn front_context(
    mailbox: &ChannelMailboxHandle,
    (ticket, original): &Front,
) -> Result<Option<serde_json::Value>, String> {
    match ticket {
        Some(ticket) => {
            mailbox
                .v2_admission_context(original.clone(), ticket.clone())
                .await
        }
        None => Ok(None),
    }
}

pub async fn exclusive(
    pool: Option<&sqlx::PgPool>,
    channel: u64,
    active: Option<u64>,
    context: Option<&serde_json::Value>,
) -> bool {
    use crate::services::chat::decision_drain::message_of;
    use adk_runtime::services::remote_agent_mailbox::work;
    let metadata = context.and_then(|ctx| ctx.get("metadata"));
    if crate::domain::agent_handoff::InterruptPolicy::waits_for_turn(metadata) {
        return true;
    }
    if active.is_some_and(crate::domain::human_input::is_discord_key) {
        return false;
    }
    let Some(pool) = pool else {
        return crate::config::snapshot().is_some_and(|cfg| !cfg.remote_agents.inbound.is_empty());
    };
    if let Some(message) = active
        && crate::services::imsg_reply::channel_role().is_some()
        && crate::db::imsg_reply::channel::active(pool, channel, message)
            .await
            .unwrap_or(true)
    {
        return true;
    }
    match work::pending(pool).await {
        Ok(Some((_, _, target, _, Some(origin), state))) if target == channel.to_string() => active
            .map_or_else(
                || matches!(state.as_deref(), Some("may_have_sent" | "delivered")),
                |id| id == message_of(channel, &origin),
            ),
        Err(_) => true,
        _ => false,
    }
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

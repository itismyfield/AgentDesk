use super::herdr_turn_evidence::PersistedHerdrTurnStart;
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedOwner, HostedState};
use crate::services::provider::cancel_token_claude_interrupt::HerdrTurnStart;
use crate::services::session_host::{HostKind, HostedRuntimeLocator};
use serde_json::json;

pub(super) const LOGICAL: &str = "AgentDesk-herdr-evidence-unlisted";
pub(super) const EXEC: &str = "exec-a";

/// A Herdr row's saved start, the channel's current hosted record and its own terminal on disk.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HerdrCase {
    start: bool,
    hosted: (&'static str, HostedState),
    terminal: bool,
}

/// What a watcher path must hold: no start, another current execution, a Pending or Retired one,
/// no own terminal yet. `OWN` is the end it settles.
pub const HELD: [HerdrCase; 5] = [
    case(false, EXEC, HostedState::Bound, true),
    case(true, "exec-b", HostedState::Bound, true),
    case(true, EXEC, HostedState::Pending, true),
    case(true, EXEC, HostedState::Retired, true),
    case(true, EXEC, HostedState::Bound, false),
];

pub const OWN: HerdrCase = case(true, EXEC, HostedState::Bound, true);

const fn case(start: bool, nonce: &'static str, state: HostedState, terminal: bool) -> HerdrCase {
    let hosted = (nonce, state);
    HerdrCase {
        start,
        hosted,
        terminal,
    }
}

/// Makes `row` a Claude Herdr turn of `EXEC` read from `path`, with the channel's hosted record.
pub async fn mark_herdr(
    pool: &sqlx::PgPool,
    token_hash: &str,
    row: &mut InflightTurnState,
    path: &Path,
    case: HerdrCase,
) {
    let at = chrono::Utc::now();
    let turn = claude_turn(at + chrono::Duration::seconds(1));
    let prompt = turn.lines().next().unwrap().to_owned() + "\n";
    std::fs::write(path, if case.terminal { turn } else { prompt }).unwrap();
    row.host_locator = Some(herdr_locator());
    row.hosted_execution_nonce = Some(EXEC.into());
    row.herdr_turn_start = case.start.then(|| PersistedHerdrTurnStart {
        turn_nonce: row.turn_nonce.clone().unwrap(),
        start: HerdrTurnStart::at_end_of(EXEC, path, Some(at)),
    });
    hosted(pool, token_hash, row, case.hosted).await;
}

/// The channel's current hosted record for `row`'s provider.
pub(super) async fn hosted(
    pool: &sqlx::PgPool,
    token_hash: &str,
    row: &InflightTurnState,
    (nonce, state): (&str, HostedState),
) {
    use crate::db::dispatched_sessions::hosted_execution::test_support::{record, wire};
    let (provider, channel) = (row.provider.as_str(), row.channel_id.to_string());
    let owner = owner(provider, &channel, token_hash);
    let mut record = record(&owner, nonce, state);
    if let Some(expected) = record.expected.as_mut() {
        expected.binding_provider = provider.into();
    }
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, identity_kind,
                               discord_token_hash, channel_id, hosted_execution)
         VALUES ($1, $2, 'idle', 'discord_channel', $3, $4, $5)",
    )
    .bind(format!("{provider}/herdr-evidence-{channel}"))
    .bind(provider)
    .bind(token_hash)
    .bind(&channel)
    .bind(wire(&record))
    .execute(pool)
    .await
    .unwrap();
}

pub(super) fn herdr_locator() -> host_locator::PersistedHostLocator {
    host_locator::PersistedHostLocator::Known(HostedRuntimeLocator {
        execution_node: None,
        host_kind: HostKind::Herdr,
        host_session_id: "herdr".into(),
        pane: Some("p1".into()),
    })
}

pub(super) fn claude_turn(at: chrono::DateTime<chrono::Utc>) -> String {
    let at = at.to_rfc3339();
    [
        json!({"type": "user", "timestamp": at, "message": {"role": "user", "content": "q"}}),
        json!({"type": "assistant", "timestamp": at, "message": {"role": "assistant",
            "stop_reason": "end_turn", "content": [{"type": "text", "text": "답"}]}}),
        json!({"type": "system", "subtype": "turn_duration", "timestamp": at}),
    ]
    .map(|record| format!("{record}\n"))
    .concat()
}

pub(super) fn owner(provider: &str, channel: &str, token_hash: &str) -> HostedOwner {
    HostedOwner {
        provider: provider.into(),
        discord_token_hash: token_hash.into(),
        channel_id: channel.into(),
        logical_key: LOGICAL.into(),
        owner_node: "test-node".into(),
        runtime_root: "/adk/runtime".into(),
    }
}

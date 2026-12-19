//! The host a channel's command, cleanup or input acts on now: a channel's own boot entry as before,
//! a thread under a Herdr parent by its own row and tmux session read now, never by a cache.

use sqlx::PgPool;

use super::thread_launch::{ThreadLaunch, ThreadLaunchFacts, ThreadLaunchQuery};
use crate::config::session_hosts::ChannelEndpoint;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, resolve_session_row_pg,
};
#[cfg(any(test, feature = "test-support"))]
use crate::services::session_host::SessionPresence;
use crate::services::session_host::{
    HostPresence, HostSessionRef, InteractiveSessionHost, TmuxHost,
};
use crate::services::{provider::ProviderKind, turn_host};

/// Why no host is decided; every consumer leaves both hosts untouched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldReason {
    RelationUnresolved,
    ProviderUnknown,
    Execution(String),
}

impl std::fmt::Display for HoldReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RelationUnresolved => f.write_str("스레드 부모 미확인"),
            Self::ProviderUnknown => f.write_str("provider 미확인"),
            Self::Execution(detail) => write!(f, "현재 실행 미확인: {detail}"),
        }
    }
}

/// The host a channel's operation targets. It grants no execution; consumers match all three.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostDecision {
    Tmux,
    Herdr {
        endpoint_key: String,
        execution_node: String,
    },
    Hold(HoldReason),
}

impl HostDecision {
    fn herdr(endpoint: ChannelEndpoint) -> Self {
        Self::Herdr {
            endpoint_key: endpoint.key,
            execution_node: endpoint.execution_node,
        }
    }

    /// For a consumer that leaves the tmux session as it is unless the decision is tmux.
    pub fn tmux_refusal(&self) -> Option<String> {
        match self {
            Self::Tmux => None,
            Self::Herdr { endpoint_key, .. } => Some(format!(
                "Herdr 설정 채널(endpoint `{endpoint_key}`)이라 tmux 세션을 바꾸지 않아요"
            )),
            Self::Hold(reason) => Some(format!(
                "실행 호스트를 확인하지 못해 tmux 세션을 바꾸지 않아요({reason})"
            )),
        }
    }

    pub fn is_herdr(&self) -> bool {
        matches!(self, Self::Herdr { .. })
    }
}

/// The decision for `channel`. Only a thread under a Herdr parent reads its row and tmux session.
pub async fn host_decision(
    pool: Option<&PgPool>,
    token_hash: Option<&str>,
    provider: Option<&ProviderKind>,
    channel: u64,
) -> HostDecision {
    decide(
        pool,
        Source::Token(token_hash),
        provider,
        channel,
        ThreadLaunchQuery::Command,
    )
    .await
}

/// The decision for a caller holding `channel`'s session key: its row is read by that key, a
/// legacy `host:tmux` key included, and a missing provider is read from the key.
pub async fn host_decision_for_key(
    pool: Option<&PgPool>,
    session_key: &str,
    provider: Option<&ProviderKind>,
    channel: u64,
) -> HostDecision {
    let derived = provider.cloned().or_else(|| provider_of_key(session_key));
    decide(
        pool,
        Source::Key(session_key),
        derived.as_ref(),
        channel,
        ThreadLaunchQuery::Command,
    )
    .await
}

/// The decision for a slot thread from every row it has (`channel_id` or `thread_channel_id`).
/// No row at all, read without error, is no execution; any row decides by its own key.
pub async fn host_decision_for_rows(pool: &PgPool, channel: u64) -> HostDecision {
    let facts = ThreadLaunchFacts::new(channel, ThreadLaunchQuery::Command);
    if let Some(decided) = facts.preflight(None) {
        return decided.into();
    }
    let rows: Result<Vec<(Option<String>, Option<String>)>, _> = sqlx::query_as(
        "SELECT provider, session_key FROM sessions
         WHERE channel_id = $1 OR thread_channel_id = $1",
    )
    .bind(channel.to_string())
    .fetch_all(pool)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return HostDecision::Hold(HoldReason::Execution(format!("rows: {error}"))),
    };
    let mut decided = HostDecision::Tmux;
    for (provider, key) in rows {
        let Some(key) = key.filter(|key| !key.trim().is_empty()) else {
            return HostDecision::Hold(HoldReason::Execution("row without session key".into()));
        };
        let provider = provider.as_deref().and_then(ProviderKind::from_str);
        match host_decision_for_key(Some(pool), &key, provider.as_ref(), channel).await {
            hold @ HostDecision::Hold(_) => return hold,
            herdr @ HostDecision::Herdr { .. } => decided = herdr,
            HostDecision::Tmux => {}
        }
    }
    decided
}

/// The provider a session key names, else the one its tmux name carries.
fn provider_of_key(session_key: &str) -> Option<ProviderKind> {
    let identity = crate::domain::session_identity::SessionIdentity::parse(session_key)?;
    if let Some(provider) = identity
        .provider_from_key
        .as_deref()
        .and_then(ProviderKind::from_str)
    {
        return Some(provider);
    }
    let parsed = crate::services::provider::parse_provider_and_channel_from_tmux_name;
    parsed(&identity.tmux_name).map(|(provider, _)| provider)
}

/// Whether an input of `channel` runs on Herdr now: the same decision, without the tmux probe
/// that tells tmux from no execution, since neither runs on Herdr.
pub async fn input_runs_herdr(
    pool: Option<&PgPool>,
    token_hash: &str,
    provider: &ProviderKind,
    channel: u64,
) -> bool {
    let source = Source::Token(Some(token_hash));
    decide(
        pool,
        source,
        Some(provider),
        channel,
        ThreadLaunchQuery::Input,
    )
    .await
    .is_herdr()
}

/// How a thread's row is found: by its canonical identity under a token, or by a key in hand.
#[derive(Clone, Copy)]
enum Source<'a> {
    Token(Option<&'a str>),
    Key(&'a str),
}

impl From<ThreadLaunch> for HostDecision {
    fn from(launch: ThreadLaunch) -> Self {
        match launch {
            ThreadLaunch::Herdr { endpoint, .. } => Self::herdr(endpoint),
            ThreadLaunch::Tmux => Self::Tmux,
            ThreadLaunch::Hold(reason) => Self::Hold(reason),
        }
    }
}

pub async fn admits_thread_bootstrap(
    pool: Option<&PgPool>,
    token_hash: &str,
    provider: &ProviderKind,
    channel: u64,
) -> bool {
    decide(
        pool,
        Source::Token(Some(token_hash)),
        Some(provider),
        channel,
        ThreadLaunchQuery::Bootstrap,
    )
    .await
        == HostDecision::Tmux
}

async fn decide(
    pool: Option<&PgPool>,
    source: Source<'_>,
    provider: Option<&ProviderKind>,
    channel: u64,
    query: ThreadLaunchQuery,
) -> HostDecision {
    let facts = ThreadLaunchFacts::new(channel, query);
    if let Some(decided) = facts.preflight(provider) {
        return decided.into();
    }
    let Some(provider) = provider else {
        return HostDecision::Hold(HoldReason::ProviderUnknown);
    };
    match observe_thread(pool, source, provider, channel).await {
        Ok((None, Ok(None))) if query == ThreadLaunchQuery::Bootstrap => HostDecision::Tmux,
        Ok((key, row)) => facts
            .with_observation(key.as_deref(), &row)
            .judge(provider)
            .into(),
        Err(detail) => HostDecision::Hold(HoldReason::Execution(detail)),
    }
}

/// The key of `channel`'s canonical row under `token_hash`, if it has one.
async fn canonical_key(
    pool: &PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    channel: u64,
) -> Result<Option<String>, String> {
    let channel_text = channel.to_string();
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: token_hash,
        channel_id: &channel_text,
    };
    resolve_session_row_pg(pool, None, Some(provider.as_str()), Some(identity))
        .await
        .map(|row| row.map(|(_, key)| key))
        .map_err(|error| format!("session row: {error:?}"))
}

async fn observe_thread(
    pool: Option<&PgPool>,
    source: Source<'_>,
    provider: &ProviderKind,
    channel: u64,
) -> Result<(Option<String>, turn_host::RowRead), String> {
    let pool = pool.ok_or("no database")?;
    let key = match source {
        Source::Key(key) => Some(key.to_owned()),
        Source::Token(None) => return Err("no token".into()),
        Source::Token(Some(token_hash)) => {
            canonical_key(pool, token_hash, provider, channel).await?
        }
    };
    let row = match key.as_deref() {
        Some(key) => turn_host::read_row(Some(pool), Some(key)).await,
        None => Ok(None),
    };
    Ok((key, row))
}

#[cfg(any(test, feature = "test-support"))]
static FORCED_PRESENCE: std::sync::Mutex<
    std::collections::BTreeMap<String, (SessionPresence, usize)>,
> = std::sync::Mutex::new(std::collections::BTreeMap::new());

pub(super) fn tmux_presence(name: &str) -> HostPresence {
    #[cfg(any(test, feature = "test-support"))]
    if let Some((forced, probes)) = FORCED_PRESENCE.lock().unwrap().get_mut(name) {
        *probes += 1;
        return (*forced).into();
    }
    TmuxHost.presence(HostSessionRef::tmux(name))
}

/// Answers the tmux probe of `name` with `presence` for this test.
#[cfg(any(test, feature = "test-support"))]
pub fn force_presence_for_test(name: &str, presence: SessionPresence) {
    FORCED_PRESENCE
        .lock()
        .unwrap()
        .insert(name.to_owned(), (presence, 0));
}

/// How many forced probes of `name` ran.
#[cfg(any(test, feature = "test-support"))]
pub fn forced_probes(name: &str) -> usize {
    FORCED_PRESENCE
        .lock()
        .unwrap()
        .get(name)
        .map_or(0, |entry| entry.1)
}

#[cfg(test)]
#[path = "host_decision_tests.rs"]
mod tests;

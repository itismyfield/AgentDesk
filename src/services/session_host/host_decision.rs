use sqlx::PgPool;

use super::thread_launch::{HerdrLaunchKind, ThreadLaunch, ThreadLaunchFacts};
use crate::config::session_hosts::ChannelEndpoint;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, resolve_session_row_pg,
};
use crate::domain::host_observation::HostKind;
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
    Unconfigured,
    Hosted {
        endpoint_key: String,
        execution_node: String,
    },
    Hold(HoldReason),
}

impl HostDecision {
    fn hosted(endpoint: ChannelEndpoint) -> Self {
        Self::Hosted {
            endpoint_key: endpoint.key,
            execution_node: endpoint.execution_node,
        }
    }

    pub fn endpoint(self) -> Option<String> {
        match self {
            Self::Hosted { endpoint_key, .. } => Some(endpoint_key),
            Self::Unconfigured | Self::Hold(_) => None,
        }
    }
}

pub async fn host_decision(
    pool: Option<&PgPool>,
    token_hash: Option<&str>,
    provider: Option<&ProviderKind>,
    channel: u64,
) -> HostDecision {
    decide(pool, Source::Token(token_hash), provider, channel)
        .await
        .into()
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
    decide(pool, Source::Key(session_key), derived.as_ref(), channel)
        .await
        .into()
}

/// The decision for a slot thread from every row it has (`channel_id` or `thread_channel_id`).
pub async fn host_decision_for_rows(pool: &PgPool, channel: u64) -> HostDecision {
    let facts = ThreadLaunchFacts::new(channel);
    let mut decided = match facts.judge_policy(None) {
        Ok(launch) => return launch.into(),
        Err(endpoint) => HostDecision::hosted(endpoint.clone()),
    };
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
    for (provider, key) in rows {
        let Some(key) = key.filter(|key| !key.trim().is_empty()) else {
            return HostDecision::Hold(HoldReason::Execution("row without session key".into()));
        };
        let provider = provider.as_deref().and_then(ProviderKind::from_str);
        match host_decision_for_key(Some(pool), &key, provider.as_ref(), channel).await {
            hold @ HostDecision::Hold(_) => return hold,
            hosted @ HostDecision::Hosted { .. } => decided = hosted,
            HostDecision::Unconfigured => {}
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

/// How a thread's row is found: by its canonical identity under a token, or by a key in hand.
#[derive(Clone, Copy)]
enum Source<'a> {
    Token(Option<&'a str>),
    Key(&'a str),
}

impl From<ThreadLaunch> for HostDecision {
    fn from(launch: ThreadLaunch) -> Self {
        match launch {
            ThreadLaunch::Hosted { endpoint, .. } => Self::hosted(endpoint),
            ThreadLaunch::Unconfigured => Self::Unconfigured,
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
    matches!(
        decide(
            pool,
            Source::Token(Some(token_hash)),
            Some(provider),
            channel,
        )
        .await,
        ThreadLaunch::Hosted {
            kind: HerdrLaunchKind::ChildFresh,
            ..
        }
    )
}

async fn decide(
    pool: Option<&PgPool>,
    source: Source<'_>,
    provider: Option<&ProviderKind>,
    channel: u64,
) -> ThreadLaunch {
    let facts = ThreadLaunchFacts::new(channel);
    if let Some(decided) = facts.preflight(provider) {
        return decided;
    }
    let Some(provider) = provider else {
        return ThreadLaunch::Hold(HoldReason::ProviderUnknown);
    };
    let (key, row) = observe_thread(pool, source, provider, channel)
        .await
        .unwrap_or_else(|detail| (None, Err(detail)));
    facts.with_observation(key.as_deref(), &row).judge(provider)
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

pub fn takes_turns(host: HostKind, provider: &ProviderKind) -> bool {
    match host {
        HostKind::Process => false,
        HostKind::Herdr => turn_host::herdr_turn_switched_on_for(provider),
        HostKind::HerdrCore | HostKind::Rex => true,
    }
}

pub fn finds_its_launches(host: HostKind) -> bool {
    matches!(host, HostKind::HerdrCore | HostKind::Rex)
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

#[cfg(test)]
#[path = "host_decision_tests.rs"]
mod tests;

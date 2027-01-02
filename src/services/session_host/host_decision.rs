use sqlx::PgPool;

use super::thread_launch::{HostedLaunchKind, ThreadLaunch, ThreadLaunchFacts};
use crate::config::session_hosts::ChannelEndpoint;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, resolve_session_row_pg,
};
use crate::domain::provider::ProviderKind;
use crate::services::turn_host;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldReason {
    RelationUnresolved,
    ProviderUnknown,
    Execution(String),
}

impl std::fmt::Display for HoldReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RelationUnresolved => f.write_str("스레드의 부모 채널을 확인하지 못했어요."),
            Self::ProviderUnknown => f.write_str("AI를 확인하지 못했어요."),
            Self::Execution(detail) => f.write_str(match detail.as_str() {
                "no database" => {
                    "채널의 현재 실행을 확인하지 못했어요. 데이터베이스 연결이 없어요."
                }
                "no token" => "채널의 현재 실행을 확인하지 못했어요. 봇 인증 정보가 없어요.",
                _ => "현재 세션의 실행 기록을 확인하지 못했어요.",
            }),
        }
    }
}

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
    pub fn from_observation(
        channel: u64,
        provider: &ProviderKind,
        key: Option<&str>,
        row: &Result<
            Option<crate::db::dispatched_sessions::hosted_execution::HostedObservation>,
            String,
        >,
    ) -> Self {
        let facts = ThreadLaunchFacts::new(channel, Some(provider));
        facts
            .preflight(Some(provider))
            .unwrap_or_else(|| facts.with_observation(provider, key, row).judge(provider))
            .into()
    }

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

fn provider_of_key(session_key: &str) -> Option<ProviderKind> {
    let identity = crate::domain::session_identity::SessionIdentity::parse(session_key)?;
    if let Some(provider) = identity
        .provider_from_key
        .as_deref()
        .and_then(ProviderKind::from_str)
    {
        return Some(provider);
    }
    let parsed = crate::domain::session_identity::naming::parse_provider_and_channel_from_tmux_name;
    parsed(&identity.tmux_name).map(|(provider, _)| provider)
}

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
    use crate::db::dispatched_sessions::hosted_execution::external::bound_cwd;
    let Some(pool) = pool else { return false };
    let source = Source::Token(Some(token_hash));
    matches!(
        decide(Some(pool), source, Some(provider), channel).await,
        ThreadLaunch::Hosted {
            kind: HostedLaunchKind::ChildFresh,
            ..
        }
    ) && matches!(
        bound_cwd(pool, channel, provider.as_str(), token_hash).await,
        Ok(None)
    )
}

async fn decide(
    pool: Option<&PgPool>,
    source: Source<'_>,
    provider: Option<&ProviderKind>,
    channel: u64,
) -> ThreadLaunch {
    let facts = ThreadLaunchFacts::new(channel, provider);
    if let Some(decided) = facts.preflight(provider) {
        return decided;
    }
    let Some(provider) = provider else {
        return ThreadLaunch::Hold(HoldReason::ProviderUnknown);
    };
    let (key, row) = observe_thread(pool, source, provider, channel)
        .await
        .unwrap_or_else(|detail| (None, Err(detail)));
    facts
        .with_observation(provider, key.as_deref(), &row)
        .judge(provider)
}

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

#[cfg(test)]
#[path = "host_decision_tests.rs"]
mod tests;

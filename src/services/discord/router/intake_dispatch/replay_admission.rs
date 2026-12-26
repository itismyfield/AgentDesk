use crate::db::replay_disposition::receipt::{self, Disposition};
use crate::db::replay_disposition::write::CanonicalInput;
use sqlx::PgPool;

pub(crate) fn discord_input(
    provider: &str,
    channel: u64,
    user_msg_id: u64,
    sources: impl IntoIterator<Item = u64>,
    original_text: &str,
) -> CanonicalInput {
    let mut sources: Vec<String> = std::iter::once(user_msg_id)
        .chain(sources)
        .map(|id| id.to_string())
        .collect();
    sources.sort_unstable();
    sources.dedup();
    CanonicalInput {
        request_key: format!(
            "discord:{}:{channel}:{user_msg_id}",
            provider.to_lowercase()
        ),
        provider: provider.to_string(),
        channel: channel.to_string(),
        sources,
        original_text: original_text.to_string(),
        owner_id: String::new(),
        agent_id: String::new(),
        attachments: serde_json::json!([]),
        reply_context: None,
        provenance: "new_input",
    }
}

#[derive(Debug)]
pub(crate) enum StartStop {
    Consumed,
    Deferred(String),
}

pub(crate) async fn legacy_start(pool: &PgPool, input: &CanonicalInput) -> Result<(), StartStop> {
    match preflight_source(pool, input).await {
        ReplayPreflight::LegacyUnprotected => Ok(()),
        ReplayPreflight::ConsumeProtected => Err(StartStop::Consumed),
        other => Err(StartStop::Deferred(format!(
            "{other:?}; retry this request"
        ))),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReplayDefer {
    IdentityUnknown,
    LookupFailed,
    Transient(super::TransientIntake),
    UnknownDisposition,
    MixedSources,
    UnstartedReceipt,
}

#[derive(Debug)]
pub(crate) enum ReplayPreflight {
    LegacyUnprotected,
    ConsumeProtected,
    Defer(ReplayDefer),
}

pub(crate) async fn preflight_source(pool: &PgPool, input: &CanonicalInput) -> ReplayPreflight {
    let named = [&input.request_key, &input.provider, &input.channel];
    if named
        .into_iter()
        .chain(&input.sources)
        .any(|value| value.trim().is_empty())
        || input.sources.is_empty()
    {
        return ReplayPreflight::Defer(ReplayDefer::IdentityUnknown);
    }
    let key = Some(input.request_key.as_str());
    let receipts = match receipt::receipts_for_request(
        pool,
        &input.provider,
        &input.channel,
        &input.sources,
        key,
    )
    .await
    {
        Ok(receipts) => receipts,
        Err(error) => {
            return ReplayPreflight::Defer(if crate::db::retryable_pg_read(&error) {
                ReplayDefer::Transient(super::TransientIntake::Postgres("replay receipt lookup"))
            } else {
                ReplayDefer::LookupFailed
            });
        }
    };
    if receipts
        .iter()
        .any(|r| matches!(r.disposition, Disposition::Unknown(_)))
    {
        return ReplayPreflight::Defer(ReplayDefer::UnknownDisposition);
    }
    let registered = receipts
        .iter()
        .filter(|r| r.disposition == Disposition::RegisteredNotStarted)
        .count();
    let blocking: Vec<_> = receipts
        .into_iter()
        .filter(|r| {
            r.disposition.blocks_rerun()
                || (r.request_key.as_deref() == Some(input.request_key.as_str())
                    && r.disposition == Disposition::ClassifiedNormal)
        })
        .collect();
    if !blocking.is_empty() {
        let covered = input
            .sources
            .iter()
            .all(|s| blocking.iter().any(|r| r.sources.contains(s)));
        return match covered {
            true => ReplayPreflight::ConsumeProtected,
            false => ReplayPreflight::Defer(ReplayDefer::MixedSources),
        };
    }
    match registered {
        0 => ReplayPreflight::LegacyUnprotected,
        1 => ReplayPreflight::Defer(ReplayDefer::UnstartedReceipt),
        _ => ReplayPreflight::Defer(ReplayDefer::MixedSources),
    }
}

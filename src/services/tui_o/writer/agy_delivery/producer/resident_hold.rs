use super::*;

pub fn is_resident_hold(reason: &str) -> bool {
    matches!(
        reason,
        "relay_ended"
            | "socket_unavailable"
            | "pending_rpc"
            | "activity_not_quiet"
            | "session_mismatch"
            | "setup_incomplete"
            | "agy recorded turn awaits custody recovery"
    )
}

pub async fn resident_setup_released(
    pool: &PgPool,
    discord_token_hash: &str,
    channel_id: &str,
) -> Result<(), String> {
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash,
        channel_id,
    };
    let provider = ProviderKind::Antigravity.as_str();
    let key = HostedLookupKey::Canonical { provider, identity };
    let HostedLookup::Found(row) = load_hosted_execution_pg(pool, key).await else {
        return Ok(());
    };
    let HostedRecord::Known(record) = &row.record else {
        return Ok(());
    };
    let Some(spec) = resident_spec(record).filter(|_| record.state == HostedState::Bound) else {
        return Ok(());
    };
    let selector = row
        .provider_session_ids(pool)
        .await?
        .and_then(|ids| ids.raw_provider_session_id);
    spec.setup_released(&record.owner.runtime_root, selector.as_deref())
        .await
        .map_err(problem)
}

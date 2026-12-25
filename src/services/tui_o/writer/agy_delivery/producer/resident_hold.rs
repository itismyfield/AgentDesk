use super::*;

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
        return Err("agy session row is not readable yet".into());
    };
    let record = match &row.record {
        HostedRecord::Known(record) if record.state == HostedState::Bound => record,
        HostedRecord::Known(record) if record.state == HostedState::Retired => return Ok(()),
        HostedRecord::Legacy => return Ok(()),
        _ => return Err("agy execution is not bound yet".into()),
    };
    let spec = resident_spec(record).ok_or("agy bound relay is unreadable")?;
    let selector = row
        .provider_session_ids(pool)
        .await?
        .and_then(|ids| ids.raw_provider_session_id);
    match spec
        .setup_released(&record.owner.runtime_root, selector.as_deref())
        .await
    {
        Ok(()) | Err(ProduceFailure::TimerWoken) => Ok(()),
        Err(error) => Err(problem(error)),
    }
}

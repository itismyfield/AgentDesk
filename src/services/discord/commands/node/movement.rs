use super::*;
use crate::services::cluster::intake_router_hook::owner_record::*;
use crate::services::session_forwarding::{
    self as forward, ForwardCallerContext, ForwardResolution,
};
use crate::services::tui_o::cutover;
use crate::services::turn_orchestrator::native_settlement::ClearHostTarget;
use anyhow::{Result, ensure};

pub(crate) fn family(parent: u64) -> Result<Vec<u64>> {
    use crate::services::session_host::surface_policy::{Relation, relation};
    ensure!(relation(parent) == Relation::NotChild);
    let mut channels = vec![parent];
    if let Some(boot) = cutover::boot_snapshot() {
        for id in boot.output_channels() {
            match relation(id) {
                Relation::Child { parent: p } if p == parent => channels.push(id),
                Relation::Unresolved => anyhow::bail!("unresolved thread"),
                _ => {}
            }
        }
    }
    Ok(channels)
}

async fn clear(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    old: &str,
    channels: &[u64],
    actor: serenity::UserId,
) -> Result<Vec<Option<ClearHostTarget>>, bool> {
    let state = ForwardCallerContext::from_live_globals(shared.pg_pool.clone());
    let pool = shared.pg_pool.as_ref().ok_or(false)?;
    match forward::resolve_forward_target(&state, Some(old), pool).await {
        ForwardResolution::Local if state.cluster_instance_id.as_deref() == Some(old) => {
            super::super::control::native::settlement::clear_idle(
                http,
                shared,
                channels,
                &actor.to_string(),
            )
            .await
        }
        ForwardResolution::Forward(target) => {
            let path = format!("/api/channels/{}/clear", channels[0]);
            let request = forward::trusted_request(&state, &target, reqwest::Method::POST, &path)
                .map_err(|_| false)?;
            request.json(&serde_json::json!({"reason":"/node","provider":shared.provider.as_str(),"idle_family":channels}))
                .send().await.map_err(|_|false)?.error_for_status().map_err(|_|false)?.json().await.map_err(|_|false)?
        }
        _ => Err(false),
    }
}

pub(super) async fn apply(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    pick: &NodePickerPending,
    next: Option<&str>,
    cleared: &mut bool,
) -> Result<WriteOutcome> {
    let parent = pick.target_channel_id.get();
    let _gate = super::super::super::router::admission_gate(parent).try_write_owned()?;
    let channels = family(parent)?;
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("PG unavailable"))?;
    let provider = &pick.provider;
    ensure!(provider == shared.provider.as_str() && shared.provider != ProviderKind::Antigravity);
    let mut tx = pool.begin().await?;
    let mut rows = Vec::new();
    for &channel in &channels {
        let id = OwnerIdentity::new(provider, &channel.to_string());
        custody::lock(&mut tx, &id).await?;
        let owner = read_latest_owner_in_tx(&mut tx, &id).await?;
        ensure!(owner.as_ref().is_none_or(|o| o.status == "active"));
        let open = crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
        let busy: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS(SELECT 1 FROM intake_outbox WHERE provider=$1 AND channel_id=$2
               AND (routing_state='held' OR NOT replay_only AND status IN ({open})))"
        ))
        .bind(provider)
        .bind(id.raw_channel_id())
        .fetch_one(&mut *tx)
        .await?;
        ensure!(!busy);
        rows.push((id, owner));
    }
    let (id, owner) = &rows[0];
    let home = homes::read(&mut *tx, id).await?;
    if home.as_ref().map_or(0, |h| h.revision) != pick.revision {
        return Ok(WriteOutcome::Conflict(home));
    }
    let default = cutover::with_boot_channels(|boot| boot?.configured_home(parent))
        .map(|(_, h, _)| h)
        .or_else(crate::config::session_hosts::local_node)
        .ok_or_else(|| anyhow::anyhow!("home unknown"))?;
    let target = next.unwrap_or(&default);
    let old = owner
        .as_ref()
        .map(|o| o.owner_instance_id.as_str())
        .or_else(|| home.as_ref()?.home_instance_id.as_deref())
        .unwrap_or(&default);
    ensure!(
        rows.iter()
            .all(|(_, owner)| owner.as_ref().is_none_or(|o| o.owner_instance_id == old))
    );
    for (id, _) in &rows {
        let unsafe_session:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE provider=$1 AND channel_id=$2
             AND (status IS NULL OR status NOT IN ('idle','aborted','disconnected') OR active_dispatch_id IS NOT NULL
               OR replay_session_held(current_replay_receipt_id, active_dispatch_id)
               OR hosted_execution->'ownership' IS NOT NULL OR hosted_execution->'owner'->>'owner_node' <> $3
               OR status='idle' AND instance_id <> $3))")
            .bind(provider).bind(id.raw_channel_id()).bind(old).fetch_one(&mut *tx).await?;
        ensure!(!unsafe_session);
    }
    let proofs = clear(http, shared, old, &channels, pick.owner)
        .await
        .map_err(|partial| {
            *cleared = partial;
            anyhow::anyhow!("idle clear refused")
        })?;
    *cleared = true;
    ensure!(proofs.len() == rows.len() && family(parent)? == channels);
    for ((id, owner), proof) in rows.iter().zip(proofs) {
        if let Some(mut host) = proof {
            let record = &mut host.execution;
            ensure!(
                record.owner.owner_node == old
                    && record.owner.provider == *provider
                    && record.owner.channel_id == id.raw_channel_id()
                    && record.owner.discord_token_hash == shared.token_hash
            );
            record.state = crate::db::dispatched_sessions::hosted_execution::HostedState::Retired;
            let changed=sqlx::query("UPDATE sessions SET hosted_execution=NULL,status='disconnected',instance_id=NULL
                WHERE id=$1 AND session_key=$2 AND hosted_execution=$3 AND active_dispatch_id IS NULL
                AND NOT replay_session_held(current_replay_receipt_id,active_dispatch_id)")
                .bind(host.row).bind(host.locator).bind(serde_json::to_value(record)?).execute(&mut *tx).await?;
            ensure!(changed.rows_affected() == 1);
        }
        let attached:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE provider=$1 AND channel_id=$2
           AND (hosted_execution IS NOT NULL OR active_dispatch_id IS NOT NULL OR raw_provider_session_id IS NOT NULL OR claude_session_id IS NOT NULL))")
            .bind(provider).bind(id.raw_channel_id()).fetch_one(&mut *tx).await?;
        ensure!(!attached);
        if let Some(o) = owner {
            ensure!(matches!(
                transfer_owner_in_tx(&mut tx, id, old, o.generation, target).await?,
                TransferOutcome::Transferred { .. }
            ));
        } else {
            ensure!(matches!(
                acquire_owner_in_tx(&mut tx, id, target).await?,
                AcquireOutcome::AcquiredLocal { .. }
            ));
        }
    }
    let outcome = homes::write_on_tx(&mut tx, id, pick.revision, pick.operation, next).await?;
    ensure!(matches!(outcome, WriteOutcome::Applied(_)));
    tx.commit().await?;
    if let WriteOutcome::Applied(saved) = &outcome
        && let Some(boot) = cutover::boot_snapshot()
    {
        boot.observe_home(parent, saved.clone());
    }
    match homes::read(pool, id).await {
        Ok(read) if matches!(&outcome, WriteOutcome::Applied(saved) if read.as_ref()==Some(saved)) => {
            Ok(outcome)
        }
        other => Ok(WriteOutcome::Conflict(other.ok().flatten())),
    }
}

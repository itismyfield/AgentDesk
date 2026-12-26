use super::*;
use crate::db::dispatched_sessions::hosted_execution::http_force::detach_retired;
use crate::services::cluster::intake_router_hook::owner_record::*;
use crate::services::session_forwarding::{
    self as forward, ForwardCallerContext, ForwardResolution,
};
use crate::services::tui_o::cutover;
use adk_discord::services::discord::native_owners::IdleResult;
use adk_discord::services::discord::shared_state::IdleClear;
use anyhow::{Context as _, Result, ensure};

async fn family(db: impl sqlx::PgExecutor<'_>, provider: &str, parent: u64) -> Result<Vec<u64>> {
    use crate::services::session_host::surface_policy::{Relation, relation};
    ensure!(relation(parent) == Relation::NotChild);
    let mut children = std::collections::BTreeSet::new();
    let routed = sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT channel_id FROM intake_outbox WHERE provider=$1 AND channel_id<>$2
         AND routing_plan #>> '{home_proof,policy_channel}' = $2",
    )
    .bind(provider)
    .bind(parent.to_string())
    .fetch_all(db)
    .await?;
    for id in routed {
        children.insert(id.parse::<std::num::NonZeroU64>()?.get());
    }
    if let Some(boot) = cutover::boot_snapshot() {
        for id in boot.output_channels() {
            match relation(id) {
                Relation::Child { parent: p } if p == parent => {
                    children.insert(id);
                }
                Relation::Unresolved => anyhow::bail!("unresolved thread"),
                _ => {}
            }
        }
    }
    Ok(std::iter::once(parent).chain(children).collect())
}

const ATTACHED: &str = "SELECT EXISTS(SELECT 1 FROM sessions WHERE provider=$1 AND channel_id=$2
           AND (hosted_execution IS NOT NULL OR active_dispatch_id IS NOT NULL OR raw_provider_session_id IS NOT NULL OR claude_session_id IS NOT NULL))";

pub(crate) struct IdleTargets {
    rows: Vec<(u64, OwnerIdentity, Option<i64>)>,
    clear: Vec<u64>,
}

impl IdleTargets {
    pub(crate) async fn run(&self, runtime: IdleClear<'_>, actor: &str) -> IdleResult {
        let ended = runtime.run(&self.clear, actor).await?;
        if ended.len() != self.clear.len() {
            return Err(true);
        }
        let mut proofs: std::collections::HashMap<_, _> = self.clear.iter().zip(ended).collect();
        let ordered = self.rows.iter().map(|row| proofs.remove(&row.0).flatten());
        Ok(ordered.collect())
    }
}

async fn idle_targets(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    IdleClear(_, shared): IdleClear<'_>,
    channels: &[u64],
    old: &str,
) -> Result<IdleTargets> {
    let provider = shared.provider.as_str();
    let open = crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
    let persistence = shared.queue_persistence_context(&shared.provider);
    let (mut rows, mut clear) = (Vec::new(), Vec::new());
    for &channel in channels {
        let id = OwnerIdentity::new(provider, &channel.to_string());
        let owner = read_latest_owner_in_tx(tx, &id).await?;
        let moving = owner
            .as_ref()
            .is_none_or(|o| o.status == "active" && o.owner_instance_id == old);
        let (busy, attached): (bool, bool) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM intake_outbox WHERE provider=$1 AND channel_id=$2
               AND (routing_state='held' OR NOT replay_only AND status IN ({open})))
             OR EXISTS(SELECT 1 FROM sessions WHERE provider=$1 AND channel_id=$2
             AND (status IS NULL OR status NOT IN ('idle','aborted','disconnected') OR active_dispatch_id IS NOT NULL
               OR replay_session_held(current_replay_receipt_id, active_dispatch_id)
               OR hosted_execution->'ownership' IS NOT NULL
               OR $3 AND (hosted_execution->'owner'->>'owner_node' <> $4 OR status='idle' AND instance_id <> $4))), ({ATTACHED})"
        )))
        .bind(provider)
        .bind(id.raw_channel_id())
        .bind(moving)
        .bind(old)
        .fetch_one(&mut **tx)
        .await?;
        ensure!(!busy);
        let channel = serenity::ChannelId::new(channel);
        let mailbox = shared.mailbox(channel);
        mailbox
            .v2_ensure_channel(&persistence, channel)
            .await
            .map_err(anyhow::Error::msg)?;
        let current = mailbox
            .try_snapshot()
            .await
            .map_err(|_| anyhow::anyhow!("mailbox unavailable"))?;
        let transition = shared.session_transition_locks.lock(channel);
        ensure!(
            current.cancel_token.is_none()
                && current.pending_user_dispatch.is_none()
                && current.v2_queue == Some((0, false))
                && current.intervention_queue.is_empty()
                && transition.try_lock().is_ok()
        );
        if moving {
            if rows.is_empty() || attached {
                clear.push(channel.get());
            }
            rows.push((channel.get(), id, owner.map(|o| o.generation)));
        }
    }
    ensure!(rows.first().is_some_and(|row| row.0 == channels[0]));
    Ok(IdleTargets { rows, clear })
}

pub(crate) async fn verify_family(
    runtime: IdleClear<'_>,
    ids: &[u64],
    local: &str,
) -> Result<IdleTargets> {
    let shared = runtime.1;
    let parent = *ids.first().context("missing parent")?;
    let pool = shared.pg_pool.as_ref().context("PG unavailable")?;
    let sent: std::collections::HashSet<_> = ids.iter().copied().collect();
    ensure!(sent.len() == ids.len() && !sent.contains(&0));
    let mut all = ids.to_vec();
    let known = family(pool, shared.provider.as_str(), parent).await?;
    all.extend(known.into_iter().filter(|id| !sent.contains(id)));
    let mut tx = pool.begin().await?;
    let targets = idle_targets(&mut tx, runtime, &all, local).await?;
    ensure!(targets.rows.iter().map(|row| row.0).eq(ids.iter().copied()));
    Ok(targets)
}

async fn clear(
    runtime: IdleClear<'_>,
    old: &str,
    targets: &IdleTargets,
    actor: serenity::UserId,
) -> IdleResult {
    let shared = runtime.1;
    let state = ForwardCallerContext::from_live_globals(shared.pg_pool.clone());
    let pool = shared.pg_pool.as_ref().ok_or(false)?;
    match forward::resolve_forward_target(&state, Some(old), pool).await {
        ForwardResolution::Local if state.cluster_instance_id.as_deref() == Some(old) => {
            targets.run(runtime, &actor.to_string()).await
        }
        ForwardResolution::Forward(target) => {
            let channels: Vec<_> = targets.rows.iter().map(|row| row.0).collect();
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
    runtime: IdleClear<'_>,
    pick: &NodePickerPending,
    next: Option<&str>,
    cleared: &mut bool,
) -> Result<WriteOutcome> {
    let shared = runtime.1;
    let parent = pick.target_channel_id.get();
    let _gate = shared.dispatch.admission_gate(parent).try_write_owned()?;
    let pool = shared.pg_pool.as_ref().context("PG unavailable")?;
    let provider = &pick.provider;
    ensure!(provider == shared.provider.as_str() && shared.provider != ProviderKind::Antigravity);
    let mut tx = pool.begin().await?;
    let channels = family(&mut *tx, provider, parent).await?;
    for channel in &channels {
        custody::lock(&mut tx, &OwnerIdentity::new(provider, &channel.to_string())).await?;
    }
    let id = &OwnerIdentity::new(provider, &parent.to_string());
    let owner = read_latest_owner_in_tx(&mut tx, id).await?;
    let home = homes::read(&mut *tx, id).await?;
    if home.as_ref().map_or(0, |h| h.revision) != pick.revision {
        return Ok(WriteOutcome::Conflict(home));
    }
    let default = cutover::with_boot_channels(|boot| boot?.configured_home(parent))
        .map(|(_, h, _)| h)
        .or_else(crate::config::session_hosts::local_node)
        .context("home unknown")?;
    let target = next.unwrap_or(&default);
    let old = owner
        .as_ref()
        .map(|o| o.owner_instance_id.as_str())
        .or_else(|| home.as_ref()?.home_instance_id.as_deref())
        .unwrap_or(&default);
    let targets = idle_targets(&mut tx, runtime, &channels, old).await?;
    let proofs = clear(runtime, old, &targets, pick.owner)
        .await
        .map_err(|partial| {
            *cleared = partial;
            anyhow::anyhow!("idle clear refused")
        })?;
    *cleared = true;
    let rows = targets.rows;
    ensure!(proofs.len() == rows.len() && family(&mut *tx, provider, parent).await? == channels);
    for ((_, id, generation), proof) in rows.iter().zip(proofs) {
        if let Some(mut host) = proof {
            let record = &mut host.execution;
            ensure!(
                record.owner.owner_node == old
                    && record.owner.provider == *provider
                    && record.owner.channel_id == id.raw_channel_id()
                    && record.owner.discord_token_hash == shared.token_hash
            );
            ensure!(detach_retired(&mut tx, host.row, &host.locator, record).await?);
        }
        let attached: bool = sqlx::query_scalar(ATTACHED)
            .bind(provider)
            .bind(id.raw_channel_id())
            .fetch_one(&mut *tx)
            .await?;
        ensure!(!attached);
        if let Some(generation) = generation {
            ensure!(matches!(
                transfer_owner_in_tx(&mut tx, id, old, *generation, target).await?,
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
    let WriteOutcome::Applied(saved) = &outcome else {
        anyhow::bail!("home conflict")
    };
    tx.commit().await?;
    crate::services::session_host::thread_host::observe_home(
        parent,
        saved.revision,
        saved.home_instance_id.clone(),
    );
    match homes::read(pool, id).await {
        Ok(read) if read.as_ref() == Some(saved) => Ok(outcome),
        other => Ok(WriteOutcome::Conflict(other.ok().flatten())),
    }
}

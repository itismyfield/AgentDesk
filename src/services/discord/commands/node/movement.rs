use super::choice::{NodePickerPending, STREAM_REQUIRED, UNCLEAR, default_home};
use crate::db::channel_home_preferences::{self as homes, WriteOutcome};
use crate::db::dispatched_sessions::hosted_execution::http_force::detach_retired;
use crate::domain::provider::ProviderKind;
use crate::services::cluster::intake_router_hook::owner_record::*;
use crate::services::discord::commands::control::{IdleClear, check_idle as mailbox_idle};
use crate::services::session_forwarding::{
    self as forward, ForwardCallerContext, ForwardResolution,
};
use crate::services::tui_o::cutover;
use crate::services::turn_orchestrator::native_settlement::IdleBlock;
use crate::services::turn_orchestrator::native_settlement::{IdleFailure, IdleResult};
use anyhow::{Context as _, Result, ensure};

pub fn message(reason: &str) -> &'static str {
    match reason {
        "answering" | "cancel_token" | "active attempt" | "episode" => ANSWERING,
        "native clear cannot prove the exact primary" | "turn" => ANSWERING,
        "busy" | "host_owner" => "이 대화가 현재 컴퓨터에서 쉬고 있는지 확인하지 못했어요.",
        "host_lookup" | "host_state" | "provider_session" => {
            "현재 컴퓨터에서 AI 세션의 실행 상태를 확인하지 못했어요."
        }
        "queued" | "v2_queue" | "reservations" => QUEUED,
        "external" => ATTACHED_SESSION,
        "transition" | "native clear transition busy" | "host busy" => SWITCHING,
        "clear in progress" | "clear_driver" | "delivery" => SWITCHING,
        "unresolved" => UNRESOLVED,
        "agy_registration" => "agy 채널의 ACP 등록을 확인해 주세요.",
        "home" => "이 채널의 실행 엔진과 기본 컴퓨터를 확인해 주세요.",
        "stream" => STREAM_REQUIRED,
        "custody" => {
            "이전 글의 전송 결과를 아직 확인하지 못했어요. 답변이 정리된 뒤 다시 시도해 주세요."
        }
        "relay_busy" => {
            "AI 연결에 아직 끝나지 않은 작업이 있어요. 작업이 끝난 뒤 다시 골라 주세요."
        }
        "relay_read" => "현재 컴퓨터에서 AI 연결의 종료 기록을 읽지 못했어요.",
        "relay_timeout" => "AI 연결이 시간 안에 끝나지 않았어요. 잠시 뒤 다시 골라 주세요.",
        "remote_target" => "대화를 실행 중인 컴퓨터의 정리 요청 주소를 확인하지 못했어요.",
        "remote_send" => "대화를 실행 중인 컴퓨터에 정리 요청을 보내지 못했어요.",
        "remote_timeout" => "대화를 실행 중인 컴퓨터에서 정리 결과가 제때 오지 않았어요.",
        "remote_reply" => {
            "대화를 실행 중인 컴퓨터가 정리 요청을 거절했거나 결과를 확인할 수 없어요."
        }
        "clear_refused" => "현재 컴퓨터에서 대화 종료를 확인하지 못해 옮기지 않았어요.",
        _ => UNCLEAR,
    }
}

const ANSWERING: &str = "지금 답이 끝난 뒤에 다시 골라 주세요.";
const QUEUED: &str =
    "아직 답하지 않은 글이 있어요. 답이 끝나거나 글을 취소한 뒤에 다시 골라 주세요.";
const ATTACHED_SESSION: &str = "외부 세션이 연결되어 있어요. 연결을 푼 뒤에 다시 골라 주세요.";
const SWITCHING: &str = "대화를 시작하거나 끝내는 중이에요. 잠시 뒤에 다시 골라 주세요.";
const UNRESOLVED: &str = "어느 채널의 스레드인지 확인하지 못했어요. 잠시 뒤에 다시 골라 주세요.";

pub(super) fn thread_action(reason: &str) -> &'static str {
    match reason {
        "stream" => "`/tuimode off`로 공식 통신 방식을 선택한 뒤 다시 옮겨 주세요.",
        "external" => "외부 세션 연결을 푼 뒤 다시 옮겨 주세요.",
        "queued" | "v2_queue" | "reservations" => "대기 글을 취소하거나 답변을 기다려 주세요.",
        "unresolved" => "상위 채널을 확인한 뒤 다시 옮겨 주세요.",
        _ => message(reason),
    }
}

async fn family(
    db: &mut sqlx::PgConnection,
    runtime: IdleClear<'_>,
    parent: u64,
) -> Result<Vec<u64>> {
    use crate::services::discord::session_runtime::read_thread_parent;
    use crate::services::session_host::surface_policy::{Relation, known_thread_parent, relation};
    ensure!(relation(parent) == Relation::NotChild);
    let threads =
        cutover::with_boot_channels(|boot| boot.map(|b| b.thread_relations())).unwrap_or_default();
    let mut children = std::collections::BTreeMap::new();
    let routed = sqlx::query_as::<_, (String, Option<bool>)>(
        "SELECT channel_id, bool_or(policy=$2) FILTER (WHERE channel_id<>policy) FROM (
           SELECT channel_id, routing_plan #>> '{home_proof,policy_channel}' AS policy, FALSE AS external FROM intake_outbox WHERE provider=$1
           UNION ALL SELECT s.channel_id, s.hosted_execution #>> '{ownership,external_owned,parent_channel_id}',
             COALESCE(s.discord_token_hash=$4 AND e.bind_state IN ('registered','managed'), FALSE)
             FROM sessions s LEFT JOIN external_threads e ON e.thread_id=s.channel_id WHERE s.provider=$1
         ) routes WHERE external OR (channel_id<>policy AND policy ~ '^[1-9][0-9]*$' AND (policy=$2 OR channel_id=ANY($3))) GROUP BY channel_id",
    )
    .bind(runtime.1.provider.as_str())
    .bind(parent.to_string())
    .bind(threads.iter().map(|(id, ..)| id.to_string()).collect::<Vec<_>>())
    .bind(&runtime.1.token_hash)
    .fetch_all(&mut *db)
    .await?;
    for (id, ours) in routed {
        let id = id.parse::<std::num::NonZeroU64>()?.get();
        let known = match relation(id) {
            Relation::Child { parent } => Some(parent),
            _ => known_thread_parent(id.into()),
        };
        let ours = match ours.or(known.map(|p| p == parent)) {
            Some(ours) => ours,
            None => match read_thread_parent(runtime.0, id.into()).await {
                Err(error) if error.missing => false,
                found => found?.context(UNRESOLVED)? == crate::domain::ids::ChannelId::new(parent),
            },
        };
        children.insert(id, ours);
    }
    for (id, state, recorded) in threads {
        if state == Relation::Unresolved {
            let routed = children.remove(&id);
            let parent_id = recorded
                .filter(|&p| p != 0 && p != id)
                .or_else(|| known_thread_parent(id.into()));
            match (parent_id.map(|p| p == parent), routed) {
                (Some(true), _) | (_, Some(true)) => {
                    anyhow::bail!(IdleBlock::new(id, "unresolved"))
                }
                (None, None) => {
                    check_idle(db, runtime, id, None, false).await?;
                }
                _ => {}
            }
        } else if let Relation::Child { parent: p } = state {
            children.insert(id, p == parent);
        }
    }
    children.retain(|_, ours| *ours);
    Ok(std::iter::once(parent)
        .chain(children.into_keys())
        .collect())
}

const ATTACHED: &str = "SELECT EXISTS(SELECT 1 FROM sessions WHERE provider=$1 AND channel_id=$2
           AND (hosted_execution IS NOT NULL OR active_dispatch_id IS NOT NULL OR raw_provider_session_id IS NOT NULL OR claude_session_id IS NOT NULL))";

pub struct IdleTargets {
    rows: Vec<(u64, OwnerIdentity, Option<i64>)>,
    clear: Vec<u64>,
}

impl IdleTargets {
    pub async fn run(&self, runtime: IdleClear<'_>, actor: &str) -> IdleResult {
        use crate::services::session_host::terminal_choice::switch_mode;
        let ids = self.rows.iter().map(|row| row.0);
        let needs_clear = |id: &u64| self.clear.contains(id) || switch_mode(*id).is_some();
        let clear: Vec<_> = ids.filter(needs_clear).collect();
        let ended = runtime.run(&clear, actor).await?;
        if ended.len() != clear.len() {
            return Err(true.into());
        }
        let mut proofs: std::collections::HashMap<_, _> = clear.iter().zip(ended).collect();
        let ordered = self.rows.iter().map(|row| proofs.remove(&row.0).flatten());
        Ok(ordered.collect())
    }
}

async fn check_idle(
    db: &mut sqlx::PgConnection,
    IdleClear(_, shared): IdleClear<'_>,
    channel: u64,
    old: Option<&str>,
    moving: bool,
) -> Result<bool> {
    let open = crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
    let persistence = shared.queue_persistence_context(&shared.provider);
    let (queued, busy, attached, answering, external): (bool, bool, bool, bool, bool) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH activity AS (SELECT * FROM sessions WHERE provider=$1 AND (channel_id=$2 OR thread_channel_id=$2))
         SELECT EXISTS(SELECT 1 FROM intake_outbox d WHERE provider=$1 AND channel_id=$2
           AND (routing_state='held' OR NOT replay_only AND status IN ({open}))
           AND NOT ($4 AND routing_state IN ('held','admitted') AND status <> 'dispatched' AND EXISTS (SELECT 1 FROM intake_outbox r
             WHERE r.id=d.routing_receipt_id AND r.replay_disposition='registered_not_started'))),
         EXISTS(SELECT 1 FROM activity WHERE active_dispatch_id IS NOT NULL OR status='awaiting_bg'
           OR replay_session_held(current_replay_receipt_id, active_dispatch_id)
           OR $3::text IS NOT NULL AND (status IS NULL OR status NOT IN ('idle','aborted','disconnected'))
           OR $4 AND (hosted_execution->'owner'->>'owner_node' <> $3 OR status='idle' AND instance_id <> $3)), ({ATTACHED}),
         EXISTS(SELECT 1 FROM activity WHERE status IN ('turn_active','working') OR active_dispatch_id IS NOT NULL)
         OR EXISTS(SELECT 1 FROM intake_outbox d JOIN intake_outbox r ON r.id=d.routing_receipt_id
           WHERE d.provider=$1 AND d.channel_id=$2 AND d.status IN ({open}) AND r.replay_disposition='started_unclassified'),
         $3 IS NOT NULL AND (EXISTS(SELECT 1 FROM activity WHERE hosted_execution->'ownership' IS NOT NULL AND hosted_execution->>'state' IS DISTINCT FROM 'retired')
           OR EXISTS(SELECT 1 FROM external_threads WHERE thread_id=$2 AND bind_state IN ('registered','managed')))"
        )))
        .bind(shared.provider.as_str())
        .bind(channel.to_string())
        .bind(old)
        .bind(moving)
        .fetch_one(db)
        .await?;
    let blocked = |item| IdleBlock::new(channel, item);
    ensure!(!answering, blocked("answering"));
    ensure!(!external, blocked("external"));
    ensure!(!queued, blocked("queued"));
    ensure!(!busy, blocked("busy"));
    let channel = crate::domain::ids::ChannelId::new(channel);
    let mailbox = shared.mailbox(channel);
    mailbox
        .v2_ensure_channel(&persistence, channel)
        .await
        .map_err(|_| blocked("queue_load"))?;
    mailbox_idle(&mailbox, None).await.map_err(blocked)?;
    let transition = shared.session_transition_locks.lock(channel);
    let switching = old.is_some() && transition.try_lock().is_err();
    ensure!(!switching, blocked("transition"));
    Ok(attached)
}

async fn idle_targets(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    runtime: IdleClear<'_>,
    channels: &[u64],
    old: &str,
) -> Result<IdleTargets> {
    let provider = runtime.1.provider.as_str();
    let (mut rows, mut clear) = (Vec::new(), Vec::new());
    for &channel in channels {
        let id = OwnerIdentity::new(provider, &channel.to_string());
        let owner = read_latest_owner_in_tx(tx, &id).await?;
        let moving = owner
            .as_ref()
            .is_none_or(|o| o.status == "active" && o.owner_instance_id == old);
        let attached = check_idle(tx, runtime, channel, Some(old), moving).await?;
        if moving {
            if rows.is_empty() || attached {
                clear.push(channel);
            }
            rows.push((channel, id, owner.map(|o| o.generation)));
        }
    }
    ensure!(rows.first().is_some_and(|row| row.0 == channels[0]));
    Ok(IdleTargets { rows, clear })
}

#[tracing::instrument(skip(runtime, local), err(level = "warn"))]
pub async fn verify_family(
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
    let mut tx = pool.begin().await?;
    let known = family(&mut tx, runtime, parent).await?;
    all.extend(known.into_iter().filter(|id| !sent.contains(id)));
    let targets = idle_targets(&mut tx, runtime, &all, local).await?;
    ensure!(targets.rows.iter().map(|row| row.0).eq(ids.iter().copied()));
    Ok(targets)
}

async fn clear(
    runtime: IdleClear<'_>,
    old: &str,
    targets: &IdleTargets,
    actor: crate::domain::ids::UserId,
) -> IdleResult {
    let shared = runtime.1;
    let state = ForwardCallerContext::from_live_globals(shared.pg_pool.clone());
    let blocked = |why| IdleFailure::Blocked(IdleBlock::new(targets.rows[0].0, why));
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or_else(|| blocked("remote_target"))?;
    match forward::resolve_forward_target(&state, Some(old), pool).await {
        ForwardResolution::Local if state.cluster_instance_id.as_deref() == Some(old) => {
            targets.run(runtime, &actor.to_string()).await
        }
        ForwardResolution::Forward(target) => {
            let channels: Vec<_> = targets.rows.iter().map(|row| row.0).collect();
            let path = format!("/api/channels/{}/clear", channels[0]);
            let request = forward::trusted_request(&state, &target, reqwest::Method::POST, &path)
                .map_err(|_| blocked("remote_target"))?;
            let response = request.json(&serde_json::json!({"reason":"/node","provider":shared.provider.as_str(),"idle_family":channels}))
                .send().await.map_err(|e| blocked(if e.is_timeout() { "remote_timeout" } else { "remote_send" }))?;
            let invalid = |e: reqwest::Error| {
                tracing::warn!(channel_id = channels[0], status = ?e.status(), "idle clear response rejected");
                blocked("remote_reply")
            };
            if response.status() == reqwest::StatusCode::CONFLICT {
                return Err(response.json::<IdleFailure>().await.map_err(invalid)?);
            }
            response
                .error_for_status()
                .map_err(invalid)?
                .json()
                .await
                .map_err(invalid)?
        }
        _ => Err(blocked("remote_target")),
    }
}

pub async fn apply(
    runtime: IdleClear<'_>,
    pick: &NodePickerPending,
    next: Option<&str>,
    direct: bool,
    cleared: &mut bool,
) -> Result<WriteOutcome> {
    let shared = runtime.1;
    let parent = pick.target_channel_id.get();
    let _gate = shared.dispatch.admission_gate(parent).try_write_owned()?;
    let pool = shared.pg_pool.as_ref().context("PG unavailable")?;
    let provider = &pick.provider;
    ensure!(provider == shared.provider.as_str());
    if shared.provider == ProviderKind::Antigravity {
        ensure!(
            cutover::with_boot_channels(
                |boot| boot.is_some_and(|b| b.agy_channels().contains(&parent))
            ),
            IdleBlock::new(parent, "agy_registration")
        );
    }
    let mut tx = pool.begin().await?;
    let id = &OwnerIdentity::new(provider, &parent.to_string());
    custody::lock(&mut tx, id).await?;
    let channels = family(&mut tx, runtime, parent).await?;
    for channel in &channels[1..] {
        custody::lock(&mut tx, &OwnerIdentity::new(provider, &channel.to_string())).await?;
    }
    let owner = read_latest_owner_in_tx(&mut tx, id).await?;
    let home = homes::read(&mut *tx, id).await?;
    if home.as_ref().map_or(0, |h| h.revision) != pick.revision {
        return Ok(WriteOutcome::Conflict(home));
    }
    let default = default_home(parent).context("home unknown")?;
    let target = next.unwrap_or(&default);
    let old = owner
        .as_ref()
        .map(|o| o.owner_instance_id.as_str())
        .or_else(|| home.as_ref()?.home_instance_id.as_deref())
        .unwrap_or(&default);
    let targets = idle_targets(&mut tx, runtime, &channels, old).await?;
    if direct && shared.provider != ProviderKind::Antigravity {
        use crate::services::discord::runtime_store::channel_prefs::{surfaces, terminal_moves};
        use crate::services::session_host::terminal_choice::Mode;
        ensure!(
            cutover::intake_route::configured_home(provider, parent).is_some(),
            IdleBlock::new(parent, "home")
        );
        let saved = surfaces(pool).await.map_err(anyhow::Error::msg)?;
        let moves = terminal_moves(pool).await.map_err(anyhow::Error::msg)?;
        for &channel in &channels {
            let blocked = |why| IdleBlock::new(channel, why);
            let pending = match moves.iter().find(|(id, _)| *id == channel) {
                Some((_, Err(_))) => return Err(blocked("unread").into()),
                Some((_, Ok(m))) => Some(m.mode.ok_or_else(|| blocked("transition"))?),
                None => None,
            };
            let mode = saved
                .get(&channel)
                .map_or(Ok(None), |s| s.as_ref().map(|s| s.mode))
                .map_err(|_| blocked("unread"))?;
            let empty = channel != parent && (mode.is_none() || !targets.clear.contains(&channel));
            if empty || [mode, pending].contains(&Some(Mode::Stream)) {
                continue;
            }
            ensure!(channel != parent, blocked("stream"));
            let read = runtime.0.channel(channel.into()).await;
            let info = read.map_err(|_| blocked("unresolved"))?;
            ensure!(
                info.is_some_and(|c| c.id.get() == channel
                    && c.closed
                    && c.parent_id == Some(parent.into())),
                blocked("stream")
            );
        }
    }
    let proofs = match clear(runtime, old, &targets, pick.owner).await {
        Ok(proofs) => proofs,
        Err(IdleFailure::Blocked(at)) => anyhow::bail!(at),
        Err(IdleFailure::Partial(partial)) => {
            *cleared = partial;
            anyhow::bail!(IdleBlock::new(parent, "clear_refused"))
        }
    };
    *cleared = true;
    let rows = targets.rows;
    ensure!(proofs.len() == rows.len() && family(&mut tx, runtime, parent).await? == channels);
    for ((_, id, generation), proof) in rows.iter().zip(proofs) {
        if let Some(host) = proof {
            let record = &host.execution;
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
    for (_, channel, _) in &rows {
        plan::move_unstarted_on_tx(&mut tx, channel, id.raw_channel_id(), target).await?;
    }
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

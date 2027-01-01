use super::node_choice::{NodePickerPending, STREAM_REQUIRED, UNCLEAR, default_home};
use crate::db::channel_home_preferences::{self as homes, WriteOutcome};
use crate::db::dispatched_sessions::hosted_execution::http_force::detach_retired;
use crate::domain::provider::ProviderKind;
use crate::services::chat::actions::channel_control::{self, ChannelClearBody};
use crate::services::chat::actions::control::{IdleClear, check_idle as mailbox_idle, clear_idle};
use crate::services::cluster::intake_router_hook::owner_record::*;
use crate::services::session_host::surface_policy::uses_relay;
use crate::services::tui_o::cutover;
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use crate::services::turn_orchestrator::native_settlement::{
    IdleBlock, IdleFailure, IdleOutcome, IdleResult, MoveInput,
};
use anyhow::{Context as _, Result, ensure};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

pub fn message(reason: &str) -> &'static str {
    match reason {
        "answering" | "cancel_token" => ANSWERING,
        "queued" | "v2_queue" | "reservations" => QUEUED,
        "external" => "`agentdesk unbind`로 외부 세션 연결을 푼 뒤 다시 골라 주세요.",
        "transition" | "native clear transition busy" | "retiring" => SWITCHING,
        "host busy" | "busy" => "이전 컴퓨터에서 작업이 끝났는지 확인한 뒤 다시 골라 주세요.",
        "custody" | "delivery" => "답변이 도착했는지 /status로 확인해 주세요.",
        "offline" => "이전 컴퓨터가 꺼져 있거나 연결되지 않았어요. 다시 연결한 뒤에 시도해 주세요.",
        "not_ready" | "relay_unavailable" => "이전 컴퓨터가 아직 대화를 정리할 준비가 안 됐어요.",
        "upgrade" => "윈도우에서 AgentDesk를 업데이트한 뒤 다시 시도해 주세요.",
        "unverified forwarded clear" => {
            "보낸 컴퓨터의 신원을 확인하지 못했어요 (unverified forwarded clear)."
        }
        "unverified idle clear" => {
            "이동할 채널과 스레드를 확인하지 못했어요 (unverified idle clear)."
        }
        "invalid clear command" => "지원하지 않는 대화 초기화 명령이에요 (invalid clear command).",
        "health registry unavailable in this runtime" => {
            "이전 컴퓨터에서 채널 목록을 확인하지 못했어요."
        }
        "expired" => "이전 컴퓨터가 10초 안에 요청을 시작하지 못했어요.",
        "restarted" => "요청 중 컴퓨터가 다시 시작됐어요. 현재 배정을 확인해 주세요.",
        "duplicate" => "이미 받은 요청이에요. /status로 결과를 확인해 주세요.",
        "invalid_request" => "대화 초기화 요청의 형식을 확인하지 못했어요.",
        "unknown_result" | "invalid_reply" => {
            "이전 컴퓨터의 처리 결과를 확인하지 못했어요. /status를 확인해 주세요."
        }
        "host_lookup" => "이전 컴퓨터의 실행 기록을 읽지 못했어요.",
        "host_state" => "이전 실행이 종료 가능한 상태인지 확인하지 못했어요.",
        "host_owner" => "이전 실행의 컴퓨터 또는 봇이 채널 배정과 달라요.",
        "provider_session" => "AI 대화의 세션 번호를 확인하지 못했어요.",
        "queue_load" => "저장된 대기열을 읽지 못했어요.",
        "changed" => "대기 글이 바뀌었거나 전송이 시작돼 취소하지 않았어요. 다시 선택해 주세요.",
        "cancel_failed" => "대기 글의 취소를 확인하지 못했어요. /status로 확인해 주세요.",
        "cancel_record" => "취소 기록을 저장하지 못해 옮기지 않았어요. /status로 확인해 주세요.",
        "mailbox" => "채널에 처리 중인 글이 있는지 확인하지 못했어요.",
        "unread" => "저장한 화면 설정을 읽지 못했어요.",
        "owner" => "현재 대화를 담당하는 컴퓨터나 봇을 확인해 주세요.",
        "markers" => "이전 실행의 종료 표시를 정리하지 못했어요.",
        "absent_selector" | "selector_capture" | "selector" => {
            "대화가 바뀌었어요. /status로 확인해 주세요."
        }
        "clear_failed" | "retire_changed" | "blocked_writer" | "memory" => {
            "종료 여부를 /status로 확인해 주세요."
        }
        "unproven" => {
            "대기 중인 글을 이미 보냈는지 알 수 없어요. 이전 컴퓨터에서 글을 확인해 주세요."
        }
        "clear in progress" | "clear_driver" => SWITCHING,
        "unresolved" => UNRESOLVED,
        "agy_registration" => "agy 채널의 ACP 등록을 확인해 주세요.",
        "home" => "이 채널의 실행 엔진과 기본 컴퓨터를 확인해 주세요.",
        "stream" => STREAM_REQUIRED,
        _ => UNCLEAR,
    }
}

const ANSWERING: &str = "지금 답이 끝난 뒤에 다시 골라 주세요.";
const QUEUED: &str =
    "아직 답하지 않은 글이 있어요. 답이 끝나거나 글을 취소한 뒤에 다시 골라 주세요.";
const SWITCHING: &str = "대화를 시작하거나 끝내는 중이에요. 잠시 뒤에 다시 골라 주세요.";
const UNRESOLVED: &str = "스레드의 부모 채널을 확인하지 못했어요. 잠시 뒤 다시 골라 주세요.";

async fn family(
    db: &mut sqlx::PgConnection,
    runtime: IdleClear<'_>,
    parent: u64,
) -> Result<Vec<u64>> {
    use crate::services::chat::session_runtime::read_thread_parent;
    use crate::services::session_host::surface_policy::{Relation, known_thread_parent, relation};
    ensure!(relation(parent) == Relation::NotChild);
    let threads =
        cutover::with_boot_channels(|boot| boot.map(|b| b.thread_relations())).unwrap_or_default();
    let mut children = std::collections::BTreeMap::new();
    let routed = sqlx::query_as::<_, (String, Option<bool>)>(
        "SELECT channel_id, bool_or(policy=$2) FILTER (WHERE channel_id<>policy) FROM (
           SELECT channel_id, routing_plan #>> '{home_proof,policy_channel}' AS policy, FALSE AS external FROM intake_outbox WHERE provider=ANY($1)
           UNION ALL SELECT s.channel_id, s.hosted_execution #>> '{ownership,external_owned,parent_channel_id}',
             COALESCE(s.discord_token_hash=$4 AND e.bind_state IN ('registered','managed'), FALSE)
             FROM sessions s LEFT JOIN external_threads e ON e.thread_id=s.channel_id WHERE s.provider=ANY($1)
         ) routes WHERE external OR (channel_id<>policy AND policy ~ '^[1-9][0-9]*$' AND (policy=$2 OR channel_id=ANY($3))) GROUP BY channel_id",
    )
    .bind(["claude","codex","antigravity"].as_slice())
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
                    check_idle(db, runtime, id, None, false, None)
                        .await?
                        .ok_or_else(|| IdleBlock::new(id, "answering"))?;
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

#[derive(Default)]
pub struct IdleTargets {
    rows: Vec<(u64, OwnerIdentity, Option<i64>)>,
    clear: Vec<u64>,
    staying: BTreeSet<u64>,
    retained: Vec<(OwnerIdentity, Option<(i64, String)>)>,
    queued: BTreeMap<u64, (ChannelMailboxHandle, String)>,
    deliveries: BTreeMap<u64, Vec<i64>>,
    gates: BTreeMap<u64, tokio::sync::OwnedRwLockWriteGuard<()>>,
}

impl IdleTargets {
    fn lock(&mut self, runtime: IdleClear<'_>, channels: &[u64]) -> Result<()> {
        for &channel in channels {
            let policy = cutover::writer_policy_channel(channel);
            if let Entry::Vacant(entry) = self.gates.entry(policy) {
                let gate = runtime.1.dispatch.admission_gate(policy);
                entry.insert(
                    gate.try_write_owned()
                        .map_err(|_| IdleBlock::new(channel, "transition"))?,
                );
            }
        }
        Ok(())
    }

    async fn inspect(
        &mut self,
        runtime: IdleClear<'_>,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        parent: u64,
        default: &str,
    ) -> Result<(Vec<u64>, String, Option<homes::Preference>)> {
        let provider = runtime.1.provider.as_str();
        let id = &OwnerIdentity::new(provider, &parent.to_string());
        custody::lock(tx, id).await?;
        let channels = family(tx, runtime, parent).await?;
        self.lock(runtime, &channels[1..])?;
        for channel in &channels[1..] {
            custody::lock(tx, &OwnerIdentity::new(provider, &channel.to_string())).await?;
        }
        let owner = read_latest_owner_in_tx(tx, id).await?;
        let home = homes::read(&mut **tx, id).await?;
        ensure!(
            default_home(parent).as_deref() == Some(default),
            IdleBlock::new(parent, "home")
        );
        let old = owner
            .as_ref()
            .map(|o| o.owner_instance_id.as_str())
            .or_else(|| home.as_ref()?.home_instance_id.as_deref())
            .unwrap_or(default);
        Ok((channels, old.to_owned(), home))
    }

    pub fn delivery_header(&self) -> String {
        serde_json::json!(self.deliveries).to_string()
    }

    async fn release(self) {
        for (channel, (mailbox, snapshot)) in self.queued {
            let release = mailbox
                .v2_request(move |slot| slot.as_mut().ok_or("no queue")?.transferred(snapshot));
            if let Err(error) = release.await {
                tracing::warn!(channel, %error, "transferred input remains on previous node");
            }
        }
    }

    async fn committed(
        &self,
        pool: &sqlx::PgPool,
        operation: uuid::Uuid,
        revision: i64,
    ) -> Result<bool> {
        let id = &self.rows[0].1;
        let mut tx = pool.begin().await?;
        custody::lock(&mut tx, id).await?;
        let Some(home) = homes::read(&mut *tx, id).await? else {
            return Ok(false);
        };
        if home.operation_id == operation {
            return Ok(true);
        }
        if home.revision <= revision.saturating_add(1) {
            return Ok(false);
        }
        for (channel, id, generation) in &self.rows {
            let Some(ids) = self.deliveries.get(channel) else {
                continue;
            };
            let moved: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM intake_outbox WHERE provider=$1 AND channel_id=$2 AND id=ANY($3)
                 AND (routing_state='held' AND routing_wait_owner_generation>$4
                   OR routing_state='admitted' AND owner_generation>$4)")
                .bind(id.provider()).bind(id.raw_channel_id()).bind(ids).bind(*generation)
                .fetch_one(&mut *tx).await?;
            if moved != ids.len() as i64 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub async fn forwarded(
        mut self,
        runtime: IdleClear<'_>,
        actor: &str,
        operation: Option<uuid::Uuid>,
    ) -> IdleResult {
        if self.queued.is_empty() {
            return self.run(runtime, actor).await;
        }
        let pool = runtime.1.pg_pool.clone().ok_or(false)?;
        let (parent, id, _) = &self.rows[0];
        let prior = homes::read(&pool, id).await.map_err(|_| false)?;
        let Some(operation) =
            operation.filter(|op| !prior.as_ref().is_some_and(|h| h.operation_id == *op))
        else {
            return Err(IdleFailure::Blocked(IdleBlock::new(*parent, "unproven")));
        };
        let revision = prior.map_or(0, |home| home.revision);
        let ended = self.run(runtime, actor).await?;
        tokio::spawn(async move {
            for (attempt, delay_ms) in [(1, 0), (2, 250), (3, 750)] {
                if delay_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                }
                match self.committed(&pool, operation, revision).await {
                    Ok(true) => return self.release().await,
                    Ok(false) => return,
                    Err(error) => tracing::warn!(%error, attempt, "node transfer unconfirmed"),
                }
            }
        });
        Ok(ended)
    }

    async fn run(&mut self, runtime: IdleClear<'_>, actor: &str) -> IdleResult {
        use crate::services::session_host::terminal_choice::switch_mode;
        let needed = |id: &u64| {
            !self.staying.contains(id) && (self.clear.contains(id) || switch_mode(*id).is_some())
        };
        let clear: Vec<_> = self.rows.iter().map(|r| r.0).filter(needed).collect();
        let routed = |id| self.queued.contains_key(&id);
        #[cfg(all(unix, any(test, feature = "test-support")))]
        let direct = crate::services::session_host::thread_host::DIRECT_FOR_TEST
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&self.rows[0].0);
        #[cfg(all(unix, any(test, feature = "test-support")))]
        let ended = if direct {
            crate::services::chat::actions::control::clear_idle_direct(runtime.1, &clear, actor)
                .await?
        } else {
            clear_idle(runtime, &clear, actor, routed).await?
        };
        #[cfg(not(all(unix, any(test, feature = "test-support"))))]
        let ended = clear_idle(runtime, &clear, actor, routed).await?;
        self.ordered(clear, ended).await
    }

    async fn ordered(&mut self, ids: Vec<u64>, proofs: Vec<IdleOutcome>) -> IdleResult {
        let ordered = self.order_proofs(ids, proofs)?;
        for (&channel, (mailbox, expected)) in &self.queued {
            let proof = mailbox
                .v2_request(|slot| slot.as_ref().ok_or("no queue")?.routed_items().map(|p| p.0));
            if proof.await.as_ref() != Ok(expected) {
                return Err(IdleFailure::Blocked(IdleBlock {
                    partial: true,
                    ..IdleBlock::new(channel, "unproven")
                }));
            }
        }
        Ok(ordered)
    }

    fn order_proofs(&mut self, ids: Vec<u64>, proofs: Vec<IdleOutcome>) -> IdleResult {
        if ids.len() != proofs.len() {
            return Err(true.into());
        }
        let mut results = BTreeMap::new();
        for (id, proof) in ids.into_iter().zip(proofs) {
            if let IdleOutcome::Stayed { stayed } = proof {
                if stayed != id || id == self.rows[0].0 {
                    return Err(true.into());
                }
                self.staying.insert(id);
                self.queued.remove(&id);
                self.deliveries.remove(&id);
            }
            results.insert(id, proof);
        }
        Ok(self
            .rows
            .iter()
            .map(|(id, ..)| {
                if self.staying.contains(id) {
                    IdleOutcome::Stayed { stayed: *id }
                } else {
                    results.remove(id).unwrap_or(IdleOutcome::Cleared(None))
                }
            })
            .collect())
    }
}

async fn routed_queue(
    db: &mut sqlx::PgConnection,
    IdleClear(_, shared): IdleClear<'_>,
    channel: u64,
    old: &str,
    local_relay: bool,
) -> Result<(ChannelMailboxHandle, String, Vec<i64>)> {
    use crate::services::chat::input::dispatch::replay_admission::discord_input;
    let mailbox = shared.mailbox(channel.into());
    let (snapshot, items) = mailbox
        .v2_request(|slot| slot.as_ref().ok_or("no queue")?.routed_items())
        .await
        .map_err(|_| IdleBlock::new(channel, "v2_queue"))?;
    let provider = shared.provider.as_str();
    let count = items.len();
    let mut deliveries = Vec::with_capacity(count);
    for (index, item) in items.into_iter().enumerate() {
        let sources = item.source_message_ids;
        let input = discord_input(provider, channel, item.message_id, sources, &item.text);
        let found: Vec<i64> = sqlx::query_scalar("SELECT d.id FROM intake_outbox d JOIN intake_outbox r ON r.id=d.routing_receipt_id
             LEFT JOIN intake_session_owners o ON o.provider=d.provider AND o.raw_channel_id=d.channel_id AND o.owner_instance_id=d.owner_instance_id AND o.generation=d.owner_generation
             WHERE r.replay_disposition='registered_not_started' AND r.replay_request_key=$1 AND r.user_text=$2 AND r.replay_source_message_ids=$3
             AND r.provider=d.provider AND r.channel_id=d.channel_id AND d.provider=$5 AND d.channel_id=$6
             AND (d.routing_state='held' AND d.status='unknown' AND d.claim_owner IS NULL
               OR d.routing_state='admitted' AND d.target_instance_id=$4 AND d.owner_instance_id=$4
                 AND o.status='active' AND o.routing_cleanup IS NULL
                 AND (d.status IN ('pending','claimed','accepted','spawned') OR d.status='done' AND
                   ($7 OR r.replay_preserved->'queued'=jsonb_build_object(
                     'delivery',d.id,'owner',d.owner_instance_id,'generation',d.owner_generation,'front',NULL)))) LIMIT 2")
            .bind(input.request_key).bind(input.original_text).bind(input.sources).bind(old)
            .bind(provider).bind(input.channel).bind(local_relay).fetch_all(&mut *db).await
            .map_err(|_| IdleBlock::new(channel, "queue_load"))?;
        if found.len() != 1 || deliveries.contains(&found[0]) {
            let mut at = IdleBlock::new(channel, if local_relay { "unproven" } else { "v2_queue" });
            at.waiting = Some(Box::new(MoveInput {
                source: old.into(),
                channel,
                message: item.message_id,
                position: index + 1,
                count,
                digest: *blake3::hash(snapshot.as_bytes()).as_bytes(),
            }));
            return Err(at.into());
        }
        deliveries.push(found[0]);
    }
    Ok((mailbox, snapshot, deliveries))
}

enum Idle {
    Move(bool, bool, bool),
    Retain(Vec<Option<String>>),
}

async fn check_idle(
    db: &mut sqlx::PgConnection,
    IdleClear(_, shared): IdleClear<'_>,
    channel: u64,
    old: Option<&str>,
    follows_parent: bool,
    child_has_owner: Option<bool>,
) -> Result<Option<Idle>> {
    let open = crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
    let (queued, busy, attached, answering, external, nodes): (bool, bool, bool, bool, bool, Vec<Option<String>>) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH activity AS (SELECT *, NULLIF(BTRIM(instance_id),'') AS location,
           hosted_execution->'owner'->>'owner_node' AS host, hosted_execution->>'state' AS host_state
           FROM sessions WHERE provider IN ('claude','codex','antigravity') AND (channel_id=$2 OR thread_channel_id=$2)),
         locations AS (SELECT DISTINCT COALESCE(location <> $3, CASE WHEN host_state='bound' THEN host <> $3 END,
             $5 AND status='idle', FALSE) OR COALESCE(host <> $3, FALSE) AS elsewhere,
             CASE WHEN status='idle' AND host_state IS DISTINCT FROM 'retired' AND COALESCE(host,location)=location THEN location END AS node
           FROM activity WHERE $5::bool IS NOT NULL AND provider=$1 AND (status IS NULL OR status NOT IN ('disconnected','aborted') OR host <> $3)),
         decision AS (SELECT EXISTS(SELECT 1 FROM locations WHERE elsewhere) AS retain)
         SELECT EXISTS(SELECT 1 FROM intake_outbox d WHERE provider IN ('claude','codex','antigravity') AND channel_id=$2
           AND (routing_state='held' OR NOT replay_only AND status IN ({open}))
           AND NOT ($4 AND NOT retain AND provider=$1 AND routing_state IN ('held','admitted') AND status <> 'dispatched' AND EXISTS (SELECT 1 FROM intake_outbox r
             WHERE r.id=d.routing_receipt_id AND r.replay_disposition='registered_not_started'))),
         EXISTS(SELECT 1 FROM activity WHERE active_dispatch_id IS NOT NULL OR status='awaiting_bg'
           OR replay_session_held(current_replay_receipt_id, active_dispatch_id)
           OR $3::text IS NOT NULL AND (status IS NULL OR status NOT IN ('idle','aborted','disconnected'))
           OR $4 AND NOT retain AND provider=$1 AND (host <> $3 OR status='idle' AND instance_id <> $3)
           OR $3 IS NOT NULL AND provider<>$1 AND status='idle' AND location IS NULL
             AND (host_state IS DISTINCT FROM 'bound' OR NULLIF(BTRIM(host),'') IS NULL)), ({ATTACHED}),
         EXISTS(SELECT 1 FROM activity WHERE provider=$1 AND (status IN ('turn_active','working','awaiting_bg') OR active_dispatch_id IS NOT NULL))
         OR EXISTS(SELECT 1 FROM intake_outbox d JOIN intake_outbox r ON r.id=d.routing_receipt_id
           WHERE d.provider=$1 AND d.channel_id=$2 AND d.status IN ({open}) AND r.replay_disposition='started_unclassified'),
         $3 IS NOT NULL AND (EXISTS(SELECT 1 FROM activity WHERE hosted_execution->'ownership' IS NOT NULL AND hosted_execution->>'state' IS DISTINCT FROM 'retired')
           OR EXISTS(SELECT 1 FROM external_threads WHERE thread_id=$2 AND bind_state IN ('registered','managed'))),
         ARRAY(SELECT node FROM locations WHERE retain) FROM decision"
        )))
        .bind(shared.provider.as_str())
        .bind(channel.to_string())
        .bind(old)
        .bind(follows_parent)
        .bind(child_has_owner)
        .fetch_one(db)
        .await?;
    let blocked = |item| IdleBlock::new(channel, item);
    ensure!(!external, blocked("external"));
    let moving = follows_parent && nodes.is_empty();
    let stay = || {
        ensure!(nodes.is_empty(), blocked("answering"));
        Ok(None)
    };
    if answering || old.is_some() && !follows_parent {
        return stay();
    }
    ensure!(!busy, blocked("busy"));
    let channel = crate::domain::ids::ChannelId::new(channel);
    let mut waiting = false;
    let mut peers = Vec::new();
    if let Some(registry) = shared.health_registry() {
        peers = registry.provider_runtimes().await;
    }
    for peer in std::iter::once(shared.as_ref()).chain(
        peers
            .iter()
            .map(|r| r.as_ref())
            .filter(|r| r.provider != shared.provider),
    ) {
        let mailbox = peer.mailbox(channel);
        mailbox
            .v2_ensure_channel(&peer.queue_persistence_context(&peer.provider), channel)
            .await
            .map_err(|_| blocked("queue_load"))?;
        match mailbox_idle(&mailbox, None, false).await {
            Ok(()) => {}
            Err("cancel_token") if peer.provider == shared.provider => return stay(),
            Err("v2_queue") if moving && peer.provider == shared.provider => waiting = true,
            Err(why) => return Err(blocked(why).into()),
        }
        if crate::services::chat::agy_delivery::autonomous::has_running(
            channel.get(),
            peer.provider.as_str(),
        ) {
            ensure!(peer.provider == shared.provider, blocked("answering"));
            return stay();
        }
        if old.is_some() {
            let lock = peer.session_transition_locks.lock(channel);
            ensure!(lock.try_lock().is_ok(), blocked("transition"));
        }
    }
    ensure!(!queued || moving, blocked("queued"));
    Ok(Some(if nodes.is_empty() {
        Idle::Move(attached, waiting, queued)
    } else {
        Idle::Retain(nodes)
    }))
}

async fn idle_targets(
    targets: &mut IdleTargets,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    runtime: IdleClear<'_>,
    channels: &[u64],
    old: &str,
    at_source: bool,
) -> Result<()> {
    let provider = runtime.1.provider.as_str();
    for &channel in channels {
        let id = OwnerIdentity::new(provider, &channel.to_string());
        let owner = read_latest_owner_in_tx(tx, &id).await?;
        let follows_parent = owner
            .as_ref()
            .is_none_or(|o| o.status == "active" && o.owner_instance_id == old);
        let child = (channel != channels[0] && follows_parent).then_some(owner.is_some());
        let idle = check_idle(tx, runtime, channel, Some(old), follows_parent, child).await?;
        if !follows_parent {
            continue;
        }
        if let Some(Idle::Retain(nodes)) = idle {
            let transfer = match (owner, nodes.as_slice()) {
                (None, _) => None,
                (Some(owner), [Some(node)]) => Some((owner.generation, node.clone())),
                _ => anyhow::bail!(IdleBlock::new(channel, "owner")),
            };
            targets.retained.push((id, transfer));
            continue;
        }
        if let Some(Idle::Move(attached, waiting, queued)) = idle {
            if waiting {
                let relay = at_source
                    && crate::config::session_hosts::local_node().as_deref() == Some(old)
                    && uses_relay(&runtime.1.provider, channel);
                let (mailbox, snapshot, deliveries) =
                    routed_queue(tx, runtime, channel, old, relay).await?;
                targets.queued.insert(channel, (mailbox, snapshot));
                targets.deliveries.insert(channel, deliveries);
            }
            ensure!(!queued || !at_source, IdleBlock::new(channel, "queued"));
            if targets.rows.is_empty() || attached || waiting {
                targets.clear.push(channel);
            }
        } else {
            ensure!(channel != channels[0], IdleBlock::new(channel, "answering"));
            targets.staying.insert(channel);
        }
        targets
            .rows
            .push((channel, id, owner.map(|o| o.generation)));
    }
    ensure!(targets.rows.first().is_some_and(|row| row.0 == channels[0]));
    Ok(())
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
    let mut targets = IdleTargets::default();
    targets.lock(runtime, ids)?;
    let mut all = ids.to_vec();
    let mut tx = pool.begin().await?;
    let known = family(&mut tx, runtime, parent).await?;
    all.extend(known.into_iter().filter(|id| !sent.contains(id)));
    targets.lock(runtime, &all[ids.len()..])?;
    idle_targets(&mut targets, &mut tx, runtime, &all, local, true).await?;
    targets
        .rows
        .retain(|row| sent.contains(&row.0) || !targets.staying.contains(&row.0));
    ensure!(targets.rows.iter().map(|row| row.0).eq(ids.iter().copied()));
    Ok(targets)
}

async fn clear(
    runtime: IdleClear<'_>,
    old: &str,
    targets: &mut IdleTargets,
    pick: &NodePickerPending,
) -> IdleResult {
    let shared = runtime.1;
    if old == channel_control::local_node() {
        return targets.run(runtime, &pick.owner.to_string()).await;
    }
    let channel = pick.target_channel_id;
    let ids: Vec<_> = targets
        .rows
        .iter()
        .map(|row| row.0)
        .filter(|id| !targets.staying.contains(id))
        .collect();
    let body = ChannelClearBody {
        reason: "/node".into(),
        cancel: None,
        provider: Some(shared.provider.as_str().into()),
        idle_family: Some(ids.clone()),
        discord_actor: None,
    };
    let blocked = |reason: &str| {
        IdleFailure::Blocked(IdleBlock {
            channel: channel.get(),
            waiting: None,
            reason: reason.into(),
            partial: matches!(reason, "unknown_result" | "invalid_reply"),
        })
    };
    let channel_control::Reply(status, body, deliveries) = channel_control::send(
        shared.pg_pool.as_ref().ok_or(false)?,
        &shared.token_hash,
        old,
        channel,
        body,
        Some(pick.operation),
        &pick.operation.to_string(),
    )
    .await
    .map_err(blocked)?;
    if let Some(reason) = body["error"].as_str() {
        return Err(blocked(reason));
    }
    if status == 409 {
        return Err(serde_json::from_value(body).map_err(|_| blocked("invalid_reply"))?);
    }
    if status != 200 {
        return Err(blocked("offline"));
    }
    let proofs =
        serde_json::from_value::<IdleResult>(body).map_err(|_| blocked("invalid_reply"))??;
    let gateway = std::mem::take(&mut targets.deliveries);
    targets.deliveries = deliveries
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|_| true)?
        .unwrap_or_default();
    for (channel, ids) in gateway {
        let remote = targets.deliveries.entry(channel).or_default();
        for id in ids {
            if !remote.contains(&id) {
                remote.push(id);
            }
        }
    }
    targets.ordered(ids, proofs).await
}

pub(crate) async fn cancel_here(
    runtime: IdleClear<'_>,
    parent: u64,
    revision: i64,
    input: &MoveInput,
) -> Result<()> {
    use crate::services::{
        chat::queue::cancel_queued_with_audit, turn_orchestrator::QueuedCancelTarget,
    };
    let shared = runtime.1;
    let changed = || IdleBlock::new(input.channel, "changed");
    let mut targets = IdleTargets::default();
    targets.lock(runtime, &[parent])?;
    let mut tx = shared
        .pg_pool
        .as_ref()
        .context("PG unavailable")?
        .begin()
        .await?;
    let default = default_home(parent).ok_or_else(changed)?;
    let (channels, old, home) = targets.inspect(runtime, &mut tx, parent, &default).await?;
    ensure!(
        old == input.source && home.map_or(0, |h| h.revision) == revision,
        changed()
    );
    let Err(error) = idle_targets(&mut targets, &mut tx, runtime, &channels, &old, true).await
    else {
        return Err(changed().into());
    };
    if error
        .downcast_ref::<IdleBlock>()
        .and_then(|at| at.waiting.as_deref())
        != Some(input)
    {
        return Err(error);
    }
    let target = QueuedCancelTarget::Unchanged(input.message.into(), input.digest);
    let (result, _) =
        cancel_queued_with_audit(shared, &shared.provider, input.channel.into(), target).await;
    if result.persistence_error.is_some() {
        let why = if result.removed.is_some() {
            "cancel_record"
        } else {
            "cancel_failed"
        };
        return Err(IdleBlock::new(input.channel, why).into());
    }
    ensure!(result.removed.is_some(), changed());
    Ok(())
}

pub async fn cancel(
    runtime: IdleClear<'_>,
    pick: &NodePickerPending,
    input: &MoveInput,
) -> Result<()> {
    let shared = runtime.1;
    ensure!(pick.provider == shared.provider.as_str());
    if input.source == channel_control::local_node() {
        return cancel_here(runtime, pick.target_channel_id.get(), pick.revision, input).await;
    }
    let body = ChannelClearBody {
        reason: "/node cancel".into(),
        provider: Some(pick.provider.clone()),
        idle_family: Some(vec![pick.target_channel_id.get()]),
        cancel: Some((pick.revision, input.clone())),
        discord_actor: None,
    };
    let blocked = |why| IdleBlock::new(input.channel, why);
    let channel_control::Reply(status, body, _) = channel_control::send(
        shared.pg_pool.as_ref().context("PG unavailable")?,
        &shared.token_hash,
        &input.source,
        pick.target_channel_id,
        body,
        Some(pick.operation),
        &format!("{}:cancel", pick.operation),
    )
    .await
    .map_err(blocked)?;
    if status == 409
        && let Ok(at) = serde_json::from_value::<IdleBlock>(body.clone())
    {
        return Err(at.into());
    }
    ensure!(
        status == 200 && body["cancelled"] == input.message,
        blocked("cancel_failed")
    );
    Ok(())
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
    let pool = shared.pg_pool.as_ref().context("PG unavailable")?;
    let provider = &pick.provider;
    ensure!(provider == shared.provider.as_str());
    let blocked = |why| IdleBlock::new(parent, why);
    if shared.provider == ProviderKind::Antigravity {
        ensure!(
            cutover::with_boot_channels(
                |boot| boot.is_some_and(|b| b.relay_target(parent).is_some())
            ),
            blocked("agy_registration")
        );
    }
    let mut targets = IdleTargets::default();
    targets.lock(runtime, &[parent])?;
    let default = default_home(parent).context("home unknown")?;
    let target = next.unwrap_or(&default);
    let login = channel_control::destination_login(
        pool,
        &shared.token_hash,
        target,
        &shared.provider,
        pick.target_channel_id,
        pick.operation,
    )
    .await;
    ensure!(login != Some(false), blocked("login_required"));
    let mut tx = pool.begin().await?;
    let id = &OwnerIdentity::new(provider, &parent.to_string());
    let (channels, old, home) = targets.inspect(runtime, &mut tx, parent, &default).await?;
    if home.as_ref().map_or(0, |h| h.revision) != pick.revision {
        return Ok(WriteOutcome::Conflict(home));
    }
    let old = old.as_str();
    let local = old == channel_control::local_node();
    idle_targets(&mut targets, &mut tx, runtime, &channels, old, local).await?;
    if direct && shared.provider != ProviderKind::Antigravity {
        use crate::services::chat::runtime_store::channel_prefs::{surfaces, terminal_moves};
        use crate::services::session_host::terminal_choice::Mode;
        cutover::intake_route::configured_home(provider, parent).ok_or_else(|| blocked("home"))?;
        let saved = surfaces(pool).await.map_err(anyhow::Error::msg)?;
        let moves = terminal_moves(pool).await.map_err(anyhow::Error::msg)?;
        for &(channel, ..) in &targets.rows {
            if targets.staying.contains(&channel) {
                continue;
            }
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
            let info = read
                .map_err(|_| blocked("unresolved"))?
                .ok_or_else(|| blocked("stream"))?;
            let ours = info.id.get() == channel && info.parent_id == Some(parent.into());
            ensure!(ours && info.closed, blocked("stream"));
        }
    }
    let clearing = clear(runtime, old, &mut targets, pick);
    let proofs = clearing.await.map_err(|failure| {
        let at = failure.at(parent);
        *cleared = at.partial;
        at
    })?;
    *cleared = true;
    let rows = &targets.rows;
    ensure!(proofs.len() == rows.len() && family(&mut tx, runtime, parent).await? == channels);
    for ((_, id, generation), proof) in rows.iter().zip(proofs) {
        let IdleOutcome::Cleared(host) = proof else {
            if generation.is_none() {
                let pinned = acquire_owner_in_tx(&mut tx, id, old).await?;
                ensure!(matches!(pinned, AcquireOutcome::AcquiredLocal { .. }));
            }
            continue;
        };
        if let Some(host) = host {
            let record = &host.execution;
            let at = &record.owner;
            ensure!(at.owner_node == old && at.provider == *provider);
            ensure!(
                at.channel_id == id.raw_channel_id() && at.discord_token_hash == shared.token_hash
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
            let moved = transfer_owner_in_tx(&mut tx, id, old, *generation, target).await?;
            ensure!(matches!(moved, TransferOutcome::Transferred { .. }));
        } else {
            let acquired = acquire_owner_in_tx(&mut tx, id, target).await?;
            ensure!(matches!(acquired, AcquireOutcome::AcquiredLocal { .. }));
        }
    }
    for (id, transfer) in &targets.retained {
        let live = sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT BTRIM(instance_id) FROM sessions WHERE provider=$1 AND (channel_id=$2 OR thread_channel_id=$2)
             AND COALESCE(LOWER(BTRIM(status)), '') NOT IN ('disconnected','aborted')
             AND BTRIM(instance_id)<>'' AND hosted_execution->>'state' IS DISTINCT FROM 'retired'"
        ).bind(provider).bind(id.raw_channel_id()).fetch_all(&mut *tx).await?;
        if let Some((generation, node)) = transfer {
            ensure!(live.as_slice() == std::slice::from_ref(node));
            let moved = transfer_owner_in_tx(&mut tx, id, old, *generation, node).await?;
            ensure!(matches!(moved, TransferOutcome::Transferred { .. }));
        } else if let [node] = live.as_slice() {
            let pinned = acquire_owner_in_tx(&mut tx, id, node).await?;
            ensure!(matches!(pinned, AcquireOutcome::AcquiredLocal { .. }));
        }
    }
    let outcome = homes::write_on_tx(&mut tx, id, pick.revision, pick.operation, next).await?;
    let WriteOutcome::Applied(saved) = &outcome else {
        anyhow::bail!("home conflict")
    };
    for (key, channel, generation) in rows {
        if targets.staying.contains(key) {
            continue;
        }
        let policy = id.raw_channel_id();
        let deliveries = targets.deliveries.remove(key).unwrap_or_default();
        plan::move_unstarted_on_tx(
            &mut tx,
            channel,
            policy,
            target,
            old,
            *generation,
            &deliveries,
        )
        .await?;
    }
    ensure!(targets.deliveries.is_empty());
    tx.commit().await?;
    if target != crate::services::cluster::node_registry::resolve_self_instance_id_without_config()
    {
        targets.release().await;
    }
    use crate::services::session_host::thread_host::observe_home;
    observe_home(parent, saved.revision, saved.home_instance_id.clone());
    match homes::read(pool, id).await {
        Ok(read) if read.as_ref() == Some(saved) => Ok(outcome),
        other => Ok(WriteOutcome::Conflict(other.ok().flatten())),
    }
}

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};

use crate::config::Config;
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::outbound::alert_origin::prepend_operational_alert_origin;
use crate::services::message_outbox::{
    OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx,
};

type Tx = Transaction<'static, Postgres>;
type Channel = (String, u64);

#[derive(Default)]
pub struct Sample {
    pub channels: Vec<(String, u64, bool)>,
    pub reasons: BTreeSet<String>,
    pub complete: bool,
    pub reset_baseline: bool,
    pub errors: Option<(uuid::Uuid, u64, [u64; 2])>,
}

pub fn enabled(config: &Config) -> Option<(&str, &str)> {
    let mut selected = config.workspaces.iter().filter(|(_, by)| by.ops_alerts);
    let (space, by) = selected.next()?;
    selected
        .next()
        .is_none()
        .then_some((space.as_str(), by.decision_agent.as_str()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    space: String,
    agent: String,
    channel: u64,
    provider: String,
}

async fn target(tx: &mut Tx, config: &Config) -> Result<Option<Target>> {
    let Some((space, agent)) = enabled(config) else {
        return Ok(None);
    };
    let (provider, channel) = super::agent::parent_of(&mut **tx, agent, None)
        .await
        .map_err(|_| anyhow::anyhow!("ops alert recipient unavailable"))?;
    let channel_id = channel.to_string();
    let mut bindings = config.agents.iter().flat_map(|agent| {
        let channel_id = channel_id.as_str();
        agent.channels.iter().filter_map(move |(kind, binding)| {
            (binding.channel_id().as_deref() == Some(channel_id)).then_some((&agent.id, kind))
        })
    });
    if bindings
        .next()
        .is_none_or(|(who, kind)| who.as_str() != agent || kind != provider.as_str())
        || bindings.next().is_some()
    {
        return Ok(None);
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agents WHERE btrim(discord_channel_id)=$1 OR btrim(discord_channel_cc)=$1
         OR btrim(discord_channel_cdx)=$1 OR btrim(discord_channel_alt)=$1
         OR EXISTS (SELECT 1 FROM jsonb_each_text(provider_channels) b WHERE btrim(b.value)=$1)",
    )
    .bind(&channel_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok((count == 1).then(|| Target {
        space: space.into(),
        agent: agent.into(),
        channel,
        provider,
    }))
}

impl Target {
    fn key(&self) -> String {
        crate::domain::pipeline::digest(&(&self.space, &self.agent, self.channel, &self.provider))
    }
}

pub async fn delivery_provider(
    pool: &PgPool,
    channel: &str,
    session: Option<&str>,
) -> Result<Option<String>> {
    let Some(config) = crate::config::snapshot().filter(|config| enabled(config).is_some()) else {
        return Ok(None);
    };
    let mut tx = pool.begin().await?;
    let Some(target) = target(&mut tx, &config).await? else {
        return Ok(None);
    };
    let exact = channel == format!("channel:{}", target.channel)
        && session.is_some_and(|session| {
            session.starts_with(&format!("workspace_ops:{}:", target.key()))
        })
        && crate::config::snapshot()
            .is_some_and(|current| std::sync::Arc::ptr_eq(&config, &current));
    Ok(exact.then_some(target.provider))
}

async fn lock(tx: &mut Tx, key: &str) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(key)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn get<T: serde::de::DeserializeOwned>(tx: &mut Tx, key: &str) -> Result<Option<T>> {
    let value: Option<String> = sqlx::query_scalar("SELECT value FROM kv_meta WHERE key=$1")
        .bind(key)
        .fetch_optional(&mut **tx)
        .await?;
    value
        .map(|value| serde_json::from_str(&value).map_err(Into::into))
        .transpose()
}

async fn put(tx: &mut Tx, key: &str, value: &impl Serialize) -> Result<()> {
    sqlx::query("INSERT INTO kv_meta(key,value) VALUES($1,$2) ON CONFLICT(key) DO UPDATE SET value=EXCLUDED.value")
        .bind(key)
        .bind(serde_json::to_string(value)?)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn notify(tx: &mut Tx, target: &Target, incident: &str, text: &str) -> Result<()> {
    let Some(current) = crate::config::snapshot() else {
        anyhow::bail!("ops alert setting unavailable");
    };
    if enabled(&current) != Some((target.space.as_str(), target.agent.as_str()))
        || !current.agents.iter().any(|agent| {
            agent.id == target.agent
                && agent
                    .channels
                    .get(&target.provider)
                    .and_then(|binding| binding.channel_id())
                    .as_deref()
                    == Some(target.channel.to_string().as_str())
        })
    {
        anyhow::bail!("ops alert recipient changed");
    }
    let channel = format!("channel:{}", target.channel);
    let session = format!("workspace_ops:{}:{incident}", target.key());
    enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx(
        tx,
        OutboxMessage {
            target: &channel,
            content: &prepend_operational_alert_origin(text),
            bot: UtilityBotRole::Notify.alias(),
            source: "system",
            reason_code: Some("workspace_ops_alert"),
            session_key: Some(&session),
        },
    )
    .await?;
    Ok(())
}

async fn emit(tx: &mut Tx, target: &Target, alerts: &[(String, String)]) -> Result<()> {
    let keep = if alerts.len() > 25 { 24 } else { alerts.len() };
    for (incident, body) in alerts.iter().take(keep) {
        notify(tx, target, incident, body).await?;
    }
    if keep < alerts.len() {
        let rest = &alerts[keep..];
        let session = format!("summary:{}", crate::domain::pipeline::digest(&rest));
        notify(
            tx,
            target,
            &session,
            &format!("추가 운영 알림 {}건이 있습니다.", rest.len()),
        )
        .await?;
    }
    Ok(())
}

async fn threads(tx: &mut Tx, target: &Target) -> Result<BTreeMap<Channel, String>> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT DISTINCT r.executor->>'provider', r.evidence->>'thread_id', r.executor->>'agent'
         FROM stage_runs r JOIN project_items i ON i.uid=r.item_uid
         JOIN projects p ON p.id=i.project_id
         WHERE p.workspace_id=$1 AND (p.decision_agent IS NULL OR p.decision_agent=$2)
           AND r.executor->>'type'='agent' AND r.executor->>'agent' IS NOT NULL
           AND r.executor->>'provider' IS NOT NULL AND r.evidence->>'thread_id' IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM stage_runs other
             JOIN project_items oi ON oi.uid=other.item_uid JOIN projects op ON op.id=oi.project_id
             WHERE other.evidence->>'thread_id'=r.evidence->>'thread_id'
               AND (op.workspace_id<>$1 OR (op.decision_agent IS NOT NULL AND op.decision_agent<>$2)
                    OR other.executor->>'agent' IS DISTINCT FROM r.executor->>'agent'
                    OR other.executor->>'provider' IS DISTINCT FROM r.executor->>'provider'))",
    )
    .bind(&target.space)
    .bind(&target.agent)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(provider, channel, agent)| {
            let channel = channel.parse::<u64>().ok().filter(|id| *id != 0)?;
            Some(((provider, channel), agent))
        })
        .collect())
}

pub async fn retained(pool: &PgPool, config: &Config, reset_baseline: bool) -> Result<bool> {
    if enabled(config).is_none() {
        return Ok(false);
    }
    let mut tx = pool.begin().await?;
    let Some(target) = target(&mut tx, config).await? else {
        return Ok(false);
    };
    let key = format!("workspace_ops:retained:{}", target.key());
    lock(&mut tx, &key).await?;
    let previous = get::<chrono::DateTime<chrono::Utc>>(&mut tx, &key).await?;
    let Some(since) = previous.filter(|_| !reset_baseline) else {
        let now: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *tx)
            .await?;
        put(&mut tx, &key, &now).await?;
        tx.commit().await?;
        return Ok(true);
    };
    let mut allowed: Vec<_> = threads(&mut tx, &target)
        .await?
        .into_iter()
        .filter(|(_, who)| safe_agent(config, who))
        .map(|((_, id), _)| format!("channel:{id}"))
        .collect();
    allowed.push(format!("channel:{}", target.channel));
    let (count, first, last, chosen): (i64, Option<i64>, Option<i64>, Vec<i64>) = sqlx::query_as(
        "WITH fresh AS (
           SELECT id FROM message_outbox WHERE source='retained_input_notice'
               AND created_at >= $1 AND target=ANY($2)
               AND NOT EXISTS (SELECT 1 FROM kv_meta WHERE key=$3 || ':' || message_outbox.id::text)
         ), recorded AS (
           INSERT INTO kv_meta(key,value) SELECT $3 || ':' || id::text, '1' FROM fresh
             ON CONFLICT(key) DO NOTHING RETURNING substr(key,length($3)+2)::bigint AS id
         ) SELECT COUNT(*), MIN(id), MAX(id), ARRAY(SELECT id FROM recorded ORDER BY id LIMIT 25)
           FROM recorded",
    )
    .bind(since)
    .bind(allowed)
    .bind(&key)
    .fetch_one(&mut *tx)
    .await?;
    for id in chosen.iter().take(if count > 25 { 24 } else { 25 }) {
        notify(
            &mut tx,
            &target,
            &format!("retained:{id}"),
            "전달하지 못한 사용자 입력이 보관됐습니다.",
        )
        .await?;
    }
    if count > 25 {
        let incident = format!(
            "retained:summary:{}:{}",
            first.context("first retained")?,
            last.context("last retained")?
        );
        notify(
            &mut tx,
            &target,
            &incident,
            &format!("추가 입력 미전달 안내 {}건이 있습니다.", count - 24),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

#[derive(Serialize, Deserialize)]
struct Episode {
    since: i64,
    last: i64,
    alerted: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Health {
    channels: BTreeMap<String, Episode>,
}

fn safe_agent(config: &Config, agent: &str) -> bool {
    let mut names = config.agents.iter().filter(|who| who.id == agent);
    names
        .next()
        .is_some_and(|who| !who.id.ends_with("-e2e") && !who.name.ends_with("-e2e"))
        && names.next().is_none()
}

#[derive(Default, Serialize, Deserialize)]
struct ErrorClass {
    seen: bool,
    burst: bool,
    counter: u64,
    minutes: BTreeMap<i64, u64>,
}

#[derive(Serialize, Deserialize)]
struct ErrorHistory {
    boot: uuid::Uuid,
    observed: i64,
    classes: [ErrorClass; 2],
}

async fn error_alerts(
    tx: &mut Tx,
    key: &str,
    now: i64,
    reset_baseline: bool,
    (boot, uptime, totals): (uuid::Uuid, u64, [u64; 2]),
) -> Result<Vec<(String, String)>> {
    let previous = get::<ErrorHistory>(tx, key).await?;
    let fresh = previous.is_none() || reset_baseline;
    let mut history = previous.unwrap_or(ErrorHistory {
        boot,
        observed: now,
        classes: Default::default(),
    });
    let restarted = history.boot != boot;
    let minute = now.div_euclid(60);
    let mut alerts = Vec::new();
    for (index, (state, total)) in history.classes.iter_mut().zip(totals).enumerate() {
        let delta = if fresh {
            0
        } else if restarted {
            total
        } else {
            total.saturating_sub(state.counter)
        };
        state.counter = total;
        if fresh || restarted || now.saturating_sub(history.observed) > 120 {
            state.minutes.clear();
            state.burst = false;
        }
        state.minutes.retain(|at, _| *at >= minute - 29);
        let count = state.minutes.entry(minute).or_insert(0);
        *count = count.saturating_add(delta);
        let recent = state
            .minutes
            .range(minute - 14..)
            .fold(0u64, |n, (_, v)| n.saturating_add(*v));
        let prior = state
            .minutes
            .range(..minute - 14)
            .fold(0u64, |n, (_, v)| n.saturating_add(*v));
        let full = state
            .minutes
            .first_key_value()
            .is_some_and(|(at, _)| *at <= minute - 29);
        let burst = full && recent >= 20 && recent >= prior.saturating_mul(5);
        let first = !state.seen && delta != 0;
        let crossed = burst && !state.burst && uptime >= 420;
        let class = ["resident_loop_panic", "global_active_counter"][index];
        if first || crossed {
            let body = format!(
                "서버 오류 범주가 감지됐습니다: {class} (15분 {}건).",
                recent
            );
            alerts.push((
                format!("error:{key}:{class}:{now}"),
                crate::utils::redact::redact_known_secrets(&body),
            ));
        }
        state.seen |= delta != 0;
        state.burst = burst && uptime >= 420;
    }
    history.boot = boot;
    history.observed = now;
    put(tx, key, &history).await?;
    Ok(alerts)
}

pub async fn local(pool: &PgPool, config: &Config, node: &str, sample: Sample) -> Result<bool> {
    if enabled(config).is_none() || node.is_empty() {
        return Ok(false);
    }
    let mut tx = pool.begin().await?;
    let Some(target) = target(&mut tx, config).await? else {
        return Ok(false);
    };
    let key = format!("workspace_ops:health:{}", target.key());
    lock(&mut tx, &key).await?;
    let mut health: Health = get(&mut tx, &key).await?.unwrap_or_default();
    if sample.reset_baseline {
        health.channels.retain(|_, episode| episode.alerted);
    }
    let reasons_key = format!("{key}:reasons:{}", crate::domain::pipeline::digest(&node));
    let previous = get::<Option<BTreeSet<String>>>(&mut tx, &reasons_key)
        .await?
        .flatten();
    let allowed = threads(&mut tx, &target).await?;
    let now = chrono::Utc::now().timestamp();
    let mut alerts = Vec::new();
    let mut observed = BTreeMap::<Channel, bool>::new();
    for (provider, channel, stalled) in sample.channels {
        observed
            .entry((provider, channel))
            .and_modify(|prior| *prior |= stalled)
            .or_insert(stalled);
    }
    for ((provider, channel), stalled) in observed {
        if channel == target.channel
            || !allowed
                .get(&(provider.clone(), channel))
                .is_some_and(|who| safe_agent(config, who))
        {
            continue;
        }
        let owns: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM intake_session_owners WHERE provider=$1
               AND raw_channel_id=$2 AND status='active' AND owner_instance_id=$3 FOR SHARE)",
        )
        .bind(&provider)
        .bind(channel.to_string())
        .bind(node)
        .fetch_one(&mut *tx)
        .await?;
        if !owns {
            continue;
        }
        let id = format!("{provider}:{channel}");
        if !stalled {
            health.channels.remove(&id);
            continue;
        }
        let episode = health.channels.entry(id.clone()).or_insert(Episode {
            since: now,
            last: now,
            alerted: false,
        });
        if !episode.alerted && (sample.reset_baseline || now.saturating_sub(episode.last) > 120) {
            episode.since = now;
        }
        episode.last = now;
        if !episode.alerted && now.saturating_sub(episode.since) >= 300 {
            alerts.push((
                format!("stall:{id}:{}", episode.since),
                "작업 공간의 실행 스레드가 5분 이상 막혀 있습니다.".into(),
            ));
            episode.alerted = true;
        }
    }
    if sample.complete {
        if let Some(previous) = previous.filter(|_| !sample.reset_baseline) {
            for reason in sample.reasons.difference(&previous) {
                alerts.push((
                    format!(
                        "health:{}:{reason}:{now}",
                        crate::domain::pipeline::digest(&node)
                    ),
                    format!("서버 상태에 새 주의 항목이 있습니다: {reason}"),
                ));
            }
        }
        put(&mut tx, &reasons_key, &sample.reasons).await?;
    } else if sample.reset_baseline {
        put(&mut tx, &reasons_key, &Option::<BTreeSet<String>>::None).await?;
    }
    if let Some(counts) = sample.errors {
        let errors_key = format!("{key}:errors:{}", crate::domain::pipeline::digest(&node));
        alerts
            .extend(error_alerts(&mut tx, &errors_key, now, sample.reset_baseline, counts).await?);
    }
    put(&mut tx, &key, &health).await?;
    emit(&mut tx, &target, &alerts).await?;
    tx.commit().await?;
    Ok(true)
}

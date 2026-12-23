use adk_discord::services::discord::a2ui::Surface;
use axum::http::StatusCode as Code;
use poise::serenity_prelude::{
    ChannelId, ComponentInteraction, ComponentInteractionDataKind as Kind, Context,
    EditInteractionResponse, Http, MessageId,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::{Arc, atomic::Ordering};

use super::{
    Data, Error, SharedData,
    http::{dispatch_channel_card, dispatch_channel_edit},
    session_runtime,
    shared_state::health_ports::RuntimeHealth,
};
use crate::services::{
    channel_roles::config_projection::{
        binding_provider, channel_a2ui_enabled, find_channel_binding,
    },
    provider::ProviderKind,
    session_forwarding::encode_path_segment,
};

#[cfg(test)]
mod tests;

fn binding(id: ChannelId) -> Option<(String, ProviderKind)> {
    if !channel_a2ui_enabled(id, None) {
        return None;
    }
    let cfg = crate::config::runtime_config_optional()?;
    let (agent, key, ch) = find_channel_binding(&cfg, id, None)?;
    Some((agent.id.clone(), binding_provider(agent, key, ch)?))
}

async fn logical(registry: &impl RuntimeHealth, id: ChannelId) -> Option<ChannelId> {
    if let Some(parent) = session_runtime::known_thread_parent(id) {
        return Some(parent.into());
    }
    if find_channel_binding(&crate::config::runtime_config_optional()?, id, None).is_some() {
        return Some(id);
    }
    for (_, shared) in registry.unbound_runtime_snapshot().await.entries {
        if let Some(http) = shared.serenity_http_or_token_fallback()
            && let Ok(Some(parent)) = session_runtime::checked_thread_parent(&http, id).await
        {
            return Some(parent);
        }
    }
    None
}

pub(crate) async fn post(
    registry: &impl RuntimeHealth,
    pool: &PgPool,
    id: ChannelId,
    card: &Value,
) -> Result<Value, Code> {
    let parent = logical(registry, id).await.ok_or(Code::FORBIDDEN)?;
    let (agent, provider) = binding(parent).ok_or(Code::FORBIDDEN)?;
    let http = registry
        .shared_for_provider_on_channel(&provider, parent)
        .await
        .and_then(|s| s.serenity_http_or_token_fallback())
        .ok_or(Code::SERVICE_UNAVAILABLE)?;
    let target = (agent.as_str(), provider.as_str());
    publish(pool, &http, (id, parent), target, card).await
}

async fn publish(
    pool: &PgPool,
    http: &Http,
    (id, parent): (ChannelId, ChannelId),
    (agent, provider): (&str, &str),
    card: &Value,
) -> Result<Value, Code> {
    let surface = Surface::publication(card).map_err(|_| Code::BAD_REQUEST)?;
    let token = uuid::Uuid::new_v4().simple().to_string();
    let mut ids = Vec::new();
    let send = async |body: Value| {
        dispatch_channel_card(http, id, &body)
            .await
            .map_err(|_| Code::BAD_GATEWAY)
    };
    let rendered = surface.card(&token, 0, false);
    let fallback = rendered.is_err();
    match rendered {
        Ok(rendered) => {
            let message = send(json!(rendered.message)).await?;
            if !rendered.controls.is_empty() {
                let insert = sqlx::query("INSERT INTO discord_chat_cards
                    (card_token,channel_id,parent_channel_id,agent_id,provider,card_message_id,snapshot,expires_at)
                    VALUES($1,$2,$3,$4,$5,$6,$7,now()+interval '24 hours')")
                    .bind(&token).bind(id.get() as i64).bind((parent!=id).then_some(parent.get() as i64))
                    .bind(agent).bind(provider).bind(message.id.get() as i64).bind(surface.snapshot());
                if insert.execute(pool).await.is_err() {
                    if let Ok(closed) = surface.card(&token, 0, true) {
                        let _ = dispatch_channel_edit(http, id, message.id, closed.message).await;
                    }
                    return Err(Code::SERVICE_UNAVAILABLE);
                }
            }
            ids.push(message.id.to_string());
        }
        Err(_) => {
            for content in surface.fallback().map_err(|_| Code::BAD_REQUEST)? {
                let body = json!({"content":content,"allowed_mentions":{"parse":[]}});
                ids.push(send(body).await?.id.to_string());
            }
            if ids.is_empty() {
                return Err(Code::BAD_REQUEST);
            }
        }
    }
    Ok(json!({"ok":true,"message_ids":ids,"fallback":fallback}))
}

async fn accept<'a>(
    pool: &PgPool,
    i: &'a ComponentInteraction,
    provider: &str,
    enabled: impl FnOnce(u64, &str) -> bool,
) -> Result<Option<&'a str>, Error> {
    let fields: Vec<_> = i.data.custom_id.split(':').collect();
    let ["a2c", token, rev, index] = fields.as_slice() else {
        return Ok(None);
    };
    let values = match &i.data.kind {
        Kind::Button => None,
        Kind::StringSelect { values } => Some(values.as_slice()),
        _ => return Ok(None),
    };
    let (Ok(revision), Ok(index)) = (rev.parse::<i64>(), index.parse()) else {
        return Ok(None);
    };
    let user = i64::try_from(i.user.id.get())?;
    let channel = i64::try_from(i.channel_id.get())?;
    let row = sqlx::query_as::<_, (String, i64, Value)>(
        "SELECT agent_id,COALESCE(parent_channel_id,channel_id),snapshot
        FROM discord_chat_cards WHERE card_token=$1 AND revision=$2 AND status='active'
        AND expires_at>now() AND delivery_state IN ('idle','confirmed')",
    )
    .bind(token)
    .bind(revision)
    .fetch_optional(pool)
    .await?;
    let allowed = row.filter(|(agent, parent, _)| enabled(*parent as u64, agent));
    let Some((_, _, snapshot)) = allowed else {
        return Ok(None);
    };
    let mut surface = Surface::publication(&snapshot)?;
    let Ok((action, close)) = surface.activate(index, values) else {
        return Ok(None);
    };
    let payload = action.map(|action| {
        json!({
            "origin_id":format!("a2ui:{token}:r{}:{index}",revision+1),
            "text":action.to_string(),"channel_id":channel.to_string(),"provider":provider,
            "author_discord_user_id":user.to_string(),"source":"a2ui_card","oneShot":close
        })
    });
    let won = sqlx::query(
        "UPDATE discord_chat_cards SET revision=revision+1,snapshot=$6,
        pending_origin=$7::jsonb->>'origin_id',pending_user_id=$8,pending_payload=$7,
        delivery_state=CASE WHEN $7 IS NULL THEN 'idle' ELSE 'pending' END
        WHERE card_token=$1 AND channel_id=$2 AND card_message_id=$3 AND provider=$4 AND revision=$5
        AND displayed_revision=revision AND status='active' AND expires_at>clock_timestamp()
        AND delivery_state IN ('idle','confirmed')",
    )
    .bind(token)
    .bind(channel)
    .bind(i.message.id.get() as i64)
    .bind(provider)
    .bind(revision)
    .bind(surface.snapshot())
    .bind(payload)
    .bind(user)
    .execute(pool)
    .await?;
    Ok((won.rows_affected() == 1).then_some(*token))
}

#[derive(sqlx::FromRow)]
struct Card {
    agent_id: String,
    channel_id: i64,
    card_message_id: i64,
    revision: i64,
    snapshot: Value,
    closed: bool,
    pending: Option<Value>,
}

async fn resume(pool: &PgPool, http: &Http, token: &str) -> Result<(), Error> {
    let card = sqlx::query_as::<_, Card>("SELECT agent_id,channel_id,card_message_id,revision,snapshot,
        status='closed' AS closed,CASE WHEN delivery_state='pending' THEN pending_payload END AS pending
        FROM discord_chat_cards WHERE card_token=$1 AND delivery_state!='unknown'
        AND displayed_revision<revision AND expires_at>now()")
        .bind(token).fetch_optional(pool).await?;
    let Some(mut card) = card else { return Ok(()) };
    if let Some(body) = &card.pending {
        let agent = encode_path_segment(&card.agent_id);
        let path = format!("/api/agents/{agent}/turn/deliver");
        let result = super::internal_api::post_card_input(&path, body).await?;
        let state = match result["delivery"].as_str().or(result["error"].as_str()) {
            Some("started" | "queued" | "injected") => "confirmed",
            Some("unconfirmed" | "admission_unknown") => "unknown",
            _ => return Err("card delivery pending".into()),
        };
        card.closed = state == "confirmed" && body["oneShot"] == true;
        let updated = sqlx::query(
            "UPDATE discord_chat_cards SET delivery_state=$3,
            status=CASE WHEN $4 THEN 'closed' ELSE 'active' END
            WHERE card_token=$1 AND revision=$2 AND delivery_state='pending'",
        )
        .bind(token)
        .bind(card.revision)
        .bind(state)
        .bind(card.closed)
        .execute(pool)
        .await?;
        if state == "unknown" {
            return Err("card delivery unconfirmed".into());
        }
        if updated.rows_affected() == 0 {
            return Ok(());
        }
    }
    if let Err(error) = project(pool, http, token, card).await {
        tracing::warn!(%error,"card edit deferred");
    }
    Ok(())
}

async fn project(pool: &PgPool, http: &Http, token: &str, card: Card) -> Result<(), Error> {
    let surface = Surface::publication(&card.snapshot)?;
    let body = surface.card(token, card.revision, card.closed)?.message;
    let id = ChannelId::new(card.channel_id as u64);
    let message = MessageId::new(card.card_message_id as u64);
    let sql = match dispatch_channel_edit(http, id, message, body).await {
        Ok(_) => "UPDATE discord_chat_cards SET displayed_revision=$2 WHERE card_token=$1",
        Err(e) if matches!(super::decision_forums::status(&e), Some(403 | 404)) => {
            "UPDATE discord_chat_cards SET status='closed',expires_at=now() WHERE card_token=$1 AND revision=$2"
        }
        Err(e) => return Err(e.into()),
    };
    let update = sqlx::query(sql).bind(token).bind(card.revision);
    update.execute(pool).await?;
    Ok(())
}

pub(super) fn recover(shared: &Arc<SharedData>, registry: &Arc<impl RuntimeHealth>) {
    let (shared, registry) = (Arc::downgrade(shared), Arc::downgrade(registry));
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            tick.tick().await;
            let (Some(s), Some(r)) = (shared.upgrade(), registry.upgrade()) else {
                break;
            };
            let (Some(pool), Some(ctx)) = (&s.pg_pool, s.http.cached_serenity_ctx.get()) else {
                break;
            };
            if !s.restart.reconcile_done.load(Ordering::Acquire) {
                continue;
            }
            let rows = sqlx::query_as::<_, (String, i64)>(
                "SELECT card_token,COALESCE(parent_channel_id,channel_id)
                FROM discord_chat_cards WHERE provider=$1 AND expires_at>now()
                AND delivery_state!='unknown' AND displayed_revision<revision",
            )
            .bind(s.provider.as_str())
            .fetch_all(pool)
            .await;
            let Ok(rows) = rows else {
                tracing::warn!("card recovery query failed");
                continue;
            };
            for (token, parent) in rows {
                let id = ChannelId::new(parent as u64);
                if channel_a2ui_enabled(id, None)
                    && r.shared_for_provider_on_channel(&s.provider, id)
                        .await
                        .is_some_and(|bot| Arc::ptr_eq(&s, &bot))
                    && let Err(error) = resume(pool, &ctx.http, &token).await
                {
                    tracing::warn!(%error,"card recovery deferred");
                }
            }
        }
    });
}

async fn select(http: &Http, i: &ComponentInteraction, data: &Data) -> Result<bool, Error> {
    let user = i.user.id.get();
    let s = data.shared.settings.read().await;
    if i.user.bot || !s.allows_human_input(user) {
        return Ok(false);
    }
    drop(s);
    let pool = data.shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    let enabled = |id: u64, agent: &str| {
        binding(id.into()).is_some_and(|(a, p)| a == agent && p == data.provider)
    };
    let Some(token) = accept(pool, i, data.provider.as_str(), enabled).await? else {
        return Ok(false);
    };
    resume(pool, http, token).await?;
    Ok(true)
}

pub(super) async fn component(
    ctx: &Context,
    i: &ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    if !i.data.custom_id.starts_with("a2c:") {
        return Ok(false);
    }
    i.defer_ephemeral(ctx).await?;
    let answer = match select(&ctx.http, i, data).await {
        Ok(true) => "선택을 기록했습니다.",
        Ok(false) => "현재 이 선택을 받을 수 없습니다.",
        Err(error) => {
            tracing::warn!(%error,"card action unconfirmed");
            "전달 여부를 확인할 수 없습니다."
        }
    };
    i.edit_response(ctx, EditInteractionResponse::new().content(answer))
        .await?;
    Ok(true)
}

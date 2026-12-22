use adk_discord::services::discord::a2ui::Surface;
use discord::{
    ChannelId,
    http::{LightMethod, Request, Route},
};
use poise::serenity_prelude as discord;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;

use super::{
    Data, Error, SharedData, agentdesk_config::channel_a2ui_enabled, health, session_runtime,
};
use crate::services::{
    channel_roles::config_projection, provider::ProviderKind, session_forwarding,
};

#[cfg(test)]
mod tests;

fn binding(logical: ChannelId) -> Option<(String, ProviderKind)> {
    if !channel_a2ui_enabled(logical, None) {
        return None;
    }
    let config = crate::config::runtime_config_optional()?;
    let (agent, key, channel) = config_projection::find_channel_binding(&config, logical, None)?;
    Some((
        agent.id.clone(),
        config_projection::binding_provider(agent, key, channel)?,
    ))
}

async fn logical_channel(registry: &health::HealthRegistry, id: ChannelId) -> Option<ChannelId> {
    if let Some(parent) = session_runtime::known_thread_parent(id) {
        return Some(ChannelId::new(parent));
    }
    if binding(id).is_some() {
        return Some(id);
    }
    for shared in registry.provider_runtimes().await {
        if let Some(ctx) = shared.http.cached_serenity_ctx.get()
            && let Ok(Some(parent)) = session_runtime::checked_thread_parent(&ctx.http, id).await
        {
            return Some(parent);
        }
    }
    None
}

fn render(
    surface: &Surface,
    token: &str,
    revision: i64,
    closed: bool,
) -> Result<(Value, bool), Error> {
    let mut index = 0;
    let rendered = surface.render(|_| {
        let id = format!("a2c:{token}:{revision}:{index}");
        index += 1;
        id
    })?;
    let mut body = serde_json::to_value(rendered.message)?;
    fn disable(component: &mut Value) {
        if component.get("custom_id").is_some() {
            component["disabled"] = json!(true);
        }
        if let Some(button) = component.get_mut("accessory") {
            disable(button);
        }
        if let Some(children) = component
            .get_mut("components")
            .and_then(Value::as_array_mut)
        {
            for child in children {
                disable(child);
            }
        }
    }
    if closed {
        disable(&mut body);
    }
    Ok((body, index > 0))
}

pub(crate) async fn post(
    registry: &health::HealthRegistry,
    pool: &PgPool,
    channel_id: ChannelId,
    envelope: &Value,
) -> Result<Value, axum::http::StatusCode> {
    use axum::http::StatusCode as Code;
    let logical = logical_channel(registry, channel_id)
        .await
        .ok_or(Code::FORBIDDEN)?;
    let (agent, provider) = binding(logical).ok_or(Code::FORBIDDEN)?;
    let shared = registry
        .shared_for_provider_on_channel(&provider, logical)
        .await
        .ok_or(Code::SERVICE_UNAVAILABLE)?;
    if shared.provider != provider {
        return Err(Code::SERVICE_UNAVAILABLE);
    }
    let ctx = shared
        .http
        .cached_serenity_ctx
        .get()
        .ok_or(Code::SERVICE_UNAVAILABLE)?;
    let token = uuid::Uuid::new_v4().simple().to_string();
    publish(
        pool,
        &ctx.http,
        (channel_id, logical),
        (&agent, provider.as_str()),
        &token,
        envelope,
    )
    .await
}

async fn publish(
    pool: &PgPool,
    http: &discord::Http,
    (channel_id, logical): (ChannelId, ChannelId),
    (agent, provider): (&str, &str),
    token: &str,
    envelope: &Value,
) -> Result<Value, axum::http::StatusCode> {
    use axum::http::StatusCode as Code;
    let surface = Surface::publication(envelope).map_err(|_| Code::BAD_REQUEST)?;
    let (messages, interactive, fallback) = match render(&surface, token, 0, false) {
        Ok((message, active)) => (vec![message], active, false),
        Err(_) => {
            let chunks = surface.fallback().map_err(|_| Code::BAD_REQUEST)?;
            if chunks.is_empty() {
                return Err(Code::BAD_REQUEST);
            }
            (
                chunks
                    .into_iter()
                    .map(|s| json!({"content":s,"allowed_mentions":{"parse":[]}}))
                    .collect(),
                false,
                true,
            )
        }
    };
    let mut ids = Vec::new();
    for body in messages {
        let request = Request::new(Route::ChannelMessages { channel_id }, LightMethod::Post)
            .body(Some(body.to_string().into_bytes()));
        let posted = http
            .fire::<Value>(request)
            .await
            .map_err(|_| Code::BAD_GATEWAY)?;
        let id = posted["id"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or(Code::BAD_GATEWAY)?;
        if interactive {
            let result = sqlx::query(
                "INSERT INTO discord_chat_cards
                 (card_token,channel_id,parent_channel_id,agent_id,provider,card_message_id,snapshot,expires_at)
                 VALUES($1,$2,$3,$4,$5,$6,$7,now()+interval '24 hours')",
            )
            .bind(token)
            .bind(channel_id.get() as i64)
            .bind((logical!=channel_id).then_some(logical.get() as i64))
            .bind(agent)
            .bind(provider)
            .bind(id)
            .bind(surface.snapshot())
            .execute(pool).await;
            if result.is_err() {
                let _ = http
                    .delete_message(channel_id, discord::MessageId::new(id as u64), None)
                    .await;
                return Err(Code::SERVICE_UNAVAILABLE);
            }
        }
        ids.push(id.to_string());
    }
    Ok(json!({"ok":true,"message_ids":ids,"fallback":fallback}))
}

struct Click<'a> {
    token: &'a str,
    revision: i64,
    index: usize,
    channel: i64,
    message: i64,
    user: i64,
    provider: &'a str,
    values: Option<&'a [String]>,
}

async fn accept(
    pool: &PgPool,
    c: &Click<'_>,
    authorized: bool,
    enabled: impl FnOnce(u64, &str) -> bool,
) -> Result<bool, Error> {
    if !authorized {
        return Ok(false);
    }
    let Some((agent, logical, snapshot)) = sqlx::query_as::<_, (String, i64, Value)>(
        "SELECT agent_id,COALESCE(parent_channel_id,channel_id),snapshot FROM discord_chat_cards
         WHERE card_token=$1 AND channel_id=$2 AND card_message_id=$3 AND provider=$4
         AND revision=$5 AND status='active' AND expires_at>now()",
    )
    .bind(c.token)
    .bind(c.channel)
    .bind(c.message)
    .bind(c.provider)
    .bind(c.revision)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(false);
    };
    if !enabled(logical as u64, &agent) {
        return Ok(false);
    }
    let mut surface = Surface::publication(&snapshot)?;
    let (action, close) = surface.activate(c.index, c.values)?;
    let origin = format!("a2ui:{}:r{}:{}", c.token, c.revision + 1, c.index);
    let payload = action.map(|action| {
        json!({
            "text":action.to_string(),
            "channel_id":c.channel.to_string(),
            "provider":c.provider,
            "author_discord_user_id":c.user.to_string(),
            "source":"a2ui_card",
            "origin_id":origin,
            "oneShot":close
        })
    });
    let won = sqlx::query(
        "UPDATE discord_chat_cards SET revision=revision+1, snapshot=$6,
        pending_origin=$7,pending_user_id=$8,pending_payload=$9,delivery_state=CASE WHEN $7 IS NULL THEN 'idle' ELSE 'pending' END
        WHERE card_token=$1 AND channel_id=$2 AND card_message_id=$3 AND provider=$4 AND revision=$5
        AND displayed_revision=revision AND status='active' AND expires_at>clock_timestamp()
        AND delivery_state IN ('idle','confirmed') AND agent_id=$10",
    )
    .bind(c.token)
    .bind(c.channel)
    .bind(c.message)
    .bind(c.provider)
    .bind(c.revision)
    .bind(surface.snapshot())
    .bind(payload.as_ref().map(|_|origin))
    .bind(c.user)
    .bind(payload)
    .bind(agent)
    .execute(pool).await?;
    Ok(won.rows_affected() == 1)
}

async fn pending(pool: &PgPool, token: &str) -> Result<Option<(String, Value)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT agent_id,pending_payload FROM discord_chat_cards
        WHERE card_token=$1 AND delivery_state='pending'",
    )
    .bind(token)
    .fetch_optional(pool)
    .await
}

pub(crate) async fn take_pending(
    pool: &PgPool,
    token: &str,
    body: &Value,
) -> Result<bool, sqlx::Error> {
    let won = sqlx::query(
        "UPDATE discord_chat_cards SET delivery_state='unknown'
        WHERE card_token=$1 AND delivery_state='pending' AND pending_payload=$2",
    )
    .bind(token)
    .bind(body)
    .execute(pool)
    .await?;
    Ok(won.rows_affected() == 1)
}

async fn confirm(
    pool: &PgPool,
    token: &str,
    body: &Value,
    result: &Value,
) -> Result<bool, sqlx::Error> {
    if !matches!(
        result["delivery"].as_str(),
        Some("started" | "queued" | "injected")
    ) {
        return Ok(false);
    }
    let updated = sqlx::query(
        "UPDATE discord_chat_cards SET delivery_state='confirmed',
        status=CASE WHEN $3 THEN 'closed' ELSE 'active' END
        WHERE card_token=$1 AND pending_origin=$2 AND delivery_state='unknown'",
    )
    .bind(token)
    .bind(body["origin_id"].as_str())
    .bind(body["oneShot"] == true)
    .execute(pool)
    .await?;
    Ok(updated.rows_affected() == 1)
}

async fn project<F: std::future::Future<Output = Result<(), Error>>>(
    pool: &PgPool,
    token: &str,
    edit: impl FnOnce(ChannelId, discord::MessageId, Value) -> F,
) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query_as::<_, (i64, i64, Value, i64, bool)>(
        "SELECT channel_id,card_message_id,snapshot,revision,status='closed'
        FROM discord_chat_cards WHERE card_token=$1 AND displayed_revision<revision
        AND delivery_state IN ('confirmed','idle') FOR UPDATE SKIP LOCKED",
    )
    .bind(token)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((channel, message, snapshot, revision, closed)) = row {
        let (body, _) = render(&Surface::publication(&snapshot)?, token, revision, closed)?;
        edit(
            ChannelId::new(channel as u64),
            discord::MessageId::new(message as u64),
            body,
        )
        .await?;
        sqlx::query(
            "UPDATE discord_chat_cards SET displayed_revision=revision WHERE card_token=$1",
        )
        .bind(token)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn resume(pool: &PgPool, http: &discord::Http, token: &str) -> Result<(), Error> {
    if let Some((agent, body)) = pending(pool, token).await? {
        let path = format!(
            "/api/agents/{}/turn/deliver",
            session_forwarding::encode_path_segment(&agent)
        );
        let result = super::internal_api::post_card_input(&path, &body).await?;
        if !confirm(pool, token, &body, &result).await? {
            return Err("unconfirmed card delivery".into());
        }
    }
    project(pool, token, |channel_id, message_id, body| async move {
        let request = Request::new(
            Route::ChannelMessage {
                channel_id,
                message_id,
            },
            LightMethod::Patch,
        )
        .body(Some(body.to_string().into_bytes()));
        http.fire::<Value>(request).await?;
        Ok(())
    })
    .await
}

pub(super) fn recover(
    shared: &Arc<SharedData>,
    registry: &Arc<health::HealthRegistry>,
    provider: ProviderKind,
) {
    let (shared, registry) = (Arc::downgrade(shared), Arc::downgrade(registry));
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            tick.tick().await;
            let (Some(shared), Some(registry)) = (shared.upgrade(), registry.upgrade()) else {
                break;
            };
            let (Some(pool), Some(ctx)) = (&shared.pg_pool, shared.http.cached_serenity_ctx.get())
            else {
                break;
            };
            if !shared
                .restart
                .reconcile_done
                .load(std::sync::atomic::Ordering::Acquire)
            {
                continue;
            }
            let rows = sqlx::query_as::<_, (String, i64)>(
                "SELECT card_token,COALESCE(parent_channel_id,channel_id) FROM discord_chat_cards
                 WHERE provider=$1 AND (delivery_state='pending'
                    OR (delivery_state IN ('confirmed','idle') AND displayed_revision<revision))",
            )
            .bind(provider.as_str())
            .fetch_all(pool)
            .await;
            let Ok(rows) = rows else {
                tracing::warn!("chat card recovery query failed");
                continue;
            };
            for (token, logical) in rows {
                let id = ChannelId::new(logical as u64);
                if channel_a2ui_enabled(id, None)
                    && registry
                        .shared_for_provider_on_channel(&provider, id)
                        .await
                        .is_some_and(|s| Arc::ptr_eq(&s, &shared))
                    && let Err(error) = resume(pool, &ctx.http, &token).await
                {
                    tracing::warn!(%error,"chat card recovery deferred");
                }
            }
        }
    });
}

async fn select(
    ctx: &discord::Context,
    interaction: &discord::ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    use discord::ComponentInteractionDataKind;
    if interaction.user.bot {
        return Ok(false);
    }
    let user = interaction.user.id.get();
    let settings = data.shared.settings.read().await;
    let authorized = health::turn_deliver::author_allowed_for_human_input(
        settings.owner_user_id,
        &settings.allowed_user_ids,
        user,
    );
    drop(settings);
    let fields: Vec<_> = interaction.data.custom_id.split(':').collect();
    let ["a2c", token, rev, index] = fields.as_slice() else {
        return Ok(false);
    };
    if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(false);
    }
    let values = match &interaction.data.kind {
        ComponentInteractionDataKind::Button => None,
        ComponentInteractionDataKind::StringSelect { values } => Some(values.as_slice()),
        _ => return Ok(false),
    };
    let click = Click {
        token,
        revision: rev.parse()?,
        index: index.parse()?,
        channel: interaction.channel_id.get().try_into()?,
        message: interaction.message.id.get().try_into()?,
        user: user.try_into()?,
        provider: data.provider.as_str(),
        values,
    };
    let pool = data.shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    if !accept(pool, &click, authorized, |logical, agent| {
        binding(ChannelId::new(logical))
            .is_some_and(|(id, provider)| id == agent && provider == data.provider)
    })
    .await?
    {
        return Ok(false);
    }
    resume(pool, &ctx.http, token).await?;
    Ok(true)
}

pub(super) async fn component(
    ctx: &discord::Context,
    interaction: &discord::ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    if !interaction.data.custom_id.starts_with("a2c:") {
        return Ok(false);
    }
    interaction.defer_ephemeral(ctx).await?;
    let answer = match select(ctx, interaction, data).await {
        Ok(true) => "선택을 기록했습니다.",
        Ok(false) => "현재 이 선택을 받을 수 없습니다.",
        Err(error) => {
            tracing::warn!(%error,"card action unconfirmed");
            "전달 여부를 확인할 수 없습니다."
        }
    };
    interaction
        .edit_response(ctx, discord::EditInteractionResponse::new().content(answer))
        .await?;
    Ok(true)
}

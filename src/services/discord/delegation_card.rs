use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use crate::services::chat::outbound::channel::turn_io;

use poise::serenity_prelude as serenity;
use serde_json::Value;

use super::status::HealthRegistry;
use super::{Data, Error};
use super::{
    http,
    outbound::{manual_delivery::folded_item, send_gate},
};
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::message_split::{
    byte_index_at_discord_message_units as unit_end, discord_message_units as units,
};
use crate::services::agents::delegation::{
    Actor, CARD_TEXT_LIMIT, Click, Delegation, DelegationControl, DelegationOrigin, RequestStage,
    card_status, click_reply, parse_click, recorded_request, request_stage, request_stage_label,
};
use serde_json::json;

const BODY_UNITS: usize = CARD_TEXT_LIMIT - 24;
const FOLD_RESERVE: usize = 256;

fn fit(text: &str, limit: usize, url: &str) -> String {
    if units(text) <= limit {
        return text.to_owned();
    }
    let link = format!("…\n[작업 보기]({url})");
    let end = unit_end(text, limit.saturating_sub(units(&link)));
    format!("{}{link}", &text[..end])
}

fn card(origin: &DelegationOrigin, worker: u64, state: &Value) -> Value {
    let start = state["start"].as_i64().unwrap_or_default();
    let done = state["done"].as_i64();
    let elapsed = match (done, state["next_check_at_ms"].as_i64()) {
        (None, Some(at)) if state["overdue"] == true => format!("<t:{}:R> 만료", at / 1000),
        (None, _) => format!("<t:{start}:R> 시작"),
        (Some(end), _) => {
            let seconds = (end - start).max(0);
            format!("{}분 {}초", seconds / 60, seconds % 60)
        }
    };
    let (label, color, default_action) = card_status(state);
    let stage = request_stage_label(state);
    let label = if stage == label {
        label.to_owned()
    } else {
        format!("{stage} · {label}")
    };
    let title = state["title"].as_str().unwrap_or_default();
    let mut text = format!(
        "### {title}\n<#{}> → <#{worker}>\n**{label}** · {elapsed}",
        origin.requester_channel
    );
    let guild = state["card"]["guild"].as_u64().unwrap_or_default();
    let success = state["phase"] == "success" && state["mixed"] != true;
    let task = format!("https://discord.com/channels/{guild}/{worker}");
    let mut url = task.clone();
    if success && let Some(id) = state["answer"].as_u64() {
        url.push_str(&format!("/{id}"));
    }
    let output = |key: &str| {
        state[key]
            .as_str()
            .filter(|s| state["mixed"] != true && !s.is_empty())
    };
    let request = state["request"].as_str().unwrap_or_default();
    let preview = output("preview").unwrap_or_default();
    let result = output("result").unwrap_or_default();
    let (reason, answer) = match state["phase"].as_str() {
        Some("failed" | "cancelled" | "retained") => (result, ""),
        _ => ("", result),
    };
    let until = state["user_stopped_at"]
        .as_str()
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.timestamp() + 86400)
        .filter(|_| state["user_released_at"].is_null() && state["phase"] != "success");
    if let Some(until) = until {
        text.push_str(&format!(
            "\n사용자가 멈췄어요. 자동 위임을 다시 받을 수 있는 시각: <t:{until}:F>."
        ));
    }
    let room = BODY_UNITS.saturating_sub(units(&text) + units(preview) + 8);
    let visible =
        room.saturating_sub(units(request).min(FOLD_RESERVE) + units(answer).min(FOLD_RESERVE));
    let action = fit(
        output("action").unwrap_or(default_action),
        visible - units(reason).min(visible / 2),
        &task,
    );
    let reason_limit = visible.saturating_sub(units(&action));
    if !reason.is_empty() && units(reason) <= reason_limit + units(preview) {
        text.push_str(&format!("\n{reason}"));
    } else {
        if !reason.is_empty() {
            text.push_str(&format!("\n{}", fit(reason, reason_limit, &task)));
        }
        for line in preview.lines().take(2) {
            text.push_str(&format!("\n> {line}"));
        }
    }
    text.push_str(&format!("\n{action}"));
    let room = BODY_UNITS.saturating_sub(units(&text));
    let request = fit(request, room - units(answer).min(room / 2), &task);
    let answer = fit(answer, room.saturating_sub(units(&request)), &url);
    let mut parts = Vec::new();
    let items: Vec<_> = [("맡긴 내용", request), ("작업 결과", answer)]
        .into_iter()
        .filter(|(_, body)| !body.is_empty())
        .map(|(label, body)| folded_item(label, json!({"type":10,"content":body})))
        .collect();
    if !items.is_empty() {
        parts.push(json!({"type":24,"items":items}));
    }
    let mut buttons = vec![
        json!({"type":2,"style":5,"label":if success{"전체 답 보기"}else{"작업 보기"},"url":url}),
    ];
    if until.is_some() {
        buttons.push(json!({"type":2,"style":1,"label":"지금 다시 시작","custom_id":Click::Restart.custom_id(origin)}));
    } else if done.is_none() && state["user_stopped_at"].is_null() {
        buttons.push(
            json!({"type":2,"style":4,"label":"중단","custom_id":Click::Stop.custom_id(origin)}),
        );
    }
    parts.push(json!({"type":1,"components":buttons}));
    json!(super::status_panel_orphan_store::subagent_message(
        &text, color, parts
    ))
}

pub async fn accept_card(
    pool: &sqlx::PgPool,
    registry: &HealthRegistry,
    delegation: &Delegation,
    worker: u64,
    existing: Option<String>,
    parent: Option<u64>,
) -> Result<String, String> {
    if let Some(id) = existing {
        return Ok(id);
    }
    let state = recorded_request(pool, &delegation.origin, worker).await?;
    let address = post_accept_card(registry, delegation, worker, state, parent).await?;
    crate::services::agents::delegation::keep_accept_card(
        pool,
        &delegation.origin,
        address.clone(),
    )
    .await?;
    Ok(address["id"].as_str().unwrap_or_default().to_owned())
}

pub async fn post_accept_card(
    registry: &HealthRegistry,
    delegation: &Delegation,
    worker: u64,
    mut state: Value,
    parent: Option<u64>,
) -> Result<Value, String> {
    use sha2::{Digest, Sha256};
    let origin = &delegation.origin;
    let raw = origin.requester_channel;
    let parent = parent.filter(|p| *p != raw);
    let channel = ChannelId::new(raw);
    let http = send_gate::provider_http(
        registry,
        &delegation.requester_provider,
        ChannelId::new(parent.unwrap_or(raw)),
    )
    .await?;
    let verified =
        adk_runtime::services::discord_http::admitted(ids::sdk_channel(channel).to_channel(&http))
            .await
            .map_err(|e| e.to_string())?;
    let serenity::Channel::Guild(at) = verified else {
        return Err("missing delegation guild".into());
    };
    if at.id.get() != raw || parent.is_some_and(|id| at.parent_id.map(|p| p.get()) != Some(id)) {
        return Err("delegation thread changed".into());
    }
    let guild = at.guild_id.get();
    state["card"] = json!({"guild":guild});
    if state["start"].is_null() {
        state["start"] = json!(chrono::Utc::now().timestamp());
    }
    if request_stage(&state).is_none() {
        state["progress_step"] = json!(RequestStage::Posted as i64);
    }
    let mut payload = card(origin, worker, &state);
    let nonce = hex::encode(Sha256::digest(format!("delegation-accept:{}", origin.id())));
    payload["nonce"] = json!(&nonce[..24]);
    payload["enforce_nonce"] = json!(true);
    let msg = http::dispatch_channel_card(&http, channel, &payload)
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({"id":msg.id.to_string(),"guild":guild,"parent":parent,"bot":msg.author.id.get()}))
}

pub async fn edit(
    registry: &HealthRegistry,
    origin: &DelegationOrigin,
    worker: u64,
    state: &Value,
) -> Result<(), String> {
    let at = &state["card"];
    let raw = origin.requester_channel;
    let target = (
        raw,
        at["guild"].as_u64().ok_or("missing guild")?,
        at["bot"].as_u64().ok_or("missing bot")?,
    );
    let http = send_gate::original_with_parent(registry, target, false, at["parent"].as_u64())
        .await
        .map_err(|e| e.1)?;
    let id = at["id"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or("missing card")?;
    match http::dispatch_channel_edit(
        &http,
        ChannelId::new(raw),
        MessageId::new(id),
        card(origin, worker, state),
    )
    .await
    {
        Ok(_) => Ok(()),
        Err(error) if http::is_unknown_message(&error) || http::is_archived_thread(&error) => {
            Ok(())
        }
        Err(error) => Err(error.to_string()),
    }
}

pub(super) async fn component(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    let channel = ids::channel_id(component.channel_id);
    let delegation = parse_click(&component.data.custom_id);
    #[cfg(unix)]
    let connect = super::thread_api::connect_source(&component.data.custom_id, channel).is_some();
    #[cfg(not(unix))]
    let connect = false;
    if delegation.is_none() && !connect {
        return Ok(false);
    }
    let defer = serenity::CreateInteractionResponseMessage::new().ephemeral(true);
    component
        .create_response(ctx, serenity::CreateInteractionResponse::Defer(defer))
        .await?;
    let reply = if let Some((click, origin)) = delegation {
        let bot_owner = data.shared.settings.read().await.owner_user_id;
        let config = crate::config::snapshot();
        let parent =
            super::session_runtime::checked_thread_parent(&turn_io(&ctx.http), channel).await;
        let resolved = match parent {
            Ok(parent) => {
                (origin.resolve(data.shared.pg_pool.as_ref()).await).map(|origin| (origin, parent))
            }
            Err(error) => Err(error.to_string()),
        };
        match resolved {
            Ok((origin, parent)) => {
                let actor = Actor::for_card_click(
                    config.as_deref(),
                    bot_owner,
                    component.user.id.get(),
                    component.channel_id.get(),
                    parent.map(|parent| parent.get()),
                );
                let send = if parent.is_some() {
                    serenity::Permissions::SEND_MESSAGES_IN_THREADS
                } else {
                    serenity::Permissions::SEND_MESSAGES
                };
                let allowed = click == Click::Restart
                    && !component.user.bot
                    && component
                        .member
                        .as_ref()
                        .and_then(|m| m.permissions)
                        .is_some_and(|p| p.contains(send))
                    && super::settings::author_authorized(&data.shared, component.user.id.get())
                        .await;
                click_reply(
                    &Loopback,
                    click,
                    &origin,
                    &actor.with_restart_permission(allowed),
                )
                .await
            }
            Err(reason) if reason == "delegation route missing" => {
                "위임 기록이 없어 이 카드로 다시 시작하거나 멈출 수 없어요.".into()
            }
            Err(_) => "위임 대상을 확인하지 못했습니다. 잠시 뒤 다시 눌러 주세요.".into(),
        }
    } else {
        #[cfg(not(unix))]
        unreachable!("only delegation clicks are handled on this platform");
        #[cfg(unix)]
        super::subagent_card::connect(ctx, component).await
    };
    component
        .edit_response(ctx, text_reply::edit().content(reply))
        .await?;
    Ok(true)
}

pub struct Loopback;

#[async_trait::async_trait]
impl DelegationControl for Loopback {
    async fn control(
        &self,
        origin: &DelegationOrigin,
        user: u64,
        click: Click,
    ) -> Result<Value, String> {
        use crate::services::agents::delegation::user_stop;
        let pool = super::local_api::delegation_pool()?;
        if click == Click::Restart {
            let ticket = uuid::Uuid::new_v4().to_string();
            crate::db::chat_cards::prepare_delegation(&pool, &origin.reference(), &ticket, user)
                .await?;
            let response =
                super::local_api::restart_delegation(&origin.worker_agent, &ticket).await;
            crate::db::chat_cards::end_delegation_click(&pool, &ticket).await?;
            response?;
            return Ok(json!({"result":"restarted"}));
        }
        let id = format!("delegation:{}", origin.id());
        let answer = super::local_api::stop_automation(&id).await?;
        let results = answer["results"].as_array().ok_or("missing results")?;
        let mut own = results.iter().filter(|row| row["id"] == id.as_str());
        let Some(result) = own.next() else {
            return Ok(Value::Null);
        };
        let uncertain = results.iter().any(|row| {
            !row["id"]
                .as_str()
                .is_some_and(|key| key.starts_with("node:"))
                && matches!(row["result"].as_str(), Some("failed" | "unconfirmed"))
        });
        let confirmed = matches!(
            result["result"].as_str(),
            Some("stopped" | "cancelled_before_start")
        );
        if own.next().is_some() || uncertain || (!confirmed && answer["ok"] != true) {
            return Ok(Value::Null);
        }
        let mut result = result.clone();
        if confirmed
            && let Some(until) = user_stop::stop(&pool, &origin.id(), user)
                .await
                .map_err(|e| e.to_string())?
        {
            result["user_stopped_until"] = json!(until.timestamp());
        }
        Ok(result)
    }
}

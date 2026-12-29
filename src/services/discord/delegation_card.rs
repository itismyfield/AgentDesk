use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use crate::services::chat::outbound::channel::turn_io;

use poise::serenity_prelude as serenity;
use serde_json::Value;

use super::status::HealthRegistry;
use super::{Data, Error};
use crate::services::agents::delegation::{
    Actor, Click, Delegation, DelegationControl, click_reply, parse_click,
};

use super::{http, outbound::send_gate};
use crate::domain::ids::{ChannelId, MessageId};
use crate::services::agents::delegation::DelegationOrigin;
use serde_json::json;

fn card(origin: &DelegationOrigin, worker: u64, state: &Value) -> Value {
    let start = state["start"].as_i64().unwrap_or_default();
    let done = state["done"].as_i64();
    let elapsed = done.map_or_else(
        || format!("<t:{start}:R> 시작"),
        |end| {
            let seconds = (end - start).max(0);
            format!("{}분 {}초", seconds / 60, seconds % 60)
        },
    );
    let quiet = "따로 하실 일은 없어요.";
    let check = "작업 내용을 확인해 주세요.";
    let (label, color, mut action) = match state["phase"].as_str() {
        _ if done.is_none() && state["hold"] == true => {
            ("이관 대기", "실패", "앞선 작업이 멈췄는지 확인해 주세요.")
        }
        _ if state["mixed"] == true && done.is_some() => ("답변 확인", "멈춤", check),
        Some("partial") => ("일부 완료", "멈춤", "남은 작업을 확인해 주세요."),
        Some("success") => ("결과 전달", "완료", quiet),
        Some("cancelled") => ("중단", "멈춤", quiet),
        Some("retained") => ("보관", "멈춤", "보관한 글을 확인해 주세요."),
        Some("waiting") if state["overdue"] == true => {
            ("작업 대기 · 기한 경과", "대기", "남은 작업을 기다려요.")
        }
        Some("waiting") => ("작업 대기", "대기", quiet),
        Some(_) => ("실패", "실패", check),
        None if state["overdue"] == true => (
            "확인 기한 경과",
            "진행 중",
            "약속한 시간까지 끝나지 않았어요. 작업을 확인해 주세요.",
        ),
        None if state["preview"].is_string() => ("위임 진행", "진행 중", quiet),
        None => ("접수", "진행 중", quiet),
    };
    let title = state["title"].as_str().unwrap_or_default();
    let mut text = format!(
        "### {title}\n<#{}> → <#{worker}>\n**{label}** · {elapsed}",
        origin.requester_channel
    );
    if state["mixed"] != true {
        let preview = state["preview"].as_str().unwrap_or_default();
        for line in preview.lines().take(2) {
            text.push_str(&format!("\n> {line}"));
        }
        action = state["action"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(action);
    }
    text.push_str(&format!("\n{action}"));
    let guild = state["card"]["guild"].as_u64().unwrap_or_default();
    let success = state["phase"] == "success" && state["mixed"] != true;
    let mut url = format!("https://discord.com/channels/{guild}/{worker}");
    if success && let Some(id) = state["answer"].as_u64() {
        url.push_str(&format!("/{id}"));
    }
    let mut buttons = vec![
        json!({"type":2,"style":5,"label":if success{"전체 답 보기"}else{"작업 보기"},"url":url}),
    ];
    if done.is_none() {
        buttons.push(
            json!({"type":2,"style":4,"label":"중단","custom_id":Click::Stop.custom_id(origin)}),
        );
    }
    let row = json!({"type":1,"components":buttons});
    json!(super::status_panel_orphan_store::subagent_message(
        &text,
        color,
        Some(row)
    ))
}

pub async fn accept_card(
    pool: &sqlx::PgPool,
    registry: &HealthRegistry,
    delegation: &Delegation,
    worker: u64,
    existing: Option<String>,
    title: &str,
    parent: Option<u64>,
) -> Result<String, String> {
    if let Some(id) = existing {
        return Ok(id);
    }
    let address = post_accept_card(registry, delegation, worker, title, parent).await?;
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
    title: &str,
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
    let state =
        json!({"card":{"guild":guild},"title":title,"start":chrono::Utc::now().timestamp()});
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
        Err(error) if http::is_unknown_message(&error) => Ok(()),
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
                click_reply(&Loopback, click, &origin, &actor).await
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
    async fn stop(&self, origin_id: &str) -> Result<Value, String> {
        let id = format!("delegation:{origin_id}");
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
        Ok(result.clone())
    }
}

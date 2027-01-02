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
use crate::db::message_outbox::{patch_card, routine_incident::Lease};
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::message_split::{
    byte_index_at_discord_message_units as unit_end, discord_message_units as units,
};
use crate::domain::outbound::{
    alert_origin::mailbox_content,
    outbox::{AWAY, CardItem, CardNotice},
};
use crate::services::agents::delegation::{
    Actor, CARD_TEXT_LIMIT, Click, Delegation, DelegationControl, DelegationOrigin, RequestStage,
    card_status, click_reply, parse_click, recorded_request, request_stage, request_stage_label,
};
use serde_json::json;

const BODY_UNITS: usize = CARD_TEXT_LIMIT - 24;
const FOLD_RESERVE: usize = 256;
const ROUTINE_HEADER_UNITS: usize = 1100;

fn fit(text: &str, limit: usize, url: &str) -> String {
    if units(text) <= limit {
        return text.to_owned();
    }
    let link = format!("…\n[작업 보기]({url})");
    let end = unit_end(text, limit.saturating_sub(units(&link)));
    format!("{}{link}", &text[..end])
}

fn clip_units(text: &str, limit: usize) -> String {
    if units(text) <= limit {
        text.to_owned()
    } else if limit == 0 {
        String::new()
    } else {
        format!("{}…", &text[..unit_end(text, limit - 1)])
    }
}

fn card(origin: Option<&DelegationOrigin>, worker: u64, state: &Value) -> Value {
    let start = state["start"].as_i64().unwrap_or_default();
    let done = state["done"].as_i64();
    let duration = done.map(|end| {
        let seconds = end.saturating_sub(start).max(0);
        format!("{}분 {}초", seconds / 60, seconds % 60)
    });
    let Some(origin) = origin else {
        let phase = state["phase"].as_str().unwrap_or_default();
        let (label, color) = match phase {
            "success" => ("끝남", "완료"),
            "cancelled" => ("중단", "중단"),
            "failed" => ("실패", "실패"),
            _ => ("실행 중", "진행 중"),
        };
        let mut text = format!(
            "### {}\n**{label}** · <t:{start}:t>",
            state["title"].as_str().unwrap_or_default()
        );
        if let Some(elapsed) = duration {
            text.push_str(&format!(" · {elapsed}"));
        }
        if let Some(due) = state["scheduled_for"].as_i64() {
            text.push_str(&format!("\n원래 예약 시각: <t:{due}:f>"));
        }
        if let Some(description) = state["description"].as_str().filter(|s| !s.is_empty()) {
            text.push_str(&format!("\n{description}"));
        }
        if let Some(reason) = state["failure_reason"].as_str() {
            text.push_str(&format!("\n{reason}"));
        }
        let task = state["task_detail"].as_str().unwrap_or_default().trim();
        let mut detection = state["detection"].as_str().unwrap_or_default();
        if !detection.is_empty() && units(detection) <= 160 && !detection.contains('\n') {
            text.push_str(&format!("\n감지 내용: {detection}"));
            detection = "";
        }
        let nonce = state["nonce"].as_str().unwrap_or_default();
        let reserve = units(task).min(FOLD_RESERVE) + units(detection).min(FOLD_RESERVE);
        let marker_units = units(&mailbox_content("", nonce));
        let header_room = BODY_UNITS.saturating_sub(marker_units + reserve);
        let header_room = if task.is_empty() {
            header_room
        } else {
            header_room.min(ROUTINE_HEADER_UNITS)
        };
        let text = mailbox_content(&clip_units(&text, header_room), nonce);
        let used_header = if task.is_empty() {
            units(&text)
        } else {
            marker_units + header_room
        };
        let room = BODY_UNITS.saturating_sub(used_header);
        let detection_share = units(detection).min(room / 2).min(2400);
        let task = clip_units(task, room.saturating_sub(detection_share).min(2400));
        let detection = clip_units(detection, room.saturating_sub(units(&task)).min(2400));
        let items: Vec<_> = [("무엇을 하기로 했나요", task), ("감지 내용", detection)]
            .into_iter()
            .filter(|(_, body)| !body.is_empty())
            .map(|(label, body)| folded_item(label, json!({"type":10,"content":body})))
            .collect();
        let parts = if items.is_empty() {
            Vec::new()
        } else {
            vec![json!({"type":24,"items":items})]
        };
        return json!(super::status_panel_orphan_store::subagent_message(
            &text, color, parts
        ));
    };
    let elapsed = match (duration, state["next_check_at_ms"].as_i64()) {
        (None, Some(at)) if state["overdue"] == true => format!("<t:{}:R> 만료", at / 1000),
        (None, _) => format!("<t:{start}:R> 시작"),
        (Some(elapsed), _) => elapsed,
    };
    let (label, color, default_action) = card_status(state);
    let stage = request_stage_label(state);
    let label = if stage == label
        || (stage.starts_with("대기") && label.ends_with("대기"))
        || !state["done"].is_null()
    {
        label.to_owned()
    } else {
        format!("{stage} · {label}")
    };
    let voice_room = state["card"]["voice_room"].as_u64();
    let title = if voice_room.is_some() {
        "음성 통화에서 맡긴 일"
    } else {
        state["title"].as_str().unwrap_or_default()
    };
    let mut text = format!(
        "### {title}\n<#{}> → <#{worker}>\n**{label}** · {elapsed}",
        voice_room.unwrap_or(origin.requester_channel)
    );
    let guild = state["card"]["guild"].as_u64().unwrap_or_default();
    let success = state["phase"] == "success" && state["mixed"] != true;
    let task = format!("https://discord.com/channels/{guild}/{worker}");
    let mut url = task.clone();
    if success && let Some(id) = state["answer"].as_u64() {
        url.push_str(&format!("/{id}"));
    }
    let mut buttons = vec![
        json!({"type":2,"style":5,"label":if success{"전체 답 보기"}else{"작업 보기"},"url":url}),
    ];
    if voice_room.is_some() {
        return json!(super::status_panel_orphan_store::subagent_message(
            &text,
            color,
            vec![json!({"type":1,"components":buttons})]
        ));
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

const NOTICE_UNITS: usize = 200;
const ITEM_UNITS: usize = 100;
pub const UNCONFIRMED: &str = "202 Accepted";
const LATER: &str = "503 Service Unavailable";

fn notice_text(text: &str, limit: usize) -> String {
    let text = crate::utils::redact::redact_known_secrets(text);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let end = unit_end(&text, limit);
    let mut shown = String::new();
    for c in text[..end].chars() {
        if matches!(
            c,
            '\\' | '*' | '_' | '~' | '`' | '|' | '[' | ']' | '<' | '>' | '#'
        ) {
            shown.push('\\');
        }
        shown.push(c);
    }
    if end < text.len() {
        shown.push('…');
    }
    shown
}

fn notice_payload(notice: &CardNotice, guild: &str, key: &str, plain: bool) -> Value {
    use sha2::{Digest, Sha256};
    let nonce = hex::encode(Sha256::digest(format!("notice-card:{key}:{plain}")));
    let (tone, status) = notice.headline();
    let status = crate::utils::redact::redact_known_secrets(&status).replace('`', "'");
    let mut head = format!("`{status}`");
    if !notice.title.is_empty() {
        head.push_str(&format!(
            "\n**{}**",
            notice_text(&notice.title, NOTICE_UNITS)
        ));
    }
    if let Some(body) = &notice.body {
        head.push_str(&format!(
            "\n{}",
            crate::utils::redact::redact_known_secrets(body)
        ));
    }
    if let Some(reason) = &notice.reason {
        head.push_str(&format!("\n{}", notice_text(reason, NOTICE_UNITS)));
    }
    if let Some(project) = &notice.project {
        head.push_str(&format!("\n-# {}", notice_text(project, NOTICE_UNITS)));
    }
    let links = notice.links.iter().map(|(label, place)| {
        let thread = place.strip_prefix("<#").and_then(|id| id.strip_suffix('>'));
        let url = thread.map_or_else(
            || place.clone(),
            |id| format!("https://discord.com/channels/{guild}/{id}"),
        );
        (label, url)
    });
    let linked_item = |item: &CardItem, limit| {
        let title = notice_text(&item.title, limit);
        format!("{title} [PR 보기](<{}>)", item.url)
    };
    let mut payload = if plain {
        let links: String = links
            .map(|(label, url)| format!("\n[{label}](<{url}>)"))
            .collect();
        let written = |limit| {
            let items = notice
                .items
                .iter()
                .map(|item| format!("\n{}", linked_item(item, limit)));
            mailbox_content(
                &format!("{head}{}{links}", items.collect::<String>()),
                &nonce[..24],
            )
        };
        let text = [ITEM_UNITS, 30].map(written);
        let [long, short] = text;
        let text = if units(&long) > 2000 { short } else { long };
        json!({"content":text,"allowed_mentions":{"parse":[]}})
    } else {
        let button = |label: &str, url: &str| json!({"type":2,"style":5,"label":label,"url":url});
        let items = notice.items.iter().enumerate().map(|(index, item)| {
            if index > 0 {
                return json!({"type":10,"content":linked_item(item, ITEM_UNITS)});
            }
            let title = json!({"type":10,"content":notice_text(&item.title, ITEM_UNITS)});
            json!({"type":9,"components":[title],"accessory":button("PR 보기", &item.url)})
        });
        let links: Vec<_> = links.map(|(label, url)| button(label, &url)).collect();
        let row = (!links.is_empty()).then(|| json!({"type":1,"components":links}));
        let head = mailbox_content(&head, &nonce[..24]);
        let parts = items.chain(row);
        json!(super::status_panel_orphan_store::subagent_message(
            &head, tone, parts
        ))
    };
    payload["nonce"] = json!(&nonce[..24]);
    payload["enforce_nonce"] = json!(true);
    payload
}

fn card_refused(error: &serenity::Error) -> bool {
    matches!(error, serenity::Error::Http(error) if error.status_code()
        .is_some_and(|status| matches!(status.as_u16(), 400 | 403 | 405 | 413 | 422)))
}

pub async fn send_notice(
    http: &serenity::Http,
    channel: ChannelId,
    notice: &CardNotice,
    guild: u64,
    key: &str,
    quiet: bool,
) -> serenity::Result<serenity::Message> {
    let guild = &guild.to_string();
    let payload = |plain| {
        let mut payload = notice_payload(notice, guild, key, plain);
        if quiet {
            payload["flags"] = (payload["flags"].as_u64().unwrap_or_default() | 4096).into();
        }
        payload
    };
    match http::dispatch_channel_card(http, channel, &payload(false)).await {
        Err(error) if card_refused(&error) => {
            http::dispatch_channel_card(http, channel, &payload(true)).await
        }
        sent => sent,
    }
}

pub async fn deliver_notice(
    registry: &HealthRegistry,
    pool: &sqlx::PgPool,
    lease: Lease<'_>,
    (channel, bot, (first_try, last_try)): (ChannelId, &str, (bool, bool)),
    mut saved: Value,
) -> Result<u64, (&'static str, String)> {
    let notify = UtilityBotRole::Notify.alias();
    loop {
        let by = saved["by"].as_str().unwrap_or(bot).to_owned();
        let posted = post_saved_notice(registry, pool, lease, (channel, &by), &mut saved).await;
        let Err((status, error)) = posted else {
            return posted;
        };
        let sure = saved["started"].is_null();
        let away = status == AWAY && !first_try || ["401", "403", "404"].contains(&&status[..3]);
        if by == notify || !sure || !away {
            let status = if last_try && !sure {
                UNCONFIRMED
            } else {
                status
            };
            return Err((status, error));
        }
        tracing::warn!(outbox_id = lease.id, bot = by, %error, "notice card moves to the notify bot");
        keep(pool, lease, &mut saved, json!({"by":notify,"plain":false})).await?;
    }
}

async fn keep(
    pool: &sqlx::PgPool,
    lease: Lease<'_>,
    saved: &mut Value,
    patch: Value,
) -> Result<(), (&'static str, String)> {
    let kept = patch_card(pool, lease, patch).await;
    let kept = kept.map_err(|error| (LATER, error.to_string()))?;
    *saved = kept.ok_or_else(|| (LATER, "notice card lease changed".to_owned()))?;
    Ok(())
}

async fn notice_http(
    registry: &HealthRegistry,
    bot: &str,
    channel: ChannelId,
) -> Result<std::sync::Arc<serenity::Http>, (&'static str, String)> {
    let Some(provider) = crate::domain::provider::ProviderKind::from_str(bot) else {
        let clients = super::outbound::bot_http::clients(registry);
        let away = |(status, error)| match bot == UtilityBotRole::Notify.alias() {
            true => (status, error),
            false => (AWAY, error),
        };
        return clients.resolve_bot_http(bot).await.map_err(away);
    };
    let http = send_gate::provider_http(registry, &provider, channel).await;
    http.map_err(|error| (AWAY, error))
}

async fn post_saved_notice(
    registry: &HealthRegistry,
    pool: &sqlx::PgPool,
    lease: Lease<'_>,
    (channel, bot): (ChannelId, &str),
    saved: &mut Value,
) -> Result<u64, (&'static str, String)> {
    use super::outbound::{bot_http, channel::timed_channel_read, manual_delivery::post_status};
    use crate::services::chat::cards::{CardPostReconcile, content_hash, gateway::reconcile_post};
    let refused = |error: serenity::Error| {
        let error = http::classify_discord_post_error(error);
        let status = match error.http_status().map(|status| status.as_u16()) {
            Some(401) => "401 Unauthorized",
            _ => post_status(&error, LATER),
        };
        (status, error.to_string())
    };
    let invalid = |error: serde_json::Error| (UNCONFIRMED, error.to_string());
    let http = notice_http(registry, bot, channel).await?;
    let found = timed_channel_read(&http, channel, "notice_card").await;
    let found = found.map_err(refused)?.guild();
    let guild = &found.map_or_else(|| "@me".into(), |found| found.guild_id.to_string());
    let clients = bot_http::clients(registry);
    loop {
        let mut notice: CardNotice = serde_json::from_value(saved.clone()).map_err(invalid)?;
        let all = notice.items.len();
        let count = |field: &str| saved[field].as_u64();
        let (plain, again) = (saved["plain"] == true, count("again").unwrap_or_default());
        let key = match again {
            0 => lease.id.to_string(),
            again => format!("{}:{again}", lease.id),
        };
        if let Some(id) = count("message_id") {
            if count("shown") >= Some(all as u64) {
                return Ok(id);
            }
            let mut payload = notice_payload(&notice, guild, &key, plain);
            for field in ["nonce", "enforce_nonce"] {
                payload.as_object_mut().map(|fields| fields.remove(field));
            }
            super::discord_io::rate_limit_wait(&clients.api_timestamps, channel).await;
            let edited = http::dispatch_channel_edit(&http, channel, MessageId::new(id), &payload);
            let patch = match edited.await {
                Ok(_) => json!({"shown":all}),
                Err(error) => {
                    let (status, error) = refused(error);
                    if !["401", "403", "404"].contains(&&status[..3]) {
                        return Err((status, error));
                    }
                    json!({"message_id":null,"shown":0,"plain":false,"again":again + 1})
                }
            };
            keep(pool, lease, saved, patch).await?;
            continue;
        }
        let posting = count("posting").map_or(all, |count| count as usize);
        notice.items.truncate(posting);
        let payload = notice_payload(&notice, guild, &key, plain);
        let started: Option<chrono::DateTime<chrono::Utc>> =
            serde_json::from_value(saved["started"].clone()).map_err(invalid)?;
        let mut posted = None;
        if let Some(started) = started {
            let me = adk_runtime::services::discord_http::admitted(http.get_current_user()).await;
            let me = Some(me.map_err(refused)?.id.get());
            let card = &payload["components"][0]["components"][0]["content"];
            let text = payload["content"].as_str().or(card.as_str());
            let hash = content_hash(text.unwrap_or_default());
            let since = started - chrono::Duration::minutes(1);
            let nonce = payload["nonce"].as_str().unwrap_or_default();
            match reconcile_post(&http, channel.get(), nonce, me, &[&hash], since).await {
                CardPostReconcile::Found(id) => posted = Some(id),
                CardPostReconcile::Missing(_) => {}
                CardPostReconcile::Transient(error) => return Err((LATER, error)),
                CardPostReconcile::Ambiguous(error) | CardPostReconcile::Permanent(error) => {
                    return Err((UNCONFIRMED, error));
                }
            }
        }
        if posted.is_none() {
            super::discord_io::rate_limit_wait(&clients.api_timestamps, channel).await;
            let patch = json!({"started":chrono::Utc::now(),"posting":posting});
            keep(pool, lease, saved, patch).await?;
            match http::dispatch_channel_card(&http, channel, &payload).await {
                Ok(message) => posted = Some(message.id.get()),
                Err(error) => {
                    if super::outbound::raw_output::certainly_unsent(&error) {
                        let notify = bot == UtilityBotRole::Notify.alias();
                        let barred = matches!(&error, serenity::Error::Http(error)
                            if error.status_code().is_some_and(|status| status.as_u16() == 403));
                        let text = !plain && card_refused(&error) && (notify || !barred);
                        let patch = json!({"started":null,"posting":null,"plain":plain || text});
                        keep(pool, lease, saved, patch).await?;
                        if text {
                            continue;
                        }
                    }
                    return Err(refused(error));
                }
            }
        }
        let Some(id) = posted.filter(|_| all > 0) else {
            return posted.ok_or_else(|| (LATER, "notice card not posted".into()));
        };
        let patch = json!({"started":null,"posting":null,"message_id":id,"shown":posting});
        keep(pool, lease, saved, patch).await?;
    }
}

pub async fn accept_card(
    pool: &sqlx::PgPool,
    registry: &HealthRegistry,
    delegation: &Delegation,
    worker: u64,
    existing: Option<String>,
    parent: Option<u64>,
    voice_room: Option<u64>,
) -> Result<String, String> {
    if let Some(id) = existing {
        return Ok(id);
    }
    let state = recorded_request(pool, &delegation.origin, worker).await?;
    let address = post_accept_card(registry, delegation, worker, state, parent, voice_room).await?;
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
    voice_room: Option<u64>,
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
    let mut address = json!({"guild":guild,"parent":parent});
    let channel = if let Some(room) = voice_room {
        let destination = ChannelId::new(room);
        let verified = adk_runtime::services::discord_http::admitted(
            ids::sdk_channel(destination).to_channel(&http),
        )
        .await
        .map_err(|e| e.to_string())?;
        if !matches!(verified, serenity::Channel::Guild(room_channel)
            if room_channel.id.get() == room && room_channel.guild_id == at.guild_id
                && room_channel.kind == serenity::ChannelType::Voice)
        {
            return Err("invalid delegation voice room".into());
        }
        address = json!({"guild":guild,"voice_room":room});
        destination
    } else {
        channel
    };
    state["card"] = address.clone();
    if state["start"].is_null() {
        state["start"] = json!(chrono::Utc::now().timestamp());
    }
    if request_stage(&state).is_none() {
        state["progress_step"] = json!(RequestStage::Posted as i64);
    }
    let mut payload = card(Some(origin), worker, &state);
    let nonce = hex::encode(Sha256::digest(format!("delegation-accept:{}", origin.id())));
    payload["nonce"] = json!(&nonce[..24]);
    payload["enforce_nonce"] = json!(true);
    let msg = http::dispatch_channel_card(&http, channel, &payload)
        .await
        .map_err(|e| e.to_string())?;
    address["id"] = json!(msg.id.to_string());
    address["bot"] = json!(msg.author.id.get());
    Ok(address)
}

pub async fn edit(
    registry: &HealthRegistry,
    origin: &DelegationOrigin,
    worker: u64,
    state: &Value,
) -> Result<(), String> {
    let at = &state["card"];
    let voice_room = at["voice_room"].as_u64();
    let raw = voice_room.unwrap_or(origin.requester_channel);
    let target = (
        raw,
        at["guild"].as_u64().ok_or("missing guild")?,
        at["bot"].as_u64().ok_or("missing bot")?,
    );
    let http = if voice_room.is_some() {
        send_gate::original_voice_room(registry, target).await
    } else {
        send_gate::original_with_parent(registry, target, false, at["parent"].as_u64()).await
    }
    .map_err(|e| e.1)?;
    let id = at["id"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or("missing card")?;
    match http::dispatch_channel_edit(
        &http,
        ChannelId::new(raw),
        MessageId::new(id),
        card(Some(origin), worker, state),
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

const ROUTINE_CARD_LEASE_SECS: i64 = 35;

struct RoutineCardLeaseGuard {
    pool: sqlx::PgPool,
    id: i64,
    lease: String,
    active: bool,
}

impl RoutineCardLeaseGuard {
    fn new(pool: sqlx::PgPool, id: i64, lease: String) -> Self {
        Self {
            pool,
            id,
            lease,
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for RoutineCardLeaseGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let pool = self.pool.clone();
        let id = self.id;
        let lease = self.lease.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = release_routine_card_lease(&pool, id, &lease).await;
            });
        }
    }
}

fn routine_card_lease_active(state: &Value, now_epoch: i64) -> bool {
    state["card_lease_until"]
        .as_i64()
        .is_some_and(|until| until > now_epoch)
}

async fn claim_routine_card_lease<'e>(
    db: impl sqlx::PgExecutor<'e>,
    id: i64,
    lease: &str,
    until: i64,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE audit_logs SET detail=detail || jsonb_build_object('card_lease',$2::text,'card_lease_until',$3::bigint)
         WHERE id=$1 AND entity_type='routine_card'",
    )
    .bind(id)
    .bind(lease)
    .bind(until)
    .execute(db)
    .await?;
    Ok(())
}

async fn release_routine_card_lease(pool: &sqlx::PgPool, id: i64, lease: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE audit_logs SET detail=detail-'card_lease'-'card_lease_until'
         WHERE id=$1 AND entity_type='routine_card' AND detail->>'card_lease'=$2",
    )
    .bind(id)
    .bind(lease)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn post_routine_card(
    http: &serenity::Http,
    channel: u64,
    notice: adk_engine::services::routines::discord_port::RoutineCardNotice,
) -> anyhow::Result<u64> {
    use adk_runtime::services::discord_http::admitted;
    use sha2::{Digest, Sha256};

    anyhow::ensure!(
        channel != 0 && notice.parent != 0,
        "invalid routine card destination"
    );
    let verified = admitted(ids::sdk_channel(ChannelId::new(channel)).to_channel(http)).await?;
    let serenity::Channel::Guild(verified) = verified else {
        anyhow::bail!("routine card requires a guild channel");
    };
    let parent = (notice.parent != channel).then_some(notice.parent);
    anyhow::ensure!(
        verified.id.get() == channel
            && match parent {
                Some(id) =>
                    verified.parent_id.map(|p| p.get()) == Some(id)
                        && matches!(
                            verified.kind,
                            serenity::ChannelType::PublicThread
                                | serenity::ChannelType::PrivateThread
                                | serenity::ChannelType::NewsThread
                        ),
                None => verified.kind == serenity::ChannelType::Text,
            },
        "routine card destination changed"
    );
    let bot = admitted(http.get_current_user()).await?.id.get();
    let nonce = hex::encode(Sha256::digest(format!("routine-card:{}", notice.origin_id)));
    let mut state = json!({
        "run_id":notice.run_id,"origin_id":notice.origin_id,"agent_id":notice.agent_id,
        "provider":notice.provider,"channel":channel,"parent":parent,"guild":verified.guild_id.get(),"bot":bot,
        "title":notice.name,"description":notice.description,"task_detail":notice.task_detail,
        "detection":notice.detection,"start":notice.started,
        "nonce":&nonce[..24],"post":"prepared"
    });
    if let Some(due) = notice.scheduled_for {
        state["scheduled_for"] = json!(due);
    }
    enum RoutinePostPlan {
        AlreadyPosted(u64),
        EditRetry {
            id: i64,
            updated: Value,
            message: u64,
        },
        Post {
            id: i64,
            saved: Value,
        },
    }
    let lease = uuid::Uuid::new_v4().simple().to_string();
    let mut tx = notice.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('routine_card'), hashtext($1))")
        .bind(&notice.origin_id)
        .execute(&mut *tx)
        .await?;
    let now_epoch: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp()))::bigint")
            .fetch_one(&mut *tx)
            .await?;
    let existing: Option<(i64, Value)> = sqlx::query_as(
        "SELECT id,detail FROM audit_logs WHERE entity_type='routine_card' AND entity_id=$1 ORDER BY id LIMIT 1",
    )
    .bind(&notice.origin_id)
    .fetch_optional(&mut *tx)
    .await?;
    let plan = match existing {
        Some((id, saved)) => {
            anyhow::ensure!(
                ["agent_id", "provider", "channel", "parent", "guild", "bot"]
                    .iter()
                    .all(|key| saved[*key] == state[*key]),
                "routine card identity changed"
            );
            if saved["run_id"] != state["run_id"]
                && matches!(saved["post"].as_str(), Some("posted" | "done"))
                && saved["phase"] != "success"
            {
                anyhow::ensure!(
                    !routine_card_lease_active(&saved, now_epoch),
                    "routine card update already in progress"
                );
                let mut updated = state.clone();
                if let Some(task) = saved.get("task_detail") {
                    updated["task_detail"] = task.clone();
                }
                updated["post"] = json!("posted");
                updated["message_id"] = saved["message_id"].clone();
                updated["start"] = saved["start"].clone();
                updated["phase"] = Value::Null;
                updated["failure_reason"] = Value::Null;
                updated["card_lease"] = json!(&lease);
                updated["card_lease_until"] = json!(now_epoch + ROUTINE_CARD_LEASE_SECS);
                save_routine_card(&mut *tx, id, updated.clone()).await?;
                let message = updated["message_id"]
                    .as_u64()
                    .ok_or_else(|| anyhow::anyhow!("routine card receipt unavailable"))?;
                RoutinePostPlan::EditRetry {
                    id,
                    updated,
                    message,
                }
            } else if matches!(saved["post"].as_str(), Some("posted" | "done")) {
                let message = saved["message_id"]
                    .as_u64()
                    .ok_or_else(|| anyhow::anyhow!("routine card receipt unavailable"))?;
                RoutinePostPlan::AlreadyPosted(message)
            } else if matches!(saved["post"].as_str(), Some("prepared" | "posting")) {
                anyhow::ensure!(
                    !routine_card_lease_active(&saved, now_epoch),
                    "routine card post already in progress"
                );
                claim_routine_card_lease(&mut *tx, id, &lease, now_epoch + ROUTINE_CARD_LEASE_SECS)
                    .await?;
                RoutinePostPlan::Post { id, saved }
            } else {
                anyhow::bail!("routine card receipt unavailable");
            }
        }
        None => {
            state["card_lease"] = json!(&lease);
            state["card_lease_until"] = json!(now_epoch + ROUTINE_CARD_LEASE_SECS);
            let id = sqlx::query_scalar(
                "INSERT INTO audit_logs(entity_type,entity_id,action,actor,detail)
                VALUES('routine_card',$1,'display','routine',$2) RETURNING id",
            )
            .bind(&notice.origin_id)
            .bind(&state)
            .fetch_one(&mut *tx)
            .await?;
            RoutinePostPlan::Post { id, saved: state }
        }
    };
    tx.commit().await?;

    match plan {
        RoutinePostPlan::AlreadyPosted(message) => Ok(message),
        RoutinePostPlan::EditRetry {
            id,
            updated,
            message,
        } => {
            let mut guard = RoutineCardLeaseGuard::new(notice.pool.clone(), id, lease.clone());
            let _ = http::dispatch_channel_edit(
                http,
                ChannelId::new(channel),
                MessageId::new(message),
                card(None, channel, &updated),
            )
            .await;
            let _ = release_routine_card_lease(&notice.pool, id, &lease).await;
            guard.disarm();
            Ok(message)
        }
        RoutinePostPlan::Post { id, saved } => {
            let mut guard = RoutineCardLeaseGuard::new(notice.pool.clone(), id, lease.clone());
            let result = routine_card_post(&notice.pool, http, id, &saved).await;
            let _ = release_routine_card_lease(&notice.pool, id, &lease).await;
            guard.disarm();
            result?.ok_or_else(|| anyhow::anyhow!("routine card receipt unavailable"))
        }
    }
}

async fn save_routine_card<'e>(
    db: impl sqlx::PgExecutor<'e>,
    id: i64,
    patch: Value,
) -> sqlx::Result<()> {
    sqlx::query(
        "WITH changed AS (UPDATE audit_logs SET detail=detail||$2::jsonb
        WHERE id=$1 AND entity_type='routine_card' RETURNING id)
        SELECT pg_notify('adk_delegation_result','') FROM changed",
    )
    .bind(id)
    .bind(patch)
    .execute(db)
    .await?;
    Ok(())
}

async fn routine_card_post(
    pool: &sqlx::PgPool,
    http: &serenity::Http,
    id: i64,
    state: &Value,
) -> anyhow::Result<Option<u64>> {
    use crate::services::chat::cards::{CardPostReconcile, content_hash, gateway::reconcile_post};
    let channel = state["channel"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("routine channel unavailable"))?;
    let bot = state["bot"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("routine bot unavailable"))?;
    let nonce = state["nonce"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("routine nonce unavailable"))?;
    let mut payload = card(None, channel, state);
    let message = match state["post"].as_str() {
        Some("prepared") => {
            save_routine_card(
                pool,
                id,
                json!({"post":"posting","post_started_at":chrono::Utc::now()}),
            )
            .await?;
            payload["nonce"] = json!(nonce);
            payload["enforce_nonce"] = json!(true);
            let message =
                http::dispatch_channel_card(http, ChannelId::new(channel), &payload).await?;
            anyhow::ensure!(
                message.channel_id.get() == channel && message.author.id.get() == bot,
                "routine card receipt did not match its destination"
            );
            message.id.get()
        }
        Some("posting") => {
            let started: chrono::DateTime<chrono::Utc> =
                serde_json::from_value(state["post_started_at"].clone())?;
            let text = payload["components"][0]["components"][0]["content"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("routine card content unavailable"))?;
            let time = format!("\n**실행 중** · <t:{}:", state["start"]);
            let legacy = crate::domain::outbound::alert_origin::legacy_mailbox_content(text)
                .replacen(&format!("{time}t>"), &format!("{time}f>"), 1);
            match reconcile_post(
                http,
                channel,
                nonce,
                Some(bot),
                &[&content_hash(text), &content_hash(&legacy)],
                started,
            )
            .await
            {
                CardPostReconcile::Found(id) => id,
                CardPostReconcile::Transient(_) => {
                    return Err(anyhow::anyhow!("routine card reconciliation deferred"));
                }
                CardPostReconcile::Missing(_)
                | CardPostReconcile::Ambiguous(_)
                | CardPostReconcile::Permanent(_) => {
                    save_routine_card(pool, id, json!({"post":"unknown"})).await?;
                    return Ok(None);
                }
            }
        }
        Some("posted" | "done") => return Ok(state["message_id"].as_u64()),
        _ => return Ok(None),
    };
    save_routine_card(pool, id, json!({"post":"posted","message_id":message})).await?;
    Ok(Some(message))
}

async fn routine_card_terminal(
    pool: &sqlx::PgPool,
    state: &Value,
) -> anyhow::Result<Option<Value>> {
    use crate::services::routines::discord_log::{failure_reason, resume_guidance};
    type RoutineRunRow = (String, bool, Option<i64>, i64, Option<String>, bool, bool);

    let Some(channel) = state["channel"].as_u64() else {
        return Ok(None);
    };
    let agent = state["agent_id"].as_str().unwrap_or_default();
    let origin = state["origin_id"].as_str().unwrap_or_default();
    let provider = state["provider"].as_str().unwrap_or_default();
    if agent.is_empty() || origin.is_empty() || provider.is_empty() {
        return Ok(None);
    }
    let cancelled =
        |done: i64| json!({"phase":"cancelled","done":done,"failure_reason":"실행이 중단됐어요."});
    if let Some(receipt) =
        crate::db::turns::find_agent_input_receipt(pool, origin, agent, &[channel.to_string()])
            .await?
        && receipt.channel_id == channel.to_string()
        && receipt.provider.as_deref() == Some(provider)
        && receipt.terminal_confirmed_at.timestamp() >= state["start"].as_i64().unwrap_or(i64::MAX)
    {
        let done = receipt.terminal_confirmed_at.timestamp();
        return Ok(Some(match receipt.terminal_outcome.as_str() {
            "completed" => json!({"phase":"success","done":done}),
            "cancelled" => cancelled(done),
            "retained" => {
                json!({"phase":"failed","done":done,"failure_reason":"실행을 마치지 못하고 보관됐어요."})
            }
            _ => {
                json!({"phase":"failed","done":done,"failure_reason":"AI 실행을 마치지 못했어요."})
            }
        }));
    }
    let run: Option<RoutineRunRow> = sqlx::query_as(
        "SELECT CASE WHEN rr.status='skipped' AND rr.result_json->>'reason'='stopped'
            THEN 'cancelled' ELSE rr.status END, CASE WHEN rr.status='interrupted' THEN
            (COALESCE(rr.run_spec->'one_shot'='true'::jsonb, false) OR (rr.run_spec ? 'watch_checkpoint' AND NOT rr.run_spec ? 'input_absent'))
            AND r.status='enabled' AND r.next_due_at IS NOT NULL
          ELSE r.status='enabled' AND rr.next_retry_at IS NOT DISTINCT FROM r.next_due_at AND rr.next_retry_at IS NOT NULL END,
          CASE WHEN rr.status='failed' AND r.status='paused' AND r.pause_reason='failure' THEN FLOOR(EXTRACT(EPOCH FROM r.updated_at))::bigint END,
          FLOOR(EXTRACT(EPOCH FROM COALESCE(rr.finished_at, rr.updated_at)))::bigint, rr.error,
          r.schedule IS NOT NULL, COALESCE(r.requester_channel_id=$3 AND r.requester_agent_id=r.agent_id
            AND (r.expires_at IS NULL OR r.expires_at > clock_timestamp()), false)
         FROM routine_runs rr JOIN routines r ON r.id=rr.routine_id
         WHERE rr.id=$1 OR (rr.routine_id=(SELECT routine_id FROM routine_runs WHERE id=$1)
            AND rr.run_spec->>'input_origin'=$2) ORDER BY rr.started_at DESC LIMIT 1",
    )
    .bind(state["run_id"].as_str())
    .bind(origin)
    .bind(channel.to_string())
    .fetch_optional(pool)
    .await?;
    Ok(match run {
        Some((status, false, _, done, ..)) if status == "cancelled" => Some(cancelled(done)),
        Some((status, false, paused_at, done, error, scheduled, in_channel))
            if matches!(status.as_str(), "failed" | "interrupted" | "skipped") =>
        {
            let failure =
                failure_reason(error.as_deref(), "예약 실행을 시작하거나 마치지 못했어요.");
            let reason = if let Some(paused_at) = paused_at {
                let seconds = crate::config::snapshot()
                    .map_or(0, |config| config.routines.failure_pause_auto_resume_secs);
                let guide = if in_channel {
                    format!(" {}", resume_guidance(scheduled))
                } else {
                    String::new()
                };
                let auto = if seconds > 0 && scheduled {
                    let at = paused_at.saturating_add_unsigned(seconds);
                    format!(" <t:{at}:F> 이후에는 자동으로 켜져요.")
                } else {
                    String::new()
                };
                format!("{failure}\n예약 작업이 멈췄어요.{guide}{auto}")
            } else if status == "interrupted" {
                "중간에 끊김".to_owned()
            } else {
                failure.to_owned()
            };
            Some(json!({"phase":"failed","done":done,"failure_reason":reason}))
        }
        None => Some(
            json!({"phase":"failed","done":chrono::Utc::now().timestamp(),"failure_reason":"예약 실행 기록을 확인하지 못했어요."}),
        ),
        _ => None,
    })
}

pub async fn refresh_routine_cards(
    registry: &HealthRegistry,
    pool: &sqlx::PgPool,
) -> anyhow::Result<bool> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT a.id,a.entity_id FROM audit_logs a
         LEFT JOIN LATERAL (SELECT status,owner_instance_id FROM intake_session_owners
           WHERE provider=a.detail->>'provider' AND raw_channel_id=a.detail->>'channel'
           ORDER BY generation DESC LIMIT 1) o ON true
         WHERE a.entity_type='routine_card' AND a.detail->>'post' IN ('prepared','posting','posted')
           AND (o.status IS DISTINCT FROM 'active' OR o.owner_instance_id=$1)
           AND NOT EXISTS (SELECT FROM global_stop) ORDER BY a.id",
    )
    .bind(crate::services::cluster::node_registry::resolve_self_instance_id_without_config())
    .fetch_all(pool)
    .await?;
    let mut pending = false;
    for (id, origin) in rows {
        let checked = async {
            let observed: Value = sqlx::query_scalar(
                "SELECT detail FROM audit_logs WHERE id=$1 AND entity_type='routine_card'",
            )
            .bind(id)
            .fetch_one(pool)
            .await?;
            let observed_post = observed["post"].as_str().unwrap_or_default();
            if !matches!(observed_post, "prepared" | "posting" | "posted") {
                return Ok::<bool, anyhow::Error>(false);
            }
            let terminal = routine_card_terminal(pool, &observed).await?;
            if observed_post == "posted" && terminal.is_none() {
                return Ok(false);
            }

            let lease = uuid::Uuid::new_v4().simple().to_string();
            let mut tx = pool.begin().await?;
            sqlx::query("SELECT pg_advisory_xact_lock(hashtext('routine_card'), hashtext($1))")
                .bind(&origin)
                .execute(&mut *tx)
                .await?;
            let now_epoch: i64 =
                sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp()))::bigint")
                    .fetch_one(&mut *tx)
                    .await?;
            let state: Value = sqlx::query_scalar(
                "SELECT detail FROM audit_logs WHERE id=$1 AND entity_type='routine_card'",
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
            let post = state["post"].as_str().unwrap_or_default().to_owned();
            if !matches!(post.as_str(), "prepared" | "posting" | "posted")
                || (post == "posted" && terminal.is_none())
            {
                tx.commit().await?;
                return Ok(false);
            }
            if routine_card_lease_active(&state, now_epoch) {
                tx.commit().await?;
                return Ok(true);
            }
            claim_routine_card_lease(&mut *tx, id, &lease, now_epoch + ROUTINE_CARD_LEASE_SECS)
                .await?;
            tx.commit().await?;

            let mut guard = RoutineCardLeaseGuard::new(pool.clone(), id, lease.clone());
            let result = async {
                let field = |key: &str| {
                    state[key]
                        .as_u64()
                        .ok_or_else(|| anyhow::anyhow!("routine card address unavailable"))
                };
                let channel = field("channel")?;
                let http = send_gate::original_with_parent(
                    registry,
                    (channel, field("guild")?, field("bot")?),
                    false,
                    state["parent"].as_u64(),
                )
                .await
                .map_err(|(status, _)| anyhow::anyhow!("{status}"))?;
                if post == "prepared" {
                    use crate::services::routines::provider_choice::AgentProviderChannels;
                    let provider = crate::domain::provider::ProviderKind::from_str(
                        state["provider"].as_str().unwrap_or_default(),
                    )
                    .ok_or_else(|| anyhow::anyhow!("routine provider unavailable"))?;
                    let parent = state["parent"].as_u64().unwrap_or(channel);
                    let channels = AgentProviderChannels::load(
                        pool,
                        state["agent_id"].as_str().unwrap_or_default(),
                    )
                    .await
                    .map_err(|_| anyhow::anyhow!("routine agent binding unavailable"))?;
                    let bound = channels
                        .registered_parent(parent, Some(&provider))
                        .is_some_and(|(kind, _)| kind == provider);
                    let selected =
                        send_gate::provider_http(registry, &provider, ChannelId::new(parent))
                            .await
                            .map_err(|_| anyhow::anyhow!("routine provider unavailable"))?;
                    let current =
                        adk_runtime::services::discord_http::admitted(selected.get_current_user())
                            .await?;
                    if !bound || current.id.get() != field("bot")? {
                        save_routine_card(pool, id, json!({"post":"unknown"})).await?;
                        return Ok(());
                    }
                }
                let Some(message) = routine_card_post(pool, &http, id, &state).await? else {
                    return Ok(());
                };
                let Some(terminal) = terminal else {
                    return Ok(());
                };
                let mut updated = state.clone();
                for (key, value) in terminal
                    .as_object()
                    .ok_or_else(|| anyhow::anyhow!("invalid routine terminal"))?
                {
                    updated[key] = value.clone();
                }
                match http::dispatch_channel_edit(
                    &http,
                    ChannelId::new(channel),
                    MessageId::new(message),
                    card(None, channel, &updated),
                )
                .await
                {
                    Ok(_) => {}
                    Err(error)
                        if http::is_unknown_message(&error) || http::is_archived_thread(&error) => {
                    }
                    Err(error) => return Err(error.into()),
                }
                save_routine_card(
                    pool,
                    id,
                    json!({
                        "post": "done",
                        "phase": updated["phase"],
                        "failure_reason": updated["failure_reason"],
                    }),
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            }
            .await;
            let _ = release_routine_card_lease(pool, id, &lease).await;
            guard.disarm();
            result.map(|()| false)
        };
        pending |= !matches!(
            tokio::time::timeout(std::time::Duration::from_secs(15), checked).await,
            Ok(Ok(false))
        );
    }
    Ok(pending)
}

pub async fn component(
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
        if click == Click::Restart {
            let pool = super::local_api::delegation_pool()?;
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
        Ok(result.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(mut state: Value, stage: RequestStage) -> String {
        let origin = DelegationOrigin::parse("dlg:7340920:0123456789abcdef:worker").unwrap();
        state["title"] = json!("위임 · 점검");
        state["card"] = json!({"id":"121","guild":999});
        state["start"] = json!(10);
        state["progress_step"] = json!(stage as i64);
        let payload = card(Some(&origin), 103, &state);
        let text = payload["components"][0]["components"][0]["content"].as_str();
        let line = text.unwrap().lines().nth(2).unwrap();
        line.split("**").nth(1).unwrap().to_owned()
    }

    #[test]
    fn cancelled_card_tells_whether_the_work_had_started() {
        let state = json!({"phase":"cancelled","done":75});
        assert_eq!(
            status(state.clone(), RequestStage::Queued),
            "시작 전에 취소"
        );
        assert_eq!(status(state, RequestStage::Read), "중단");
    }

    #[test]
    fn transfer_card_tells_whether_the_work_has_started() {
        let state = json!({"hold":true});
        let queued = status(state.clone(), RequestStage::Queued);
        assert_eq!(queued, "이관 대기");
        assert_eq!(status(state, RequestStage::Read), "진행 중 · 이관 대기");
    }
}

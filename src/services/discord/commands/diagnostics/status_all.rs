use super::{Context, Error};
use crate::services::cluster::node_registry::{SELF_INSTANCE_ID, list_worker_nodes};
use crate::services::discord::turn_presence::supervisor;
use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude::{ChannelType, GuildId, Http, Permissions, UserId};
use serde_json::Value;
use sqlx::Row;
use std::collections::{BTreeSet, HashMap};

pub(super) async fn report(ctx: Context<'_>) -> Result<String, Error> {
    let pool = ctx.data().shared.pg_pool.as_ref().ok_or("pool")?;
    let ttl = crate::config::runtime_config().cluster.lease_ttl_secs;
    let nodes = list_worker_nodes(pool, ttl).await?;
    let rows = crate::db::agent_read::list_open_session_rows(pool).await?;
    let gid = ctx.guild_id().ok_or("guild")?;
    let health = ctx.data().shared.health_registry().ok_or("health")?;
    let all = health.unbound_runtime_snapshot().await.entries;
    let ready = all.iter().flat_map(|b| b.1.http.cached_serenity_ctx.get());
    let joined = ready.filter(|bot| bot.cache.guilds().contains(&gid));
    let bots: Vec<&Http> = joined.map(|bot| &*bot.http).collect();
    let visible = visible_channels(&bots, gid, ctx.author().id).await?;
    let mut sessions = Sessions::new();
    for row in &rows {
        let channel: Option<&str> = row.try_get("runtime_channel_id")?;
        if let Some(id) = channel.filter(|id| visible.contains_key(*id)) {
            let seen = sessions.entry(id).or_default();
            *seen = (*seen).max((row.try_get("last_heartbeat")?, row.try_get("instance_id")?));
        }
    }
    let here = SELF_INSTANCE_ID.get().map(String::as_str);
    Ok(render(sessions, &nodes, &supervisor::snapshot(), here))
}

type Visible = HashMap<String, Permissions>;

async fn visible_channels(bots: &[&Http], gid: GuildId, user: UserId) -> Result<Visible, Error> {
    let mut visible = HashMap::new();
    for http in bots {
        let guild = admitted(http.get_guild(gid)).await?;
        let member = admitted(http.get_member(gid, user)).await?;
        for channel in admitted(http.get_channels(gid)).await? {
            let rights = guild.user_permissions_in(&channel, &member);
            if rights.contains(Permissions::VIEW_CHANNEL) {
                visible.insert(channel.id.to_string(), rights);
            }
        }
        for thread in admitted(http.get_guild_active_threads(gid)).await?.threads {
            if let Some(&rights) = thread.parent_id.and_then(|p| visible.get(&p.to_string()))
                && (thread.kind != ChannelType::PrivateThread
                    || rights.contains(Permissions::MANAGE_THREADS)
                    || admitted(http.get_thread_channel_member(thread.id, user, false))
                        .await
                        .is_ok_and(|m| m.user_id == user && m.id == thread.id))
            {
                visible.insert(thread.id.to_string(), rights);
            }
        }
    }
    Ok(visible)
}

type Sessions<'a> = HashMap<&'a str, (Option<&'a str>, Option<&'a str>)>;

fn render(sessions: Sessions<'_>, nodes: &[Value], local: &Value, here: Option<&str>) -> String {
    let mut lines = BTreeSet::new();
    let (mut idle, mut unknown) = (0, 0);
    for (id, (_, owner)) in sessions {
        let presence = if owner.is_some() && owner != here {
            let online = nodes
                .iter()
                .find(|n| n["instance_id"].as_str() == owner && n["status"] == "online");
            &online.unwrap_or(&Value::Null)["capabilities"]["channel_presence"]
        } else {
            local
        };
        if presence.is_null() {
            lines.insert((-1, "다른 컴퓨터의 상태를 읽지 못했습니다.\n".into()));
        }
        let state = presence[id][0].as_str().unwrap_or("unknown");
        idle += i32::from(state == "idle");
        unknown += i32::from(state == "unknown");
        let (order, label) = match state {
            "blocked" => (0, "답 기다림"),
            "working" => (1, "작업 중"),
            "done" => (2, "끝남"),
            _ => continue,
        };
        let at = presence[id][1].as_i64();
        let since = at.map_or(String::new(), |at| format!(" <t:{at}:R>"));
        lines.insert((order, format!("<#{id}> {label}{since}\n")));
    }
    let mut text = String::new();
    for (i, (_, line)) in lines.iter().enumerate() {
        if text.len() + line.len() > 1900 {
            text.push_str(&format!("외 {}개\n", lines.len() - i));
            break;
        }
        text.push_str(line);
    }
    format!("{text}쉬는 채널 {idle}개, 확인 안 된 채널 {unknown}개")
}

#[cfg(test)]
mod tests;

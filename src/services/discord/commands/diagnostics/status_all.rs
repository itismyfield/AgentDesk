use super::{Context, Error};
use crate::db::session_status::{AWAITING_BG, AWAITING_USER, is_active_status};
use crate::services::cluster::node_registry::list_worker_nodes;
use crate::services::discord::shared_state::health_ports::UnboundRuntimeSnapshot;
use crate::services::discord::{decision_forums, turn_presence::supervisor};
use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude::{ChannelType, GuildId, Http, Permissions, UserId};
use serde_json::Value;
use sqlx::Row;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

pub(super) async fn report(ctx: Context<'_>) -> Result<(String, Option<String>), Error> {
    let gid = ctx.guild_id().ok_or("guild")?;
    let pool = ctx.data().shared.pg_pool.as_ref().ok_or("pool")?;
    let health = ctx.data().shared.health_registry().ok_or("health")?;
    let all = health.unbound_runtime_snapshot().await;
    let cluster = crate::config::runtime_config().cluster;
    for_member(pool, all, gid, ctx.author().id, &cluster).await
}

async fn for_member(
    pool: &sqlx::PgPool,
    all: UnboundRuntimeSnapshot,
    gid: GuildId,
    user: UserId,
    cluster: &crate::config::ClusterConfig,
) -> Result<(String, Option<String>), Error> {
    let bots = all
        .entries
        .into_iter()
        .filter_map(|(_, bot)| crate::services::discord::outbound::bot_http::bot(&bot.http));
    let visible = visible_channels(bots, gid, user).await?;
    let nodes = list_worker_nodes(pool, cluster.lease_ttl_secs).await?;
    let rows = crate::db::agent_read::list_open_session_rows(pool).await?;
    let mut sessions = Sessions::new();
    for row in &rows {
        let channel: Option<&str> = row.try_get("runtime_channel_id")?;
        if let Some(id) = channel.filter(|id| visible.contains_key(*id)) {
            let seen = sessions.entry(id).or_default();
            let heartbeat = row.try_get("last_heartbeat")?;
            if heartbeat >= seen.0 {
                *seen = (
                    heartbeat,
                    row.try_get("instance_id")?,
                    row.try_get("status")?,
                );
            }
        }
    }
    let standalone = (!cluster.enabled).then(supervisor::snapshot);
    Ok(render(sessions, &nodes, standalone.as_ref()))
}

pub(super) async fn visible_channels(
    bots: impl IntoIterator<Item = Arc<Http>>,
    gid: GuildId,
    user: UserId,
) -> Result<HashMap<String, Permissions>, Error> {
    let mut visible = HashMap::new();
    for http in bots {
        let guild = match admitted(http.get_guild(gid)).await {
            Err(e) if matches!(decision_forums::status(&e), Some(403 | 404)) => continue,
            result => result?,
        };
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

type Sessions<'a> = HashMap<&'a str, (Option<&'a str>, Option<&'a str>, &'a str)>;

fn render(
    sessions: Sessions<'_>,
    nodes: &[Value],
    standalone: Option<&Value>,
) -> (String, Option<String>) {
    let mut lines = BTreeSet::new();
    let (mut idle, mut unknown) = (0, 0);
    for (id, (_, owner, status)) in sessions {
        let presence = standalone.or_else(|| {
            nodes
                .iter()
                .find(|n| n["instance_id"].as_str() == owner && n["status"] == "online")
                .map(|n| &n["capabilities"]["channel_presence"])
        });
        if presence.is_none() && owner.is_some() {
            lines.insert((-1, "다른 컴퓨터의 상태를 읽지 못했습니다.\n".into()));
            unknown += 1;
            continue;
        }
        let signal = &presence.unwrap_or(&Value::Null)[id];
        let (state, at) = match signal[0].as_str().unwrap_or("unknown") {
            "unknown" if is_active_status(status) || status == AWAITING_BG => ("working", None),
            "unknown" if status == AWAITING_USER => ("blocked", None),
            state => (state, signal[1].as_i64()),
        };
        idle += i32::from(state == "idle");
        unknown += i32::from(state == "unknown");
        let (order, label) = match state {
            "blocked" => (0, "답 기다림"),
            "working" => (1, "작업 중"),
            "done" => (2, "끝남"),
            _ => continue,
        };
        let since = at.map_or(String::new(), |at| format!(" <t:{at}:R>"));
        lines.insert((order, format!("<#{id}> {label}{since}\n")));
    }
    let mut text = String::from("## 전체 채널 상태\n");
    let summary = format!("쉬는 채널 {idle}개, 확인 안 된 채널 {unknown}개");
    for (i, (_, line)) in lines.iter().enumerate() {
        if text.len() + line.len() > 1800 {
            let full = lines.iter().map(|(_, s)| s.as_str()).collect::<String>() + &summary;
            text.push_str(&format!("외 {}개\n", lines.len() - i));
            return (text + &summary, Some(full));
        }
        text.push_str(line);
    }
    (text + &summary, None)
}

#[cfg(test)]
mod tests;

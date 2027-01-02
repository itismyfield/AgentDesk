use poise::serenity_prelude::{
    self as serenity,
    http::{LightMethod, Request, Route},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::server::routes::AppState;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, clap::ValueEnum)]
pub(crate) enum ChannelKind {
    #[default]
    Text,
    Forum,
}

pub(crate) async fn create_forum(
    state: &AppState,
    http: &serenity::Http,
    guild: serenity::GuildId,
    name: &str,
    category_id: Option<&str>,
    topic: Option<&str>,
) -> Result<Value, String> {
    let raw = category_id.ok_or("--kind forum needs --category-id")?;
    let category = raw
        .parse()
        .map(serenity::ChannelId::new)
        .map_err(|err| format!("invalid category id {raw:?}: {err}"))?;
    let pool =
        (state.pg_pool.as_ref()).ok_or("--kind forum needs PostgreSQL for its create journal")?;
    let config = &state.config.discord.decisions;
    let forum = crate::services::chat::decision_forums::resolve_or_create(
        pool, http, config, guild, category, name, topic,
    )
    .await
    .map_err(|error| error.to_string())?;
    Ok(json!({
        "id": forum.id.to_string(),
        "name": forum.name,
        "kind": "forum",
        "category_id": category.get().to_string(),
        "created": forum.created,
    }))
}

pub(crate) async fn delete_channel(
    state: &AppState,
    http: &serenity::Http,
    guild: serenity::GuildId,
    channel_id: u64,
    expected_name: &str,
) -> Result<Value, String> {
    if expected_name.is_empty() {
        return Err("channel name must not be empty".into());
    }
    let pool = state
        .pg_pool
        .as_ref()
        .ok_or("channel-delete requires PostgreSQL to verify channel and thread registrations")?;
    let target = serenity::ChannelId::new(channel_id);
    let route = Route::Channel { channel_id: target };
    let channel: Value = http
        .fire(Request::new(route, LightMethod::Get))
        .await
        .map_err(|err| format!("read channel {target}: {err}"))?;
    let actual_id = serenity::ChannelId::deserialize(&channel["id"])
        .map_err(|err| format!("invalid id for channel {target}: {err}"))?;
    if actual_id != target {
        return Err(format!(
            "channel id mismatch: expected {target}, got {actual_id}"
        ));
    }
    let actual_guild = serenity::GuildId::deserialize(&channel["guild_id"])
        .map_err(|_| format!("channel {target} is outside a Discord guild"))?;
    if actual_guild != guild {
        return Err(format!(
            "channel {target} belongs to guild {actual_guild}, expected {guild}"
        ));
    }
    let actual_name = channel["name"]
        .as_str()
        .ok_or_else(|| format!("channel {target} has no name"))?;
    if actual_name != expected_name {
        return Err(format!(
            "channel {target} name mismatch: expected {expected_name:?}, got {actual_name:?}"
        ));
    }
    let kind = channel["type"].as_u64();
    if kind == Some(4) {
        return Err(format!(
            "channel {target} is a category; refusing channel-delete"
        ));
    }
    let thread_parent = if matches!(kind, Some(10..=12)) {
        channel["parent_id"]
            .as_str()
            .and_then(|raw| raw.parse::<u64>().ok())
            .filter(|id| *id != 0)
    } else {
        None
    };
    if let Some(reason) = config_binding_reason(&state.config, channel_id, Some(actual_name)) {
        return Err(format!(
            "channel {target} is bound in config ({reason}); refusing delete"
        ));
    }
    if let Some(parent) = thread_parent
        && let Some(reason) = config_binding_reason(&state.config, parent, None)
    {
        return Err(format!(
            "thread {target} belongs to bound channel {parent} ({reason}); refusing delete"
        ));
    }
    if let Some(reason) = db_registration_reason(pool, channel_id, thread_parent).await? {
        return Err(format!(
            "channel {target} is registered in database ({reason}); refusing delete"
        ));
    }
    let deleted: Value = http
        .fire(Request::new(route, LightMethod::Delete))
        .await
        .map_err(|err| format!("delete channel {target}: {err}"))?;
    let deleted_id = serenity::ChannelId::deserialize(&deleted["id"])
        .map_err(|err| format!("Discord did not confirm deletion of channel {target}: {err}"))?;
    if deleted_id != target {
        return Err(format!(
            "Discord returned unexpected deleted channel id {deleted_id} for {target}"
        ));
    }
    Ok(json!({
        "id": target.to_string(),
        "guild_id": actual_guild.to_string(),
        "name": actual_name,
        "deleted": true,
    }))
}

fn config_binding_reason(
    config: &crate::config::Config,
    channel_id: u64,
    channel_name: Option<&str>,
) -> Option<&'static str> {
    let domain_id = crate::domain::ids::ChannelId::new(channel_id);
    if crate::services::channel_roles::config_projection::find_channel_binding(
        config,
        domain_id,
        channel_name,
    )
    .is_some()
    {
        return Some("agent channel binding");
    }
    if config
        .remote_agents
        .bindings
        .iter()
        .any(|binding| binding.channel_id == Some(channel_id))
    {
        return Some("remote_agents binding");
    }
    let id = channel_id.to_string();
    if config
        .discord
        .secretary_channels
        .iter()
        .any(|entry| entry.trim() == id)
    {
        return Some("secretary channel");
    }
    if config
        .discord
        .decisions
        .forums_by_category
        .values()
        .any(|entry| entry.trim() == id)
    {
        return Some("decision forum");
    }
    if config
        .session_hosts
        .tmux_channels
        .iter()
        .any(|entry| entry.trim() == id)
    {
        return Some("session_hosts tmux channel");
    }
    if let Some(tui_o) = &config.tui_o
        && (tui_o.alert_channel_id == Some(channel_id)
            || tui_o.writer.channels.contains(&channel_id)
            || tui_o.writer.dormant_channels.contains(&channel_id)
            || tui_o.turn.channels.contains(&channel_id))
    {
        return Some("tui_o channel");
    }
    None
}

async fn db_registration_reason(
    pool: &sqlx::PgPool,
    channel_id: u64,
    thread_parent: Option<u64>,
) -> Result<Option<&'static str>, String> {
    let id = channel_id.to_string();
    let mut agent_targets = vec![id.clone()];
    if let Some(parent) = thread_parent {
        agent_targets.push(parent.to_string());
    }
    let reason = match sqlx::query_scalar::<_, Option<String>>(
        "SELECT CASE
            WHEN EXISTS (
                SELECT 1 FROM agents
                WHERE BTRIM(COALESCE(discord_channel_id, '')) = ANY($2)
                   OR BTRIM(COALESCE(discord_channel_alt, '')) = ANY($2)
                   OR BTRIM(COALESCE(discord_channel_cc, '')) = ANY($2)
                   OR BTRIM(COALESCE(discord_channel_cdx, '')) = ANY($2)
                   OR EXISTS (
                       SELECT 1
                       FROM jsonb_each_text(
                           CASE WHEN jsonb_typeof(provider_channels) = 'object'
                                THEN provider_channels ELSE '{}'::jsonb END
                       )
                       WHERE BTRIM(value) = ANY($2)
                   )
            ) THEN 'agent'
            WHEN EXISTS (SELECT 1 FROM sessions WHERE channel_id = $1 OR thread_channel_id = $1)
              OR EXISTS (SELECT 1 FROM external_threads WHERE thread_id = $1)
              OR EXISTS (SELECT 1 FROM intake_session_owners WHERE raw_channel_id = $1 AND status = 'active')
              THEN 'session'
            WHEN EXISTS (SELECT 1 FROM decision_forums WHERE forum_id = $1)
              OR EXISTS (SELECT 1 FROM remote_agent_requests WHERE origin_channel_id = $1 AND settled_at IS NULL)
              THEN 'forum_or_remote'
            END",
    )
    .bind(&id)
    .bind(&agent_targets)
    .fetch_one(pool)
    .await
    .map_err(|err| format!("check channel registrations: {err}"))?
    .as_deref()
    {
        Some("agent") => Some("registered agent channel"),
        Some("session") => Some("registered session or thread"),
        Some("forum_or_remote") => Some("registered forum or open remote mailbox"),
        _ => None,
    };
    Ok(reason)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{
        Json, Router, extract::Path, http::StatusCode, response::IntoResponse, routing::get,
    };
    use clap::Parser;
    use poise::serenity_prelude::HttpBuilder;
    use serde_json::json;

    use super::*;
    use crate::cli::args::{Commands, DiscordAction};
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::test_support::wait::{WAIT_CAP, await_within};

    #[derive(Parser)]
    struct Probe {
        #[command(subcommand)]
        command: Commands,
    }

    #[tokio::test]
    async fn channel_delete_requires_exact_match_and_refuses_bound_channels_pg() {
        let parse = |args: &[&str]| {
            Probe::try_parse_from(
                ["agentdesk", "discord", "channel-delete"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
        };
        match parse(&["100", "--name", "stale-external"]).unwrap().command {
            Commands::Discord {
                action:
                    DiscordAction::ChannelDelete {
                        channel_id,
                        name,
                        guild_id,
                    },
            } => {
                assert_eq!(channel_id.get(), 100);
                assert_eq!(name, "stale-external");
                assert!(guild_id.is_none());
            }
            _ => panic!("expected channel-delete command"),
        }
        match parse(&["100", "--expect-name", "stale-external", "--guild-id", "10"])
            .unwrap()
            .command
        {
            Commands::Discord {
                action: DiscordAction::ChannelDelete { guild_id, .. },
            } => assert_eq!(guild_id.as_deref(), Some("10")),
            _ => panic!("expected channel-delete alias"),
        }
        assert!(parse(&["100"]).is_err());
        assert!(parse(&["0", "--name", "stale-external"]).is_err());

        let channels: Arc<Vec<(u64, u64, &'static str, u64, Option<u64>)>> = Arc::new(vec![
            (100, 10, "stale-external", 0, None),
            (101, 10, "bound-agent", 0, None),
            (102, 10, "bound-alias", 0, None),
            (103, 10, "pickle-live", 0, None),
            (104, 10, "secretary-live", 0, None),
            (105, 10, "forum-live", 0, None),
            (106, 10, "db-agent-ch", 0, None),
            (107, 10, "db-session-ch", 0, None),
            (108, 10, "db-thread-ch", 11, Some(107)),
            (109, 10, "bound-parent-thread", 11, Some(101)),
            (110, 10, "external-thread-ch", 11, Some(100)),
            (111, 10, "open-remote-ch", 0, None),
            (112, 10, "category-ch", 4, None),
            (113, 99, "foreign-guild", 0, None),
            (114, 10, "retired-remote", 0, None),
            (115, 10, "db-provider-ch", 0, None),
            (116, 10, "tui-o-ch", 0, None),
            (117, 10, "db-forum-ch", 0, None),
            (118, 10, "tmux-ch", 0, None),
        ]);
        let deletes = Arc::new(Mutex::new(Vec::<u64>::new()));
        let get_channels = Arc::clone(&channels);
        let del_channels = Arc::clone(&channels);
        let del_log = Arc::clone(&deletes);
        let app = Router::new().route(
            "/api/v10/channels/{id}",
            get(move |Path(id): Path<u64>| {
                let channels = Arc::clone(&get_channels);
                async move {
                    let Some(&(_, guild_id, name, kind, parent_id)) =
                        channels.iter().find(|entry| entry.0 == id)
                    else {
                        return StatusCode::NOT_FOUND.into_response();
                    };
                    let mut body = json!({
                        "id": id.to_string(),
                        "guild_id": guild_id.to_string(),
                        "name": name,
                        "type": kind,
                    });
                    if let Some(parent) = parent_id {
                        body["parent_id"] = json!(parent.to_string());
                    }
                    Json(body).into_response()
                }
            })
            .delete(move |Path(id): Path<u64>| {
                let channels = Arc::clone(&del_channels);
                let del_log = Arc::clone(&del_log);
                async move {
                    let Some(&(_, _, name, _, _)) = channels.iter().find(|entry| entry.0 == id)
                    else {
                        return StatusCode::NOT_FOUND.into_response();
                    };
                    del_log.lock().unwrap().push(id);
                    Json(json!({ "id": id.to_string(), "name": name })).into_response()
                }
            }),
        );
        let listener = await_within(tokio::net::TcpListener::bind("127.0.0.1:0"), WAIT_CAP)
            .await
            .unwrap();
        let http = HttpBuilder::new("test-token")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_cc, provider_channels)
             VALUES ('db-agent', 'DB Agent', 'claude', '106', '{\"codex\":\"115\"}'::jsonb)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (session_key, agent_id, provider, status, channel_id)
             VALUES ('s-ch', 'db-agent', 'claude', 'idle', '107')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (session_key, agent_id, provider, status, channel_id, thread_channel_id)
             VALUES ('s-th', 'db-agent', 'claude', 'idle', '107', '108')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO external_threads (thread_id) VALUES ('110')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO decision_forums (guild_id, category_id, forum_name, state, forum_id)
             VALUES ('10', '501', 'decisions', 'ready', '117')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO remote_agent_requests
             (request_id, discord_message_id, origin_guild_id, origin_channel_id, reply_bot_identity,
              service, home_node, mailbox, request_text, input_digest, accepted_at, deadline_at)
             VALUES ($1, '901', '10', '111', '30', 'pickle', 'single-node',
                     '127.0.0.1:1|127.0.0.1:2', 'open', 'd1', now(), now() + interval '10 minutes')",
        )
        .bind(uuid::Uuid::new_v4())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO remote_agent_requests
             (request_id, discord_message_id, origin_guild_id, origin_channel_id, reply_bot_identity,
              service, home_node, mailbox, request_text, input_digest, accepted_at, deadline_at,
              state, terminal_digest, settled_at, outbox_id)
             VALUES ($1, '902', '10', '114', '30', 'dot', 'single-node',
                     '127.0.0.1:1|127.0.0.1:2', 'done', 'd2', now() - interval '1 hour', now(),
                     'final', 'td', now(), 902)",
        )
        .bind(uuid::Uuid::new_v4())
        .execute(&pool)
        .await
        .unwrap();

        let config: crate::config::Config = serde_json::from_value(json!({
            "server": {},
            "agents": [{
                "id": "cfg-agent",
                "name": "Config Agent",
                "provider": "claude",
                "channels": {
                    "claude": { "id": "101" },
                    "codex": { "aliases": ["bound-alias"] }
                }
            }],
            "discord": {
                "guild_id": "10",
                "secretary_channels": ["104"],
                "decisions": {
                    "forums_by_category": { "500": "105" }
                }
            },
            "tui_o": {
                "alert_channel_id": 116
            },
            "session_hosts": {
                "tmux_channels": ["118"]
            },
            "remote_agents": {
                "mailbox": {
                    "home_node": "single-node",
                    "register": "127.0.0.1:1",
                    "replies": "127.0.0.1:2"
                },
                "bindings": [{
                    "channel_id": 103,
                    "ingress_bot_user_id": 6,
                    "reply_bot": "pickle",
                    "service": "pickle"
                }]
            }
        }))
        .unwrap();

        let broadcast_tx = crate::eventbus::new_broadcast();
        let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());
        let guild = serenity::GuildId::new(10);
        let without_db = AppState {
            pg_pool: None,
            config: Arc::new(config.clone()),
            broadcast_tx: broadcast_tx.clone(),
            batch_buffer: batch_buffer.clone(),
            health_registry: None,
            cluster_instance_id: None,
        };
        assert!(
            await_within(
                delete_channel(&without_db, &http, guild, 100, "stale-external"),
                WAIT_CAP
            )
            .await
            .is_err()
        );

        let state = AppState {
            pg_pool: Some(pool.clone()),
            config: Arc::new(config),
            broadcast_tx,
            batch_buffer,
            health_registry: None,
            cluster_instance_id: None,
        };
        for (id, name, reason) in [
            (100, "", "empty name"),
            (100, "stale-external ", "trailing space"),
            (100, "STALE-EXTERNAL", "case mismatch"),
            (100, "wrong-name", "different name"),
            (101, "bound-agent", "config agent channel id"),
            (102, "bound-alias", "config agent alias"),
            (103, "pickle-live", "remote_agents binding"),
            (104, "secretary-live", "secretary channel"),
            (105, "forum-live", "decision forum"),
            (106, "db-agent-ch", "db agents channel"),
            (107, "db-session-ch", "db sessions channel"),
            (108, "db-thread-ch", "db sessions thread"),
            (109, "bound-parent-thread", "thread under bound parent"),
            (110, "external-thread-ch", "db external thread"),
            (111, "open-remote-ch", "open remote request"),
            (112, "category-ch", "category channel"),
            (113, "foreign-guild", "foreign guild"),
            (115, "db-provider-ch", "db provider_channels"),
            (116, "tui-o-ch", "tui_o alert channel"),
            (117, "db-forum-ch", "db decision forum"),
            (118, "tmux-ch", "session_hosts tmux channel"),
        ] {
            let result =
                await_within(delete_channel(&state, &http, guild, id, name), WAIT_CAP).await;
            assert!(result.is_err(), "expected refusal for {id} ({reason})");
        }
        assert!(deletes.lock().unwrap().is_empty());

        for (id, name) in [(100, "stale-external"), (114, "retired-remote")] {
            let result = await_within(delete_channel(&state, &http, guild, id, name), WAIT_CAP)
                .await
                .unwrap();
            assert_eq!(result["id"], json!(id.to_string()));
            assert_eq!(result["guild_id"], json!("10"));
            assert_eq!(result["name"], json!(name));
            assert_eq!(result["deleted"], json!(true));
        }
        assert_eq!(*deletes.lock().unwrap(), [100, 114]);

        server.abort();
        pool.close().await;
        db.drop().await;
    }
}

use std::sync::Arc;

use adk_discord::services::discord::a2ui::DiscordMessage;
use anyhow::{Context, Result, anyhow, bail};
use futures::future::BoxFuture;
use poise::serenity_prelude::{
    AutoArchiveDuration, ChannelId, ChannelType, CreateThread, EditThread, Error, Http, StatusCode,
};
use serde_json::json;
use sqlx::PgPool;

use super::{HealthRegistry, HttpStart, ThreadTurnRuntime, resolve_bot_http};
use crate::db::postgres::PooledAdvisoryLock;
use crate::domain::provider::ProviderKind;
use crate::services::discord::SharedData;
use crate::services::discord::adk_session::registered_channel_fallback_name;
use crate::services::discord::agentdesk_config::thread_inheritance_enabled;
use crate::services::discord::http::{dispatch_channel_card, dispatch_untrusted_channel_text};
use crate::services::discord::router::HeadlessTurnStartError;
use crate::services::discord::session_runtime::resolve_channel_name;
use crate::services::discord::settings::validate_bot_channel_routing;
use crate::services::routines::discord_port::{
    RoutineBotHttpPort, RoutineBotHttpResult, RoutineInputTarget, RoutineNotice,
    RoutineTurnStartOutcome, RoutineTurnStartRequest, RoutineTurnStartStatus,
};
use crate::services::routines::store::INPUT_LOCK;

pub(crate) fn routine_http_target(http: Arc<Http>) -> RoutineInputTarget {
    let open = http.clone();
    let read = http.clone();
    let reopen = http.clone();
    let category = http.clone();
    let notice = http.clone();
    RoutineInputTarget::new(
        http,
        move |parent, name, private, strict| {
            let http = open.clone();
            Box::pin(async move {
                let parent = ChannelId::new(parent);
                let kind = if private {
                    ChannelType::PrivateThread
                } else {
                    ChannelType::PublicThread
                };
                let builder = CreateThread::new(name.chars().take(100).collect::<String>())
                    .kind(kind)
                    .auto_archive_duration(AutoArchiveDuration::OneDay);
                let thread = adk_runtime::services::discord_http::admitted(
                    parent.create_thread(&*http, builder),
                )
                .await
                .map_err(|error| {
                    if strict {
                        error.into()
                    } else {
                        anyhow!("discord create thread in {}: {error}", parent.get())
                    }
                })?;
                let verified =
                    thread.parent_id == Some(parent) && thread.kind == kind && thread.id != parent;
                if !verified && strict {
                    bail!("input thread does not match its parent and requested type");
                }
                if verified {
                    crate::services::channel_roles::config_projection::remember_thread_parent(
                        thread.id, parent,
                    );
                }
                Ok(thread.id.get())
            })
        },
        move |thread| {
            let http = read.clone();
            Box::pin(async move {
                read_thread_parent(&http, ChannelId::new(thread))
                    .await
                    .map(|parent| parent.map(ChannelId::get))
                    .map_err(|error| {
                        let transient = !matches!(&error, poise::serenity_prelude::Error::Http(http)
                            if http.status_code().is_some_and(|status| status.is_client_error()));
                        (transient, error.to_string())
                    })
            })
        },
        move |thread| {
            let http = reopen.clone();
            Box::pin(async move {
                let awake = EditThread::new().archived(false).locked(false);
                match adk_runtime::services::discord_http::admitted(
                    ChannelId::new(thread).edit_thread(&*http, awake),
                )
                .await
                {
                    Ok(_) => Ok(true),
                    Err(Error::Http(gone)) if gone.status_code() == Some(StatusCode::NOT_FOUND) => {
                        Ok(false)
                    }
                    Err(error) => Err(error.into()),
                }
            })
        },
        move |channel| {
            let http = category.clone();
            Box::pin(async move {
                match adk_discord::services::discord::session_runtime::timed_channel_read(
                    &http,
                    ChannelId::new(channel),
                    "decision_target",
                )
                .await
                {
                    Ok(read) => Ok(read.guild().is_some_and(|by| by.parent_id.is_some())),
                    Err(Error::Http(gone)) if gone.status_code() == Some(StatusCode::NOT_FOUND) => {
                        Ok(false)
                    }
                    Err(error) => Err(error.into()),
                }
            })
        },
        move |channel, content| {
            let http = notice.clone();
            Box::pin(async move { post_routine_notice(&http, channel, content).await })
        },
    )
}

pub(crate) async fn read_thread_parent(
    http: &poise::serenity_prelude::Http,
    thread: poise::serenity_prelude::ChannelId,
) -> Result<Option<poise::serenity_prelude::ChannelId>, poise::serenity_prelude::Error> {
    use adk_runtime::services::session_host::surface_policy::VerifiedSurface;
    use poise::serenity_prelude::{Channel, ChannelId};
    match adk_runtime::services::discord_http::admitted(thread.to_channel(http)).await? {
        Channel::Guild(channel) if channel.id == thread => {
            crate::services::channel_roles::config_projection::remember_channel_identity(&channel);
            Ok(VerifiedSurface::checked_parent(&channel).map(ChannelId::new))
        }
        _ => Ok(None),
    }
}

impl RoutineBotHttpPort for HealthRegistry {
    fn resolve<'a>(&'a self, bot: &'a str) -> BoxFuture<'a, RoutineBotHttpResult> {
        Box::pin(async move { resolve_bot_http(self, bot).await.map(routine_http_target) })
    }

    fn input_target<'a>(
        &'a self,
        provider: &'a str,
        parent_channel_id: u64,
        thread: bool,
    ) -> BoxFuture<'a, Result<RoutineInputTarget>> {
        Box::pin(async move {
            let kind = ProviderKind::from_str(provider)
                .ok_or_else(|| anyhow!("unknown routine channel provider"))?;
            if parent_channel_id == 0 {
                bail!("invalid routine input channel");
            }
            let parent = ChannelId::new(parent_channel_id);
            let owner = super::runtime_resolve::resolve_direct_channel_shared(self, parent, &kind)
                .await
                .map_err(anyhow::Error::msg)?;
            let (owner_http, _) = ready_owner(&owner)?;
            if crate::config::remote_agents::blocks_local(parent_channel_id, None) {
                bail!(crate::config::remote_agents::LOCAL_BLOCKED);
            }
            let name = if thread {
                let name = resolve_channel_name(&owner_http, parent).await?;
                if !thread_inheritance_enabled(parent, name.as_deref()) {
                    bail!("routine thread does not inherit the parent channel policy");
                }
                name
            } else {
                owner
                    .core
                    .lock()
                    .await
                    .sessions
                    .get(&parent)
                    .and_then(|session| session.channel_name.clone())
                    .or_else(|| registered_channel_fallback_name(parent, &kind))
            };
            let settings = owner.settings.read().await;
            if owner.provider != kind || settings.provider != kind {
                bail!("routine target provider differs from channel binding");
            }
            validate_bot_channel_routing(&settings, &kind, parent, name.as_deref(), false)
                .map_err(|error| anyhow!("routine bot cannot route this channel: {error:?}"))?;
            Ok(routine_http_target(owner_http))
        })
    }

    fn post_notice<'a>(
        &'a self,
        target: &'a RoutineInputTarget,
        channel: u64,
        content: RoutineNotice,
    ) -> BoxFuture<'a, Result<u64>> {
        Box::pin(target.post_notice(channel, content))
    }

    fn start_agent_turn<'a>(
        &'a self,
        target: &'a RoutineInputTarget,
        request: RoutineTurnStartRequest,
    ) -> BoxFuture<'a, Result<RoutineTurnStartOutcome>> {
        Box::pin(start_routine_turn(self, target, request))
    }
}

async fn post_routine_notice(http: &Http, channel: u64, content: RoutineNotice) -> Result<u64> {
    if channel == 0 {
        bail!("invalid routine notice channel");
    }
    let channel = ChannelId::new(channel);
    let message = match content {
        RoutineNotice::Text(text) => dispatch_untrusted_channel_text(http, channel, text).await,
        RoutineNotice::Detection(text) => {
            let card = DiscordMessage::container(
                vec![json!({"type":10,"content":text})],
                json!({"parse":[]}),
            );
            dispatch_channel_card(http, channel, &card).await
        }
    }
    .map_err(crate::services::discord::http::classify_discord_post_error)
    .map_err(|error| anyhow!("{error}"))?;
    Ok(message.id.get())
}

fn ready_owner(owner: &SharedData) -> Result<(Arc<Http>, &PgPool)> {
    if !super::routine_ports::owner_reconciled(owner) {
        bail!("routine channel owner is not reconciled");
    }
    let pool = owner
        .pg_pool
        .as_ref()
        .context("routine channel owner database unavailable")?;
    owner
        .http
        .cached_bot_token
        .get()
        .filter(|token| !token.is_empty())
        .context("routine channel owner token unavailable")?;
    let context = owner
        .http
        .cached_serenity_ctx
        .get()
        .context("routine channel owner context unavailable")?;
    Ok((context.http.clone(), pool))
}

async fn start_routine_turn(
    registry: &HealthRegistry,
    target: &RoutineInputTarget,
    request: RoutineTurnStartRequest,
) -> Result<RoutineTurnStartOutcome> {
    if request.channel_id == 0 || request.parent_channel_id == 0 {
        bail!("invalid routine input channel");
    }
    let parent = ChannelId::new(request.parent_channel_id);
    let channel = ChannelId::new(request.channel_id);
    let provider = ProviderKind::from_str(&request.provider)
        .ok_or_else(|| anyhow!("unknown routine channel provider"))?;
    let thread = if channel != parent {
        let thread = ThreadTurnRuntime::startable(registry, parent, &provider, channel)
            .await
            .map_err(anyhow::Error::msg)?;
        if !target.owns(ready_owner(&thread.shared)?.0) {
            bail!("routine thread ownership could not be verified");
        }
        Some(thread)
    } else {
        None
    };
    let start = HttpStart::prepare(
        registry,
        channel,
        &provider,
        thread,
        None,
        Some(RoutineTurnStartRequest::SOURCE.to_owned()),
        Some(request.metadata()),
    )
    .await?;
    let (http, pool) = ready_owner(start.shared())?;
    if !target.owns(http) {
        bail!("routine channel owner changed before start");
    }
    let lock = PooledAdvisoryLock::acquire(pool, INPUT_LOCK, &request.origin_id).await?;
    let (turn_id, status) = match start
        .previous(pool, &request.origin_id)
        .await
        .map_err(anyhow::Error::msg)?
    {
        Some((turn_id, status)) => (turn_id, status),
        None => {
            let outcome = start
                .preserving_prompt_whitespace()
                .start_after_ready(request.prompt, async {
                    request
                        .admission
                        .check()
                        .await
                        .map_err(|error| HeadlessTurnStartError::Conflict(error.to_string()))
                })
                .await?;
            (outcome.turn_id, outcome.status.as_str())
        }
    };
    if let Err(error) = lock.unlock().await {
        tracing::warn!(%error, "routine input admission unlock failed");
    }
    let status = match status {
        "started" => RoutineTurnStartStatus::Started,
        "accepted" => RoutineTurnStartStatus::Accepted,
        "queued" => RoutineTurnStartStatus::Queued,
        "injected" => RoutineTurnStartStatus::Injected,
        status => bail!("routine turn was not accepted: {status}"),
    };
    Ok(RoutineTurnStartOutcome { turn_id, status })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::test_fixtures::discord_http::MockDiscord;

    #[test]
    fn routine_hint_cannot_replace_verified_parent_after_failed_send_pg() {
        use crate::config::snapshot_reader_support::{Fixture, isolated};
        isolated(|| {
            let fixture = Fixture::new();
            let config = "agents:
  - id: actual
    name: Actual
    link_previews: true
    channels:
      claude: {id: '6551003'}
  - id: split-agent
    name: Split
    channels:
      codex: {id: '6551002'}";
            fixture.install(config, config);
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(assert_failed_routine_edit());
        });
    }

    async fn assert_failed_routine_edit() {
        use crate::services::discord::{
            outbound::send_gate::attempt_manual_delivery, session_runtime::timed_channel_read,
        };
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::raw_sql(
            "INSERT INTO agents (id, name, provider, discord_channel_cc, discord_channel_cdx)
                 VALUES ('split-agent', 'split agent', 'claude', '6551001', '6551002');
             INSERT INTO routines (id, script_ref, name, agent_id, provider, discord_thread_id, status)
                 VALUES ('codex-routine', 'r.js', 'codex routine', 'split-agent', 'codex', '6551009', 'enabled');",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mock = MockDiscord::start_with(Arc::new(|_, path| {
            let channel = serde_json::json!({
                "id": "6551009", "type": 11, "guild_id": "42",
                "name": "routine", "parent_id": "6551003"
            });
            path.ends_with("/channels/6551009")
                .then_some((200, channel))
        }))
        .await;
        let thread = ChannelId::new(6551009);
        timed_channel_read(&mock.http, thread, "routine_thread")
            .await
            .unwrap();
        let text = "https://example.test";
        let send = || dispatch_untrusted_channel_text(&mock.http, thread, text.to_owned());
        send().await.unwrap();
        let result = attempt_manual_delivery(
            &HealthRegistry::new(),
            Some(&pool),
            ("channel:6551009", text, "routine-runtime", "command"),
            (None, None),
            Default::default(),
        )
        .await;
        assert!(matches!(result, Err(("503 Service Unavailable", _))));
        send().await.unwrap();
        let writes = mock.requests_for(thread.get());
        let posts: Vec<_> = writes.iter().filter(|w| w.starts_with("POST ")).collect();
        assert_eq!(posts.len(), 2);
        for write in posts {
            let payload: serde_json::Value =
                serde_json::from_str(write.splitn(3, ' ').nth(2).unwrap()).unwrap();
            assert_eq!(payload["flags"], 0, "{write}");
        }
        pool.close().await;
        db.drop().await;
    }
}

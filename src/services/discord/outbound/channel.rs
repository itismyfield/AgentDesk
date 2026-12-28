use crate::domain::ids::ChannelId;
use crate::logging::intake_stage::Span;
use crate::services::channel_roles::config_projection::remember_channel_identity;
use crate::services::discord::id_bridge::{self, channel_info};
use crate::services::discord::outbound::rest::channel as fetch_channel;
use crate::services::discord::session_runtime::known_thread_parent;
use crate::services::discord::shared_state::ChannelCache;
use crate::services::discord::shared_state::channel::{ChannelRead, GuildKind, ReadFailure};
use adk_runtime::services::discord_http::REQUEST_LIMIT;
use poise::serenity_prelude as serenity;
use std::sync::Arc;
use tokio::time::Instant;

type ChannelReads = std::cell::RefCell<Vec<(Arc<serenity::Http>, serenity::Channel)>>;

tokio::task_local! {
    static INTAKE_READS: Option<ChannelReads>;
    static INTAKE_DEADLINE: std::cell::Cell<Option<Instant>>;
}

pub fn scope_intake_reads<F: Future>(enabled: bool, handler: F) -> impl Future<Output = F::Output> {
    scope_read_deadline(enabled.then(|| Instant::now() + REQUEST_LIMIT), handler)
}

pub fn scope_read_deadline<F: Future>(
    deadline: Option<Instant>,
    handler: F,
) -> impl Future<Output = F::Output> {
    INTAKE_DEADLINE.scope(
        deadline.into(),
        INTAKE_READS.scope(deadline.map(|_| ChannelReads::default()), handler),
    )
}

pub fn read_deadline() -> Option<Instant> {
    INTAKE_DEADLINE
        .try_with(std::cell::Cell::get)
        .ok()
        .flatten()
}

pub fn restart_intake_reads() {
    let _ = INTAKE_READS.try_with(|reads| reads.as_ref().map(|cache| cache.borrow_mut().clear()));
    if read_deadline().is_some_and(|deadline| deadline <= Instant::now()) {
        let _ =
            INTAKE_DEADLINE.try_with(|deadline| deadline.set(Some(Instant::now() + REQUEST_LIMIT)));
    }
}

async fn fresh_channel_read(
    http: &Arc<serenity::Http>,
    channel: ChannelId,
    stage: &'static str,
) -> Result<serenity::Channel, serenity::Error> {
    INTAKE_READS
        .scope(None, timed_channel_read(http, channel, stage))
        .await
}

pub async fn timed_channel_read(
    http: &Arc<serenity::Http>,
    channel: ChannelId,
    stage: &'static str,
) -> Result<serenity::Channel, serenity::Error> {
    let timing = Span::current(stage);
    let cached = INTAKE_READS.try_with(|reads| {
        reads
            .as_ref()?
            .borrow()
            .iter()
            .find(|(client, value)| {
                Arc::ptr_eq(client, http) && id_bridge::channel_id(value.id()) == channel
            })
            .map(|(_, value)| value.clone())
    });
    if let Ok(Some(value)) = cached {
        timing.finish("cached");
        return Ok(value);
    }
    let read = fetch_channel(http, channel, "read");
    let response = match read_deadline() {
        Some(deadline) if deadline <= Instant::now() => {
            Err(serenity::Error::Other("intake read deadline exceeded"))
        }
        Some(deadline) => tokio::time::timeout_at(deadline, read)
            .await
            .unwrap_or(Err(serenity::Error::Other("intake read deadline exceeded"))),
        None => read.await,
    };
    let result = match &response {
        Ok(_) => "read",
        Err(serenity::Error::Http(error)) => match error.status_code().map(|code| code.as_u16()) {
            Some(403) => "forbidden",
            Some(429) => "rate_limited",
            Some(_) => "http_error",
            None => "no_http_response",
        },
        Err(_) => "read_failed",
    };
    timing.finish(result);
    if let Ok(value) = &response
        && id_bridge::channel_id(value.id()) == channel
    {
        if let serenity::Channel::Guild(channel) = value {
            remember_channel_identity(&channel_info(channel));
        }
        let _ = INTAKE_READS.try_with(|reads| {
            if let Some(reads) = reads {
                reads.borrow_mut().push((http.clone(), value.clone()));
            }
        });
    }
    response
}

pub fn is_actual_thread_kind(kind: poise::serenity_prelude::ChannelType) -> bool {
    use poise::serenity_prelude::ChannelType;
    matches!(
        kind,
        ChannelType::PublicThread | ChannelType::PrivateThread | ChannelType::NewsThread
    )
}

pub fn interaction_binding(
    channel_id: crate::domain::ids::ChannelId,
    payload: Option<&serenity::PartialChannel>,
) -> Option<crate::domain::ids::ChannelId> {
    match payload.filter(|channel| id_bridge::channel_id(channel.id) == channel_id) {
        Some(channel) if !is_actual_thread_kind(channel.kind) => Some(channel_id),
        Some(channel) if channel.parent_id.is_some() => {
            channel.parent_id.map(id_bridge::channel_id)
        }
        _ => known_thread_parent(channel_id).map(crate::domain::ids::ChannelId::new),
    }
}

#[cfg(test)]
mod tests {
    use super::is_actual_thread_kind;
    use poise::serenity_prelude::ChannelType;

    #[test]
    fn actual_thread_classification_includes_news_threads() {
        assert!(is_actual_thread_kind(ChannelType::PublicThread));
        assert!(is_actual_thread_kind(ChannelType::PrivateThread));
        assert!(is_actual_thread_kind(ChannelType::NewsThread));
        assert!(!is_actual_thread_kind(ChannelType::Text));
    }
}

impl From<&serenity::Error> for ReadFailure {
    fn from(error: &serenity::Error) -> Self {
        Self {
            status: match error {
                serenity::Error::Http(http) => http.status_code().map(|s| s.as_u16()),
                _ => None,
            },
            missing: matches!(error, serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response))
                if response.status_code.as_u16() == 404 && response.error.code == 10003),
            detail: error.to_string(),
        }
    }
}

impl From<&serenity::Channel> for ChannelRead {
    fn from(value: &serenity::Channel) -> Self {
        use serenity::ChannelType;
        match value {
            serenity::Channel::Guild(gc) => {
                let kind = match gc.kind {
                    ChannelType::Text => GuildKind::Text,
                    ChannelType::PublicThread | ChannelType::PrivateThread => {
                        if gc
                            .thread_metadata
                            .as_ref()
                            .is_some_and(|m| !m.archived && !m.locked)
                        {
                            GuildKind::OpenThread
                        } else {
                            GuildKind::ClosedThread
                        }
                    }
                    _ => GuildKind::Other,
                };
                Self::Guild(channel_info(gc), kind)
            }
            serenity::Channel::Private(dm) => Self::Private(id_bridge::channel_id(dm.id)),
            other => Self::Other(id_bridge::channel_id(other.id())),
        }
    }
}

impl From<&Arc<serenity::Cache>> for ChannelCache {
    fn from(cache: &Arc<serenity::Cache>) -> Self {
        let (category, cache) = (cache.clone(), cache.clone());
        Self {
            category: Arc::new(move |guild, parent| {
                let guild = category.guild(serenity::GuildId::new(guild))?;
                guild
                    .channels
                    .get(&id_bridge::sdk_channel(parent))
                    .map(|c| c.name.clone())
            }),
            name: Arc::new(move |id| {
                let id = id_bridge::sdk_channel(id);
                cache.guilds().into_iter().find_map(|guild| {
                    let guild = cache.guild(guild)?;
                    let thread = || guild.threads.iter().find(|t| t.id == id);
                    Some(guild.channels.get(&id).or_else(thread)?.name.clone())
                })
            }),
        }
    }
}

mod turn {
    use super::{
        ChannelRead, ReadFailure, fetch_channel, fresh_channel_read, id_bridge, serenity,
        timed_channel_read,
    };
    use crate::services::discord::agy_delivery::recovery_ports::RecordedPort;
    use crate::services::discord::outbound::o_writer_io::GatewayPort;
    use crate::services::discord::shared_state::{TurnIo, channel::ReadMode};
    use adk_runtime::services::discord_http::admitted;
    use std::sync::Arc;

    impl From<&Arc<serenity::Http>> for TurnIo {
        fn from(http: &Arc<serenity::Http>) -> Self {
            let read = http.clone();
            let recorded = http.clone();
            let archive = http.clone();
            let notify = http.clone();
            let recap = http.clone();
            let upload = http.clone();
            Self {
                read: Arc::new(move |channel, mode| {
                    let http = read.clone();
                    Box::pin(async move {
                        let result = match mode {
                            ReadMode::Direct => {
                                admitted(id_bridge::sdk_channel(channel).to_channel(&http)).await
                            }
                            ReadMode::Timed(stage) => {
                                timed_channel_read(&http, channel, stage).await
                            }
                            ReadMode::Fresh(stage) => {
                                fresh_channel_read(&http, channel, stage).await
                            }
                            ReadMode::Thread => fetch_channel(&http, channel, "thread").await,
                        };
                        result
                            .as_ref()
                            .map(ChannelRead::from)
                            .map_err(ReadFailure::from)
                    })
                }),
                replay: GatewayPort::replay_io(http),
                recorded: Arc::new(move |scope, verified_alarm_input| {
                    let http = recorded.clone();
                    Box::pin(async move {
                        let port = GatewayPort::for_recorded_turn(&http, scope).await?;
                        Ok(RecordedPort::bind(
                            port.with_verified_alarm_input(verified_alarm_input),
                        ))
                    })
                }),
                archive: Arc::new(move |shared, provider, channel, previous| {
                    crate::services::discord::thread_api::archive_replaced_session(
                        &shared.http,
                        provider,
                        channel,
                        (previous, None),
                        Some(&archive),
                    )
                }),
                notify: Arc::new(move |channel, notice| {
                    let http = notify.clone();
                    Box::pin(async move {
                        crate::services::discord::http::send_channel_message(
                            &http, channel, &notice,
                        )
                        .await
                        .map(drop)
                        .map_err(|e| e.to_string())
                    })
                }),
                upload_status: Arc::new(move |shared, channel, text| {
                    let http = upload.clone();
                    Box::pin(async move {
                        crate::services::discord::discord_io::rate_limit_wait(
                            &shared.api_timestamps,
                            channel,
                        )
                        .await;
                        let _ = crate::services::discord::http::dispatch_channel_message(
                            &http,
                            channel,
                            serenity::CreateMessage::new().content(text),
                        )
                        .await;
                    })
                }),
                delete_recap: Arc::new(move |channel, message| {
                    let http = recap.clone();
                    Box::pin(async move {
                        crate::services::discord::http::delete_captured_idle_recap_card(
                            &http, channel, message,
                        )
                        .await;
                    })
                }),
            }
        }
    }

    impl From<&serenity::Context> for TurnIo {
        fn from(ctx: &serenity::Context) -> Self {
            (&ctx.http).into()
        }
    }

    use crate::services::discord::{Data, queue_io::transport::QueueTransport};

    impl<'a> QueueTransport<'a> {
        pub fn for_command(data: &'a Data, ctx: &'a serenity::Context) -> Self {
            let http = data.shared.provider_http(ctx);
            let ctx = data
                .shared
                .http
                .cached_serenity_ctx
                .get()
                .or_else(|| Arc::ptr_eq(&http, &ctx.http).then_some(ctx));
            Self {
                io: (&http).into(),
                cache: ctx.map(|c| (&c.cache).into()),
                gateway: ctx.map(Into::into),
                token: &data.token,
            }
        }
    }
}

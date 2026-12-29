use super::session_runtime::is_actual_thread_kind as is_thread;
use super::*;
use crate::services::channel_roles::config_projection::{
    channel_name, remember_channel_name, remember_thread_parent,
};
use crate::services::discord::commands::autocomplete::{mark_routed, query_deadline, routed_name};
use crate::services::discord::id_bridge;
use crate::services::discord::outbound::rest::channel as fetch_channel;
use crate::services::discord::text_reply;

struct ChannelPolicy {
    binding: ChannelId,
    name: Option<String>,
    provider_name: Option<String>,
    is_dm: bool,
}

struct ChannelInfo {
    name: Option<String>,
    kind: serenity::ChannelType,
    parent: Option<ChannelId>,
}

enum Route {
    Allowed(Option<String>),
    Rejected(ChannelPolicy),
    Unverified,
}

pub(super) async fn check(ctx: Context<'_>) -> Result<bool, Error> {
    if ctx.guild_id().is_none() {
        return Ok(false);
    }
    let poise::Context::Application(app) = ctx else {
        let settings = ctx.data().shared.settings.read().await.clone();
        return Ok(provider_handles_channel(
            &ctx.serenity_context().into(),
            &ctx.data().provider,
            &settings,
            id_bridge::channel_id(ctx.channel_id()),
        )
        .await);
    };
    let deadline = query_deadline(ctx).await;
    if routed_name(ctx).await.is_some() {
        return Ok(true);
    }
    let route = tokio::time::timeout_at(deadline.into(), route(ctx, app.interaction))
        .await
        .unwrap_or(Route::Unverified);
    if let Route::Allowed(name) = route {
        mark_routed(ctx, name).await;
        return Ok(true);
    }
    tracing::info!(channel_id = %ctx.channel_id(), provider = ctx.data().provider.as_str(), command = %ctx.command().name, "CMD-GUARD: rejecting slash command");
    let binding = match &route {
        Route::Rejected(channel) => channel.binding,
        _ => session_runtime::interaction_binding(
            id_bridge::channel_id(ctx.channel_id()),
            app.interaction.channel.as_ref(),
        )
        .unwrap_or(id_bridge::channel_id(ctx.channel_id())),
    };
    if !settings::bot_settings_allow_channel(&*ctx.data().shared.settings.read().await, binding) {
        return Ok(false);
    }
    match app.interaction_type {
        poise::CommandInteractionType::Autocomplete => {
            app.interaction
                .create_response(
                    ctx.serenity_context(),
                    serenity::CreateInteractionResponse::Autocomplete(
                        serenity::CreateAutocompleteResponse::new(),
                    ),
                )
                .await?;
        }
        poise::CommandInteractionType::Command => {
            let content = match route {
                Route::Rejected(_) => "이 채널에서 이 명령을 사용할 권한이 없어요.",
                _ => "이 채널 담당 여부를 확인하지 못했어요. 잠시 후 다시 시도해 주세요.",
            };
            text_reply::send(
                ctx,
                poise::CreateReply::default()
                    .content(content)
                    .ephemeral(true),
            )
            .await?;
        }
    }
    Ok(false)
}

async fn route(ctx: Context<'_>, interaction: &serenity::CommandInteraction) -> Route {
    let Ok(channel) = channel_policy(
        ctx.serenity_context(),
        interaction.guild_id,
        id_bridge::channel_id(interaction.channel_id),
        interaction.channel.as_ref(),
        &interaction.data.name,
        None,
    )
    .await
    else {
        return Route::Unverified;
    };
    let settings = ctx.data().shared.settings.read().await.clone();
    if validates(&settings, &ctx.data().provider, &channel) {
        Route::Allowed(channel.provider_name.map(|name| {
            if channel.binding == id_bridge::channel_id(ctx.channel_id()) {
                name
            } else {
                session_runtime::synthetic_thread_channel_name(
                    &name,
                    id_bridge::channel_id(ctx.channel_id()),
                )
            }
        }))
    } else {
        Route::Rejected(channel)
    }
}

fn validates(
    settings: &DiscordBotSettings,
    provider: &ProviderKind,
    channel: &ChannelPolicy,
) -> bool {
    settings::validate_bot_channel_routing_with_provider_channel(
        settings,
        provider,
        channel.binding,
        channel.name.as_deref(),
        channel.provider_name.as_deref(),
        channel.is_dm,
    )
    .is_ok()
}

fn is_dm(kind: serenity::ChannelType) -> bool {
    matches!(
        kind,
        serenity::ChannelType::Private | serenity::ChannelType::GroupDm
    )
}

impl ChannelInfo {
    fn complete(&self) -> bool {
        is_dm(self.kind)
            || (self.name.is_some() && (!is_thread(self.kind) || self.parent.is_some()))
    }
}

async fn channel_info(
    ctx: &serenity::Context,
    guild_id: Option<serenity::GuildId>,
    providers: Option<&[&serenity::Context]>,
    id: ChannelId,
    payload: Option<&serenity::PartialChannel>,
) -> Result<ChannelInfo, ()> {
    if let Some(channel) = payload {
        if id_bridge::channel_id(channel.id) != id {
            return Err(());
        }
        let info = ChannelInfo {
            name: channel.name.clone(),
            kind: channel.kind,
            parent: channel.parent_id.map(id_bridge::channel_id).or_else(|| {
                (providers.is_some() && is_thread(channel.kind))
                    .then(|| session_runtime::interaction_binding(id, payload))
                    .flatten()
            }),
        };
        if info.complete()
            || (providers.is_some() && (!is_thread(info.kind) || info.parent.is_some()))
        {
            return Ok(info);
        }
    }
    let cached = std::iter::once(ctx)
        .chain(providers.unwrap_or_default().iter().copied())
        .find_map(|source| {
            let guild = source.cache.guild(guild_id?)?;
            guild
                .channels
                .get(&id_bridge::sdk_channel(id))
                .or_else(|| {
                    guild
                        .threads
                        .iter()
                        .find(|thread| id_bridge::channel_id(thread.id) == id)
                })
                .map(|channel| ChannelInfo {
                    name: Some(channel.name.clone()),
                    kind: channel.kind,
                    parent: channel.parent_id.map(id_bridge::channel_id),
                })
        });
    if let Some(channel) = cached.filter(ChannelInfo::complete) {
        return Ok(channel);
    }
    if providers.is_some() {
        return Err(());
    }
    let read = fetch_channel(&ctx.http, id, "command");
    let info = match read.await.map_err(|_| ())? {
        serenity::Channel::Guild(channel) => ChannelInfo {
            name: Some(channel.name),
            kind: channel.kind,
            parent: channel.parent_id.map(id_bridge::channel_id),
        },
        serenity::Channel::Private(_) => ChannelInfo {
            name: None,
            kind: serenity::ChannelType::Private,
            parent: None,
        },
        _ => return Err(()),
    };
    info.complete().then_some(info).ok_or(())
}

async fn channel_policy(
    ctx: &serenity::Context,
    guild: Option<serenity::GuildId>,
    id: ChannelId,
    payload: Option<&serenity::PartialChannel>,
    command: &str,
    providers: Option<&[&serenity::Context]>,
) -> Result<ChannelPolicy, ()> {
    let restricted = !matches!(command, "stop" | "clear");
    let remote = |id| crate::config::remote_agents::binding(id).is_some();
    if restricted
        && (remote(id.get()) || session_runtime::known_thread_parent(id).is_some_and(remote))
    {
        return Err(());
    }
    let channel = channel_info(ctx, guild, providers, id, payload).await?;
    let is_dm = is_dm(channel.kind);
    let parent = channel.parent.filter(|_| is_thread(channel.kind));
    let provider_name = match parent {
        Some(parent) => {
            if parent == id || restricted && remote(parent.get()) {
                return Err(());
            }
            let name = match channel_info(ctx, guild, providers, parent, None).await {
                Ok(info) if is_thread(info.kind) => return Err(()),
                Ok(info) => info.name,
                Err(()) => providers.and_then(|_| channel_name(parent.get())),
            };
            if let Some(name) = &name {
                remember_channel_name(parent, name);
            } else if providers.is_none()
                || direct_role_binding(parent, None).is_none_or(|role| role.provider.is_none())
            {
                return Err(());
            }
            remember_thread_parent(id, parent);
            name
        }
        None => channel.name.clone(),
    };
    Ok(ChannelPolicy {
        binding: parent.unwrap_or(id),
        name: channel.name,
        provider_name,
        is_dm,
    })
}

pub(super) async fn provider_data(
    ctx: &serenity::Context,
    registry: &health::HealthRegistry,
    guild: serenity::GuildId,
    id: ChannelId,
    payload: Option<&serenity::PartialChannel>,
    command: &str,
) -> Result<Data, ()> {
    let runtimes = registry.provider_runtimes().await;
    if runtimes.is_empty() {
        return Err(());
    }
    let providers = runtimes
        .iter()
        .filter_map(|r| r.http.cached_serenity_ctx.get())
        .collect::<Vec<_>>();
    let policy = channel_policy(ctx, Some(guild), id, payload, command, Some(&providers)).await?;
    if direct_role_binding(policy.binding, policy.provider_name.as_deref()).is_none()
        && crate::config::remote_agents::binding(policy.binding.get()).is_none()
        && crate::config::remote_agents::binding(id.get()).is_none()
    {
        return Err(());
    }
    let mut selected = None;
    for shared in runtimes {
        let provider = shared.provider.clone();
        if validates(&*shared.settings.read().await, &provider, &policy) {
            if selected.is_some() {
                return Err(());
            }
            let token = shared.http.cached_bot_token.get().ok_or(())?.clone();
            selected = Some(Data {
                shared,
                provider,
                token,
            });
        }
    }
    selected.ok_or(())
}

pub(super) async fn on_error(error: poise::FrameworkError<'_, Data, Error>) {
    let (ctx, content) = match error {
        poise::FrameworkError::CommandCheckFailed { error: None, .. } => return,
        poise::FrameworkError::Command { ctx, error, .. } => {
            let error = anyhow::Error::from_boxed(error);
            let mut causes = error.chain().map(ToString::to_string).collect::<Vec<_>>();
            causes.dedup();
            tracing::error!(?causes, "Discord command failed");
            let content = causes
                .into_iter()
                .map(text_reply::command_reason)
                .collect::<Vec<_>>()
                .join(": ");
            if matches!(ctx, poise::Context::Application(_))
                && error.chain().any(|cause| {
                    matches!(cause.downcast_ref::<serenity::http::HttpError>(),
                        Some(serenity::http::HttpError::UnsuccessfulRequest(response))
                            if response.status_code.as_u16() == 404 && response.error.code == 10062)
                })
            {
                return;
            }
            (
                ctx,
                format!(
                    "명령을 실행하지 못했어요. 아래 원인을 확인한 뒤 다시 실행해 주세요.\n{content}"
                ),
            )
        }
        poise::FrameworkError::ArgumentParse {
            ctx, input, error, ..
        } => {
            tracing::warn!(%error,"Discord command argument rejected");
            let arg = input.map_or_else(String::new, |value| format!(" `{value}`"));
            (
                ctx,
                format!("입력값{arg}을 읽지 못했어요. `/help`에서 명령을 확인해 주세요."),
            )
        }
        poise::FrameworkError::CommandPanic { ctx, .. } => (
            ctx,
            "내부 오류로 명령이 중단됐어요. 잠시 뒤 다시 실행해 주세요.".to_owned(),
        ),
        other => {
            let Some(ctx) = other.ctx() else {
                tracing::error!(%other,"Discord framework error");
                return;
            };
            tracing::error!(%other,"Discord command rejected");
            (
                ctx,
                "이 명령을 처리할 수 없어요. 권한과 입력값을 확인해 주세요.".to_owned(),
            )
        }
    };
    let reply = poise::CreateReply::default()
        .allowed_mentions(serenity::CreateAllowedMentions::new())
        .ephemeral(true);
    let reply = if content.encode_utf16().count() > 2000 {
        reply
            .content("명령을 실행하지 못했어요. 첨부한 오류 내용을 확인해 주세요.")
            .attachment(serenity::CreateAttachment::bytes(
                content.into_bytes(),
                "오류.txt",
            ))
    } else {
        reply.content(content)
    };
    if let Err(error) = text_reply::send(ctx, reply).await {
        tracing::error!(%error, "Discord command error response failed");
    }
}

impl SharedData {
    pub(in crate::services::discord) async fn channel_runtime(
        &self,
        channel: ChannelId,
        provider: &ProviderKind,
    ) -> Result<Data, Error> {
        use crate::services::channel_roles::config_projection::{
            channel_name, known_thread_parent,
        };
        let parent = known_thread_parent(channel)
            .map(ChannelId::new)
            .unwrap_or(channel);
        let name = channel_name(parent.get());
        let role = settings::direct_role_binding(parent, name.as_deref())
            .ok_or("채널에 등록된 에이전트가 없어요.")?;
        let registry = self
            .health_registry()
            .ok_or("봇 연결을 확인하지 못했어요.")?;
        let mut selected = None;
        for shared in registry.all_shared_for_provider(provider).await {
            let settings = shared.settings.read().await;
            if !settings::bot_settings_allow_channel(&settings, parent)
                || settings.agent.as_deref().is_some_and(|a| {
                    !a.trim().is_empty() && !a.trim().eq_ignore_ascii_case(&role.role_id)
                })
            {
                continue;
            }
            drop(settings);
            if selected.is_some() {
                return Err("채널에 사용할 봇이 둘 이상이에요.".into());
            }
            let token = shared
                .http
                .cached_bot_token
                .get()
                .ok_or("봇이 준비되지 않았어요.")?
                .clone();
            selected = Some(Data {
                shared,
                token,
                provider: provider.clone(),
            });
        }
        selected.ok_or_else(|| "선택한 AI의 봇이 채널에 연결되지 않았어요.".into())
    }
}
impl Data {
    pub(in crate::services::discord) async fn authorized_target(
        &self,
        channel: ChannelId,
        user: crate::domain::ids::UserId,
        name: &str,
        provider: &ProviderKind,
    ) -> Result<Self, Error> {
        let data = self.shared.channel_runtime(channel, provider).await?;
        if !settings::check_auth(user, name, &data.shared, &data.token).await {
            return Err("선택한 AI를 사용할 권한이 없어요.".into());
        }
        Ok(data)
    }

    pub(in crate::services::discord) async fn selected(
        &self,
        channel: ChannelId,
        parent: ChannelId,
        stop: bool,
    ) -> Result<Option<Self>, Error> {
        let Some(pool) = self.shared.pg_pool.as_ref() else {
            return Ok(None);
        };
        let provider =
            crate::db::agents::channel_ai(pool, channel.get(), parent.get(), &self.provider, None)
                .await?;
        self.shared.transfer_waiting(channel).await?;
        let provider = if stop
            && let Some((_, Some(answering))) =
                crate::db::agents::channel_selection(pool, channel.get()).await?
        {
            answering
        } else {
            provider
        };
        if provider == self.provider {
            return Ok(None);
        }
        self.shared
            .channel_runtime(channel, &provider)
            .await
            .map(Some)
    }

    pub(in crate::services::discord) async fn choose(
        &self,
        channel: ChannelId,
        target: &ProviderKind,
    ) -> Result<(), Error> {
        let pool = self
            .shared
            .pg_pool
            .as_ref()
            .ok_or("채널 저장소가 없습니다.")?;
        let id = channel.get();
        crate::db::agents::channel_ai(pool, id, id, &self.provider, Some(target)).await?;
        self.shared.transfer_waiting(channel).await?;
        Ok(())
    }
}

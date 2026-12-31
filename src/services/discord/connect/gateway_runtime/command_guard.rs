use super::*;
use crate::services::channel_roles::config_projection::{
    channel_name, remember_channel_name, remember_thread_parent,
};
use crate::services::chat::actions::autocomplete::{mark_routed, query_deadline, routed_name};
use crate::services::chat::formatting::{Context, text_reply};
use crate::services::chat::ids;
use crate::services::chat::ids::is_actual_thread_kind as is_thread;
use crate::services::chat::outbound::channel::turn_io;
use crate::services::chat::outbound::rest::channel as fetch_channel;

struct ChannelPolicy {
    binding: ChannelId,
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
            &turn_io(&ctx.serenity_context().http),
            &ctx.data().provider,
            &settings,
            ids::channel_id(ctx.channel_id()),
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
        _ => crate::services::chat::outbound::channel::interaction_binding(
            ids::channel_id(ctx.channel_id()),
            app.interaction.channel.as_ref(),
        )
        .unwrap_or(ids::channel_id(ctx.channel_id())),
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
                Route::Rejected(channel) => {
                    let target = settings::direct_role_binding(
                        channel.binding,
                        channel.provider_name.as_deref(),
                    )
                    .and_then(|r| r.provider)
                    .or_else(crate::config_live_reload::default_channel_provider);
                    guidance(ctx, target.filter(|p| p != &ctx.data().provider))
                }
                _ => {
                    "이 채널 담당 여부를 확인하지 못했어요. 잠시 후 다시 시도해 주세요.".to_owned()
                }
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

fn guidance(ctx: Context<'_>, target: Option<ProviderKind>) -> String {
    let command = ctx
        .parent_commands()
        .iter()
        .map(|command| command.name.as_ref())
        .chain(std::iter::once(ctx.command().name.as_ref()))
        .collect::<Vec<_>>()
        .join(" ");
    match target {
        Some(provider) => format!(
            "이 채널에서는 `{}` 봇의 `/{command}` 명령을 선택해 주세요.",
            provider.as_str()
        ),
        None => format!(
            "이 봇은 처리할 수 없어요. 이 채널 담당 봇의 `/{command}` 명령을 선택해 주세요."
        ),
    }
}

async fn route(ctx: Context<'_>, interaction: &serenity::CommandInteraction) -> Route {
    let Ok(channel) = channel_policy(
        ctx.serenity_context(),
        interaction.guild_id,
        ids::channel_id(interaction.channel_id),
        interaction.channel.as_ref(),
        &interaction.data.name,
        None,
    )
    .await
    else {
        return Route::Unverified;
    };
    let settings = ctx.data().shared.settings.read().await.clone();
    if validates(&settings, &ctx.data().provider, &channel)
        && settings::receives(
            channel.binding,
            channel.provider_name.as_deref(),
            &ctx.data().provider,
        )
    {
        Route::Allowed(channel.provider_name.map(|name| {
            if channel.binding == ids::channel_id(ctx.channel_id()) {
                name
            } else {
                session_runtime::synthetic_thread_channel_name(
                    &name,
                    ids::channel_id(ctx.channel_id()),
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
    settings::validate_bot_channel_routing(
        settings,
        provider,
        channel.binding,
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
        if ids::channel_id(channel.id) != id {
            return Err(());
        }
        let info = ChannelInfo {
            name: channel.name.clone(),
            kind: channel.kind,
            parent: channel.parent_id.map(ids::channel_id).or_else(|| {
                (providers.is_some() && is_thread(channel.kind))
                    .then(|| {
                        crate::services::chat::outbound::channel::interaction_binding(id, payload)
                    })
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
                .get(&ids::sdk_channel(id))
                .or_else(|| {
                    guild
                        .threads
                        .iter()
                        .find(|thread| ids::channel_id(thread.id) == id)
                })
                .map(|channel| ChannelInfo {
                    name: Some(channel.name.clone()),
                    kind: channel.kind,
                    parent: channel.parent_id.map(ids::channel_id),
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
            parent: channel.parent_id.map(ids::channel_id),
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
        None => channel.name,
    };
    Ok(ChannelPolicy {
        binding: parent.unwrap_or(id),
        provider_name,
        is_dm,
    })
}

pub(super) async fn provider_data(
    ctx: &serenity::Context,
    registry: &status::HealthRegistry,
    guild: serenity::GuildId,
    id: ChannelId,
    payload: Option<&serenity::PartialChannel>,
    command: &str,
) -> Result<Data, &'static str> {
    let runtimes = registry.provider_runtimes().await;
    if runtimes.is_empty() {
        return Err("no_provider_runtime");
    }
    let providers = runtimes
        .iter()
        .filter_map(|r| crate::services::chat::outbound::bot_http::context(&r.http))
        .collect::<Vec<_>>();
    let policy = channel_policy(ctx, Some(guild), id, payload, command, Some(&providers))
        .await
        .map_err(|_| "channel_policy")?;
    if direct_role_binding(policy.binding, policy.provider_name.as_deref()).is_none()
        && crate::config::remote_agents::binding(policy.binding.get()).is_none()
        && crate::config::remote_agents::binding(id.get()).is_none()
    {
        return Err("unbound_channel");
    }
    policy.runtime(registry, None).await
}

impl ChannelPolicy {
    async fn runtime(
        self,
        registry: &status::HealthRegistry,
        target: Option<&ProviderKind>,
    ) -> Result<Data, &'static str> {
        let mut selected = None;
        for shared in registry.provider_runtimes().await {
            let p = &shared.provider;
            let matches = match target {
                Some(target) => target == p,
                None => settings::receives(self.binding, self.provider_name.as_deref(), p),
            };
            if matches && validates(&*shared.settings.read().await, p, &self) {
                if selected.is_some() {
                    return Err("multiple_providers");
                }
                selected = Some(shared.clone());
            }
        }
        let shared = selected.ok_or("no_matching_provider")?;
        Ok(Data {
            token: shared
                .http
                .cached_bot_token
                .get()
                .ok_or("provider_not_ready")?
                .clone(),
            provider: shared.provider.clone(),
            shared,
        })
    }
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
            "내부 오류로 명령이 중단됐어요. 잠시 뒤 다시 시도해 주세요.".to_owned(),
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
    pub(in crate::services::chat) async fn channel_runtime(
        &self,
        channel: ChannelId,
        provider: &ProviderKind,
    ) -> Result<Data, Error> {
        let id = session_runtime::known_thread_parent(channel).unwrap_or(channel.get());
        let policy = ChannelPolicy {
            binding: ChannelId::new(id),
            provider_name: channel_name(id),
            is_dm: false,
        };
        direct_role_binding(policy.binding, policy.provider_name.as_deref())
            .ok_or("채널에 등록된 에이전트가 없어요.")?;
        let registry = self
            .health_registry()
            .ok_or("봇 연결을 확인하지 못했어요.")?;
        policy
            .runtime(&registry, Some(provider))
            .await
            .map_err(|_| "선택한 AI의 봇 연결을 확인해 주세요.".into())
    }
}
impl Data {
    pub(in crate::services::chat) async fn authorized_target(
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

    pub(in crate::services::chat) async fn selected(
        &self,
        channel: ChannelId,
        parent: ChannelId,
        stop: bool,
        message_id: Option<u64>,
    ) -> Result<Option<Self>, Error> {
        let Some(pool) = self.shared.pg_pool.as_ref() else {
            return Ok(None);
        };
        if stop
            && self
                .shared
                .observed_mailbox(channel)
                .await
                .is_ok_and(|snapshot| {
                    snapshot.is_some_and(|s| {
                        s.cancel_token.is_some() && !s.active_turn_kind.is_background()
                    })
                })
        {
            return Ok(None);
        }
        crate::services::chat::terminal::clears::sync(pool, channel.get()).await?;
        let provider = crate::db::agents::resolve_channel_ai(
            pool,
            channel.get(),
            parent.get(),
            &self.provider,
            None,
            message_id,
        )
        .await?;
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

    pub(in crate::services::chat) async fn selected_for_command(
        &self,
        channel: ChannelId,
        user: crate::domain::ids::UserId,
        name: &str,
    ) -> Result<Option<Self>, Error> {
        let parent = session_runtime::known_thread_parent(channel)
            .map(ChannelId::new)
            .unwrap_or(channel);
        let selected = self.selected(channel, parent, false, None).await?;
        if let Some(target) = &selected
            && !settings::check_auth(user, name, &target.shared, &target.token).await
        {
            return Err("선택한 AI를 사용할 권한이 없어요.".into());
        }
        Ok(selected)
    }

    pub(in crate::services::chat) async fn can_switch_ai(
        &self,
        channel: ChannelId,
    ) -> Result<bool, Error> {
        let Some(pool) = &self.shared.pg_pool else {
            return Ok(false);
        };
        let parent = session_runtime::known_thread_parent(channel).unwrap_or(channel.get());
        let owners = crate::db::agents::channel_owners_on(pool, parent).await?;
        Ok(crate::db::agents::channel_switchable(&owners, None)
            .unwrap_or_else(|| settings::single_channel(ChannelId::new(parent))))
    }

    pub(in crate::services::chat) async fn choose<T>(
        &self,
        channel: ChannelId,
        target: &ProviderKind,
        prepare: impl std::future::Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        use crate::db::agents::{channel_ai, check_channel_choice};
        let Some(pool) = &self.shared.pg_pool else {
            if target == &self.provider {
                return prepare.await;
            }
            return Err("채널 저장소가 없습니다.".into());
        };
        let id = channel.get();
        let parent = session_runtime::known_thread_parent(channel).unwrap_or(id);
        let receiver =
            settings::direct_role_binding(ChannelId::new(parent), channel_name(parent).as_deref())
                .and_then(|binding| binding.provider)
                .unwrap_or_else(|| self.provider.clone());
        let current = channel_ai(pool, id, parent, &receiver, None)
            .await
            .map_err(|_| "채널 담당을 확인하지 못했어요.")?;
        if self.provider != receiver && current != self.provider {
            return Err("채널 담당이 바뀌었습니다. 다시 선택해 주세요.".into());
        }
        if target == &current {
            return prepare.await;
        }
        if !self.can_switch_ai(channel).await? {
            return Err("이 채널에서는 AI를 바꿀 수 없어요.".into());
        }
        let source = if current == self.provider {
            self.shared.clone()
        } else {
            self.shared.channel_runtime(channel, &current).await?.shared
        };
        let guard = source
            .session_transition_locks
            .acquire(channel)
            .await
            .map_err(|_| "대화 전환이 진행 중이에요. 잠시 후 다시 시도해 주세요.")?;
        let state = crate::db::agents::channel_snapshot(pool, id).await?;
        check_channel_choice(pool, &id.to_string(), &state, &current, target).await?;
        let result = prepare.await?;
        channel_ai(pool, id, parent, &current, Some(target))
            .await
            .map_err(|error| {
                tracing::warn!(%error, "channel selection commit failed");
                "대상 AI 준비 후 선택 저장을 확인하지 못했어요. /status에서 확인해 주세요."
            })?;
        drop(guard);
        self.complete_channel_switch(channel).await;
        Ok(result)
    }

    pub(in crate::services::chat) async fn complete_channel_switch(&self, channel: ChannelId) {
        if let Err(error) = self.shared.transfer_waiting(channel).await {
            tracing::warn!(%error, "queued channel transfer deferred");
            let _ = self.shared.say(
                channel,
                "새 AI의 연결과 대기 글 이관을 마치지 못해 전환을 보류했어요. 봇 연결과 로그인 상태를 확인해 주세요.",
                false,
            ).await;
        }
    }
}

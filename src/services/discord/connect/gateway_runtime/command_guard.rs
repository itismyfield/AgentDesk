use super::*;
use crate::commands::autocomplete::{mark_routed, query_deadline, routed_name};
use crate::services::channel_roles::config_projection::{
    channel_name, remember_channel_name, remember_thread_parent,
};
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
    settings::channel_runtime_for_binding(
        registry,
        policy.binding,
        policy.provider_name.as_deref(),
        policy.is_dm,
        None,
    )
    .await
}

fn error_causes(error: &anyhow::Error) -> Vec<String> {
    let mut causes = error.chain().map(ToString::to_string).collect::<Vec<_>>();
    causes.dedup();
    causes
}

fn log_event_error(event: &serenity::FullEvent, error: Error) {
    use poise::serenity_prelude::{ComponentInteractionDataKind as Kind, FullEvent};

    let mut private = Vec::new();
    let mut custom_id = None;
    let mut actor = None;
    let (kind, channel) = match event {
        FullEvent::InteractionCreate { interaction } => {
            private.push(interaction.token());
            match interaction {
                Interaction::Component(c) => {
                    custom_id = Some(c.data.custom_id.as_str());
                    actor = Some((&c.user, c.member.as_ref().and_then(|m| m.nick.as_deref())));
                    private.push(&c.message.content);
                    let kind = match &c.data.kind {
                        Kind::Button => "button",
                        Kind::StringSelect { values } => {
                            private.extend(values.iter().map(String::as_str));
                            "select"
                        }
                        Kind::Unknown(_) => "component",
                        _ => "select",
                    };
                    (kind, Some(c.channel_id))
                }
                Interaction::Modal(m) => {
                    custom_id = Some(m.data.custom_id.as_str());
                    actor = Some((&m.user, m.member.as_ref().and_then(|m| m.nick.as_deref())));
                    for field in m.data.components.iter().flat_map(|row| &row.components) {
                        if let serenity::ActionRowComponent::InputText(input) = field {
                            private.extend(input.value.as_deref());
                        }
                    }
                    ("modal", Some(m.channel_id))
                }
                _ => (event.snake_case_name(), None),
            }
        }
        FullEvent::Message { new_message: msg } => {
            actor = Some((
                &msg.author,
                msg.member.as_ref().and_then(|m| m.nick.as_deref()),
            ));
            private.push(&msg.content);
            ("message", Some(msg.channel_id))
        }
        FullEvent::ThreadDelete { thread, .. } => (event.snake_case_name(), Some(thread.id)),
        _ => (event.snake_case_name(), None),
    };
    if let Some((user, nick)) = actor {
        private.push(&user.name);
        private.extend(user.global_name.as_deref());
        private.extend(nick);
    }
    let custom_id_prefix = custom_id.map(|id| {
        id.chars()
            .take(24)
            .take_while(|&c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect::<String>()
    });
    private.extend(custom_id);
    private.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
    let mut causes = error_causes(&anyhow::Error::from_boxed(error));
    for cause in &mut causes {
        for value in &private {
            let value = value.trim();
            if !value.is_empty() && cause.contains(value) {
                *cause = cause.replace(value, "[redacted]");
            }
        }
        *cause = crate::utils::redact::redact_text(cause);
    }
    tracing::error!(
        event = event.snake_case_name(),
        kind,
        channel_id = channel.map(|id| id.get()),
        custom_id_prefix,
        ?causes,
        "Discord event handler failed"
    );
}

async fn notify_unanswered(ctx: &serenity::Context, interaction: &Interaction) {
    let kind = interaction.kind();
    let http = &ctx.http;
    match http
        .get_original_interaction_response(interaction.token())
        .await
    {
        Ok(_) => return,
        Err(e) if chat::http::is_unknown_message(&e) => {}
        Err(serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(r)))
            if r.status_code.as_u16() == 404 && r.error.code == 10015 => {}
        Err(_) => {
            tracing::warn!(?kind, "Could not check Discord interaction response");
            return;
        }
    }
    if answer_interaction(ctx, interaction, "처리하지 못했어요. 다시 눌러 주세요")
        .await
        .is_err()
    {
        tracing::warn!(?kind, "Could not send Discord interaction error notice");
    }
}

pub(super) async fn on_error(error: poise::FrameworkError<'_, Data, Error>) {
    let (ctx, content) = match error {
        poise::FrameworkError::EventHandler {
            framework,
            event,
            error,
            ..
        } => {
            log_event_error(event, error);
            if let serenity::FullEvent::InteractionCreate { interaction } = event
                && matches!(
                    interaction,
                    Interaction::Component(_) | Interaction::Modal(_)
                )
            {
                notify_unanswered(framework.serenity_context, interaction).await;
            }
            return;
        }
        poise::FrameworkError::CommandCheckFailed { error: None, .. } => return,
        poise::FrameworkError::Command { ctx, error, .. } => {
            let error = anyhow::Error::from_boxed(error);
            let causes = error_causes(&error);
            tracing::error!(?causes, "Discord command failed");
            let content = causes
                .into_iter()
                .map(crate::services::chat::prompt::text_trim::command_reason)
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

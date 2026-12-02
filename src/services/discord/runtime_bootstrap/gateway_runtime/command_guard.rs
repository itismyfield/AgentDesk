use super::*;
use crate::services::agent_recovery::{RecoveryIntake, channel_recovery_intake, fallback_provider};
use crate::services::discord::commands::autocomplete::{
    already_routed, mark_routed, query_deadline,
};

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
    Allowed,
    Rejected {
        channel: Option<ChannelPolicy>,
        target: Option<ProviderKind>,
    },
    Unverified,
}

pub(super) async fn check(ctx: Context<'_>) -> Result<bool, Error> {
    let poise::Context::Application(app) = ctx else {
        let settings = ctx.data().shared.settings.read().await.clone();
        return Ok(provider_handles_channel(
            ctx.serenity_context(),
            &ctx.data().provider,
            &settings,
            ctx.channel_id(),
        )
        .await);
    };
    let deadline = query_deadline(ctx).await;
    if (match rb_mutation_id(&[181]) {
181 => { /* MUT_CASE 181 */ !(already_routed(ctx).await) },
_ => { already_routed(ctx).await }
}) {
        return Ok(true);
    }
    let route = tokio::time::timeout_at(deadline.into(), route(ctx))
        .await
        .unwrap_or((match rb_mutation_id(&[182]) {
182 => { /* MUT_CASE 182 */ Route::Allowed },
_ => { Route::Unverified }
}));
    if (match rb_mutation_id(&[183]) {
183 => { /* MUT_CASE 183 */ !(matches!(route, Route::Allowed)) },
_ => { matches!(route, Route::Allowed) }
}) {
        match rb_mutation_id(&[184]) {
184 => { /* MUT_CASE 184 */ if false { mark_routed(ctx).await; } },
_ => { mark_routed(ctx).await; }
};
        return Ok(true);
    }
    tracing::info!(channel_id = %ctx.channel_id(), provider = ctx.data().provider.as_str(), command = %ctx.command().name, "CMD-GUARD: rejecting slash command");
    match app.interaction_type {
        poise::CommandInteractionType::Autocomplete => {
            match rb_mutation_id(&[185]) {
185 => { /* MUT_CASE 185 */ app.interaction
                .create_response(
                    ctx.serenity_context(),
                    serenity::CreateInteractionResponse::Autocomplete(
                        serenity::CreateAutocompleteResponse::new(),
                    ),
                )
                .await.ok(); },
_ => { app.interaction
                .create_response(
                    ctx.serenity_context(),
                    serenity::CreateInteractionResponse::Autocomplete(
                        serenity::CreateAutocompleteResponse::new(),
                    ),
                )
                .await?; }
};
        }
        poise::CommandInteractionType::Command => {
            let content = match route {
                Route::Rejected { channel, target } => {
                    let target = match target {
                        Some(target) => Some(target),
                        None => tokio::time::timeout_at(
                            deadline.into(),
                            target_provider(ctx, channel.as_ref()),
                        )
                        .await
                        .ok()
                        .flatten(),
                    };
                    guidance(ctx, target)
                }
                _ => "이 채널 담당 여부를 확인하지 못했어요. 잠시 후 다시 시도해 주세요.".into(),
            };
            ctx.send(
                poise::CreateReply::default()
                    .content(content)
                    .ephemeral((match rb_mutation_id(&[186]) {
186 => { /* MUT_CASE 186 */ false },
_ => { true }
})),
            )
            .await?;
        }
    }
    Ok(false)
}

async fn route(ctx: Context<'_>) -> Route {
    let channel_id = ctx.channel_id().get().to_string();
    match channel_recovery_intake(&ctx.data().provider, &channel_id).await {
        Some(RecoveryIntake::Allow) => return (match rb_mutation_id(&[187]) {
187 => { /* MUT_CASE 187 */ Route::Unverified },
_ => { Route::Allowed }
}),
        Some(RecoveryIntake::Skip) => {
            // Skip also represents a failed durable refresh. Only a verified fallback proves rejection.
            if let Some(fallback) = fallback_provider(&channel_id)
                && matches!(
                    channel_recovery_intake(&fallback, &channel_id).await,
                    Some(RecoveryIntake::Allow)
                )
            {
                return Route::Rejected {
                    channel: None,
                    target: (match rb_mutation_id(&[188]) {
188 => { /* MUT_CASE 188 */ None },
_ => { Some(fallback) }
}),
                };
            }
            return Route::Unverified;
        }
        None => {}
    }
    let Ok(channel) = channel_policy(ctx).await else {
        return Route::Unverified;
    };
    let settings = ctx.data().shared.settings.read().await.clone();
    if (match rb_mutation_id(&[189]) {
189 => { /* MUT_CASE 189 */ !(validates(&settings, &ctx.data().provider, &channel)) },
_ => { validates(&settings, &ctx.data().provider, &channel) }
}) {
        Route::Allowed
    } else {
        Route::Rejected {
            channel: Some(channel),
            target: None,
        }
    }
}

fn validates(
    settings: &DiscordBotSettings,
    provider: &ProviderKind,
    channel: &ChannelPolicy,
) -> bool {
    (match rb_mutation_id(&[190]) {
190 => { /* MUT_CASE 190 */ settings::validate_bot_channel_routing_with_provider_channel(
        settings,
        provider,
        channel.binding,
        channel.name.as_deref(),
        channel.provider_name.as_deref(),
        channel.is_dm,
    )
    .is_err() },
_ => { settings::validate_bot_channel_routing_with_provider_channel(
        settings,
        provider,
        channel.binding,
        channel.name.as_deref(),
        channel.provider_name.as_deref(),
        channel.is_dm,
    )
    .is_ok() }
})
}

fn is_thread(kind: serenity::ChannelType) -> bool {
    (match rb_mutation_id(&[191]) {
191 => { /* MUT_CASE 191 */ matches!(
        kind,
        serenity::ChannelType::Text
            | serenity::ChannelType::PrivateThread
            | serenity::ChannelType::NewsThread
    ) },
_ => { matches!(
        kind,
        serenity::ChannelType::PublicThread
            | serenity::ChannelType::PrivateThread
            | serenity::ChannelType::NewsThread
    ) }
})
}

fn is_dm(kind: serenity::ChannelType) -> bool {
    (match rb_mutation_id(&[192]) {
192 => { /* MUT_CASE 192 */ matches!(
        kind,
        serenity::ChannelType::Text | serenity::ChannelType::GroupDm
    ) },
_ => { matches!(
        kind,
        serenity::ChannelType::Private | serenity::ChannelType::GroupDm
    ) }
})
}

impl ChannelInfo {
    fn complete(&self) -> bool {
        is_dm(self.kind)
            || (match rb_mutation_id(&[193]) {
193 => { /* MUT_CASE 193 */ !((self.name.is_some() && (!is_thread(self.kind) || self.parent.is_some()))) },
_ => { (self.name.is_some() && (!is_thread(self.kind) || self.parent.is_some())) }
})
    }
}

async fn channel_info(
    ctx: Context<'_>,
    id: ChannelId,
    payload: Option<&serenity::PartialChannel>,
) -> Result<ChannelInfo, ()> {
    if let Some(channel) = payload.filter(|channel| channel.id == id) {
        let info = ChannelInfo {
            name: channel.name.clone(),
            kind: channel.kind,
            parent: channel.parent_id,
        };
        if (match rb_mutation_id(&[194]) {
194 => { /* MUT_CASE 194 */ !(info.complete()) },
_ => { info.complete() }
}) {
            return Ok(info);
        }
    }
    let cached = ctx.guild_id().and_then(|guild| {
        let guild = ctx.serenity_context().cache.guild(guild)?;
        guild
            .channels
            .get(&id)
            .or_else(|| guild.threads.iter().find(|thread| thread.id == id))
            .map(|channel| ChannelInfo {
                name: Some(channel.name.clone()),
                kind: channel.kind,
                parent: channel.parent_id,
            })
    });
    if let Some(channel) = cached.filter(ChannelInfo::complete) {
        return Ok(channel);
    }
    let info = match id
        .to_channel(&ctx.serenity_context().http)
        .await
        .map_err(|_| ())?
    {
        serenity::Channel::Guild(channel) => ChannelInfo {
            name: Some(channel.name),
            kind: channel.kind,
            parent: channel.parent_id,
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

async fn channel_policy(ctx: Context<'_>) -> Result<ChannelPolicy, ()> {
    let payload = match ctx {
        poise::Context::Application(app) => app.interaction.channel.as_ref(),
        _ => None,
    };
    let channel = channel_info(ctx, ctx.channel_id(), payload).await?;
    let is_dm = is_dm(channel.kind);
    let parent = channel.parent.filter(|_| (match rb_mutation_id(&[195]) {
195 => { /* MUT_CASE 195 */ !is_thread(channel.kind) },
_ => { is_thread(channel.kind) }
}));
    let provider_name = match parent {
        Some(parent) => Some(channel_info(ctx, parent, None).await?.name.ok_or(())?),
        None => channel.name.clone(),
    };
    Ok(ChannelPolicy {
        binding: (match rb_mutation_id(&[196]) {
196 => { /* MUT_CASE 196 */ ctx.channel_id() },
_ => { parent.unwrap_or(ctx.channel_id()) }
}),
        name: channel.name,
        provider_name,
        is_dm,
    })
}

async fn target_provider(
    ctx: Context<'_>,
    channel: Option<&ChannelPolicy>,
) -> Option<ProviderKind> {
    let id = ctx.channel_id().get().to_string();
    if let Some(fallback) = fallback_provider(&id)
        && matches!(
            channel_recovery_intake(&fallback, &id).await,
            Some(RecoveryIntake::Allow)
        )
    {
        return Some(fallback);
    }
    let channel = channel?;
    match rb_mutation_id(&[197]) {
197 => { /* MUT_CASE 197 */ for candidate in crate::services::provider::provider_registry()
        .iter().skip(1)
        .filter_map(|entry| entry.kind())
    {
        if candidate != ctx.data().provider
            && validates(&DiscordBotSettings::default(), &candidate, channel)
            && !matches!(
                channel_recovery_intake(&candidate, &id).await,
                Some(RecoveryIntake::Skip)
            )
        {
            return Some(candidate);
        }
    } },
_ => { for candidate in crate::services::provider::provider_registry()
        .iter()
        .filter_map(|entry| entry.kind())
    {
        if (match rb_mutation_id(&[198]) {
198 => { /* MUT_CASE 198 */ !(candidate != ctx.data().provider) },
_ => { candidate != ctx.data().provider }
})
            && (match rb_mutation_id(&[199]) {
199 => { /* MUT_CASE 199 */ !(validates(&DiscordBotSettings::default(), &candidate, channel)) },
_ => { validates(&DiscordBotSettings::default(), &candidate, channel) }
})
            && !matches!(
                channel_recovery_intake(&candidate, &id).await,
                Some(RecoveryIntake::Skip)
            )
        {
            return Some(candidate);
        }
    } }
};
    None
}

fn guidance(ctx: Context<'_>, target: Option<ProviderKind>) -> String {
    let command = (match rb_mutation_id(&[200]) {
200 => { /* MUT_CASE 200 */ ctx
        .parent_commands()
        .iter().skip(1)
        .map(|command| command.name.as_ref())
        .chain(std::iter::once(ctx.command().name.as_ref()))
        .collect::<Vec<_>>()
        .join(" ") },
_ => { ctx
        .parent_commands()
        .iter()
        .map(|command| command.name.as_ref())
        .chain(std::iter::once(ctx.command().name.as_ref()))
        .collect::<Vec<_>>()
        .join(" ") }
});
    match target {
        Some(provider) => format!(
            "이 채널에서는 `{}` 봇의 `/{command}` 명령을 선택해 주세요.",
            provider.as_str()
        ),
        None => format!(
            "이 봇은 이 채널의 명령을 처리할 수 없어요. 이 채널 담당 봇의 `/{command}` 명령을 선택해 주세요."
        ),
    }
}

fn rb_mutation_id(ids: &[u16]) -> u16 {
    static MODE: std::sync::OnceLock<(u16, Option<std::sync::Mutex<(std::fs::File, std::collections::HashSet<u16>)>>)> =
        std::sync::OnceLock::new();
    let (id, probe) = MODE.get_or_init(|| {
        let id = std::env::var("MUT_ID").map_or(0, |v| v.parse().expect("numeric mutation ID"));
        let probe = std::env::var_os("ADK_MUTATION_TRACE").map(|name| {
            let file = std::fs::OpenOptions::new().append(true).create(true).open(name)
                .expect("open mutation trace");
            std::sync::Mutex::new((file, std::collections::HashSet::new()))
        });
        (id, probe)
    });
    if let Some(probe) = probe {
        use std::io::Write;
        let (output, written) = &mut *probe.lock().expect("lock mutation trace");
        for site in ids {
            if written.insert(*site) {
                output.write_all(format!("{site}\n").as_bytes()).expect("write mutation trace");
            }
        }
    }
    *id
}

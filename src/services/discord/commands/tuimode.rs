use super::super::{Context, Error, check_auth};
#[cfg(unix)]
use crate::services::discord::health::is_e2e_cell;
use crate::services::discord::text_reply;

#[cfg(unix)]
const NOT_READY: &str = "답변 방식을 바꾸는 기능은 아직 준비 중이에요. 지금 방식 그대로 써 주세요.";

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub(in crate::services::discord) enum TuiMode {
    #[name = "on"]
    On,
    #[name = "off"]
    Off,
}

#[doc = "Claude·Codex 채널이 화면(on)으로 답할지 공식 통신 방식(off)으로 답할지 정합니다"]
#[poise::command(slash_command, rename = "tuimode")]
pub(in crate::services::discord) async fn cmd_tuimode(
    ctx: Context<'_>,
    #[description = "on / off (비우면 지금 모드)"] mode: Option<TuiMode>,
) -> Result<(), Error> {
    let (user, data) = (ctx.author(), ctx.data());
    if !check_auth(user.id, &user.name, &data.shared, &data.token).await {
        return Ok(());
    }
    log_command_received!(ctx.channel_id().get(), &user.name, "/tuimode");
    ctx.defer().await?;
    let say = |text: String| async move { text_reply::say(ctx, text).await.map_err(Error::from) };
    #[cfg(unix)]
    {
        let id = ctx.id().to_string();
        let at = (ctx.serenity_context(), ctx.channel_id(), user);
        let wanted = mode.map(|mode| match mode {
            TuiMode::On => native::Mode::Tui,
            TuiMode::Off => native::Mode::Stream,
        });
        if matches!(mode, Some(TuiMode::Off)) && !is_e2e_cell(ctx.channel_id().get()) {
            return say(NOT_READY.into()).await;
        }
        native::answer(data, at, &id, wanted, say).await
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        say("이 기기에서는 화면 모드만 쓸 수 있어요.".into()).await
    }
}

#[cfg(unix)]
pub(in crate::services::discord) mod native {
    use std::sync::Arc;

    use poise::serenity_prelude as serenity;

    use super::super::super::{Data, Error};
    use super::super::config::provider_settings::ProviderSettingsExt;
    use super::super::restart::{hosted::select, known_conversation, run_switch};
    use crate::domain::provider::ProviderKind;
    use crate::services::discord::official_range;
    use crate::services::session_host::surface_policy::{Relation, mode, relation};
    pub(super) use crate::services::session_host::terminal_choice::Mode;
    use crate::services::session_host::terminal_choice::{saved_mode, switch_mode};
    use crate::services::session_host::terminal_switch::Switch;
    use crate::services::tui_o::writer::agy_delivery::official_ready;

    const ALWAYS_OFFICIAL: &str = "이 채널은 늘 공식 통신 방식을 써요.";
    pub(in crate::services::discord::commands) const STOPS_ANSWER: &str =
        "진행 중인 답변은 여기서 멈춰요. 이미 나온 글은 남아요.";

    fn status(channel: u64) -> String {
        if let Some(target) = switch_mode(channel) {
            return format!("모드를 바꾸는 중이에요. 바꿀 모드: {}.", target.label());
        }
        let origin = match (saved_mode(channel), relation(channel)) {
            (Some(_), _) => "이 채널에서 직접 지정",
            (None, Relation::Child { .. }) => "상위 채널을 따름",
            (None, _) => "기본값",
        };
        match mode(channel) {
            Ok(now) => format!("지금 모드: {} ({origin}).", now.label()),
            Err(why) => format!("⚠ 저장된 모드를 확인하지 못했어요: {why}"),
        }
    }

    async fn admit(
        data: &Data,
        (ctx, channel, user): (&serenity::Context, serenity::ChannelId, &serenity::User),
        wanted: Mode,
    ) -> Result<Switch, String> {
        let (shared, provider) = (&data.shared, &data.provider);
        let owner = shared.check_settings_owner(provider, channel).await;
        owner.map_err(|error| error.to_string())?;
        if wanted == Mode::Stream && mode(channel.get())? != wanted {
            let provider = provider.clone();
            tokio::task::spawn_blocking(move || official_ready(&provider, channel.get()))
                .await
                .map_err(|error| error.to_string())??;
        }
        let conversation = known_conversation(data, channel).await;
        let at = (shared.pg_pool.as_ref(), provider, channel.get());
        let (ctx, user) = (ctx.clone(), user.clone());
        let (shared, token) = (Arc::clone(shared), data.token.clone());
        let opener = Box::new(move || {
            Box::pin(async move {
                let selected = || select(&shared, &shared.provider, channel);
                let id = channel.get();
                let pool = (shared.pg_pool.as_ref()).ok_or("database unavailable")?;
                let before = official_range::conversation(selected().await, id).await;
                let open = shared.router_ports.open_conversation;
                if let Err(error) = open(&ctx, &shared, &token, channel, &user).await {
                    official_range::abandon(pool, selected().await, id).await;
                    return Err(error.to_string());
                }
                let now = official_range::conversation(selected().await, id).await;
                Ok::<_, String>(before.is_some() && now != before)
            }) as _
        });
        Switch::admit_mode(at, wanted, conversation, opener).await
    }

    pub(in crate::services::discord) async fn answer<Say, SayFut>(
        data: &Data,
        at: (&serenity::Context, serenity::ChannelId, &serenity::User),
        id: &str,
        wanted: Option<Mode>,
        say: Say,
    ) -> Result<(), Error>
    where
        Say: Fn(String) -> SayFut,
        SayFut: std::future::Future<Output = Result<(), Error>>,
    {
        if data.provider == ProviderKind::Antigravity {
            return say(ALWAYS_OFFICIAL.into()).await;
        }
        let Some(wanted) = wanted else {
            return say(status(at.1.get())).await;
        };
        let switch = match admit(data, at, wanted).await {
            Ok(switch) => switch,
            Err(why) => {
                let why = why.trim_end_matches('.');
                return say(format!("모드를 바꾸지 않았어요: {why}.")).await;
            }
        };
        let by = (id, "/tuimode", at.2.name.as_str());
        run_switch(data, at.1, switch, by, STOPS_ANSWER, say).await
    }
}

use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
#[path = "session/autocomplete.rs"]
mod autocomplete;
#[path = "../../chat/actions/resume_key.rs"]
pub mod resume_key;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use autocomplete::session_choices;
use autocomplete::{autocomplete_cwd, autocomplete_session};
use resume_key::resume_key;
#[cfg(all(test, unix))]
#[path = "session/resume_key_tests.rs"]
mod resume_key_tests;

use super::super::{Error, check_auth, formatting::Context};
use crate::domain::provider::ProviderKind;
pub(super) use autocomplete::PROVIDERS;

pub(super) fn selectable_providers(
    current: &ProviderKind,
    can_switch: bool,
) -> impl Iterator<Item = ProviderKind> + '_ {
    PROVIDERS
        .into_iter()
        .filter(move |p| can_switch || p == current)
}

const RESUME_SESSION_KEY_UNRESOLVED: &str = "이 채널의 session_key를 만들 수 없어요. agentdesk.yaml 채널 바인딩에서 이름·별칭을 확인하거나 일반 글로 세션을 연 뒤 다시 시도해 주세요.";

#[doc = "이 채널에서 이전 대화를 이어갑니다"]
#[poise::command(slash_command, rename = "resume")]
pub(in crate::services::chat) async fn cmd_resume(
    ctx: Context<'_>,
    #[description = "이어갈 세션 번호 (비우면 직전 세션을 선택해요)"]
    #[autocomplete = "autocomplete_session"]
    session_id: Option<String>,
    #[description = "작업 폴더 경로 (비우면 선택한 세션의 기록에서 찾아요)"]
    #[autocomplete = "autocomplete_cwd"]
    cwd: Option<String>,
) -> Result<(), Error> {
    let user_id = ids::user_id(ctx.author().id);
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    log_command_received!(ctx.channel_id().get(), user_name, "/resume");

    let channel_id = ids::channel_id(ctx.channel_id());
    let (provider, session_id) = match session_id.as_deref().and_then(|s| s.split_once('|')) {
        Some((p, id)) => (
            ProviderKind::from_str(p)
                .filter(ProviderKind::is_supported)
                .ok_or("지원하지 않는 AI입니다.")?,
            Some(id.to_owned()),
        ),
        None => (ctx.data().provider.clone(), session_id),
    };
    if let Err(reason) = ctx
        .data()
        .shared
        .require_input(&provider, crate::domain::provider::ProviderInput::Resume)
    {
        text_reply::say(ctx, reason).await?;
        return Ok(());
    }
    ctx.defer().await?;
    let alternate;
    let target = if provider == ctx.data().provider {
        ctx.data()
    } else {
        alternate = ctx
            .data()
            .authorized_target(channel_id, user_id, user_name, &provider)
            .await?;
        &alternate
    };
    let shared = &target.shared;
    let provider = &target.provider;
    let session_key = resume_key(shared, channel_id, provider).await;
    let Some(session_key) = session_key else {
        text_reply::say(ctx, RESUME_SESSION_KEY_UNRESOLVED).await?;
        return Ok(());
    };

    let Some(pool) = shared.pg_pool.as_ref() else {
        let reason = "데이터베이스에 연결할 수 없어 이전 세션을 열지 못했어요.";
        text_reply::say(ctx, reason).await?;
        return Ok(());
    };
    let registry = shared.health_registry();
    let trimmed = |v: String| Some(v.trim().to_owned()).filter(|v| !v.is_empty());
    let result = ctx
        .data()
        .choose(channel_id, provider, async {
            if shared.reset_pending(channel_id).await.unwrap_or(true) {
                return Err("초기화를 확인한 뒤 다시 시도해 주세요.".into());
            }
            let body = crate::services::chat::status::resume_ports(registry.as_deref())
                .resume_from_command(
                    pool,
                    &session_key,
                    session_id.and_then(trimmed),
                    cwd.and_then(trimmed),
                )
                .await;
            if body["ok"] != true {
                let message = body["command_error"].as_str().unwrap_or(
                    "세션 이어 받기 실패 · 실행 컴퓨터 연결을 확인하고 다시 시도해 주세요.",
                );
                return Err(message.to_owned().into());
            }
            Ok(body)
        })
        .await;
    match result {
        Ok(body) => {
            let id = body["target_session_id"].as_str().unwrap_or("?");
            let path = body["target_cwd"].as_str().unwrap_or("?");
            text_reply::say(
                ctx,
                format!(
                    "{} 대화 `{id}`를 이어갑니다. 작업 폴더는 `{path}`입니다.",
                    provider.display_name()
                ),
            )
            .await?;
        }
        Err(message) => {
            text_reply::say(ctx, format!("⚠ /resume 실패: {message}")).await?;
        }
    }
    Ok(())
}

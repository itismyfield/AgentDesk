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

use super::super::formatting::send_long_message_ctx;
use super::super::{Error, check_auth, formatting::Context};

const RESUME_SESSION_KEY_UNRESOLVED: &str = "이 채널의 session_key를 만들 수 없어요. agentdesk.yaml 채널 바인딩에 이 채널의 이름이나 별칭이 있는지 확인하거나, 일반 메시지를 한 번 보내 세션을 연 뒤 다시 시도해 주세요.";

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

    log_command_received!(
        ctx.channel_id().get(),
        user_name,
        "/resume",
        provider_session_id = ?session_id,
        cwd = ?cwd
    );
    let shared = &ctx.data().shared;
    let provider = &ctx.data().provider;
    let channel_id = ids::channel_id(ctx.channel_id());

    if let Err(reason) =
        shared.require_input(provider, crate::domain::provider::ProviderInput::Resume)
    {
        text_reply::say(ctx, reason).await?;
        return Ok(());
    }
    ctx.defer().await?;
    let session_key = resume_key(shared, channel_id, provider).await;
    let Some(session_key) = session_key else {
        text_reply::say(ctx, RESUME_SESSION_KEY_UNRESOLVED).await?;
        return Ok(());
    };

    let Some(pool) = shared.pg_pool.clone() else {
        text_reply::say(
            ctx,
            "데이터베이스에 연결할 수 없어 이전 세션을 열지 못했어요.",
        )
        .await?;
        return Ok(());
    };
    let registry = shared.health_registry();

    let trimmed = |value: String| {
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_owned())
    };
    let body = crate::services::chat::status::resume_ports(registry.as_deref())
        .resume_from_command(
            &pool,
            &session_key,
            session_id.and_then(trimmed),
            cwd.and_then(trimmed),
        )
        .await;

    if body["ok"].as_bool() == Some(true) {
        let mode = if body["auto_selected"].as_bool() == Some(true) {
            "직전 세션 자동 선택"
        } else {
            "지정 세션"
        };
        let target_session_id = body["target_session_id"].as_str().unwrap_or("?");
        let target_cwd = body["target_cwd"].as_str().unwrap_or("?");
        let mut lines = vec![
            format!("↻ 세션 재바인딩 완료 ({mode})"),
            format!("• session_id: `{target_session_id}`"),
            format!("• cwd: `{target_cwd}`"),
        ];
        if let Some(prev) = body["previous_session_id"].as_str() {
            lines.push(format!("• 이전 session_id: `{prev}`"));
        }
        lines.push("다음 메시지부터 이 세션의 맥락으로 이어집니다.".to_string());
        send_long_message_ctx(ctx, &lines.join("\n")).await?;
        log_info_event!(
            "discord_session_rebound",
            channel_id = channel_id.get(),
            provider = provider.as_str(),
            session_key = %session_key,
            provider_session_id = target_session_id,
            path = target_cwd,
            user_name = %user_name,
            status = "completed",
        );
    } else {
        let message = body["command_error"].as_str().unwrap_or(
            "세션을 이어받지 못했어요. 실행 컴퓨터와의 연결을 확인하고 다시 시도해 주세요.",
        );
        text_reply::say(ctx, format!("⚠ /resume 실패: {message}")).await?;
    }

    Ok(())
}

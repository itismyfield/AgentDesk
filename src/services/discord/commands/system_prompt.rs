use super::super::prompt::system_prompt_audit;
use super::super::{Error, check_auth, formatting::Context};
use crate::db::provider_session_prompts;
use crate::domain::provider::ProviderKind;
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use crate::services::chat::mailbox_ops::mailbox_snapshot;
use crate::services::chat::outbound::bot_http::provider_http;
use crate::services::chat::outbound::channel::turn_io;

#[path = "../../chat/actions/system_prompt.rs"]
pub mod reconstruct;

async fn inspection_binding(
    pool: Option<&sqlx::PgPool>,
    channel: &str,
    active: Option<&crate::services::provider::CancelToken>,
    provider: ProviderKind,
    persisted: Option<String>,
) -> Result<Option<(ProviderKind, String, bool)>, Error> {
    if let Some((provider, session)) =
        active.and_then(crate::services::provider::session_prompt::observed_binding)
    {
        return Ok(Some((provider, session, false)));
    }
    if let Some(session) = persisted {
        return Ok(Some((provider, session, false)));
    }
    let Some(pool) = pool else {
        return Ok(None);
    };
    Ok(
        provider_session_prompts::fetch_latest_session_id(pool, provider.as_str(), channel)
            .await?
            .map(|session| (provider, session, true)),
    )
}

pub(super) struct Inspection {
    prompt: String,
    anchors: usize,
    started: Option<chrono::DateTime<chrono::Utc>>,
}

impl Inspection {
    fn messages(&self, session: &str, historical: bool) -> Vec<String> {
        let started = self
            .started
            .map(|time| time.format("%Y-%m-%d %H:%M:%S UTC").to_string());
        let mut messages = system_prompt_audit::render(
            &self.prompt,
            session,
            started.as_deref(),
            self.anchors,
            self.started.is_some(),
        );
        if historical {
            messages[0].push_str(" · 현재 세션 없음 · 최근 저장본");
        }
        messages
    }
}

async fn load_or_reconstruct<F, Fut>(
    pool: Option<&sqlx::PgPool>,
    provider: &str,
    channel: &str,
    session: &str,
    rebuild: F,
) -> Result<Inspection, Error>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<(String, usize), Error>>,
{
    if let Some(pool) = pool {
        match provider_session_prompts::fetch(pool, provider, channel, session).await {
            Ok(Some(saved)) => {
                return Ok(Inspection {
                    prompt: saved.system_prompt,
                    anchors: saved.anchor_count as usize,
                    started: Some(saved.started_at),
                });
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, "system prompt snapshot unavailable; reconstructing")
            }
        }
    }
    let (prompt, anchors) = rebuild().await?;
    Ok(Inspection {
        prompt,
        anchors,
        started: None,
    })
}

/// /system-prompt — 현재 세션에 주입된 system prompt 전문을 확인합니다
#[poise::command(slash_command, rename = "system-prompt")]
pub(in crate::services::chat) async fn cmd_system_prompt(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let data = ctx.data();
    if !check_auth(
        ids::user_id(ctx.author().id),
        &ctx.author().name,
        &data.shared,
        &data.token,
    )
    .await
    {
        text_reply::say(ctx, "이 명령을 사용할 권한이 없어요.").await?;
        return Ok(());
    }
    let channel = ids::channel_id(ctx.channel_id());
    let (provider, _) =
        super::config::channel_target(&data.shared, channel, &data.provider, None).await;
    let mailbox = mailbox_snapshot(&data.shared, channel).await;
    let persisted = data
        .shared
        .core
        .lock()
        .await
        .sessions
        .get(&channel)
        .and_then(|s| s.session_id.clone());
    let Some((provider, session, historical)) = inspection_binding(
        data.shared.pg_pool.as_ref(),
        &channel.to_string(),
        mailbox.cancel_token.as_deref(),
        provider,
        persisted,
    )
    .await?
    else {
        text_reply::say(ctx, "현재 provider 세션이 없어요.").await?;
        return Ok(());
    };
    if !provider.is_supported() {
        text_reply::say(ctx, "이 provider의 시스템 프롬프트는 지원하지 않아요.").await?;
        return Ok(());
    }
    let inspection = load_or_reconstruct(
        data.shared.pg_pool.as_ref(),
        provider.as_str(),
        &channel.to_string(),
        &session,
        || async {
            let is_dm = ctx.guild_id().is_none();
            let parent = if is_dm {
                None
            } else {
                let http = provider_http(&data.shared.http, ctx.serenity_context());
                super::super::resolve_thread_parent(&turn_io(&http), channel).await
            };
            let author = (ids::user_id(ctx.author().id), ctx.author().name.as_str());
            reconstruct::build(data, channel, (is_dm, parent), author, &provider, &session).await
        },
    )
    .await?;
    for message in inspection.messages(&session, historical) {
        text_reply::send(
            ctx,
            poise::CreateReply::default()
                .content(message)
                .ephemeral(false),
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "system_prompt/tests.rs"]
mod tests;

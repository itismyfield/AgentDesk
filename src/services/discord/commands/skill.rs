use crate::domain::ids::MessageId;
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use crate::services::chat::outbound::channel::turn_io;
use poise::serenity_prelude as serenity;

use super::super::input::{SourceDisposition, dispatch::dispatch_skill_intake};
use super::super::outbound::channel::command_transport;
use super::super::outbound::confirmation::send_command_confirmation_message;
use super::super::{Error, auto_restore_session, check_auth, formatting::Context};
use crate::domain::provider::{ProviderKind, SkillInvocation};

fn slash_input(skill: &str, args: &str) -> String {
    if args.is_empty() {
        format!("/{skill}")
    } else {
        format!("/{skill} {args}")
    }
}

fn format_local_skill_prompt(provider_name: &str, skill: &str, args_str: &str) -> String {
    if args_str.is_empty() {
        format!(
            "Use the local {provider_name} skill `/{skill}` now. \
             Load its `SKILL.md` first, follow it exactly, and read files under `references/` only when the skill points to them or you need them."
        )
    } else {
        format!(
            "Use the local {provider_name} skill `/{skill}` now with this user request: {args_str}\n\
             Load its `SKILL.md` first, adapt it to the request, and read files under `references/` only when the skill points to them or you need them."
        )
    }
}

pub(crate) fn build_provider_skill_prompt(
    provider: &ProviderKind,
    skill: &str,
    args_str: &str,
) -> Result<String, String> {
    let unavailable = || {
        format!(
            "{}이 설치되어 있지 않아 스킬을 실행할 수 없어요.",
            provider.as_str()
        )
    };
    let entry = provider.descriptor().map_err(|_| unavailable())?;
    match entry.skill_invocation.ok_or_else(unavailable)? {
        SkillInvocation::SkillTool => {
            if args_str.is_empty() {
                Ok(format!(
                    "Execute the skill `/{skill}` now. \
                     Use the Skill tool with skill=\"{skill}\". \
                     Read files under `references/` only if the skill points to them or you need extra detail."
                ))
            } else {
                Ok(format!(
                    "Execute the skill `/{skill}` with arguments: {args_str}\n\
                     Use the Skill tool with skill=\"{skill}\", args=\"{args_str}\". \
                     Read files under `references/` only if the skill points to them or you need extra detail."
                ))
            }
        }
        SkillInvocation::LocalSkillMd => Ok(format_local_skill_prompt(
            entry.display_name,
            skill,
            args_str,
        )),
        SkillInvocation::SlashInput => Ok(slash_input(skill, args_str)),
    }
}

async fn autocomplete_skill<'a>(
    ctx: Context<'a>,
    partial: &'a str,
) -> serenity::CreateAutocompleteResponse {
    super::autocomplete::complete(ctx, partial, async {
        if !super::autocomplete::authorized(ctx).await {
            return Vec::new();
        }
        let Ok(selected) = ctx
            .data()
            .selected_for_command(
                ids::channel_id(ctx.channel_id()),
                ids::user_id(ctx.author().id),
                &ctx.author().name,
            )
            .await
        else {
            return Vec::new();
        };
        let data = selected.as_ref().unwrap_or(ctx.data());
        let builtins = [
            ("health", "서버 상태"),
            ("status", "채널 상태"),
            ("stop", "작업 중지 (진행 중인 작업)"),
            ("help", "명령 안내"),
        ];
        let skills = data.shared.skills_cache.read().await;
        builtins
            .into_iter()
            .map(|(name, description)| (name.to_string(), description.to_string()))
            .chain(skills.iter().cloned())
            .map(|(name, description)| (format!("{name} — {description}"), name))
            .collect()
    })
    .await
}

async fn run_skill_slash_command(
    ctx: Context<'_>,
    skill: String,
    args: Option<String>,
) -> Result<(), Error> {
    let user_id = ids::user_id(ctx.author().id);
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    let args_str = args.as_deref().unwrap_or("");
    log_command_received!(
        ctx.channel_id().get(),
        user_name,
        "/skill",
        skill = %skill,
        args = %args_str
    );

    match skill.as_str() {
        "clear" => {
            text_reply::say(ctx, "`/clear` 명령을 써 주세요.").await?;
            return Ok(());
        }
        "stop" => return super::text_commands::run_authorized_stop(ctx).await,
        "health" => return super::diagnostics::run_health(ctx).await,
        "status" => return super::diagnostics::run_status(ctx).await,
        "help" => {
            text_reply::say(ctx, "전체 명령은 `/help`에서 볼 수 있어요.").await?;
            return Ok(());
        }
        _ => {}
    }

    let channel_id = ids::channel_id(ctx.channel_id());
    let selected = ctx
        .data()
        .selected_for_command(channel_id, user_id, user_name)
        .await?;
    let data = selected.as_ref().unwrap_or(ctx.data());

    let workspace = auto_restore_session(
        &data.shared,
        channel_id,
        &turn_io(&ctx.serenity_context().http),
    )
    .await;

    let skill_exists = {
        let skills = data.shared.skills_cache.read().await;
        skills.iter().any(|(name, _)| name == &skill)
    };

    let skill_prompt = match build_provider_skill_prompt(&data.provider, &skill, args_str) {
        Ok(prompt) => prompt,
        Err(message) => {
            text_reply::say(ctx, message).await?;
            return Ok(());
        }
    };

    let request = if skill_exists {
        let has_session = data
            .shared
            .core
            .lock()
            .await
            .sessions
            .get(&channel_id)
            .is_some_and(|session| session.current_path.is_some());
        if !has_session {
            let notice =
                super::super::session_runtime::missing_workspace_notice(workspace.as_deref());
            text_reply::say(ctx, notice).await?;
            return Ok(());
        }
        format!("스킬 실행 요청 · `/{skill}`")
    } else {
        format!(
            "목록에 없는 스킬 `{}` 실행을 AI에 요청했어요.",
            slash_input(&skill, args_str)
        )
    };

    ctx.defer_ephemeral().await?;
    let confirm_id = send_command_confirmation_message(&data.token, channel_id, request).await?;
    dispatch_confirmed_skill(ctx, data, confirm_id, skill_prompt).await
}

async fn dispatch_confirmed_skill(
    ctx: Context<'_>,
    data: &crate::services::chat::Data,
    confirm_id: MessageId,
    prompt: String,
) -> Result<(), Error> {
    let transport = command_transport(data, ctx.serenity_context());
    let deps = transport.intake_deps(&data.shared);
    let disposition = dispatch_skill_intake(
        &deps,
        data.provider.clone(),
        ids::channel_id(ctx.channel_id()),
        confirm_id,
        ids::user_id(ctx.author().id),
        ctx.author().name.clone(),
        prompt,
    )
    .await?;
    if disposition == SourceDisposition::LeaveUnread {
        text_reply::send(
            ctx,
            poise::CreateReply::default()
                .ephemeral(true)
                .content("스킬 요청이 실행되지 않았어요. 잠시 후 `/skill`을 다시 실행해 주세요."),
        )
        .await?;
    }
    Ok(())
}

#[doc = "선택한 스킬을 실행합니다"]
#[poise::command(slash_command, rename = "skill")]
pub(crate) async fn cmd_skill(
    ctx: Context<'_>,
    #[description = "실행할 스킬 이름"]
    #[autocomplete = "autocomplete_skill"]
    skill: String,
    #[description = "스킬에 넘길 추가 인수"] args: Option<String>,
) -> Result<(), Error> {
    run_skill_slash_command(ctx, skill, args).await
}

#[cfg(all(test, unix))]
#[path = "skill/stop_response_tests.rs"]
mod stop_response_tests;

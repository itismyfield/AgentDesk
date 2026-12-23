use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use poise::serenity_prelude::{AutoArchiveDuration, ChannelId, ChannelType, CreateThread};
use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};

use super::discord_port::{
    RoutineBotHttpPort, RoutineInputClaim, RoutineInputTarget, RoutineTurnStartOutcome,
    RoutineTurnStartRequest,
};
use super::execution_mode::RoutineExecutionMode;
use super::provider_choice::{
    AgentProviderChannels, ProviderChoice, ProviderRoute, channel_snowflake,
};
use super::store::{ClaimedRoutineRun, RoutineStore};
use super::text::compact_multiline;
use crate::domain::message_split::{
    PLAIN_MESSAGE_SPLIT_LIMIT, discord_message_units, split_message_with_limit,
};
use crate::domain::outbound::alert_origin::prepend_inline_operational_alert_origin;

pub(super) enum InputOutcome {
    Accepted(Value),
    Failed {
        error: String,
        result: Value,
        claimed_input: bool,
    },
    Inactive,
}

pub(super) async fn deliver(
    store: &RoutineStore,
    bot_http: Option<&dyn RoutineBotHttpPort>,
    claimed: &ClaimedRoutineRun,
    prompt: String,
    checkpoint: Option<&Value>,
) -> InputOutcome {
    let mut result = json!({});
    let mut claimed_input = false;
    let start = async {
        let (mode, post_prompt) = store.run_delivery_spec(&claimed.run_id).await?;
        let thread = match mode {
            Some(RoutineExecutionMode::Channel) => false,
            None | Some(RoutineExecutionMode::Thread) => true,
            Some(RoutineExecutionMode::Script) => bail!("agent_action_forbidden"),
            Some(RoutineExecutionMode::Headless) => bail!("routine delivery mode is retired"),
        };
        store.validate_agent_input_checkpoint(checkpoint)?;
        let bot_http = bot_http.ok_or_else(|| anyhow!("routine Discord input unavailable"))?;
        let (agent_id, route, parent) = agent_channel(store, claimed).await?;
        let provider = route.provider.as_str();
        let target = bot_http.input_target(provider, parent, thread).await?;
        if !store.claim_agent_input(&claimed.run_id).await? {
            return Ok(None);
        }
        claimed_input = true;
        result = json!({"agent_id":agent_id, "provider":provider, "delivery":"turn_start"});
        let channel = if thread {
            let parent_id = ChannelId::new(parent);
            let thread = parent_id
                .create_thread(
                    &*target.owner_http,
                    CreateThread::new(claimed.name.chars().take(100).collect::<String>())
                        .kind(ChannelType::PublicThread)
                        .auto_archive_duration(AutoArchiveDuration::OneDay),
                )
                .await?;
            if thread.parent_id != Some(parent_id)
                || thread.kind != ChannelType::PublicThread
                || thread.id == parent_id
            {
                bail!("routine thread does not match its parent and public type");
            }
            crate::services::channel_roles::config_projection::remember_thread_parent(
                thread.id, parent_id,
            );
            result["input_thread_id"] = json!(thread.id.get().to_string());
            thread.id.get()
        } else {
            parent
        };
        let post = post_prompt_notice(
            bot_http,
            &target,
            channel,
            &claimed.name,
            &prompt,
            post_prompt,
        )
        .await;
        result["prompt_post"] = post;
        let origin_id = format!("routine:{}:run:{}", claimed.routine_id, claimed.run_id);
        let outcome = bot_http
            .start_agent_turn(
                &target,
                RoutineTurnStartRequest {
                    admission: RoutineInputClaim::routine(store.clone(), claimed.run_id.clone()),
                    provider: provider.to_owned(),
                    parent_channel_id: parent,
                    channel_id: channel,
                    prompt,
                    origin_id,
                },
            )
            .await?;
        Ok::<_, anyhow::Error>(Some(outcome))
    }
    .await;
    if let Some(detail) = result["prompt_post"]["error"].as_str() {
        let error = format!("prompt_post_failed: {detail}");
        if let Err(error) = store
            .record_discord_log_result(&claimed.run_id, "failed", Some(&error))
            .await
        {
            tracing::warn!(%error, run_id=%claimed.run_id, "routine prompt post diagnostic could not be saved");
        }
    }
    match start {
        Ok(Some(RoutineTurnStartOutcome { status, turn_id })) => {
            result["turn_id"] = json!(turn_id);
            result["start_status"] = json!(status.as_str());
            result["reason"] = json!("input_enqueued");
            result["completion_evidence"] = json!("input_enqueued");
            InputOutcome::Accepted(result)
        }
        Ok(None) => InputOutcome::Inactive,
        Err(error) => {
            let error = error.to_string();
            result["error"] = json!(error);
            InputOutcome::Failed {
                error,
                result,
                claimed_input,
            }
        }
    }
}

pub(super) async fn agent_channel<'a>(
    store: &RoutineStore,
    claimed: &'a ClaimedRoutineRun,
) -> Result<(&'a str, ProviderRoute, u64)> {
    let agent_id = claimed
        .agent_id
        .as_deref()
        .ok_or_else(|| anyhow!("routine agent is required"))?;
    let channels = AgentProviderChannels::load(store.pool(), agent_id).await?;
    let route = channels.route(agent_id, &ProviderChoice::default())?;
    let parent = channel_snowflake(&route.channel)
        .ok_or_else(|| anyhow!("invalid routine input channel"))?;
    Ok((agent_id, route, parent))
}

fn notice_chunks(name: &str, prompt: &str, post_prompt: bool) -> Vec<String> {
    let name = compact_multiline(name, 80);
    if !post_prompt {
        return vec![prepend_inline_operational_alert_origin(&format!(
            "-# ⏰ 루틴 {name} 실행 시작"
        ))];
    }
    let header = format!("-# ⏰ 루틴 {name} 프롬프트");
    let digits = prompt.len().max(1).ilog10() as usize + 1;
    let marked_header = prepend_inline_operational_alert_origin(&header);
    let limit =
        PLAIN_MESSAGE_SPLIT_LIMIT - discord_message_units(&marked_header) - (2 * digits + 5);
    let chunks = split_message_with_limit(prompt, limit);
    let total = chunks.len();
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| {
            let index = if total > 1 {
                format!(" ({}/{total})", i + 1)
            } else {
                String::new()
            };
            format!("{marked_header}{index}\n{chunk}")
        })
        .collect()
}

async fn post_prompt_notice(
    bot_http: &dyn RoutineBotHttpPort,
    target: &RoutineInputTarget,
    channel: u64,
    name: &str,
    prompt: &str,
    post_prompt: bool,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    let chunks = notice_chunks(name, prompt, post_prompt);
    let total = chunks.len();
    let mut ids = Vec::new();
    let mut failure = None;
    for (index, chunk) in chunks.into_iter().enumerate() {
        let timeout = "10s prompt posting deadline exceeded";
        let error = if Instant::now() >= deadline {
            timeout.into()
        } else {
            match timeout_at(deadline, bot_http.post_notice(target, channel, chunk)).await {
                Ok(Ok(id)) => {
                    ids.push(id.to_string());
                    continue;
                }
                Ok(Err(error)) => error.to_string(),
                Err(_) => timeout.into(),
            }
        };
        failure = Some(format!("chunk {}/{total}: {error}", index + 1));
        break;
    }
    let mut report = json!({
        "mode": if post_prompt {"full"} else {"summary_line"},
        "status": if failure.is_some() {"failed"} else {"ok"},
        "chunk_count":total, "posted_chunks":ids.len(), "message_ids":ids,
    });
    if let Some(error) = failure {
        report["error"] = json!(error);
    }
    report
}

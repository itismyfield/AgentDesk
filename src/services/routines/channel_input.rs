use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, Utc};
use poise::serenity_prelude::{AutoArchiveDuration, ChannelId, ChannelType, CreateThread};
use serde_json::{Value, json};

use super::discord_port::{RoutineBotHttpPort, resolve_routine_thread_http};
use super::provider_choice::{AgentProviderChannels, ProviderChoice, channel_snowflake};
use super::runtime::RoutineRunOutcome;
use super::store::{ClaimedRoutineRun, RoutineStore, terminal_failure_should_pause};
use crate::services::message_outbox::OutboxMessage;

pub(super) async fn dispatch(
    store: &RoutineStore,
    bot_http: Option<&dyn RoutineBotHttpPort>,
    claimed: ClaimedRoutineRun,
    prompt: String,
    checkpoint: Option<Value>,
    last_result: Option<String>,
    next_due_at: Option<DateTime<Utc>>,
    pause_on_terminal_failure: bool,
) -> Result<Option<RoutineRunOutcome>> {
    let mut outcome = RoutineRunOutcome {
        run_id: claimed.run_id.clone(),
        routine_id: claimed.routine_id.clone(),
        script_ref: claimed.script_ref.clone(),
        action: "agent".into(),
        status: "succeeded".into(),
        result_json: None,
        error: None,
    };
    let enqueued = async {
        let Some((target, content, mut result)) =
            prepare(store, bot_http, &claimed, &prompt, checkpoint.as_ref()).await?
        else {
            return Ok::<_, anyhow::Error>(None);
        };

        if let Some(last_result) = last_result {
            result["script_last_result"] = json!(last_result);
        }
        let session_key = format!("routine:{}:run:{}", claimed.routine_id, claimed.run_id);
        let input = OutboxMessage {
            target: &target,
            content: &content,
            bot: "announce",
            source: "routine-runtime",
            reason_code: Some("routine_input"),
            session_key: Some(&session_key),
        };
        if !store
            .enqueue_agent_input(
                &claimed.run_id,
                input,
                result.clone(),
                checkpoint,
                next_due_at,
            )
            .await?
        {
            return Ok(None);
        }
        Ok(Some(result))
    }
    .await;
    match enqueued {
        Ok(Some(result)) => outcome.result_json = Some(result),
        Ok(None) => return Ok(None),
        Err(error) => {
            let error = error.to_string();
            let result = Some(json!({"error": error}));
            let closed = if terminal_failure_should_pause(pause_on_terminal_failure) {
                store
                    .fail_run_and_pause_routine(&claimed.run_id, &error, result.clone())
                    .await?
            } else {
                store
                    .fail_agent_run(&claimed.run_id, &error, result.clone(), None)
                    .await?
            };
            if !closed {
                return Ok(None);
            }
            outcome.status = "failed".into();
            outcome.error = Some(error);
            outcome.result_json = result;
        }
    }
    Ok(Some(outcome))
}

async fn prepare(
    store: &RoutineStore,
    bot_http: Option<&dyn RoutineBotHttpPort>,
    claimed: &ClaimedRoutineRun,
    prompt: &str,
    checkpoint: Option<&Value>,
) -> Result<Option<(String, String, Value)>> {
    let mode = store.run_execution_mode(&claimed.run_id).await?;
    let thread = match mode.as_deref() {
        Some("channel") => false,
        None | Some("thread") => true,
        Some("script") => bail!("agent_action_forbidden"),
        Some(_) => bail!("routine delivery mode is retired"),
    };
    store.validate_agent_input_checkpoint(checkpoint)?;
    let bot_http = bot_http.ok_or_else(|| anyhow!("routine Discord input unavailable"))?;
    let agent_id = claimed
        .agent_id
        .as_deref()
        .ok_or_else(|| anyhow!("routine agent is required"))?;
    let channels = AgentProviderChannels::load(store.pool(), agent_id).await?;
    let route = channels.route(agent_id, &ProviderChoice::default())?;
    let parent = channel_snowflake(&route.channel)
        .ok_or_else(|| anyhow!("invalid routine input channel"))?;
    let provider = route.provider.as_str();
    let content = match bot_http.input_mention(provider, parent, thread).await? {
        Some(bot) => format!("<@{bot}> {prompt}"),
        None => prompt.to_owned(),
    };
    if content.encode_utf16().count() > 2000 {
        bail!("routine input exceeds Discord's single-message limit");
    }
    if !store.claim_agent_input(&claimed.run_id).await? {
        return Ok(None);
    }
    let mut result = json!({
        "reason": "input_enqueued",
        "completion_evidence": "input_enqueued",
        "agent_id": agent_id,
        "provider": provider,
    });
    let channel = if thread {
        let resolved = resolve_routine_thread_http(bot_http, provider, agent_id).await?;
        let title: String = claimed.name.chars().take(100).collect();
        let parent_id = ChannelId::new(parent);
        let thread = parent_id
            .create_thread(
                &*resolved.http,
                CreateThread::new(title)
                    .kind(ChannelType::PublicThread)
                    .auto_archive_duration(AutoArchiveDuration::OneDay),
            )
            .await?;
        if thread.parent_id != Some(parent_id) || thread.kind != ChannelType::PublicThread {
            bail!("routine thread does not match its parent and public type");
        }
        result["input_thread_id"] = json!(thread.id.get().to_string());
        thread.id.get()
    } else {
        parent
    };
    Ok(Some((format!("channel:{channel}"), content, result)))
}

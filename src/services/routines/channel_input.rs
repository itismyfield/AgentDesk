use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};

use super::discord_port::{
    RoutineBotHttpPort, RoutineInputClaim, RoutineInputTarget, RoutineNotice,
    RoutineTurnStartOutcome, RoutineTurnStartRequest,
};
use super::execution_mode::RoutineExecutionMode;
use super::provider_choice::{ProviderRoute, channel_snowflake, routine_thread_route};
use super::store::{ClaimedRoutineRun, RoutineStore};
use super::text::{compact, compact_multiline};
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
        retry_lookup: Option<bool>,
    },
    Inactive,
}

pub(super) async fn deliver(
    store: &RoutineStore,
    bot_http: Option<&dyn RoutineBotHttpPort>,
    claimed: &ClaimedRoutineRun,
    prompt: String,
    detection: Option<&str>,
    checkpoint: Option<&Value>,
) -> InputOutcome {
    let mut result = json!({});
    let mut claimed_input = false;
    let mut retry_lookup = None;
    let start = async {
        let (mode, post_prompt, source_message_url) =
            store.run_delivery_spec(&claimed.run_id).await?;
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
        let state = store.check_state(&claimed.routine_id).await?;
        let mut requested = (state["input_thread_id"].as_str())
            .and_then(channel_snowflake)
            .filter(|_| !thread);
        if let Some(id) = requested {
            match target.read_parent(id).await {
                Ok(Some(owner)) if owner == parent => {}
                Ok(_) | Err((404, _)) => requested = None,
                Err((status, _)) => {
                    retry_lookup = Some(!(400..500).contains(&status));
                    result["thread_lookup_retry"] = json!(retry_lookup);
                    bail!("requested routine thread {id} lookup failed under {parent} (status {status})");
                }
            }
        }
        if !store.claim_agent_input(&claimed.run_id).await? {
            return Ok(None);
        }
        claimed_input = true;
        result = json!({"agent_id":agent_id, "provider":provider, "delivery":"turn_start"});
        let channel = if thread {
            let thread = target.open_thread(parent, &claimed.display_name).await?;
            result["input_thread_id"] = json!(thread.to_string());
            thread
        } else {
            requested.unwrap_or(parent)
        };
        let (origin_id, one_shot) = store
            .input_origin(claimed, provider, parent, channel)
            .await?;
        let prompt = match source_message_url {
            Some(url) if prompt.lines().next() != Some(url.as_str()) => format!("{url}\n{prompt}"),
            _ => prompt,
        };
        result["prompt_post"] = post_prompt_notice(
            bot_http,
            &target,
            channel,
            if !post_prompt && claimed.script_ref == super::execution_mode::PROMPT && one_shot {
                "알림"
            } else {
                &claimed.display_name
            },
            &prompt,
            post_prompt,
            detection,
        )
        .await;
        let outcome = bot_http
            .start_agent_turn(
                &target,
                RoutineTurnStartRequest {
                    interrupt_policy: None,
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
                retry_lookup,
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
    let (_, route, _) = routine_thread_route(store.pool(), &claimed.routine_id, agent_id).await?;
    let parent = channel_snowflake(&route.channel)
        .ok_or_else(|| anyhow!("invalid routine input channel"))?;
    Ok((agent_id, route, parent))
}

fn notice_chunks(
    name: &str,
    prompt: &str,
    post_prompt: bool,
    detection: Option<&str>,
) -> Vec<RoutineNotice> {
    let name = compact_multiline(name, 80);
    if !post_prompt {
        let start = format!("-# ⏰ 예약 작업 {name} 실행 시작");
        return vec![RoutineNotice::Text(
            prepend_inline_operational_alert_origin(&start),
        )];
    }
    if let Some(output) = detection {
        let mut lines = output.lines().filter(|line| !line.trim().is_empty());
        let mut text = format!("**{name}**");
        for line in lines.by_ref().take(8) {
            text.push('\n');
            text.push_str(&compact(line, 200));
        }
        let remaining = lines.count();
        if remaining > 0 {
            text.push_str(&format!("\n외 {remaining}건"));
        }
        return vec![RoutineNotice::Detection(text)];
    }
    let header = format!("-# ⏰ 예약 작업 {name} 프롬프트");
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
            RoutineNotice::Text(if total == 1 {
                format!("{marked_header}\n{chunk}")
            } else {
                format!("{marked_header} ({}/{total})\n{chunk}", i + 1)
            })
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
    detection: Option<&str>,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    let chunks = notice_chunks(name, prompt, post_prompt, detection);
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

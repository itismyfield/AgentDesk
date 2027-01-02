use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};

use super::discord_port::{
    RoutineAiRequest, RoutineBotHttpPort, RoutineCardNotice, RoutineInputClaim, RoutineInputTarget,
    RoutineNotice, RoutineTurnStartOutcome, RoutineTurnStartRequest,
};
use super::execution_mode::{PROMPT, RoutineExecutionMode};
use super::provider_choice::{
    ProviderRoute, RunAi, RunAiMode, RunPick, channel_snowflake, parse_provider,
    routine_thread_route,
};
use super::store::{ClaimedRoutineRun, RoutineStore};
use super::text::{compact, compact_multiline};

pub(super) enum InputOutcome {
    Accepted(Value),
    Failed {
        error: String,
        result: Value,
        claimed_input: bool,
        retry_thread: Option<bool>,
    },
    Inactive,
}

fn refused(status: u16) -> bool {
    (400..500).contains(&status) && status != 429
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
    let mut retry_thread = None;
    let start = async {
        let (mode, post_prompt, source_message_url, late) =
            store.run_delivery_spec(&claimed.run_id).await?;
        let thread = match mode {
            Some(RoutineExecutionMode::Channel) => false,
            None | Some(RoutineExecutionMode::Thread) => true,
            Some(RoutineExecutionMode::Script) => bail!("agent_action_forbidden"),
            Some(RoutineExecutionMode::Headless) => bail!("routine delivery mode is retired"),
        };
        store.validate_agent_input_checkpoint(checkpoint)?;
        let bot_http = bot_http.ok_or_else(|| anyhow!("routine Discord input unavailable"))?;
        let state = store.check_state(&claimed.routine_id).await?;
        let mut requested = if thread {
            match store
                .previous_watch_thread(&claimed.routine_id, checkpoint)
                .await?
            {
                Some(id) => Some(id),
                None => store.run_spec(&claimed.run_id).await?["input_thread_id"].as_u64(),
            }
        } else {
            state["input_thread_id"]
                .as_str()
                .and_then(channel_snowflake)
        };
        let (agent_id, mut route, parent) = agent_channel(store, claimed, requested).await?;
        let mut reader = None;
        if let Some(id) = requested {
            let target = bot_http
                .input_target(route.provider.as_str(), parent, thread)
.await?;
            match target.read_parent(id).await {
                Ok(Some(owner)) if owner == parent => {}
                Ok(_) | Err((404, _)) => {
                    requested = None;
                    (_, route, _) = agent_channel(store, claimed, None).await?;
                }
                Err((status, _)) => {
                    let retry = !refused(status);
                    retry_thread = Some(retry);
                    if retry {
                        result["input_thread_id"] = json!(id.to_string());
                    }
                    bail!("requested routine thread {id} lookup failed under {parent} (status {status})");
                }
            }
            reader = Some(target);
        }
        let place = (agent_id, parent, requested.unwrap_or(parent));
        let ai = run_ai(store, bot_http, claimed, &route, &state, place).await?;
        let provider = ai.provider.as_str();
        let target = match reader.filter(|_| provider == route.provider.as_str()) {
            Some(target) => target,
            None => bot_http.input_target(provider, parent, thread).await?,
        };
        if !store.claim_agent_input(&claimed.run_id).await? {
            return Ok(None);
        }
        claimed_input = true;
        result = json!({"agent_id":agent_id, "provider":provider, "delivery":"turn_start"});
        let (name, script) = (&claimed.display_name, &claimed.script_ref);
        let name = super::execution_mode::shown_name(name, script, post_prompt);
        let channel = match requested {
            Some(id) => id,
            None if thread => match target.open_input_thread(parent, name).await {
                Ok(id) => id,
                Err((status, error)) => {
                    retry_thread = refused(status).then_some(false);
                    bail!(error);
                }
            },
            None => parent,
        };
        if thread {
            result["input_thread_id"] = json!(channel.to_string());
        }
        let (origin_id, tracking) = store
            .input_origin(claimed, provider, parent, channel, checkpoint)
            .await?;
        result["answer_tracking"] = tracking;
        let prompt = match source_message_url {
            Some(url) if prompt.lines().next() != Some(url.as_str()) => format!("{url}\n{prompt}"),
            _ => prompt,
        };
        let prompt = match late {
            Some(due) => format!("원래 예약 시각은 {}였어요. 늦게 시작했어요.\n{prompt}", due.to_rfc3339()),
            None => prompt,
        };
        result["prompt_post"] = post_routine_card(
            store,
            bot_http,
            &target,
            (claimed, &state),
            (agent_id, provider, parent, channel),
            &origin_id,
            (name, detection.filter(|_| post_prompt), late.map(|due| due.timestamp())),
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
            result["answer_state"] = json!("pending");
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
                retry_thread,
            }
        }
    }
}

async fn run_ai(
    store: &RoutineStore,
    bot_http: &dyn RoutineBotHttpPort,
    claimed: &ClaimedRoutineRun,
    route: &ProviderRoute,
    state: &Value,
    (agent, parent, channel): (&str, u64, u64),
) -> Result<RunAi> {
    let settled = |mode| RunAi {
        mode,
        provider: route.provider.as_str().into(),
        model: route.model.clone(),
        effort: None,
        reason: None,
    };
    let ai = match route.pick {
        RunPick::Channel => settled(RunAiMode::Channel),
        RunPick::Fixed => settled(RunAiMode::Fixed),
        RunPick::Auto { same_provider_only } => match store.chosen_run_ai(&claimed.run_id).await? {
            Some(chosen) => chosen,
            None => {
                let (description, _) = store.run_card_details(claimed).await?;
                let registered = state["check_input"]["prompt"]
                    .as_str()
                    .filter(|_| claimed.script_ref == PROMPT);
                let text = [
                    Some(claimed.display_name.as_str()),
                    description.as_deref(),
                    registered,
                ];
                let text = text.into_iter().flatten().collect::<Vec<_>>().join("\n");
                let request = RoutineAiRequest {
                    pool: store.pool(),
                    usual: &route.provider,
                    channel,
                    parent,
                    agent,
                    text: &text,
                    same_provider_only,
                };
                bot_http.choose_ai(request).await?
            }
        },
    };
    let ai = store.pin_run_ai(&claimed.run_id, &ai).await?;
    parse_provider(&ai.provider).map_err(anyhow::Error::msg)?;
    Ok(ai)
}

pub(super) async fn agent_channel<'a>(
    store: &RoutineStore,
    claimed: &'a ClaimedRoutineRun,
    thread: Option<u64>,
) -> Result<(&'a str, ProviderRoute, u64)> {
    let agent_id = claimed
        .agent_id
        .as_deref()
        .ok_or_else(|| anyhow!("routine agent is required"))?;
    let (_, route, _) =
        routine_thread_route(store.pool(), &claimed.routine_id, agent_id, thread).await?;
    let parent = channel_snowflake(&route.channel)
        .ok_or_else(|| anyhow!("invalid routine input channel"))?;
    Ok((agent_id, route, parent))
}

async fn post_routine_card(
    store: &RoutineStore,
    bot_http: &dyn RoutineBotHttpPort,
    target: &RoutineInputTarget,
    (claimed, state): (&ClaimedRoutineRun, &Value),
    (agent_id, provider, parent, channel): (&str, &str, u64, u64),
    origin_id: &str,
    (name, detection, scheduled_for): (&str, Option<&str>, Option<i64>),
) -> Value {
    let result = async {
        let (description, started) = store.run_card_details(claimed).await?;
        let redact = |text: &str| crate::utils::redact::redact_known_secrets(text);
        let registered = state["check_input"]["prompt"]
            .as_str()
            .filter(|_| claimed.script_ref == PROMPT);
        let task_detail = [registered, description.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|text| !text.is_empty())
            .map(redact);
        let card = RoutineNotice::Card(RoutineCardNotice {
            pool: store.pool().clone(),
            run_id: claimed.run_id.clone(),
            origin_id: origin_id.to_owned(),
            agent_id: agent_id.to_owned(),
            provider: provider.to_owned(),
            parent,
            name: compact_multiline(&redact(name), 80),
            description: description
                .as_deref()
                .map(|text| compact_multiline(&redact(text), 180))
                .filter(|text| !text.is_empty()),
            task_detail,
            detection: detection.map(|text| compact(&redact(text), 1200)),
            started: started.timestamp(),
            scheduled_for,
        });
        bot_http.post_notice(target, channel, card).await
    };
    match timeout_at(Instant::now() + Duration::from_secs(10), result).await {
        Ok(Ok(id)) => json!({"mode":"card","status":"ok","chunk_count":1,
            "posted_chunks":1,"message_ids":[id.to_string()]}),
        Ok(Err(_)) | Err(_) => json!({"mode":"card","status":"failed","chunk_count":1,
            "posted_chunks":0,"message_ids":[],"error":"routine_card_post_failed"}),
    }
}

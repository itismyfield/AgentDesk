use super::*;
use crate::db::{
    imsg_reply::{channel as journal, read_obligation},
    postgres::shared_config::Setting,
};
use crate::domain::{agent_handoff::InterruptPolicy, ids::ChannelId, provider::ProviderKind};
use crate::services::agents::input_result::imessage_answer;
use forwarding::ForwardResolution;
use sha2::{Digest, Sha256};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    time::{sleep, timeout},
};

const TICK: Duration = Duration::from_secs(1);

pub(crate) fn start(path: Option<std::ffi::OsString>, state: impl FnOnce() -> AppState) {
    let Some(path) = path.filter(|p| !p.is_empty()) else {
        return;
    };
    if path == "owner" {
        return;
    }
    let state = state();
    tokio::spawn(async move {
        let Ok(raw) = tokio::fs::read(path).await else {
            tracing::warn!("imessage config unreadable");
            return;
        };
        let Ok(cfg) = serde_json::from_slice::<Value>(&raw) else {
            tracing::warn!("imessage config malformed");
            return;
        };
        if cfg["people"].as_array().is_none_or(Vec::is_empty) {
            return;
        }
        loop {
            let _ = connection(&state, &cfg).await;
            tracing::warn!("imessage connection closed");
            sleep(TICK * 2).await;
        }
    });
}

async fn connection(state: &AppState, cfg: &Value) -> Option<()> {
    let pool = state.pg_pool_ref()?;
    let script = include_str!("../../../../scripts/imessage_channel.py");
    let mut child = tokio::process::Command::new("ssh")
        .args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=5",
            "--",
            cfg["ssh"].as_str()?,
            "python3 -u -c 'import json,sys;exec(json.loads(sys.stdin.readline()))'",
        ])
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let mut lines = BufReader::new(child.stdout.take()?).lines();
    stdin
        .write_all(format!("{}\n{cfg}\n", json!(script)).as_bytes())
        .await
        .ok()?;
    let mut ack = Value::Null;
    let mut last_error = Value::Null;
    loop {
        for row in journal::pending(pool).await.ok()? {
            if let Some(body) = imessage_answer(pool, &row).await {
                journal::answer(pool, &row.origin_id, &body).await.ok()?;
            }
        }
        let job = journal::next_send(pool).await.ok()?;
        let command = json!({"ack":ack,"send":job});
        let reply: Value = timeout(TICK * 8, async {
            stdin
                .write_all(format!("{command}\n").as_bytes())
                .await
                .ok()?;
            serde_json::from_str(&lines.next_line().await.ok()??).ok()
        })
        .await
        .ok()??;
        if reply["error"] != last_error {
            last_error = reply["error"].clone();
            match last_error.as_str() {
                Some("unregistered_cursor") => {
                    tracing::warn!("imessage registration needs start position")
                }
                Some("locked") => tracing::warn!("imessage reader locked"),
                Some(_) => tracing::warn!("imessage cursor or input invalid"),
                None => {}
            }
        }
        if reply["sent"] == true {
            journal::sent(
                pool,
                serde_json::from_value(command["send"]["id"].clone()).ok()?,
            )
            .await
            .ok()?;
        }
        let event = &reply["event"];
        ack = Value::Null;
        if event.is_object()
            && let Ok(Some(())) = timeout(TICK * 8, accept(state, cfg, event)).await
        {
            ack = event["guid"].clone();
        } else {
            if event.is_object() {
                tracing::warn!("imessage admission pending");
            }
            sleep(TICK).await
        }
    }
}

fn digest(v: &Value) -> String {
    format!("{:x}", Sha256::digest(v.to_string()))
}

pub(super) async fn accept(state: &AppState, cfg: &Value, event: &Value) -> Option<()> {
    let pool = state.pg_pool_ref()?;
    let id = event["guid"].as_str()?;
    let person = event["person"].as_i64().filter(|p| *p > 0)?;
    let user = cfg["people"]
        .as_array()?
        .iter()
        .find(|p| p["id"] == person)?;
    let mut request = json!({"kind":"imessage_channel","person":person,"origin":id,"target":event["target"],"text":event["text"]});
    let fingerprint = digest(&request);
    let confirmed = || read_obligation(pool, id);
    let retracted = event["retracted"] == true;
    if let Some(row) = confirmed().await.ok()? {
        return (row.person_id == person
            && (retracted || row.admission_result?["fingerprint"] == fingerprint))
            .then_some(());
    }
    request["fingerprint"] = fingerprint.clone().into();
    let scope = format!("imsg:{id}");
    let setting = Setting("approved", &scope);
    let context = state.into();
    let previous = setting.read(pool).await.ok()?.unwrap_or_default();
    if retracted {
        if !previous.is_empty() && !previous.starts_with('!') {
            let deleted = setting.delete_value(pool, &previous);
            return deleted.await.ok()?.then_some(());
        }
        return Some(());
    }
    let mut personal = user["target"].clone();
    if let Some(channel) = personal["channel_id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        && let Some((selected, _)) = crate::db::agents::channel_selection(pool, channel)
            .await
            .ok()?
    {
        personal["provider"] = selected.as_str().into();
    }
    let default = &personal;
    if !request["target"].is_object()
        || previous
            .trim_start_matches('!')
            .starts_with(&format!("{fingerprint}/{}", digest(default)))
    {
        request["target"] = default.clone();
    }
    loop {
        let dest = &request["target"];
        let channel = dest["channel_id"].as_str()?;
        if crate::db::dispatched_sessions::hosted_execution::external::detached(pool, channel)
            .await
            .ok()?
        {
            if dest == default {
                return None;
            }
            request["target"] = default.clone();
            continue;
        }
        let owner = card::handoff_owner(
            &context,
            pool,
            dest["agent"].as_str()?,
            dest["provider"].as_str()?,
            channel,
        )
        .await
        .ok()?;
        let owner = owner.as_deref().or(state.cluster_instance_id.as_deref())?;
        let route = forwarding::resolve_forward_target(&context, Some(owner), pool).await;
        if matches!(route, ForwardResolution::Unavailable { .. }) {
            return None;
        }
        request["owner"] = owner.into();
        let offer = approval(&request)?;
        let prefix = format!("!{offer}:");
        if !setting.insert_if_absent(pool, &offer).await.ok()? {
            let old = setting.read(pool).await.ok()??;
            if old != offer && !old.starts_with(&prefix) {
                old.strip_prefix(&format!("{fingerprint}/"))?;
                let swapped = setting.exchange(pool, &old, &offer);
                swapped.await.ok()?.then_some(())?;
            }
        }
        let status = match route {
            ForwardResolution::Local => receive(state, &request).await?,
            ForwardResolution::Forward(node) => forwarding::trusted_request(
                &context,
                &node,
                reqwest::Method::POST,
                "/api/internal/approved-input",
            )
            .ok()?
            .json(&request)
            .send()
            .await
            .ok()?
            .status(),
            ForwardResolution::Unavailable { .. } => return None,
        };
        if status == StatusCode::GONE && request["target"] != *default {
            request["target"] = default.clone();
            continue;
        }
        if !status.is_success()
            || confirmed().await.ok()??.admission_result?["fingerprint"] != fingerprint
        {
            return None;
        }
        let used = setting.read(pool).await.ok()?;
        if let Some(used) = used.filter(|v| v.starts_with(&prefix)) {
            setting.delete_value(pool, &used).await.ok()?;
        }
        return Some(());
    }
}

fn approval(request: &Value) -> Option<String> {
    Some(format!(
        "{}/{}/{}",
        request["fingerprint"].as_str()?,
        digest(&request["target"]),
        digest(request)
    ))
}

pub(super) async fn receive(state: &AppState, request: &Value) -> Option<StatusCode> {
    let pool = state.pg_pool_ref()?;
    imsg_reply::channel_role()?;
    let local = state.cluster_instance_id.as_deref()?;
    let origin_id = request["origin"].as_str()?;
    let scope = format!("imsg:{origin_id}");
    let setting = Setting("approved", &scope);
    let offer = approval(request)?;
    let prefix = format!("!{offer}:");
    let claimed = format!("{prefix}{}", uuid::Uuid::new_v4());
    let old = setting.read(pool).await.ok()??;
    if request["owner"] != local || (old != offer && !old.starts_with(&prefix)) {
        return None;
    }
    let claim = async {
        if setting
            .exchange(pool, &old, &claimed)
            .await
            .unwrap_or(false)
        {
            Ok(())
        } else {
            Err("approval changed".to_string())
        }
    };
    let dest = &request["target"];
    let agent_id = dest["agent"].as_str()?;
    let provider = dest["provider"].as_str()?;
    let registry = state.health_registry.as_deref()?;
    let mut target = match resolve_agent_turn_target(
        pool,
        Some(registry),
        agent_id,
        None,
        Some(dest["channel_id"].as_str()?),
    )
    .await
    {
        Ok(target) => target,
        Err((
            StatusCode::FORBIDDEN
            | StatusCode::NOT_FOUND
            | StatusCode::GONE
            | StatusCode::CONFLICT
            | StatusCode::UNPROCESSABLE_ENTITY,
            _,
        )) if old == offer => {
            return Some(StatusCode::GONE);
        }
        Err(_) => return None,
    };
    let channel_id = target.channel_id;
    let logical = target.logical_channel();
    let canonical = channel_id.to_string();
    if target.thread.is_some()
        && let Some((selected, _)) = crate::db::agents::channel_selection(pool, channel_id)
            .await
            .ok()?
    {
        target.provider = selected;
    }
    if target.provider.as_str() != provider {
        return (old == offer).then_some(StatusCode::GONE);
    }
    if dest["channel_id"] != canonical {
        return None;
    }
    let author_id = request["person"].as_u64()?;
    let text = request["text"].as_str()?;
    let writer = imsg_reply::agy_input::ready(&target.provider, channel_id, logical);
    let hash = if target.provider == ProviderKind::Antigravity {
        writer.as_ref()?;
        imsg_reply::agy_input::request_hash(
            &imsg_reply::AdmissionInput {
                origin_id,
                agent_id,
                channel_id,
                provider,
                author_id,
                source: "imessage",
                text,
            },
            logical,
        )
    } else {
        digest(request)
    };
    let data = json!({"channel":true,"origin":origin_id,"agent":agent_id,"channel_id":canonical,
        "person":author_id,"target":dest,"hash":hash,"fingerprint":request["fingerprint"],"unsupported":text.is_empty()});
    if text.is_empty() {
        claim.await.ok()?;
        journal::confirm(pool, &data).await.ok()?;
        return Some(StatusCode::NO_CONTENT);
    }
    let input = HumanInputRequest {
        channel_id: ChannelId::new(channel_id),
        provider: target.provider,
        text: text.into(),
        author_id,
        source: "imessage".into(),
        channel_name_hint: None,
        metadata: Some(
            json!({"interrupt_policy":InterruptPolicy::NextTurn,"imessage_channel":data,
            "human_input":{"source":"imessage","origin_id":origin_id,"author_discord_user_id":author_id.to_string()}}),
        ),
    };
    if !registry
        .admit_imessage(input, target.thread.as_ref(), writer.as_ref(), claim)
        .await
        .ok()?
    {
        if old == offer {
            setting.exchange(pool, &claimed, &offer).await.ok()?;
        }
        return None;
    }
    super::super::imessage_input_notice::echo(
        pool,
        channel_id,
        &format!("guid:{origin_id}"),
        Some(text),
    )
    .await;
    Some(StatusCode::NO_CONTENT)
}

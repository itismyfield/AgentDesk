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
            return;
        };
        let Ok(cfg) = serde_json::from_slice::<Value>(&raw) else {
            return;
        };
        if !cfg["people"].as_array().is_some_and(|v| !v.is_empty()) {
            return;
        }
        loop {
            let _ = connection(&state, &cfg).await;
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
            sleep(TICK).await
        }
    }
}

fn digest(v: &Value) -> String {
    format!("{:x}", Sha256::digest(v.to_string()))
}

async fn accept(state: &AppState, cfg: &Value, event: &Value) -> Option<()> {
    let pool = state.pg_pool_ref()?;
    let id = event["guid"].as_str()?;
    let person = event["person"].as_i64().filter(|p| *p > 0)?;
    let user = cfg["people"]
        .as_array()?
        .iter()
        .find(|p| p["id"] == person)?;
    let target = if event["target"].is_object() {
        &event["target"]
    } else {
        &user["target"]
    };
    let agent = target["agent"].as_str()?;
    let mut request = json!({"kind":"imessage_channel","person":person,"origin":id,"target":target,"text":event["text"]});
    let fingerprint = digest(&request);
    let confirmed = || read_obligation(pool, id);
    if let Some(row) = confirmed().await.ok()? {
        return (row.admission_result?["fingerprint"] == fingerprint).then_some(());
    }
    let context = state.into();
    let owner = sqlx::query_scalar(
        "SELECT owner_instance_id FROM intake_session_owners
        WHERE provider=$1 AND raw_channel_id=$2 AND status='active'",
    )
    .bind(target["provider"].as_str()?)
    .bind(target["channel_id"].as_str()?)
    .fetch_optional(pool)
    .await
    .ok()?;
    let owner = card::session_owner(&context, pool, agent, target, owner, true)
        .await
        .ok()?;
    let owner = owner.as_deref().or(state.cluster_instance_id.as_deref())?;
    request["owner"] = owner.into();
    request["fingerprint"] = fingerprint.into();
    let scope = format!("imsg:{id}");
    let setting = Setting("approved", &scope);
    let proof = digest(&request);
    if !setting.insert_if_absent(pool, &proof).await.ok()?
        && setting.read(pool).await.ok()?? != proof
    {
        return None;
    }
    match forwarding::resolve_forward_target(&context, Some(owner), pool).await {
        ForwardResolution::Local => receive(state, &request).await?,
        ForwardResolution::Forward(node) => {
            forwarding::trusted_request(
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
            .error_for_status()
            .ok()?;
        }
        ForwardResolution::Unavailable { .. } => return None,
    }
    if confirmed().await.ok()??.admission_result?["fingerprint"] != request["fingerprint"] {
        return None;
    }
    setting.delete_value(pool, &proof).await.ok()?;
    Some(())
}

pub(super) async fn receive(state: &AppState, request: &Value) -> Option<()> {
    let pool = state.pg_pool_ref()?;
    imsg_reply::channel_role()?;
    let local = state.cluster_instance_id.as_deref()?;
    let origin_id = request["origin"].as_str()?;
    let proof = digest(request);
    if request["owner"] != local
        || Setting("approved", &format!("imsg:{origin_id}"))
            .read(pool)
            .await
            .ok()??
            != proof
    {
        return None;
    }
    let dest = &request["target"];
    let agent_id = dest["agent"].as_str()?;
    let provider = dest["provider"].as_str()?;
    let registry = state.health_registry.as_deref()?;
    let target = resolve_agent_turn_target(
        pool,
        Some(registry),
        agent_id,
        Some(provider),
        Some(dest["channel_id"].as_str()?),
    )
    .await
    .ok()?;
    let channel_id = target.channel_id;
    let logical = target.logical_channel();
    if target.provider.as_str() != provider || dest["channel_id"] != channel_id.to_string() {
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
        proof
    };
    let data = json!({"channel":true,"origin":origin_id,"agent":agent_id,"channel_id":channel_id.to_string(),
        "person":author_id,"target":dest,"hash":hash,"fingerprint":request["fingerprint"],"unsupported":text.is_empty()});
    if text.is_empty() {
        return journal::confirm(pool, &data).await.ok();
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
    registry
        .admit_imessage(input, target.thread.as_ref(), writer.as_ref())
        .await
        .ok()?;
    super::super::imessage_input_notice::echo(
        pool,
        channel_id,
        &format!("guid:{origin_id}"),
        Some(text),
    )
    .await;
    Some(())
}

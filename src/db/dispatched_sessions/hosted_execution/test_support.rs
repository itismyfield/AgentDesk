//! Hosted execution rows the upper-crate tests build and compare against.

use serde_json::{Value, json};

use super::*;

pub const TOKEN: &str = "discord_0123456789abcdef";

pub fn owner(channel_id: &str) -> HostedOwner {
    HostedOwner {
        provider: "claude".into(),
        discord_token_hash: TOKEN.into(),
        channel_id: channel_id.into(),
        logical_key: "AgentDesk-claude-hosted".into(),
        owner_node: "test-node".into(),
        runtime_root: "/adk/runtime".into(),
    }
}

pub fn pending(owner: &HostedOwner, nonce: &str) -> HostedExecution {
    let source_ref = SourceRef {
        runtime_root: owner.runtime_root.clone(),
        channel: owner.channel_id.clone(),
        provider: owner.provider.clone(),
        logical_key: owner.logical_key.clone(),
        execution_nonce: nonce.into(),
        initial_source: None,
        baseline_event_seq: None,
    };
    HostedExecution::pending(owner.clone(), nonce.into(), source_ref)
}

pub fn location(pane_id: &str) -> HostedLocation {
    HostedLocation {
        host: "herdr".into(),
        execution_node: "test-node".into(),
        endpoint_config_key: "herdr.default".into(),
        socket_addr: "/adk/herdr.sock".into(),
        named_session: "agentdesk".into(),
        pane_id: pane_id.into(),
    }
}

pub fn expected(nonce: &str, root_pid: u32) -> ExpectedExecution {
    ExpectedExecution {
        binding_provider: "claude".into(),
        binding_nonce: nonce.into(),
        root: ProcessStamp {
            pid: root_pid,
            start: "1700000000".into(),
        },
        provider_process: ProcessStamp {
            pid: root_pid + 1,
            start: "1700000001".into(),
        },
        provenance: "launch".into(),
    }
}

pub fn record(owner: &HostedOwner, nonce: &str, state: HostedState) -> HostedExecution {
    let mut record = pending(owner, nonce);
    if state != HostedState::Pending {
        record.location = Some(location("pane-1"));
        record.expected = Some(expected(nonce, 100));
    }
    record.state = state;
    record
}

pub fn wire(record: &HostedExecution) -> Value {
    serde_json::to_value(record).unwrap()
}

pub async fn insert_session(pool: &PgPool, hosted: &HostedExecution) {
    let owner = &hosted.owner;
    let channel = &owner.channel_id;
    sqlx::query(
        "INSERT INTO sessions
         (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution)
         VALUES ($1, $5, 'idle', 'discord_channel', $2, $3, $4)",
    )
    .bind(format!(
        "{}/{}/{}:fixture-{channel}",
        owner.provider, owner.discord_token_hash, owner.owner_node
    ))
    .bind(&owner.discord_token_hash)
    .bind(channel)
    .bind(wire(hosted))
    .bind(&owner.provider)
    .execute(pool)
    .await
    .unwrap();
}

pub async fn insert_herdr_target(
    pool: &PgPool,
    provider: &str,
    token_hash: &str,
    channel: u64,
    target: &Value,
) {
    let mut owner = owner(&channel.to_string());
    owner.discord_token_hash = token_hash.into();
    owner.provider = provider.into();
    owner.logical_key = target["owner"].as_str().unwrap().into();
    owner.runtime_root = target["root"].as_str().unwrap().into();
    let nonce = target["execution_nonce"].as_str().unwrap();
    let mut hosted = record(&owner, nonce, HostedState::Bound);
    hosted.expected.as_mut().unwrap().binding_provider = provider.into();
    insert_session(pool, &hosted).await;
}

pub fn future_schema(owner: &HostedOwner) -> Value {
    let mut raw = wire(&record(owner, "n-future", HostedState::Retired));
    raw["schema"] = json!(2);
    raw
}

impl HostedObservation {
    pub fn known_fixture(record: HostedExecution) -> Self {
        let raw = Some(serde_json::to_value(&record).expect("fixture serializes"));
        Self {
            session_id: 0,
            session_key: None,
            raw,
            record: HostedRecord::Known(Box::new(record)),
            status: None,
        }
    }
}

pub fn externally_owned(
    record: &HostedExecution,
    transcript: &std::path::Path,
    sid: &str,
) -> HostedExecution {
    use crate::services::session_host::adopted;
    let transcript_path = transcript.display().to_string();
    let children = adopted::child_transcripts(&record.owner.provider, sid, transcript)
        .unwrap()
        .iter()
        .map(|(agent, path)| adopted::pin_transcript(agent, path).unwrap())
        .collect();
    let mut adopted_record = record.clone();
    adopted_record.source_ref.initial_source = Some(transcript_path.clone());
    adopted_record.ownership = HostedOwnership::ExternalOwned(Box::new(ExternalAdoption {
        provider_session_id: sid.into(),
        transcript_path,
        parent: adopted::pin_transcript(sid, transcript).unwrap(),
        children,
        server_identity: "pid=7".into(),
        owner_generation: 1,
        parent_channel_id: "826500".into(),
        channel_name: format!("ops-t{}", record.owner.channel_id),
        cwd: record.owner.runtime_root.clone(),
    }));
    adopted_record
}

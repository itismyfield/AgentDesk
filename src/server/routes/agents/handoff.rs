use crate::db::postgres::shared_config::Setting;
use crate::domain::provider::ProviderKind;
use crate::services::agents::delegation::{
    Delegation, DelegationOrigin, DelegationTerms, HandoffOrigin, handoff_origin,
    thread_worker::ThreadWorker,
};
use crate::services::agents::input_result::metadata_origin_id;
use crate::services::session_forwarding::{self as forward, ForwardResolution};
use adk_chat::agents_turn_target::target_error as fail;
use axum::Json;
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;

type Reply = (StatusCode, Json<Value>);

#[derive(Debug, Deserialize, Serialize)]
pub struct AgentHandoffBody {
    pub from_channel_id: Option<u64>,
    pub from_agent_id: String,
    pub prompt: String,
    #[serde(default)]
    pub channel_kind: Option<String>,
    #[serde(default)]
    pub prefix: Option<bool>,
    #[serde(default)]
    pub expect_reply: Option<bool>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    #[serde(default)]
    pub origin_id: Option<String>,
    #[serde(default)]
    pub delegation: Option<bool>,
    #[serde(default)]
    pub parent_turn_id: Option<String>,
    #[serde(default)]
    pub message_kind: Option<crate::domain::agent_handoff::HandoffMessageKind>,
    #[serde(default)]
    pub interrupt_policy: Option<crate::domain::agent_handoff::InterruptPolicy>,
    #[serde(default)]
    pub requester_channel_id: Option<String>,
    #[serde(default)]
    pub requester_key: Option<String>,
    #[serde(default)]
    pub next_check_at: Option<String>,
    #[serde(default)]
    pub supersedes_origin_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum AgentHandoffRequest {
    Direct(Box<AgentHandoffBody>),
    Forwarded(Box<HandoffWork>),
}

#[derive(Deserialize, Serialize)]
pub struct HandoffWork {
    ticket: String,
    body: AgentHandoffBody,
    requester: Requester,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Requester {
    pub terms: DelegationTerms,
    pub parent: Option<u64>,
    pub private: bool,
    pub reused: Option<ThreadWorker>,
}

fn unavailable() -> Reply {
    fail(
        StatusCode::SERVICE_UNAVAILABLE,
        "delegation_state_unavailable",
    )
}

impl HandoffWork {
    fn approval(&self, agent: &str, owner: &str) -> (Setting<'_>, String) {
        let raw = json!([agent.trim(), owner.trim(), self]).to_string();
        let proof = blake3::hash(raw.as_bytes()).to_hex().to_string();
        (Setting("handoff_work", &self.ticket), proof)
    }

    pub(super) async fn receive(
        self,
        pool: &PgPool,
        headers: &HeaderMap,
        agent: &str,
    ) -> Result<(AgentHandoffBody, Requester), Reply> {
        let denied = || fail(StatusCode::FORBIDDEN, "invalid_handoff_approval");
        let owner = forward::forwarded_session_owner(headers).ok_or_else(denied)?;
        let (approval, proof) = self.approval(agent, owner);
        if !forward::is_forwarded_request(headers)
            || !approval
                .delete_value(pool, &proof)
                .await
                .map_err(|_| unavailable())?
        {
            return Err(denied());
        }
        Ok((self.body, self.requester))
    }
}

impl Requester {
    pub(super) async fn resume(
        &self,
        pool: &PgPool,
        body: &mut AgentHandoffBody,
        agent: &str,
    ) -> Result<HandoffOrigin, (u16, &'static str)> {
        let provider = ProviderKind::from_str_or_unsupported(&self.terms.requester_provider);
        let id = metadata_origin_id(body.metadata.as_ref()).ok_or((400, "origin_id_invalid"))?;
        if let Some(origin) = DelegationOrigin::parse(&id) {
            return Ok(HandoffOrigin {
                requester_bindings: None,
                delegation: Some(Delegation {
                    origin,
                    requester_provider: provider,
                }),
                metadata: body.metadata.take(),
                accept_card_message_id: None,
                route: None,
            });
        }
        handoff_origin(
            pool,
            &body.from_agent_id,
            agent,
            true,
            Some(&id),
            body.metadata.take(),
            Some((self.terms.requester_channel, provider)),
        )
        .await
    }

    pub(super) async fn forward(
        self,
        pool: &PgPool,
        context: &forward::ForwardCallerContext,
        agent: &str,
        owner: &str,
        body: AgentHandoffBody,
    ) -> Result<(u64, Value), Reply> {
        let peer = match forward::resolve_forward_target(context, Some(owner), pool).await {
            ForwardResolution::Forward(peer) => peer,
            ForwardResolution::Unavailable { status, body } => return Err((status, Json(body))),
            ForwardResolution::Local => return Err(unavailable()),
        };
        let id = metadata_origin_id(body.metadata.as_ref()).ok_or_else(unavailable)?;
        let path = format!(
            "/api/agents/{}/handoff",
            forward::encode_path_segment(agent)
        );
        let request = forward::trusted_request(context, &peer, reqwest::Method::POST, &path)?;
        let work = HandoffWork {
            ticket: uuid::Uuid::new_v4().to_string(),
            body,
            requester: self,
        };
        let (approval, proof) = work.approval(agent, owner);
        if !approval
            .insert_if_absent(pool, &proof)
            .await
            .unwrap_or(false)
        {
            return Err(unavailable());
        }
        let (status, Json(value)) =
            forward::forward_json_response(request.json(&work), "handoff", &peer).await;
        if status != StatusCode::OK {
            let _ = approval.delete_value(pool, &proof).await;
            return Err((status, Json(value)));
        }
        let worker = value["channel_id"]
            .as_str()
            .and_then(|raw| raw.parse::<u64>().ok())
            .filter(|channel| *channel != 0 && value["origin_id"] == id)
            .ok_or_else(unavailable)?;
        Ok((worker, value))
    }
}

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
    #[serde(default)]
    pub prompt: String,
    #[serde(default, skip_serializing)]
    pub select_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routing_prompt: Option<String>,
    pub channel_kind: Option<String>,
    pub prefix: Option<bool>,
    pub expect_reply: Option<bool>,
    pub source: Option<String>,
    pub metadata: Option<serde_json::Value>,
    pub origin_id: Option<String>,
    pub delegation: Option<bool>,
    pub parent_turn_id: Option<String>,
    pub message_kind: Option<crate::domain::agent_handoff::HandoffMessageKind>,
    pub interrupt_policy: Option<crate::domain::agent_handoff::InterruptPolicy>,
    pub requester_channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_room_id: Option<String>,
    pub requester_key: Option<String>,
    pub next_check_at: Option<String>,
    pub supersedes_origin_id: Option<String>,
}

impl AgentHandoffBody {
    pub(super) fn take_voice_room(&mut self) -> Result<Option<u64>, Reply> {
        let Some(room) = self.voice_room_id.take() else {
            return Ok(None);
        };
        if self.delegation == Some(true)
            && self.expect_reply == Some(false)
            && self
                .origin_id
                .as_deref()
                .is_some_and(|origin| origin.starts_with("voice-"))
            && self
                .requester_key
                .as_deref()
                .is_some_and(|key| !key.trim().is_empty())
            && let Ok(id) = room.parse::<u64>()
            && id != 0
        {
            return Ok(Some(id));
        }
        Err(crate::utils::api::bad_request("invalid_voice_room"))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum AgentHandoffRequest {
    Direct(Box<AgentHandoffBody>),
    Forwarded(Box<HandoffWork>),
    Restart { restart_ticket: String },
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

static RELATIVE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"^\s*(?:보[낸낼]|받[은을]|드[린릴]|[온올준줄]|보내는|받는|주는|오는)\s+")
        .unwrap()
});
static CLAUSE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r#"한테|에게|께|더러|보고\s|이라고|라고|[,.!?？"'“”‘’\n]"#).unwrap()
});

fn nested_recipients(text: &str) -> bool {
    let mut previous = "";
    for hit in CLAUSE.find_iter(text) {
        let rest = &text[hit.end()..];
        let marker = hit.as_str().trim();
        match marker {
            "보고" => {
                if !previous.is_empty() && CLAUSE.find(rest).is_some_and(|m| m.as_str() == "라고")
                {
                    return true;
                }
                previous = marker;
            }
            "한테" | "에게" | "께" | "더러" if !RELATIVE.is_match(rest) => {
                if previous == marker {
                    return true;
                }
                previous = marker;
            }
            _ => previous = "",
        }
    }
    false
}

fn addressed(text: &str, name: &str, alias: bool) -> Option<String> {
    let key: String = name
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    if key.is_empty() || !alias && key.chars().count() == 1 {
        return None;
    }
    let spoken = key
        .chars()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join(r"[\s_-]*");
    let pattern = regex::Regex::new(&format!(
        r"(?i)(?:^\s*{spoken}(?:님|씨|야|아)?\s*[.,!?]|(?:^|[^\pL\pN]){spoken}\s*(?:님|씨)?(?:(한테|에게|께|더러|보고)|\s*(?:시켜(?:서|줘)?|물어봐줘|맡겨줘|해달라고해)(?:[^\pL\pN]|$)))"
    )).ok()?;
    pattern
        .captures_iter(text)
        .any(|hit| {
            let Some(particle) = hit.get(1) else {
                return true;
            };
            let rest = &text[particle.end()..];
            if particle.as_str() == "보고" {
                rest.starts_with(char::is_whitespace)
                    && CLAUSE.find(rest).is_some_and(|m| m.as_str() == "라고")
            } else {
                !RELATIVE.is_match(rest)
            }
        })
        .then_some(key)
}

fn domains(fields: &[String]) -> impl Iterator<Item = &str> {
    fields
        .iter()
        .map(String::as_str)
        .filter(|k| !k.starts_with("호칭:"))
}

pub(super) async fn pick_agent(
    pool: &PgPool,
    from: &str,
    input_text: String,
) -> Result<String, Reply> {
    use super::super::respond::{ok, pool_unavailable};
    use crate::services::agents::delegation::masked_text;
    use crate::services::decision_gate::{
        DecisionRequest, DecisionResult, DecisionValue, Feature, NoAnswerReason, OffReason,
        Question, Scope, installed,
    };
    use sqlx::Row;
    let rows = crate::db::agent_read::list_agent_rows(pool)
        .await
        .map_err(|_| pool_unavailable())?;
    let config = crate::config::runtime_config_optional();
    let candidates: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let (id, keywords) = crate::db::agent_read::directory_entry(row, config.as_ref())?;
            crate::db::agents::AgentChannelBindings::from_row(row)
                .ok()?
                .primary_channel()?;
            (id != from).then_some((id, keywords, row))
        })
        .collect();
    if candidates.is_empty() {
        return Ok(from.into());
    }
    let started = tokio::time::Instant::now();
    let record = |reason: &str, status: Option<u16>| {
        let http_status = status.map_or_else(|| "none".into(), |code| code.to_string());
        let elapsed_ms = started.elapsed().as_millis();
        tracing::info!(%reason, %http_status, elapsed_ms, "handoff selection");
    };
    let undecided = |reason: &str, status| {
        record(reason, status);
        let peers: Vec<_> = candidates
            .iter()
            .map(|(id, keywords, row)| {
                let name = row
                    .try_get::<&str, _>("name_ko")
                    .or_else(|_| row.try_get("name"))
                    .unwrap_or(id);
                json!({"id":id, "name":name, "peer_keywords":domains(keywords).collect::<Vec<_>>()})
            })
            .collect();
        ok(json!({"ok":false,"reason":"undecided","candidates":peers}))
    };
    if masked_text(&input_text) != input_text {
        return Err(undecided("masked", None));
    }
    let nested = nested_recipients(&input_text);
    let direct = if nested {
        &[][..]
    } else {
        candidates.as_slice()
    };
    let mut hits = Vec::new();
    for (id, fields, row) in direct {
        let names = std::iter::once(*id)
            .chain(row.try_get::<&str, _>("name_ko").ok())
            .chain(row.try_get::<&str, _>("name").ok())
            .map(|name| (name, false));
        let aliases = fields
            .iter()
            .filter_map(|field| field.strip_prefix("호칭:").map(|alias| (alias, true)));
        for (name, alias) in names.chain(aliases) {
            if let Some(key) = addressed(&input_text, name, alias) {
                hits.push((*id, key));
            }
        }
    }
    let mut named = hits.iter().filter(|(_, key)| {
        !hits
            .iter()
            .any(|(_, other)| other != key && other.contains(key.as_str()))
    });
    if let Some((id, _)) = named.next() {
        if named.any(|(other, _)| other != id) {
            record("ambiguous", None);
            return Err(ok(json!({"ok":false,"reason":"unlisted","ambiguous":true})));
        }
        record("named", None);
        return Ok((*id).to_owned());
    }
    let gate = installed().ok_or_else(|| undecided(OffReason::NotInstalled.as_str(), None))?;
    let mut options = vec![
        ("none".into(), "누구에게 맡기라는 말이 없고 특정 담당의 일이 아니거나 애매함".into()),
        (
            "unlisted".into(),
            "목록에 없는 이름을 불러 일을 시키거나, 이름 없이 다른 담당이나 다른 사람에게 맡기라고만 함. 내용에 등장한 사람은 제외".into(),
        ),
    ];
    for (index, (_, fields, _)) in candidates.iter().enumerate() {
        let keywords = if nested {
            fields.join(", ")
        } else {
            domains(fields).collect::<Vec<_>>().join(", ")
        };
        let description = if keywords.is_empty() {
            "분야 미지정".into()
        } else {
            masked_text(&keywords)
        };
        options.push((index.to_string(), description));
    }
    let request = DecisionRequest {
        scope: Scope { feature: Feature::Api },
        template_version: "handoff-v2".into(),
        input_text,
        question: Question::Choice {
            instructions: "호칭: 뒤는 담당 이름이다. 편지 수신자나 보는 대상은 제외하고 일을 맡긴 호칭이면 분야와 관계없이 그 담당을 고른다. 부른 이름이 목록에 없거나 여러 담당의 호칭이면 unlisted. 이름 없이 다른 담당이나 다른 사람에게 맡기라고만 해도 unlisted. 누구에게 맡기라는 말이 없으면 한 분야에 분명히 맞을 때만 그 담당을 고르고 나머지는 none.".into(),
            options,
        },
    };
    let mut status = None;
    let decision = gate.decide_with_status(&request, &mut status);
    let attempt = tokio::time::timeout(std::time::Duration::from_secs(3), decision).await;
    let invalid = || undecided(NoAnswerReason::InvalidResponse.as_str(), status);
    let (id, probabilities) = match attempt.map(|attempt| attempt.result) {
        Err(_) => return Err(undecided(NoAnswerReason::Timeout.as_str(), status)),
        Ok(DecisionResult::Off(reason)) => return Err(undecided(reason.as_str(), status)),
        Ok(DecisionResult::NoAnswer(reason)) => return Err(undecided(reason.as_str(), status)),
        Ok(DecisionResult::Answer {
            choice: DecisionValue::Choice(id),
            probabilities,
            ..
        }) => (id, probabilities),
        _ => return Err(invalid()),
    };
    match id.as_str() {
        "unlisted" => {
            record("unlisted", status);
            Err(ok(json!({"ok":false,"reason":"unlisted"})))
        }
        "none" => Ok(from.into()),
        _ if probabilities[&id] <= 0.6 => {
            record("below_threshold", status);
            Ok(from.into())
        }
        _ => id
            .parse::<usize>()
            .ok()
            .and_then(|index| candidates.get(index))
            .map(|(id, _, _)| (*id).to_owned())
            .ok_or_else(invalid),
    }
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

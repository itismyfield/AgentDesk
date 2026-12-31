use std::future::Future;

use axum::{Json, http::StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::db::imsg_reply::{
    AdmissionIdentity, AdmissionSettlement, CardAdmission, DeliveryAuditEntry, Obligation,
    begin_card_execution, read_obligation, reserve_admission_for_source, reserve_card_admission,
    settle_admission, settle_audited_admission, stage_audited_admission,
};
use crate::domain::human_input::{HumanInputDelivery, HumanInputError};

use super::audit_receipts;

pub type AdmissionResponse = (StatusCode, Json<Value>);

pub struct AdmissionInput<'a> {
    pub origin_id: &'a str,
    pub agent_id: &'a str,
    pub provider: &'a str,
    pub channel_id: u64,
    pub author_id: u64,
    pub source: &'a str,
    pub text: &'a str,
}

pub(super) fn legacy_request_hash(input: &AdmissionInput<'_>) -> String {
    let normalized = json!([
        input.text.trim(),
        input.source.trim(),
        input.channel_id.to_string(),
        input.author_id.to_string(),
    ]);
    format!("{:x}", Sha256::digest(normalized.to_string().as_bytes()))
}

pub(super) fn request_hash(input: &AdmissionInput<'_>) -> String {
    let normalized = json!([
        input.text.trim(),
        input.source.trim(),
        input.channel_id.to_string(),
        input.author_id.to_string(),
        input.provider,
    ]);
    format!("v2:{:x}", Sha256::digest(normalized.to_string().as_bytes()))
}

fn failure(status: StatusCode, error: &str) -> AdmissionResponse {
    (status, Json(json!({"ok": false, "error": error})))
}

async fn replay(
    pool: &PgPool,
    row: &Obligation,
    identity: &AdmissionIdentity<'_>,
    legacy_hash: &str,
) -> AdmissionResponse {
    let (stored_parent, stored_hash) = super::agy_input::split_hash(&row.request_hash);
    let (offered_parent, offered_hash) = super::agy_input::split_hash(identity.request_hash);
    let expected_hash = if stored_hash.starts_with("v2:") {
        offered_hash
    } else {
        legacy_hash
    };
    if row.source != "external"
        || row.agent_id != identity.agent_id
        || row.channel_id != identity.channel_id
        || row.person_id != identity.person_id
        || stored_hash != expected_hash
        || matches!((stored_parent, offered_parent), (Some(left), Some(right)) if left != right)
    {
        return failure(StatusCode::CONFLICT, "origin_conflict");
    }
    match row.admission.as_str() {
        "admitting" => {
            let path =
                audit_receipts::origin_path(pool, &row.origin_id, "external", &row.request_hash);
            let pending = row
                .admission_result
                .clone()
                .or_else(|| path.as_deref().and_then(audit_receipts::read));
            if let Some(pending) = pending.filter(|result| result.get("pending_audit").is_some())
                && let Some(response) = finish_audited(pool, identity.origin_id, &pending).await
            {
                if let Some(path) = path {
                    audit_receipts::remove(&path);
                }
                return response;
            }
            failure(StatusCode::ACCEPTED, "admission_pending")
        }
        "unknown" => failure(StatusCode::ACCEPTED, "admission_unknown"),
        "admitted" => {
            if let Some(path) =
                audit_receipts::origin_path(pool, &row.origin_id, "external", &row.request_hash)
            {
                audit_receipts::remove(&path);
            }
            stored_response(row.admission_result.as_ref())
        }
        "refused" => stored_response(row.admission_result.as_ref()),
        _ => failure(StatusCode::SERVICE_UNAVAILABLE, "admission_unavailable"),
    }
}

fn stored_response(stored: Option<&Value>) -> AdmissionResponse {
    let status = stored
        .and_then(|stored| stored["status"].as_u64())
        .and_then(|status| u16::try_from(status).ok())
        .and_then(|status| StatusCode::from_u16(status).ok());
    match (status, stored.and_then(|stored| stored.get("body"))) {
        (Some(status), Some(body)) => (status, Json(body.clone())),
        _ => failure(StatusCode::SERVICE_UNAVAILABLE, "admission_unavailable"),
    }
}

async fn finish_audited(
    pool: &PgPool,
    origin_id: &str,
    pending: &Value,
) -> Option<AdmissionResponse> {
    let response = pending.get("response");
    match settle_audited_admission(pool, origin_id, pending).await {
        Ok(true) => return Some(stored_response(response)),
        Ok(false) => {
            if let Ok(Some(row)) = read_obligation(pool, origin_id).await
                && row.admission == "admitted"
                && row.admission_result.as_ref() == response
            {
                return Some(stored_response(response));
            }
        }
        Err(error) => {
            tracing::warn!(%error, "turn delivery audit settlement failed");
        }
    }
    None
}

pub async fn replay_existing(
    pool: &PgPool,
    input: &AdmissionInput<'_>,
) -> Option<AdmissionResponse> {
    replay_with_hash(pool, input, &request_hash(input)).await
}

pub async fn replay_with_hash(
    pool: &PgPool,
    input: &AdmissionInput<'_>,
    hash: &str,
) -> Option<AdmissionResponse> {
    let Ok(person_id) = i64::try_from(input.author_id) else {
        return Some(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_author_id",
        ));
    };
    let row = match read_obligation(pool, input.origin_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return None,
        Err(_) => {
            return Some(failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "admission_unavailable",
            ));
        }
    };
    let channel_id = input.channel_id.to_string();
    let identity = AdmissionIdentity {
        origin_id: input.origin_id,
        agent_id: input.agent_id,
        channel_id: &channel_id,
        person_id,
        request_hash: hash,
    };
    Some(replay(pool, &row, &identity, &legacy_request_hash(input)).await)
}

pub async fn withdraw_question(
    pool: &PgPool,
    source: &str,
    channel: u64,
    asked_at: chrono::DateTime<chrono::Utc>,
    delivery: &Result<HumanInputDelivery, HumanInputError>,
) {
    use HumanInputDelivery::{Injected, Queued, Started};
    if matches!(source, "a2ui_card" | "handoff")
        || !matches!(
            delivery,
            Ok(Started { .. } | Queued { .. } | Injected { .. })
        )
    {
        return;
    }
    if let Err(error) = crate::db::chat_cards::advance_answer(pool, channel, asked_at).await {
        tracing::warn!(channel, %error, "answer withdrawal failed");
    }
}

pub type AuditedDelivery = (
    Result<HumanInputDelivery, HumanInputError>,
    Option<DeliveryAuditEntry>,
);

pub async fn deliver_once<D, DF, S>(
    pool: &PgPool,
    input: &AdmissionInput<'_>,
    claim: Option<(&str, &Value)>,
    deliver: D,
    serialize: S,
) -> AdmissionResponse
where
    D: FnOnce() -> DF,
    DF: Future<Output = AuditedDelivery>,
    S: FnOnce(Result<HumanInputDelivery, HumanInputError>) -> AdmissionResponse,
{
    let hash = request_hash(input);
    deliver_with_hash(pool, (input, &hash), claim, deliver, serialize).await
}

pub async fn deliver_with_hash<D, DF, S>(
    pool: &PgPool,
    (input, request_hash): (&AdmissionInput<'_>, &str),
    claim: Option<(&str, &Value)>,
    deliver: D,
    serialize: S,
) -> AdmissionResponse
where
    D: FnOnce() -> DF,
    DF: Future<Output = AuditedDelivery>,
    S: FnOnce(Result<HumanInputDelivery, HumanInputError>) -> AdmissionResponse,
{
    let Ok(person_id) = i64::try_from(input.author_id) else {
        return failure(StatusCode::UNPROCESSABLE_ENTITY, "invalid_author_id");
    };
    let channel_id = input.channel_id.to_string();
    let identity = AdmissionIdentity {
        origin_id: input.origin_id,
        agent_id: input.agent_id,
        channel_id: &channel_id,
        person_id,
        request_hash,
    };
    let card = input.source == "a2ui_card";
    let reserved = if card {
        reserve_card_admission(pool, &identity, claim).await
    } else {
        let reserved = reserve_admission_for_source(pool, &identity, "external").await;
        reserved.map(|new| match new {
            true => CardAdmission::Reserved,
            false => CardAdmission::Existing,
        })
    };
    match reserved {
        Ok(CardAdmission::Reserved) => {}
        Ok(CardAdmission::Unclaimed) => {
            let error = HumanInputError::RuntimeUnavailable("card unavailable".into());
            return serialize(Err(error));
        }
        Ok(CardAdmission::Existing) => {
            return match read_obligation(pool, input.origin_id).await {
                Ok(Some(row)) => replay(pool, &row, &identity, &legacy_request_hash(input)).await,
                _ => failure(StatusCode::SERVICE_UNAVAILABLE, "admission_unavailable"),
            };
        }
        Err(_) => return failure(StatusCode::SERVICE_UNAVAILABLE, "admission_unavailable"),
    }

    if card && !matches!(begin_card_execution(pool, input.origin_id).await, Ok(true)) {
        return failure(StatusCode::ACCEPTED, "admission_pending");
    }
    let asked_at = chrono::Utc::now();
    let (result, audit) = deliver().await;
    withdraw_question(pool, input.source, input.channel_id, asked_at, &result).await;
    let (admission, kind, confirmed, turn_id) = match &result {
        Ok(HumanInputDelivery::Started { turn_id }) => (
            "admitted",
            Some("started"),
            Some(true),
            Some(turn_id.clone()),
        ),
        Ok(HumanInputDelivery::Queued { turn_id, .. }) => (
            "admitted",
            Some("queued"),
            Some(true),
            Some(turn_id.clone()),
        ),
        Ok(HumanInputDelivery::Injected { turn_id }) => {
            ("admitted", Some("injected"), Some(true), turn_id.clone())
        }
        Ok(HumanInputDelivery::Unconfirmed { turn_id, .. }) => (
            "admitted",
            Some("unconfirmed"),
            Some(false),
            turn_id.clone(),
        ),
        Err(HumanInputError::AuthorNotAllowed) => ("refused", None, None, None),
        Err(_) => ("unknown", None, None, None),
    };
    let response = serialize(result);
    let stored = json!({"status": response.0.as_u16(), "body": response.1.0});
    let settlement = AdmissionSettlement {
        admission,
        kind,
        result: &stored,
        delivery_confirmed: confirmed,
        turn_id: turn_id.as_deref(),
    };
    if let Some(audit) = audit {
        let pending = json!({
            "pending_audit": audit,
            "response": settlement.result,
            "kind": settlement.kind,
            "turn_id": settlement.turn_id,
        });
        let path = audit_receipts::origin_path(pool, input.origin_id, "external", request_hash);
        audit_receipts::save(path.as_deref(), &pending);
        let mut staged = stage_audited_admission(pool, input.origin_id, &pending).await;
        if matches!(
            &staged,
            Err(sqlx::Error::Database(_) | sqlx::Error::PoolTimedOut)
        ) {
            staged = stage_audited_admission(pool, input.origin_id, &pending).await;
        }
        match staged {
            Ok(()) | Err(sqlx::Error::RowNotFound) => {
                if let Some(response) = finish_audited(pool, input.origin_id, &pending).await {
                    if let Some(path) = path {
                        audit_receipts::remove(&path);
                    }
                    return response;
                }
            }
            Err(error) => tracing::warn!(%error, "turn delivery audit staging failed"),
        }
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "admission_settlement_failed",
        );
    }
    if matches!(
        settle_admission(pool, input.origin_id, &settlement).await,
        Ok(true)
    ) {
        response
    } else {
        failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "admission_settlement_failed",
        )
    }
}

use super::stop::{FORWARD_FAILED, OFFLINE, UPGRADE};
use crate::domain::ids::{ChannelId, MessageId};
use crate::services::chat::Data;
use crate::services::chat::prompt::text_trim::command_reason;
use crate::services::chat::queue::waiting_inputs::WaitingInput;
use crate::services::chat::queue::{
    CancelAllReport, CancelledInput, mailbox_cancel_all_waiting,
    mailbox_cancel_queued_primary_message,
};
use crate::services::chat::session_notice::public_input;
use crate::services::cluster::intake_router_hook::{SessionOwnerResolution, resolve_session_owner};
use crate::services::session_forwarding::{
    ForwardCallerContext, ForwardResolution, enforce_receiver_fence, forward_json_response,
    is_forwarded_request, load_cancel_turn_session, resolve_forward_target, trusted_request,
};
use axum::Json;
use axum::http::{HeaderMap, Method, StatusCode};
use serde_json::{Value, json};

pub enum WaitingCall {
    List,
    Cancel(Option<MessageId>),
}

pub async fn ask_owner(
    context: &ForwardCallerContext,
    headers: &HeaderMap,
    channel: ChannelId,
    provider: &str,
    call: WaitingCall,
) -> Result<Option<(StatusCode, Value)>, String> {
    use SessionOwnerResolution::*;
    let (Some(pool), Some(local)) = (&context.pg_pool, context.cluster_instance_id.as_deref())
    else {
        return Ok(None);
    };
    let local = local.trim();
    let id = channel.to_string();
    let lease = context.config.cluster.lease_ttl_secs;
    let owner = match resolve_session_owner(pool, provider, &id, local, lease, false).await? {
        LiveLocal { .. } => return Ok(None),
        NoOwner => {
            let session = load_cancel_turn_session(pool, &id).await;
            let session = session.map_err(|error| error.to_string())?;
            let node = session
                .filter(|session| {
                    let named = session.provider_name.as_deref();
                    session.match_rank < 2
                        && named.is_some_and(|name| name.eq_ignore_ascii_case(provider))
                })
                .and_then(|session| session.execution_node)
                .map(|node| node.trim().to_owned());
            match node {
                Some(node) if !node.is_empty() && node != local => node,
                _ => return Ok(None),
            }
        }
        LiveForeign { instance_id, .. } | LiveForeignIncompatible { instance_id, .. } => {
            instance_id
        }
        StaleOwners { mut instance_ids } if instance_ids.len() == 1 => instance_ids.remove(0),
        StaleOwners { .. } | ConflictingLiveOwners { .. } => {
            let body =
                json!({"error": "channel owner is ambiguous", "code": "channel_owner_ambiguous"});
            return Ok(Some((StatusCode::SERVICE_UNAVAILABLE, body)));
        }
    };
    if is_forwarded_request(headers) {
        let refused = enforce_receiver_fence(headers, Some(&owner), Some(local));
        return Ok(refused.err().map(|(status, Json(body))| (status, body)));
    }
    let target = match resolve_forward_target(context, Some(&owner), pool).await {
        ForwardResolution::Local => return Ok(None),
        ForwardResolution::Forward(target) => target,
        ForwardResolution::Unavailable { status, body } => return Ok(Some((status, body))),
    };
    let path = format!("/api/channels/{id}/queued-inputs");
    let request = match call {
        WaitingCall::List => trusted_request(context, &target, Method::GET, &path)
            .map(|request| request.query(&[("provider", provider)])),
        WaitingCall::Cancel(message) => {
            let mut body = json!({"provider": provider});
            if let Some(message) = message {
                body["message_id"] = json!(message.to_string());
            }
            trusted_request(context, &target, Method::POST, &format!("{path}/cancel"))
                .map(|request| request.json(&body))
        }
    };
    let (status, Json(body)) = match request {
        Ok(request) => forward_json_response(request, "queued inputs", &target).await,
        Err(refused) => refused,
    };
    Ok(Some((status, body)))
}

const CANCELLED: &str = "대기 중인 글을 취소했어요.";
const NOT_WAITING: &str = "이미 처리했거나 현재 채널의 대기열에 없는 글이에요.";

pub async fn ask(
    data: &Data,
    (request, channel): (u64, ChannelId),
    call: WaitingCall,
) -> Result<Option<(StatusCode, Value)>, String> {
    let forward = ForwardCallerContext::from_live_globals(data.shared.pg_pool.clone());
    ask_owner(
        &forward,
        &HeaderMap::new(),
        channel,
        data.provider.as_str(),
        call,
    )
    .await
    .inspect_err(
        |error| tracing::warn!(request, %channel, %error, "waiting input owner lookup failed"),
    )
}

pub async fn cancel_waiting(
    data: &Data,
    at: (u64, ChannelId),
    target: Option<MessageId>,
) -> String {
    let (shared, provider, channel) = (&data.shared, &data.provider, at.1);
    let owner = ask(data, at, WaitingCall::Cancel(target)).await;
    if let Ok(Some((_, body))) = &owner {
        return match (body["outcome"].as_str(), body["error"].as_str(), target) {
            (None, ..) => unreachable_reply(body).to_owned(),
            (_, _, None) => clear_reply(&owner_report(body)),
            (_, Some(error), _) => unconfirmed_reply(error),
            (Some("cancelled"), ..) => CANCELLED.to_owned(),
            _ => NOT_WAITING.to_owned(),
        };
    }
    let Some(target) = target else {
        let report = mailbox_cancel_all_waiting(shared, provider, channel).await;
        let nothing = report.error.is_none()
            && report.queued.is_empty()
            && report.retained.is_empty()
            && !report.continuation_cancelled;
        return if owner.is_err() && nothing {
            FORWARD_FAILED.to_owned()
        } else {
            clear_reply(&report)
        };
    };
    let result = mailbox_cancel_queued_primary_message(shared, provider, channel, target).await;
    if let Some(refused) = result.refused {
        refused.into()
    } else if let Some(error) = result.persistence_error {
        unconfirmed_reply(&error)
    } else if result.removed.is_some() {
        CANCELLED.to_owned()
    } else if owner.is_err() {
        FORWARD_FAILED.to_owned()
    } else {
        NOT_WAITING.to_owned()
    }
}

pub fn unreachable_reply(body: &Value) -> &'static str {
    match body["code"].as_str() {
        Some("worker_node_stale" | "worker_node_missing") => OFFLINE,
        Some(
            "worker_api_base_url_missing"
            | "trusted_forward_origin_missing"
            | "session_forwarding_capability_missing",
        ) => UPGRADE,
        _ => FORWARD_FAILED,
    }
}

fn unconfirmed_reply(error: &str) -> String {
    format!(
        "취소 결과를 저장했는지 확인하지 못했어요. {}",
        command_reason(error)
    )
}

pub fn owner_inputs(list: &Value) -> Vec<WaitingInput> {
    let items = list.as_array().into_iter().flatten();
    items.filter_map(WaitingInput::from_wire).collect()
}

fn owner_report(body: &Value) -> CancelAllReport {
    let count = |key: &str| body[key].as_u64().unwrap_or_default() as usize;
    let (retained, queued): (Vec<_>, Vec<_>) = owner_inputs(&body["removed"])
        .into_iter()
        .partition(WaitingInput::retained);
    let input = |item: WaitingInput| CancelledInput {
        author: item.author_id,
        id: item.message_id,
        text: item.text,
    };
    CancelAllReport {
        queued: queued.into_iter().map(input).collect(),
        retained: retained.into_iter().map(input).collect(),
        uncertain: count("uncertain"),
        kept: count("kept"),
        error: body["error"].as_str().map(str::to_owned),
        ..Default::default()
    }
}

fn clear_reply(report: &CancelAllReport) -> String {
    if report.error.is_some() || report.count_unknown {
        let reason = report
            .error
            .as_deref()
            .unwrap_or("대기 중인 글 수를 확인하지 못했어요.");
        let reason = command_reason(reason);
        return format!(
            "대기열 비우기 저장을 확인하지 못했어요. 재시작 후 글이 복원될 수 있어요. {reason}"
        );
    }
    let queued = report.queued.len();
    let retained = report.retained.len();
    let total = queued + retained;
    let mut lines = vec![format!(
        "대기 중인 글 {queued}개와 보관 {retained}개, 총 {total}개를 비웠어요(전달 직전 포함)."
    )];
    lines.extend(report.queued.iter().chain(&report.retained).map(excerpt));
    let uncertain = report.uncertain;
    if uncertain > 0 {
        lines.push(format!(
            "보관 {uncertain}개는 전송 여부가 불확정이어서 기록과 늦은 전달 확인을 보존했어요."
        ));
    }
    let kept = report.kept;
    if kept > 0 {
        lines.push(format!(
            "유지 {kept}개 · 진행 중인 글은 계속 처리해요. 평소처럼 결과를 알릴 수 있어요."
        ));
    }
    lines.join("\n")
}

fn excerpt(item: &CancelledInput) -> String {
    let text: String = public_input(&item.text)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(100)
        .collect();
    format!("• {text}")
}

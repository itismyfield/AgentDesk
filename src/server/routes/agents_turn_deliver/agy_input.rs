use axum::http::StatusCode;

use crate::services::imsg_reply::admission;
use crate::services::imsg_reply::agy_input::{self, ADMITTED_DELIVERY, Admitted, WriterGate};
use crate::services::tui_o::store::agy_spool::ImessageSource;

use super::audit::DeliveryAudit;
use super::*;

pub(in crate::server::routes) fn start_redirect(
    target: &AgentTurnTarget,
    source: Option<&str>,
) -> Option<RouteResponse> {
    if source.map(str::trim) != Some("imessage")
        || agy_input::selected(
            &target.provider,
            target.channel_id,
            target.logical_channel(),
        )
        .is_none()
    {
        return None;
    }
    Some(failure(StatusCode::CONFLICT, "imessage_deliver_required"))
}

pub(super) struct ValidOrigin<'a>(&'a str, ImessageSource);

pub(super) fn validate_origin<'a>(
    source: &str,
    origin: Option<&'a str>,
) -> Result<ValidOrigin<'a>, RouteResponse> {
    if !matches!(source, "imessage" | "a2ui_card" | "handoff") {
        return Err(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported_input_origin",
        ));
    }
    let origin = origin
        .filter(|origin| !origin.trim().is_empty())
        .ok_or_else(|| bad_request("origin_id_required"))?;
    let source = if source == "a2ui_card" {
        ImessageSource::from_card(origin)
    } else {
        ImessageSource::from_guid(origin)
    }
    .ok_or_else(|| bad_request("invalid_origin"))?;
    Ok(ValidOrigin(origin, source))
}

pub(super) async fn deliver(
    audit: &DeliveryAudit<'_>,
    gate: WriterGate,
    request: HumanInputRequest,
    (agent, ValidOrigin(origin, source), notice): (&str, ValidOrigin<'_>, Option<&str>),
    obligations_enabled: bool,
    approval: Option<&mut super::card::Approval<'_>>,
) -> RouteResponse {
    let (pool, registry, target) = (audit.pool, audit.registry, audit.target);
    let destination = target.channel_id;
    let logical_channel = target.logical_channel();
    let thread = target.thread.as_ref();
    if let Err(error) = preflight_delivery(registry, thread, &request).await {
        return delivery_response(destination, Err(error));
    }
    let text = request.text.clone();
    let request_source = request.source.clone();
    let input = imsg_reply::AdmissionInput {
        origin_id: origin,
        agent_id: agent,
        provider: target.provider.as_str(),
        channel_id: destination,
        author_id: request.author_id,
        source: &request_source,
        text: &text,
    };
    let storage_source = if obligations_enabled {
        "imessage"
    } else {
        "external"
    };
    let hash = agy_input::request_hash(&input, logical_channel);
    if let Some(response) = admission::replay_with_hash(pool, &input, storage_source, &hash).await {
        return response;
    }
    let Some(selection) = gate.ready else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "agy_writer_unavailable");
    };
    if selection.logical_channel != logical_channel {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "agy_writer_target_changed");
    }
    let binding = imsg_reply::ReplyObligation::new(pool.clone(), origin);
    let author = request.author_id;
    let prepared = match registry
        .prepare_recorded_imessage_on(
            request,
            obligations_enabled.then(|| binding.clone()),
            thread,
            &selection,
        )
        .await
    {
        Ok(prepared) => prepared,
        Err(error) => {
            return admission::replay_with_hash(pool, &input, storage_source, &hash)
                .await
                .unwrap_or_else(|| delivery_response(destination, Err(error)));
        }
    };
    admission::deliver_with_hash(
        pool,
        (&input, storage_source, &hash),
        || super::card::claim(pool, approval),
        || async {
            let admitted = Admitted::new(selection, source, origin.to_owned(), author, binding);
            let result = ADMITTED_DELIVERY
                .scope(admitted, observed_execution(prepared))
                .await;
            audit
                .delivered(&format!("guid:{origin}"), notice, result)
                .await
        },
        |result| delivery_response(destination, result),
    )
    .await
}

use axum::http::StatusCode;

use crate::services::imsg_reply::admission;
use crate::services::imsg_reply::agy_input::{self, ADMITTED_DELIVERY, Admitted, WriterGate};

use super::audit::DeliveryAudit;
use super::*;

pub(super) async fn deliver(
    audit: &DeliveryAudit<'_>,
    gate: WriterGate,
    mut request: HumanInputRequest,
    (agent, origin, notice): (&str, &str, Option<&str>),
    approval: Option<super::card::Approval<'_>>,
    resend: Option<crate::services::chat::cards::receipt::ResendAttachments>,
) -> RouteResponse {
    let Some(source) = agy_input::input_source(&request.source, origin) else {
        return bad_request("invalid_origin");
    };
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
    let mut hash = agy_input::request_hash(&input, logical_channel);
    if let Some(response) = admission::replay_with_hash(pool, &input, &hash).await {
        return response;
    }
    let Some(selection) = gate.ready else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "agy_writer_unavailable");
    };
    if selection.logical_channel != logical_channel {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "agy_writer_target_changed");
    }
    if let Err(response) = origin_admission::prepare_resend(pool, &mut request, resend).await {
        return response;
    }
    if request.text != text {
        agy_input::bind_queued_text(&mut hash, &input, &request.text);
    }
    let binding = imsg_reply::AdmissionBinding::new(pool.clone(), origin);
    let author = request.author_id;
    let prepared = match registry
        .prepare_recorded_imessage_on(request, thread, &selection)
        .await
    {
        Ok(prepared) => prepared,
        Err(error) => {
            return admission::replay_with_hash(pool, &input, &hash)
                .await
                .unwrap_or_else(|| delivery_response(destination, Err(error)));
        }
    };
    admission::deliver_with_hash(
        pool,
        (&input, &hash),
        approval.and_then(|approved| approved.card),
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

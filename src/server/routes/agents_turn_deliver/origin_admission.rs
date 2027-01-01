use super::audit::DeliveryAudit;
use super::{HumanInputRequest, RouteResponse, delivery_response, observed_execution};
use crate::services::imsg_reply::{AdmissionInput, admission};

pub(super) async fn prepare_resend(
    pool: &sqlx::PgPool,
    request: &mut HumanInputRequest,
    resend: Option<crate::services::chat::cards::receipt::ResendAttachments>,
) -> Result<(), RouteResponse> {
    if let Some(files) = resend {
        request.text = files
            .prepare(pool, request.channel_id)
            .await
            .ok_or_else(|| {
                super::failure(
                    axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                    "attachment_unavailable",
                )
            })?;
    }
    Ok(())
}

pub(super) async fn deliver(
    audit: &DeliveryAudit<'_>,
    input: &AdmissionInput<'_>,
    mut request: HumanInputRequest,
    line: Option<&str>,
    approval: Option<super::card::Approval<'_>>,
    resend: Option<crate::services::chat::cards::receipt::ResendAttachments>,
) -> RouteResponse {
    let (pool, registry, thread) = (audit.pool, audit.registry, audit.target.thread.as_ref());
    let channel = request.channel_id;
    let identity = format!("guid:{}", input.origin_id);
    let not_echoed = |reason: &str| {
        super::super::imessage_input_notice::not_echoed(line, channel.get(), &identity, reason)
    };
    if let Err(error) = super::preflight_delivery(registry, thread, &request).await {
        not_echoed("preflight_error");
        return delivery_response(channel.get(), Err(error));
    }
    if let Some(response) = admission::replay_existing(pool, input).await {
        not_echoed("replay");
        return response;
    }
    if let Err(response) = prepare_resend(pool, &mut request, resend).await {
        return response;
    }
    let prepared = match registry
        .prepare_external_human_input_on(request, thread)
        .await
    {
        Ok(prepared) => prepared,
        Err(error) => {
            not_echoed("race_replay_or_refusal");
            return admission::replay_existing(pool, input)
                .await
                .unwrap_or_else(|| delivery_response(channel.get(), Err(error)));
        }
    };
    let mut executed = false;
    let response = admission::deliver_once(
        pool,
        input,
        approval.and_then(|approved| approved.card),
        || {
            executed = true;
            async {
                audit
                    .delivered(&identity, line, observed_execution(prepared).await)
                    .await
            }
        },
        |result| delivery_response(channel.get(), result),
    )
    .await;
    if !executed {
        not_echoed(response.0.as_str());
    }
    response
}

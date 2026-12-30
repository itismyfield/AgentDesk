use super::audit::DeliveryAudit;
use super::{
    HumanInputRequest, RouteResponse, delivery_response, observed_delivery, observed_execution,
    preflight_human_input,
};
use crate::services::imsg_reply::{AdmissionInput, ReplyObligation, admission};
use crate::services::session_host::thread_host::reattach_route_for;

pub(super) async fn prepare_resend(
    pool: &sqlx::PgPool,
    request: &mut HumanInputRequest,
    resend: Option<crate::services::chat::button_cards::ResendAttachments>,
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
    reply: Option<ReplyObligation>,
    approval: Option<&mut super::card::Approval<'_>>,
    resend: Option<crate::services::chat::button_cards::ResendAttachments>,
) -> RouteResponse {
    let (pool, registry, thread) = (audit.pool, audit.registry, audit.target.thread.as_ref());
    let channel = request.channel_id;
    let identity = format!("guid:{}", input.origin_id);
    let not_echoed = |reason: &str| {
        super::super::imessage_input_notice::not_echoed(line, channel.get(), &identity, reason)
    };
    let mut executed = false;
    let ran = &mut executed;
    let response = if reply.is_some()
        && thread.is_none()
        && (reattach_route_for(channel.get(), request.provider.as_str()).is_none()
            || !crate::services::chat::owner_takes_start(&request.provider, channel.get()))
    {
        let provider = request.provider.clone();
        crate::services::imsg_reply::deliver_once(
            pool,
            input,
            || preflight_human_input(registry, channel, &provider, input.author_id),
            || async {
                *ran = true;
                audit
                    .delivered(
                        &identity,
                        line,
                        observed_delivery(registry, request, reply).await,
                    )
                    .await
            },
            |result| delivery_response(channel.get(), result),
        )
        .await
    } else {
        let admission_source = if reply.is_some() {
            "imessage"
        } else {
            "external"
        };
        if let Err(error) = super::preflight_delivery(registry, thread, &request).await {
            not_echoed("preflight_error");
            return delivery_response(channel.get(), Err(error));
        }
        if let Some(response) = admission::replay_existing(pool, input, admission_source).await {
            not_echoed("replay");
            return response;
        }
        if let Err(response) = prepare_resend(pool, &mut request, resend).await {
            return response;
        }
        #[cfg(all(test, unix))]
        if reply.is_none() {
            super::super::imessage_input_notice_tests::before_legacy_prepare().await;
        }
        let prepared = match registry
            .prepare_external_human_input_on(request, reply, thread)
            .await
        {
            Ok(prepared) => prepared,
            Err(error) => {
                not_echoed("race_replay_or_refusal");
                return admission::replay_existing(pool, input, admission_source)
                    .await
                    .unwrap_or_else(|| delivery_response(channel.get(), Err(error)));
            }
        };
        admission::deliver_once(
            pool,
            input,
            admission_source,
            || super::card::claim(pool, approval),
            || async {
                *ran = true;
                audit
                    .delivered(&identity, line, observed_execution(prepared).await)
                    .await
            },
            |result| delivery_response(channel.get(), result),
        )
        .await
    };
    if !executed {
        not_echoed(response.0.as_str());
    }
    response
}

//! Input for a session host prepares before admission; other channels retain lazy delivery.
use super::audit::DeliveryAudit;
use super::{
    HumanInputRequest, RouteResponse, delivery_response, observed_delivery, observed_execution,
    preflight_human_input,
};
use crate::services::imsg_reply::{AdmissionInput, ReplyObligation, admission};
use crate::services::session_host::thread_host::reattach_route;

pub(super) async fn deliver(
    audit: &DeliveryAudit<'_>,
    input: &AdmissionInput<'_>,
    request: HumanInputRequest,
    line: Option<&str>,
    reply: Option<ReplyObligation>,
) -> RouteResponse {
    let (pool, registry, thread) = (audit.pool, audit.registry, audit.target.thread.as_ref());
    let channel = request.channel_id;
    let reply = match reply {
        Some(reply)
            if thread.is_none()
                && (reattach_route(channel.get()).is_none()
                    || !crate::services::discord::owner_takes_start(
                        &request.provider,
                        channel.get(),
                    )) =>
        {
            return existing_delivery(audit, input, request, line, reply).await;
        }
        reply => reply,
    };
    let admission_source = if reply.is_some() {
        "imessage"
    } else {
        "external"
    };
    let identity = format!("guid:{}", input.origin_id);
    if let Err(error) = super::preflight_delivery(registry, thread, &request).await {
        super::super::imessage_input_notice::not_echoed(
            line,
            channel.get(),
            &identity,
            "preflight_error",
        );
        return delivery_response(channel.get(), Err(error));
    }
    if let Some(response) = admission::replay_existing(pool, input, admission_source).await {
        super::super::imessage_input_notice::not_echoed(line, channel.get(), &identity, "replay");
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
            // A concurrent winner still owns its response if readiness changed during preparation.
            super::super::imessage_input_notice::not_echoed(
                line,
                channel.get(),
                &identity,
                "race_replay_or_refusal",
            );
            return admission::replay_existing(pool, input, admission_source)
                .await
                .unwrap_or_else(|| delivery_response(channel.get(), Err(error)));
        }
    };
    let mut executed = false;
    let ran = &mut executed;
    let response = admission::deliver_once(
        pool,
        input,
        admission_source,
        || async { Ok(()) },
        || async {
            *ran = true;
            audit
                .delivered(&identity, line, observed_execution(prepared).await)
                .await
        },
        |result| delivery_response(channel.get(), result),
    )
    .await;
    if !executed {
        super::super::imessage_input_notice::not_echoed(
            line,
            channel.get(),
            &identity,
            response.0.as_str(),
        );
    }
    response
}

async fn existing_delivery(
    audit: &DeliveryAudit<'_>,
    input: &AdmissionInput<'_>,
    request: HumanInputRequest,
    line: Option<&str>,
    reply: ReplyObligation,
) -> RouteResponse {
    let (pool, registry) = (audit.pool, audit.registry);
    let channel = request.channel_id;
    let provider = request.provider.clone();
    let identity = format!("guid:{}", input.origin_id);
    let mut executed = false;
    let ran = &mut executed;
    let response = crate::services::imsg_reply::deliver_once(
        pool,
        input,
        || preflight_human_input(registry, channel, &provider, input.author_id),
        || async {
            *ran = true;
            audit
                .delivered(
                    &identity,
                    line,
                    observed_delivery(registry, request, Some(reply)).await,
                )
                .await
        },
        |result| delivery_response(channel.get(), result),
    )
    .await;
    if !executed {
        super::super::imessage_input_notice::not_echoed(
            line,
            channel.get(),
            &identity,
            response.0.as_str(),
        );
    }
    response
}

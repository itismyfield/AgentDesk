//! Effect-free human delivery preparation with execution deferred until admission.

use super::{
    DeliveryPorts, HealthRegistry, HumanInputRequest, InjectMode, LivePorts, authorize_on_shared,
    deliver_with_ports, inject, resolve_direct_channel_shared,
};
use crate::domain::human_input::{HumanInputDelivery, HumanInputError};

use super::super::ThreadTurnRuntime;

impl HealthRegistry {
    /// Captures delivery state before admission; only awaiting the returned future can deliver.
    pub(crate) async fn prepare_external_human_input_on(
        &self,
        request: HumanInputRequest,
        reply: Option<crate::services::imsg_reply::ReplyObligation>,
        thread: Option<&ThreadTurnRuntime>,
    ) -> Result<
        impl std::future::Future<Output = Result<HumanInputDelivery, HumanInputError>> + Send + 'static,
        HumanInputError,
    > {
        let ports = self.live_ports(request, reply, thread, false).await?;
        Ok(Self::deliver_prepared(ports))
    }

    /// The live ports of the runtime that owns the request's channel now, after its preflight.
    pub(super) async fn live_ports(
        &self,
        mut request: HumanInputRequest,
        reply: Option<crate::services::imsg_reply::ReplyObligation>,
        thread: Option<&ThreadTurnRuntime>,
        start_if_cold: bool,
    ) -> Result<LivePorts, HumanInputError> {
        let shared = match thread {
            Some(thread) => thread.shared.clone(),
            None => resolve_direct_channel_shared(self, request.channel_id, &request.provider)
                .await
                .map_err(HumanInputError::RuntimeUnavailable)?,
        };
        authorize_on_shared(&shared, request.author_id).await?;
        let prepared_herdr = match thread {
            Some(thread) => {
                request.metadata = Some(thread.scope_metadata(request.metadata.take()));
                match thread
                    .live_host()
                    .await
                    .map_err(|detail| HumanInputError::RuntimeUnavailable(detail.into()))?
                {
                    Some(host) => host == crate::services::session_host::HostKind::Herdr,
                    None if start_if_cold => {
                        request.channel_name_hint = Some(thread.cold_start_name().await?);
                        false
                    }
                    None => return Err(HumanInputError::RuntimeUnavailable("thread_cold".into())),
                }
            }
            None => super::preflight::host(&shared, &request.provider, request.channel_id).await?,
        };
        let runtime = match shared.http.cached_serenity_ctx.get().cloned() {
            None => Err("provider runtime is not ready".to_string()),
            Some(ctx) => shared
                .http
                .cached_bot_token
                .get()
                .cloned()
                .or_else(|| {
                    crate::services::discord::resolve_discord_token_by_hash(&shared.token_hash)
                })
                .map(|token| (ctx, token))
                .ok_or_else(|| "provider token unavailable".to_string()),
        };
        let ports = LivePorts {
            shared,
            runtime,
            request,
            inject_observed: Default::default(),
            reply,
            prepared_herdr,
        };
        if let Err(error) = &ports.runtime {
            let can_inject = crate::services::imsg_reply::agy_input::selected(
                &ports.request.provider,
                ports.request.channel_id.get(),
            )
            .is_none()
                && ports.inject_mode() != InjectMode::Off
                && inject::external_ready(&ports.shared, &ports.request).await;
            if !can_inject && ports.external_hold().await.is_none() {
                return Err(HumanInputError::RuntimeUnavailable(error.clone()));
            }
        }
        Ok(ports)
    }

    fn deliver_prepared(
        ports: LivePorts,
    ) -> impl std::future::Future<Output = Result<HumanInputDelivery, HumanInputError>> + Send + 'static
    {
        async move {
            let channel_id = ports.request.channel_id.get();
            let provider = ports.request.provider.clone();
            let source = ports.request.source.clone();
            let origin_id = ports
                .request
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.pointer("/human_input/origin_id"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let result = deliver_with_ports(&ports).await;
            let inject = ports
                .inject_observed
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (outcome, turn_id, reason) = match &result {
                Ok(HumanInputDelivery::Started { turn_id }) => {
                    ("started", Some(turn_id.clone()), None)
                }
                Ok(HumanInputDelivery::Queued {
                    turn_id, reason, ..
                }) => ("queued", Some(turn_id.clone()), Some(reason.clone())),
                Ok(HumanInputDelivery::Injected { turn_id }) => ("injected", turn_id.clone(), None),
                Ok(HumanInputDelivery::Unconfirmed { turn_id, detail }) => {
                    ("unconfirmed", turn_id.clone(), Some(detail.clone()))
                }
                Err(error) => ("refused", None, Some(error.kind().to_string())),
            };
            tracing::info!(
                channel_id,
                provider = provider.as_str(),
                source = source.as_str(),
                origin_id = origin_id.as_deref(),
                turn_id = turn_id.as_deref(),
                outcome,
                reason = reason.as_deref(),
                inject_veto = inject.veto,
                inject_attempted = inject.attempted,
                "human_input_delivery"
            );
            result
        }
    }
}

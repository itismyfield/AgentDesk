//! Effect-free human delivery preparation with execution deferred until admission.

use super::{
    DeliveryPorts, HealthRegistry, HumanInputRequest, InjectMode, LivePorts, agy_input,
    authorize_on_shared, deliver_with_ports, inject, resolve_direct_channel_shared,
};
use crate::domain::human_input::{HumanInputDelivery, HumanInputError};

use super::super::ThreadTurnRuntime;
use super::super::thread_turn::ThreadHost;

impl HealthRegistry {
    pub(in crate::services::discord::health) fn live_delivery_runtime(
        shared: &super::SharedData,
    ) -> Result<(super::serenity::Context, String), &'static str> {
        let ctx = shared
            .http
            .cached_serenity_ctx
            .get()
            .ok_or("provider runtime is not ready")?;
        let token = shared
            .http
            .cached_bot_token
            .get()
            .cloned()
            .or_else(|| crate::services::discord::resolve_discord_token_by_hash(&shared.token_hash))
            .ok_or("provider token unavailable")?;
        Ok((ctx.clone(), token))
    }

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
        let ports = self.live_ports(request, reply, thread, None).await?;
        Ok(Self::deliver_prepared(ports))
    }

    pub(crate) async fn prepare_recorded_imessage_on(
        &self,
        request: HumanInputRequest,
        reply: Option<crate::services::imsg_reply::ReplyObligation>,
        thread: Option<&ThreadTurnRuntime>,
        writer: &crate::services::imsg_reply::agy_input::WriterSelection,
    ) -> Result<
        impl std::future::Future<Output = Result<HumanInputDelivery, HumanInputError>> + Send + 'static,
        HumanInputError,
    > {
        let ports = self
            .live_ports(request, reply, thread, Some(writer))
            .await?;
        Ok(Self::deliver_prepared(ports))
    }

    /// The live ports of the runtime that owns the request's channel now, after its preflight.
    pub(super) async fn live_ports(
        &self,
        mut request: HumanInputRequest,
        reply: Option<crate::services::imsg_reply::ReplyObligation>,
        thread: Option<&ThreadTurnRuntime>,
        writer: Option<&crate::services::imsg_reply::agy_input::WriterSelection>,
    ) -> Result<LivePorts, HumanInputError> {
        let shared = match thread {
            Some(thread) => thread.shared.clone(),
            None => resolve_direct_channel_shared(self, request.channel_id, &request.provider)
                .await
                .map_err(HumanInputError::RuntimeUnavailable)?,
        };
        authorize_on_shared(&shared, request.author_id).await?;
        let channel = request.channel_id.get();
        let logical_channel = thread.map_or(channel, ThreadTurnRuntime::parent_id);
        let verified_recorded = if let Some(writer) = writer {
            let actual = agy_input::ready(&request.provider, channel, logical_channel);
            if request.source != "imessage"
                || actual.as_ref() != Some(writer)
                || thread.is_some_and(|thread| {
                    !thread.parent_consistent() || thread.parent_id() != writer.logical_channel
                })
            {
                return Err(HumanInputError::RuntimeUnavailable(
                    "agy writer changed".into(),
                ));
            }
            true
        } else {
            false
        };
        #[cfg(unix)]
        let recorded_busy = request.provider == super::ProviderKind::Antigravity
            && super::agy_turn_recorded(request.channel_id.get());
        #[cfg(not(unix))]
        let recorded_busy = false;
        let prepared_herdr = if verified_recorded || recorded_busy {
            use std::sync::atomic::Ordering;
            let unavailable = |reason: &str| HumanInputError::RuntimeUnavailable(reason.to_owned());
            if !shared.restart.reconcile_done.load(Ordering::Acquire)
                || super::super::agy_gateway_restarting(&shared)
            {
                return Err(unavailable("agy gateway not ready"));
            }
            if let Some(thread) = thread {
                let pool = shared
                    .pg_pool
                    .as_ref()
                    .ok_or_else(|| unavailable("agy owner unavailable"))?;
                thread.check_owner(pool).await.map_err(unavailable)?;
            }
            false
        } else {
            match thread {
                Some(thread) => {
                    let unavailable =
                        |detail: &str| HumanInputError::RuntimeUnavailable(detail.to_owned());
                    let starts_cold = request.source == crate::db::decisions::SOURCE;
                    match thread.host().await.map_err(unavailable)? {
                        ThreadHost::Live(kind) => {
                            kind == crate::services::session_host::HostKind::Herdr
                        }
                        ThreadHost::Cold { channel_name } if starts_cold => {
                            request.channel_name_hint = Some(channel_name);
                            false
                        }
                        ThreadHost::Cold { .. } => return Err(unavailable("thread_cold")),
                    }
                }
                None => {
                    super::preflight::host(&shared, &request.provider, request.channel_id).await?
                }
            }
        };

        if let Some(thread) = thread {
            request.metadata = Some(thread.scope_metadata(request.metadata.take()));
        }
        let runtime = Self::live_delivery_runtime(&shared).map_err(str::to_owned);
        let ports = LivePorts {
            shared,
            runtime,
            request,
            inject_observed: Default::default(),
            reply,
            prepared_herdr,
        };
        if let Err(error) = &ports.runtime {
            let can_inject = agy_input::selected(&ports.request.provider, channel, logical_channel)
                .is_none()
                && ports.inject_mode() != InjectMode::Off
                && inject::external_ready(&ports.shared, &ports.request).await;
            if !can_inject && ports.external_hold().await.is_none() {
                return Err(HumanInputError::RuntimeUnavailable(error.clone()));
            }
        }
        Ok(ports)
    }

    #[cfg(unix)]
    pub(in crate::services::discord) async fn offer_recorded_human_steering(
        shared: &super::SharedData,
        request: &HumanInputRequest,
    ) -> Option<HumanInputDelivery> {
        use crate::services::agy_acp::recorded_steering::{SteeringOffer, active};
        use crate::services::discord::queue_io::input_owner::origin::InputOrigin;
        use std::sync::atomic::Ordering;

        if request.provider != super::ProviderKind::Antigravity
            || request.text.trim().is_empty()
            || crate::services::discord::catch_up::handled_command::is_text_command(&request.text)
            || !shared.restart.reconcile_done.load(Ordering::Acquire)
            || shared.restart.restart_pending.load(Ordering::Acquire)
            || shared.restart.shutting_down.load(Ordering::Acquire)
        {
            return None;
        }
        let channel = request.channel_id.get();
        let seat = active(channel)?;
        let pool = shared.pg_pool.as_ref()?;
        let (message, _) = InputOrigin::imessage_identity(
            channel,
            Some(&request.source),
            request.metadata.as_ref(),
        )?;
        let original = agy_input::ADMITTED_DELIVERY
            .try_with(|input| input.for_message(message))
            .ok()?;
        if original.selection.destination != channel
            || original.author != request.author_id
            || request
                .metadata
                .as_ref()?
                .pointer("/human_input/origin_id")?
                .as_str()?
                != original.guid.as_str()
        {
            return None;
        }
        let turn_id = Some(crate::db::turns::discord_turn_id(channel, message));
        match seat
            .offer(pool, &shared.token_hash, message, request.text.clone())
            .await
        {
            SteeringOffer::Joined => Some(HumanInputDelivery::Injected { turn_id }),
            SteeringOffer::Held => Some(HumanInputDelivery::Unconfirmed {
                turn_id,
                detail: "agy_steering_custody_unconfirmed".into(),
            }),
            SteeringOffer::Queue => None,
        }
    }

    fn deliver_prepared(
        ports: LivePorts,
    ) -> impl std::future::Future<Output = Result<HumanInputDelivery, HumanInputError>> + Send + 'static
    {
        Box::pin(async move {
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
            #[cfg(unix)]
            let steered = if ports.reply.is_none() {
                Self::offer_recorded_human_steering(&ports.shared, &ports.request).await
            } else {
                None
            };
            #[cfg(not(unix))]
            let steered = None;
            let result = match steered {
                Some(delivery) => Ok(delivery),
                None => deliver_with_ports(&ports).await,
            };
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
        })
    }
}

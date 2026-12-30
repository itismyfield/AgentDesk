use super::{
    DeliveryLog, DeliveryPorts, HealthRegistry, HumanInputRequest, LivePorts, agy_input,
    authorize_on_shared, deliver_with_ports, resolve_direct_channel_shared,
};
use crate::domain::human_input::{HumanInputDelivery, HumanInputError};

use super::super::ThreadTurnRuntime;
use super::super::thread_turn::ThreadHost;

impl HealthRegistry {
    pub(in crate::services::chat::status) fn live_delivery_runtime(
        shared: &super::SharedData,
        channel: super::ChannelId,
    ) -> Result<(super::TurnIo, String), &'static str> {
        if !shared.live_input_ready(channel) {
            return Err("provider runtime is not ready");
        }
        Self::delivery_io(shared)
    }

    pub(in crate::services::chat::status) fn delivery_io(
        shared: &super::SharedData,
    ) -> Result<(super::TurnIo, String), &'static str> {
        let ctx = shared.turn_io().ok_or("provider runtime is not ready")?;
        let token = shared
            .http
            .cached_bot_token
            .get()
            .cloned()
            .or_else(|| crate::services::chat::resolve_discord_token_by_hash(&shared.token_hash))
            .ok_or("provider token unavailable")?;
        Ok((ctx, token))
    }

    pub async fn admit_imessage(
        &self,
        request: HumanInputRequest,
        thread: Option<&ThreadTurnRuntime>,
        writer: Option<&agy_input::WriterSelection>,
        claim: impl std::future::Future<Output = Result<(), String>>,
    ) -> Result<bool, String> {
        use crate::services::chat::input::start::provider_dispatch::owner_input;
        use crate::services::chat::queue::input_owner::{ingress, origin::InputOrigin, start};
        let ports = self
            .live_ports(request, None, thread, writer)
            .await
            .map_err(|e| format!("{e:?}"))?;
        let req = ports.request;
        let shared = ports.shared;
        let channel = req.channel_id;
        let mailbox = shared.mailbox(channel);
        let pool = shared.pg_pool.as_ref().ok_or("storage unavailable")?;
        if !ingress::adopt(&shared, &req.provider, channel).await? {
            return Err("owner unavailable".into());
        }
        let mut context = start::HeadlessProvenance {
            owner: (req.author_id, &format!("imessage:{}", req.author_id)),
            source: Some("imessage"),
            metadata: req.metadata,
            channel_hint: req.channel_name_hint.as_deref(),
            dm: None,
        }
        .json("");
        let (original, ticket) =
            start::original(&mailbox, ("", channel.get(), &req.text), &mut context).await?;
        let turn = context["turn_id"].clone();
        let data = &mut context["metadata"]["imessage_channel"];
        #[cfg(unix)]
        if !mailbox.has_active_turn().await.unwrap_or(true) {
            let mut active = None;
            data["busy"] = owner_input::busy_source::survived_restart(
                Some(&shared),
                &req.provider,
                channel.get(),
                &mut active,
            )
            .await
            .is_some()
            .into();
        }
        data["turn"] = turn;
        data["message"] = original.message_id.to_string().into();
        let drive = owner_input::drive(&shared, channel);
        let origin = (
            ingress::execution(&req.provider, channel.get()),
            InputOrigin::Imessage,
        );
        use crate::services::chat::queue::input_owner::admission::{self, AdmissionState};
        let item = (&original, ticket.clone());
        match start::admit_synthetic(drive.clone(), origin, item, context, claim).await {
            Some(ingress::Intake::Accepted) => {}
            Some(ingress::Intake::Rejected(_))
                if admission::status(&mailbox, &ticket).await? == AdmissionState::Absent =>
            {
                return Ok(false);
            }
            _ => return Err("ticket pending".into()),
        }
        let stored = mailbox
            .v2_admission_context(original, ticket.as_str().to_owned())
            .await?
            .ok_or("unconfirmed ticket")?;
        crate::db::imsg_reply::channel::confirm(pool, &stored["metadata"]["imessage_channel"])
            .await
            .map_err(|e| e.to_string())?;
        crate::services::chat::queue::input_owner::drive::wake(drive);
        Ok(true)
    }

    pub async fn prepare_external_human_input_on(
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

    pub async fn prepare_recorded_imessage_on(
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
            if !matches!(
                request.source.as_str(),
                "imessage" | "a2ui_card" | "handoff"
            ) || actual.as_ref() != Some(writer)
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
        let prepared_hosted = if verified_recorded
            || super::agy_turn_recorded(&request.provider, channel)
        {
            let unavailable = |reason: &str| HumanInputError::RuntimeUnavailable(reason.to_owned());
            if !shared.live_input_ready(request.channel_id) {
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
                    let starts_cold = request.source == crate::db::decisions::SOURCE
                        || request.source == "a2ui_card"
                        || request
                            .metadata
                            .as_ref()
                            .is_some_and(|m| m["imessage_channel"].is_object());
                    if starts_cold {
                        let claimed = thread.claim_input().await;
                        claimed.map_err(HumanInputError::RuntimeUnavailable)?;
                    }
                    let (live, name) = match thread.host().await.map_err(unavailable)? {
                        ThreadHost::Live { channel_name } => (true, channel_name),
                        ThreadHost::Cold { channel_name } if starts_cold => (false, channel_name),
                        ThreadHost::Cold { .. } => return Err(unavailable("thread_cold")),
                    };
                    request.channel_name_hint = Some(name);
                    live
                }
                None => {
                    super::preflight::host(&shared, &request.provider, request.channel_id).await?
                }
            }
        };

        if let Some(thread) = thread {
            request.metadata = Some(thread.scope_metadata(request.metadata.take()));
        }
        let ports = LivePorts::new(shared, request, reply, prepared_hosted)?;
        if let Err(error) = &ports.runtime
            && ports.external_hold().await.is_none()
        {
            return Err(HumanInputError::RuntimeUnavailable(error.clone()));
        }
        Ok(ports)
    }

    #[cfg(unix)]
    pub async fn offer_recorded_human_steering(
        shared: &std::sync::Arc<super::SharedData>,
        request: &HumanInputRequest,
    ) -> Option<HumanInputDelivery> {
        use crate::services::agy_acp::recorded_steering::{SteeringOffer, active};
        use crate::services::chat::input::{input_payload::steering_frame, offer_seat};
        use crate::services::chat::queue::input_owner::origin::InputOrigin;

        if request.provider != super::ProviderKind::Antigravity
            || request.text.trim().is_empty()
            || crate::services::chat::actions::is_text_command(&request.text)
            || !shared.live_input_ready(request.channel_id)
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
        let name = format!("{}:{}", request.source, request.author_id);
        let input = steering_frame(&request.source, request.author_id, &name, &request.text);
        match offer_seat(shared, (channel, &seat), pool, message, input).await {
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
            let log = DeliveryLog::new(&ports.request);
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
            log.record(&result);
            result
        })
    }
}

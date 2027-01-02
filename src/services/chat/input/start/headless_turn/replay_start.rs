use super::*;
use crate::db::replay_disposition::write::CanonicalInput;
use crate::services::agy_acp::recorded_steering::SteeringOffer;
use crate::services::chat::input::dispatch::replay_admission::{
    self as admission, ReplayPreflight, StartStop,
};
use crate::services::chat::watch::activity::external_turn_hold;
use crate::services::turn_host::{ExecutionMode, HostedRefusal};

pub(super) struct Request<'a> {
    pub shared: &'a Arc<SharedData>,
    pub provider: &'a ProviderKind,
    pub channel: ChannelId,
    pub text: &'a str,
    pub owner: UserId,
    pub owner_name: &'a str,
    pub source: Option<&'a str>,
    pub metadata: Option<&'a serde_json::Value>,
    pub reservation: HeadlessTurnReservation,
}

impl Request<'_> {
    pub(super) async fn steer(&self) -> Option<SteeringOffer> {
        use crate::services::chat::input::busy_send::acp_steer;
        if !acp_steer::steerable(&self.shared.provider, self.channel.get()) {
            return None;
        }
        if !can_steer(self.metadata) {
            return Some(SteeringOffer::Queue);
        }
        acp_steer::offer_body(
            self.shared,
            self.channel.get(),
            self.reservation.user_msg_id().get(),
            self.text,
            async {
                Some(input_payload::headless_steering(
                    self.reservation.user_msg_id(),
                    self.owner,
                    self.owner_name,
                    self.text,
                    self.source,
                    self.metadata,
                ))
            },
        )
        .await
    }

    pub(super) async fn offer_busy(
        &self,
    ) -> Result<Option<HeadlessTurnStartOutcome>, HeadlessTurnStartError> {
        if external_turn_hold(self.shared, self.provider, self.channel)
            .await
            .is_some()
        {
            return self.enqueue().await.map(Some);
        }
        Ok(None)
    }

    pub(super) async fn enqueue(&self) -> Result<HeadlessTurnStartOutcome, HeadlessTurnStartError> {
        use crate::services::chat::mailbox_ops::mailbox_enqueue_intervention;
        if has_delivery_options(self.metadata) {
            return Err(HeadlessTurnStartError::Internal(
                "queued input cannot preserve delivery options".into(),
            ));
        }
        let entry = input_payload::headless_input(
            self.reservation.user_msg_id(),
            self.owner,
            self.text,
            self.source,
            self.metadata,
        );
        let outcome =
            mailbox_enqueue_intervention(self.shared, self.provider, self.channel, entry).await;
        if !outcome.enqueued || outcome.persistence_error.is_some() {
            let detail = outcome
                .persistence_error
                .unwrap_or_else(|| format!("{:?}", outcome.refusal_reason));
            return Err(HeadlessTurnStartError::Internal(format!(
                "queue_refused: {detail}"
            )));
        }
        Ok(HeadlessTurnStartOutcome::queued(
            self.reservation.turn_id(self.channel),
        ))
    }

    pub(super) async fn refusal(
        &self,
        channel_name: Option<&str>,
        cold_parent_name: Option<&str>,
        mode: ExecutionMode,
    ) -> Option<HostedRefusal> {
        crate::services::turn_host::intake_refusal_before_turn_in_mode(
            self.shared.pg_pool.as_ref(),
            self.provider,
            self.channel.get(),
            || {
                planned_session_key(
                    self.shared,
                    self.channel,
                    self.provider,
                    channel_name,
                    self.metadata,
                    cold_parent_name,
                )
            },
            mode,
        )
        .await
    }

    pub(super) fn host_refusal(
        &self,
        refusal: Option<HostedRefusal>,
        bypass_unsupported: bool,
        logical: ChannelId,
    ) -> Option<HostedRefusal> {
        if !bypass_unsupported
            && match &refusal {
                None | Some(HostedRefusal::ProviderUnsupported { .. }) => true,
                Some(HostedRefusal::HostedRowUnreadable { .. }) => false,
                Some(HostedRefusal::HostedUnconfigured { state: Some(_) }) => false,
                _ => !self.reservation.http_input,
            }
            && super::super::agy_recorded::expects_recorded_writer(
                self.provider,
                self.channel,
                logical,
            )
        {
            return Some(HostedRefusal::OWriterNotReady);
        }
        refusal.filter(|reason| {
            !bypass_unsupported || !matches!(reason, HostedRefusal::ProviderUnsupported { .. })
        })
    }

    pub(super) fn recorded_candidate(
        &self,
    ) -> Result<Option<super::super::agy_recorded::Candidate>, HeadlessTurnStartError> {
        #[cfg(any(test, feature = "test-support"))]
        if crate::services::imsg_reply::agy_input::SELECTED_WRITER
            .try_with(|_| ())
            .is_ok()
        {
            return Ok(None);
        }
        let candidate = super::super::agy_recorded::candidate(
            self.shared,
            self.provider,
            (self.channel, self.reservation.user_msg_id()),
        );
        if self.reservation.opening && candidate.is_none() {
            let channel = self.channel.get();
            let mode =
                crate::services::session_host::surface_policy::mode(self.provider, channel).ok();
            tracing::info!(channel, ?mode, "opening without a recorded writer");
        }
        if candidate.is_none() && crate::services::imsg_reply::agy_input::claimed().is_some() {
            return Err(HeadlessTurnStartError::Conflict(
                "agy recorded iMessage writer held".into(),
            ));
        }
        Ok(candidate)
    }

    pub(super) async fn early(
        &self,
    ) -> Result<Option<HeadlessTurnStartOutcome>, HeadlessTurnStartError> {
        match self.preflight().await {
            Ok(()) => Ok(None),
            Err(StartStop::Consumed) => Ok(Some(HeadlessTurnStartOutcome::consumed(
                self.reservation.turn_id(self.channel),
            ))),
            Err(StartStop::Deferred(reason)) => Err(HeadlessTurnStartError::Conflict(reason)),
        }
    }

    pub(super) async fn checked_start(
        &self,
        token: &Arc<CancelToken>,
        input: &mut super::super::intake_turn::race_loss::ChannelInput,
    ) -> Result<bool, HeadlessTurnStartError> {
        let Err(stop) = self.preflight().await else {
            return Ok(true);
        };
        if matches!(stop, StartStop::Deferred(_)) {
            input.deferred(token, None).await;
        }
        unwind_unstarted_turn(self.shared, self.channel, token).await;
        match stop {
            StartStop::Consumed => Ok(false),
            StartStop::Deferred(reason) => Err(HeadlessTurnStartError::Conflict(reason)),
        }
    }

    fn key(&self) -> String {
        format!(
            "headless:{}:{}:{}",
            self.provider.as_str(),
            self.channel,
            self.reservation.turn_id(self.channel)
        )
    }

    fn input(&self) -> CanonicalInput {
        CanonicalInput {
            request_key: self.key(),
            ..admission::discord_input(
                self.provider.as_str(),
                self.channel.get(),
                self.reservation.user_msg_id.get(),
                [],
                self.text,
            )
        }
    }

    async fn preflight(&self) -> Result<(), StartStop> {
        let Some(pool) = self
            .shared
            .pg_pool
            .as_ref()
            .filter(|_| self.provider.stream_only())
        else {
            return Ok(());
        };
        match admission::preflight_source(pool, &self.input()).await {
            ReplayPreflight::LegacyUnprotected => Ok(()),
            ReplayPreflight::ConsumeProtected => Err(StartStop::Consumed),
            other => Err(StartStop::Deferred(format!(
                "{other:?}; retry with the original reservation"
            ))),
        }
    }
}

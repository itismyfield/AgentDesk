use super::*;
use crate::db::replay_disposition::write::CanonicalInput;
use crate::domain::agent_handoff::InterruptPolicy;
use crate::domain::human_input::ExternalHold;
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

fn check_delivery_options(
    metadata: Option<&serde_json::Value>,
) -> Result<(), HeadlessTurnStartError> {
    if metadata_silent_flag(metadata) || metadata_delivery_bot(metadata).is_some() {
        return Err(HeadlessTurnStartError::Internal(
            "queued input cannot preserve delivery options".into(),
        ));
    }
    Ok(())
}

fn can_steer(source: Option<&str>, metadata: Option<&serde_json::Value>) -> bool {
    use crate::services::routines::discord_port::RoutineTurnStartRequest;
    check_delivery_options(metadata).is_ok()
        && source != Some(RoutineTurnStartRequest::SOURCE)
        && !InterruptPolicy::waits_for_turn(metadata)
        && !metadata.is_some_and(|metadata| {
            ["routine_id", "routine_run_id", "routine_run_mode"]
                .iter()
                .any(|key| metadata.get(*key).is_some())
        })
}

fn frame(
    text: &str,
    owner: u64,
    name: &str,
    source: Option<&str>,
    metadata: Option<&serde_json::Value>,
) -> String {
    let mut metadata = metadata.cloned();
    if let Some(serde_json::Value::Object(fields)) = metadata.as_mut() {
        fields.remove("human_input");
    }
    let metadata = metadata.filter(|value| value.as_object().is_none_or(|f| !f.is_empty()));
    let context = build_headless_trigger_context(source, metadata.as_ref());
    let body = render_input_chunks(&[], context, decision_drain::turn_input(text));
    super::super::input_payload::steering_frame("http_start", owner, name, &body)
}

pub(in crate::services::chat::input::start) fn queued_steering(
    text: &str,
    ctx: &serde_json::Value,
) -> Option<String> {
    let source = ctx["source"].as_str();
    let name = ctx["request_owner_name"]
        .as_str()
        .or(source)
        .unwrap_or("system");
    let owner = ctx["request_owner"].as_u64().unwrap_or(1);
    let metadata = ctx.get("metadata").filter(|m| !m.is_null());
    can_steer(source, metadata).then(|| frame(text, owner, name, source, metadata))
}

impl Request<'_> {
    pub(super) async fn steer(&self) -> Option<SteeringOffer> {
        use crate::services::chat::input::receive::busy_inject::acp_steer;
        if !acp_steer::steerable(&self.shared.provider, self.channel.get()) {
            return None;
        }
        if !can_steer(self.source, self.metadata) {
            return Some(SteeringOffer::Queue);
        }
        acp_steer::offer_body(
            self.shared,
            self.channel.get(),
            self.reservation.user_msg_id().get(),
            self.text,
            async {
                Some(frame(
                    self.text,
                    self.owner.get(),
                    self.owner_name,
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
        use crate::services::chat::mailbox_ops::{mailbox_enqueue_intervention, soft_input};
        check_delivery_options(self.metadata)?;
        let entry = soft_input(
            self.reservation.user_msg_id(),
            self.owner,
            decision_drain::turn_input(self.text),
            self.metadata,
            Some("http_start"),
            build_headless_trigger_context(self.source, self.metadata),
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
    ) -> Result<bool, HeadlessTurnStartError> {
        let Err(stop) = self.preflight().await else {
            return Ok(true);
        };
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
            .filter(|_| *self.provider == ProviderKind::Antigravity)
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

impl HeadlessTurnReservation {
    pub async fn hold(&self, shared: &Arc<SharedData>, channel: ChannelId) -> Option<ExternalHold> {
        use std::sync::atomic::Ordering::Acquire;
        let restart = &shared.restart;
        if !restart.reconcile_done.load(Acquire)
            || restart.restart_pending.load(Acquire)
            || shared
                .mailbox(channel)
                .has_active_turn()
                .await
                .unwrap_or(true)
        {
            return Some(ExternalHold::Busy);
        }
        if crate::services::session_host::surface_policy::uses_relay(
            &shared.provider,
            channel.get(),
        ) && !crate::services::chat::session_idle_cleanup::agy_delivery_idle(
            shared, channel, false,
        ) {
            return Some(ExternalHold::Busy);
        }
        external_turn_hold(shared, &shared.provider, channel).await
    }
}

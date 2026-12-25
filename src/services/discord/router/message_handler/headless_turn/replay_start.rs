use super::*;
use crate::db::replay_disposition::write::CanonicalInput;
use crate::domain::agent_handoff::InterruptPolicy;
use crate::domain::human_input::ExternalHold;
use crate::services::discord::health::turn_deliver;
use crate::services::discord::router::intake_dispatch::replay_admission::{
    self as admission, ReplayPreflight, StartStop,
};
use crate::services::turn_host::{ExecutionMode, HerdrRefusal};

pub(super) struct Request<'a> {
    pub shared: &'a Arc<SharedData>,
    pub provider: &'a ProviderKind,
    pub channel: ChannelId,
    pub text: &'a str,
    pub owner: UserId,
    #[cfg(unix)]
    pub owner_name: &'a str,
    pub source: Option<&'a str>,
    pub metadata: Option<&'a serde_json::Value>,
    pub reservation: HeadlessTurnReservation,
}

impl Request<'_> {
    fn check_delivery_options(&self) -> Result<(), HeadlessTurnStartError> {
        if metadata_silent_flag(self.metadata) || metadata_delivery_bot(self.metadata).is_some() {
            return Err(HeadlessTurnStartError::Internal(
                "queued input cannot preserve delivery options".into(),
            ));
        }
        Ok(())
    }

    fn steering_context(&self) -> Option<String> {
        let mut metadata = self.metadata.cloned();
        if let Some(serde_json::Value::Object(fields)) = metadata.as_mut() {
            fields.remove("human_input");
        }
        let metadata = metadata.filter(|value| value.as_object().is_none_or(|f| !f.is_empty()));
        build_headless_trigger_context(self.source, metadata.as_ref())
    }

    pub(super) async fn offer_busy(
        &self,
    ) -> Result<Option<HeadlessTurnStartOutcome>, HeadlessTurnStartError> {
        #[cfg(unix)]
        if crate::services::discord::router::intake_gate::busy_inject::acp_steer::steerable(
            self.shared,
            self.channel.get(),
        ) {
            use super::super::input_payload::steering_frame;
            use crate::services::agy_acp::recorded_steering::SteeringOffer;
            use crate::services::discord::router::intake_gate::busy_inject::acp_steer;
            use crate::services::routines::discord_port::RoutineTurnStartRequest;
            self.check_delivery_options()?;
            if self.source == Some(RoutineTurnStartRequest::SOURCE)
                || InterruptPolicy::waits_for_turn(self.metadata)
                || self.metadata.is_some_and(|metadata| {
                    ["routine_id", "routine_run_id", "routine_run_mode"]
                        .iter()
                        .any(|key| metadata.get(*key).is_some())
                })
            {
                return self.enqueue().await.map(Some);
            }
            let offered = acp_steer::offer_body(
                self.shared,
                self.channel.get(),
                self.reservation.user_msg_id().get(),
                self.text,
                async {
                    let body = render_input_chunks(
                        &[],
                        self.steering_context(),
                        decision_drain::turn_input(self.text),
                    );
                    Some(steering_frame(
                        "http_start",
                        self.owner.get(),
                        self.owner_name,
                        &body,
                    ))
                },
            )
            .await;
            match offered {
                Some(SteeringOffer::Joined) => {
                    return Ok(Some(HeadlessTurnStartOutcome::injected(
                        self.reservation.turn_id(self.channel),
                    )));
                }
                Some(SteeringOffer::Held) => {
                    return Err(HeadlessTurnStartError::Internal(
                        "ACP steering ownership unconfirmed".into(),
                    ));
                }
                Some(SteeringOffer::Queue) => return self.enqueue().await.map(Some),
                None => {}
            }
        }
        if turn_deliver::external_turn_hold(self.shared, self.provider, self.channel)
            .await
            .is_some()
        {
            return self.enqueue().await.map(Some);
        }
        Ok(None)
    }

    pub(super) async fn enqueue(&self) -> Result<HeadlessTurnStartOutcome, HeadlessTurnStartError> {
        use crate::services::discord::router::intake_gate::should_schedule_post_enqueue_idle_drain;
        use crate::services::discord::{
            mailbox_enqueue_intervention, mailbox_has_blocking_active_turn,
            schedule_deferred_idle_queue_kickoff,
        };
        self.check_delivery_options()?;
        let entry = turn_deliver::soft_input(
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
        let blocking = mailbox_has_blocking_active_turn(self.shared, self.channel).await;
        if should_schedule_post_enqueue_idle_drain(outcome.enqueued, blocking) {
            schedule_deferred_idle_queue_kickoff(
                self.shared.clone(),
                self.provider.clone(),
                self.channel,
                "turn/start enqueue idle drain",
            );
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
    ) -> Option<HerdrRefusal> {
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
        refusal: Option<HerdrRefusal>,
        bypass_unsupported: bool,
        #[cfg(unix)] local_channel: Option<ChannelId>,
    ) -> Option<HerdrRefusal> {
        #[cfg(unix)]
        if !bypass_unsupported
            && let Some(logical) = local_channel
            && match &refusal {
                None | Some(HerdrRefusal::ProviderUnsupported { .. }) => true,
                Some(HerdrRefusal::HostedRowUnreadable { .. }) => false,
                _ => !self.reservation.http_input,
            }
            && super::super::agy_recorded::expects_recorded_writer(
                self.provider,
                self.channel,
                logical,
            )
        {
            return Some(HerdrRefusal::OWriterNotReady);
        }
        refusal.filter(|reason| {
            !bypass_unsupported || !matches!(reason, HerdrRefusal::ProviderUnsupported { .. })
        })
    }

    #[cfg(unix)]
    pub(super) fn recorded_candidate(
        &self,
        unowned: bool,
    ) -> Result<Option<super::super::agy_recorded::Candidate>, HeadlessTurnStartError> {
        #[cfg(any(test, feature = "test-support"))]
        if crate::services::imsg_reply::agy_input::SELECTED_WRITER
            .try_with(|_| ())
            .is_ok()
        {
            return Ok(None);
        }
        let candidate = unowned
            .then(|| {
                super::super::agy_recorded::candidate(
                    self.shared,
                    self.provider,
                    (self.channel, self.reservation.user_msg_id()),
                )
            })
            .flatten();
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
    pub(in crate::services::discord) async fn hold(
        &self,
        shared: &Arc<SharedData>,
        channel: ChannelId,
    ) -> Option<ExternalHold> {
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
        #[cfg(unix)]
        if shared.provider == ProviderKind::Antigravity
            && !crate::services::discord::session_idle_cleanup::agy_delivery_idle(shared, channel)
        {
            return Some(ExternalHold::Busy);
        }
        turn_deliver::external_turn_hold(shared, &shared.provider, channel).await
    }
}

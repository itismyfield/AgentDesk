//! Headless starts keep their reservation, source and prepared side inputs across an exact retry.
use super::super::foreign_row::Headless;
use super::super::provider_dispatch::replay_scope;
use super::*;
use crate::db::replay_disposition::write::CanonicalInput;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::discord::gateway::{DiscordGateway, HeadlessExactGateway, TurnGateway};
use crate::services::discord::health::turn_deliver;
use crate::services::discord::replay_policy::permit::EffectTarget;
use crate::services::discord::replay_policy::{self, ExactHandoff, ExactRetry};
use crate::services::discord::router::intake_dispatch::replay_admission::{
    self as admission, PreparedEffectProjection, ReplayPreflight, ReplayStart, StartStop,
};
use crate::services::turn_host::HerdrRefusal;

tokio::task_local! { static REENTRY: Arc<OwnedRequest>; }

pub(super) struct Request<'a> {
    pub ctx: &'a serenity::Context,
    pub shared: &'a Arc<SharedData>,
    pub provider: &'a ProviderKind,
    pub agent: Option<&'a str>,
    pub channel: ChannelId,
    pub text: &'a str,
    pub owner: UserId,
    pub owner_name: &'a str,
    pub token: &'a str,
    pub source: Option<&'a str>,
    pub metadata: Option<&'a serde_json::Value>,
    pub channel_hint: Option<&'a str>,
    pub dm_hint: Option<bool>,
    pub reservation: HeadlessTurnReservation,
}

pub(super) struct Prepared<'a> {
    pub prompt: &'a str,
    pub cwd: &'a str,
    pub reply: Option<&'a str>,
    pub uploads: &'a PendingUploads,
    pub session_key: Option<&'a str>,
    pub tmux: Option<&'a str>,
}

impl Request<'_> {
    fn queued_context(&self) -> Result<Option<String>, HeadlessTurnStartError> {
        if metadata_silent_flag(self.metadata) || metadata_delivery_bot(self.metadata).is_some() {
            return Err(HeadlessTurnStartError::Internal(
                "queued input cannot preserve delivery options".into(),
            ));
        }
        Ok(build_headless_trigger_context(self.source, self.metadata))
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
            use crate::services::agy_acp::recorded_steering::SteeringOffer;
            use crate::services::discord::router::intake_gate::busy_inject::acp_steer;
            self.queued_context()?;
            if self.steering_context().is_some() {
                return self.enqueue().await.map(Some);
            }
            let offered = acp_steer::offer_body(
                self.shared,
                self.channel.get(),
                self.reservation.user_msg_id().get(),
                async { Some(decision_drain::turn_input(self.text)) },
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
        let entry = turn_deliver::soft_input(
            self.reservation.user_msg_id(),
            self.owner,
            decision_drain::turn_input(self.text),
            self.metadata,
            Some("http_start"),
            self.queued_context()?,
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
        cold_parent_name: Option<&str>,
        mode: crate::services::turn_host::ExecutionMode,
    ) -> Option<HerdrRefusal> {
        crate::services::turn_host::intake_refusal_before_turn_in_mode(
            self.shared.pg_pool.as_ref(),
            self.provider,
            self.channel.get(),
            || async {
                if let (Some(parent), Some(name)) = (cold_parent_name, self.channel_hint)
                    && name == session_runtime::synthetic_thread_channel_name(parent, self.channel)
                {
                    let logical = self.provider.build_tmux_session_name(name);
                    let preferred = build_namespaced_session_key(
                        &self.shared.token_hash,
                        self.provider,
                        &logical,
                    );
                    return crate::services::discord::session_locator::verified_thread_key(
                        self.shared,
                        self.provider,
                        self.channel.get(),
                        preferred,
                    )
                    .await;
                }
                headless_session_key(self.shared, self.channel, self.provider).await
            },
            mode,
        )
        .await
    }

    pub(super) async fn register(&self, pane: &mut Option<String>) -> (Option<String>, bool) {
        let key = headless_session_key(self.shared, self.channel, self.provider).await;
        let canonical = crate::services::discord::session_locator::headless_registration(
            pane,
            key.as_deref(),
            true,
        );
        (key, canonical)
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
            && !matches!(refusal, Some(HerdrRefusal::HostedRowUnreadable { .. }))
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
        ordinary: bool,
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
            !ordinary,
        );
        if candidate.is_none() && crate::services::imsg_reply::agy_input::claimed().is_some() {
            return Err(HeadlessTurnStartError::Conflict(
                "agy recorded iMessage writer held".into(),
            ));
        }
        Ok(candidate)
    }

    #[cfg(unix)]
    pub(super) async fn recorded(
        &self,
        http: &Arc<serenity::Http>,
        state: &mut InflightTurnState,
        input: super::super::agy_recorded::Input<'_>,
        start: &crate::services::discord::router::intake_dispatch::replay_admission::ReplayStart,
        candidate: Option<super::super::agy_recorded::Candidate>,
    ) -> Result<
        Option<(
            super::super::agy_recorded::Handoff,
            crate::services::turn_host::TurnHost,
        )>,
        HeadlessTurnStartError,
    > {
        let Some(candidate) = candidate else {
            return Ok(None);
        };
        super::super::provider_dispatch::AgyForeground::stamp_http(state);
        candidate.stamp_target(state);
        let (recorded, host) = candidate
            .prepare(http, self.shared, state, input, start)
            .await
            .map_err(HeadlessTurnStartError::Conflict)?;
        Ok(Some((recorded, host)))
    }

    pub(super) async fn save_inflight_claim(
        &self,
        state: &mut InflightTurnState,
        cancel: &Arc<CancelToken>,
        parent: Option<u64>,
        http_input: bool,
    ) -> Result<
        Headless<Option<super::super::provider_dispatch::AgyForeground>>,
        HeadlessTurnStartError,
    > {
        use super::super::provider_dispatch::AgyForeground;
        AgyForeground::stamp_http(state);
        let created = crate::services::discord::inflight::save_inflight_state_create_new(state);
        let Headless::Proceed(saved) = super::super::foreign_row::admit_headless(
            self.shared,
            self.provider,
            state,
            cancel,
            created,
            http_input,
        )
        .await?
        else {
            return Ok(Headless::Queued);
        };
        if http_input && saved {
            super::super::intake_turn::inflight_create_log::record_turn_start_origin(
                self.shared,
                self.provider,
                self.channel,
                state,
            )
            .await;
        }
        Ok(Headless::Proceed(AgyForeground::from_http_claim(
            saved,
            state,
            cancel,
            Some(parent.unwrap_or(self.channel.get())),
        )))
    }

    pub(super) async fn bind_inflight(
        &self,
        state: &mut InflightTurnState,
        token: &CancelToken,
        session_key: Option<&str>,
        runtime_kind: Option<crate::services::agent_protocol::RuntimeHandoffKind>,
    ) {
        state.turn_nonce = token.turn_nonce().map(str::to_owned);
        apply_prelaunch_runtime_kind(state, runtime_kind);
        let (worktree_path, worktree_branch, base_commit) = {
            let data = self.shared.core.lock().await;
            data.sessions
                .get(&self.channel)
                .and_then(|session| session.worktree.as_ref())
                .map(|wt| {
                    (
                        Some(wt.worktree_path.clone()),
                        Some(wt.branch_name.clone()),
                        crate::services::platform::git_head_commit(&wt.original_path),
                    )
                })
                .unwrap_or((None, None, None))
        };
        state.set_worktree_context(worktree_path, worktree_branch, base_commit);
        state.logical_channel_id = Some(self.channel.get());
        state.session_key = session_key.map(str::to_owned);
        state.delivery_bot = metadata_delivery_bot(self.metadata);
        state.silent_turn = metadata_silent_flag(self.metadata);
        // An exact retry starts again with this request's metadata, so it keeps the origin.
        state.input_origin_ids =
            crate::services::agents::input_result::metadata_receipt_origins(self.metadata)
                .collect();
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

    pub(super) async fn isolate(
        &self,
        current_path: &mut String,
        session_id: &mut Option<String>,
        memento_context_loaded: &mut bool,
        session_strategy_reason: &mut &'static str,
    ) {
        if !retrying() {
            let channel_name_for_isolation = {
                let data = self.shared.core.lock().await;
                data.sessions
                    .get(&self.channel)
                    .and_then(|session| session.channel_name.clone())
                    .or_else(|| self.channel_hint.map(str::to_owned))
            };
            let isolation_outcome = ensure_provider_worktree_isolation(
                self.shared,
                self.channel,
                current_path,
                self.provider,
                channel_name_for_isolation.as_deref(),
            )
            .await;
            reset_provider_session_after_worktree_isolation(
                self.shared,
                self.channel,
                self.provider,
                isolation_outcome,
                session_id,
                memento_context_loaded,
                session_strategy_reason,
            )
            .await;
        }
    }

    pub(super) async fn pending_reset(
        &self,
        fast_mode_channel_id: ChannelId,
        session_id: &mut Option<String>,
        memento_context_loaded: &mut bool,
        session_strategy_reason: &mut &'static str,
        start: crate::services::discord::commands::ResetStart<'_>,
    ) {
        // The effort continuation resumes the session its restart already relaunched; a pending
        // reset waits for the next input instead of starting it over.
        let effort_continuation =
            self.source == Some(crate::services::turn_orchestrator::effort_intent::SOURCE);
        if !retrying() && !effort_continuation {
            super::super::super::super::commands::reset_provider_session_if_pending(
                &self.ctx.http,
                self.shared,
                self.provider,
                self.channel,
                fast_mode_channel_id,
                Some(start),
            )
            .await;
            refresh_session_strategy_after_pending_reset(
                self.shared,
                self.channel,
                session_id,
                memento_context_loaded,
                session_strategy_reason,
            )
            .await;
        }
    }

    pub(super) async fn checked_start(
        &self,
        state: &mut InflightTurnState,
        prepared: Prepared<'_>,
        session_id: &mut Option<String>,
        token: &Arc<CancelToken>,
    ) -> Result<Option<ReplayStart>, HeadlessTurnStartError> {
        let reply = prepared.reply;
        match self.admit(state, prepared).await {
            Ok((start, fresh)) => {
                if fresh {
                    *session_id = None;
                }
                if start.receipt_id().is_some() {
                    state.followup_reply_context = reply.map(str::to_owned);
                }
                Ok(Some(start))
            }
            Err(stop) => {
                unwind_unstarted_turn(self.shared, self.channel, token).await;
                match stop {
                    StartStop::Consumed => Ok(None),
                    StartStop::Deferred(reason) => Err(HeadlessTurnStartError::Conflict(reason)),
                }
            }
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
        if retrying() {
            return if REENTRY
                .with(|old| old.provider == *self.provider && old.agent.as_deref() == self.agent)
            {
                Ok(())
            } else {
                Err(StartStop::Deferred("headless exact owner changed".into()))
            };
        }
        let Some(pool) = self.shared.pg_pool.as_ref() else {
            return Ok(());
        };
        let name = self
            .shared
            .core
            .lock()
            .await
            .sessions
            .get(&self.channel)
            .and_then(|session| session.channel_name.clone());
        let tmux = headless_tmux_session_name(self.provider, name.as_deref().or(self.channel_hint));
        let scope = replay_scope::selected(self.provider, self.channel.get(), tmux.as_deref());
        if scope.driver == crate::services::provider_hosting::ProviderSessionDriver::TuiHosting {
            return Ok(());
        }
        match admission::preflight_source(pool, &self.input()).await {
            ReplayPreflight::LegacyUnprotected => Ok(()),
            ReplayPreflight::ConsumeProtected(_) => Err(StartStop::Consumed),
            other => Err(StartStop::Deferred(format!(
                "{other:?}; retry with the original reservation"
            ))),
        }
    }

    pub(super) async fn admit(
        &self,
        inflight: &mut InflightTurnState,
        prepared: Prepared<'_>,
    ) -> Result<(ReplayStart, bool), StartStop> {
        let channel = self.channel.to_string();
        let Some(retry) = replay_policy::take_continuation() else {
            return match self.shared.pg_pool.as_ref() {
                Some(pool) => admission::legacy_start(pool, &self.input())
                    .await
                    .map(|start| (start, false)),
                None => Ok((ReplayStart::legacy(), false)),
            };
        };
        let scope = replay_scope::selected(self.provider, self.channel.get(), prepared.tmux);
        if !replay_policy::live::permits_exact_retry(self.provider, scope.driver, scope.runtime) {
            return Err(StartStop::Consumed);
        }
        let session_key = prepared
            .session_key
            .ok_or_else(|| StartStop::Deferred("headless session is unbound".into()))?;
        if REENTRY
            .try_with(|old| old.session_key.as_str() != session_key || old.cwd != prepared.cwd)
            .unwrap_or(false)
        {
            return Err(StartStop::Deferred(
                "headless exact session routing or cwd changed".into(),
            ));
        }
        let pool = self
            .shared
            .pg_pool
            .as_ref()
            .ok_or_else(|| StartStop::Deferred("no replay store".into()))?;
        let bound: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE session_key=$1)")
                .bind(session_key)
                .fetch_one(pool)
                .await
                .map_err(|error| StartStop::Deferred(error.to_string()))?;
        if !bound {
            return Err(StartStop::Deferred(
                "headless session binding was not acknowledged".into(),
            ));
        }
        let uploads: Vec<String> = prepared
            .uploads
            .iter()
            .map(|upload| upload.history_record())
            .collect();
        let input = CanonicalInput {
            owner_id: self.owner.to_string(),
            agent_id: self.agent.unwrap_or_default().into(),
            attachments: serde_json::json!(uploads),
            reply_context: prepared.reply.map(str::to_owned),
            provenance: "reentry",
            ..self.input()
        };
        let projection = PreparedEffectProjection {
            target: EffectTarget::ProviderStart {
                provider: self.provider.as_str().into(),
                channel,
            },
            input_hash: admission::input_hash(prepared.prompt),
            session_key: Some(session_key.into()),
            binding: serde_json::json!({"turn_nonce":inflight.turn_nonce, "user_msg_id":inflight.user_msg_id,
                "placeholder_msg_id":inflight.current_msg_id, "turn_id":self.reservation.turn_id(self.channel),
                "source":self.source, "metadata":self.metadata, "request_owner_name":self.owner_name,
                "channel_name_hint":self.channel_hint,
                "is_dm_hint":self.dm_hint, "session_key":session_key, "cwd":prepared.cwd,
                "driver_scope":scope.driver.as_str(), "runtime_scope":scope.runtime}),
        };
        super::super::intake_turn::replay_start::common::begin(
            self.shared,
            self.provider,
            inflight,
            input,
            projection,
            Some(retry),
            scope,
        )
        .await
    }

    pub(super) fn gateway(
        &self,
        inflight: &mut InflightTurnState,
        uploads: &PendingUploads,
        cwd: &str,
        host: &crate::services::turn_host::TurnHost,
    ) -> Arc<dyn TurnGateway> {
        use crate::services::agent_protocol::RuntimeHandoffKind;
        use crate::services::turn_host::TurnHost;

        crate::services::discord::inflight::stamp_process_driver_start(
            inflight,
            host,
            crate::services::discord::inflight::StartEntry::Headless,
        );
        let presentation = if let TurnHost::Herdr(plan) = host {
            use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
            // A headless reservation names an input, not a Discord response anchor.
            if crate::services::discord::is_synthetic_headless_message_id_raw(
                inflight.current_msg_id,
            ) {
                inflight.current_msg_id = 0;
                inflight.current_msg_len = 0;
            }
            if let Some(HostedRecord::Known(record)) = plan.row.as_ref().map(|row| &row.record)
                && record.state == HostedState::Bound
            {
                if inflight.runtime_kind.is_none() {
                    let kind = match self.provider {
                        ProviderKind::Claude => Some(RuntimeHandoffKind::ClaudeTui),
                        ProviderKind::Codex => Some(RuntimeHandoffKind::CodexTui),
                        _ => None,
                    };
                    apply_prelaunch_runtime_kind(inflight, kind);
                }
                inflight
                    .tmux_session_name
                    .get_or_insert_with(|| record.owner.logical_key.clone());
            }
            Some(Arc::new(DiscordGateway::new(
                self.ctx.http.clone(),
                self.shared.clone(),
                self.provider.clone(),
                None,
            )) as Arc<dyn TurnGateway>)
        } else {
            None
        };
        let exact = self.exact_gateway(inflight, uploads, cwd);
        match (presentation, exact) {
            (Some(presentation), exact) => {
                Arc::new(HeadlessExactGateway::with_presentation(exact, presentation))
            }
            (None, Some(exact)) => Arc::new(exact),
            (None, None) => Arc::new(HeadlessGateway),
        }
    }

    fn exact_gateway(
        &self,
        inflight: &InflightTurnState,
        uploads: &PendingUploads,
        cwd: &str,
    ) -> Option<HeadlessExactGateway> {
        let receipt = inflight.replay_receipt_id?;
        let session_key = inflight.session_key.as_ref()?;
        let owned = Arc::new(OwnedRequest {
            ctx: self.ctx.clone(),
            shared: self.shared.clone(),
            provider: self.provider.clone(),
            agent: self.agent.map(str::to_owned),
            channel: self.channel,
            text: self.text.into(),
            owner: self.owner,
            owner_name: self.owner_name.into(),
            token: self.token.into(),
            source: self.source.map(str::to_owned),
            metadata: self.metadata.cloned(),
            channel_hint: self.channel_hint.map(str::to_owned),
            dm_hint: self.dm_hint,
            reservation: self.reservation,
            receipt,
            session_key: session_key.clone(),
            cwd: cwd.into(),
            reply: inflight.followup_reply_context.clone(),
            uploads: uploads.clone(),
            sources: inflight.source_message_ids.clone(),
            agy_input: crate::services::imsg_reply::agy_input::claimed(),
        });
        Some(HeadlessExactGateway::new(move |channel, retry| {
            let owned = Arc::clone(&owned);
            Box::pin(async move { owned.retry(channel, retry).await })
        }))
    }
}

struct OwnedRequest {
    ctx: serenity::Context,
    shared: Arc<SharedData>,
    provider: ProviderKind,
    agent: Option<String>,
    channel: ChannelId,
    text: String,
    owner: UserId,
    owner_name: String,
    token: String,
    source: Option<String>,
    metadata: Option<serde_json::Value>,
    channel_hint: Option<String>,
    dm_hint: Option<bool>,
    reservation: HeadlessTurnReservation,
    receipt: i64,
    session_key: String,
    cwd: String,
    reply: Option<String>,
    uploads: PendingUploads,
    sources: Vec<u64>,
    agy_input: Option<crate::services::imsg_reply::agy_input::ClaimedInput>,
}

impl OwnedRequest {
    async fn retry(self: Arc<Self>, channel: ChannelId, retry: ExactRetry) -> ExactHandoff {
        let mut sources: Vec<_> = retry.sources.iter().map(|id| id.get()).collect();
        let mut expected = self.sources.clone();
        sources.sort_unstable();
        sources.dedup();
        expected.sort_unstable();
        expected.dedup();
        if channel != self.channel
            || retry.user_message_id != self.reservation.user_msg_id
            || retry.request_owner != self.owner
            || retry.text != self.text
            || retry.reply_context != self.reply
            || sources != expected
            || retry.permit.receipt_id() != self.receipt
        {
            return ExactHandoff::Refused;
        }
        if !wait_for_retry_owner(
            &self.shared,
            &self.provider,
            channel,
            self.receipt,
            self.reservation.user_msg_id.get(),
        )
        .await
        {
            return ExactHandoff::Refused;
        }
        let context = Arc::clone(&self);
        REENTRY
            .scope(context, async {
                let start = super::start_reserved_headless_turn_with_owner(
                    &self.ctx,
                    channel,
                    &self.text,
                    &self.owner_name,
                    self.owner,
                    &self.shared,
                    &self.token,
                    self.source.as_deref(),
                    self.metadata.clone(),
                    self.channel_hint.clone(),
                    self.dm_hint,
                    self.reservation,
                );
                let start = crate::services::imsg_reply::agy_input::with_claim(
                    self.agy_input.clone(),
                    start,
                );
                let (result, handoff) = replay_policy::hand_over(retry.permit, start).await;
                if let Err(error) = result {
                    tracing::warn!(%error, "headless exact start refused");
                }
                handoff
            })
            .await
    }
}

/// Waits for the previous owner to retire; beginning still needs the exact permit.
pub(super) async fn wait_for_retry_owner(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    receipt: i64,
    message: u64,
) -> bool {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let busy = crate::services::discord::mailbox_snapshot(shared, channel)
            .await
            .cancel_token
            .is_some();
        let prior =
            crate::services::discord::inflight::load_inflight_state(provider, channel.get());
        if prior.as_ref().is_some_and(|prior| {
            prior.replay_receipt_id != Some(receipt) || prior.user_msg_id != message
        }) {
            return false;
        }
        if !busy && prior.is_none() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

pub(super) fn retrying() -> bool {
    REENTRY.try_with(|_| ()).is_ok()
}

pub(super) fn reply(current: Option<String>) -> Option<String> {
    REENTRY.try_with(|old| old.reply.clone()).unwrap_or(current)
}

pub(super) fn take_uploads(current: &mut PendingUploads) -> PendingUploads {
    REENTRY
        .try_with(|old| old.uploads.clone())
        .unwrap_or_else(|_| std::mem::take(current))
}

pub(super) async fn take_session_retry_context(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    turn: Option<&str>,
) -> Option<super::super::super::turn_start::FormattedSessionRetryContext> {
    if retrying() {
        None
    } else {
        super::super::take_session_retry_context(shared, channel, turn).await
    }
}

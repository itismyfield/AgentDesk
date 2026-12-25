//! Extracted from `services::discord::health` (#3038 Phase A) — verbatim
//! move; behavior unchanged. Headless agent-turn reserve/start API
//! (reservation channel/turn-id invariants).

use std::{future::Future, sync::Arc};

use poise::serenity_prelude as serenity;
use serenity::ChannelId;

use super::runtime_resolve::resolve_direct_channel_shared;
use super::{HealthRegistry, ThreadTurnRuntime};
use crate::services::discord::SharedData;
use crate::services::discord::router;
use crate::services::provider::ProviderKind;

pub async fn start_headless_agent_turn(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    owner_provider: ProviderKind,
    prompt: String,
    source: Option<String>,
    metadata: Option<serde_json::Value>,
    channel_name_hint: Option<String>,
) -> Result<router::HeadlessTurnStartOutcome, router::HeadlessTurnStartError> {
    let reservation = reserve_headless_agent_turn(channel_id);
    start_reserved_headless_agent_turn(
        registry,
        channel_id,
        owner_provider,
        prompt,
        source,
        metadata,
        channel_name_hint,
        reservation,
    )
    .await
}

#[derive(Debug, Clone)]
pub struct HeadlessAgentTurnReservation {
    channel_id: ChannelId,
    inner: router::HeadlessTurnReservation,
}

pub fn reserve_headless_agent_turn(channel_id: ChannelId) -> HeadlessAgentTurnReservation {
    let inner = router::reserve_headless_turn();
    HeadlessAgentTurnReservation { channel_id, inner }
}

#[allow(clippy::too_many_arguments)]
pub async fn start_reserved_headless_agent_turn(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    owner_provider: ProviderKind,
    prompt: String,
    source: Option<String>,
    metadata: Option<serde_json::Value>,
    channel_name_hint: Option<String>,
    reservation: HeadlessAgentTurnReservation,
) -> Result<router::HeadlessTurnStartOutcome, router::HeadlessTurnStartError> {
    if reservation.channel_id != channel_id {
        return Err(router::HeadlessTurnStartError::Internal(format!(
            "headless turn reservation channel mismatch: reserved {} but starting {}",
            reservation.channel_id.get(),
            channel_id.get()
        )));
    }

    let shared = resolve_direct_channel_shared(registry, channel_id, &owner_provider)
        .await
        .map_err(router::HeadlessTurnStartError::Internal)?;

    let runtime = HealthRegistry::live_delivery_runtime(&shared)
        .map_err(|error| router::HeadlessTurnStartError::Internal(error.into()))?;
    start_with_runtime(
        &shared,
        &runtime,
        prompt,
        source,
        metadata,
        channel_name_hint,
        None,
        reservation,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn start_with_runtime(
    shared: &Arc<SharedData>,
    (ctx, token): &(serenity::Context, String),
    prompt: String,
    source: Option<String>,
    metadata: Option<serde_json::Value>,
    channel_name_hint: Option<String>,
    is_dm_hint: Option<bool>,
    reservation: HeadlessAgentTurnReservation,
) -> Result<router::HeadlessTurnStartOutcome, router::HeadlessTurnStartError> {
    let channel_id = reservation.channel_id;
    let inner = reservation
        .inner
        .for_input(channel_id, source.as_deref(), metadata.as_ref());
    let expected_turn_id = inner.turn_id(channel_id);
    let outcome = router::start_reserved_headless_turn(
        ctx,
        channel_id,
        &prompt,
        source.as_deref().unwrap_or("system"),
        shared,
        token,
        source.as_deref(),
        metadata,
        channel_name_hint,
        is_dm_hint,
        inner,
    )
    .await?;
    if outcome.turn_id != expected_turn_id {
        tracing::error!(
            expected_turn_id = %expected_turn_id,
            actual_turn_id = %outcome.turn_id,
            "reserved headless turn returned an unexpected id after start; caller must fail closed"
        );
    }

    Ok(outcome)
}

pub(crate) struct HttpStart {
    shared: Arc<SharedData>,
    runtime: (serenity::Context, String),
    reservation: HeadlessAgentTurnReservation,
    thread: Option<ThreadTurnRuntime>,
    channel_name_hint: Option<String>,
    source: Option<String>,
    metadata: Option<serde_json::Value>,
}

impl HttpStart {
    pub(super) fn shared(&self) -> &SharedData {
        &self.shared
    }

    pub(super) fn preserving_prompt_whitespace(mut self) -> Self {
        self.reservation.inner = self.reservation.inner.preserving_prompt_whitespace();
        self
    }

    pub(crate) async fn prepare(
        registry: &HealthRegistry,
        channel: ChannelId,
        provider: &ProviderKind,
        thread: Option<ThreadTurnRuntime>,
        channel_name_hint: Option<String>,
        source: Option<String>,
        mut metadata: Option<serde_json::Value>,
    ) -> Result<Self, router::HeadlessTurnStartError> {
        use router::HeadlessTurnStartError::{Internal, InvalidTarget};
        if metadata
            .as_ref()
            .is_some_and(router::message_handler::retired_dm_target)
        {
            return Err(InvalidTarget("DM turn targets are retired".into()));
        }
        let shared = if let Some(thread) = &thread {
            metadata = Some(thread.scope_metadata(metadata));
            thread.shared.clone()
        } else {
            if let Some(fields) = metadata.as_mut().and_then(serde_json::Value::as_object_mut) {
                fields.remove("parent_channel_id");
            }
            resolve_direct_channel_shared(registry, channel, provider)
                .await
                .map_err(Internal)?
        };
        if shared.provider != *provider {
            return Err(InvalidTarget(
                "provider runtime differs from channel binding".into(),
            ));
        }
        let runtime = HealthRegistry::live_delivery_runtime(&shared)
            .map_err(|error| Internal(error.into()))?;
        let mut reservation = reserve_headless_agent_turn(channel);
        reservation.inner =
            reservation
                .inner
                .http_start()
                .for_input(channel, source.as_deref(), metadata.as_ref());
        if adk_runtime::services::remote_agent_mailbox::local_input_excluded(
            shared.pg_pool.as_ref(),
            channel.get(),
            reservation.inner.user_msg_id().get(),
        )
        .await
        .map_err(|error| Internal(error.to_string()))?
        {
            return Err(InvalidTarget(
                crate::config::remote_agents::LOCAL_BLOCKED.into(),
            ));
        }
        Ok(Self {
            shared,
            runtime,
            reservation,
            thread,
            channel_name_hint,
            source,
            metadata,
        })
    }

    pub(crate) fn turn_id(&self) -> String {
        self.reservation.inner.turn_id(self.reservation.channel_id)
    }

    pub(crate) async fn hold(&self) -> Option<crate::domain::human_input::ExternalHold> {
        use crate::domain::human_input::ExternalHold::Busy;
        use std::sync::atomic::Ordering::Acquire;
        let (shared, channel) = (&self.shared, self.reservation.channel_id);
        let restart = &shared.restart;
        if !restart.reconcile_done.load(Acquire)
            || restart.restart_pending.load(Acquire)
            || shared
                .mailbox(channel)
                .has_active_turn()
                .await
                .unwrap_or(true)
        {
            return Some(Busy);
        }
        super::turn_deliver::external_turn_hold(shared, &shared.provider, channel).await
    }

    pub(crate) async fn has_waiting_input(&self) -> bool {
        let mailbox = self.shared.mailbox(self.reservation.channel_id);
        mailbox.try_snapshot().await.map_or(true, |snapshot| {
            snapshot.queue_depth() > 0 || snapshot.pending_user_dispatch.is_some()
        })
    }

    pub(crate) async fn previous(
        &self,
        pool: &sqlx::PgPool,
        origin: &str,
    ) -> Result<Option<(String, &'static str)>, String> {
        use crate::services::agents::input_result::{InputResult, OriginChannel, lookup};
        use crate::services::discord::queue_io::input_owner::{admission, origin::InputOrigin};
        let channel = self.reservation.channel_id;
        let provider = &self.shared.provider;
        let message = self.reservation.inner.user_msg_id();
        let turn = self.reservation.inner.turn_id(channel);
        let mailbox = self.shared.mailbox(channel);
        let snapshot = mailbox
            .try_snapshot()
            .await
            .map_err(|_| "input mailbox unavailable")?;
        if snapshot.v2_queue.is_some()
            && let Some((_, ticket)) = InputOrigin::stable_identity(
                channel.get(),
                self.source.as_deref(),
                self.metadata.as_ref(),
            )
        {
            match admission::status(&mailbox, &admission::AdmissionTicket::stored(&ticket)).await? {
                admission::AdmissionState::Committed => return Ok(Some((turn, "accepted"))),
                admission::AdmissionState::Pending => return Err("input admission pending".into()),
                admission::AdmissionState::Absent => {}
            }
        }
        if snapshot.pending_user_dispatch == Some(message)
            || snapshot.pending_user_dispatch_source_ids.contains(&message)
            || snapshot
                .intervention_queue
                .iter()
                .any(|item| item.source_message_ids.contains(&message))
        {
            return Ok(Some((turn, "queued")));
        }
        if snapshot.active_user_message_id == Some(message)
            || snapshot.active_absorbed_source_ids.contains(&message)
        {
            return Ok(Some((turn, "started")));
        }
        let marker =
            crate::services::turn_orchestrator::load_channel_pending_dispatch_marker_checked(
                provider,
                &self.shared.token_hash,
                channel,
            )?;
        if marker.is_some_and(|(item, _)| {
            item.message_id == message || item.source_message_ids.contains(&message)
        }) {
            return Ok(Some((turn, "queued")));
        }
        let target = OriginChannel {
            provider: provider.as_str().into(),
            channel_id: channel.get(),
        };
        match lookup(pool, "", origin, &[target]).await? {
            Some(InputResult::Terminal(receipt) | InputResult::Retained(receipt)) => {
                return Ok(Some((receipt.turn_id, "started")));
            }
            Some(InputResult::Running { execution_id, .. }) => {
                return Ok(Some((execution_id, "started")));
            }
            Some(InputResult::Accepted { .. }) => {
                let status = if super::super::owner_takes_start(provider, channel.get()) {
                    "accepted"
                } else {
                    "queued"
                };
                return Ok(Some((turn, status)));
            }
            None => {}
        }
        #[cfg(unix)]
        if *provider == ProviderKind::Antigravity
            && crate::services::agy_acp::steering::owns_message(pool, channel.get(), message.get())
                .await
                .map_err(|error| error.to_string())?
        {
            return Ok(Some((turn, "injected")));
        }
        Ok(None)
    }

    pub(crate) async fn clear(&self, actor: &str) -> Result<(), String> {
        let channel = self.reservation.channel_id;
        let outcome = crate::db::session_transcripts::without_context_restore(
            channel.to_string(),
            HealthRegistry::clear_resolved_target(
                &self.runtime.0.http,
                &self.shared,
                channel,
                actor,
                "turn/start:new_session".into(),
            ),
        )
        .await;
        if outcome.cleared {
            Ok(())
        } else {
            Err(outcome.reason.unwrap_or(outcome.notice))
        }
    }

    pub(crate) async fn start(
        self,
        prompt: String,
    ) -> Result<router::HeadlessTurnStartOutcome, router::HeadlessTurnStartError> {
        self.start_after_ready(prompt, std::future::ready(Ok(())))
            .await
    }

    pub(super) async fn start_after_ready(
        self,
        prompt: String,
        permit: impl Future<Output = Result<(), router::HeadlessTurnStartError>>,
    ) -> Result<router::HeadlessTurnStartOutcome, router::HeadlessTurnStartError> {
        ready_then_permit(
            async {
                if let Some(thread) = &self.thread {
                    thread
                        .check_ready()
                        .await
                        .map_err(|error| router::HeadlessTurnStartError::Internal(error.into()))?;
                }
                Ok(())
            },
            permit,
        )
        .await?;
        let is_thread = self.thread.is_some();
        let hint = self
            .thread
            .and_then(|thread| thread.start_name)
            .or(self.channel_name_hint);
        start_with_runtime(
            &self.shared,
            &self.runtime,
            prompt,
            self.source,
            self.metadata,
            hint,
            is_thread.then_some(false),
            self.reservation,
        )
        .await
    }
}

async fn ready_then_permit(
    ready: impl Future<Output = Result<(), router::HeadlessTurnStartError>>,
    permit: impl Future<Output = Result<(), router::HeadlessTurnStartError>>,
) -> Result<(), router::HeadlessTurnStartError> {
    ready.await?;
    permit.await
}

#[cfg(test)]
mod ready_tests {
    use super::*;
    use std::cell::Cell;

    #[tokio::test]
    async fn final_start_permit_observes_claim_loss_during_readiness() {
        let live = Cell::new(true);
        let ready = async {
            tokio::task::yield_now().await;
            live.set(false);
            Ok(())
        };
        let denied = router::HeadlessTurnStartError::Conflict("claim lost".into());
        let permit = async {
            if live.get() {
                Ok(())
            } else {
                Err(denied.clone())
            }
        };
        assert_eq!(ready_then_permit(ready, permit).await, Err(denied));
    }
}

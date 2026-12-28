use std::{future::Future, sync::Arc};

use crate::domain::ids::ChannelId;
use poise::serenity_prelude as serenity;

use super::runtime_resolve::resolve_direct_channel_shared;
use super::{HealthRegistry, ThreadTurnRuntime};
use crate::domain::provider::ProviderKind;
use crate::services::discord::SharedData;
use crate::services::discord::router;

pub async fn start_headless_agent_turn(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    owner_provider: ProviderKind,
    prompt: String,
    source: Option<String>,
    metadata: Option<serde_json::Value>,
    channel_name_hint: Option<String>,
) -> Result<router::HeadlessTurnStartOutcome, router::HeadlessTurnStartError> {
    let reservation = router::reserve_headless_turn();
    let shared = resolve_direct_channel_shared(registry, channel_id, &owner_provider)
        .await
        .map_err(router::HeadlessTurnStartError::Internal)?;

    let runtime = HealthRegistry::live_delivery_runtime(&shared)
        .map_err(|error| router::HeadlessTurnStartError::Internal(error.into()))?;
    HttpStart {
        shared,
        runtime,
        channel: channel_id,
        reservation: reservation.for_input(channel_id, source.as_deref(), metadata.as_ref()),
        thread: None,
        channel_name_hint,
        source,
        metadata,
    }
    .start_with_runtime(prompt)
    .await
}

pub(crate) struct HttpStart {
    shared: Arc<SharedData>,
    runtime: (serenity::Context, String),
    channel: ChannelId,
    reservation: router::HeadlessTurnReservation,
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
        self.reservation = self.reservation.preserving_prompt_whitespace();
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
        let reservation = router::reserve_headless_turn().http_start().for_input(
            channel,
            source.as_deref(),
            metadata.as_ref(),
        );
        if adk_runtime::services::remote_agent_mailbox::local_input_excluded(
            shared.pg_pool.as_ref(),
            channel.get(),
            reservation.user_msg_id().get(),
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
            channel,
            reservation,
            thread,
            channel_name_hint,
            source,
            metadata,
        })
    }

    pub(crate) fn turn_id(&self) -> String {
        self.reservation.turn_id(self.channel)
    }

    pub(crate) async fn hold(&self) -> Option<crate::domain::human_input::ExternalHold> {
        let channel = self.channel;
        let snapshot = self.shared.mailbox(channel).try_snapshot().await;
        if snapshot.map_or(true, |s| s.holds_input()) {
            return Some(crate::domain::human_input::ExternalHold::Busy);
        }
        self.reservation.hold(&self.shared, channel).await
    }

    pub(crate) async fn previous(
        &self,
        pool: &sqlx::PgPool,
        origin: &str,
    ) -> Result<Option<(String, &'static str)>, String> {
        use crate::services::agents::input_result::{InputResult, OriginChannel, lookup};
        use crate::services::discord::queue_io::input_owner::{admission, origin::InputOrigin};
        let channel = self.channel;
        let provider = &self.shared.provider;
        let message = self.reservation.user_msg_id();
        let turn = self.turn_id();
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
        if snapshot.v2_queue.is_some() {
            use crate::services::turn_orchestrator::queued_head::v2_types::InputLocation;
            match mailbox.v2_input_location(message.get()).await? {
                InputLocation::Queued | InputLocation::Held => return Ok(Some((turn, "queued"))),
                InputLocation::Unobserved | InputLocation::Left => {}
            }
        }
        if snapshot.active_user_message_id == Some(message)
            || snapshot.active_absorbed_source_ids.contains(&message)
        {
            return Ok(Some((turn, "started")));
        }
        if crate::services::turn_orchestrator::read_channel_queue(
            provider,
            &self.shared.token_hash,
            channel,
        )?
        .is_some_and(|snapshot| snapshot.held_sources().owed.contains(&message.get()))
        {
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
        if crate::services::session_host::surface_policy::uses_relay(provider, channel.get())
            && crate::services::agy_acp::steering::owns_message(pool, channel.get(), message.get())
                .await
                .map_err(|error| error.to_string())?
        {
            return Ok(Some((turn, "injected")));
        }
        Ok(None)
    }

    pub(crate) async fn clear(&self, actor: &str) -> Result<(), String> {
        let channel = self.channel;
        let outcome = crate::db::session_transcripts::without_context_restore(
            channel.to_string(),
            HealthRegistry::clear_resolved_target(
                &self.runtime.0.http,
                &self.shared,
                channel,
                actor,
                "turn/start:new_session".into(),
                None,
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
        self.start_with_runtime(prompt).await
    }

    async fn start_with_runtime(
        self,
        prompt: String,
    ) -> Result<router::HeadlessTurnStartOutcome, router::HeadlessTurnStartError> {
        let expected_turn_id = self.turn_id();
        let is_thread = self.thread.is_some();
        let hint = self
            .thread
            .and_then(|thread| thread.start_name)
            .or(self.channel_name_hint);
        let (ctx, token) = &self.runtime;
        let outcome = router::start_reserved_headless_turn_with_owner(
            ctx,
            self.channel,
            &prompt,
            self.source.as_deref().unwrap_or("system"),
            crate::domain::ids::UserId::new(1),
            &self.shared,
            token,
            self.source.as_deref(),
            self.metadata,
            hint,
            is_thread.then_some(false),
            self.reservation,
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

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::agy_acp::{relay::output::RecordedPrompt, steering};
use crate::services::chat::agy_delivery::{
    Effect, Entry, EntryPlace, Projection, QueueEvidence, SteeredInputs, TranscriptMetadata,
    TranscriptSource, TurnLease,
};
use crate::services::chat::finish::execution_context::ExecutionContext;
use crate::services::chat::runtime_store::channel_prefs::settle_move;
use crate::services::chat::{
    SharedData, mailbox_finish, marks, official_range, previous_provider_session,
    saturating_decrement_global_active, schedule_deferred_idle_queue_kickoff,
};
use crate::services::tui_o::cutover::with_boot_channels;
use crate::services::turn_orchestrator::{
    PendingQueueItem, QueuePersistenceContext, pending_queue_item_to_intervention,
};

pub struct AgyProjection(pub Arc<SharedData>);

pub fn save_steering(
    channel: ChannelId,
    frame: &str,
    input: &crate::services::turn_orchestrator::Intervention,
) -> Option<String> {
    let item = input.pending_queue_item(channel, None, false);
    serde_json::to_string(&(frame, item)).ok()
}

fn original(saved: String) -> (String, Option<PendingQueueItem>) {
    match serde_json::from_str::<(String, PendingQueueItem)>(&saved) {
        Ok((frame, input)) => (frame, Some(input)),
        Err(_) => (saved, None),
    }
}

impl AgyProjection {
    async fn returnable_inputs(
        &self,
        prompt: &RecordedPrompt,
        sent: &BTreeMap<u64, String>,
    ) -> Option<BTreeSet<u64>> {
        let stopped = prompt.user_stopped();
        let accepted_ms = prompt.accepted_ms?;
        let (provider, id) = (self.0.provider.clone(), prompt.conversation.to_string());
        let channel = prompt.ownership().0.destination.get();
        let (opening, sent) = (prompt.text.clone(), sent.clone());
        let read = tokio::task::spawn_blocking(move || {
            let find = previous_provider_session::channel_transcript;
            let path = find(&provider, channel, &id, None)?;
            let turn = (accepted_ms, opening.as_str());
            crate::services::codex_tui::busy_inject::returnable_inputs(&path, turn, &sent, stopped)
        });
        read.await.ok()?
    }

    async fn give_back(
        &self,
        pool: &sqlx::PgPool,
        prompt: &RecordedPrompt,
        message: u64,
        saved: String,
    ) -> Result<bool, String> {
        use crate::services::chat::queue::input_owner::ingress::{Arrival, enqueue_ordered};
        let (key, execution) = prompt.ownership();
        let (framed, saved) = original(saved);
        use crate::services::chat::mailbox_ops::soft_input;
        use crate::services::chat::runtime_store::dispatched;
        use crate::services::turn_orchestrator::EnqueueRefusalReason::{
            ClaimedSinceObservation, SourceIdAlreadyQueued, SupersededByClear,
        };
        use crate::services::turn_orchestrator::queued_head::v2_types::InputLocation;
        let shared = &self.0;
        let (provider, channel) = (&shared.provider, ChannelId::from(key.destination));
        let id = message.into();
        let input = if let Some(item) = saved {
            if item.message_id != message || item.channel_id != Some(channel.get()) {
                return Ok(false);
            }
            pending_queue_item_to_intervention(item, std::time::SystemTime::now(), Instant::now())
        } else {
            let Some((author, body)) =
                crate::services::tui_input::human_frame::author_and_body(&framed)
            else {
                return Ok(false);
            };
            let mut input = soft_input(id, author.into(), body.into(), None, Some("discord"), None);
            input.author_is_bot = shared
                .settings
                .read()
                .await
                .allowed_bot_ids
                .contains(&author.get());
            input
        };
        let discord = crate::domain::human_input::is_discord_key(message);
        if discord {
            dispatched::return_to_queue(provider, channel, id)?;
        }
        let resumed = prompt.user_stopped() && !prompt.declined.contains_key(&message);
        let arrival = Arrival::Returned(resumed.then_some(key.id.get()));
        let leaving =
            shared.mailbox(channel).v2_input_location(message).await? == InputLocation::Queued;
        let outcome = enqueue_ordered(shared, provider, channel, &input, arrival, &mut None)
            .await
            .ok_or("input owner unavailable")?;
        if let Some(error) = outcome.persistence_error {
            return Err(error);
        }
        match outcome.refusal_reason {
            Some(ClaimedSinceObservation) if leaving => {
                return Err("joined input is still leaving the queue".into());
            }
            None | Some(SourceIdAlreadyQueued | ClaimedSinceObservation) => (),
            Some(SupersededByClear) => return Ok(false),
            Some(refused) => return Err(refused.as_str().into()),
        }
        if !discord {
            dispatched::return_to_queue(provider, channel, id)?;
        }
        let retracted = steering::retract(pool, key, execution, message).await;
        retracted.map(|_| true).map_err(|error| error.to_string())
    }

    pub async fn note_released(&self, lease: TurnLease) {
        let shared = &self.0;
        let channel = ChannelId::from(lease.key.destination);
        let id = lease.key.id.get();
        if !crate::services::tui_o::cutover::owns_output(channel.get())
            && crate::domain::human_input::is_real_discord_message_id_value(id)
        {
            marks::note_intake_turn_cleared(
                shared,
                channel,
                lease.key.id.into(),
                shared.restart.current_generation,
                "agy_recorded_release",
            )
            .await;
        }
    }
}

async fn completed_turn(
    pool: &sqlx::PgPool,
    (provider, token_hash): (&ProviderKind, &str),
    lease: TurnLease,
    execution: uuid::Uuid,
    source: &TranscriptSource,
) -> ExecutionContext {
    let channel = lease.key.destination.get();
    let workspace = sqlx::query_scalar::<_, Option<String>>(
        "SELECT cwd FROM sessions
          WHERE provider=$4 AND identity_kind='discord_channel'
            AND channel_id=$1 AND discord_token_hash=$2
            AND hosted_execution->>'execution_nonce'=$3",
    )
    .bind(channel.to_string())
    .bind(token_hash)
    .bind(execution.simple().to_string())
    .bind(provider.as_str())
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|error| {
        tracing::warn!(channel, %error, "agy completion workspace unavailable");
        None
    });
    let id = lease.key.id.get();
    ExecutionContext {
        session_key: Some(source.session_key.clone()),
        channel_name: source.channel_name.clone(),
        worktree_path: workspace.flatten(),
        followup_reply_context: source.prompt_context.clone(),
        ..ExecutionContext::new(provider.clone(), channel, 0, id, source.user_text.clone())
    }
}

impl Projection for AgyProjection {
    async fn resume_turn(
        &self,
        lease: TurnLease,
        cancel: Arc<crate::services::provider::CancelToken>,
    ) -> bool {
        use crate::domain::ids::UserId;
        use crate::services::chat::{
            bot_runtime::increment_global_active, mailbox_finish::mailbox_clear_recovery_marker,
        };
        let shared = &self.0;
        let owner = UserId::new(shared.settings.read().await.owner_user_id.unwrap_or(1));
        let channel = ChannelId::from(lease.key.destination);
        let id = Some(lease.key.id.into());
        let kickoff = shared
            .mailboxes
            .with_current_mailbox(channel, |mailbox| async move {
                mailbox.recovery_kickoff(cancel, owner, id).await
            })
            .await;
        if kickoff.activated_turn() {
            increment_global_active(shared, "agy_restarted_turn");
            mailbox_clear_recovery_marker(shared, channel).await;
        }
        kickoff.activated_turn()
    }

    #[cfg(unix)]
    fn progressed(&self, channel: u64) {
        crate::services::chat::finish::live_turn::changed(&self.0, channel);
    }

    fn usage_pool(&self) -> Option<&sqlx::PgPool> {
        self.0.pg_pool.as_ref()
    }

    async fn enter_conversation(
        &self,
        record: &HostedExecution,
        conversation: &str,
        place: EntryPlace<'_>,
        entry: Entry,
    ) -> Result<(), String> {
        let provider = &self.0.provider;
        if !provider.supports_tui_hosting() {
            return Ok(());
        }
        let pool = self
            .0
            .pg_pool
            .as_ref()
            .ok_or("channel mode pool is missing")?;
        let channel = record.owner.channel_id.parse::<u64>();
        let channel = channel.map_err(|error| error.to_string())?;
        let at = (provider, channel);
        official_range::enter(pool, at, conversation, place, entry).await
    }

    async fn holds_conversation(
        &self,
        record: &HostedExecution,
        conversation: &str,
        place: EntryPlace<'_>,
    ) -> Result<bool, String> {
        let provider = &self.0.provider;
        if !provider.supports_tui_hosting() {
            return Ok(true);
        }
        let channel = record.owner.channel_id.parse::<u64>();
        let channel = channel.map_err(|error| error.to_string())?;
        official_range::holds((provider, channel), conversation, place).await
    }

    async fn conversation_ready(&self, record: &HostedExecution) -> Result<(), String> {
        use crate::services::session_host::thread_host::{Mode, switching_to};
        let channel = record.owner.channel_id.parse::<u64>();
        let channel = channel.map_err(|error| error.to_string())?;
        let here = record.location.as_ref().map(|at| at.host.as_str());
        let recorded = self.0.provider.supports_tui_hosting() || record.is_recorded();
        if !recorded && let Some(io) = self.0.turn_io(ChannelId::new(channel)) {
            (io.replay.wake)(&self.0, channel);
        }
        let arrived = switching_to(channel, Mode::running(recorded));
        match (arrived, self.0.pg_pool.as_ref()) {
            (Some(host), Some(pool)) if here == Some(host.as_str()) => {
                settle_move(pool, channel, Some(host.as_str())).await
            }
            _ => Ok(()),
        }
    }

    async fn wait_for_login(&self, lease: TurnLease, until: u64) -> Result<Option<bool>, String> {
        self.0
            .mailbox(lease.key.destination.into())
            .v2_request(move |slot| {
                slot.as_mut()
                    .map_or(Ok(None), |q| q.wait_for_login(lease.key.id.get(), until))
            })
            .await
    }

    async fn steering(&self, prompt: &RecordedPrompt) -> Result<SteeredInputs, String> {
        let ((key, execution), completed) = (prompt.ownership(), prompt.completed());
        let pool = self.0.pg_pool.as_ref();
        let pool = pool.ok_or("agy steering pool is missing")?;
        let members: BTreeMap<_, _> = steering::screen_inputs(pool, key, execution)
            .await
            .map_err(|error| error.to_string())?
            .into_iter()
            .collect();
        let stopped = prompt.user_stopped();
        let candidates = if (completed || stopped) && !prompt.unproven.is_empty() {
            self.returnable_inputs(prompt, &prompt.unproven).await
        } else {
            None
        };
        let mut unread = false;
        let mut joined = BTreeSet::new();
        let mut refused = false;
        for (message, saved) in members {
            let codex = prompt.unproven.contains_key(&message);
            let eligible = !codex
                || candidates
                    .as_ref()
                    .is_some_and(|ids| ids.contains(&message));
            let resume = stopped && prompt.stopped_inputs.contains(&message);
            let missing = completed && codex && eligible;
            let returned = prompt.declined.contains_key(&message)
                || message != key.id.get() && eligible && (missing || resume);
            let seen = codex || prompt.steered.contains(&message);
            if saved == steering::LANE_INPUT
                && message >= crate::domain::human_input::SYNTHETIC_KEY_BASE
                && (!seen
                    || returned
                    || prompt.permission_timeout() && prompt.stopped_inputs.contains(&message))
            {
                steering::retract(pool, key, execution, message)
                    .await
                    .map_err(|e| e.to_string())?;
                continue;
            }
            if returned && self.give_back(pool, prompt, message, saved).await? {
                continue;
            }
            unread |= completed && codex && (candidates.is_none() || missing);
            if seen {
                joined.insert(message);
            } else {
                refused = true;
            }
        }
        unread |= !completed && !joined.is_empty() && self.0.provider != ProviderKind::Antigravity;
        Ok(SteeredInputs {
            joined,
            refused,
            unread,
        })
    }

    async fn confirm_delivery(
        &self,
        lease: TurnLease,
        (execution, inputs, source): (uuid::Uuid, &[String], Option<&TranscriptSource>),
        outcome: crate::db::turns::TerminalOutcome,
        body: Option<&str>,
        (steered, fingerprint): (&[u64], [u8; 32]),
        (usage, metadata): (
            Option<crate::db::turns::TurnTokenUsage>,
            TranscriptMetadata<'_>,
        ),
    ) -> Result<(), String> {
        use crate::db::session_agent_resolution::{SessionAgentEvidence, resolve_session_agent_pg};
        use crate::db::session_transcripts::{
            NativeTranscriptWrite, PersistSessionTranscript, capture_native_transcript_revision,
            discord_message_started_at_millis, persist_native_completion_cas_tx,
        };
        use crate::domain::ids::MessageId;
        use crate::services::chat::finish::terminal_handler::writer_completion::{
            measure_completion, note_last_turn, record_completion, record_effects, turn_role,
        };
        let channel = lease.key.destination.get();
        let id = lease.key.id.get();
        let provider = self.0.provider.as_str();
        let pool = self
            .0
            .pg_pool
            .as_ref()
            .ok_or("agy completion pool is missing")?;
        let (session_key, logical, started) = if let Some(source) = source {
            (
                Some(source.session_key.clone()),
                source.logical_channel,
                Some(source.started_at.clone()),
            )
        } else {
            let session_key: Option<String> = sqlx::query_scalar(
                "SELECT session_key FROM sessions
              WHERE provider=$3 AND identity_kind='discord_channel'
                AND channel_id=$1 AND discord_token_hash=$2",
            )
            .bind(channel.to_string())
            .bind(&self.0.token_hash)
            .bind(provider)
            .fetch_optional(pool)
            .await
            .map_err(|error| error.to_string())?;
            let logical = with_boot_channels(|boot| boot?.relay_target(channel))
                .map_or(channel, |target| target.logical_channel());
            let started = crate::services::tui_input::input_key::is_discord_key(id)
                .then(|| {
                    chrono::DateTime::from_timestamp_millis(((id >> 22) + 1_420_070_400_000) as i64)
                })
                .flatten()
                .map(|instant| instant.to_rfc3339());
            (session_key, logical, started)
        };
        crate::services::agents::delegation::progress(
            pool,
            inputs,
            channel,
            "",
            !steered.is_empty(),
            metadata.answer,
        )
        .await;
        let confirmed_at = chrono::Utc::now();
        let started = started.unwrap_or_else(|| confirmed_at.to_rfc3339());
        let logical = logical.to_string();
        let channel_text = channel.to_string();
        let turn = crate::db::turns::discord_turn_id(channel, id);
        let stopped = outcome == crate::db::turns::TerminalOutcome::Cancelled;
        let answered_inputs = metadata.answered_inputs;
        let events = metadata.events(provider, outcome, body);
        let sourced = match source {
            Some(row) => {
                let name = row.channel_name.as_deref();
                let key = Some(row.session_key.as_str());
                Some((
                    row,
                    turn_role(Some(pool), ChannelId::new(channel), name, key).await,
                ))
            }
            None => None,
        };
        let agent_id = sourced.as_ref().and_then(|(_, role)| role.agent_id.clone());
        let transcript_agent = match &sourced {
            Some((row, role)) if events.is_some() => {
                resolve_session_agent_pg(
                    pool,
                    SessionAgentEvidence {
                        explicit_agent_id: role.agent_id.as_deref(),
                        session_key: Some(row.session_key.as_str()),
                        ..Default::default()
                    },
                )
                .await
            }
            _ => None,
        };
        let receipt = crate::db::turns::TurnReceipt {
            turn_id: &turn,
            channel_id: &logical,
            agent_id: agent_id.as_deref(),
            provider,
            session_key: session_key.as_deref(),
            started_at: Some(&started),
            consumed_origin_ids: &crate::db::turns::recorded_origins(
                &turn,
                inputs,
                source.is_some_and(|source| source.person_wrote),
            ),
            outcome,
            confirmed_at,
        };
        let resumed = source
            .filter(|_| stopped && answered_inputs.binary_search(&id).is_err())
            .map_or(&[][..], |s| s.resumed.as_slice());
        if !resumed.is_empty()
            || !steered.is_empty()
                && (stopped || outcome == crate::db::turns::TerminalOutcome::Failed)
        {
            use crate::services::chat::queue::retained_notice::{ResendInput, excerpt};
            use crate::services::tui_input::human_frame::author_and_body;
            let originals = steering::screen_inputs(pool, lease.key, execution)
                .await
                .map_err(|error| error.to_string())?;
            let mut failure = None;
            let joined = originals.into_iter().filter(|(message, _)| {
                steered.contains(message) && answered_inputs.binary_search(message).is_err()
            });
            for (message, saved) in joined.chain(resumed.iter().cloned()) {
                let (original, _) = original(saved);
                let (body, input) = if let Some((author, text)) = author_and_body(&original) {
                    let bot = self
                        .0
                        .settings
                        .read()
                        .await
                        .allowed_bot_ids
                        .contains(&author.get());
                    let input = if bot {
                        None
                    } else if text.trim().is_empty() {
                        Some(ResendInput::Discord)
                    } else {
                        Some(ResendInput::Text(text.to_owned()))
                    };
                    (text, input)
                } else {
                    (original.as_str(), Some(ResendInput::Discord))
                };
                if let Err(error) = self
                    .0
                    .unanswered_notice(
                        ChannelId::new(channel),
                        message,
                        excerpt(body),
                        input,
                        false,
                    )
                    .await
                {
                    failure.get_or_insert(error);
                }
            }
            if let Some(error) = failure {
                return Err(error);
            }
        }
        let messages = std::iter::once(id)
            .chain(steered.iter().copied())
            .filter(|id| {
                (self.0.provider != ProviderKind::Antigravity
                    || stopped
                    || outcome == crate::db::turns::TerminalOutcome::Completed)
                    && crate::domain::human_input::is_real_discord_message_id_value(*id)
            })
            .collect();
        let delivery = crate::services::turn_orchestrator::native_settlement::Delivery {
            channel,
            primary: id,
            execution: execution.to_string(),
            evidence: format!("{}:{fingerprint:?}", lease.key.nonce),
            messages,
            stopped,
        };
        #[cfg(unix)]
        let owners =
            (self.0.restart.native_channel_owners.get()).ok_or("native delivery owner missing")?;
        #[cfg(unix)]
        let (owner, awaits_receipt) = owners.import_delivery(&self.0, &delivery).await?;
        for &message in &delivery.messages {
            if message != id {
                use crate::services::chat::runtime_store::dispatched::record_joined;
                record_joined(&self.0.provider, channel, message)?;
                self.0
                    .turn_view_reconciler
                    .confirm_joined(&self.0, channel, message)
                    .await;
            }
        }
        let completed = match sourced {
            Some((row, role)) => {
                let scope = (&self.0.provider, self.0.token_hash.as_str());
                let ended = completed_turn(pool, scope, lease, execution, row).await;
                Some((ended, role))
            }
            None => None,
        };
        let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
        steering::input_fence(&mut tx, &channel_text)
            .await
            .map_err(|error| error.to_string())?;
        if let Some(row) = source
            && let Some(events) = &events
        {
            let expected = capture_native_transcript_revision(&mut *tx, &turn, &channel_text)
                .await
                .map_err(|error| error.to_string())?;
            let steered_frames: BTreeMap<u64, String> = if !steered.is_empty() {
                steering::screen_inputs(&mut *tx, lease.key, execution)
                    .await
                    .map_err(|error| error.to_string())?
                    .into_iter()
                    .filter(|(message, saved)| {
                        steered.contains(message) && saved.as_str() != steering::LANE_INPUT
                    })
                    .map(|(message, saved)| (message, original(saved).0))
                    .collect()
            } else {
                BTreeMap::new()
            };
            let user_message = if !steered_frames.is_empty() {
                super::live::transcript_user_message(
                    &row.user_text,
                    steered_frames.values().map(String::as_str),
                )
            } else if !steered.is_empty() {
                sqlx::query_scalar::<_, String>(
                    "SELECT user_message FROM transcript_records WHERE turn_id = $1 AND channel_id = $2",
                )
                .bind(&turn)
                .bind(&channel_text)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|error| error.to_string())?
                .unwrap_or_else(|| row.user_text.clone())
            } else {
                row.user_text.clone()
            };
            let stored = persist_native_completion_cas_tx(
                &mut tx,
                PersistSessionTranscript {
                    turn_id: &turn,
                    session_key: Some(&row.session_key),
                    channel_id: Some(&channel_text),
                    agent_id: transcript_agent.as_deref(),
                    provider: Some(provider),
                    user_message: &user_message,
                    assistant_message: body.unwrap_or_default(),
                    events,
                    duration_ms: None,
                    turn_started_at_millis: discord_message_started_at_millis(Some(
                        MessageId::new(id),
                    )),
                },
                &[],
                row.channel_context,
                &expected,
            )
            .await
            .map_err(|error| error.to_string())?;
            if stored != NativeTranscriptWrite::Committed {
                return Err("agy completion transcript was not stored".into());
            }
        }
        steering::delivered(&mut tx, lease.key, execution, &receipt, usage)
            .await
            .map_err(|error| error.to_string())?;
        let (mut measured, mut recorded) = (None, None);
        if let Some((ended, role)) = &completed {
            if !stopped {
                measured = crate::db::turns::measure_turn_receipt(&mut tx, &receipt)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            if let Some(measured) = measured.filter(|measured| measured.first) {
                let finished = (outcome, measured.duration_ms);
                recorded = Some(
                    record_completion(&mut tx, &self.0.provider, ended, role, finished).await?,
                );
            }
        }
        tx.commit().await.map_err(|error| error.to_string())?;
        #[cfg(unix)]
        if events.is_none()
            && let Some((ended, _)) = &completed
        {
            use crate::services::chat::finish::live_turn::notify;
            use crate::services::chat::finish::terminal_handler::writer_completion::live_agent;
            let (name, key) = (ended.channel_name.as_deref(), ended.session_key.as_deref());
            let agent = live_agent(Some(pool), channel, name, key).await;
            notify(pool, channel, ("deleted", &turn, agent.as_deref())).await;
        }
        crate::db::agents::visible(
            pool,
            channel,
            provider,
            &delivery.messages.iter().copied().collect::<Vec<_>>(),
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        if let Some(recorded) = recorded {
            recorded.show();
        }
        if let Some(measured) = measured {
            note_last_turn(&self.0, measured.finished_at);
        }
        #[cfg(windows)]
        let settled = {
            use crate::services::chat::marks::TurnViewState;
            let state = match delivery.stopped {
                true => TurnViewState::Stopped,
                false => TurnViewState::Completed,
            };
            let view = &self.0.turn_view_reconciler;
            for &message in &delivery.messages {
                let at = (ChannelId::new(channel), MessageId::new(message));
                view.native_marker(&self.0, at.0, at.1, state).await;
            }
            Ok(())
        };
        #[cfg(unix)]
        let settled = owner
            .receipt_committed(&self.0, awaits_receipt.then_some(delivery))
            .await;
        if let Some((ended, role)) = completed {
            let memory = Box::pin(record_effects(
                &self.0,
                &ended,
                &role,
                None,
                body.unwrap_or_default().to_owned(),
                events.as_deref().unwrap_or_default(),
            ))
            .await;
            if let Some(measured) = measured {
                let tokens = (usage.unwrap_or_default(), memory);
                measure_completion(&self.0, &ended, tokens, measured);
            }
        }
        settled
    }

    async fn apply(&self, lease: TurnLease, effect: Effect) -> Result<(), String> {
        let shared = &self.0;
        let channel = ChannelId::from(lease.key.destination);
        let id = lease.key.id.get();
        let nonce = lease.key.nonce.to_string();
        match effect {
            Effect::SettleSession(execution, usage) => {
                let pool = shared
                    .pg_pool
                    .as_ref()
                    .ok_or("agy completion pool is missing")?;
                lease
                    .settle_session(pool, &shared.token_hash, execution, usage)
                    .await
            }
            Effect::ReleaseLease => {
                let cutoff = Instant::now();
                let Some(mailbox) = shared.mailboxes.peek(channel) else {
                    return Ok(());
                };
                let snapshot = mailbox.snapshot().await;
                if snapshot.active_user_message_id.map(|id| id.get()) != Some(id)
                    || snapshot.active_turn_nonce.as_deref() != Some(&nonce)
                    || snapshot.cancel_token.is_none()
                {
                    return Ok(());
                }
                let released = mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
                    shared, &shared.provider, channel, lease.key.id.into(), Some(nonce.clone()), cutoff,
                    snapshot.cancel_token,
                ).await;
                if released.removed_token.is_none() || released.persistence_error.is_some() {
                    return Err("agy mailbox release did not confirm the turn".into());
                }
                saturating_decrement_global_active(shared);
                if let Some(io) = shared.turn_io(channel) {
                    (io.replay.wake)(shared, channel.get());
                }
                let projection = AgyProjection(shared.clone());
                tokio::spawn(async move {
                    projection.note_released(lease).await;
                });
                Ok(())
            }
        }
    }

    async fn wake_queue(&self, lease: TurnLease) -> Result<QueueEvidence, String> {
        let shared = &self.0;
        let provider = &shared.provider;
        let channel = ChannelId::from(lease.key.destination);
        if lease.key.discord_message().is_some() {
            super::autonomous::signal_screen(channel.get(), true);
        }
        let switched = shared
            .transfer_waiting(channel)
            .await
            .map_err(|e| e.to_string())?;
        let (mailbox, adopted) = crate::services::chat::queue::waiting_inputs::adopt_waiting_queue(
            shared, provider, channel,
        )
        .await?;
        let persistence = QueuePersistenceContext::new(provider, &shared.token_hash, None);
        let evidence = mailbox.agy_queue_evidence(persistence).await;
        if adopted && (!switched || !matches!(evidence, Ok(QueueEvidence::CheckedEmpty))) {
            schedule_deferred_idle_queue_kickoff(
                shared.clone(),
                provider.clone(),
                channel,
                "agy_done",
            );
        }
        evidence
    }
}

pub fn execution_of(channel: u64, provider: &str) -> Option<(String, i64)> {
    let permit = with_boot_channels(|boot| boot?.execution_for(channel, provider)?.permit.ok())?;
    Some((permit.executor.clone(), permit.generation))
}

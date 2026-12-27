#[cfg(unix)]
pub mod recovery;
use std::num::NonZeroU64;

use super::{DiscordPort, GatewayPort, PostOutcome, confirm, serenity};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::writer::agy_delivery::{
    Evidence, Piece, Post, Transport, hash, hash_echo,
};
use adk_runtime::services::discord_http::admitted;
use serenity::{
    Channel, ChannelId, ChannelType, CreateMessage, GetMessages, Nonce, Permissions, UserId,
};

#[derive(Clone)]
pub(super) struct Correlation {
    nonce: String,
    echo_hash: [u8; 32],
}

impl From<&Piece> for Correlation {
    fn from(piece: &Piece) -> Self {
        Self {
            nonce: piece.nonce.clone(),
            echo_hash: hash_echo(&piece.payload),
        }
    }
}

impl Correlation {
    pub(super) fn attach(&self, message: CreateMessage) -> CreateMessage {
        message
            .nonce(Nonce::String(self.nonce.clone()))
            .enforce_nonce(true)
    }

    pub(super) fn matches(&self, message: &serenity::Message, channel: u64, bot: u64) -> bool {
        message
            .nonce
            .as_ref()
            .is_none_or(|nonce| matches!(nonce, Nonce::String(sent) if *sent == self.nonce))
            && Self::matches_content(message, channel, bot, self.echo_hash)
    }

    fn matches_content(
        message: &serenity::Message,
        channel: u64,
        bot: u64,
        echo_hash: [u8; 32],
    ) -> bool {
        message.channel_id.get() == channel
            && message.author.id.get() == bot
            && hash_echo(&message.content) == echo_hash
    }
}

fn evidence(message: serenity::Message) -> Evidence {
    Evidence {
        id: message.id.into(),
        channel: message.channel_id.get(),
        bot: message.author.id.get(),
        content: message.content,
    }
}

fn post_result(outcome: PostOutcome, action: &str) -> Post {
    match outcome {
        PostOutcome::Created(message) => NonZeroU64::new(message.id).map_or_else(
            || Post::Unknown("missing Discord message ID".into()),
            Post::Created,
        ),
        PostOutcome::Refused(status) => {
            Post::NotSent(format!("agy Discord {action} refused ({status})"))
        }
        PostOutcome::Withheld(reason) | PostOutcome::NotSent(reason, _) => Post::NotSent(reason),
        PostOutcome::Uncertain(reason) => Post::Unknown(reason),
    }
}

impl Transport for GatewayPort {
    fn alarm_router(&self) -> Option<crate::services::tui_o::alarm::AlarmRouter> {
        use crate::services::tui_o::{alarm::AlarmRouter, channel_policy::tui_o_of};
        let scope = self.owner.as_ref()?;
        let config = crate::config_live_reload::current();
        Some(AlarmRouter::for_process(
            config.as_ref().map(|config| tui_o_of(config)),
            Some(scope.pool.clone()),
        ))
    }

    fn bot(&self) -> Option<NonZeroU64> {
        NonZeroU64::new(self.bot_id)
    }

    async fn post(&self, channel: u64, piece: &Piece) -> Post {
        if self
            .owner
            .as_ref()
            .is_some_and(|scope| scope.provider != ProviderKind::Antigravity.as_str())
            || piece.payload_hash != hash(&piece.payload)
        {
            return Post::NotSent("agy output scope or payload hash changed".into());
        }
        if let Some((filename, bytes)) = &piece.attachment {
            let outcome = self
                .post_unit_attachment(
                    channel,
                    piece.payload.clone(),
                    piece.output_origin.clone(),
                    bytes.clone(),
                    filename.clone(),
                )
                .await;
            return post_result(outcome, "attachment");
        }
        let port = Self {
            agy_correlation: Some(Correlation::from(piece)),
            preview_source: (!piece.source.is_empty()).then(|| {
                ChannelId::new(
                    crate::services::tui_o::cutover::intake_route::agy_parent(channel)
                        .unwrap_or(channel),
                )
            }),
            reply_to: piece.reply_to,
            ..self.clone()
        };
        let result = port
            .post_origin(channel, piece.payload.clone(), piece.output_origin.clone())
            .await;
        post_result(result, "POST")
    }

    async fn history_before(
        &self,
        channel: u64,
        before: Option<NonZeroU64>,
    ) -> Result<Vec<Evidence>, String> {
        let mut page = GetMessages::new().limit(confirm::HISTORY_PAGE as u8);
        if let Some(before) = before {
            page = page.before(before);
        }
        let messages = admitted(ChannelId::new(channel).messages(&*self.http, page))
            .await
            .map_err(|error| error.to_string())?;
        Ok(messages.into_iter().map(evidence).collect())
    }

    async fn check_history_access(&self, channel: u64) -> Result<(), String> {
        let http = &*self.http;
        let mut channel = match admitted(http.get_channel(ChannelId::new(channel)))
            .await
            .map_err(|error| error.to_string())?
        {
            Channel::Private(_) => return Ok(()),
            Channel::Guild(channel) => channel,
            _ => return Err("agy history permission is unknown for this channel".into()),
        };
        if matches!(
            channel.kind,
            ChannelType::NewsThread | ChannelType::PublicThread | ChannelType::PrivateThread
        ) {
            let parent = channel.parent_id.ok_or("agy thread has no parent")?;
            channel = admitted(http.get_channel(parent))
                .await
                .map_err(|error| error.to_string())?
                .guild()
                .ok_or("agy thread parent is not a guild channel")?;
        }
        let guild = admitted(http.get_guild(channel.guild_id))
            .await
            .map_err(|error| error.to_string())?;
        let member = admitted(http.get_member(channel.guild_id, UserId::new(self.bot_id)))
            .await
            .map_err(|error| error.to_string())?;
        if !guild
            .user_permissions_in(&channel, &member)
            .contains(Permissions::VIEW_CHANNEL | Permissions::READ_MESSAGE_HISTORY)
        {
            return Err("agy empty history lacks read permission".into());
        }
        Ok(())
    }
}

#[cfg(unix)]
impl crate::services::tui_o::writer::agy_delivery::LiveTransport for GatewayPort {
    async fn activity(&self, channel: u64, id: NonZeroU64) -> Result<Option<Evidence>, String> {
        use super::http_status;
        match admitted(self.http.get_message(ChannelId::new(channel), id.into())).await {
            Ok(message) => Ok(Some(evidence(message))),
            Err(error) if http_status(&error) == Some(404) => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    async fn edit_activity(
        &self,
        channel: u64,
        id: NonZeroU64,
        previous: &Piece,
        next: &Piece,
    ) -> Post {
        use super::{http_status, owner_guarded, refusal, seen};
        if self
            .owner
            .as_ref()
            .is_some_and(|scope| scope.provider != ProviderKind::Antigravity.as_str())
            || next.nonce != previous.nonce
            || hash(&next.payload) != next.payload_hash
        {
            return Post::NotSent("agy activity scope or nonce changed".into());
        }
        let echo_hash = hash_echo(&next.payload);
        let http = self.http.clone();
        let payload = next.payload.clone();
        let bot = self.bot_id;
        let request = async move {
            let edit = serenity::EditMessage::new()
                .content(payload)
                .allowed_mentions(serenity::CreateAllowedMentions::new());
            match crate::services::discord::http::dispatch_channel_edit(
                &http,
                ChannelId::new(channel),
                id.into(),
                edit,
            )
            .await
            {
                Ok(message)
                    if NonZeroU64::from(message.id) == id
                        && Correlation::matches_content(&message, channel, bot, echo_hash) =>
                {
                    PostOutcome::Created(seen(message))
                }
                Ok(_) => PostOutcome::Uncertain("agy activity edit response did not match".into()),
                Err(error) => refusal(http_status(&error)).map_or_else(
                    || PostOutcome::Uncertain(error.to_string()),
                    PostOutcome::Refused,
                ),
            }
        };
        let result = owner_guarded(
            self.owner.clone(),
            channel,
            next.payload.clone(),
            next.output_origin.clone(),
            request,
        )
        .await;
        post_result(result, "activity edit")
    }
}

#[cfg(any(unix, test, feature = "test-support"))]
pub use projection::AgyProjection;

#[cfg(any(unix, test, feature = "test-support"))]
pub mod projection {
    use std::sync::Arc;
    use std::time::Instant;

    use super::serenity::ChannelId;
    #[cfg(unix)]
    use crate::services::discord::turn_finalizer::execution_context::ExecutionContext;
    use crate::services::discord::{self, SharedData};
    use crate::services::provider::ProviderKind;
    use crate::services::tui_o::writer::agy_delivery::{
        Effect, Projection, QueueEvidence, TurnLease,
    };
    #[cfg(unix)]
    use crate::services::tui_o::writer::agy_delivery::{TranscriptMetadata, TranscriptSource};
    use crate::services::turn_orchestrator::QueuePersistenceContext;

    pub struct AgyProjection(pub Arc<SharedData>);

    impl AgyProjection {
        pub async fn note_released(&self, lease: TurnLease) {
            let shared = &self.0;
            let channel = ChannelId::from(lease.key.destination);
            let id = lease.key.id.get();
            if !crate::services::tui_o::cutover::owns_output(channel.get())
                && discord::reaction_lifecycle::is_real_discord_message_id_value(id)
            {
                discord::turn_view_reconciler::note_intake_turn_cleared_via_shared(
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

    #[cfg(unix)]
    async fn completed_turn(
        pool: &sqlx::PgPool,
        token_hash: &str,
        lease: TurnLease,
        execution: uuid::Uuid,
        source: &TranscriptSource,
    ) -> ExecutionContext {
        let channel = lease.key.destination.get();
        let provider = ProviderKind::Antigravity;
        let workspace = sqlx::query_scalar::<_, Option<String>>(
            "SELECT cwd FROM sessions
              WHERE provider='antigravity' AND identity_kind='discord_channel'
                AND channel_id=$1 AND discord_token_hash=$2
                AND hosted_execution->>'execution_nonce'=$3",
        )
        .bind(channel.to_string())
        .bind(token_hash)
        .bind(execution.simple().to_string())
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
            ..ExecutionContext::new(provider, channel, 0, id, source.user_text.clone())
        }
    }

    impl Projection for AgyProjection {
        fn usage_pool(&self) -> Option<&sqlx::PgPool> {
            self.0.pg_pool.as_ref()
        }

        fn recorded_prompt_ended(&self, lease: TurnLease) {
            self.0.signal_recorded_prompt_ended(lease.key);
        }

        #[cfg(unix)]
        async fn steering_members(
            &self,
            key: crate::services::tui_o::store::agy_delivery::TurnKey,
            execution: uuid::Uuid,
        ) -> Result<Vec<String>, String> {
            let pool = self
                .0
                .pg_pool
                .as_ref()
                .ok_or("agy steering pool is missing")?;
            crate::services::agy_acp::steering::members(pool, key, execution)
                .await
                .map_err(|error| error.to_string())
        }

        #[cfg(unix)]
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
            use super::serenity::MessageId;
            use crate::db::session_transcripts::{
                NativeTranscriptWrite, PersistSessionTranscript,
                capture_native_transcript_revision, discord_message_started_at_millis,
                persist_native_completion_cas_db,
            };
            use crate::services::api_friction::{
                ApiFrictionRecordContext, extract_api_friction_reports, store_api_friction_reports,
            };
            use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_completion::{measure_completion, note_last_turn, record_completion, record_effects, turn_role};
            let channel = lease.key.destination.get();
            let id = lease.key.id.get();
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
                  WHERE provider='antigravity' AND identity_kind='discord_channel'
                    AND channel_id=$1 AND discord_token_hash=$2",
                )
                .bind(channel.to_string())
                .bind(&self.0.token_hash)
                .fetch_optional(pool)
                .await
                .map_err(|error| error.to_string())?;
                let logical = crate::services::tui_o::cutover::boot_snapshot()
                    .and_then(|boot| boot.agy_target(channel))
                    .map_or(channel, |target| target.logical_channel());
                let started = crate::services::tui_input::input_key::is_discord_key(id)
                    .then(|| {
                        chrono::DateTime::from_timestamp_millis(
                            ((id >> 22) + 1_420_070_400_000) as i64,
                        )
                    })
                    .flatten()
                    .map(|instant| instant.to_rfc3339());
                (session_key, logical, started)
            };
            let logical = logical.to_string();
            let turn = crate::db::turns::discord_turn_id(channel, id);
            let receipt = crate::db::turns::TurnReceipt {
                turn_id: &turn,
                channel_id: &logical,
                agent_id: None,
                provider: ProviderKind::Antigravity.as_str(),
                session_key: session_key.as_deref(),
                started_at: started.as_deref(),
                consumed_origin_ids: inputs,
                outcome,
                confirmed_at: chrono::Utc::now(),
            };
            let stopped = outcome == crate::db::turns::TerminalOutcome::Cancelled;
            let friction = extract_api_friction_reports(body.unwrap_or_default());
            let body = match friction.cleaned_response.as_str() {
                _ if friction.reports.is_empty() => body,
                "" => Some("NO_REPLY"),
                cleaned => Some(cleaned),
            };
            let events = metadata.events(outcome, body);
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
            if let Some((row, role)) = &sourced
                && let Some(events) = &events
            {
                let channel_text = channel.to_string();
                let expected = capture_native_transcript_revision(pool, &turn, &channel_text)
                    .await
                    .map_err(|error| error.to_string())?;
                let stored = persist_native_completion_cas_db(
                    Some(pool),
                    PersistSessionTranscript {
                        turn_id: &turn,
                        session_key: Some(&row.session_key),
                        channel_id: Some(&channel_text),
                        agent_id: role.agent_id.as_deref(),
                        provider: Some(ProviderKind::Antigravity.as_str()),
                        user_message: &row.user_text,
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
            let messages = std::iter::once(id)
                .chain(steered.iter().copied())
                .filter(|id| {
                    (stopped || outcome == crate::db::turns::TerminalOutcome::Completed)
                        && discord::reaction_lifecycle::is_real_discord_message_id_value(*id)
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
            let owners = (self.0.restart.native_channel_owners.get())
                .ok_or("native delivery owner missing")?;
            let (owner, awaits_receipt) = owners.import_delivery(&self.0, &delivery).await?;
            for &message in &delivery.messages {
                if message != id {
                    self.0
                        .turn_view_reconciler
                        .confirm_joined(&self.0, channel, message)
                        .await;
                }
            }
            let completed = match sourced {
                Some((row, role)) => {
                    let token_hash = &self.0.token_hash;
                    let ended = completed_turn(pool, token_hash, lease, execution, row).await;
                    Some((ended, role))
                }
                None => None,
            };
            let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
            crate::services::agy_acp::steering::delivered(
                &mut tx, lease.key, execution, &receipt, usage,
            )
            .await
            .map_err(|error| error.to_string())?;
            let mut pending = Vec::new();
            let (mut measured, mut recorded) = (None, None);
            if let Some((ended, role)) = &completed {
                let context = ApiFrictionRecordContext {
                    channel_id: channel,
                    session_key: ended.session_key.as_deref(),
                    provider: ProviderKind::Antigravity.as_str(),
                    turn_id: Some(&turn),
                };
                pending = store_api_friction_reports(&mut tx, &context, &friction.reports).await?;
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
            if let Some(recorded) = recorded {
                recorded.show();
            }
            if let Some(measured) = measured {
                note_last_turn(&self.0, measured.finished_at);
            }
            let settled = owner
                .receipt_committed(&self.0, awaits_receipt.then_some(delivery))
                .await;
            if let Some((ended, role)) = completed {
                let memory = Box::pin(record_effects(
                    &self.0,
                    &ended,
                    &role,
                    None,
                    (friction, pending),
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
            let provider = ProviderKind::Antigravity;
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
                    let released = discord::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
                        shared, &provider, channel, lease.key.id.into(), Some(nonce.clone()), cutoff,
                        snapshot.cancel_token,
                    ).await;
                    if released.removed_token.is_none() || released.persistence_error.is_some() {
                        return Err("agy mailbox release did not confirm the turn".into());
                    }
                    discord::saturating_decrement_global_active(shared);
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
            let provider = ProviderKind::Antigravity;
            if shared.provider != provider {
                return Err("agy queue projection is outside its provider".into());
            }
            let channel = ChannelId::from(lease.key.destination);
            let (mailbox, adopted) =
                discord::queue_io::waiting_inputs::adopt_waiting_queue(shared, &provider, channel)
                    .await?;
            if adopted {
                discord::schedule_deferred_idle_queue_kickoff(
                    shared.clone(),
                    provider.clone(),
                    channel,
                    "agy_done",
                );
            }
            let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
            mailbox.agy_queue_evidence(persistence).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord;
    use crate::services::provider::CancelToken;
    use crate::services::tui_o::store::agy_delivery::TurnKey;
    use crate::services::tui_o::writer::agy_delivery::{Projection, TurnLease};
    use poise::serenity_prelude::{MessageId, UserId};
    use std::sync::Arc;

    #[cfg(unix)]
    #[tokio::test]
    async fn boot_recovers_two_relays_with_one_bot_identity_pg() {
        use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
        use crate::services::agy_acp::relay::{Header, Relay};
        use crate::services::discord::test_fixtures::{
            discord_http::MockDiscord, discord_user_json,
        };
        use crate::services::tui_o::writer::agy_delivery::{autonomous, boot_recovery};
        use crate::services::tui_o::{channel_policy::BootChannels, cutover, ownership};
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _hosts = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
        let config = serde_json::from_value(serde_json::json!({"server": {}})).unwrap();
        let _boot = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            let mut shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
            Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
            let gate = ownership::gate(provider.as_str());
            gate.acquired();
            boot_recovery::scan_journal_custody(&provider).unwrap();
            let queries = Arc::new(AtomicUsize::new(0));
            let count = queries.clone();
            let mock = MockDiscord::start_with(Arc::new(move |_, path| {
                path.ends_with("/users/@me")
                    .then(|| match count.fetch_add(1, SeqCst) {
                        1 => (200, discord_user_json(9, "fixture", true)),
                        _ => (403, serde_json::json!({"code": 0, "message": "denied"})),
                    })
            }))
            .await;
            let recover = || recovery::recover_pending(&mock.http, &shared, None);
            recover().await;
            assert_eq!(queries.load(SeqCst), 0);
            let mut relays = Vec::new();
            for channel in [83101, 83102] {
                let nonce = uuid::Uuid::new_v4();
                let key = format!("{}-{channel}", provider.as_str());
                let dir = root.path().join(&key);
                let mut owner = test_support::owner(&channel.to_string());
                owner.provider = provider.as_str().into();
                owner.runtime_root = root.path().display().to_string();
                owner.discord_token_hash = shared.token_hash.clone();
                let mut header = Header::new(channel, nonce, key.clone());
                header.owner_node = Some(owner.owner_node.clone());
                let mut record =
                    test_support::record(&owner, &nonce.simple().to_string(), HostedState::Bound);
                record.expected.as_mut().unwrap().binding_provider = owner.provider.clone();
                record.source_ref.initial_source =
                    Some(format!("{}:{}", header.log_id, dir.display()));
                relays.push((channel, nonce, Relay::create(&dir, header).unwrap()));
                sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,instance_id,hosted_execution)
                    VALUES ($1,$2,'idle','discord_channel',$3,$4,$5,$6)")
                    .bind(key).bind(&owner.provider).bind(&owner.discord_token_hash)
                    .bind(&owner.channel_id).bind(&owner.owner_node).bind(sqlx::types::Json(record))
                    .execute(&pool).await.unwrap();
            }
            recover().await;
            assert_eq!(queries.load(SeqCst), 1);
            assert!(mock.every_write().is_empty());
            assert!(
                relays
                    .iter()
                    .all(|&(id, nonce, _)| !autonomous::watched(id, nonce))
            );
            recover().await;
            for (id, nonce, _) in &relays {
                assert!(autonomous::watched(*id, *nonce));
            }
            assert_eq!(queries.load(SeqCst), 2);
            gate.lost();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn agy_queue_settles_before_the_unreserved_next_turn_starts_once_across_restart() {
        use crate::services::tui_o::writer::agy_delivery::QueueEvidence;
        use crate::services::turn_orchestrator::{
            ActiveTurnKind, ChannelMailboxRegistry, QueuePersistenceContext, TurnAdmissionOrder,
            queued_head::{
                root_test_support::{queue, root},
                v2::source_admission::Admitted,
            },
        };

        let _root = root();
        for restart in [false, true] {
            let channel = ChannelId::new(if restart { 8_339_304 } else { 8_339_303 });
            let mut shared = discord::make_shared_data_for_tests();
            Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
            let context = QueuePersistenceContext::new(&shared.provider, &shared.token_hash, None);
            let live = ChannelMailboxRegistry::default().handle(channel);
            live.v2_ensure_channel(&context, channel).await.unwrap();
            let started = live
                .try_start_turn_kinded_with_persistence(
                    Arc::new(CancelToken::new()),
                    UserId::new(7),
                    MessageId::new(303),
                    ActiveTurnKind::UserOrAgent,
                    TurnAdmissionOrder::BehindQueue,
                    context.clone(),
                )
                .await;
            assert!(started.started);
            let nonce = live.snapshot().await.active_turn_nonce.unwrap();
            let original: crate::services::turn_orchestrator::PendingQueueItem =
                serde_json::from_value(serde_json::json!({
                    "author_id":7,"message_id":304,"channel_id":channel.get(),
                    "source_message_ids":[304],"queued_generation":5,"text":"t4"
                }))
                .unwrap();
            assert_eq!(
                live.v2_admit_ticket(original.clone(), "agy-waiting".into())
                    .await
                    .unwrap(),
                Admitted::Queued
            );
            assert!(live.finish_turn(context.clone()).await.has_pending);
            assert!(matches!(
                live.agy_queue_evidence(context.clone()).await,
                Ok(QueueEvidence::DurableHandoff)
            ));
            assert_eq!(queue(&live).await, [(304, "t4".to_string())]);

            let restored = if restart {
                drop(live);
                let fresh = shared.mailbox(channel);
                assert!(fresh.agy_queue_evidence(context.clone()).await.is_err());
                let lease = TurnLease {
                    key: TurnKey {
                        destination: channel.into(),
                        id: MessageId::new(303).into(),
                        nonce: nonce.parse().unwrap(),
                    },
                    revision: NonZeroU64::MIN,
                };
                let evidence = AgyProjection(shared.clone())
                    .wake_queue(lease)
                    .await
                    .unwrap();
                assert!(matches!(evidence, QueueEvidence::DurableHandoff));
                fresh
            } else {
                live
            };
            assert_eq!(queue(&restored).await, [(304, "t4".to_string())]);
            assert_eq!(
                restored
                    .v2_admit_ticket(original, "agy-waiting".into())
                    .await
                    .unwrap(),
                Admitted::Duplicate
            );
            restored
                .v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    let front = owner.front().unwrap();
                    assert_eq!(front.1.message_id, 304);
                    owner.grant_front(&front)?;
                    let claimed = owner.claim_turn(304, &front).unwrap();
                    assert!(owner.claim_turn(304, &front).is_none());
                    owner
                        .hand_off_claimed((&claimed, owner.claim_number()), 0)
                        .map_err(String::from)
                })
                .await
                .unwrap();
            assert!(matches!(
                restored.agy_queue_evidence(context.clone()).await,
                Ok(QueueEvidence::CheckedEmpty)
            ));
            assert!(!restored.finish_turn(context.clone()).await.has_pending);
            let again = ChannelMailboxRegistry::default().handle(channel);
            again.v2_ensure_channel(&context, channel).await.unwrap();
            assert!(queue(&again).await.is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn correlation_matches_trimmed_echo() {
        let payload = "  one\ntwo\n";
        let piece = Piece {
            source: 0..payload.len(),
            payload: payload.into(),
            payload_hash: hash(payload),
            attachment: None,
            nonce: "agy:echo".into(),
            output_origin: None,
            reply_to: None,
        };
        let expected = Correlation::from(&piece);
        let mut message = serenity::Message::default();
        message.channel_id = ChannelId::new(7);
        message.author.id = UserId::new(9);
        message.content = payload.into();
        assert!(expected.matches(&message, 7, 9));
        message.content = payload.trim().into();
        assert!(expected.matches(&message, 7, 9));
        assert!(!expected.matches(&message, 8, 9));
        assert!(!expected.matches(&message, 7, 8));
        for other in ["one\n two", "  one two", "  one\ntwO"] {
            message.content = other.into();
            assert!(!expected.matches(&message, 7, 9));
        }
        message.content = payload.trim().into();
        assert!(message.embeds.is_empty());
        message.nonce = Some(Nonce::String(piece.nonce.clone()));
        assert!(expected.matches(&message, 7, 9));
        message.nonce = Some(Nonce::String("agy:other".into()));
        assert!(!expected.matches(&message, 7, 9));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_completed_transcript_has_one_terminal_result() {
        use crate::db::session_transcripts::{AnswerAbsenceReason, headless_final_message};
        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::db::turns::{TerminalOutcome, discord_turn_id};
        use crate::services::discord::shared_state::ChannelOwners;
        use crate::services::tui_o::writer::agy_delivery::{Effect, TranscriptSource};
        use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
        use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let base = root.path().canonicalize().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        let mut shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
        let namespace = format!("antigravity/{}", shared.token_hash);
        let active = ActivationRoot::activate(&authority, &base, &namespace, || Ok(())).unwrap();
        assert!(
            shared
                .restart
                .native_channel_owners
                .set(ChannelOwners::new(active).unwrap())
                .is_ok()
        );
        shared
            .turn_view_reconciler
            .record_test_reactions(Arc::new(serenity::Http::new("fixture-token")));
        let projection = AgyProjection(shared);
        let channel = ChannelId::new(8_339);
        let stopped = 940_000_000_007_651;
        let steered = stopped + 1;
        let steered_members = [steered];
        let token = Arc::new(CancelToken::new());
        let view = &projection.0.turn_view_reconciler;
        let last_mark = |message: u64, emoji: char| {
            view.ops()
                .iter()
                .rev()
                .find(|op| op.target.message_id.get() == message && op.emoji == emoji)
                .map(|op| op.add)
        };
        let shows_stopped = async |message: u64| {
            poll_within(
                async || {
                    let marks = ['⏳', '🛑', '➕'].map(|emoji| last_mark(message, emoji));
                    (marks[..2] == [Some(false), Some(true)] && marks[2] != Some(true))
                        .then_some(())
                        .ok_or_else(|| format!("message {message} marks: {marks:?}"))
                },
                WAIT_CAP,
                "a cancelled agy input shows only the stop mark",
            )
            .await
            .unwrap();
        };
        let source = TranscriptSource {
            session_key: "acp-projection".into(),
            logical_channel: channel.get(),
            channel_name: None,
            dispatch_id: None,
            user_text: "original input".into(),
            started_at: chrono::Utc::now().to_rfc3339(),
            channel_context: true,
            default_usage_profile: false,
            prompt_context: None,
        };
        let whole = format!("first piece\n{}\nlast piece", "가".repeat(2_100));
        let whole = Some(whole.as_str());
        let no_reply = Some("NO_REPLY");
        let partial = Some("partial answer");
        for (id, outcome, body, saved) in [
            (101, TerminalOutcome::Completed, whole, whole),
            (stopped, TerminalOutcome::Cancelled, partial, partial),
            (103, TerminalOutcome::Failed, partial, partial),
            (104, TerminalOutcome::Completed, None, None),
            (105, TerminalOutcome::Completed, Some("  \n"), None),
            (106, TerminalOutcome::Completed, Some(" \0\t"), None),
            (107, TerminalOutcome::Completed, no_reply, no_reply),
        ] {
            let lease = TurnLease {
                key: TurnKey {
                    destination: channel.into(),
                    id: MessageId::new(id).into(),
                    nonce: if id == stopped {
                        token.turn_nonce().unwrap().parse().unwrap()
                    } else {
                        uuid::Uuid::new_v4()
                    },
                },
                revision: NonZeroU64::MIN,
            };
            let execution = uuid::Uuid::new_v4();
            let turn = discord_turn_id(channel.get(), id);
            let joined = if id == stopped {
                &steered_members[..]
            } else {
                &[]
            };
            if id == stopped {
                use discord::turn_view_reconciler::TurnViewTarget;
                for message in [stopped, steered] {
                    let message = MessageId::new(message);
                    let target = TurnViewTarget::intake_user_message(channel, message);
                    assert!(view.note_early_for_tests(&projection.0, target).await);
                }
                let user = UserId::new(7);
                let message = MessageId::new(id);
                let turn = token.clone();
                assert!(
                    discord::mailbox_try_start_turn(&projection.0, channel, turn, user, message)
                        .await
                );
            }
            for _ in 0..2 {
                projection
                    .confirm_delivery(
                        lease,
                        (execution, &[], Some(&source)),
                        outcome,
                        body,
                        (joined, [0; 32]),
                        (None, Default::default()),
                    )
                    .await
                    .unwrap();
                let (receipt, assistant, events): (
                    String,
                    Option<String>,
                    Option<serde_json::Value>,
                ) = sqlx::query_as(
                    "SELECT t.terminal_outcome, s.assistant_message, s.events_json
                        FROM turns t LEFT JOIN session_transcripts s USING (turn_id)
                        WHERE t.turn_id=$1 AND t.terminal_confirmed_at IS NOT NULL",
                )
                .bind(&turn)
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(receipt, outcome.as_str());
                assert_eq!(assistant.as_deref(), saved);
                let Some(text) = saved else {
                    assert!(events.is_none());
                    continue;
                };
                let events = events.unwrap();
                if outcome != TerminalOutcome::Completed {
                    assert_eq!(events, serde_json::json!([]));
                    continue;
                }
                let [event] = events.as_array().unwrap().as_slice() else {
                    panic!("expected one terminal event, got {events}");
                };
                assert_eq!(event["kind"], "result");
                assert_eq!(event["content"], text);
                assert_eq!(event["is_error"], false);
                let answer = headless_final_message("antigravity", &events);
                let expected = match text {
                    "NO_REPLY" => Err(AnswerAbsenceReason::NoReply),
                    _ => Ok(text),
                };
                assert_eq!(answer.map(|answer| answer.text), expected);
            }
            if id == stopped {
                shows_stopped(stopped).await;
                projection.apply(lease, Effect::ReleaseLease).await.unwrap();
                shows_stopped(stopped).await;
                shows_stopped(steered).await;
            }
        }
        pool.close().await;
        db.drop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recorded_completion_cut_after_its_receipt_is_finished_once_pg() {
        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::db::turns::{TerminalOutcome, discord_turn_id};
        use crate::services::discord::shared_state::ChannelOwners;
        use crate::services::discord::turn_end_wip_warning::{stash_key, store};
        use crate::services::observability::retention::prune_quality_events_with_turn_rollup;
        use crate::services::tui_o::writer::agy_delivery::TranscriptSource;
        use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
        use adk_engine::services::maintenance::jobs::db_retention::db_retention_job;
        use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let base = root.path().canonicalize().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        let mut shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
        let namespace = format!("antigravity/{}", shared.token_hash);
        let active = ActivationRoot::activate(&authority, &base, &namespace, || Ok(())).unwrap();
        let owners = ChannelOwners::new(active).unwrap();
        assert!(shared.restart.native_channel_owners.set(owners).is_ok());
        shared
            .turn_view_reconciler
            .record_test_reactions(Arc::new(serenity::Http::new("fixture-token")));
        let projection = AgyProjection(shared);
        let provider = ProviderKind::Antigravity;
        let channel = 8_340;
        let source = TranscriptSource {
            session_key: "acp-cut".into(),
            logical_channel: channel,
            channel_name: None,
            dispatch_id: None,
            user_text: "original input".into(),
            started_at: chrono::Utc::now().to_rfc3339(),
            channel_context: true,
            default_usage_profile: false,
            prompt_context: None,
        };
        let workspace = root.path().join("workspace").display().to_string();
        std::fs::create_dir(&workspace).unwrap();
        crate::services::git::GitCommand::new()
            .repo(&workspace)
            .arg("init")
            .run_output()
            .unwrap();
        let clean = root.path().join("clean").display().to_string();
        std::fs::create_dir(&clean).unwrap();
        std::fs::write(root.path().join("workspace/left.txt"), "left").unwrap();
        let marker = |id: u64| {
            format!(
                "API_FRICTION: {{\"endpoint\":\"/api/{id}\",\"friction_type\":\"docs\",\"summary\":\"gap\"}}"
            )
        };
        let owners = projection.0.restart.native_channel_owners.get().unwrap();
        let owner = owners.channel(channel).await.unwrap();
        let holds = async |sql: &'static str, name: String, wanted: &'static str| {
            poll_within(
                async || {
                    sqlx::query_scalar::<_, bool>(sql)
                        .bind(&name)
                        .fetch_one(&pool)
                        .await
                        .unwrap()
                        .then_some(())
                        .ok_or_else(|| format!("{name} has not reached this point"))
                },
                WAIT_CAP,
                wanted,
            )
            .await
            .unwrap();
        };
        let blocked = async |table: &str| {
            holds(
                "SELECT EXISTS(SELECT 1 FROM pg_locks
                  WHERE relation=to_regclass($1) AND NOT granted
                    AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))",
                table.to_string(),
                "the completion waits for a held table",
            )
            .await;
        };
        let stored = async |turn: &str| {
            holds(
                "SELECT EXISTS(SELECT 1 FROM turns
                  WHERE turn_id=$1 AND terminal_confirmed_at IS NOT NULL)",
                turn.to_string(),
                "the receipt is stored before the completion is cut",
            )
            .await;
        };
        let hold = async |sql: &'static str| {
            let mut held = pool.begin().await.unwrap();
            sqlx::query(sql).execute(&mut *held).await.unwrap();
            held
        };
        const HOLD_RECEIPT: &str = "LOCK TABLE agy_acp_steering IN SHARE MODE";
        let recorded = async |turn: &str| {
            sqlx::query_as::<_, (i64, i64)>(
                "SELECT (SELECT count(*) FROM agent_quality_event
                          WHERE source_event_id=$1 AND event_type='turn_complete'),
                        (SELECT count(*) FROM observability_events
                          WHERE turn_id=$1 AND event_type='turn_finished')",
            )
            .bind(turn)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        let metric_lines = || {
            std::fs::read_dir(root.path().join("metrics")).map_or(0, |files| {
                files
                    .map(|file| std::fs::read_to_string(file.unwrap().path()).unwrap())
                    .map(|text| text.lines().count())
                    .sum::<usize>()
            })
        };
        let retired = 940_000_000_008_204;
        let (seen, cut, measured) = async {
            let (mut seen, mut cut, mut measured) = (Vec::new(), Vec::new(), Vec::new());
            let (done, stopped) = (TerminalOutcome::Completed, TerminalOutcome::Cancelled);
            for (id, outcome, cwd, body) in [
                (
                    940_000_000_008_201,
                    done,
                    &workspace,
                    format!("answer\n{}", marker(940_000_000_008_201)),
                ),
                (
                    940_000_000_008_202,
                    done,
                    &workspace,
                    marker(940_000_000_008_202),
                ),
                (
                    940_000_000_008_203,
                    stopped,
                    &clean,
                    format!("partial\n{}", marker(940_000_000_008_203)),
                ),
                (retired, done, &workspace, "plain".to_string()),
            ] {
                let lease = TurnLease {
                    key: TurnKey {
                        destination: ChannelId::new(channel).into(),
                        id: MessageId::new(id).into(),
                        nonce: uuid::Uuid::new_v4(),
                    },
                    revision: NonZeroU64::MIN,
                };
                let execution = uuid::Uuid::new_v4();
                let turn = discord_turn_id(channel, id);
                store(Some(&pool), &provider, channel, "unseen warning")
                    .await
                    .unwrap();
                sqlx::query(
                    "INSERT INTO sessions
                 (session_key, provider, status, identity_kind, discord_token_hash, channel_id,
                  hosted_execution, cwd)
                 VALUES ('acp-cut','antigravity','idle','discord_channel',$1,$2,
                         jsonb_build_object('execution_nonce',$3::text),$4)
                 ON CONFLICT (session_key) DO UPDATE
                 SET hosted_execution=EXCLUDED.hosted_execution, cwd=EXCLUDED.cwd",
                )
                .bind(&projection.0.token_hash)
                .bind(channel.to_string())
                .bind(execution.simple().to_string())
                .bind(cwd)
                .execute(&pool)
                .await
                .unwrap();
                let confirm = || {
                    Box::pin(projection.confirm_delivery(
                        lease,
                        (execution, &[], Some(&source)),
                        outcome,
                        Some(body.as_str()),
                        (&[], [0; 32]),
                        (None, Default::default()),
                    ))
                };
                let held = hold(HOLD_RECEIPT).await;
                let receipt_only = async {
                    blocked("agy_acp_steering").await;
                    let store = owner.lock().await;
                    held.rollback().await.unwrap();
                    stored(&turn).await;
                    store
                };
                tokio::select! {
                    done = confirm() => panic!("the completion was not cut: {done:?}"),
                    store = receipt_only => drop(store),
                }
                cut.push(recorded(&turn).await);
                if outcome == done {
                    *projection.0.last_turn_at.lock().unwrap() = None;
                }
                let reactions = owner.reactions.lock().await;
                let stalled = hold("LOCK TABLE kv_meta IN ACCESS EXCLUSIVE MODE").await;
                if id == retired {
                    sqlx::query(
                        "UPDATE turns SET started_at=started_at - INTERVAL '91 days',
                                finished_at=finished_at - INTERVAL '91 days',
                                terminal_confirmed_at=terminal_confirmed_at - INTERVAL '91 days'
                          WHERE turn_id=$1",
                    )
                    .bind(&turn)
                    .execute(&pool)
                    .await
                    .unwrap();
                    let retention = async {
                        blocked("kv_meta").await;
                        db_retention_job(&pool).await.unwrap();
                        stalled.rollback().await.unwrap();
                    };
                    let (done, ()) = tokio::join!(confirm(), retention);
                    done.unwrap();
                    holds(
                        "SELECT EXISTS(SELECT 1 FROM turns_archive WHERE turn_id=$1)",
                        turn.clone(),
                        "retention archives the turn while its completion runs",
                    )
                    .await;
                    cut.push(recorded(&turn).await);
                } else {
                    tokio::select! {
                        done = confirm() => done.unwrap(),
                        () = blocked("kv_meta") => {}
                    }
                    stalled.rollback().await.unwrap();
                }
                let held = hold(HOLD_RECEIPT).await;
                let reactions_finish = async {
                    blocked("agy_acp_steering").await;
                    drop(reactions);
                    poll_within(
                        async || {
                            let store = owner.lock().await;
                            store
                                .pending_reactions()
                                .is_empty()
                                .then_some(())
                                .ok_or_else(|| "a reaction is still owed".to_string())
                        },
                        WAIT_CAP,
                        "the reactions finish during a repeated completion",
                    )
                    .await
                    .unwrap();
                    held.rollback().await.unwrap();
                };
                let (repeated, ()) = tokio::join!(confirm(), reactions_finish);
                repeated.unwrap();
                confirm().await.unwrap();
                let (answer, results, reports, completions, warning): (
                    Option<String>,
                    i64,
                    i64,
                    i64,
                    Option<String>,
                ) = sqlx::query_as(
                    "SELECT (SELECT assistant_message FROM session_transcripts WHERE turn_id=$1),
                        (SELECT count(*) FROM session_transcripts,
                                jsonb_array_elements(events_json) e
                          WHERE turn_id=$1 AND e->>'kind'='result'),
                        (SELECT count(*) FROM api_friction_events WHERE endpoint=$2),
                        (SELECT count(*) FROM agent_quality_event
                          WHERE source_event_id=$1 AND event_type='turn_complete'),
                        (SELECT value FROM kv_meta WHERE key=$3)",
                )
                .bind(&turn)
                .bind(format!("/api/{id}"))
                .bind(stash_key(&provider, channel))
                .fetch_one(&pool)
                .await
                .unwrap();
                let next = if cwd == &workspace {
                    workspace.as_str()
                } else {
                    "unseen warning"
                };
                let warned = warning.is_some_and(|text| text.contains(next));
                seen.push((answer, results, reports, completions, warned));
                sqlx::query("UPDATE agent_quality_event SET created_at=NOW() - INTERVAL '91 days'")
                    .execute(&pool)
                    .await
                    .unwrap();
                prune_quality_events_with_turn_rollup(&pool, 90)
                    .await
                    .unwrap();
                for _ in 0..2 {
                    confirm().await.unwrap();
                }
                let (counted, finished): (i64, Option<chrono::DateTime<chrono::Utc>>) =
                    sqlx::query_as(
                        "SELECT (COALESCE((SELECT sum(success_count)
                                FROM turn_analytics_monthly_aggregate), 0)
                          + (SELECT count(*) FROM agent_quality_event
                              WHERE event_type='turn_complete'))::BIGINT,
                            (SELECT max(finished_at) FROM turns
                              WHERE terminal_outcome='completed')",
                    )
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                let last = projection.0.last_turn_at.lock().unwrap().clone();
                let last = last.map(|at| at.parse::<chrono::DateTime<chrono::Utc>>().unwrap());
                measured.push((
                    counted,
                    recorded(&turn).await.1,
                    metric_lines(),
                    id == retired || last == finished,
                ));
            }
            (seen, cut, measured)
        }
        .await;
        assert_eq!(
            (cut, measured),
            (
                vec![(1, 1), (1, 1), (0, 0), (1, 1), (1, 1)],
                vec![
                    (1, 1, 1, true),
                    (2, 1, 2, true),
                    (2, 0, 2, true),
                    (3, 1, 3, true)
                ]
            )
        );
        let expected = [
            ("answer", 1, 1, 1, true),
            ("NO_REPLY", 1, 1, 1, true),
            ("partial", 0, 1, 0, true),
            ("plain", 1, 0, 1, true),
        ];
        assert_eq!(
            seen,
            expected.map(|(answer, results, reports, completions, warned)| {
                (
                    Some(answer.to_string()),
                    results,
                    reports,
                    completions,
                    warned,
                )
            })
        );
        pool.close().await;
        db.drop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agy_delivery_projects_one_release_and_preserves_the_next_episode() {
        use crate::services::discord::turn_finalizer::test_support::with_isolated_runtime_root;
        use crate::services::tui_o::writer::agy_delivery::Effect;
        use std::sync::atomic::Ordering;

        with_isolated_runtime_root(|| async {
            let shared = discord::make_shared_data_for_tests();
            let channel = ChannelId::new(827_403_001);
            let token_a = Arc::new(CancelToken::new());
            let token_b = Arc::new(CancelToken::new());
            let msg_a = MessageId::new(827_403_000_000_002);
            let msg_b = MessageId::new(827_403_000_000_003);
            let user = UserId::new(827_403_004);
            assert!(
                discord::mailbox_try_start_turn(&shared, channel, token_a.clone(), user, msg_a)
                    .await
            );
            discord::bot_runtime::increment_global_active(&shared, "agy fixture a");
            let http = Arc::new(serenity::Http::new("fixture-token"));
            shared
                .turn_view_reconciler
                .record_test_reactions(http.clone());
            let start_view = discord::turn_view_reconciler::note_intake_turn_started_current;
            assert!(start_view(&shared, &http, channel, msg_a, "agy fixture a").await);
            let lease = TurnLease {
                revision: NonZeroU64::MIN,
                key: TurnKey {
                    destination: channel.into(),
                    id: msg_a.into(),
                    nonce: token_a.turn_nonce().unwrap().parse().unwrap(),
                },
            };
            AgyProjection(shared.clone())
                .apply(lease, Effect::ReleaseLease)
                .await
                .unwrap();
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
            assert!(
                discord::mailbox_try_start_turn(&shared, channel, token_b.clone(), user, msg_b)
                    .await
            );
            discord::bot_runtime::increment_global_active(&shared, "agy fixture b");
            assert!(start_view(&shared, &http, channel, msg_b, "agy fixture b").await);
            AgyProjection(shared.clone())
                .apply(lease, Effect::ReleaseLease)
                .await
                .unwrap();
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
            let live = shared.mailbox_peek(channel).unwrap().snapshot().await;
            assert_eq!(live.active_user_message_id, Some(msg_b));
            assert!(Arc::ptr_eq(&live.cancel_token.unwrap(), &token_b));
            use crate::test_support::wait::{WAIT_CAP, poll_within};
            poll_within(
                async || {
                    shared
                        .turn_view_reconciler
                        .ops()
                        .iter()
                        .any(|op| op.target.message_id == msg_a && op.emoji == '⏳' && !op.add)
                        .then_some(())
                        .ok_or_else(|| "previous hourglass still visible".to_owned())
                },
                WAIT_CAP,
                "released turn reaction",
            )
            .await
            .unwrap();
            assert!(
                !shared
                    .turn_view_reconciler
                    .ops()
                    .iter()
                    .any(|op| op.target.message_id == msg_b && op.emoji == '⏳' && !op.add)
            );
        })
        .await;
    }
}

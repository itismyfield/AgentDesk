use std::num::NonZeroU64;

use super::{DiscordPort, GatewayPort, PostOutcome, confirm, serenity};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::writer::agy_delivery::{Evidence, Piece, Post, Transport, hash};
use serenity::{
    Channel, ChannelId, ChannelType, CreateEmbed, CreateEmbedFooter, CreateMessage, GetMessages,
    Nonce, Permissions, UserId,
};

#[derive(Clone)]
pub(super) struct Correlation {
    token: String,
    echo_hash: [u8; 32],
}

impl From<&Piece> for Correlation {
    fn from(piece: &Piece) -> Self {
        Self {
            token: piece.correlation.clone(),
            echo_hash: piece.echo_hash(),
        }
    }
}

impl Correlation {
    pub(super) fn attach(&self, message: CreateMessage) -> CreateMessage {
        message
            .embed(CreateEmbed::new().footer(CreateEmbedFooter::new(&self.token)))
            .nonce(Nonce::String(self.token.chars().take(25).collect()))
            .enforce_nonce(true)
    }

    pub(super) fn matches(&self, message: &serenity::Message, channel: u64, bot: u64) -> bool {
        message.channel_id.get() == channel
            && message.author.id.get() == bot
            && correlation(message) == Some(self.token.as_str())
            && hash(message.content.trim_end()) == self.echo_hash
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
        PostOutcome::Withheld(reason) => Post::NotSent(reason),
        PostOutcome::Uncertain(reason) => Post::Unknown(reason),
    }
}

impl Transport for GatewayPort {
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
        let port = Self {
            agy_correlation: Some(Correlation::from(piece)),
            reply_to: None,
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
        let messages = ChannelId::new(channel)
            .messages(&*self.http, page)
            .await
            .map_err(|error| error.to_string())?;
        Ok(messages
            .into_iter()
            .map(|message| {
                let correlation = correlation(&message).map(str::to_owned);
                Evidence {
                    id: NonZeroU64::from(message.id),
                    channel: message.channel_id.get(),
                    bot: message.author.id.get(),
                    content: message.content,
                    correlation,
                }
            })
            .collect())
    }

    async fn check_history_access(&self, channel: u64) -> Result<(), String> {
        let http = &*self.http;
        let mut channel = match http
            .get_channel(ChannelId::new(channel))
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
            channel = http
                .get_channel(parent)
                .await
                .map_err(|error| error.to_string())?
                .guild()
                .ok_or("agy thread parent is not a guild channel")?;
        }
        let (guild, member) = tokio::try_join!(
            http.get_guild(channel.guild_id),
            http.get_member(channel.guild_id, UserId::new(self.bot_id)),
        )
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
        match self
            .http
            .get_message(ChannelId::new(channel), id.into())
            .await
        {
            Ok(message) => {
                let correlation = correlation(&message).map(str::to_owned);
                Ok(Some(Evidence {
                    id: message.id.into(),
                    channel: message.channel_id.get(),
                    bot: message.author.id.get(),
                    content: message.content,
                    correlation,
                }))
            }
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
            || next.correlation != previous.correlation
            || hash(&next.payload) != next.payload_hash
        {
            return Post::NotSent("agy activity scope or correlation changed".into());
        }
        let correlation = Correlation::from(next);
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
                        && correlation.matches(&message, channel, bot) =>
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

fn correlation(message: &serenity::Message) -> Option<&str> {
    let footer = message.embeds.first()?.footer.as_ref()?;
    Some(&footer.text)
}

#[cfg(any(unix, test, feature = "test-support"))]
pub use projection::AgyProjection;

#[cfg(any(unix, test, feature = "test-support"))]
pub mod projection {
    use std::sync::Arc;
    use std::time::Instant;

    use super::serenity::ChannelId;
    use crate::services::discord::{self, SharedData, inflight};
    use crate::services::provider::ProviderKind;
    use crate::services::tui_o::writer::agy_delivery::{
        Effect, Projection, QueueEvidence, TurnLease,
    };
    use crate::services::turn_orchestrator::QueuePersistenceContext;

    pub struct AgyProjection(pub Arc<SharedData>);

    impl Projection for AgyProjection {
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
            execution: uuid::Uuid,
            outcome: crate::db::turns::TerminalOutcome,
            answer: Option<&str>,
        ) -> Result<(), String> {
            use crate::db::session_transcripts::{
                PersistSessionTranscript, SessionTranscriptEvent, SessionTranscriptEventKind,
                persist_turn_db,
            };

            let channel = lease.key.destination.get();
            let row = inflight::load_inflight_state_read_only_result(
                &ProviderKind::Antigravity,
                channel,
            )?
            .filter(|row| {
                row.agy_recorded_output
                    && row.effective_finalizer_turn_id() == lease.key.id.get()
                    && row.turn_nonce.as_deref() == Some(lease.key.nonce.to_string().as_str())
                    && row
                        .hosted_execution_nonce
                        .as_deref()
                        .and_then(|nonce| uuid::Uuid::parse_str(nonce).ok())
                        == Some(execution)
            });
            let pool = self
                .0
                .pg_pool
                .as_ref()
                .ok_or("agy completion pool is missing")?;
            let turn = crate::db::turns::discord_turn_id(channel, lease.key.id.get());
            let channel = row
                .as_ref()
                .and_then(|row| row.logical_channel_id)
                .unwrap_or(channel)
                .to_string();
            let receipt = crate::db::turns::TurnReceipt {
                turn_id: &turn,
                channel_id: &channel,
                agent_id: None,
                provider: ProviderKind::Antigravity.as_str(),
                session_key: row.as_ref().and_then(|row| row.session_key.as_deref()),
                started_at: row.as_ref().map(|row| row.started_at.as_str()),
                consumed_origin_ids: row
                    .as_ref()
                    .map_or(&[], |row| row.input_origin_ids.as_slice()),
                outcome,
                confirmed_at: chrono::Utc::now(),
            };
            if let Some(body) = answer {
                let destination = lease.key.destination.get().to_string();
                let already_stored = row.is_none()
                    && sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS (SELECT 1 FROM session_transcripts WHERE turn_id=$1
                       AND channel_id=$2 AND provider='antigravity' AND assistant_message=$3
                       AND events_json=jsonb_build_array(jsonb_build_object(
                           'kind','result','content',$3::text,'is_error',false)))",
                    )
                    .bind(&turn)
                    .bind(&destination)
                    .bind(body.trim())
                    .fetch_one(pool)
                    .await
                    .map_err(|error| error.to_string())?;
                if !already_stored {
                    let transcript = PersistSessionTranscript {
                        turn_id: &turn,
                        session_key: receipt.session_key,
                        channel_id: Some(&destination),
                        agent_id: None,
                        provider: Some(receipt.provider),
                        dispatch_id: row.as_ref().and_then(|row| row.dispatch_id.as_deref()),
                        user_message: row.as_ref().map_or("", |row| row.user_text.as_str()),
                        assistant_message: body,
                        events: &[SessionTranscriptEvent {
                            content: body.to_owned(),
                            ..SessionTranscriptEvent::new(SessionTranscriptEventKind::Result)
                        }],
                        duration_ms: receipt
                            .started_at
                            .and_then(inflight::parse_started_at_unix)
                            .map(|start| {
                                (receipt.confirmed_at.timestamp_millis() - start * 1_000).max(0)
                            }),
                        turn_started_at_millis: None,
                    };
                    if !persist_turn_db(Some(pool), transcript)
                        .await
                        .map_err(|error| error.to_string())?
                    {
                        return Err("agy completion transcript was not stored".into());
                    }
                }
            }
            crate::services::agy_acp::steering::delivered(pool, lease.key, execution, &receipt)
                .await
                .map_err(|error| error.to_string())
        }

        async fn apply(&self, lease: TurnLease, effect: Effect) -> Result<(), String> {
            let shared = &self.0;
            let channel = ChannelId::from(lease.key.destination);
            let id = lease.key.id.get();
            let nonce = lease.key.nonce.to_string();
            let provider = ProviderKind::Antigravity;
            match effect {
                Effect::ClearInflight => {
                    use inflight::GuardedClearOutcome::*;
                    let Some(row) =
                        inflight::load_inflight_state_read_only_result(&provider, channel.get())?
                    else {
                        return Ok(());
                    };
                    if row.effective_finalizer_turn_id() != id
                        || row.turn_nonce.as_deref() != Some(&nonce)
                    {
                        return Ok(());
                    }
                    if row.agy_recorded_output {
                        let pool = shared
                            .pg_pool
                            .as_ref()
                            .ok_or("agy completion pool is missing")?;
                        sqlx::query(
                            "UPDATE sessions SET status='idle', active_turn_nonce=NULL, last_heartbeat=NOW()
                             WHERE provider='antigravity' AND identity_kind='discord_channel'
                               AND channel_id=$1 AND discord_token_hash=$2 AND active_dispatch_id IS NULL
                               AND ((active_turn_nonce=$3 AND hosted_execution->>'execution_nonce'=$4)
                                 OR (active_turn_nonce IS NULL AND (hosted_execution IS NULL
                                     OR hosted_execution->>'state'='retired'
                                     OR hosted_execution->>'execution_nonce'=$4)))",
                        )
                        .bind(channel.to_string()).bind(&shared.token_hash).bind(&nonce)
                        .bind(row.hosted_execution_nonce.as_deref())
                        .execute(pool).await.map_err(|error| error.to_string())?;
                    }
                    let drained = row.agy_recorded_output
                        && row.drain_before(shared.restart.current_generation);
                    let result = if drained {
                        inflight::GuardedClearOutcome::for_downtime(&provider, &row, |current| {
                            current.agy_recorded_output
                                && current.channel_id == channel.get()
                                && current.provider == provider.as_str()
                                && current.hosted_execution_nonce == row.hosted_execution_nonce
                        })
                    } else {
                        inflight::clear_inflight_state_for_captured_episode(
                            &provider,
                            channel.get(),
                            &inflight::InflightTurnIdentity::from_state(&row),
                            Some(&nonce),
                        )
                    };
                    match result {
                        Cleared => Ok(()),
                        Missing | UserMsgMismatch if !drained => Ok(()),
                        other => Err(format!("agy inflight projection held ({other:?})")),
                    }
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
                    let key = discord::turn_finalizer::TurnKey::new(
                        channel,
                        id,
                        shared.restart.current_generation,
                    )
                    .with_episode_nonce(Some(&nonce));
                    shared
                        .turn_finalizer
                        .note_mailbox_released(key, shared.clone());
                    if discord::reaction_lifecycle::is_real_discord_message_id_value(id) {
                        discord::turn_view_reconciler::note_intake_turn_cleared_via_shared(
                            shared,
                            channel,
                            lease.key.id.into(),
                            key.generation,
                            "agy_recorded_release",
                        )
                        .await;
                    }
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
            let mailbox =
                discord::queue_io::waiting_inputs::load_waiting_queue(shared, &provider, channel)
                    .await?;
            discord::schedule_deferred_idle_queue_kickoff(
                shared.clone(),
                provider.clone(),
                channel,
                "agy_done",
            );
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
    async fn agy_terminal_result_survives_settlement_replay_pg() {
        use crate::db::turns::{TerminalOutcome, discord_turn_id, find_origin_receipt};
        use crate::services::agents::input_result::final_answer;
        use crate::services::discord::inflight::{
            InflightTurnState, save_inflight_state_create_new,
        };
        use crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE;
        use crate::services::tui_o::writer::agy_delivery::Effect;
        use adk_engine::services::routines::agent_executor::reliability::find_headless_turn_completion;
        use uuid::Uuid;

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
        let projection = AgyProjection(shared);
        let channel = 8_339_101;
        let parent = 8_339_100;
        for (id, outcome, answer) in [
            (
                SYNTHETIC_KEY_BASE + 1,
                TerminalOutcome::Completed,
                Some("최종 답 본문"),
            ),
            (8_339_102, TerminalOutcome::Failed, None),
        ] {
            let execution = Uuid::new_v4();
            let key = TurnKey {
                destination: NonZeroU64::new(channel).unwrap(),
                id: NonZeroU64::new(id).unwrap(),
                nonce: Uuid::new_v4(),
            };
            let lease = TurnLease {
                key,
                revision: NonZeroU64::MIN,
            };
            let turn = discord_turn_id(channel, id);
            let mut row = InflightTurnState::new(
                ProviderKind::Antigravity,
                channel,
                None,
                7,
                id,
                0,
                "질문".into(),
                None,
                None,
                None,
                None,
                0,
            );
            row.agy_recorded_output = true;
            row.logical_channel_id = Some(parent);
            row.turn_nonce = Some(key.nonce.to_string());
            row.hosted_execution_nonce = Some(execution.simple().to_string());
            row.session_key = Some("agy-terminal".into());
            row.input_origin_ids = vec![turn.clone()];
            save_inflight_state_create_new(&row).unwrap();
            let confirm = || projection.confirm_delivery(lease, execution, outcome, answer);
            confirm().await.unwrap();
            let receipt = find_origin_receipt(&pool, &turn, "", &[parent.to_string()])
                .await
                .unwrap()
                .unwrap();
            assert_eq!(receipt.turn_id, turn);
            assert_eq!(receipt.terminal_outcome, outcome.as_str());
            let result = final_answer(&pool, &receipt).await.unwrap();
            let completed = find_headless_turn_completion(
                &pool,
                &turn,
                chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
            )
            .await
            .unwrap();
            assert_eq!(
                (
                    result.as_ref().map(|r| (r.text.as_str(), r.source)),
                    completed.and_then(|c| c.assistant_message)
                ),
                (
                    answer.map(|body| (body, "agy_terminal_result")),
                    answer.map(str::to_owned)
                )
            );
            confirm().await.unwrap();
            projection
                .apply(lease, Effect::ClearInflight)
                .await
                .unwrap();
            confirm().await.unwrap();
            let stored: Vec<(String, Option<String>, String)> = sqlx::query_as(
                "SELECT channel_id, session_key, user_message FROM session_transcripts WHERE turn_id=$1",
            ).bind(&turn).fetch_all(&pool).await.unwrap();
            assert_eq!(
                stored,
                if answer.is_some() {
                    vec![(channel.to_string(), row.session_key, row.user_text)]
                } else {
                    Vec::new()
                }
            );
        }
        pool.close().await;
        db.drop().await;
        drop(root);
    }

    #[tokio::test(start_paused = true)]
    async fn agy_queue_settles_before_the_unreserved_next_turn_starts_once_across_restart() {
        use crate::services::tui_o::writer::agy_delivery::QueueEvidence;
        use crate::services::turn_orchestrator::{
            ActiveTurnKind, ChannelMailboxHandle, ChannelMailboxRegistry, QueuePersistenceContext,
            TurnAdmissionOrder,
            queued_head::root_test_support::{human, queue, root},
        };

        let _root = root();
        for restart in [false, true] {
            let channel = ChannelId::new(if restart { 8_339_304 } else { 8_339_303 });
            let mut shared = discord::make_shared_data_for_tests();
            Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
            let context = QueuePersistenceContext::new(&shared.provider, &shared.token_hash, None);
            let live = ChannelMailboxRegistry::default().handle(channel);
            let start = async |handle: &ChannelMailboxHandle, id| {
                handle
                    .try_start_turn_kinded_with_persistence(
                        Arc::new(CancelToken::new()),
                        UserId::new(7),
                        MessageId::new(id),
                        ActiveTurnKind::UserOrAgent,
                        TurnAdmissionOrder::BehindQueue,
                        context.clone(),
                    )
                    .await
                    .started
            };
            let handed_off = async |handle: &ChannelMailboxHandle| {
                matches!(
                    handle.agy_queue_evidence(context.clone()).await,
                    Ok(QueueEvidence::DurableHandoff)
                )
            };
            assert!(start(&live, 303).await);
            let nonce = live.snapshot().await.active_turn_nonce.unwrap();
            let t4 = human(304, 7, "t4");
            assert!(live.enqueue(t4, context.clone()).await.enqueued);
            assert!(live.finish_turn(context.clone()).await.has_pending);
            assert!(live.snapshot().await.pending_user_dispatch.is_none());
            assert!(handed_off(&live).await);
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
                let evidence = AgyProjection(shared).wake_queue(lease).await.unwrap();
                assert!(matches!(evidence, QueueEvidence::DurableHandoff));
                assert_eq!(queue(&fresh).await, [(304, "t4".to_string())]);
                fresh
            } else {
                live
            };
            assert!(handed_off(&restored).await);
            let take = restored.take_next_soft(context.clone()).await;
            let head = take.intervention.unwrap();
            assert_eq!(head.message_id.get(), 304);
            assert_eq!(head.text, "t4");
            assert!(take.dispatch_lease.is_some());
            assert!(handed_off(&restored).await);
            assert!(start(&restored, head.message_id.get()).await);
            assert!(!start(&restored, head.message_id.get()).await);
            assert!(matches!(
                restored.agy_queue_evidence(context.clone()).await,
                Ok(QueueEvidence::CheckedEmpty)
            ));
            assert!(!restored.finish_turn(context.clone()).await.has_pending);
            let again = ChannelMailboxRegistry::default().handle(channel);
            let empty = again.take_next_soft(context).await;
            assert!(empty.persistence_error.is_none());
            assert!(empty.intervention.is_none());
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
            correlation: "agy:echo".into(),
            output_origin: None,
        };
        let expected = Correlation::from(&piece);
        let mut message = serenity::Message::default();
        message.channel_id = ChannelId::new(7);
        message.author.id = UserId::new(9);
        message.embeds.push(
            serde_json::from_value(serde_json::json!({"footer":{"text":piece.correlation}}))
                .unwrap(),
        );
        message.content = payload.into();
        assert!(expected.matches(&message, 7, 9));
        message.content = payload.trim_end().into();
        assert!(expected.matches(&message, 7, 9));
        assert!(!expected.matches(&message, 8, 9));
        assert!(!expected.matches(&message, 7, 8));
        for other in ["one\ntwo", "  one two", "  one\ntwO"] {
            message.content = other.into();
            assert!(!expected.matches(&message, 7, 9));
        }
        message.content = payload.trim_end().into();
        message.embeds.clear();
        assert!(!expected.matches(&message, 7, 9));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agy_delivery_projects_one_release_and_preserves_the_next_episode() {
        use crate::services::discord::turn_finalizer::tests::with_isolated_runtime_root;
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
            discord::increment_global_active(&shared, "agy fixture a");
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
            discord::increment_global_active(&shared, "agy fixture b");
            assert!(start_view(&shared, &http, channel, msg_b, "agy fixture b").await);
            AgyProjection(shared.clone())
                .apply(lease, Effect::ReleaseLease)
                .await
                .unwrap();
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
            let live = shared.mailbox_peek(channel).unwrap().snapshot().await;
            assert_eq!(live.active_user_message_id, Some(msg_b));
            assert!(Arc::ptr_eq(&live.cancel_token.unwrap(), &token_b));
            assert_eq!(
                shared
                    .turn_view_reconciler
                    .ops()
                    .iter()
                    .filter_map(|op| {
                        (op.emoji == '⏳' && !op.add).then_some(op.target.message_id)
                    })
                    .collect::<Vec<_>>(),
                [msg_a]
            );
        })
        .await;
    }
}

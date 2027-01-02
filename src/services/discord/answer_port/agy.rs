#[path = "agy/recovery.rs"]
pub mod recovery;
use crate::services::tui_o::writer::PostedAnswer;
use std::num::NonZeroU64;

use super::{DiscordPort, GatewayPort, PostOutcome, confirm, serenity};
use crate::domain::ids::ChannelId;
use crate::services::chat::agy_delivery::projection::execution_of;
use crate::services::chat::agy_delivery::{Evidence, Piece, Post, Transport, hash, hash_echo};
use crate::services::chat::http::message_text;
use crate::services::cluster::intake_router_hook::owner_record::output::{Artifact, Scope};
use adk_runtime::services::discord_http::admitted;
use serenity::{Channel, ChannelType, GetMessages, Nonce, Permissions};

#[derive(Clone)]
pub(super) struct Correlation {
    pub(super) nonce: String,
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
            && hash_echo(message_text(message)) == echo_hash
    }
}

fn evidence(message: serenity::Message) -> Evidence {
    Evidence {
        id: message.id.into(),
        channel: message.channel_id.get(),
        bot: message.author.id.get(),
        content: message_text(&message).to_owned(),
    }
}

impl GatewayPort {
    fn recorded_origin(&self, channel: u64, piece: &Piece) -> Option<Artifact> {
        piece.output_origin.clone().or_else(|| {
            let scope = self.owner.clone()?;
            let execution = execution_of(channel, &scope.provider);
            Scope { execution, ..scope }.stamp_for(channel)
        })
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
        PostOutcome::Withheld(reason) | PostOutcome::NotSent(reason, _) => Post::Withheld(reason),
        PostOutcome::Uncertain(reason) => Post::Unknown(reason),
    }
}

impl Transport for GatewayPort {
    fn channel_store(&self) -> Option<(&sqlx::PgPool, &str)> {
        let scope = self.owner.as_ref()?;
        Some((&scope.pool, &scope.provider))
    }

    async fn answer_display(
        &self,
        channel: u64,
        turn: Option<(i64, i64)>,
        text: &str,
    ) -> Option<String> {
        DiscordPort::answer_display(self, channel, turn, text).await
    }

    fn recorded_answer(&self, channel: u64, start_ms: i64, posted: Option<PostedAnswer>) {
        self.answer_event(channel, start_ms, posted);
    }

    fn recorded_turn_posted(&self, channel: u64, refusal: Option<&str>) {
        use crate::services::agy_acp::dialect::Dialect;
        if self
            .owner
            .as_ref()
            .and_then(|scope| Dialect::named(&scope.provider))
            .is_some_and(Dialect::reports_classifier_refusal)
        {
            self.claude_turn_posted(channel, refusal);
        }
    }

    fn alarm_router(&self) -> Option<crate::services::tui_o::alarm::AlarmRouter> {
        use crate::services::tui_o::{alarm::AlarmRouter, channel_policy::tui_o_of};
        let scope = self.owner.as_ref()?;
        let config = crate::config_live_reload::current();
        let provider = crate::domain::provider::ProviderKind::from_str(&scope.provider)
            .filter(|provider| provider.as_str() == scope.provider);
        Some(
            AlarmRouter::for_process(
                config.as_ref().map(|config| tui_o_of(config)),
                Some(scope.pool.clone()),
            )
            .with_provider(provider)
            .with_verified_input(self.verified_alarm_input),
        )
    }

    fn bot(&self) -> Option<NonZeroU64> {
        NonZeroU64::new(self.bot_id)
    }

    async fn post(&self, channel: u64, piece: &Piece) -> Post {
        if piece.payload_hash != hash(&piece.payload) {
            return Post::Withheld("agy output payload hash changed".into());
        }
        let origin = self.recorded_origin(channel, piece);
        if let Some((filename, bytes)) = &piece.attachment {
            let outcome = self
                .post_unit_attachment(
                    channel,
                    piece.payload.clone(),
                    origin,
                    piece.reply_to,
                    bytes.clone(),
                    filename.clone(),
                )
                .await;
            return post_result(outcome, "attachment");
        }
        let verified = match (piece.title, piece.reply_to) {
            (Some("답변 확인" | "모델 확인"), Some(id)) => {
                match (self.verified_alarm_input, &self.owner) {
                    (Some(input), _) => input == (channel, id),
                    (None, Some(scope)) => scope.verified_foreground(channel, id).await,
                    _ => false,
                }
            }
            _ => false,
        };
        let port = Self {
            title: piece.title,
            agy_correlation: Some(Correlation::from(piece)),
            preview_source: (!piece.source.is_empty()).then(|| {
                ChannelId::new(
                    crate::services::tui_o::cutover::intake_route::agy_parent(channel)
                        .unwrap_or(channel),
                )
            }),
            reply_to: piece.reply_to.filter(|_| piece.title != Some("모델 확인")),
            resend_to: piece.reply_to.filter(|_| verified),
            ..self.clone()
        };
        let result = port
            .post_origin(channel, piece.payload.clone(), origin)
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
        let messages = admitted(serenity::ChannelId::new(channel).messages(&*self.http, page))
            .await
            .map_err(|error| error.to_string())?;
        Ok(messages.into_iter().map(evidence).collect())
    }

    async fn history_message(
        &self,
        channel: u64,
        id: NonZeroU64,
    ) -> Result<Option<Evidence>, String> {
        crate::services::chat::agy_delivery::LiveTransport::activity(self, channel, id).await
    }

    async fn check_history_access(&self, channel: u64) -> Result<(), String> {
        let http = &*self.http;
        let mut channel = match admitted(http.get_channel(serenity::ChannelId::new(channel)))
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
        let member =
            admitted(http.get_member(channel.guild_id, serenity::UserId::new(self.bot_id)))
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

impl crate::services::chat::agy_delivery::LiveTransport for GatewayPort {
    async fn activity(&self, channel: u64, id: NonZeroU64) -> Result<Option<Evidence>, String> {
        use super::http_status;
        match admitted(
            self.http
                .get_message(serenity::ChannelId::new(channel), id.into()),
        )
        .await
        {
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
        if next.nonce != previous.nonce || hash(&next.payload) != next.payload_hash {
            return Post::Withheld("agy activity payload or nonce changed".into());
        }
        let echo_hash = hash_echo(&next.payload);
        let http = self.http.clone();
        let payload = next.payload.clone();
        let title = next.title;
        let bot = self.bot_id;
        let request = async move {
            let edit = serenity::EditMessage::new()
                .content(payload)
                .allowed_mentions(serenity::CreateAllowedMentions::new());
            let embed = title.map(crate::domain::outbound::intent::notice_embed);
            let edit =
                crate::services::chat::http::with_embed(serde_json::json!(edit), embed.as_ref());
            match crate::services::chat::http::dispatch_channel_edit(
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
            self.recorded_origin(channel, next),
            request,
        )
        .await;
        post_result(result, "activity edit")
    }
}

#[cfg(test)]
#[path = "agy/tests"]
mod tests {
    use super::*;
    use crate::domain::ids::{MessageId, UserId};
    use crate::domain::provider::ProviderKind;
    use crate::services::chat;
    use crate::services::chat::agy_delivery::projection::AgyProjection;
    use crate::services::chat::agy_delivery::{Projection, TurnLease};
    use crate::services::provider::CancelToken;
    use crate::services::tui_o::store::agy_delivery::TurnKey;
    use std::sync::Arc;

    #[cfg(unix)]
    #[tokio::test]
    async fn boot_recovers_two_relays_with_one_bot_identity_pg() {
        use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
        use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
        use crate::services::agy_acp::relay::{Header, Relay};
        use crate::services::chat::agy_delivery::{autonomous, boot_recovery};
        use crate::services::chat::test_fixtures::{discord_http::MockDiscord, discord_user_json};
        use crate::services::tui_o::{cutover, ownership};
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _hosts = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        for (provider, pane) in [
            (ProviderKind::Claude, CodexTui),
            (ProviderKind::Codex, ClaudeTui),
        ] {
            let _boot = cutover::test_override::force_channels(&[(83101, pane), (83102, pane)]);
            let mut shared =
                crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
                    Some(pool.clone()),
                );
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
        use crate::services::chat::agy_delivery::QueueEvidence;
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
            let mut shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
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
            title: None,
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
        message.channel_id = serenity::ChannelId::new(7);
        message.author.id = serenity::UserId::new(9);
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
        message.content.clear();
        message.embeds = serde_json::from_value(serde_json::json!([
            {"type":"rich","title":"답변 중단","color":0x3498DB,"description":payload}
        ]))
        .unwrap();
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
        use crate::services::chat::agy_delivery::{Effect, TranscriptSource};
        use crate::services::chat::shared_state::ChannelOwners;
        use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
        use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let base = root.path().canonicalize().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        let mut shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
        let namespace = format!("antigravity/{}", shared.token_hash);
        let active = ActivationRoot::activate(&authority, &base, &namespace).unwrap();
        assert!(
            shared
                .restart
                .native_channel_owners
                .set(ChannelOwners::new(active).unwrap())
                .is_ok()
        );
        shared.turn_view_reconciler.record_test_reactions(
            crate::services::chat::outbound::bot_http::test_outbound(Arc::new(
                serenity::Http::new("fixture-token"),
            )),
        );
        let projection = AgyProjection(shared);
        let channel = ChannelId::new(8_339);
        let mut config = crate::config::Config::default();
        config.agents = serde_yaml::from_str(
            "[{id: relay, name: Relay, provider: antigravity, channels: {antigravity: '8339'}}]",
        )
        .unwrap();
        crate::config_live_reload::install(config);
        let discord =
            chat::test_fixtures::discord_http::MockDiscord::channel_with_first_post_error(
                channel.get(),
                false,
            )
            .await;
        let _http = crate::services::chat::state::test_rest::install(discord.http.clone());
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
            person_wrote: true,
            resumed: vec![(
                stopped,
                crate::services::tui_input::human_frame::idle("user", "7", "resumed question"),
            )],
            typing_bot: Some("fixture".into()),
            session_key: "acp-projection".into(),
            logical_channel: channel.get(),
            channel_name: None,
            dispatch_id: None,
            user_text: "original input".into(),
            started_at: chrono::Utc::now().to_rfc3339(),
            channel_context: true,
            default_usage_profile: false,
            usage_profile_id: None,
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
                use chat::marks::TurnViewTarget;
                for message in [stopped, steered] {
                    let message = MessageId::new(message);
                    let target = TurnViewTarget::intake_user_message(channel, message);
                    assert!(view.note_early_for_tests(&projection.0, target).await);
                }
                let user = UserId::new(7);
                let message = MessageId::new(id);
                let turn = token.clone();
                assert!(
                    chat::mailbox_try_start_turn(&projection.0, channel, turn, user, message).await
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
                if id == stopped {
                    let known = chat::runtime_store::dispatched::read(
                        &projection.0.provider,
                        ChannelId::new(steered),
                    );
                    assert!(known.contains(&steered) && !known.contains(&id));
                }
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
                let origins: Vec<String> =
                    sqlx::query_scalar("SELECT consumed_origin_ids FROM turns WHERE turn_id=$1")
                        .bind(&turn)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                assert!(origins.contains(&crate::db::turns::human_origin(&turn)));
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
                let sent = discord.successful_requests_for(channel.get());
                assert_eq!(
                    sent.iter()
                        .filter(|r| r.starts_with("POST ")
                            && r.contains("resumed question")
                            && r.contains("다시 보내기"))
                        .count(),
                    1,
                    "{sent:?}"
                );
                assert!(
                    chat::mailbox_ops::mailbox_queue_snapshots(&projection.0)
                        .await
                        .get(&channel)
                        .is_none_or(Vec::is_empty)
                );
            }
        }
        pool.close().await;
        db.drop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn late_declined_steer_returns_to_queue_once_pg() {
        codex_steers_pg("late").await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_steers_are_judged_only_by_their_own_turn_pg() {
        codex_steers_pg("joined").await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stopped_codex_returns_only_the_steer_after_the_partial_reply_pg() {
        for case in ["stopped", "streamed", "grouped"] {
            codex_steers_pg(case).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn expired_lane_permission_returns_only_the_unread_instruction_pg() {
        codex_steers_pg("expired").await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn late_injected_steer_blocks_thread_reentry_pg() {
        codex_steers_pg("retry").await;
    }

    #[cfg(unix)]
    async fn codex_steers_pg(answer: &str) {
        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::services::agy_acp::recorded_steering::{SteeringOffer, active};
        use crate::services::agy_acp::relay::{
            Action, Controller, Direction, Header, Prefix, Record, Relay, output, steering_tests,
        };
        use crate::services::tui_input::human_frame;
        use crate::services::turn_orchestrator::{
            QueuePersistenceContext,
            queued_head::{root_test_support::queue, v2::Fault},
        };
        use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};
        use serde_json::{Value, json};
        use std::process::Stdio;

        const THREAD: &str = "019b0a2c-7a3e-7c11-8b52-3f1e0d9c4a77";
        const AGENT: &str = r#"while IFS= read -r line; do
            id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
            case "$line" in
                *'"initialize"'*) reply='{"agentInfo":{"name":"@agentclientprotocol/codex-acp"}}';;
                *fixture/inject*) id=$steer; steer=; reply='{"outcome":"injected"}';;
                *fixture/text*) printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"019b0a2c-7a3e-7c11-8b52-3f1e0d9c4a77","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"partial"}}}}'; continue;;
                *fixture/ask*) printf '%s\n' '{"jsonrpc":"2.0","id":"ask","method":"session/request_permission","params":{"sessionId":"019b0a2c-7a3e-7c11-8b52-3f1e0d9c4a77","options":[{"kind":"allow_once","optionId":"allow_once"},{"kind":"reject_once","optionId":"cancel"}],"toolCall":{"toolCallId":"call","kind":"execute"}}}'; continue;;
                *'"outcome":"cancelled"'*) id=$prompt; reply='{"stopReason":"cancelled"}';;
                *_session/steering*) if [ "$1" = late ] || [ "$1" = retry ]; then steer=$id; continue; fi
                    reply='{"outcome":"injected"}';;
                *session/prompt*) prompt=$id; continue;;
                *session/cancel*) id=$prompt; reply='{"stopReason":"cancelled"}';;
                *) [ -n "$steer" ] && printf '{"jsonrpc":"2.0","id":%s,"result":{"outcome":"promptRequired"}}\n' "$steer"
                    id=$prompt; reply='{"stopReason":"end_turn"}';;
            esac
            printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$reply"
        done"#;

        async fn send(
            controller: &mut Controller,
            (intent, key): (Value, String),
            id: Option<u64>,
            (method, params): (&str, Value),
        ) {
            let cause = controller.intent(intent).await.unwrap().start;
            let mut raw = json!({"jsonrpc":"2.0","method":method,"params":params});
            let mut direction = Direction::Notification;
            if let Some(id) = id {
                raw["id"] = id.into();
                direction = Direction::Request;
            }
            let action = Action {
                key,
                cause,
                members: Vec::new(),
                direction,
                rpc_id: id.map(Value::from),
                raw: format!("{raw}\n").into_bytes(),
            };
            controller.accept(action).await.unwrap();
        }

        let host = crate::config::pin_runtime_host_for_test();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        let own = Arc::get_mut(&mut shared).unwrap();
        own.provider = ProviderKind::Codex;
        own.owner_wake = |_, _| {};
        let channel = ChannelId::new(8_834_501);
        let mailbox = shared.mailbox(channel);
        let context = QueuePersistenceContext::new(&shared.provider, &shared.token_hash, None);
        mailbox.v2_ensure_channel(&context, channel).await.unwrap();
        let [opening, mut first, mut second] = [511, 512, 513].map(|id| 940_000_008_834_000 + id);
        let expired = answer == "expired";
        if expired {
            [first, second] = [1, 2].map(|id| crate::domain::human_input::SYNTHETIC_KEY_BASE + id);
        }
        let key = TurnKey {
            destination: channel.into(),
            id: MessageId::new(opening).into(),
            nonce: uuid::Uuid::new_v4(),
        };
        let dir = host.root.path().join("relay");
        let mut header = Header::new(channel.get(), uuid::Uuid::new_v4(), "fixture".into());
        header.owner_node = Some("fixture-node".into());
        sqlx::query(
            "INSERT INTO sessions
                 (session_key, provider, status, identity_kind, discord_token_hash, channel_id,
                  instance_id, active_turn_nonce, hosted_execution)
             VALUES ('codex-steers','codex','turn_active','discord_channel',$1,$2,
                     'fixture-node',$3,jsonb_build_object('execution_nonce',$4::text))",
        )
        .bind(&shared.token_hash)
        .bind(channel.to_string())
        .bind(key.nonce.to_string())
        .bind(header.execution_nonce.simple().to_string())
        .execute(&pool)
        .await
        .unwrap();
        let child = tokio::process::Command::new("/bin/sh")
            .args(["-c", AGENT, "agent", answer])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let relay = Relay::create(&dir, header.clone()).unwrap();
        let running = tokio::spawn(relay.run(child));
        let mut controller = Controller::attach(&dir, &header).await.unwrap();
        let hello = (json!("initialize"), "setup:1".to_owned());
        send(&mut controller, hello, Some(1), ("initialize", json!({}))).await;
        poll_within(
            async || {
                let mut log = Prefix::open(&dir, &header).unwrap();
                let end = log.durable_end().unwrap();
                std::iter::from_fn(|| log.next_until(end).unwrap())
                    .any(|entry| matches!(entry.record, Record::Inbound { .. }))
                    .then_some(())
                    .ok_or_else(|| "the adapter has not answered".into())
            },
            WAIT_CAP,
            "the adapter names itself",
        )
        .await
        .unwrap();
        let same = human_frame::idle("lane-user", "200", "same words");
        let grouped = answer == "grouped";
        let stopped = matches!(answer, "stopped" | "streamed" | "grouped");
        let other = human_frame::idle("second-user", "201", "follow-up");
        let turn = |id: &str| {
            let end = if stopped && id == "t1" {
                "turn_aborted"
            } else {
                "task_complete"
            };
            let at = chrono::Utc::now().to_rfc3339();
            let event = |payload: Value| {
                json!({"timestamp":at,"type":"event_msg","payload":payload}).to_string() + "\n"
            };
            let heard = |text: &str| {
                let item = json!({"type":"UserMessage","content":[{"type":"text","text":text}]});
                event(json!({"type":"item_completed","turn_id":id,"item":item}))
            };
            [
                event(json!({"type":"task_started","turn_id":id,"root_turn_id":id})),
                heard("opening words"),
                heard(&same),
                if stopped && !grouped {
                    event(json!({"type":"agent_message","message":"partial reply","turn_id":id}))
                } else {
                    String::new()
                },
                if grouped {
                    heard(&other)
                } else if stopped {
                    heard(&same)
                } else {
                    String::new()
                },
                event(json!({"type":end,"turn_id":id})),
            ]
            .concat()
        };
        let sessions = host.codex_home.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let path = sessions.join(format!("rollout-2026-12-27T00-00-00-{THREAD}.jsonl"));
        let meta = json!({"type":"session_meta","payload":{"id":THREAD,"cwd":"/tmp"}});
        let before = format!("{meta}\n{}", turn("t0"));
        std::fs::write(&path, &before).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let prompt = (output::prompt_intent(key), output::prompt_action(key));
        let params = json!({"sessionId":THREAD,"prompt":[{"type":"text","text":"opening words"}]});
        let ask = ("session/prompt", params);
        send(&mut controller, prompt, Some(2), ask).await;
        let gateway = crate::services::tui_o::ownership::gate("codex").acquired();
        let _seat = steering_tests::seat(&mut controller, &dir, &header, key, gateway).await;
        let sent = match answer {
            "late" | "retry" => &[first][..],
            _ => &[first, second],
        };
        let mut asked = 0;
        for &message in sent {
            if expired && message == second {
                for step in ["fixture/text", "fixture/ask"] {
                    let intent = (json!(step), step.to_owned());
                    send(&mut controller, intent, None, (step, json!({}))).await;
                }
                asked = poll_within(
                    async || {
                        let mut log = Prefix::open(&dir, &header).unwrap();
                        let end = log.durable_end().unwrap();
                        std::iter::from_fn(|| log.next_until(end).unwrap())
                            .find(|entry| {
                                matches!(&entry.record, Record::Inbound { raw, .. }
                                    if String::from_utf8_lossy(raw).contains("request_permission"))
                            })
                            .map(|entry| entry.span.start)
                            .ok_or_else(|| "the agent has not asked".into())
                    },
                    WAIT_CAP,
                    "the agent asks for permission",
                )
                .await
                .unwrap();
            }
            let seat = active(channel.get()).unwrap();
            let follow = grouped && message == second;
            let same = if follow { &other } else { &same };
            let saved = stopped.then(|| {
                use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;
                let quote = if follow {
                    "second quote"
                } else {
                    "quoted reply"
                };
                let reply = Some(quote.to_owned());
                let mut input = chat::mailbox_ops::soft_input(
                    message.into(),
                    UserId::new(if follow { 201 } else { 200 }),
                    if follow { "follow-up" } else { "same words" }.into(),
                    Some(&json!({"human_input":{"origin_id":"original"}})),
                    Some("discord"),
                    if grouped {
                        RetryPromptContext::raw(reply).encode()
                    } else {
                        reply
                    },
                );
                input.has_reply_boundary = true;
                input.pending_uploads.push("attachment".into());
                chat::agy_delivery::projection::save_steering(channel, same, &input).unwrap()
            });
            let saved = if expired {
                Some(crate::services::agy_acp::steering::LANE_INPUT.to_owned())
            } else {
                saved
            };
            let offer = |id| {
                seat.offer(
                    &pool,
                    &shared.token_hash,
                    id,
                    (same.clone(), saved.clone()),
                    |act| {
                        act();
                        true
                    },
                    chat::runtime_store::dispatched::record_joined,
                )
            };
            if answer == "retry" {
                use chat::runtime_store::dispatched;
                let id = MessageId::new(message);
                assert_eq!(offer(opening).await, SteeringOffer::Joined);
                assert!(!dispatched::joined(
                    &shared.provider,
                    MessageId::new(opening)
                ));
                assert_eq!(offer(message).await, SteeringOffer::Held);
                assert!(!dispatched::joined(&shared.provider, id));
                let inject = (json!("inject"), "inject".to_owned());
                send(&mut controller, inject, None, ("fixture/inject", json!({}))).await;
                poll_within(
                    async || match offer(message).await {
                        SteeringOffer::Joined => Ok(()),
                        SteeringOffer::Held => Err("waiting for late injection".into()),
                        SteeringOffer::Queue => panic!("accepted input was returned"),
                    },
                    WAIT_CAP,
                    "late steering accepted",
                )
                .await
                .unwrap();
                assert!(dispatched::joined(&shared.provider, id));
                assert!(
                    !chat::mailbox_try_start_turn(
                        &shared,
                        ChannelId::new(message),
                        Arc::new(CancelToken::new()),
                        UserId::new(200),
                        id
                    )
                    .await
                );
            } else {
                let expected = if answer == "late" {
                    SteeringOffer::Held
                } else {
                    SteeringOffer::Joined
                };
                assert_eq!(offer(message).await, expected);
            }
        }
        if answer == "streamed" {
            send(
                &mut controller,
                (json!("text"), "text".into()),
                None,
                ("fixture/text", json!({})),
            )
            .await;
        }
        if stopped {
            let cancel = (
                json!({"kind":"recorded_cancel","prompt":2,"explicit":true}),
                format!("cancel:{}", output::prompt_action(key)),
            );
            send(
                &mut controller,
                cancel,
                None,
                ("session/cancel", json!({"sessionId":THREAD})),
            )
            .await;
        } else if expired {
            let refusal =
                json!({"jsonrpc":"2.0","id":"ask","result":{"outcome":{"outcome":"cancelled"}}});
            let action = Action {
                key: format!("expired:reply:{asked}"),
                cause: asked,
                members: Vec::new(),
                direction: Direction::Response,
                rpc_id: Some("ask".into()),
                raw: format!("{refusal}\n").into_bytes(),
            };
            controller.accept(action).await.unwrap();
        } else {
            let finish = (json!("finish"), "finish".to_owned());
            send(&mut controller, finish, None, ("fixture/finish", json!({}))).await;
        }
        let prompt = poll_within(
            async || {
                output::recorded_prompt(&dir, &header, key)
                    .unwrap()
                    .filter(|prompt| prompt.terminal.is_some())
                    .ok_or_else(|| "the recorded turn is still open".into())
            },
            WAIT_CAP,
            "the recorded turn ends",
        )
        .await
        .unwrap();
        running.abort();

        let projection = AgyProjection(shared.clone());
        let settled = async || {
            let found = projection.steering(&prompt).await.unwrap();
            (found.joined, found.refused, found.unread)
        };
        if answer == "retry" {
            pool.close().await;
            return db.drop().await;
        }
        if expired {
            for _ in 0..2 {
                assert_eq!(settled().await, ([first].into(), false, true));
            }
            pool.close().await;
            return db.drop().await;
        }
        if answer == "late" {
            let fault = async |next| {
                let set = mailbox.v2_request(move |slot| {
                    slot.as_mut().unwrap().fault = next;
                    Ok(())
                });
                set.await.unwrap();
            };
            fault(Fault::Before).await;
            let held = projection.steering(&prompt).await;
            fault(Fault::None).await;
            assert!(queue(&mailbox).await.is_empty());
            assert!(held.is_err(), "an unsaved input was settled as consumed");
            for _ in 0..2 {
                let found = (settled().await, queue(&mailbox).await);
                let waiting = vec![(first, "same words".to_owned())];
                assert_eq!(found, (([].into(), false, false), waiting));
            }
            pool.close().await;
            return db.drop().await;
        }
        let joined =
            |id| chat::runtime_store::dispatched::joined(&shared.provider, MessageId::new(id));
        assert!(joined(first) && joined(second));
        let found = (settled().await, queue(&mailbox).await);
        let unread = ([first, second].into(), false, true);
        assert_eq!(found, (unread, Vec::new()));

        std::fs::write(path, [before, turn("t1")].concat()).unwrap();
        for _ in 0..2 {
            if grouped {
                assert_eq!(settled().await, ([].into(), false, false));
                assert_eq!(queue(&mailbox).await.len(), 2);
                let (front, followers) = mailbox
                    .v2_request(|slot| {
                        let queue = slot.as_ref().unwrap();
                        Ok((queue.front().unwrap().1, queue.followers()))
                    })
                    .await
                    .unwrap();
                assert_eq!(front.resumed_from, Some(key.id.get()));
                let joined = crate::services::chat::input::dispatch::joined_intervention(
                    front,
                    &followers,
                    (std::time::SystemTime::now(), std::time::Instant::now()),
                );
                assert!(!joined.text.contains("agentdesk.retry-prompt"));
                crate::services::codex_tui::input::plan_prompt_submit(&joined.text).unwrap();
                let mut text = joined.text.as_str();
                for part in [
                    "200",
                    "quoted reply",
                    "same words",
                    "201",
                    "second quote",
                    "follow-up",
                ] {
                    text = text.split_once(part).unwrap().1;
                }
                continue;
            }
            if answer == "streamed" {
                assert_eq!(settled().await, ([first, second].into(), false, true));
                assert!(queue(&mailbox).await.is_empty());
                continue;
            }
            assert_eq!(settled().await, ([first].into(), false, stopped));
            assert!(joined(first) && !joined(second));
            let waiting = [(second, "same words".to_owned())];
            assert_eq!(queue(&mailbox).await, waiting);
        }
        if answer == "stopped" {
            let queues = chat::mailbox_ops::mailbox_queue_snapshots(&shared).await;
            let item = &queues[&channel][0];
            assert!(item.has_reply_boundary);
            assert_eq!(item.reply_context.as_deref(), Some("quoted reply"));
            assert_eq!(item.pending_uploads, ["attachment"]);
            let source = &item.source_message_queued_generations[0];
            assert_eq!(source.origin.as_deref(), Some("discord"));
            assert_eq!(source.origin_id.as_deref(), Some("original"));
        }
        pool.close().await;
        db.drop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn official_mode_waits_for_a_ready_conversation_pg() {
        use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::services::chat::agy_delivery::Entry;
        use crate::services::chat::official_range;
        use crate::services::chat::session_termination::restart_recovery::Selected;
        use crate::services::session_host::{HostKind, terminal_choice, thread_host};
        use terminal_choice::{Mode, saved_mode, switch_mode};

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        for (provider, channel, ready) in [
            (ProviderKind::Claude, 8_834_611, true),
            (ProviderKind::Codex, 8_834_612, true),
            (ProviderKind::Claude, 8_834_613, false),
        ] {
            let mut shared =
                crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
                    Some(pool.clone()),
                );
            Arc::get_mut(&mut shared).unwrap().provider = provider;
            let projection = AgyProjection(shared);
            let owner = test_support::owner(&channel.to_string());
            let mut record = test_support::record(&owner, "opening", HostedState::Bound);
            record.location.as_mut().unwrap().host = HostKind::HerdrCore.as_str().into();
            thread_host::begin_move(channel, HostKind::HerdrCore, None, Some(Mode::Stream));
            let place = (root.path(), None);
            let entered = projection.enter_conversation(&record, "opened", place, Entry::Fresh);
            entered.await.unwrap();
            let modes = || (switch_mode(channel), saved_mode(channel));
            assert_eq!(modes(), (Some(Mode::Stream), None));
            if ready {
                projection.conversation_ready(&record).await.unwrap();
            } else {
                official_range::abandon(&pool, Selected::Vacant, channel).await;
            }
            assert_eq!(modes(), (None, ready.then_some(Mode::Stream)));
        }
        pool.close().await;
        db.drop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn autonomous_turn_without_a_source_is_received_once_pg() {
        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::db::turns::{TerminalOutcome, discord_turn_id};
        use crate::services::chat::shared_state::ChannelOwners;
        use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let base = root.path().canonicalize().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        let mut shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Claude;
        let namespace = format!("claude/{}", shared.token_hash);
        let active = ActivationRoot::activate(&authority, &base, &namespace).unwrap();
        let owners = ChannelOwners::new(active).unwrap();
        assert!(shared.restart.native_channel_owners.set(owners).is_ok());
        let projection = AgyProjection(shared);
        let channel = 8_341;
        let execution = uuid::Uuid::new_v4();
        let lease = TurnLease {
            key: TurnKey::autonomous(NonZeroU64::new(channel).unwrap(), execution, 77),
            revision: NonZeroU64::MIN,
        };
        let mut confirmed = Vec::new();
        for _ in 0..2 {
            confirmed.push(
                projection
                    .confirm_delivery(
                        lease,
                        (execution, &[], None),
                        TerminalOutcome::Completed,
                        Some("late answer"),
                        (&[], [0; 32]),
                        (None, Default::default()),
                    )
                    .await,
            );
        }
        assert_eq!(confirmed, [Ok(()), Ok(())]);
        let rows: Vec<(String, bool)> = sqlx::query_as(
            "SELECT turn_id, started_at=finished_at AND started_at=terminal_confirmed_at
               FROM turns",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let turn = discord_turn_id(channel, lease.key.id.get());
        assert_eq!(rows, [(turn, true)]);
        pool.close().await;
        db.drop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recorded_completion_cut_after_its_receipt_is_finished_once_pg() {
        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::db::turns::{TerminalOutcome, discord_turn_id};
        use crate::services::chat::agy_delivery::TranscriptSource;
        use crate::services::chat::shared_state::ChannelOwners;
        use crate::services::chat::turn_end_wip_warning::{stash_scope, store};
        use crate::services::observability::retention::prune_quality_events_with_turn_rollup;
        use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
        use adk_engine::services::maintenance::jobs::db_retention::db_retention_job;
        use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let base = root.path().canonicalize().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        let mut shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
        let namespace = format!("antigravity/{}", shared.token_hash);
        let active = ActivationRoot::activate(&authority, &base, &namespace).unwrap();
        let owners = ChannelOwners::new(active).unwrap();
        assert!(shared.restart.native_channel_owners.set(owners).is_ok());
        shared.turn_view_reconciler.record_test_reactions(
            crate::services::chat::outbound::bot_http::test_outbound(Arc::new(
                serenity::Http::new("fixture-token"),
            )),
        );
        let projection = AgyProjection(shared);
        let provider = ProviderKind::Antigravity;
        let channel = 8_340;
        let source = TranscriptSource {
            person_wrote: false,
            resumed: Vec::new(),
            typing_bot: Some("fixture".into()),
            session_key: "acp-cut".into(),
            logical_channel: channel,
            channel_name: None,
            dispatch_id: None,
            user_text: "original input".into(),
            started_at: chrono::Utc::now().to_rfc3339(),
            channel_context: true,
            default_usage_profile: false,
            usage_profile_id: None,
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
                (940_000_000_008_201, done, &workspace, "answer"),
                (940_000_000_008_202, done, &workspace, "NO_REPLY"),
                (940_000_000_008_203, stopped, &clean, "partial"),
                (retired, done, &workspace, "plain"),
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
                        Some(body),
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
                let (answer, results, completions, warning): (
                    Option<String>,
                    i64,
                    i64,
                    Option<String>,
                ) = sqlx::query_as(
                    "SELECT (SELECT assistant_message FROM session_transcripts WHERE turn_id=$1),
                        (SELECT count(*) FROM session_transcripts,
                                jsonb_array_elements(events_json) e
                          WHERE turn_id=$1 AND e->>'kind'='result'),
                        (SELECT count(*) FROM agent_quality_event
                          WHERE source_event_id=$1 AND event_type='turn_complete'),
                        (SELECT value FROM kv_meta WHERE key=$2)",
                )
                .bind(&turn)
                .bind(format!(
                    "turn_end_wip_warning:{}",
                    stash_scope(&provider, channel)
                ))
                .fetch_one(&pool)
                .await
                .unwrap();
                let next = if cwd == &workspace {
                    workspace.as_str()
                } else {
                    "unseen warning"
                };
                let warned = warning.is_some_and(|text| text.contains(next));
                seen.push((answer, results, completions, warned));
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
            ("answer", 1, 1, true),
            ("NO_REPLY", 1, 1, true),
            ("partial", 0, 0, true),
            ("plain", 1, 1, true),
        ];
        assert_eq!(
            seen,
            expected.map(|(answer, results, completions, warned)| {
                (Some(answer.to_string()), results, completions, warned)
            })
        );
        pool.close().await;
        db.drop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agy_delivery_projects_one_release_and_preserves_the_next_episode() {
        use crate::services::chat::agy_delivery::Effect;
        use crate::services::chat::finish::test_support::with_isolated_runtime_root;
        use std::sync::atomic::Ordering;

        with_isolated_runtime_root(|| async {
            let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
            let channel = ChannelId::new(827_403_001);
            let token_a = Arc::new(CancelToken::new());
            let token_b = Arc::new(CancelToken::new());
            let msg_a = MessageId::new(827_403_000_000_002);
            let msg_b = MessageId::new(827_403_000_000_003);
            let user = UserId::new(827_403_004);
            assert!(
                chat::mailbox_try_start_turn(&shared, channel, token_a.clone(), user, msg_a).await
            );
            chat::bot_runtime::increment_global_active(&shared, "agy fixture a");
            let http = Arc::new(serenity::Http::new("fixture-token"));
            shared.turn_view_reconciler.record_test_reactions(
                crate::services::chat::outbound::bot_http::test_outbound(http.clone()),
            );
            let start_view = chat::marks::note_intake_turn_started_current_with_attempt;
            assert!(
                start_view(&shared, channel, msg_a, "agy fixture a")
                    .await
                    .delivered()
            );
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
                chat::mailbox_try_start_turn(&shared, channel, token_b.clone(), user, msg_b).await
            );
            chat::bot_runtime::increment_global_active(&shared, "agy fixture b");
            assert!(
                start_view(&shared, channel, msg_b, "agy fixture b")
                    .await
                    .delivered()
            );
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

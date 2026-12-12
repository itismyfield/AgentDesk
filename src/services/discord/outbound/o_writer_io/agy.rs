use std::num::NonZeroU64;

use super::{GatewayPort, PostOutcome, confirm, serenity};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::writer::agy_delivery::{Evidence, Piece, Post, Transport, hash};
use serenity::{
    Channel, ChannelId, ChannelType, CreateEmbed, CreateEmbedFooter, CreateMessage, GetMessages,
    Nonce, Permissions, UserId,
};

#[derive(Clone)]
pub(super) struct Correlation {
    token: String,
    payload_hash: [u8; 32],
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
            && hash(&message.content) == self.payload_hash
    }
}

impl Transport for GatewayPort {
    fn bot(&self) -> Option<NonZeroU64> {
        NonZeroU64::new(self.bot_id)
    }

    async fn prepare_post(
        &self,
        channel: u64,
        piece: &Piece,
    ) -> Result<impl Future<Output = Post> + Send, String> {
        if self
            .owner
            .as_ref()
            .is_some_and(|scope| scope.provider != ProviderKind::Antigravity.as_str())
            || piece.payload_hash != hash(&piece.payload)
        {
            return Err("agy output scope or payload hash changed".into());
        }
        let port = Self {
            agy_correlation: Some(Correlation {
                token: piece.correlation.clone(),
                payload_hash: piece.payload_hash,
            }),
            reply_to: None,
            ..self.clone()
        };
        let payload = piece.payload.clone();
        let post = super::owner_guarded(
            self.owner.clone(),
            channel,
            piece.payload.clone(),
            piece.output_origin.clone(),
            async move { super::DiscordPort::post(&port, channel, payload).await },
        )
        .await?;
        Ok(async move {
            match post.await {
                PostOutcome::Created(message) => {
                    NonZeroU64::new(message.id).map_or(Post::Unknown, Post::Created)
                }
                PostOutcome::Refused(status) => {
                    Post::NotSent(format!("agy Discord POST refused ({status})"))
                }
                PostOutcome::Withheld(reason) => Post::NotSent(reason),
                PostOutcome::Uncertain(_) => Post::Unknown,
            }
        })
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

fn correlation(message: &serenity::Message) -> Option<&str> {
    let footer = message.embeds.first()?.footer.as_ref()?;
    Some(&footer.text)
}

pub use projection::AgyProjection;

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
                    let result = inflight::clear_inflight_state_for_captured_episode(
                        &provider,
                        channel.get(),
                        &inflight::InflightTurnIdentity::from_state(&row),
                        Some(&nonce),
                    );
                    match result {
                        Cleared | Missing | UserMsgMismatch => Ok(()),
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
            discord::schedule_deferred_idle_queue_kickoff(
                shared.clone(),
                provider.clone(),
                channel,
                "agy_done",
            );
            let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
            shared
                .mailbox(channel)
                .agy_queue_evidence(persistence)
                .await
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::super::ChannelLeases;
    use super::*;
    use crate::services::cluster::intake_router_hook::owner_record::output;
    use crate::services::discord;
    use crate::services::discord::krx_tui_o_test_host::repost_io_support::{
        CHANNEL, Mock, Reply, reply,
    };
    use crate::services::discord::turn_finalizer::tests::with_isolated_runtime_root;
    use crate::services::provider::CancelToken;
    use crate::services::tui_o::store::agy_delivery::TurnKey;
    use crate::services::tui_o::writer::agy_delivery::replay_test_support::Scenario;
    use crate::services::tui_o::writer::agy_delivery::{Effect, Projection, TurnLease};
    use poise::serenity_prelude::{MessageId, UserId};
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    #[tokio::test]
    async fn agy_delivery_projects_one_release_and_preserves_the_next_episode() {
        with_isolated_runtime_root(|| async {
            let shared = discord::make_shared_data_for_tests();
            let channel = ChannelId::new(827_403_001);
            let token_a = Arc::new(CancelToken::new());
            let token_b = Arc::new(CancelToken::new());
            let msg_a = MessageId::new(827_403_002);
            let msg_b = MessageId::new(827_403_003);
            let user = UserId::new(827_403_004);
            assert!(
                discord::mailbox_try_start_turn(&shared, channel, token_a.clone(), user, msg_a)
                    .await
            );
            discord::increment_global_active(&shared, "agy fixture a");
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
            AgyProjection(shared.clone())
                .apply(lease, Effect::ReleaseLease)
                .await
                .unwrap();
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
            let live = shared.mailbox_peek(channel).unwrap().snapshot().await;
            assert_eq!(live.active_user_message_id, Some(msg_b));
            assert!(Arc::ptr_eq(&live.cancel_token.unwrap(), &token_b));
        })
        .await;
    }

    fn gateway(mock: &Mock) -> GatewayPort {
        GatewayPort::new(
            Arc::new(
                serenity::HttpBuilder::new("test-token")
                    .proxy(mock.base.clone())
                    .ratelimiter_disabled(true)
                    .build(),
            ),
            42,
        )
    }

    fn message(id: u64, piece: &Piece) -> serde_json::Value {
        json!({
            "id":id.to_string(),"channel_id":CHANNEL.to_string(),"content":piece.payload,
            "author":{"id":"42","username":"bot","discriminator":"0001","avatar":null},
            "timestamp":"2026-11-02T00:00:00+00:00","edited_timestamp":null,
            "tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],
            "attachments":[],"embeds":[{"type":"rich","footer":{"text":piece.correlation}}],
            "pinned":false,"type":0
        })
    }

    fn history(id: u64, piece: &Piece) -> Reply {
        reply("200 OK", &[], &json!([message(id, piece)]).to_string())
    }

    #[tokio::test]
    async fn confirm_first_imsg_piece_after_lost_post_reply() {
        let root = tempfile::tempdir().unwrap();
        let turn = Scenario::new(
            root.path(),
            CHANNEL,
            (1 << 63) | 7,
            &"answer\n".repeat(700),
            None,
        );
        let first = &turn.plan.body[0];
        let next = &turn.plan.body[1];
        let mock = Mock::start(vec![
            history(1 << 22, next),
            Reply::Drop,
            history(2 << 22, first),
            history(4 << 22, first),
            Reply::Drop,
            history(3 << 22, next),
        ])
        .await;
        let port = gateway(&mock);
        turn.prepare(&port).await;
        assert!(!turn.advance(&port).await);
        assert!(turn.advance(&port).await);
        assert_eq!(
            mock.requests()
                .iter()
                .filter(|(_, body)| !body.is_empty())
                .count(),
            1
        );
        assert!(turn.advance(&port).await);
        assert!(!turn.advance(&port).await);
        assert!(
            !turn.advance(&port).await,
            "an older match predates the second piece"
        );
        let requests = mock.requests();
        assert_eq!(requests.len(), 6);
        assert_eq!(
            requests.iter().filter(|(_, body)| !body.is_empty()).count(),
            2
        );
    }

    #[tokio::test]
    async fn post_checks_current_db_owner() {
        let provider = ProviderKind::Antigravity.as_str();
        let (db, pool, origin) =
            output::tests::fixture_for_provider(&CHANNEL.to_string(), provider).await;
        let root = tempfile::tempdir().unwrap();
        let turn = Scenario::new(root.path(), CHANNEL, 90001, "answer", Some(&origin));
        let floor = || history(1 << 22, &turn.plan.footer);
        let mock = Mock::start(vec![floor(), floor()]).await;
        let scope = output::Scope {
            pool: db.single_pool().await,
            provider: provider.into(),
        };
        let hold = scope.pool.acquire().await.unwrap();
        let port = gateway(&mock).with_owner_scope(scope);
        turn.prepare(&port).await;
        assert!(
            tokio::time::timeout(Duration::from_secs(1), turn.advance(&port))
                .await
                .is_err()
        );
        assert_eq!(mock.requests().len(), 1);
        let retryable = turn.prepared();
        drop(hold);
        output::tests::revoke(&pool, &origin).await;
        assert!(!turn.advance(&port).await);
        assert!(mock.requests().iter().all(|(_, body)| body.is_empty()));
        assert!(
            retryable && turn.prepared(),
            "no POST started while waiting for the DB owner"
        );
    }

    #[tokio::test]
    async fn routed_boot_uses_admission_binding_without_gateway_pg() {
        use crate::services::discord::make_shared_data_for_tests_with_storage;
        use crate::services::tui_o::store::agy_delivery::pending_journals;
        let provider = ProviderKind::Antigravity;
        let (_db, pool, origin) =
            output::tests::fixture_for_provider(&CHANNEL.to_string(), provider.as_str()).await;
        let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        let projection = AgyProjection(shared.clone());
        let leases = ChannelLeases::from_shared(shared);
        let scope = output::Scope {
            pool,
            provider: provider.as_str().into(),
        };
        let root = tempfile::tempdir().unwrap();
        let turn = Scenario::new(root.path(), CHANNEL, 90001, "recorded", Some(&origin));
        let first = &turn.plan.body[0];
        let footer = &turn.plan.footer;
        let mock = Mock::start(vec![
            history(1 << 22, footer),
            Reply::Drop,
            history(2 << 22, first),
            history(2 << 22, first),
            reply("200 OK", &[], &message(3 << 22, footer).to_string()),
        ])
        .await;
        let port = gateway(&mock).with_owner_scope(scope.clone());
        turn.prepare(&port).await;
        let resume = async |local: &str| {
            let pending = pending_journals(root.path()).unwrap().pending;
            assert_eq!(pending.len(), 1);
            pending[0]
                .resume(
                    root.path(),
                    Some(&scope),
                    Some(local),
                    &port,
                    &leases,
                    &projection,
                )
                .await
        };
        assert!(resume("other").await.is_err());
        assert!(mock.requests().is_empty());
        assert!(resume("executor").await.is_err());
        assert_eq!(mock.requests().len(), 2);
        resume("executor").await.unwrap();
        assert!(turn.complete());
        assert!(pending_journals(root.path()).unwrap().pending.is_empty());
        let posted: Vec<_> = mock
            .requests()
            .into_iter()
            .filter(|(_, body)| !body.is_empty())
            .map(|(_, body)| {
                serde_json::from_slice::<serde_json::Value>(&body).unwrap()["content"].clone()
            })
            .collect();
        assert_eq!(posted, [json!(first.payload), json!(footer.payload)]);
    }
}

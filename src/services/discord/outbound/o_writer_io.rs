//! Discord side of the O writer: POSTs and history reads through the gateway's shared HTTP client,
//! and one hold on the channel's shared delivery lease per piece.

pub mod agy;
mod attachment;

use std::future::Future;
use std::sync::Arc;
#[cfg(any(test, feature = "test-support"))]
use std::time::Duration;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, GetMessages, MessageId};

use super::super::{DeliveryLeaseCell, DeliveryLeaseKey, LeaseHolder, SharedData, lease_now_ms};
use crate::services::tui_o::repost::io::{RepostHttp, Unsupported};
use crate::services::tui_o::writer::deliver::POST_TIMEOUT;
use crate::services::tui_o::writer::{
    DeliveryLease, DiscordPort, PostOutcome, SeenMessage, confirm,
};

/// Covers a POST and its settlement, each under its own timeout.
const O_LEASE_DEADLINE_MS: u64 = 180_000;
const _: () = assert!(
    POST_TIMEOUT.as_millis() + confirm::SETTLE_DEADLINE.as_millis() < O_LEASE_DEADLINE_MS as u128
);

/// Uses the gateway's cached client, so O shares Legacy's rate limiter and route buckets.
#[derive(Clone)]
pub struct GatewayPort {
    http: Arc<serenity::Http>,
    bot_id: u64,
    owner: Option<crate::services::cluster::intake_router_hook::owner_record::output::Scope>,
    agy_correlation: Option<agy::Correlation>,
    /// The message a POST replies to; set only on a per-unit copy of the port.
    reply_to: Option<u64>,
    #[cfg(any(test, feature = "test-support"))]
    repost_base: Option<String>,
    #[cfg(any(test, feature = "test-support"))]
    settlement_look_delays: (Duration, Duration),
}

impl GatewayPort {
    pub fn new(http: Arc<serenity::Http>, bot_id: u64) -> Self {
        Self {
            http,
            bot_id,
            owner: None,
            agy_correlation: None,
            reply_to: None,
            #[cfg(any(test, feature = "test-support"))]
            repost_base: None,
            #[cfg(any(test, feature = "test-support"))]
            settlement_look_delays: (confirm::FIRST_LOOK, confirm::LAST_LOOK),
        }
    }

    fn prepare_post_origin(
        &self,
        channel: u64,
        content: String,
        origin: Option<
            crate::services::cluster::intake_router_hook::owner_record::output::Artifact,
        >,
    ) -> impl Future<
        Output = Result<impl Future<Output = PostOutcome> + Send + 'static + use<>, String>,
    > + Send
    + 'static {
        let request = self.post(channel, content.clone());
        owner_guarded(self.owner.clone(), channel, content, origin, request)
    }

    pub fn with_owner_scope(
        mut self,
        scope: crate::services::cluster::intake_router_hook::owner_record::output::Scope,
    ) -> Self {
        self.owner = Some(scope);
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_repost_base(mut self, base: String) -> Self {
        self.repost_base = Some(base);
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_settlement_look_delays(mut self, first: Duration, last: Duration) -> Self {
        self.settlement_look_delays = (first, last);
        self
    }

    /// The re-post transport over this port's client, so both share its route buckets.
    pub fn repost_http(&self) -> Result<RepostHttp, Unsupported> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(base) = &self.repost_base {
            return RepostHttp::at(Arc::clone(&self.http), base.clone())
                .map(|port| port.with_owner_scope(self.owner.clone()));
        }
        RepostHttp::new(Arc::clone(&self.http))
            .map(|port| port.with_owner_scope(self.owner.clone()))
    }

    /// The credentials that transport reads with, named without building it.
    pub fn repost_credentials(&self) -> String {
        RepostHttp::credentials_of(&self.http)
    }
}

fn seen(message: serenity::Message) -> SeenMessage {
    let (id, author_id) = (message.id.get(), message.author.id.get());
    SeenMessage {
        id,
        author_id,
        content: message.content,
    }
}

fn http_status(error: &serenity::Error) -> Option<u16> {
    let serenity::Error::Http(http) = error else {
        return None;
    };
    Some(http.status_code()?.as_u16())
}

/// 400, 403 and 404 mean the channel refuses this bot; any other failure may still have posted.
fn refusal(status: Option<u16>) -> Option<u16> {
    status.filter(|status| matches!(status, 400 | 403 | 404))
}

async fn dispatch_guarded<T: Future<Output = PostOutcome> + Send>(
    pending: impl Future<Output = Result<T, String>> + Send,
) -> PostOutcome {
    match pending.await {
        Ok(post) => post.await,
        Err(reason) => PostOutcome::Withheld(reason),
    }
}

async fn owner_guarded(
    scope: Option<crate::services::cluster::intake_router_hook::owner_record::output::Scope>,
    channel: u64,
    content: String,
    origin: Option<crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
    request: impl Future<Output = PostOutcome> + Send + 'static,
) -> Result<impl Future<Output = PostOutcome> + Send + 'static, String> {
    use crate::services::cluster::intake_router_hook::owner_record::output;
    let guard = output::acquire(
        scope.as_ref(),
        &channel.to_string(),
        &content,
        origin.as_ref(),
    )
    .await
    .map_err(|error| error.to_string())?;
    Ok(async move {
        guard
            .run(request)
            .await
            .unwrap_or_else(PostOutcome::Uncertain)
    })
}

impl DiscordPort for GatewayPort {
    #[cfg(any(test, feature = "test-support"))]
    fn settlement_look_delays(&self) -> (Duration, Duration) {
        self.settlement_look_delays
    }

    fn usage_footer_pool(&self) -> Option<&sqlx::PgPool> {
        self.owner.as_ref().map(|scope| &scope.pool)
    }

    fn bot_id(&self) -> u64 {
        self.bot_id
    }

    fn edit_tool_card(
        &self,
        channel: u64,
        message: u64,
        content: String,
        original: String,
        origin: Option<
            crate::services::cluster::intake_router_hook::owner_record::output::Artifact,
        >,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        let http = Arc::clone(&self.http);
        let request = async move {
            let edit = serenity::EditMessage::new()
                .content(content)
                .allowed_mentions(serenity::CreateAllowedMentions::new());
            match crate::services::discord::http::dispatch_channel_edit(
                &http,
                ChannelId::new(channel),
                MessageId::new(message),
                edit,
            )
            .await
            {
                Ok(message) => PostOutcome::Created(seen(message)),
                Err(error) => refusal(http_status(&error)).map_or_else(
                    || PostOutcome::Uncertain(error.to_string()),
                    PostOutcome::Refused,
                ),
            }
        };
        dispatch_guarded(owner_guarded(
            self.owner.clone(),
            channel,
            original,
            origin,
            request,
        ))
    }

    fn post(
        &self,
        channel: u64,
        content: String,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        let http = Arc::clone(&self.http);
        let agy = self.agy_correlation.clone();
        let (bot_id, reply_to) = (self.bot_id, self.reply_to);
        async move {
            let message = serenity::CreateMessage::new()
                .content(content)
                .allowed_mentions(
                    crate::services::message_outbox::mentions::relay_allowed_mentions(),
                );
            // A deleted anchor still posts, without the reference.
            let message = match reply_to {
                Some(id) => message.reference_message(
                    serenity::MessageReference::from((ChannelId::new(channel), MessageId::new(id)))
                        .fail_if_not_exists(false),
                ),
                None => message,
            };
            let message = match &agy {
                Some(correlation) => correlation.attach(message),
                None => message,
            };
            match crate::services::legacy_body_census::request_context::census_scope(
                None,
                ChannelId::new(channel).send_message(&*http, message),
            )
            .await
            {
                Ok(message)
                    if agy.as_ref().is_some_and(|correlation| {
                        !correlation.matches(&message, channel, bot_id)
                    }) =>
                {
                    PostOutcome::Uncertain(
                        "agy Discord response lacks exact receipt evidence".into(),
                    )
                }
                Ok(message) => {
                    crate::services::legacy_body_census::transport::record_o_created(
                        channel,
                        message.id.get(),
                        None,
                    );
                    PostOutcome::Created(seen(message))
                }
                Err(error) => refusal(http_status(&error)).map_or_else(
                    || PostOutcome::Uncertain(error.to_string()),
                    PostOutcome::Refused,
                ),
            }
        }
    }

    fn post_origin(
        &self,
        channel: u64,
        content: String,
        origin: Option<
            crate::services::cluster::intake_router_hook::owner_record::output::Artifact,
        >,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        dispatch_guarded(self.prepare_post_origin(channel, content, origin))
    }

    fn post_origin_reply(
        &self,
        channel: u64,
        content: String,
        origin: Option<
            crate::services::cluster::intake_router_hook::owner_record::output::Artifact,
        >,
        reply_to: Option<u64>,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        // A copy carries the reply, so `post` stays the sole request and Created response.
        let port = Self {
            reply_to,
            ..self.clone()
        };
        async move { port.post_origin(channel, content, origin).await }
    }

    fn mark_joined(&self, channel: u64, message: u64) -> impl Future<Output = ()> + Send + 'static {
        let http = Arc::clone(&self.http);
        async move {
            let (channel_id, message_id) = (ChannelId::new(channel), MessageId::new(message));
            let added = super::super::reaction_lifecycle::try_add_reaction_raw_detailed(
                &http,
                channel_id,
                message_id,
                '➕',
                "tui_o_joined",
            );
            if let Err(error) = added.await {
                tracing::warn!(channel, message, %error, "[tui_o] joined mark not added");
            }
        }
    }

    fn post_unit_attachment(
        &self,
        channel: u64,
        caption: String,
        origin: Option<
            crate::services::cluster::intake_router_hook::owner_record::output::Artifact,
        >,
        bytes: Vec<u8>,
        filename: String,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        let port = self.clone();
        let payload = caption.clone();
        let request = async move {
            // Antigravity receipts are matched on correlated text posts only.
            if port.agy_correlation.is_some() {
                return PostOutcome::Withheld("agy output has no attachment receipt".into());
            }
            let transport = match port.repost_http() {
                Ok(transport) => transport,
                Err(reason) => {
                    return PostOutcome::Withheld(format!("attachment transport: {reason:?}"));
                }
            };
            attachment::post(&transport, channel, payload, bytes, filename).await
        };
        dispatch_guarded(owner_guarded(
            self.owner.clone(),
            channel,
            caption,
            origin,
            request,
        ))
    }

    fn history_after(
        &self,
        channel: u64,
        after: u64,
    ) -> impl Future<Output = Result<Vec<SeenMessage>, String>> + Send {
        let http = Arc::clone(&self.http);
        async move {
            let limit = u8::try_from(confirm::HISTORY_PAGE).unwrap_or(u8::MAX);
            let page = GetMessages::new()
                .after(MessageId::new(after.max(1)))
                .limit(limit);
            let messages = ChannelId::new(channel).messages(&*http, page).await;
            Ok(messages
                .map_err(|error| error.to_string())?
                .into_iter()
                .map(seen)
                .collect())
        }
    }

    fn message(
        &self,
        channel: u64,
        id: u64,
    ) -> impl Future<Output = Result<Option<SeenMessage>, String>> + Send {
        let http = Arc::clone(&self.http);
        async move {
            let Some(id) = std::num::NonZeroU64::new(id) else {
                return Ok(None);
            };
            match http.get_message(ChannelId::new(channel), id.into()).await {
                Ok(message) => Ok(Some(seen(message))),
                Err(error) if http_status(&error) == Some(404) => Ok(None),
                Err(error) => Err(error.to_string()),
            }
        }
    }
}

/// The per-channel delivery lease cells Legacy's watcher and sink contend on.
pub struct ChannelLeases {
    cell_for: Box<dyn Fn(ChannelId) -> Arc<DeliveryLeaseCell> + Send + Sync>,
}

impl ChannelLeases {
    pub fn from_shared(shared: Arc<SharedData>) -> Self {
        Self {
            cell_for: Box::new(move |channel| shared.delivery_lease(channel)),
        }
    }
}

/// Releases the lease when the piece's result is recorded or the writer gives up on it.
pub struct OLeaseHold {
    cell: Arc<DeliveryLeaseCell>,
    key: DeliveryLeaseKey,
    serial: u64,
}

impl Drop for OLeaseHold {
    fn drop(&mut self) {
        let (holder, serial) = (
            LeaseHolder::OWriter {
                serial: self.serial,
            },
            self.serial,
        );
        self.cell
            .release(holder, self.key.clone(), serial, serial + 1);
    }
}

impl DeliveryLease for ChannelLeases {
    type Held = OLeaseHold;

    fn try_acquire(&self, channel: u64, serial: u64) -> Option<OLeaseHold> {
        let channel_id = ChannelId::new(channel);
        let cell = (self.cell_for)(channel_id);
        let key = DeliveryLeaseKey::new(channel_id, 0, 0, Some("o_writer"), Some(serial));
        let deadline = lease_now_ms().saturating_add(O_LEASE_DEADLINE_MS);
        let holder = LeaseHolder::OWriter { serial };
        let won = cell.try_acquire(key.clone(), holder, serial, serial + 1, deadline);
        won.then(|| OLeaseHold { cell, key, serial })
    }

    fn writer_unavailable(&self, channel: u64) {
        use crate::services::tui_prompt_dedupe::codex_verified::provenance::admission;
        admission::revoke_channel(channel, "o_unavailable");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tool_image_post_attachment_429_sends_one_request() {
        use crate::services::discord::krx_tui_o_test_host::repost_io::{
            CHANNEL, Mock, reply, route_429,
        };
        use adk_test_support::test_support::wait::{WAIT_CAP, await_within};

        let mock = Mock::start(vec![route_429("0.01"), reply("200 OK", &[], "{}")]).await;
        // Keep the Serenity client offline if this code ever bypasses the loopback transport.
        let client = reqwest::Client::builder()
            .no_proxy()
            .resolve("discord.com", "127.0.0.1:1".parse().unwrap())
            .connect_timeout(std::time::Duration::from_secs(1))
            .build()
            .unwrap();
        let http = serenity::HttpBuilder::new("fixture-token")
            .client(client)
            .build();
        let port = GatewayPort::new(Arc::new(http), 42).with_repost_base(mock.base.clone());
        let image = b"\x89PNG\r\n\x1a\n";
        let outcome = await_within(
            port.post_unit_attachment(
                CHANNEL,
                "caption".into(),
                None,
                image.to_vec(),
                "sample.png".into(),
            ),
            WAIT_CAP,
        )
        .await;
        let requests = mock.requests();
        let [(path, body)] = requests.as_slice() else {
            panic!("expected one HTTP request, got {}", requests.len());
        };
        assert_eq!(path, &format!("/api/v10/channels/{CHANNEL}/messages"));
        for expected in [
            b"payload_json".as_slice(),
            b"caption",
            b"files[0]",
            b"sample.png",
            image,
        ] {
            assert!(
                body.windows(expected.len())
                    .any(|window| window == expected)
            );
        }
        assert!(matches!(outcome, PostOutcome::Uncertain(reason) if reason.contains("429")));
    }

    #[test]
    fn o_holds_the_same_cell_legacy_contends_on_and_releases_it_after_each_piece() {
        let channel = ChannelId::new(7);
        let cell = Arc::new(DeliveryLeaseCell::new(channel));
        let shared_cell = Arc::clone(&cell);
        let leases = ChannelLeases {
            cell_for: Box::new(move |_| Arc::clone(&shared_cell)),
        };
        let watcher = LeaseHolder::Watcher { instance_id: 1 };
        let legacy_key = DeliveryLeaseKey::new(channel, 1, 99, None, None);
        let held = leases.try_acquire(7, 3).expect("the cell starts unleased");
        assert!(
            leases.try_acquire(7, 4).is_none(),
            "a second O piece shares the one lease"
        );
        assert!(
            !cell.try_acquire(legacy_key.clone(), watcher, 0, 10, u64::MAX),
            "Legacy got in while O held it"
        );
        drop(held);
        assert!(cell.try_acquire(legacy_key, watcher, 0, 10, u64::MAX));
        assert!(
            leases.try_acquire(7, 5).is_none(),
            "O got in while Legacy held it"
        );
    }

    /// Posts to Discord. Run only on an approved test channel, with `ADK_O_ROUND_TRIP_TOKEN`
    /// (that bot's token) and `ADK_O_ROUND_TRIP_CHANNEL` set.
    #[tokio::test]
    #[ignore = "posts to Discord; run only against an approved test channel"]
    async fn round_trip_on_an_approved_test_channel() {
        use crate::services::tui_o::writer::round_trip::{RoundTrip, round_trip};
        let token = std::env::var("ADK_O_ROUND_TRIP_TOKEN").expect("ADK_O_ROUND_TRIP_TOKEN");
        let channel = std::env::var("ADK_O_ROUND_TRIP_CHANNEL").expect("ADK_O_ROUND_TRIP_CHANNEL");
        let channel: u64 = channel.parse().expect("a channel id");
        let http = Arc::new(serenity::Http::new(&token));
        let bot_id = http.get_current_user().await.expect("bot user").id.get();
        let trips = round_trip(&GatewayPort::new(http, bot_id), channel).await;
        for trip in &trips {
            let (case, posted, matched) = (&trip.case, trip.posted, trip.matched());
            eprintln!(
                "{case}: posted={posted:?} matched={matched} error={:?}",
                trip.error
            );
        }
        assert!(trips.iter().all(RoundTrip::matched));
    }

    /// A writer stopped for good leaves the channel's issued episode records refusing admission.
    #[test]
    fn a_writer_reported_unavailable_revokes_its_channels_episode_records() {
        use crate::services::provider::CancelToken;
        use crate::services::tui_o::shadow::SourceId;
        use crate::services::tui_prompt_dedupe::codex_verified::provenance::admission;
        use crate::services::tui_prompt_dedupe::codex_verified::provenance::dormant::OwedOrigin;
        use crate::services::tui_prompt_dedupe::codex_verified::provenance::{
            CodexEpisodeSpan, ExecutionProofRef, TurnEpisodeRef,
        };
        let channel = 584_631;
        let source = SourceId {
            session_id: "native".into(),
            path: "/native".into(),
            dev: 1,
            ino: 2,
        };
        let execution = ExecutionProofRef {
            owner_runtime_root: "/runtime".into(),
            tmux_session: "pane".into(),
            execution_nonce: "execution".into(),
            proof_seq: 3,
            source,
        };
        let episode = TurnEpisodeRef {
            channel_id: channel,
            user_message_id: 10,
            request_owner_id: 8,
            turn_nonce: "turn".into(),
            native_turn_id: "n1".into(),
        };
        let token =
            std::sync::Arc::new(CancelToken::from_persisted_turn_nonce(Some("turn".into())));
        let record =
            admission::issue_for_tests(execution.clone(), episode.clone(), &token).unwrap();
        let span = CodexEpisodeSpan {
            execution,
            episode,
            delivery_channel_id: channel,
            offset_authority_channel_id: channel,
            generation_mtime_ns: 1,
            start: 0,
            end: Some(9),
        };
        let origin = OwedOrigin { span, range: 0..4 };
        admission::set_ready_for_tests(channel, true);
        assert_eq!(record.admit_for_test(&origin, || ()), Ok(()));
        let leases = ChannelLeases {
            cell_for: Box::new(move |_| Arc::new(DeliveryLeaseCell::new(ChannelId::new(channel)))),
        };
        leases.writer_unavailable(channel);
        assert_eq!(record.admit_for_test(&origin, || ()), Err("o_unavailable"));
        admission::set_ready_for_tests(channel, false);
        admission::forget_channel_for_tests(channel);
    }
}

#[cfg(all(test, unix))]
mod agy_tests;

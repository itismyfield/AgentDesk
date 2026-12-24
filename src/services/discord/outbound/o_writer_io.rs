//! Discord side of the O writer: POSTs and history reads through the gateway's shared HTTP client,
//! and one hold on the channel's shared delivery lease per piece.

pub mod agy;
mod attachment;

use std::future::Future;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude as serenity;
use serenity::{ChannelId, GetMessages, MessageId};
use tokio::time::Instant;

use super::super::SharedData;
use super::super::health::relay_state::lease::{DeliveryLeaseCell, LeaseToken};
use crate::services::tui_o::repost::io::{RepostHttp, Unsupported, create_message, wire_client};
use crate::services::tui_o::repost::send::{AttemptGuard, WireOutcome};
use crate::services::tui_o::writer::deliver::POST_TIMEOUT;
use crate::services::tui_o::writer::{
    DeliveryLease, DiscordPort, PostOutcome, SeenMessage, confirm,
};

/// Covers a POST and its settlement, each under its own timeout.
const O_LEASE_TTL: Duration = Duration::from_secs(180);
const UNSENT_LIMIT: Duration = Duration::from_secs(55);
const _: () = assert!(UNSENT_LIMIT.as_millis() < POST_TIMEOUT.as_millis());
const _: () = assert!(
    POST_TIMEOUT.as_millis() + confirm::SETTLE_DEADLINE.as_millis() < O_LEASE_TTL.as_millis()
);

/// Uses the gateway's cached client, so O shares Legacy's rate limiter and route buckets.
#[derive(Clone)]
pub struct GatewayPort {
    http: Arc<serenity::Http>,
    bot_id: u64,
    owner: Option<crate::services::cluster::intake_router_hook::owner_record::output::Scope>,
    agy_correlation: Option<agy::Correlation>,
    preview_source: Option<ChannelId>,
    /// The message a POST replies to; set only on a per-unit copy of the port.
    reply_to: Option<u64>,
    nonce: Option<String>,
    client: Arc<OnceLock<reqwest::Client>>,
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
            preview_source: None,
            reply_to: None,
            nonce: None,
            client: Arc::default(),
            #[cfg(any(test, feature = "test-support"))]
            repost_base: None,
            #[cfg(any(test, feature = "test-support"))]
            settlement_look_delays: (confirm::FIRST_LOOK, confirm::LAST_LOOK),
        }
    }

    pub fn with_owner_scope(
        mut self,
        scope: crate::services::cluster::intake_router_hook::owner_record::output::Scope,
    ) -> Self {
        self.owner = Some(scope);
        self
    }

    #[cfg(unix)]
    pub(in crate::services::discord) async fn for_agy_boot(
        http: &Arc<serenity::Http>,
        pool: &sqlx::PgPool,
        provider: &str,
    ) -> Option<Self> {
        let Ok(Ok(bot)) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            admitted(http.get_current_user()),
        )
        .await
        else {
            return None;
        };
        Some(Self::new(http.clone(), bot.id.get()).with_owner_scope(
            crate::services::cluster::intake_router_hook::owner_record::output::Scope {
                pool: pool.clone(),
                provider: provider.to_owned(),
            },
        ))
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
        let configure = |port: RepostHttp| {
            port.with_owner_scope(self.owner.clone())
                .with_link_preview_flags(crate::services::discord::http::link_preview_flags)
        };
        #[cfg(any(test, feature = "test-support"))]
        if let Some(base) = &self.repost_base {
            return RepostHttp::at(Arc::clone(&self.http), base.clone()).map(configure);
        }
        RepostHttp::new(Arc::clone(&self.http)).map(configure)
    }

    fn wire_base(&self) -> Option<String> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(base) = &self.repost_base {
            return Some(base.clone());
        }
        let direct = self.http.ratelimiter.is_some();
        (!direct).then(|| self.http.proxy.clone()).flatten()
    }

    fn wire_client(&self) -> Result<reqwest::Client, String> {
        if let Some(client) = self.client.get() {
            return Ok(client.clone());
        }
        let built = wire_client(self.wire_base().is_some())?;
        Ok(self.client.get_or_init(|| built).clone())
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

/// Starts `request` only under the execution owner's guard for `content`.
async fn owner_guarded(
    scope: Option<crate::services::cluster::intake_router_hook::owner_record::output::Scope>,
    channel: u64,
    content: String,
    origin: Option<crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
    request: impl Future<Output = PostOutcome> + Send + 'static,
) -> PostOutcome {
    use crate::services::cluster::intake_router_hook::owner_record::output;
    let channel = channel.to_string();
    let acquired = output::acquire(scope.as_ref(), &channel, &content, origin.as_ref());
    let guard = match tokio::time::timeout(UNSENT_LIMIT, acquired).await {
        Ok(Ok(guard)) => guard,
        Ok(Err(output::AcquireError::Withheld(reason))) => {
            return PostOutcome::Withheld(reason.into());
        }
        Ok(Err(output::AcquireError::Database(error))) => {
            return PostOutcome::NotSent(error.to_string());
        }
        Err(_) => return PostOutcome::NotSent("output owner check timed out".into()),
    };
    guard
        .run(request)
        .await
        .unwrap_or_else(PostOutcome::Uncertain)
}

impl DiscordPort for GatewayPort {
    fn claude_turn_posted(&self, channel: u64, refusal: Option<&str>) {
        use super::super::safety_refusal_card;
        if let Some(key) = refusal {
            safety_refusal_card::refused(channel, key, Some(self.http.clone()));
        } else if let Some(retire) = safety_refusal_card::reset(channel, None) {
            tokio::spawn(retire);
        }
    }

    fn enforces_nonce(&self) -> bool {
        self.agy_correlation.is_none()
    }

    #[cfg(any(test, feature = "test-support"))]
    fn settlement_look_delays(&self) -> (Duration, Duration) {
        self.settlement_look_delays
    }

    fn usage_footer_pool(&self) -> Option<&sqlx::PgPool> {
        self.owner.as_ref().map(|scope| &scope.pool)
    }

    fn codex_profile_for_sessions(&self) -> fn(&std::path::Path) -> Option<String> {
        adk_runtime::services::provider_auth_profile::codex_profile_for_sessions
    }

    fn codex_subscription_check(&self) -> fn(&str) -> bool {
        adk_runtime::services::provider_auth_profile::queries::codex_subscription_profile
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
        owner_guarded(self.owner.clone(), channel, original, origin, request)
    }

    fn post(
        &self,
        channel: u64,
        content: String,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        let http = Arc::clone(&self.http);
        let agy = self.agy_correlation.clone();
        let nonce = self.nonce.clone();
        let (bot_id, reply_to) = (self.bot_id, self.reply_to);
        let source = self.preview_source;
        let (client, base) = (self.wire_client(), self.wire_base());
        let deadline = agy.is_none().then(|| Instant::now() + UNSENT_LIMIT);
        async move {
            let message = crate::services::discord::http::text_message(source)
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
            let message = match (&agy, nonce) {
                (Some(correlation), _) => correlation.attach(message),
                (_, Some(nonce)) => message
                    .nonce(serenity::Nonce::String(nonce))
                    .enforce_nonce(true),
                _ => message,
            };
            let body = match serde_json::to_vec(&message) {
                Ok(body) => body,
                Err(error) => return PostOutcome::Uncertain(error.to_string()),
            };
            let client = match client {
                Ok(client) => client,
                Err(error) => return PostOutcome::NotSent(error),
            };
            let guard = AttemptGuard::until(deadline);
            let sent = create_message(
                (&http, &client, base.as_deref()),
                ChannelId::new(channel),
                body,
                &guard,
                deadline,
            );
            let response = match sent.await {
                Ok(response) => response,
                Err(WireOutcome::Throttled) if agy.is_none() => {
                    return PostOutcome::NotSent("only 429 answers".into());
                }
                Err(WireOutcome::Unsent(reason)) if agy.is_none() => {
                    return PostOutcome::NotSent(reason);
                }
                Err(outcome) => return PostOutcome::Uncertain(format!("{outcome:?}")),
            };
            let status = response.status();
            if !status.is_success() {
                return refusal(Some(status.as_u16())).map_or_else(
                    || PostOutcome::Uncertain(format!("HTTP {status}")),
                    PostOutcome::Refused,
                );
            }
            match response.json::<serenity::Message>().await {
                Ok(message)
                    if agy.as_ref().is_some_and(|correlation| {
                        !correlation.matches(&message, channel, bot_id)
                    }) =>
                {
                    PostOutcome::Uncertain(
                        "agy Discord response lacks exact receipt evidence".into(),
                    )
                }
                Ok(message) => PostOutcome::Created(seen(message)),
                Err(error) => PostOutcome::Uncertain(error.to_string()),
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
        let request = self.post(channel, content.clone());
        owner_guarded(self.owner.clone(), channel, content, origin, request)
    }

    fn post_origin_reply(
        &self,
        channel: u64,
        content: String,
        origin: Option<
            crate::services::cluster::intake_router_hook::owner_record::output::Artifact,
        >,
        reply_to: Option<u64>,
        nonce: Option<String>,
        body: bool,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        // A copy carries the reply, so `post` stays the sole request and Created response.
        let port = Self {
            reply_to,
            nonce,
            preview_source: body.then(|| ChannelId::new(channel)),
            ..self.clone()
        };
        async move { port.post_origin(channel, content, origin).await }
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
        owner_guarded(self.owner.clone(), channel, caption, origin, request)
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
            let messages = admitted(ChannelId::new(channel).messages(&*http, page)).await;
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
            match admitted(http.get_message(ChannelId::new(channel), id.into())).await {
                Ok(message) => Ok(Some(seen(message))),
                Err(error) if http_status(&error) == Some(404) => Ok(None),
                Err(error) => Err(error.to_string()),
            }
        }
    }
}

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
    token: LeaseToken,
}

impl Drop for OLeaseHold {
    fn drop(&mut self) {
        self.cell.release(self.token);
    }
}

impl DeliveryLease for ChannelLeases {
    type Held = OLeaseHold;

    fn try_acquire(&self, channel: u64, _serial: u64) -> Option<OLeaseHold> {
        let cell = (self.cell_for)(ChannelId::new(channel));
        let token = cell.acquire(O_LEASE_TTL)?;
        Some(OLeaseHold { cell, token })
    }

    fn writer_unavailable(&self, channel: u64) {
        use crate::services::tui_prompt_dedupe::codex_verified::provenance::admission;
        admission::revoke_channel(channel, "o_unavailable");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn link_previews_are_enabled_only_for_writer_bodies_including_agy() {
        use crate::services::discord::krx_tui_o_test_host::repost_io::{Mock, reply};
        use crate::services::tui_o::writer::agy_delivery::{
            LiveTransport, Piece, Post, Transport, hash,
        };
        use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
        use std::num::NonZeroU64;

        let live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let channel = 91427102;
        let content = "https://example.org/";
        let mut config = crate::config::Config::default();
        let agent = serde_yaml::from_str(&format!(
            "id: previews\nname: Previews\nlink_previews: true\nchannels:\n  agy: '{channel}'"
        ))
        .unwrap();
        config.agents.push(agent);
        crate::config_live_reload::install(config);

        let mock = Mock::start(
            (0..5)
                .map(|_| {
                    reply(
                        "400 Bad Request",
                        &[],
                        r#"{"code":50035,"message":"fixture refusal"}"#,
                    )
                })
                .collect(),
        )
        .await;
        let http = serenity::HttpBuilder::new("fixture-token")
            .proxy(mock.base.clone())
            .ratelimiter_disabled(true)
            .build();
        let port = GatewayPort::new(Arc::new(http), 42);

        for body in [true, false] {
            let outcome = await_within(
                port.post_origin_reply(channel, content.into(), None, None, None, body),
                WAIT_CAP,
            )
            .await;
            assert!(matches!(outcome, PostOutcome::Refused(400)));
        }

        let piece = |source| Piece {
            source,
            payload: content.into(),
            payload_hash: hash(content),
            nonce: "agy:preview-test".into(),
            output_origin: None,
        };
        let card = piece(0..0);
        for p in [piece(0..content.len()), piece(0..0)] {
            let outcome = await_within(Transport::post(&port, channel, &p), WAIT_CAP).await;
            assert!(matches!(outcome, Post::NotSent(_)));
        }
        let outcome = await_within(
            port.edit_activity(channel, NonZeroU64::MIN, &card, &card),
            WAIT_CAP,
        )
        .await;
        assert!(matches!(outcome, Post::NotSent(_)));
        let flags: Vec<_> = mock
            .requests()
            .iter()
            .map(|(_, body)| {
                let payload: serde_json::Value = serde_json::from_slice(body).unwrap();
                payload["flags"].as_u64().unwrap()
            })
            .collect();
        assert_eq!(flags, [0, 4, 0, 4, 4]);
        drop(live);
    }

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
            br#""flags":4"#,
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
    fn one_piece_holds_the_channel_lease_until_its_hold_drops() {
        let cell = Arc::new(DeliveryLeaseCell::default());
        let shared_cell = Arc::clone(&cell);
        let leases = ChannelLeases {
            cell_for: Box::new(move |_| Arc::clone(&shared_cell)),
        };
        let held = leases.try_acquire(7, 3).expect("the cell starts unleased");
        assert!(cell.is_held() && leases.try_acquire(7, 4).is_none());
        drop(held);
        assert!(!cell.is_held() && leases.try_acquire(7, 5).is_some());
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
            cell_for: Box::new(|_| Arc::default()),
        };
        leases.writer_unavailable(channel);
        assert_eq!(record.admit_for_test(&origin, || ()), Err("o_unavailable"));
        admission::set_ready_for_tests(channel, false);
        admission::forget_channel_for_tests(channel);
    }
}

#[cfg(test)]
mod relay_state_contract_refs {
    #[test]
    fn contract_symbols_exist() {
        let _ = super::ChannelLeases::from_shared;
        let _ = crate::services::tui_o::cutover::owns_output;
        let _ = crate::services::tui_o::cutover::cleanup_reach;
        let _ = crate::services::tui_o::writer::PostOutcome::Created;
        let _ = crate::services::tui_o::writer::PostOutcome::Refused;
        let _ = crate::services::tui_o::writer::PostOutcome::Withheld;
        let _ = crate::services::tui_o::writer::PostOutcome::Uncertain;
    }
}

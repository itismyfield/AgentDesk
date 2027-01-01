#[path = "answer_port/agy.rs"]
pub mod agy;
#[path = "answer_port/attachment.rs"]
mod attachment;

use crate::services::cluster::intake_router_hook::owner_record::output;
use std::future::Future;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::domain::ids::{ChannelId, MessageId};
use crate::services::chat::http::{link_preview_flags, outbound_text};
use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude as serenity;
use serenity::GetMessages;
use tokio::time::Instant;

use super::super::agy_delivery::recovery_ports::O_LEASE_TTL;
use crate::services::chat::outbound::repost::{
    RepostHttp, UNSENT_LIMIT, Unsupported, acquire_output, create_message, wire_client,
};
use crate::services::tui_o::repost::send::{AttemptGuard, WireOutcome};
use crate::services::tui_o::writer::PostedAnswer;
use crate::services::tui_o::writer::deliver::POST_TIMEOUT;
use crate::services::tui_o::writer::{DiscordPort, PostOutcome, SeenMessage, confirm};

const _: () = assert!(UNSENT_LIMIT.as_millis() < POST_TIMEOUT.as_millis());
const _: () = assert!(
    POST_TIMEOUT.as_millis() + confirm::SETTLE_DEADLINE.as_millis() < O_LEASE_TTL.as_millis()
);

#[derive(Clone)]
pub struct GatewayPort {
    http: Arc<serenity::Http>,
    bot_id: u64,
    pub(in crate::services::chat) owner: Option<output::Scope>,
    pub(in crate::services::chat) runtime: std::sync::Weak<super::super::SharedData>,
    pub(super) verified_alarm_input: Option<(u64, u64)>,
    agy_correlation: Option<agy::Correlation>,
    title: Option<&'static str>,
    preview_source: Option<ChannelId>,
    reply_to: Option<u64>,
    resend_to: Option<u64>,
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
            runtime: Default::default(),
            verified_alarm_input: None,
            agy_correlation: None,
            title: None,
            preview_source: None,
            reply_to: None,
            resend_to: None,
            nonce: None,
            client: Arc::default(),
            #[cfg(any(test, feature = "test-support"))]
            repost_base: None,
            #[cfg(any(test, feature = "test-support"))]
            settlement_look_delays: (confirm::FIRST_LOOK, confirm::LAST_LOOK),
        }
    }

    pub async fn for_recorded_turn(
        http: &Arc<serenity::Http>,
        scope: output::Scope,
    ) -> Result<Self, String> {
        let bot = tokio::time::timeout(Duration::from_secs(5), admitted(http.get_current_user()))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        Ok(Self::new(http.clone(), bot.id.get()).with_owner_scope(scope))
    }

    pub fn with_runtime(mut self, shared: &Arc<super::super::SharedData>) -> Self {
        self.runtime = Arc::downgrade(shared);
        self
    }

    pub fn with_owner_scope(mut self, scope: output::Scope) -> Self {
        self.owner = Some(scope);
        self
    }

    pub(in crate::services::chat) async fn for_agy_boot(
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
        Some(
            Self::new(http.clone(), bot.id.get()).with_owner_scope(output::Scope {
                pool: pool.clone(),
                provider: provider.to_owned(),
                execution: None,
            }),
        )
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

    pub fn repost_http(&self) -> Result<RepostHttp, Unsupported> {
        let configure = |port: RepostHttp| {
            port.with_owner_scope(self.owner.clone())
                .with_link_preview_flags(crate::services::chat::http::link_preview_flags)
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

    pub fn repost_credentials(&self) -> String {
        RepostHttp::credentials_of(&self.http)
    }
}

fn seen(message: serenity::Message) -> SeenMessage {
    let (id, author_id) = (message.id.get(), message.author.id.get());
    SeenMessage {
        id,
        author_id,
        content: crate::services::chat::http::message_text(&message).to_owned(),
    }
}

fn http_status(error: &serenity::Error) -> Option<u16> {
    let serenity::Error::Http(http) = error else {
        return None;
    };
    Some(http.status_code()?.as_u16())
}

fn refusal(status: Option<u16>) -> Option<u16> {
    status.filter(|status| matches!(status, 400 | 403 | 404))
}

async fn owner_guarded(
    scope: Option<output::Scope>,
    channel: u64,
    content: String,
    origin: Option<output::Artifact>,
    request: impl Future<Output = PostOutcome> + Send + 'static,
) -> PostOutcome {
    let guard = match acquire_output(scope.as_ref(), channel, &content, origin.as_ref()).await {
        Ok(guard) => guard,
        Err(WireOutcome::Withheld(reason)) => return PostOutcome::Withheld(reason),
        Err(WireOutcome::Unsent(reason)) => return PostOutcome::NotSent(reason, None),
        Err(outcome) => return PostOutcome::Uncertain(format!("{outcome:?}")),
    };
    guard
        .run(request)
        .await
        .unwrap_or_else(PostOutcome::Uncertain)
}

impl DiscordPort for GatewayPort {
    async fn answer_display(
        &self,
        channel: u64,
        turn: Option<(i64, i64)>,
        text: &str,
    ) -> Option<String> {
        super::super::button_cards::auto::display(self.owner.as_ref(), channel, turn, text).await
    }

    fn answer_event(&self, channel: u64, start_ms: i64, posted: Option<PostedAnswer>) {
        if let Some(owner) = self.owner.clone() {
            use super::super::button_cards::auto::attach;
            let http = self.http.clone();
            tokio::spawn(async move {
                if let Err(error) = attach(owner, &http, channel, start_ms, posted).await {
                    tracing::warn!(channel,%error,"answer buttons skipped");
                }
            });
        }
    }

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

    fn output_scope(&self) -> Option<&output::Scope> {
        self.owner.as_ref()
    }

    async fn verified_human_input(&self, channel: u64, message: u64) -> bool {
        let original = crate::services::chat::http::human_original(
            &self.http,
            ChannelId::new(channel),
            message,
        );
        tokio::time::timeout(Duration::from_secs(5), original)
            .await
            .is_ok_and(|result| result.is_ok())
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
        origin: Option<output::Artifact>,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        let http = Arc::clone(&self.http);
        let request = async move {
            let edit = serenity::EditMessage::new()
                .content(content)
                .allowed_mentions(serenity::CreateAllowedMentions::new());
            match crate::services::chat::http::dispatch_channel_edit(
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
        let title = self.title;
        let resend_to = self.resend_to;
        let runtime = self.runtime.clone();
        let resume = title == Some("모델 확인")
            && self.owner.as_ref().is_none_or(|s| s.provider == "claude");
        let (client, base) = (self.wire_client(), self.wire_base());
        let deadline = agy.is_none().then(|| Instant::now() + UNSENT_LIMIT);
        async move {
            let message = outbound_text(
                &content,
                link_preview_flags(source),
                reply_to.map(|id| (ChannelId::new(channel), MessageId::new(id))),
                false,
                agy.as_ref().map(|c| c.nonce.as_str()).or(nonce.as_deref()),
            );
            let message = if resume {
                message.button(serenity::CreateButton::new("a2c:continue").label("이어서 하기"))
            } else {
                message
            };
            let body = match crate::services::chat::http::notice_bytes(message, title, resend_to) {
                Ok(body) => body,
                Err(error) => return PostOutcome::Uncertain(error.to_string()),
            };
            let client = match client {
                Ok(client) => client,
                Err(error) => return PostOutcome::NotSent(error, None),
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
                Err(WireOutcome::Throttled(retry_at)) if agy.is_none() => {
                    return PostOutcome::NotSent("only 429 answers".into(), retry_at);
                }
                Err(WireOutcome::Unsent(reason)) if agy.is_none() => {
                    return PostOutcome::NotSent(reason, None);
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
                Ok(message) => {
                    if let (Some(id), Some(bot)) = (resend_to.filter(|_| resume), runtime.upgrade())
                    {
                        let at = (channel.into(), id, message.id.get(), content);
                        crate::services::chat::cards::receipt::auto_continue(&bot.http, at).await;
                    }
                    PostOutcome::Created(seen(message))
                }
                Err(error) => PostOutcome::Uncertain(error.to_string()),
            }
        }
    }

    fn post_origin(
        &self,
        channel: u64,
        content: String,
        origin: Option<output::Artifact>,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        let request = self.post(channel, content.clone());
        owner_guarded(self.owner.clone(), channel, content, origin, request)
    }

    fn post_origin_reply(
        &self,
        channel: u64,
        content: String,
        origin: Option<output::Artifact>,
        reply_to: Option<u64>,
        nonce: Option<String>,
        (body, title, resend_to): (bool, Option<&'static str>, Option<u64>),
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        let port = Self {
            reply_to,
            resend_to,
            nonce,
            title,
            preview_source: body.then(|| ChannelId::new(channel)),
            ..self.clone()
        };
        async move { port.post_origin(channel, content, origin).await }
    }

    fn post_unit_attachment(
        &self,
        channel: u64,
        caption: String,
        origin: Option<output::Artifact>,
        reply_to: Option<u64>,
        bytes: Vec<u8>,
        filename: String,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        let port = self.clone();
        let payload = caption.clone();
        let request = async move {
            if port.agy_correlation.is_some() {
                return PostOutcome::Withheld("agy output has no attachment receipt".into());
            }
            let transport = match port.repost_http() {
                Ok(transport) => transport,
                Err(reason) => {
                    return PostOutcome::Withheld(format!("attachment transport: {reason:?}"));
                }
            };
            attachment::post(&transport, channel, payload, reply_to, bytes, filename).await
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
                .after(serenity::MessageId::new(after.max(1)))
                .limit(limit);
            let messages = admitted(serenity::ChannelId::new(channel).messages(&*http, page)).await;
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
            match admitted(http.get_message(serenity::ChannelId::new(channel), id.into())).await {
                Ok(message) => Ok(Some(seen(message))),
                Err(error) if http_status(&error) == Some(404) => Ok(None),
                Err(error) => Err(error.to_string()),
            }
        }
    }
}

#[cfg(test)]
#[path = "answer_port/tests"]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn link_previews_are_enabled_only_for_writer_bodies_including_agy() {
        use crate::services::chat::agy_delivery::{LiveTransport, Piece, Post, Transport, hash};
        use crate::services::chat::krx_tui_o_test_host::repost_io::{Mock, reply};
        use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
        use std::num::NonZeroU64;

        let live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let channel = 91427102;
        let content = "https://example.org/";
        let mut config = crate::config::Config::default();
        let agent = serde_yaml::from_str(&format!(
            "id: previews\nname: Previews\nlink_previews: true\nprovider: antigravity\nchannels:\n  antigravity: {{id: '{channel}'}}"
        ))
        .unwrap();
        config.agents.push(agent);
        crate::config_live_reload::install(config);

        let mock = Mock::start(
            (0..6)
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
        for (body, title) in [(true, None), (false, None), (false, Some("모델 확인"))] {
            let outcome = await_within(
                port.post_origin_reply(
                    channel,
                    content.into(),
                    None,
                    None,
                    None,
                    (body, title, None),
                ),
                WAIT_CAP,
            )
            .await;
            assert!(matches!(outcome, PostOutcome::Refused(400)));
        }

        let piece = |source, reply_to| Piece {
            title: None,
            source,
            payload: content.into(),
            payload_hash: hash(content),
            attachment: None,
            nonce: "agy:preview-test".into(),
            output_origin: None,
            reply_to,
        };
        let card = piece(0..0, None);
        for p in [piece(0..content.len(), Some(4242)), piece(0..0, None)] {
            let outcome = await_within(Transport::post(&port, channel, &p), WAIT_CAP).await;
            assert!(matches!(outcome, Post::NotSent(_)));
        }
        let outcome = await_within(
            port.edit_activity(channel, NonZeroU64::MIN, &card, &card),
            WAIT_CAP,
        )
        .await;
        assert!(matches!(outcome, Post::NotSent(_)));
        let (flags, replies): (Vec<_>, Vec<_>) = mock
            .requests()
            .iter()
            .map(|(_, body)| {
                let payload: serde_json::Value = serde_json::from_slice(body).unwrap();
                let reply = payload["message_reference"]["message_id"].as_str();
                (payload["flags"].as_u64().unwrap(), reply.map(str::to_owned))
            })
            .unzip();
        assert_eq!(flags, [0, 4, 0, 0, 4, 4]);
        assert_eq!(replies, [None, None, None, Some("4242".into()), None, None]);
        for (i, (_, bytes)) in mock.requests().iter().enumerate() {
            let post: serde_json::Value = serde_json::from_slice(bytes).unwrap();
            if i == 2 {
                assert_eq!(post["content"], "");
                assert_eq!(post["embeds"][0]["description"], content);
            } else {
                assert_eq!(post["content"], content);
            }
            assert_eq!(
                post["embeds"][0]["title"].as_str(),
                (i == 2).then_some("모델 확인")
            );
        }
        drop(live);
    }

    #[tokio::test]
    async fn tool_image_post_attachment_429_sends_one_request() {
        use crate::services::chat::krx_tui_o_test_host::repost_io::{
            CHANNEL, Mock, reply, route_429,
        };
        use adk_test_support::test_support::wait::{WAIT_CAP, await_within};

        let mock = Mock::start(vec![route_429("0.01"), reply("200 OK", &[], "{}")]).await;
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
                Some(71),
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
            br#""message_id":"71""#,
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
        use crate::services::chat::agy_delivery::recovery_ports::ChannelLeases;
        use crate::services::chat::status::relay_state::lease::DeliveryLeaseCell;
        use crate::services::tui_o::writer::DeliveryLease;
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
}

#[cfg(test)]
#[path = "answer_port/relay_state_contract_refs"]
mod relay_state_contract_refs {
    #[test]
    fn contract_symbols_exist() {
        let _ = crate::services::chat::agy_delivery::recovery_ports::ChannelLeases::from_shared;
        let _ = crate::services::tui_o::cutover::owns_output;
        let _ = crate::services::tui_o::cutover::cleanup_reach;
        let _ = crate::services::tui_o::writer::PostOutcome::Created;
        let _ = crate::services::tui_o::writer::PostOutcome::Refused;
        let _ = crate::services::tui_o::writer::PostOutcome::Withheld;
        let _ = crate::services::tui_o::writer::PostOutcome::NotSent;
        let _ = crate::services::tui_o::writer::PostOutcome::Uncertain;
    }
}

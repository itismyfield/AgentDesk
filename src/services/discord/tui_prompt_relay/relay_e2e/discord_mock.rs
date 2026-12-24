//! Mock Discord transport for the relay e2e harness: a loopback REST + gateway
//! server, and a real `serenity::Context` pointed at it.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{Query, State, WebSocketUpgrade};
use axum::http::{Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use serde_json::{Value, json};
use tokio::sync::Notify;

pub(crate) use super::mock_support::*;

pub(crate) const CHANNEL_ID: u64 = 940_487_400_000_001;
pub(crate) const USER_ID: u64 = 940_487_400_000_002;
pub(crate) const GUILD_ID: u64 = 940_487_400_000_009;
const FIRST_RESPONSE_MESSAGE_ID: u64 = 940_487_400_000_021;

#[derive(Clone, Debug)]
pub(crate) struct MintedMessage {
    pub(crate) channel: u64,
    pub(crate) reply_to: Option<u64>,
    pub(crate) content: String,
}

type MintedMessages = std::collections::BTreeMap<u64, MintedMessage>;
type NonceMessages = std::collections::HashMap<(u64, u64, String), Value>;
type HeldEdit = Arc<Mutex<Option<(u64, String)>>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlashEndpoint {
    Callback,
    Followup,
    Original,
}

#[derive(Debug)]
pub(super) struct SlashExchange {
    pub(super) bot: u64,
    pub(super) interaction: u64,
    pub(super) channel: u64,
    pub(super) deferred: bool,
    pub(super) reply: Option<String>,
    pub(super) original: Option<Value>,
}

/// How the mock answers a non-placeholder POST.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoteAnswer {
    Create,
    /// 403: Discord refused it, so no message exists.
    Refuse,
    /// Creates the message but answers after the client's timeout, so the client
    /// cannot tell whether it was sent.
    Stall,
}

/// Counters and gates over the mock endpoint. An intake placeholder body is the
/// relay's placeholder post, which the harness uses as its dispatch witness;
/// the first one parks until released (unless `park_first_placeholder` is off)
/// so a second turn can queue behind an occupied mailbox.
///
/// `unhandled` records every request that reached the 404 fallback, so a
/// production call the mock cannot answer fails an assertion instead of
/// silently degrading a scenario into a weaker one.
#[derive(Clone)]
pub(crate) struct DiscordMockState {
    nonces: Arc<Mutex<NonceMessages>>,
    pub(super) placeholder_posts: Arc<AtomicUsize>,
    pub(crate) local_note_posts: Arc<AtomicUsize>,
    pub(super) first_placeholder_arrived: Arc<Notify>,
    pub(super) release_first_placeholder: Arc<Notify>,
    pub(crate) park_first_placeholder: Arc<AtomicBool>,
    pub(super) note_answer: Arc<Mutex<NoteAnswer>>,
    /// When set, the next non-placeholder POST waits for `release_held_note`
    /// after signalling `note_held`, then answers with `note_answer`.
    pub(super) hold_next_note: Arc<AtomicBool>,
    pub(super) note_held: Arc<Notify>,
    pub(super) release_held_note: Arc<Notify>,
    pub(super) hold_edit: HeldEdit,
    pub(crate) invalid_post: HeldEdit,
    pub(crate) unconfirmed_write: HeldEdit,
    pub(super) edit_held: Arc<Notify>,
    pub(super) release_held_edit: Arc<Notify>,
    pub(crate) unhandled: Arc<Mutex<Vec<String>>>,
    pub(crate) dispatch: tokio::sync::broadcast::Sender<Value>,
    pub(crate) ready: Arc<AtomicUsize>,
    pub(crate) queued: Arc<Mutex<std::collections::HashSet<u64>>>,
    pub(crate) resumed: Arc<AtomicBool>,
    sessions: Arc<Mutex<std::collections::HashMap<String, u64>>>,
    pub(super) slash: Arc<Mutex<std::collections::HashMap<&'static str, SlashExchange>>>,
    pub(crate) gateway_reply: Arc<Mutex<Option<Value>>>,
    gateway: Option<String>,
    pub(crate) events: Arc<Mutex<Option<std::fs::File>>>,
    transport_probes: Arc<AtomicUsize>,
    /// Channel history `GET /messages` pages over. Empty until a scenario
    /// seeds it, which is the "nothing to catch up" answer.
    pub(super) history: Arc<Mutex<Vec<Value>>>,
    pub(super) history_queries: Arc<Mutex<Vec<HistoryQuery>>>,
    pub(super) reject_next_history: Arc<AtomicBool>,
    /// When set, the next history `GET` waits for `release_held_history`
    /// after signalling `history_held`, then pages over the history as it is then.
    pub(super) hold_next_history: Arc<AtomicBool>,
    pub(super) history_held: Arc<Notify>,
    pub(super) release_held_history: Arc<Notify>,
    /// Every message the mock minted, in id order, as `(reply_to, latest content)`.
    pub(super) messages: Arc<Mutex<MintedMessages>>,
    pub(crate) channel_posts: Arc<Mutex<Vec<(u64, String)>>>,
    /// Every message id a `DELETE` named, in order.
    pub(super) deleted: Arc<Mutex<Vec<u64>>>,
    pub(super) delete_refusals: Arc<AtomicUsize>,
    pub(super) forbid_deletes: Arc<AtomicBool>,
    /// Messages a single-message `GET` answers until deleted; any other id stays unhandled.
    pub(super) seeded: Arc<Mutex<std::collections::HashMap<u64, String>>>,
    extra_channels: Arc<Mutex<std::collections::HashSet<u64>>>,
    /// Guild threads by id, with their parent channel and wire kind.
    threads: Arc<Mutex<std::collections::HashMap<u64, Value>>>,
    pub(crate) accept_started: Arc<Notify>,
    pub(crate) release_accept: Arc<Notify>,
    pub(crate) hold_accept: Arc<AtomicBool>,
    pub(crate) thread_creates: Arc<Mutex<Vec<Value>>>,
    pub(crate) opened_threads: Arc<AtomicUsize>,
    /// Guild text channels a channel `GET` names, by channel id.
    pub(super) named: Arc<Mutex<std::collections::HashMap<u64, String>>>,
    /// Channels whose `GET` fails, and how many such `GET`s failed.
    pub(super) failing: Arc<Mutex<std::collections::HashSet<u64>>>,
    pub(super) failed_reads: Arc<AtomicUsize>,
    next_response_id: Arc<AtomicU64>,
    pub(super) admission_probe: Arc<Mutex<Option<Arc<super::pending_admission_e2e::EffectProbe>>>>,
}

impl DiscordMockState {
    pub(crate) fn new() -> Self {
        Self {
            nonces: Arc::default(),
            placeholder_posts: Arc::new(AtomicUsize::new(0)),
            local_note_posts: Arc::new(AtomicUsize::new(0)),
            first_placeholder_arrived: Arc::new(Notify::new()),
            release_first_placeholder: Arc::new(Notify::new()),
            park_first_placeholder: Arc::new(AtomicBool::new(true)),
            note_answer: Arc::new(Mutex::new(NoteAnswer::Create)),
            hold_next_note: Arc::new(AtomicBool::new(false)),
            note_held: Arc::new(Notify::new()),
            release_held_note: Arc::new(Notify::new()),
            hold_edit: Arc::new(Mutex::new(None)),
            invalid_post: Arc::default(),
            unconfirmed_write: Arc::default(),
            edit_held: Arc::new(Notify::new()),
            release_held_edit: Arc::new(Notify::new()),
            unhandled: Arc::new(Mutex::new(Vec::new())),
            dispatch: tokio::sync::broadcast::channel(64).0,
            ready: Arc::default(),
            resumed: Arc::default(),
            queued: Arc::default(),
            sessions: Arc::default(),
            slash: Arc::default(),
            gateway_reply: Arc::default(),
            gateway: None,
            events: Arc::default(),
            transport_probes: Arc::new(AtomicUsize::new(0)),
            history: Arc::new(Mutex::new(Vec::new())),
            history_queries: Arc::new(Mutex::new(Vec::new())),
            reject_next_history: Arc::new(AtomicBool::new(false)),
            hold_next_history: Arc::new(AtomicBool::new(false)),
            history_held: Arc::new(Notify::new()),
            release_held_history: Arc::new(Notify::new()),
            messages: Arc::new(Mutex::new(std::collections::BTreeMap::new())),
            channel_posts: Arc::new(Mutex::new(Vec::new())),
            deleted: Arc::new(Mutex::new(Vec::new())),
            delete_refusals: Arc::default(),
            forbid_deletes: Arc::default(),
            seeded: Arc::new(Mutex::new(std::collections::HashMap::new())),
            extra_channels: Arc::new(Mutex::new(std::collections::HashSet::new())),
            threads: Arc::new(Mutex::new(std::collections::HashMap::new())),
            accept_started: Arc::default(),
            release_accept: Arc::default(),
            hold_accept: Arc::default(),
            thread_creates: Arc::default(),
            opened_threads: Arc::default(),
            named: Arc::new(Mutex::new(std::collections::HashMap::new())),
            failing: Arc::new(Mutex::new(std::collections::HashSet::new())),
            failed_reads: Arc::new(AtomicUsize::new(0)),
            next_response_id: Arc::new(AtomicU64::new(FIRST_RESPONSE_MESSAGE_ID)),
            admission_probe: Arc::new(Mutex::new(None)),
        }
    }

    fn slash_route(&self, path: &str) -> Option<(&'static str, SlashEndpoint, u64)> {
        self.slash
            .lock()
            .unwrap()
            .iter()
            .find_map(|(&token, exchange)| {
                if path
                    == format!(
                        "/api/v10/interactions/{}/{token}/callback",
                        exchange.interaction
                    )
                {
                    Some((token, SlashEndpoint::Callback, exchange.bot))
                } else if path == format!("/api/v10/webhooks/{}/{token}", exchange.bot) {
                    Some((token, SlashEndpoint::Followup, exchange.bot))
                } else if path
                    == format!(
                        "/api/v10/webhooks/{}/{token}/messages/@original",
                        exchange.bot
                    )
                {
                    Some((token, SlashEndpoint::Original, exchange.bot))
                } else {
                    None
                }
            })
    }

    async fn answer_slash(
        &self,
        token: &'static str,
        endpoint: SlashEndpoint,
        request: Request<Body>,
    ) -> Response {
        let body = axum::body::to_bytes(request.into_body(), 64 * 1024).await;
        let payload: Option<Value> = body
            .ok()
            .and_then(|body| serde_json::from_slice(&body).ok());
        let mut exchanges = self.slash.lock().unwrap();
        let exchange = exchanges.get_mut(token).expect("registered slash exchange");
        if endpoint == SlashEndpoint::Original
            && let Some(original) = exchange.original.clone()
        {
            exchange.reply = Some(original["id"].as_str().unwrap().into());
            return Json(original).into_response();
        }
        if endpoint == SlashEndpoint::Callback
            && let Some(payload) = &payload
        {
            let data = &payload["data"];
            if payload["type"] == 4
                && !exchange.deferred
                && exchange.original.is_none()
                && data["components"]
                    .as_array()
                    .is_some_and(|rows| !rows.is_empty())
            {
                let mut card = discord_message_json(self.message_id(), "");
                card["channel_id"] = json!(exchange.channel.to_string());
                card["author"] = discord_user_json(exchange.bot, "queue-bot", true);
                card["embeds"] = data["embeds"].clone();
                card["components"] = data["components"].clone();
                self.seed_history_message(card.clone());
                exchange.original = Some(card);
                return StatusCode::NO_CONTENT.into_response();
            }
            if payload["type"] == 7
                && exchange.reply.is_none()
                && let Some(card) = &mut exchange.original
            {
                for field in ["content", "embeds", "components"] {
                    if let Some(value) = data.get(field) {
                        card[field] = value.clone();
                    }
                }
                self.history
                    .lock()
                    .unwrap()
                    .iter_mut()
                    .find(|m| m["id"] == card["id"])
                    .unwrap()
                    .clone_from(card);
                exchange.reply = Some(card["content"].as_str().unwrap().into());
                return StatusCode::NO_CONTENT.into_response();
            }
        }
        if endpoint == SlashEndpoint::Callback
            && !exchange.deferred
            && payload.as_ref().is_some_and(|value| value["type"] == 5)
        {
            exchange.deferred = true;
            return StatusCode::NO_CONTENT.into_response();
        }
        if endpoint == SlashEndpoint::Followup
            && exchange.deferred
            && exchange.reply.is_none()
            && let Some(content) = payload.as_ref().and_then(|value| value["content"].as_str())
            && !content.is_empty()
        {
            exchange.reply = Some(content.to_owned());
            return mint_message(
                self,
                payload.as_ref().unwrap(),
                content,
                exchange.channel,
                exchange.bot,
            );
        }
        self.reject(format!("invalid fixture slash exchange: {token}"));
        StatusCode::BAD_REQUEST.into_response()
    }

    pub(crate) fn seed_history_message(&self, message: Value) {
        let channel: u64 = message["channel_id"]
            .as_str()
            .and_then(|id| id.parse().ok())
            .expect("history message channel");
        self.messages
            .lock()
            .expect("mock messages")
            .entry(history_message_id(&message))
            .or_insert_with(|| MintedMessage {
                channel,
                reply_to: None,
                content: message["content"].as_str().unwrap_or_default().to_string(),
            });
        self.history.lock().expect("mock history").push(message);
    }

    fn lose_response(&self, id: u64, content: &str) -> bool {
        self.unconfirmed_write
            .lock()
            .unwrap()
            .take_if(|(target, text)| *target == id && text.as_str() == content)
            .is_some()
    }

    pub(crate) fn allow_channel(&self, channel_id: u64) {
        self.extra_channels
            .lock()
            .expect("allowed channels")
            .insert(channel_id);
    }

    pub(crate) fn allow_guild_channel(&self, channel: u64, name: &str) {
        self.allow_channel(channel);
        self.name_channel(channel, name);
    }

    /// Answers a channel `GET` for `channel` as a guild text channel named `name`.
    pub(crate) fn name_channel(&self, channel: u64, name: &str) {
        let mut named = self.named.lock().expect("named channels");
        named.insert(channel, name.to_string());
    }

    /// Answers `thread` as a guild thread under `parent`.
    pub(crate) fn add_thread(&self, thread: u64, parent: u64) {
        self.add_thread_kind(thread, parent, 11);
    }

    pub(crate) fn close_thread(&self, thread: u64, locked: bool) {
        self.threads.lock().unwrap().get_mut(&thread).unwrap()["thread_metadata"] = json!({
            "archived": !locked, "locked": locked, "auto_archive_duration": 60,
            "archive_timestamp": "2026-10-12T00:00:00Z"
        });
    }

    pub(crate) fn add_thread_kind(&self, thread: u64, parent: impl Into<Option<u64>>, kind: u8) {
        self.threads
            .lock()
            .expect("threads")
            .insert(thread, thread_channel_json(thread, parent.into(), kind));
        self.allow_channel(thread);
    }

    fn accepts_channel(&self, channel_id: u64) -> bool {
        channel_id == CHANNEL_ID
            || self
                .extra_channels
                .lock()
                .expect("allowed channels")
                .contains(&channel_id)
    }
}

/// A `GET /messages` query. Serenity sends at most one cursor; `around` does
/// not deserialize, so a query the mock cannot page reaches the 404 fallback.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HistoryQuery {
    pub(crate) limit: Option<usize>,
    pub(crate) before: Option<u64>,
    pub(crate) after: Option<u64>,
}

pub(crate) fn guild_channel_json(id: u64, name: &str) -> Value {
    json!({"id": id.to_string(), "type": 0, "guild_id": GUILD_ID.to_string(), "name": name})
}

pub(crate) fn host_port_probe(request: &Request<Body>) -> bool {
    request.method() == Method::GET
        && request.uri() == "/"
        && !request.headers().contains_key("authorization")
        && request
            .headers()
            .get("user-agent")
            .is_some_and(|value| value == "Go-http-client/1.1")
}

pub(crate) fn guild_discovery_response(path: &str) -> Option<Value> {
    if path == "/api/v10/users/@me/guilds" {
        return Some(
            json!([{"id": GUILD_ID.to_string(), "name": "scenario", "icon": null,
            "owner": false, "permissions": "0", "features": []}]),
        );
    }
    (path == format!("/api/v10/guilds/{GUILD_ID}/threads/active"))
        .then(|| json!({"threads": [], "members": [], "has_more": false}))
}

fn thread_channel_json(id: u64, parent: Option<u64>, kind: u8) -> Value {
    json!({
        "id": id.to_string(),
        "type": kind,
        "guild_id": GUILD_ID.to_string(),
        "parent_id": parent.map(|id| id.to_string()),
        "name": "busy-thread"
    })
}

pub(super) fn discord_message_json(id: u64, content: &str) -> Value {
    json!({
        "id": id.to_string(),
        "channel_id": CHANNEL_ID.to_string(),
        "author": discord_user_json(BOT_ID, "queue-bot", true),
        "content": content,
        "timestamp": "2026-07-26T00:00:00.000000+00:00",
        "edited_timestamp": null,
        "tts": false,
        "mention_everyone": false,
        "mentions": [],
        "mention_roles": [],
        "mention_channels": [],
        "attachments": [],
        "embeds": [],
        "reactions": [],
        "nonce": null,
        "pinned": false,
        "webhook_id": null,
        "type": 0,
        "activity": null,
        "application": null,
        "application_id": null,
        "message_reference": null,
        "flags": 0,
        "referenced_message": null,
        "message_snapshots": [],
        "interaction": null,
        "interaction_metadata": null,
        "thread": null,
        "components": [],
        "sticker_items": [],
        "position": null,
        "role_subscription_data": null,
        "guild_id": null,
        "member": null,
        "poll": null
    })
}

/// A history entry as `catch_up` phase 2 sees it: bot posts anchor the "last
/// answered" boundary, user posts are the unanswered candidates ahead of it.
pub(crate) fn history_message_json(id: u64, content: &str, bot: bool) -> Value {
    let mut message = discord_message_json(id, content);
    if !bot {
        message["author"] = discord_user_json(USER_ID, "queue-user", false);
    }
    message
}

fn history_message_id(message: &Value) -> u64 {
    message["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("history message id")
}

/// Discord's page shape: the `limit` messages nearest the cursor (the newest
/// without one), always newest first. `None` for both cursors or a `limit`
/// outside Discord's documented 1..=100, whose real answer is unmeasured.
fn history_page(history: &[Value], query: &HistoryQuery) -> Option<Vec<Value>> {
    let limit = query.limit.unwrap_or(50);
    if (query.before.is_some() && query.after.is_some()) || !(1..=100).contains(&limit) {
        return None;
    }
    let mut page: Vec<Value> = history
        .iter()
        .filter(|message| {
            let id = history_message_id(message);
            query.before.is_none_or(|before| id < before)
                && query.after.is_none_or(|after| id > after)
        })
        .cloned()
        .collect();
    page.sort_by_key(|message| std::cmp::Reverse(history_message_id(message)));
    let keep = page.len().min(limit);
    // `after` pages forward from the cursor, so it keeps the oldest end.
    if query.after.is_some() {
        page.drain(..page.len() - keep);
    } else {
        page.truncate(keep);
    }
    Some(page)
}

fn mint_message(
    state: &DiscordMockState,
    payload: &Value,
    content: &str,
    channel_id: u64,
    bot: u64,
) -> Response {
    let content = adk_runtime::services::tui_o::writer::confirm::echo_text(content);
    let key = (payload["enforce_nonce"] == true && !payload["nonce"].is_null())
        .then(|| (channel_id, bot, payload["nonce"].to_string()));
    let mut nonces = state.nonces.lock().unwrap();
    if let Some(message) = key.as_ref().and_then(|key| nonces.get(key)) {
        return Json(message.clone()).into_response();
    }
    let id = state.message_id();
    let reply_to = payload
        .pointer("/message_reference/message_id")
        .and_then(Value::as_str)
        .and_then(|id| id.parse().ok());
    state.messages.lock().expect("mock messages").insert(
        id,
        MintedMessage {
            channel: channel_id,
            reply_to,
            content: content.to_string(),
        },
    );
    let mut message = discord_message_json(id, content);
    message["channel_id"] = json!(channel_id.to_string());
    message["author"] = discord_user_json(bot, "queue-bot", true);
    message["components"] = payload
        .get("components")
        .cloned()
        .unwrap_or_else(|| json!([]));
    message["timestamp"] = json!(chrono::Utc::now());
    message["nonce"] = payload["nonce"].clone();
    if let Some(key) = key {
        nonces.insert(key, message.clone());
    }
    state.record(json!({"post":payload,"channel":channel_id,"id":id,"bot":bot}));
    if state.events.lock().unwrap().is_some() {
        state.seed_history_message(message.clone());
    }
    (StatusCode::OK, Json(message)).into_response()
}

impl DiscordMockState {
    fn reject(&self, reason: String) {
        self.record(json!({"unhandled":reason}));
        self.unhandled.lock().unwrap().push(reason);
    }

    fn resolve_bot(&self, token: Option<&str>) -> Option<u64> {
        match token {
            Some("fake-claude") => Some(BOT_ID),
            Some("fake-codex") => Some(BOT_ID + 1),
            Some("fake-announce") => Some(BOT_ID + 2),
            Some("fake-notify") => Some(BOT_ID + 3),
            _ if self.events.lock().unwrap().is_none() => Some(BOT_ID),
            _ => None,
        }
    }
}

async fn discord_rest(State(state): State<DiscordMockState>, request: Request<Body>) -> Response {
    let method = request.method().clone();
    let path = request.uri().path();
    if let Some((token, endpoint, bot)) = state.slash_route(path)
        && ((endpoint == SlashEndpoint::Original && method == Method::GET)
            || (endpoint != SlashEndpoint::Original && method == Method::POST))
    {
        if request.headers().get("authorization").is_some_and(|auth| {
            let sent = auth
                .to_str()
                .ok()
                .and_then(|value| value.strip_prefix("Bot "));
            state.resolve_bot(sent) != Some(bot)
        }) {
            state.reject(format!("{method} {path}"));
            return StatusCode::UNAUTHORIZED.into_response();
        }
        state.record(json!({"method":method.as_str(),"uri":request.uri().to_string(),"bot":bot}));
        return state.answer_slash(token, endpoint, request).await;
    }
    let public = (method == Method::GET && matches!(path, "/" | "/api/v10/gateway"))
        || (method == Method::POST && path == "/api/v10/interactions/9379/fixture/callback");
    let auth = request.headers().get("authorization");
    let bot = if public && auth.is_none() {
        BOT_ID
    } else if let Some(bot) =
        state.resolve_bot(auth.and_then(|h| h.to_str().ok()?.strip_prefix("Bot ")))
    {
        bot
    } else {
        state.reject(format!("{method} {path}"));
        return StatusCode::UNAUTHORIZED.into_response();
    };
    state.record(json!({"method":method.as_str(),"uri":request.uri().to_string(),"bot":bot}));
    if method == Method::GET && request.uri().path() == "/api/v10/gateway" {
        if let Some(reply) = state.gateway_reply.lock().unwrap().clone() {
            if reply.is_null() {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            return Json(reply).into_response();
        }
        return Json(json!({"url":state.gateway})).into_response();
    }
    let path = request.uri().path().to_string();
    // Host port discovery sends an unauthenticated Go root probe. Reject and
    // record it separately so authenticated production misses still fail.
    if host_port_probe(&request) {
        let count = state.transport_probes.fetch_add(1, Ordering::SeqCst) + 1;
        eprintln!("DISCORD_MOCK_TRANSPORT_PROBE rejected={count}");
        return StatusCode::NOT_FOUND.into_response();
    }
    let probe = state
        .admission_probe
        .lock()
        .expect("admission probe")
        .clone();
    if let Some(probe) = probe {
        probe.observe(&method, &path).await;
    }
    if method == Method::GET && path == "/api/v10/oauth2/applications/@me" {
        return Json(json!({"id":bot.to_string(),"name":"fixture","description":"","bot_public":false,
            "bot_require_code_grant":false,"verify_key":"fixture","rpc_origins":[],"integration_types_config":{},
            "owner":discord_user_json(USER_ID,"queue-user",false)})).into_response();
    }
    if (method == Method::GET && path == format!("/api/v10/applications/{bot}/commands"))
        || (method == Method::PUT
            && path == format!("/api/v10/applications/{bot}/guilds/{GUILD_ID}/commands"))
    {
        return Json(json!([])).into_response();
    }
    if method == Method::POST && path == "/api/v10/interactions/9379/fixture/callback" {
        return StatusCode::NO_CONTENT.into_response();
    }
    let route_channel = path
        .strip_prefix("/api/v10/channels/")
        .and_then(|rest| rest.split('/').next())
        .and_then(|id| id.parse::<u64>().ok());
    let channel_allowed = route_channel.is_some_and(|id| state.accepts_channel(id));
    if method == Method::GET
        && let Some(id) = route_channel
        && path == format!("/api/v10/channels/{id}")
    {
        if state.failing.lock().expect("failing").contains(&id) {
            state.failed_reads.fetch_add(1, Ordering::SeqCst);
            let failed = json!({"message": "channel lookup failed", "code": 0});
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(failed)).into_response();
        }
        if let Some(name) = state.named.lock().expect("named").get(&id) {
            return Json(guild_channel_json(id, name)).into_response();
        }
        if let Some(thread) = state.threads.lock().expect("threads").get(&id).cloned() {
            return Json(thread).into_response();
        }
        if channel_allowed {
            let unknown = json!({"message": "Unknown Channel", "code": 10003});
            return (StatusCode::NOT_FOUND, Json(unknown)).into_response();
        }
    }
    if method == Method::POST
        && let Some(id) = route_channel
        && path == format!("/api/v10/channels/{id}/threads")
    {
        let parent = id.to_string();
        let threads = state.threads.lock().expect("threads").clone();
        if let Some(thread) = threads
            .values()
            .filter(|thread| thread["parent_id"] == parent)
            .min_by_key(|thread| thread["id"].as_str().unwrap().parse::<u64>().unwrap())
        {
            let body = axum::body::to_bytes(request.into_body(), 65536)
                .await
                .unwrap();
            let create: Value = serde_json::from_slice(&body).unwrap();
            let mut thread = thread.clone();
            thread["type"] = create["type"].clone();
            state.thread_creates.lock().unwrap().push(create);
            state.opened_threads.fetch_add(1, Ordering::SeqCst);
            return (StatusCode::CREATED, Json(thread)).into_response();
        }
    }
    if method == Method::GET && path == format!("/api/v10/guilds/{GUILD_ID}/channels") {
        let channels = state
            .named
            .lock()
            .unwrap()
            .iter()
            .map(|(&id, name)| guild_channel_json(id, name))
            .collect();
        return Json(Value::Array(channels)).into_response();
    }
    if method == Method::GET
        && let Some(response) = guild_discovery_response(&path)
    {
        return Json(response).into_response();
    }
    let message_channel = path
        .strip_prefix("/api/v10/channels/")
        .and_then(|rest| rest.strip_suffix("/messages"))
        .and_then(|id| id.parse::<u64>().ok());
    if method == Method::POST
        && channel_allowed
        && let Some(channel_id) = message_channel
    {
        let body = match axum::body::to_bytes(request.into_body(), 1024 * 1024).await {
            Ok(body) => body,
            Err(error) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"message": error.to_string(), "code": 0})),
                )
                    .into_response();
            }
        };
        let payload: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
        let content = payload
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        state
            .channel_posts
            .lock()
            .expect("channel posts")
            .push((channel_id, content.clone()));
        if content.contains("위임 접수") && state.hold_accept.swap(false, Ordering::SeqCst) {
            state.accept_started.notify_one();
            state.release_accept.notified().await;
        }
        if state
            .invalid_post
            .lock()
            .unwrap()
            .take_if(|(id, text)| *id == channel_id && content.contains(text.as_str()))
            .is_some()
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"message":"Invalid Form Body","code":50035})),
            )
                .into_response();
        }
        if matches!(content.as_str(), "..." | "⠋ 계속 처리 중") {
            let index = state.placeholder_posts.fetch_add(1, Ordering::SeqCst);
            if index == 0 && state.park_first_placeholder.load(Ordering::SeqCst) {
                // Subscribe before announcing arrival so an immediate release is retained.
                let released = state.release_first_placeholder.notified();
                state.first_placeholder_arrived.notify_waiters();
                released.await;
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"message": "release A", "code": 0})),
                )
                    .into_response();
            }
        } else {
            state.local_note_posts.fetch_add(1, Ordering::SeqCst);
            if state.hold_next_note.swap(false, Ordering::SeqCst) {
                state.note_held.notify_one();
                state.release_held_note.notified().await;
            }
            let answer = *state.note_answer.lock().expect("note answer");
            if answer == NoteAnswer::Refuse {
                let refusal = json!({"message": "Missing Access", "code": 50001});
                return (StatusCode::FORBIDDEN, Json(refusal)).into_response();
            }
            if answer == NoteAnswer::Stall {
                let created = mint_message(&state, &payload, &content, channel_id, bot);
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                return created;
            }
        }
        let created = mint_message(&state, &payload, &content, channel_id, bot);
        if state.lose_response(channel_id, &content) {
            return StatusCode::OK.into_response();
        }
        return created;
    }

    // `catch_up` reads this before it can reach its dedup branch; an unseeded
    // channel answers "nothing to catch up" rather than an error.
    if method == Method::GET
        && let Some(channel_id) = message_channel
        && (channel_id == CHANNEL_ID || channel_allowed)
    {
        if let Ok(Query(query)) = Query::<HistoryQuery>::try_from_uri(request.uri()) {
            state
                .history_queries
                .lock()
                .expect("history queries")
                .push(query.clone());
            if state.reject_next_history.swap(false, Ordering::SeqCst) {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"message":"fixture history temporarily unavailable","code":0})),
                )
                    .into_response();
            }
            if state.hold_next_history.swap(false, Ordering::SeqCst) {
                state.history_held.notify_one();
                state.release_held_history.notified().await;
            }
            let history = state.history.lock().expect("mock history");
            let scoped;
            let history = if state.events.lock().unwrap().is_some() {
                scoped = history
                    .iter()
                    .filter(|m| m["channel_id"] == channel_id.to_string())
                    .cloned()
                    .collect::<Vec<_>>();
                &scoped
            } else {
                &*history
            };
            if let Some(page) = history_page(history, &query) {
                return Json(Value::Array(page)).into_response();
            }
        }
    }
    let message_id = route_channel
        .filter(|_| channel_allowed)
        .and_then(|channel| {
            path.strip_prefix(&format!("/api/v10/channels/{channel}/messages/"))?
                .parse::<u64>()
                .ok()
        });
    if method == Method::PATCH
        && let Some(id) = message_id
    {
        let body = axum::body::to_bytes(request.into_body(), 1024 * 1024)
            .await
            .unwrap_or_default();
        let payload: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
        let content = payload
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let owned = match state.messages.lock().expect("mock messages").get(&id) {
            Some(message) => route_channel == Some(message.channel),
            None => state.seeded.lock().expect("seeded").contains_key(&id),
        };
        if !owned || state.deleted.lock().unwrap().contains(&id) {
            let missing = json!({"message": "Unknown Message", "code": 10008});
            return (StatusCode::NOT_FOUND, Json(missing)).into_response();
        }
        let held = {
            let mut gate = state.hold_edit.lock().expect("held edit");
            if gate
                .as_ref()
                .is_some_and(|(target, text)| *target == id && content.contains(text))
            {
                gate.take();
                true
            } else {
                false
            }
        };
        if held {
            state.edit_held.notify_one();
            state.release_held_edit.notified().await;
        }
        state.record(json!({"edit":payload,"id":id}));
        if payload.get("content").is_some() {
            if let Some(message) = state.messages.lock().expect("mock messages").get_mut(&id) {
                message.content = content.to_string();
            } else if let Some(seeded) = state.seeded.lock().expect("seeded").get_mut(&id) {
                *seeded = content.to_string();
            }
        }
        if state.lose_response(id, content) {
            return StatusCode::OK.into_response();
        }
        if let Some(m) = state
            .history
            .lock()
            .unwrap()
            .iter_mut()
            .find(|m| history_message_id(m) == id)
        {
            if let Some(components) = payload.get("components") {
                m["components"] = components.clone();
            }
            if payload.get("content").is_some() {
                m["content"] = json!(content);
            }
            m["edited_timestamp"] = json!(chrono::Utc::now());
            return Json(m.clone()).into_response();
        }
        return Json(discord_message_json(id, content)).into_response();
    }
    if method == Method::POST
        && channel_allowed
        && route_channel.is_some_and(|id| path == format!("/api/v10/channels/{id}/typing"))
    {
        return StatusCode::NO_CONTENT.into_response();
    }

    if (method == Method::PUT || method == Method::DELETE)
        && channel_allowed
        && let Some(channel) = route_channel
        && let Some(rest) = path.strip_prefix(&format!("/api/v10/channels/{channel}/messages/"))
        && let Some((message, reaction)) = rest.split_once("/reactions/")
        && let Ok(message) = message.parse::<u64>()
        && let Some((emoji, user)) = reaction.split_once('/')
        && !emoji.is_empty()
        && (user == "@me" || user.parse::<u64>().is_ok())
    {
        if method == Method::PUT && user == "@me" && emoji.eq_ignore_ascii_case("%F0%9F%93%AC") {
            state.queued.lock().unwrap().insert(message);
        }
        return StatusCode::NO_CONTENT.into_response();
    }
    if method == Method::DELETE && message_id.is_some() {
        if state.forbid_deletes.load(Ordering::SeqCst) {
            state.delete_refusals.fetch_add(1, Ordering::SeqCst);
            return (
                StatusCode::FORBIDDEN,
                Json(json!({"message":"Missing Access","code":50001})),
            )
                .into_response();
        }
        state.deleted.lock().expect("deleted").extend(message_id);
        state
            .history
            .lock()
            .unwrap()
            .retain(|m| Some(history_message_id(m)) != message_id);
        return StatusCode::NO_CONTENT.into_response();
    }
    // A seeded message reads back until it is deleted.
    if method == Method::GET
        && channel_allowed
        && let (Some(channel), Some(id)) = (route_channel, message_id)
        && path == format!("/api/v10/channels/{channel}/messages/{id}")
        && let Some(m) = state
            .history
            .lock()
            .unwrap()
            .iter()
            .find(|m| history_message_id(m) == id && m["channel_id"] == channel.to_string())
    {
        return Json(m.clone()).into_response();
    }
    let seeded = message_id.and_then(|id| state.seeded.lock().expect("seeded").get(&id).cloned());
    if method == Method::GET
        && channel_allowed
        && path.contains("/messages/")
        && let (Some(id), Some(content)) = (message_id, seeded)
    {
        if !state.deleted.lock().expect("deleted").contains(&id) {
            let mut message = discord_message_json(id, &content);
            message["channel_id"] = json!(route_channel.unwrap_or(CHANNEL_ID).to_string());
            return Json(message).into_response();
        }
        let missing = json!({"message": "Unknown Message", "code": 10008});
        return (StatusCode::NOT_FOUND, Json(missing)).into_response();
    }
    // `catch_up` resolves the bot identity here and skips every candidate whose
    // author matches it, so `/users/@me` must not answer with the human.
    if method == Method::GET && path == "/api/v10/users/@me" {
        return Json(discord_user_json(bot, "queue-bot", true)).into_response();
    }
    if method == Method::GET
        && let Some(user) = path
            .strip_prefix("/api/v10/users/")
            .and_then(|id| id.parse::<u64>().ok())
    {
        if (BOT_ID..=BOT_ID + 3).contains(&user) {
            return Json(discord_user_json(user, "queue-bot", true)).into_response();
        }
        if user == USER_ID || state.events.lock().unwrap().is_none() {
            return Json(discord_user_json(USER_ID, "queue-user", false)).into_response();
        }
    }

    state
        .unhandled
        .lock()
        .expect("unhandled log")
        .push(format!("{method} {path}"));
    (
        StatusCode::NOT_FOUND,
        Json(json!({"message": format!("unhandled {method} {path}"), "code": 0})),
    )
        .into_response()
}

impl DiscordMockState {
    pub(crate) fn message_id(&self) -> u64 {
        if self.events.lock().unwrap().is_some() {
            self.next_response_id.fetch_max(
                (chrono::Utc::now().timestamp_millis() as u64 - 1420070400000) << 22,
                Ordering::SeqCst,
            );
        }
        self.next_response_id.fetch_add(1, Ordering::SeqCst)
    }

    pub(crate) fn record(&self, event: Value) {
        use std::io::Write;
        if let Some(file) = self.events.lock().unwrap().as_mut() {
            writeln!(file, "{}", json!({"at":chrono::Utc::now(),"event":event})).unwrap();
        }
    }
}

async fn gateway_socket(
    State(state): State<DiscordMockState>,
    method: Method,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let Ok(ws) = ws else {
        state.reject(format!("{method} /gateway"));
        return StatusCode::BAD_REQUEST.into_response();
    };
    use axum::extract::ws::Message;
    ws.on_upgrade(move |mut socket| async move {
        let mut events = state.dispatch.subscribe();
        let mut seq = 0;
        let mut identity = None;
        let hello = json!({"op":10,"d":{"heartbeat_interval":1000}});
        if socket
            .send(Message::Text(hello.to_string().into()))
            .await
            .is_err()
        {
            return;
        }
        loop {
            let mut frame = tokio::select! {
                incoming=socket.recv()=>{
                    let text=match incoming {
                        Some(Ok(Message::Text(text)))=>text,
                        Some(Ok(Message::Ping(_) | Message::Pong(_)))=>continue,
                        Some(Ok(Message::Binary(_)))=>{state.reject("malformed Gateway frame".into());break},
                        _=>break,
                    };
                    let Ok(data)=serde_json::from_str::<Value>(&text) else {
                        state.reject("malformed Gateway frame".into());break
                    };
                    let token=data["d"]["token"].as_str().map(|s|s.strip_prefix("Bot ").unwrap_or(s));
                    match data["op"].as_u64(){
                        Some(2)=>{
                            let Some(bot)=state.resolve_bot(token) else {state.reject("invalid IDENTIFY".into());break};
                            identity=Some(bot);
                            let session=uuid::Uuid::new_v4().to_string();
                            state.sessions.lock().unwrap().insert(session.clone(),bot);
                            json!({"op":0,"t":"READY","d":{
                            "v":10,"user":discord_user_json(bot,"queue-bot",true),"guilds":[{"id":GUILD_ID.to_string(),"unavailable":true}],
                            "session_id":session,"resume_gateway_url":state.gateway,
                            "application":{"id":bot.to_string(),"flags":0},"shard":[0,1]}})},
                        Some(6)=>{
                            let d=&data["d"];
                            let expected=d["session_id"].as_str().and_then(|id|state.sessions.lock().unwrap().get(id).copied());
                            let Some(last)=d["seq"].as_u64().filter(|n| *n<u64::MAX && expected.is_some() && expected==state.resolve_bot(token)) else {
                                state.reject("invalid RESUME".into());break
                            };
                            identity=expected;
                            seq=last;
                            json!({"op":0,"t":"RESUMED","d":{}})
                        },
                        Some(1)=>json!({"op":11}),
                        Some(3)=>continue,
                        op=>{state.unhandled.lock().unwrap().push(format!("gateway {op:?}"));break}
                    }
                },
                event=events.recv(), if identity.is_some()=> {
                    let Ok(event)=event else {break};
                    if event["t"]=="INTERACTION_CREATE" && event["d"]["application_id"]!=identity.unwrap().to_string(){continue}
                    event
                }
            };
            if frame["op"] == 0 {
                seq += 1;
                frame["s"] = json!(seq);
            }
            if socket
                .send(Message::Text(frame.to_string().into()))
                .await
                .is_err()
            {
                break;
            }
            state.record(frame.clone());
            if frame["t"]=="RESUMED"{state.resumed.store(true,Ordering::SeqCst);}
            if frame["t"] == "READY" || frame["t"] == "RESUMED" {
                state.ready.fetch_add(1, Ordering::SeqCst);
            }
        }
    })
}

pub(crate) async fn start(
    state: DiscordMockState,
) -> (String, String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock Discord");
    let address = listener.local_addr().expect("mock Discord address");
    let state = DiscordMockState {
        gateway: Some(format!("ws://{address}/gateway")),
        ..state
    };
    let app = Router::new()
        .route("/gateway", any(gateway_socket))
        .fallback(discord_rest)
        .with_state(state);
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("serve mock Discord");
    });
    (
        format!("http://{address}"),
        format!("ws://{address}/gateway"),
        server,
    )
}

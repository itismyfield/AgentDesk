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

pub use super::mock_support::*;

type AdmissionProbe =
    dyn for<'a> Fn(&'a Method, &'a str) -> futures::future::BoxFuture<'a, ()> + Send + Sync;

pub const CHANNEL_ID: u64 = 940_487_400_000_001;
pub const USER_ID: u64 = 940_487_400_000_002;
pub const GUILD_ID: u64 = 940_487_400_000_009;
pub const NON_OWNER_USER_ID: u64 = 940_487_400_000_010;
const FIRST_RESPONSE_MESSAGE_ID: u64 = 940_487_400_000_021;

#[derive(Clone, Debug)]
pub struct MintedMessage {
    pub channel: u64,
    pub reply_to: Option<u64>,
    pub content: String,
}

type MintedMessages = std::collections::BTreeMap<u64, MintedMessage>;
type NonceMessages = std::collections::HashMap<(u64, u64, String), Value>;
type HeldEdit = Arc<Mutex<Option<(u64, String)>>>;

pub(super) struct HeldResponse {
    pub(super) channel: u64,
    pub(super) bot: u64,
    pub(super) method: Method,
    pub(super) last_post: Option<String>,
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteAnswer {
    Create,
    Refuse,
    Stall,
}

#[derive(Clone)]
pub struct DiscordMockState {
    pub decision_fixture: Arc<Mutex<Option<DecisionFixture>>>,
    pub decision_calls: Arc<AtomicUsize>,
    pub decision_first_text_calls: Arc<AtomicUsize>,
    pub decision_inputs: Arc<Mutex<Vec<String>>>,
    nonces: Arc<Mutex<NonceMessages>>,
    pub(super) placeholder_posts: Arc<AtomicUsize>,
    pub local_note_posts: Arc<AtomicUsize>,
    pub(super) note_answer: Arc<Mutex<NoteAnswer>>,
    pub(super) hold_next_note: Arc<AtomicBool>,
    pub(super) note_held: Arc<Notify>,
    pub(super) release_held_note: Arc<Notify>,
    pub stall_message_read: Arc<AtomicU64>,
    pub(super) hold_edit: HeldEdit,
    pub invalid_post: HeldEdit,
    pub unconfirmed_write: HeldEdit,
    pub(super) edit_held: Arc<Notify>,
    pub(super) release_held_edit: Arc<Notify>,
    pub unhandled: Arc<Mutex<Vec<String>>>,
    pub dispatch: tokio::sync::broadcast::Sender<Value>,
    pub ready: Arc<AtomicUsize>,
    pub queued: Arc<Mutex<std::collections::HashSet<u64>>>,
    pub resumed: Arc<AtomicBool>,
    sessions: Arc<Mutex<std::collections::HashMap<String, u64>>>,
    pub(super) slash: Arc<Mutex<std::collections::HashMap<&'static str, SlashExchange>>>,
    pub gateway_reply: Arc<Mutex<Option<Value>>>,
    gateway: Option<String>,
    pub events: Arc<Mutex<Option<std::fs::File>>>,
    transport_probes: Arc<AtomicUsize>,
    pub(super) history: Arc<Mutex<Vec<Value>>>,
    pub(super) history_queries: Arc<Mutex<Vec<HistoryQuery>>>,
    pub(super) reject_next_history: Arc<AtomicBool>,
    pub(super) hold_next_history: Arc<AtomicBool>,
    pub(super) history_held: Arc<Notify>,
    pub(super) release_held_history: Arc<Notify>,
    pub(super) messages: Arc<Mutex<MintedMessages>>,
    pub channel_posts: Arc<Mutex<Vec<(u64, String)>>>,
    pub(super) hold_response: Arc<Mutex<Option<HeldResponse>>>,
    pub(super) deleted: Arc<Mutex<Vec<u64>>>,
    pub(super) delete_refusals: Arc<AtomicUsize>,
    pub(super) delete_error: Arc<Mutex<Option<(StatusCode, u32)>>>,
    pub(super) seeded: Arc<Mutex<std::collections::HashMap<u64, String>>>,
    pub(super) extra_channels: Arc<Mutex<std::collections::HashSet<u64>>>,
    pub(super) extra_users: Arc<Mutex<std::collections::HashSet<u64>>>,
    pub(super) threads: Arc<Mutex<std::collections::HashMap<u64, Value>>>,
    pub accept_started: Arc<Notify>,
    pub release_accept: Arc<Notify>,
    pub hold_accept: Arc<AtomicBool>,
    pub thread_creates: Arc<Mutex<Vec<Value>>>,
    pub opened_threads: Arc<AtomicUsize>,
    pub(super) named: Arc<Mutex<std::collections::HashMap<u64, String>>>,
    pub(super) failing: Arc<Mutex<std::collections::HashSet<u64>>>,
    pub(super) failed_reads: Arc<AtomicUsize>,
    next_response_id: Arc<AtomicU64>,
    pub(super) admission_probe: Arc<Mutex<Option<Arc<AdmissionProbe>>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionFixture {
    Answer,
    Choice(&'static str),
    Error,
    Timeout,
}

impl DiscordMockState {
    pub fn new() -> Self {
        Self {
            decision_fixture: Arc::default(),
            decision_calls: Arc::default(),
            decision_first_text_calls: Arc::default(),
            decision_inputs: Arc::default(),
            nonces: Arc::default(),
            placeholder_posts: Arc::new(AtomicUsize::new(0)),
            local_note_posts: Arc::new(AtomicUsize::new(0)),
            note_answer: Arc::new(Mutex::new(NoteAnswer::Create)),
            hold_next_note: Arc::new(AtomicBool::new(false)),
            note_held: Arc::new(Notify::new()),
            release_held_note: Arc::new(Notify::new()),
            stall_message_read: Arc::default(),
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
            hold_response: Arc::default(),
            deleted: Arc::new(Mutex::new(Vec::new())),
            delete_refusals: Arc::default(),
            delete_error: Arc::default(),
            seeded: Arc::new(Mutex::new(std::collections::HashMap::new())),
            extra_channels: Arc::new(Mutex::new(std::collections::HashSet::new())),
            extra_users: Arc::new(Mutex::new(std::collections::HashSet::new())),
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
        let edited = request.method() == Method::PATCH;
        let body = axum::body::to_bytes(request.into_body(), 64 * 1024).await;
        let payload: Option<Value> = body
            .ok()
            .and_then(|body| serde_json::from_slice(&body).ok());
        let mut exchanges = self.slash.lock().unwrap();
        let exchange = exchanges.get_mut(token).expect("registered slash exchange");
        if endpoint == SlashEndpoint::Original
            && !edited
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
        }
        if edited
            && exchange.deferred
            && exchange.reply.is_none()
            && let (Some(card), Some(edit)) = (&mut exchange.original, &payload)
        {
            for field in ["content", "embeds", "components"] {
                if let Some(value) = edit.get(field) {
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
            return Json(card.clone()).into_response();
        }
        let deferral = if exchange.original.is_some() { 6 } else { 5 };
        if endpoint == SlashEndpoint::Callback
            && !exchange.deferred
            && payload
                .as_ref()
                .is_some_and(|value| value["type"] == deferral)
        {
            exchange.deferred = true;
            return StatusCode::NO_CONTENT.into_response();
        }
        if (endpoint == SlashEndpoint::Followup || edited)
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

    pub fn seed_history_message(&self, message: Value) {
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
                content: message_text(&message).to_owned(),
            });
        self.history.lock().expect("mock history").push(message);
    }

    async fn hold_note(&self) {
        let release = self.release_held_note.notified();
        self.note_held.notify_one();
        release.await;
    }

    async fn pause_response(&self, channel: u64, bot: u64, method: Method) {
        let hold = self.hold_response.lock().unwrap().take_if(|h| {
            h.channel == channel
                && h.bot == bot
                && h.method == method
                && h.last_post.as_ref().is_none_or(|marker| {
                    let posts = self.channel_posts.lock().unwrap();
                    let last = posts.iter().rfind(|(id, _)| *id == channel);
                    last.is_some_and(|(_, text)| text.contains(marker))
                })
        });
        if hold.is_some() {
            self.hold_note().await;
        }
    }

    fn lose_response(&self, id: u64, content: &str) -> bool {
        self.unconfirmed_write
            .lock()
            .unwrap()
            .take_if(|(target, text)| *target == id && text.as_str() == content)
            .is_some()
    }

    pub fn allow_channel(&self, channel_id: u64) {
        self.extra_channels
            .lock()
            .expect("allowed channels")
            .insert(channel_id);
    }

    pub fn allow_user(&self, user_id: u64) {
        self.extra_users
            .lock()
            .expect("allowed users")
            .insert(user_id);
    }

    pub fn allow_guild_channel(&self, channel: u64, name: &str) {
        self.allow_channel(channel);
        self.name_channel(channel, name);
    }

    pub fn name_channel(&self, channel: u64, name: &str) {
        let mut named = self.named.lock().expect("named channels");
        named.insert(channel, name.to_string());
    }

    pub fn add_thread(&self, thread: u64, parent: u64) {
        self.add_thread_kind(thread, parent, 11);
    }

    pub fn close_thread(&self, thread: u64, locked: bool) {
        self.threads.lock().unwrap().get_mut(&thread).unwrap()["thread_metadata"] = json!({
            "archived": !locked, "locked": locked, "auto_archive_duration": 60,
            "archive_timestamp": "2026-10-12T00:00:00Z"
        });
    }

    pub fn add_thread_kind(&self, thread: u64, parent: impl Into<Option<u64>>, kind: u8) {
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

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryQuery {
    pub limit: Option<usize>,
    pub before: Option<u64>,
    pub after: Option<u64>,
}

pub fn guild_channel_json(id: u64, name: &str) -> Value {
    json!({"id": id.to_string(), "type": 0, "guild_id": GUILD_ID.to_string(), "name": name})
}

pub fn host_port_probe(request: &Request<Body>) -> bool {
    request.method() == Method::GET
        && request.uri() == "/"
        && !request.headers().contains_key("authorization")
        && request
            .headers()
            .get("user-agent")
            .is_some_and(|value| value == "Go-http-client/1.1")
}

pub fn guild_discovery_response(path: &str) -> Option<Value> {
    if path == "/api/v10/users/@me/guilds" {
        return Some(
            json!([{"id": GUILD_ID.to_string(), "name": "scenario", "icon": null,
            "owner": false, "permissions": "0", "features": []}]),
        );
    }
    (path == format!("/api/v10/guilds/{GUILD_ID}/threads/active"))
        .then(|| json!({"threads": [], "members": [], "has_more": false}))
}

pub(super) fn thread_channel_json(id: u64, parent: Option<u64>, kind: u8) -> Value {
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

pub fn history_message_json(id: u64, content: &str, bot: bool) -> Value {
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

fn history_message(history: &[Value], message: &Value) -> Value {
    let mut result = message.clone();
    let reference = &message["message_reference"];
    if let Some(id) = reference["message_id"].as_str()
        && (reference["channel_id"].is_null() || reference["channel_id"] == message["channel_id"])
    {
        result["referenced_message"] = history
            .iter()
            .find(|m| m["channel_id"] == message["channel_id"] && m["id"] == id)
            .cloned()
            .unwrap_or_default();
    }
    result
}

fn history_page(history: &[Value], query: &HistoryQuery) -> Option<Vec<Value>> {
    let limit = query.limit.unwrap_or(50);
    if (query.before.is_some() && query.after.is_some()) || !(1..=100).contains(&limit) {
        return None;
    }
    let mut page: Vec<_> = history
        .iter()
        .filter(|message| {
            let id = history_message_id(message);
            query.before.is_none_or(|before| id < before)
                && query.after.is_none_or(|after| id > after)
        })
        .collect();
    page.sort_by_key(|message| std::cmp::Reverse(history_message_id(message)));
    let keep = page.len().min(limit);
    if query.after.is_some() {
        page.drain(..page.len() - keep);
    } else {
        page.truncate(keep);
    }
    Some(
        page.into_iter()
            .map(|m| history_message(history, m))
            .collect(),
    )
}

pub(crate) fn message_text(message: &Value) -> &str {
    displayed_text(message, message["content"].as_str().unwrap_or_default())
}

pub fn displayed_text<'a>(payload: &'a Value, content: &'a str) -> &'a str {
    if content.is_empty()
        && let Some([card]) = payload["embeds"].as_array().map(Vec::as_slice)
        && card["color"] == 0x3498DB
        && card["title"].is_string()
        && (card["type"].is_null() || card["type"] == "rich")
    {
        return card["description"].as_str().unwrap_or_default();
    }
    content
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
            content: displayed_text(payload, content).to_owned(),
        },
    );
    let mut message = discord_message_json(id, content);
    if reply_to.is_some() {
        message["message_reference"] = payload["message_reference"].clone();
        message["type"] = json!(19);
    }
    for field in ["embeds", "components"] {
        if let Some(value) = payload.get(field) {
            message[field] = value.clone();
        }
    }
    message["channel_id"] = json!(channel_id.to_string());
    message["author"] = discord_user_json(bot, "queue-bot", true);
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
            Some("fake-mailbox") => Some(BOT_ID + 4),
            _ if self.events.lock().unwrap().is_none() => Some(BOT_ID),
            _ => None,
        }
    }
}

fn decision_choice_response(choice: &str) -> Response {
    let probabilities: serde_json::Map<String, Value> = ["하", "중", "상", "극상"]
        .into_iter()
        .map(|key| (key.to_owned(), json!(if key == choice { 1.0 } else { 0.0 })))
        .collect();
    Json(json!({
        "answers": {
            "q": {
                "type": "choice",
                "choice": choice,
                "confidence": 1.0,
                "probabilities": probabilities,
            }
        }
    }))
    .into_response()
}

pub fn decision_request_has_first_text(body: &Value) -> bool {
    body.pointer("/input/0/text")
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|context| context.get("첫 글").cloned())
        .is_some_and(|first| !first.is_null() && first.as_str() != Some(""))
}

async fn discord_rest(State(state): State<DiscordMockState>, request: Request<Body>) -> Response {
    let method = request.method().clone();
    let path = request.uri().path();
    if method == Method::POST && path == "/api/v10/decision-fixture" {
        let fixture = *state.decision_fixture.lock().unwrap();
        if let Some(fixture) = fixture {
            if request
                .headers()
                .get("x-goog-api-key")
                .and_then(|key| key.to_str().ok())
                != Some("fake-decision-fixture")
            {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            let Some(body) = axum::body::to_bytes(request.into_body(), 64 * 1024)
                .await
                .ok()
                .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let expected = ["하", "중", "상", "극상"];
            if body["questions"]["q"]["type"] != "choice"
                || !body["questions"]["q"]["criteria"]
                    .as_object()
                    .is_some_and(|criteria| {
                        criteria.len() == expected.len()
                            && expected.iter().all(|key| criteria.contains_key(*key))
                    })
            {
                state.reject("unexpected decision fixture question".into());
                return StatusCode::BAD_REQUEST.into_response();
            }
            let has_first_text = decision_request_has_first_text(&body);
            let total = state.decision_calls.fetch_add(1, Ordering::SeqCst) + 1;
            let with_first_text = if has_first_text {
                state
                    .decision_first_text_calls
                    .fetch_add(1, Ordering::SeqCst)
                    + 1
            } else {
                state.decision_first_text_calls.load(Ordering::SeqCst)
            };
            if let Some(input) = body.pointer("/input/0/text").and_then(Value::as_str) {
                state.decision_inputs.lock().unwrap().push(input.to_owned());
            }
            state.record(json!({
                "decision_fixture": {
                    "calls": total,
                    "with_first_text": with_first_text,
                    "has_first_text": has_first_text,
                }
            }));
            return match fixture {
                DecisionFixture::Answer => decision_choice_response("중"),
                DecisionFixture::Choice(choice) if expected.contains(&choice) => {
                    decision_choice_response(choice)
                }
                DecisionFixture::Choice(_) => {
                    state.reject("unexpected decision fixture choice".into());
                    StatusCode::BAD_REQUEST.into_response()
                }
                DecisionFixture::Error => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                DecisionFixture::Timeout => {
                    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
                    StatusCode::REQUEST_TIMEOUT.into_response()
                }
            };
        }
    }
    if let Some((token, endpoint, bot)) = state.slash_route(path)
        && ((endpoint == SlashEndpoint::Original && matches!(method, Method::GET | Method::PATCH))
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
    wait_gateway_fixture(&method, path).await;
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
        probe(&method, &path).await;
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
        state.pause_response(id, bot, Method::GET).await;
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
            .or_else(|| {
                payload
                    .pointer("/components/0/components/0/content")
                    .filter(|v| v.as_str().is_some_and(|t| t.contains("**대기 중**")))
            })
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        state
            .channel_posts
            .lock()
            .expect("channel posts")
            .push((channel_id, displayed_text(&payload, &content).to_owned()));
        if content.contains("**대기 중**") && state.hold_accept.swap(false, Ordering::SeqCst) {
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
            state.placeholder_posts.fetch_add(1, Ordering::SeqCst);
        } else {
            state.local_note_posts.fetch_add(1, Ordering::SeqCst);
            if state.hold_next_note.swap(false, Ordering::SeqCst) {
                state.hold_note().await;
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
        state.pause_response(channel_id, bot, Method::POST).await;
        if state.lose_response(channel_id, &content) {
            return StatusCode::OK.into_response();
        }
        return created;
    }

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
    if method == Method::GET
        && let Some(id) = message_id
        && state
            .stall_message_read
            .compare_exchange(id, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    {
        return std::future::pending().await;
    }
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
                message.content = displayed_text(&payload, content).to_owned();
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
            for field in ["content", "components", "embeds"] {
                if let Some(value) = payload.get(field) {
                    m[field] = value.clone();
                }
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
        if let Some((status, code)) = *state.delete_error.lock().unwrap() {
            state.delete_refusals.fetch_add(1, Ordering::SeqCst);
            return (
                status,
                Json(json!({"message":"delete refused","code":code})),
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
    if method == Method::GET
        && channel_allowed
        && let (Some(channel), Some(id)) = (route_channel, message_id)
        && path == format!("/api/v10/channels/{channel}/messages/{id}")
    {
        let history = state.history.lock().unwrap();
        if let Some(m) = history
            .iter()
            .find(|m| history_message_id(m) == id && m["channel_id"] == channel.to_string())
        {
            return Json(history_message(&history, m)).into_response();
        }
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
    if method == Method::GET
        && let (Some(channel), Some(id)) = (route_channel, message_id)
        && state
            .threads
            .lock()
            .unwrap()
            .get(&id)
            .is_some_and(|thread| thread["parent_id"] == channel.to_string())
    {
        let missing = json!({"message": "Unknown Message", "code": 10008});
        return (StatusCode::NOT_FOUND, Json(missing)).into_response();
    }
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
        if state.extra_users.lock().unwrap().contains(&user) {
            return Json(discord_user_json(user, "other-user", false)).into_response();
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
    pub fn message_id(&self) -> u64 {
        if self.events.lock().unwrap().is_some() {
            self.next_response_id.fetch_max(
                (chrono::Utc::now().timestamp_millis() as u64 - 1420070400000) << 22,
                Ordering::SeqCst,
            );
        }
        self.next_response_id.fetch_add(1, Ordering::SeqCst)
    }

    pub fn record(&self, event: Value) {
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

pub async fn start(state: DiscordMockState) -> (String, String, tokio::task::JoinHandle<()>) {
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

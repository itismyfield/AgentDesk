use adk_runtime::services::discord_http::admitted;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::SystemTime;

use super::ids;
use crate::domain::ids::{ChannelId, MessageId};
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use poise::serenity_prelude as serenity;
use serde_json::{Value, json};
use serenity::ChannelType;
use tokio::sync::Mutex;

use super::status_panel_orphan_store::{self, SUBAGENT_WAITING, SubagentSource};
use crate::services::agent_protocol::SubagentSummary;
use crate::services::channel_roles::config_projection::remember_thread_parent;
use crate::services::chat::a2ui::DiscordMessage;
use crate::services::chat::outbound::channel::timed_channel_read;
use crate::services::chat::subagent_events::{
    Batch, Event, Runs, read_events, relay_dir, terminal_status,
};
use crate::services::claude_tui::activity::{ChildCompletion, child_description};

pub(super) use super::thread_api::CONNECT;
use status_panel_orphan_store::{RecordedCard, render_subagent_usage};
const LABEL: &str = "하위 작업";

type ThreadBinding = Arc<Mutex<Relay>>;
type CardId = (ChannelId, MessageId);
type SharedView = Arc<Mutex<View>>;

enum Output {
    Post(String, Option<String>),
    Done(String, bool),
}

#[derive(Default)]
struct Relay {
    channel: Option<ChannelId>,
    starter: Option<MessageId>,
    parent: PathBuf,
    agent: String,
    native: Option<String>,
    launched: DateTime<Utc>,
    relay_offset: u64,
    sent: u32,
    pending: VecDeque<Output>,
    tools: HashMap<String, (MessageId, String)>,
    deferred: bool,
}

fn tail_key(channel: ChannelId, path: &Path) -> (ChannelId, PathBuf) {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    (channel, path)
}

fn relay_output(row: &Value, pending: &mut VecDeque<Output>) {
    use crate::services::tui_o::writer::render_activity_tool;
    let content = &row["message"]["content"];
    let blocks = match content {
        Value::Array(blocks) => blocks.as_slice(),
        Value::String(_) => std::slice::from_ref(content),
        _ => return,
    };
    for block in blocks {
        let rendered;
        let (id, text) = match (row["type"].as_str(), block["type"].as_str()) {
            (Some("assistant"), Some("tool_use")) => {
                let name = block["name"].as_str().unwrap_or("Tool");
                rendered = render_activity_tool(name, &block["input"].to_string(), None, '·');
                let id = block["id"].as_str().filter(|id| !id.is_empty());
                (id, rendered.as_str())
            }
            (Some("assistant"), Some("text")) => (None, block["text"].as_str().unwrap_or_default()),
            (Some("assistant"), None) => (None, content.as_str().unwrap_or_default()),
            (Some("user"), Some("tool_result")) => {
                if let Some(id) = block["tool_use_id"].as_str() {
                    pending.push_back(Output::Done(id.into(), block["is_error"] == true));
                }
                continue;
            }
            _ => continue,
        };
        if !text.trim().is_empty() {
            let text = crate::utils::redact::redact_known_secrets(text);
            for chunk in super::formatting::split_message(&text) {
                pending.push_back(Output::Post(chunk, id.map(str::to_owned)));
            }
        }
    }
}

impl Relay {
    fn reader(&self) -> impl Fn(u64) -> Option<(u64, VecDeque<Output>, bool)> + Send + 'static {
        let (parent, agent) = (self.parent.clone(), self.agent.clone());
        let (native, launched) = (self.native.clone(), self.launched);
        move |start| {
            let mut pending = VecDeque::new();
            let (offset, eof) = ChildCompletion::read_output(
                &parent,
                native.as_deref(),
                &agent,
                start,
                launched,
                |row| relay_output(row, &mut pending),
            )?;
            Some((offset, pending, eof))
        }
    }

    async fn linked(binding: &ThreadBinding) -> bool {
        let read = match binding.try_lock() {
            Ok(relay) if relay.channel.is_none() => relay.reader(),
            _ => return true,
        };
        let readable = move || {
            let mut start = 0;
            while let Some((next, output, eof)) = read(start) {
                if output.iter().any(|item| matches!(item, Output::Post(..))) {
                    return true;
                }
                if eof {
                    break;
                }
                start = next;
            }
            false
        };
        tokio::task::spawn_blocking(readable).await.unwrap_or(false)
    }

    async fn relay(&mut self, http: &serenity::Http, limit: usize) {
        self.deferred = match self.flush(http, limit).await {
            Ok(more) => more,
            Err(error) => {
                let terminal = matches!(&error,
                    serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response))
                    if response.status_code.is_client_error() && response.status_code.as_u16() != 429
                );
                tracing::warn!(%error, terminal, "background subagent relay failed");
                if terminal && let Some(thread) = self.channel.take() {
                    self.tools.clear();
                    let starter = MessageId::new(thread.get());
                    let entry = CARDS.get(&starter).map(|entry| (entry.0, entry.2.clone()));
                    if let Some((card, view)) = entry {
                        let mut view = view.lock().await;
                        view.connected = Some(false);
                        let _ = view.edit(http, card).await;
                    }
                }
                !terminal
            }
        };
    }

    async fn flush(&mut self, http: &serenity::Http, mut limit: usize) -> serenity::Result<bool> {
        let Some(channel) = self.channel else {
            return Ok(false);
        };
        let mut eof = false;
        loop {
            while let Some(item) = self.pending.front() {
                match item {
                    Output::Post(chunk, tool) => {
                        let nonce = format!("s{:016x}{:08x}", channel.get(), self.sent);
                        let message = serenity::CreateMessage::new()
                            .content(chunk)
                            .nonce(serenity::Nonce::String(nonce))
                            .enforce_nonce(true);
                        let agent = tool.is_none().then_some(channel);
                        let sent = super::http::dispatch_channel_message_with_policy(
                            http, channel, message, false, agent,
                        )
                        .await?;
                        self.sent += 1;
                        if let (Some(tool), Some(line)) = (tool, chunk.strip_suffix('·')) {
                            self.tools
                                .insert(tool.clone(), (ids::message_id(sent.id), line.to_owned()));
                        }
                    }
                    Output::Done(tool, failed) => {
                        let Some((id, mut line)) = self.tools.remove(tool) else {
                            self.pending.pop_front();
                            continue;
                        };
                        line.push(if *failed { '✗' } else { '✓' });
                        if let Err(error) =
                            super::http::edit_channel_message(http, channel, id, &line).await
                        {
                            tracing::warn!(%error, %id, "background subagent tool edit failed");
                        }
                    }
                }
                self.pending.pop_front();
                limit -= 1;
                if limit == 0 {
                    return Ok(true);
                }
            }
            if eof {
                return Ok(false);
            }
            let (read, start) = (self.reader(), self.relay_offset);
            let batch = tokio::task::spawn_blocking(move || read(start))
                .await
                .map_err(std::io::Error::other)?;
            let Some(batch) = batch else { return Ok(false) };
            (self.relay_offset, self.pending, eof) = batch;
        }
    }
}

type SharedTail = Arc<Mutex<Tail>>;
static CARDS: LazyLock<DashMap<MessageId, (CardId, ThreadBinding, SharedView)>> =
    LazyLock::new(DashMap::new);
static TAILS: LazyLock<DashMap<(ChannelId, PathBuf), SharedTail>> = LazyLock::new(DashMap::new);
static SINCE: OnceLock<DateTime<Utc>> = OnceLock::new();

#[cfg(test)]
#[path = "subagent_card/fixtures"]
pub(super) mod fixtures {
    use super::*;

    pub(in crate::services::chat) fn forget_observation_for_tests(
        channel: ChannelId,
        path: &Path,
        message: MessageId,
    ) -> (bool, bool) {
        let card = CARDS.remove(&message).is_some();
        let tail = TAILS.remove(&tail_key(channel, path)).is_some();
        (card, tail)
    }

    pub(in crate::services::chat) fn observe_for_tests(
        owner: Arc<super::super::SharedData>,
        channel: ChannelId,
        path: &Path,
        since: DateTime<Utc>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let tail = TAILS.entry(tail_key(channel, path)).or_default().clone();
        observe_tail(
            tail,
            channel,
            path,
            (since, false),
            async move { Some(owner) },
        )
    }

    impl Tail {
        pub(in crate::services::chat) fn for_bot(token_hash: String) -> Self {
            Self {
                token_hash: Some(token_hash),
                ..Self::default()
            }
        }
    }
}

pub(super) fn is_output_thread(channel: ChannelId) -> bool {
    CARDS.contains_key(&MessageId::new(channel.get()))
}

pub(super) async fn has_output_starter(
    http: &Arc<serenity::Http>,
    pool: Option<&sqlx::PgPool>,
    bot: serenity::UserId,
    parent: ChannelId,
    thread: ChannelId,
) -> bool {
    let read = timed_channel_read(http, thread, "output_thread_owner").await;
    if read.ok().and_then(|read| read.guild()?.owner_id) != Some(bot) {
        return false;
    }
    if let Some(pool) = pool
        && let Ok(Some(_)) = super::external_sessions::binding::state(pool, thread.get()).await
    {
        return false;
    }
    super::thread_api::starter_source(http, bot, parent, thread)
        .await
        .is_some()
}

pub(super) fn start_observing() {
    SINCE.get_or_init(Utc::now);
}

pub(super) async fn owns_notice(
    channel: ChannelId,
    path: PathBuf,
    event: Option<&str>,
    note: &adk_runtime::services::tui_task_card::TaskNotification,
) -> bool {
    let Some(tail) = TAILS.get(&tail_key(channel, &path)).map(|t| t.clone()) else {
        return false;
    };
    let tail = tail.lock().await;
    if let Some(tool) = &note.tool_use_id {
        return tail
            .invocations
            .get(tool)
            .is_some_and(|agent| note.task_id.as_ref().is_none_or(|id| agent == id));
    }
    let Some(id) = event else {
        return false;
    };
    tail.completed_notice_ids.contains(id)
        || note
            .task_id
            .as_ref()
            .and_then(|key| tail.agents.get(key))
            .and_then(|agent| agent.running.as_ref().or(agent.early.as_ref()))
            .is_some_and(|run| !run.source.resumed)
}

pub(super) fn observe(shared: &Arc<super::SharedData>, channel: ChannelId, path: &Path) {
    let since = *SINCE.get_or_init(Utc::now);
    let key = tail_key(channel, path);
    let unfinished = TAILS.iter().filter(|entry| {
        let (owner, log) = entry.key();
        *owner == channel
            && *entry.key() != key
            && relay_dir(log).is_some()
            && relay_dir(path).is_some()
            && entry.try_lock().is_ok_and(|tail| tail.has_running())
    });
    let mut tails: Vec<_> = unfinished
        .map(|entry| (entry.value().clone(), entry.key().1.clone(), true))
        .collect();
    tails.push((
        TAILS.entry(key).or_default().clone(),
        path.to_owned(),
        false,
    ));
    for (tail, path, retired) in tails {
        let shared = Arc::clone(shared);
        let route = async move {
            shared
                .health_registry()?
                .shared_for_provider_on_channel(&shared.provider, channel)
                .await
        };
        drop(observe_tail(tail, channel, &path, (since, retired), route));
    }
}

fn observe_tail(
    tail: SharedTail,
    channel: ChannelId,
    path: &Path,
    (since, retired): (DateTime<Utc>, bool),
    route: impl Future<Output = Option<Arc<super::SharedData>>> + Send + 'static,
) -> Option<tokio::task::JoinHandle<()>> {
    let mut tail = tail.try_lock_owned().ok()?;
    tail.retired = retired;
    let idle = tail.token_hash.is_some() && !tail.has_running();
    if idle
        && std::fs::metadata(path).is_ok_and(|meta| {
            (Some(meta.len()), meta.modified().ok()) == (tail.offset, tail.modified)
        })
    {
        return None;
    }
    let path = path.to_owned();
    Some(tokio::spawn(async move {
        let result: serenity::Result<()> = async {
            let batch = if idle {
                let batch = tail.scan(&path, since).await?;
                if batch.events.is_empty() {
                    tail.offset = Some(batch.next);
                    tail.modified = batch.modified;
                    tail.runs = batch.runs;
                    return Ok(());
                }
                Some(batch)
            } else {
                None
            };
            let Some(owner) = route.await else {
                return Ok(());
            };
            let Some(http) = crate::services::chat::outbound::bot_http::bot(&owner.http) else {
                return Ok(());
            };
            let changed = tail
                .token_hash
                .as_ref()
                .is_some_and(|token| *token != owner.token_hash);
            if changed {
                (tail.token_hash, tail.recovered) = (None, None);
            }
            tail.token_hash
                .get_or_insert_with(|| owner.token_hash.clone());
            match batch.filter(|_| !changed) {
                Some(batch) => tail.apply_batch(&http, channel, &path, batch).await,
                None => tail.tick(&http, channel, &path, since).await,
            }
        }
        .await;
        if let Err(error) = result
            && !matches!(&error, serenity::Error::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
        {
            tracing::warn!(%channel, %error, "background subagent card observation deferred");
        }
    }))
}

#[derive(Default)]
pub(super) struct Tail {
    offset: Option<u64>,
    modified: Option<SystemTime>,
    token_hash: Option<String>,
    invocations: HashMap<String, String>,
    agents: HashMap<String, Agent>,
    closing: Vec<Running>,
    completed_notice_ids: HashSet<String>,
    recovered: Option<Vec<RecordedCard>>,
    runs: Runs,
    retired: bool,
}

struct Agent {
    http: Arc<serenity::Http>,
    description: String,
    thread: ThreadBinding,
    running: Option<Running>,
    early: Option<Running>,
    final_flush: bool,
}

struct View {
    source: ChannelId,
    host: ChannelId,
    title: String,
    status: &'static str,
    detail: String,
    connected: Option<bool>,
}

impl View {
    fn message(&self) -> DiscordMessage {
        let (title, status, detail) = (&self.title, self.status, &self.detail);
        let name = if title == LABEL {
            String::new()
        } else {
            format!("\n{title}")
        };
        let help = status_panel_orphan_store::subagent_help(status);
        let text = format!("### {LABEL}{name}\n-# 상태 · {status} · {detail}\n{help}");
        let button = self
            .connected
            .map(|connected| connect_row(format!("{CONNECT}:{}", self.source), connected));
        status_panel_orphan_store::subagent_message(&text, status, button)
    }

    fn starter(&self) -> DiscordMessage {
        let button = connect_row(format!("{CONNECT}:{}", self.source), true);
        let text = format!("**{}**", self.title);
        status_panel_orphan_store::subagent_message(&text, "", Some(button))
    }

    async fn edit(&self, http: &serenity::Http, id: CardId) -> serenity::Result<bool> {
        match super::http::dispatch_channel_edit(http, id.0, id.1, self.message()).await {
            Err(error) if super::http::is_unknown_message(&error) => {
                CARDS.remove(&id.1);
                Ok(false)
            }
            Err(error) if super::http::is_archived_thread(&error) => Ok(true),
            edit => edit.map(|_| true),
        }
    }
}

struct Running {
    http: Arc<serenity::Http>,
    unpublished: bool,
    source: SubagentSource,
    channel: ChannelId,
    message: MessageId,
    view: SharedView,
    link: Option<ThreadBinding>,
    native: Option<String>,
    child: ChildCompletion,
    token_hash: Option<String>,
}

impl Tail {
    pub(super) async fn tick(
        &mut self,
        http: &Arc<serenity::Http>,
        channel: ChannelId,
        path: &Path,
        since: DateTime<Utc>,
    ) -> serenity::Result<()> {
        if self.recovered.is_none()
            && let Some(token) = self.token_hash.clone()
        {
            let parent = path.to_owned();
            let stored = tokio::task::spawn_blocking(move || {
                use status_panel_orphan_store::{for_observation, recorded_runs};
                let posted = relay_dir(&parent).map(|_| recorded_runs(&parent));
                let recovered = for_observation(&token, channel.get(), &parent, since);
                (recovered, posted.unwrap_or_default())
            });
            let (recovered, posted) = stored.await.map_err(std::io::Error::other)?;
            self.invocations
                .extend(posted.into_iter().map(|run| (run.tool, run.agent)));
            self.recovered = Some(recovered);
        }
        if let Some(recovered) = &mut self.recovered {
            let mut index = 0;
            while let Some(card) = recovered.get(index) {
                if card.update(http, None).await {
                    recovered.swap_remove(index);
                } else {
                    index += 1;
                }
            }
        }
        let batch = self.scan(path, since).await?;
        self.apply_batch(http, channel, path, batch).await
    }

    fn has_running(&self) -> bool {
        self.recovered
            .as_ref()
            .is_some_and(|cards| !cards.is_empty())
            || !self.closing.is_empty()
            || self.agents.values().any(|agent| {
                agent.running.is_some()
                    || agent.early.as_ref().is_some_and(|run| run.unpublished)
                    || agent.final_flush
                    || agent.thread.try_lock().is_ok_and(|relay| relay.deferred)
            })
    }

    async fn scan(&self, path: &Path, since: DateTime<Utc>) -> std::io::Result<Batch> {
        let (path, offset, runs) = (path.to_owned(), self.offset, self.runs.clone());
        tokio::task::spawn_blocking(move || read_events(&path, offset, since, &runs))
            .await
            .map_err(std::io::Error::other)?
    }

    async fn apply_batch(
        &mut self,
        http: &Arc<serenity::Http>,
        channel: ChannelId,
        path: &Path,
        batch: Batch,
    ) -> serenity::Result<()> {
        let consumed = self.consume(http, channel, path, batch).await;
        let published = self.publish().await;
        consumed.and(published)
    }

    async fn publish(&mut self) -> serenity::Result<()> {
        let mut result = Ok(());
        let mut index = 0;
        while let Some(run) = self.closing.get_mut(index) {
            if let Err(error) = run.publish().await {
                result = result.and(Err(error));
                index += 1;
            } else {
                run.forget();
                self.closing.remove(index);
            }
        }
        for agent in self.agents.values_mut() {
            for slot in [&mut agent.running, &mut agent.early] {
                let Some(run) = slot else { continue };
                match run.publish().await {
                    Ok(true) => {}
                    Ok(false) => {
                        run.forget();
                        *slot = None;
                    }
                    Err(error) => result = result.and(Err(error)),
                }
            }
        }
        result
    }

    async fn consume(
        &mut self,
        http: &Arc<serenity::Http>,
        channel: ChannelId,
        path: &Path,
        batch: Batch,
    ) -> serenity::Result<()> {
        self.offset = Some(batch.start);
        for event in batch.events {
            self.apply_event(http, channel, path, event).await?;
        }
        for (id, agent) in &mut self.agents {
            agent.refresh(path, id).await?;
            if let Ok(mut relay) = agent.thread.clone().try_lock_owned() {
                let flush = agent.running.is_some() || agent.final_flush || relay.deferred;
                agent.final_flush = false;
                if flush && relay.channel.is_some() {
                    let http = agent.http.clone();
                    tokio::spawn(async move { relay.relay(&http, 4).await });
                }
            }
        }
        self.offset = Some(batch.next);
        self.modified = batch.modified;
        self.runs = batch.runs;
        Ok(())
    }

    async fn apply_event(
        &mut self,
        http: &Arc<serenity::Http>,
        channel: ChannelId,
        path: &Path,
        event: Event,
    ) -> serenity::Result<()> {
        match event {
            Event::Start {
                tool,
                agent,
                description,
                native,
                offset,
                resumed,
                at,
            } => {
                if self.retired || self.invocations.contains_key(&tool) {
                    return Ok(());
                }
                let child = self.agents.entry(agent.clone()).or_insert_with(|| Agent {
                    http: http.clone(),
                    description: String::new(),
                    running: None,
                    early: None,
                    final_flush: false,
                    thread: Arc::new(Mutex::new(Relay {
                        parent: path.to_owned(),
                        agent: agent.clone(),
                        native: native.clone(),
                        launched: at,
                        ..Relay::default()
                    })),
                });
                child.refresh(path, &agent).await?;
                if resumed && child.running.is_some() {
                    self.closing
                        .extend(child.finish("확인 불가", None, Some(Utc::now())).await);
                }
                if child.running.is_none() {
                    self.closing.extend(child.early.take());
                    let description = if description.is_none() && child.description.is_empty() {
                        let (path, agent) = (path.to_owned(), agent.clone());
                        tokio::task::spawn_blocking(move || child_description(&path, &agent))
                            .await
                            .ok()
                            .flatten()
                    } else {
                        description
                    };
                    if let Some(description) = description {
                        child.description = super::session_notice::preview(&description);
                    }
                    let (destination, message, view, link) = child.post(http, channel, at).await?;
                    child.http = http.clone();
                    let source = SubagentSource {
                        parent: path.to_owned(),
                        origin: Some(channel.get()),
                        tool: tool.clone(),
                        offset,
                        resumed,
                        agent: agent.clone(),
                        launched: at,
                    };
                    let run = Running {
                        http: http.clone(),
                        unpublished: false,
                        source,
                        channel: destination,
                        message,
                        view,
                        link,
                        native,
                        child: ChildCompletion::default(),
                        token_hash: self.token_hash.clone(),
                    };
                    run.record();
                    child.running = Some(run);
                    self.invocations.insert(tool, agent);
                }
            }
            Event::End {
                tool,
                agent,
                notice_uuid,
                at,
                success,
                stopped,
                waiting,
                summary,
            } => {
                let id = tool
                    .as_ref()
                    .map_or(agent.as_ref(), |tool| self.invocations.get(tool));
                let Some(child) = id.and_then(|id| self.agents.get_mut(id)) else {
                    return Ok(());
                };
                let Some(run) = child.running.as_ref().or(child.early.as_ref()) else {
                    return Ok(());
                };
                if at < run.source.launched
                    || !run.source.matches_end(
                        tool.as_deref(),
                        agent.as_deref(),
                        notice_uuid.is_some(),
                    )
                    || notice_uuid
                        .as_ref()
                        .is_some_and(|id| self.completed_notice_ids.contains(id))
                {
                    return Ok(());
                }
                if waiting {
                    child.wait().await;
                    return Ok(());
                }
                let finished = child.finish(terminal_status(success, stopped), summary, Some(at));
                self.closing.extend(finished.await);
                self.completed_notice_ids.extend(notice_uuid);
            }
            Event::Lost { tool } => {
                let agent = self.invocations.get(&tool);
                if let Some(child) = agent.and_then(|id| self.agents.get_mut(id))
                    && child
                        .running
                        .as_ref()
                        .is_some_and(|run| run.source.tool == tool)
                {
                    self.closing
                        .extend(child.finish("확인 불가", None, None).await);
                }
            }
        }
        Ok(())
    }
}

impl Running {
    async fn show(&mut self, status: &'static str, detail: String) {
        let mut view = self.view.lock().await;
        (view.status, view.detail) = (status, detail);
        self.unpublished = true;
    }

    async fn publish(&mut self) -> serenity::Result<bool> {
        if let Some(link) = &self.link
            && (self.unpublished || self.view.lock().await.connected.is_none())
        {
            let linked = Relay::linked(link).await;
            let mut view = self.view.lock().await;
            let connected = match view.connected {
                Some(true) => Some(true),
                _ => linked.then_some(false),
            };
            self.unpublished |= view.connected != connected;
            view.connected = connected;
            if linked {
                let id = (self.channel, self.message);
                CARDS.insert(id.1, (id, link.clone(), self.view.clone()));
            }
        }
        if !self.unpublished {
            return Ok(true);
        }
        let view = self.view.lock().await;
        let exists = view.edit(&self.http, (self.channel, self.message)).await?;
        self.unpublished = false;
        Ok(exists)
    }

    fn forget(&self) {
        if let Some(hash) = &self.token_hash {
            status_panel_orphan_store::forget_subagent_card(
                hash,
                self.channel.get(),
                self.message.get(),
            );
        }
    }

    fn record(&self) {
        if let Some(hash) = &self.token_hash {
            status_panel_orphan_store::record_subagent_card(
                hash,
                self.channel.get(),
                self.message.get(),
                Some(self.source.clone()),
            );
        }
    }
}

impl Agent {
    async fn refresh(&mut self, path: &Path, id: &str) -> serenity::Result<()> {
        let Some(run) = &mut self.running else {
            return Ok(());
        };
        if let Some(native) = run.native.clone() {
            let at = run.source.launched;
            let (path, id) = (path.to_owned(), id.to_owned());
            let mut child = std::mem::take(&mut run.child);
            let (child, status) = tokio::task::spawn_blocking(move || {
                let status = child.refresh(&path, &native, &id, at);
                (child, status)
            })
            .await
            .map_err(std::io::Error::other)?;
            run.child = child;
            if let Some(success) = status {
                self.early = self
                    .finish(terminal_status(success, false), None, Some(Utc::now()))
                    .await;
            }
        }
        Ok(())
    }

    async fn finish(
        &mut self,
        status: &'static str,
        summary: Option<SubagentSummary>,
        ended: Option<DateTime<Utc>>,
    ) -> Option<Running> {
        let mut run = self.running.take().or_else(|| self.early.take())?;
        let detail = match ended {
            Some(ended) => render_subagent_usage(&run.source.closing_summary(summary, ended))
                .unwrap_or_default(),
            None => run.view.lock().await.detail.clone(),
        };
        run.show(status, detail).await;
        self.final_flush = true;
        Some(run)
    }

    async fn wait(&mut self) {
        let Some(mut run) = self.running.take().or_else(|| self.early.take()) else {
            return;
        };
        run.show(SUBAGENT_WAITING, started(run.source.launched))
            .await;
        run.record();
        run.native = None;
        run.source.resumed = false;
        self.running = Some(run);
    }

    async fn post(
        &self,
        http: &Arc<serenity::Http>,
        source: ChannelId,
        launched: DateTime<Utc>,
    ) -> serenity::Result<(ChannelId, MessageId, SharedView, Option<ThreadBinding>)> {
        let mut target = timed_channel_read(http, source, "subagent_card_source").await?;
        if let serenity::Channel::Guild(channel) = &target
            && let Some(parent) = super::thread_api::card_parent(channel)
        {
            let candidate = timed_channel_read(http, parent, "subagent_card_parent").await?;
            if matches!(&candidate, serenity::Channel::Guild(c) if matches!(c.kind, ChannelType::Text | ChannelType::News))
            {
                target = candidate;
            }
        }
        let host = ids::channel_id(target.id());
        let can_connect = matches!(target, serenity::Channel::Guild(c) if matches!(c.kind, ChannelType::Text | ChannelType::News));
        let link = can_connect.then(|| self.thread.clone());
        let linked = match &link {
            Some(link) => Relay::linked(link).await,
            None => false,
        };
        let title = [self.description.as_str(), LABEL][usize::from(self.description.is_empty())];
        let view = View {
            source,
            host,
            title: title.to_owned(),
            status: "진행 중",
            detail: started(launched),
            connected: linked.then_some(false),
        };
        let msg = super::http::dispatch_channel_card(http, source, &view.message()).await?;
        let message_id = ids::message_id(msg.id);
        let view = Arc::new(Mutex::new(view));
        if linked {
            let id = (source, message_id);
            CARDS.insert(message_id, (id, self.thread.clone(), view.clone()));
        }
        Ok((source, message_id, view, link))
    }
}

fn started(at: DateTime<Utc>) -> String {
    format!("<t:{}:R>", at.timestamp())
}

fn connect_row(id: impl Into<String>, connected: bool) -> Value {
    let button = serenity::CreateButton::new(id)
        .label(["스레드 연결", "연결됨"][usize::from(connected)])
        .disabled(connected);
    json!({"type": 1, "components": [button]})
}

async fn join(http: &serenity::Http, id: CardId, thread: ChannelId, user: serenity::UserId) {
    let entry = CARDS.get(&id.1).map(|entry| (entry.0, entry.2.clone()));
    let joined = async {
        admitted(ids::sdk_channel(thread).add_thread_member(http, user)).await?;
        if let Some((card, view)) = entry {
            let mut view = view.lock().await;
            view.connected = Some(true);
            return view.edit(http, card).await.map(drop);
        }
        let mut old = super::http::channel_message_value(http, id.0, id.1).await?;
        let Some((marker, _)) = super::thread_api::connect_button(&old["components"], id.0) else {
            return Ok(());
        };
        let row = connect_row(marker, true);
        match old.pointer_mut("/components/0/components/1") {
            Some(slot) => *slot = row,
            None => old["components"] = json!([row]),
        }
        let body = json!({"components": old["components"], "allowed_mentions": {"parse": []}});
        let edit = super::http::dispatch_channel_edit(http, id.0, id.1, body);
        edit.await.map(drop)
    };
    if let Err(error) = joined.await {
        tracing::warn!(%thread, %error, "subagent thread join failed");
    }
}

pub(super) async fn connect(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
) -> String {
    let message = &component.message;
    let channel = component.channel_id;
    let allowed = component
        .member
        .as_ref()
        .and_then(|m| m.permissions)
        .is_some_and(|p| {
            p.contains(
                serenity::Permissions::VIEW_CHANNEL | serenity::Permissions::CREATE_PUBLIC_THREADS,
            )
        });
    if component.guild_id.is_none()
        || message.channel_id != channel
        || message.author.id != ctx.cache.current_user().id
        || !allowed
    {
        return "스레드를 연결할 권한이 없어요. 관리자에게 알려 주세요.".into();
    }
    match connect_card(
        &ctx.http,
        ids::channel_id(channel),
        ids::message_id(message.id),
        component.user.id,
    )
    .await
    {
        Ok(thread) => format!("<#{thread}>"),
        Err(error) => {
            tracing::warn!(%channel, %error, "background subagent thread creation failed");
            "스레드를 연결하지 못했어요. 다시 시도해 주세요.".into()
        }
    }
}

async fn existing_thread(
    http: &serenity::Http,
    parent: ChannelId,
    message: MessageId,
) -> Option<ChannelId> {
    let thread = admitted(http.get_channel(serenity::ChannelId::new(message.get())))
        .await
        .ok()?
        .guild()?;
    (super::thread_api::card_parent(&thread) == Some(parent)).then_some(ids::channel_id(thread.id))
}

pub(super) async fn connect_card(
    http: &Arc<serenity::Http>,
    channel: ChannelId,
    message: MessageId,
    user: serenity::UserId,
) -> serenity::Result<ChannelId> {
    let Some((_, binding, view)) = CARDS
        .get(&message)
        .filter(|card| card.0 == (channel, message))
        .map(|card| card.clone())
    else {
        let thread = existing_thread(http, channel, message)
            .await
            .ok_or(serenity::Error::Other("subagent thread unavailable"))?;
        remember_thread_parent(thread, channel);
        join(http, (channel, message), thread, user).await;
        return Ok(thread);
    };
    let mut bound = binding.clone().lock_owned().await;
    if let Some(thread) = bound.channel {
        join(http, (channel, message), thread, user).await;
        return Ok(thread);
    }
    let (host, name, opening) = {
        let view = view.lock().await;
        (view.host, view.title.replace('\\', ""), view.starter())
    };
    let starter = match bound.starter {
        _ if host == channel => message,
        Some(starter) => starter,
        None => {
            let sent = super::http::dispatch_channel_card(http, host, &opening).await?;
            let starter = ids::message_id(sent.id);
            CARDS.insert(starter, ((channel, message), binding, view));
            *bound.starter.insert(starter)
        }
    };
    let name: String = name.chars().take(100).collect();
    let builder = serenity::CreateThread::new(name)
        .auto_archive_duration(serenity::AutoArchiveDuration::OneHour);
    let thread = match admitted(ids::sdk_channel(host).create_thread_from_message(
        http,
        ids::sdk_message(starter),
        builder,
    ))
    .await
    {
        Ok(thread) => ids::channel_id(thread.id),
        Err(error) => existing_thread(http, host, starter).await.ok_or(error)?,
    };
    remember_thread_parent(thread, host);
    join(http, (channel, message), thread, user).await;
    bound.channel = Some(thread);
    let http = http.clone();
    tokio::spawn(async move { bound.relay(&http, usize::MAX).await });
    Ok(thread)
}

#[cfg(test)]
#[path = "subagent_card/tests"]
mod tests {
    use super::*;
    use crate::services::chat::test_fixtures::discord_http::{MockDiscord, message_json};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use serde_json::json;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn reconnected_subagent_output_inherits_parent_previews() {
        use crate::config::snapshot_reader_support::{Fixture, isolated};
        isolated(|| {
            let fixture = Fixture::new();
            let config = "agents:\n  - id: relay\n    name: Relay\n    link_previews: true\n    channels:\n      claude: {id: '7001'}\n";
            fixture.install(config, config);
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let mock = MockDiscord::start_with(Arc::new(|method, path| {
                        (method.as_str() == "GET" && path.ends_with("/channels/7009")).then(|| {
                            (
                                200,
                                json!({"id":"7009","parent_id":"7001","type":11,"name":"task"}),
                            )
                        })
                    }))
                    .await;
                    let thread = connect_card(
                        &mock.http,
                        ChannelId::new(7001),
                        MessageId::new(7009),
                        serenity::UserId::new(42),
                    )
                    .await
                    .unwrap();
                    let mut relay = Relay {
                        channel: Some(thread),
                        pending: VecDeque::from([Output::Post(
                            "https://example.test".into(),
                            None,
                        )]),
                        ..Default::default()
                    };
                    relay.flush(&mock.http, 1).await.unwrap();
                    let channel = thread.get();

                    let post = mock
                        .requests_for(channel)
                        .into_iter()
                        .find(|request| request.starts_with("POST "))
                        .unwrap();
                    let payload: serde_json::Value =
                        serde_json::from_str(post.splitn(3, ' ').nth(2).unwrap()).unwrap();
                    assert_eq!(payload["flags"], 0, "{post}");
                });
        });
    }

    #[tokio::test]
    async fn subagent_tool_results_edit_only_their_original_messages() {
        const CHANNEL: u64 = 828_805;
        let next_id = std::sync::atomic::AtomicU64::new(101);
        let mock = await_within(
            MockDiscord::start_with(Arc::new(move |method, path| match method.as_str() {
                "POST" => Some((
                    200,
                    message_json(
                        next_id.fetch_add(1, Ordering::Relaxed),
                        CHANNEL,
                        44,
                        "",
                        "2026-12-05T14:00:00Z",
                    ),
                )),
                "PATCH" if path.ends_with("/103") => {
                    Some((403, json!({"code":50013,"message":"Missing Permissions"})))
                }
                _ => None,
            })),
            WAIT_CAP,
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let children = dir.path().join("parent/subagents");
        std::fs::create_dir_all(&children).unwrap();
        let mut file = std::fs::File::create(children.join("agent-child.jsonl")).unwrap();
        let mut relay = Relay {
            channel: Some(ChannelId::new(CHANNEL)),
            parent: dir.path().join("parent.jsonl"),
            agent: "child".into(),
            ..Relay::default()
        };
        let mut write = |role, content: Value| {
            writeln!(
                file,
                "{}",
                json!({"type":role,"message":{"content":content}})
            )
            .unwrap();
        };
        write(
            "assistant",
            json!([
                {"type":"tool_use","id":"a","name":"Read","input":{"file_path":"source.rs"}},
                {"type":"tool_use","id":"b","name":"Bash","input":{"command":"ls","description":"list · files"}},
                {"type":"tool_use","id":"c","name":"Glob","input":{}}
            ]),
        );
        await_within(relay.relay(&mock.http, usize::MAX), WAIT_CAP).await;
        write(
            "user",
            json!([
                {"type":"text","text":"not assistant output"},
                {"type":"tool_result","tool_use_id":"lost","content":"private result"},
                {"type":"tool_result","tool_use_id":"c"},
                {"type":"tool_result","tool_use_id":"b","is_error":true,"content":"private error"},
                {"type":"tool_result","tool_use_id":"a"},
                {"type":"tool_result","tool_use_id":"a","is_error":true}
            ]),
        );
        write("assistant", json!("after failed edit"));
        await_within(relay.relay(&mock.http, usize::MAX), WAIT_CAP).await;

        let calls = mock.requests_for(CHANNEL);
        assert_eq!(calls.len(), 7, "{calls:?}");
        let content = |call: &str| {
            let body: Value = serde_json::from_str(call.splitn(3, ' ').nth(2).unwrap()).unwrap();
            body["content"].as_str().unwrap().to_owned()
        };
        for (index, mark) in [(2, '✓'), (1, '✗'), (0, '✓')] {
            let posted = &calls[index];
            assert!(posted.starts_with("POST /api/v10/channels/828805/messages "));
            let edited = &calls[5 - index];
            assert!(edited.starts_with(&format!(
                "PATCH /api/v10/channels/828805/messages/{} ",
                101 + index
            )));
            assert_eq!(
                content(edited),
                format!("{}{mark}", content(posted).strip_suffix('·').unwrap())
            );
        }
        assert!(calls[6].starts_with("POST /api/v10/channels/828805/messages "));
        assert_eq!(content(&calls[6]), "after failed edit");
        assert!(!relay.deferred);
    }

    #[tokio::test]
    async fn quiet_tail_skips_unchanged_and_needs_no_route_for_unrelated_lines() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_owned();
        let since = Utc::now();
        let tail = Arc::new(Mutex::new(Tail::for_bot("quiet-tail".into())));
        let observe = || {
            observe_tail(
                tail.clone(),
                ChannelId::new(828_803),
                &path,
                (since, false),
                async { panic!("ordinary transcript lines must not look up a bot") },
            )
        };
        let unrelated = json!({"type":"assistant","timestamp":since});
        for _ in 0..2 {
            writeln!(file, "{unrelated}").unwrap();
            await_within(observe().unwrap(), WAIT_CAP).await.unwrap();
            assert_eq!(
                tail.lock().await.offset,
                Some(file.as_file().metadata().unwrap().len())
            );
            for _ in 0..5 {
                assert!(observe().is_none(), "unchanged polls need no read task");
            }
        }
        write!(file, "{{").unwrap();
        await_within(observe().unwrap(), WAIT_CAP).await.unwrap();
        let tail = tail.lock().await;
        assert_eq!(
            tail.offset,
            Some(file.as_file().metadata().unwrap().len() - 1)
        );
        assert!(tail.modified.is_none());
    }

    #[tokio::test]
    async fn subagent_card_from_a_thread_stays_there_and_connects_through_its_parent() {
        const PARENT: u64 = 828_801;
        const THREAD: u64 = 828_802;
        const CARD: u64 = 828_811;
        const STARTER: u64 = 828_812;
        let failed_edit = AtomicBool::new(false);
        let failed_thread = AtomicBool::new(false);
        let mock = await_within(
            MockDiscord::start_with(Arc::new(move |method, path| {
                let channel = |id, kind, parent: Option<u64>| {
                    (200, json!({"id":id, "type":kind, "parent_id":parent, "guild_id":"42", "name":"test"}))
                };
                match (method.as_str(), path) {
                    ("GET", "/api/v10/channels/828801") => Some(channel(PARENT, 0, None)),
                    ("GET", "/api/v10/channels/828802") => Some(channel(THREAD, 11, Some(PARENT))),
                    ("GET", "/api/v10/channels/828811" | "/api/v10/channels/828812") =>
                        Some((404, json!({"code":10003,"message":"Unknown Channel"}))),
                    ("POST", "/api/v10/channels/828801/messages") =>
                        Some((200, message_json(STARTER, PARENT, 44, "", "2026-12-05T14:00:00Z"))),
                    ("POST", "/api/v10/channels/828801/messages/828812/threads")
                        if !failed_thread.swap(true, Ordering::Relaxed) =>
                        Some((403, json!({"code":50013,"message":"Missing Permissions"}))),
                    ("POST", "/api/v10/channels/828801/messages/828812/threads") =>
                        Some(channel(STARTER, 11, Some(PARENT))),
                    ("PATCH", "/api/v10/channels/828802/messages/828811")
                        if !failed_edit.swap(true, Ordering::Relaxed) =>
                        Some((403, json!({"code":50013,"message":"Missing Permissions"}))),
                    ("POST", "/api/v10/channels/828802/messages")
                    | ("PATCH", "/api/v10/channels/828802/messages/828811") =>
                        Some((200, message_json(CARD, THREAD, 44, "", "2026-12-05T14:00:00Z"))),
                    _ => None,
                }
            })),
            WAIT_CAP,
        ).await;
        let dir = tempfile::tempdir().unwrap();
        let mut file = tempfile::NamedTempFile::with_suffix_in(".jsonl", dir.path()).unwrap();
        let children = file.path().with_extension("").join("subagents");
        std::fs::create_dir_all(&children).unwrap();
        let reply = json!({"type":"assistant","message":{"content":"reply"}});
        std::fs::write(children.join("agent-child.jsonl"), format!("{reply}\n")).unwrap();
        let at = Utc::now();
        writeln!(
            file,
            "{}",
            json!({"timestamp":at,"type":"user",
            "message":{"content":[{"type":"tool_result","tool_use_id":"tool"}]},
            "toolUseResult":{"status":"async_launched","agentId":"child"}})
        )
        .unwrap();
        writeln!(file, "{}", json!({"timestamp":at,"type":"user","uuid":"notice",
            "origin":{"kind":"task-notification"},
            "message":{"content":"<task-notification><task-id>child</task-id><tool-use-id>tool</tool-use-id><status>completed</status><summary>Agent finished</summary></task-notification>"}})).unwrap();
        let mut tail = Tail::default();
        let channel = ChannelId::new(THREAD);
        let first = await_within(tail.tick(&mock.http, channel, file.path(), at), WAIT_CAP).await;
        assert!(first.is_err());
        assert!(tail.has_running());

        await_within(tail.tick(&mock.http, channel, file.path(), at), WAIT_CAP)
            .await
            .unwrap();
        assert!(!tail.has_running());
        let writes = |channel| {
            let mut calls = mock.successful_requests_for(channel);
            calls.retain(|call| !call.starts_with("GET "));
            calls
        };
        let shown = writes(THREAD);
        let [post, edit] = shown.as_slice() else {
            panic!("expected one card and one completion in the thread: {shown:?}");
        };
        assert!(
            post.starts_with("POST /api/v10/channels/828802/messages ") && post.contains("진행 중")
        );
        assert!(
            edit.starts_with("PATCH /api/v10/channels/828802/messages/828811 ")
                && edit.contains("완료")
        );
        assert!(writes(PARENT).is_empty());

        let card = MessageId::new(CARD);
        let click = || connect_card(&mock.http, channel, card, serenity::UserId::new(7));
        assert!(await_within(click(), WAIT_CAP).await.is_err());
        for _ in 0..2 {
            let thread = await_within(click(), WAIT_CAP).await.unwrap();
            assert_eq!(thread.get(), STARTER);
        }
        assert!(is_output_thread(ChannelId::new(STARTER)));
        assert!(writes(THREAD).last().unwrap().contains("연결됨"));
        CARDS.remove(&card);
        CARDS.remove(&MessageId::new(STARTER));
        assert!(await_within(click(), WAIT_CAP).await.is_err());
        let opened = writes(PARENT);
        let [starter, thread] = opened.as_slice() else {
            panic!("expected one starter and one thread in the parent: {opened:?}");
        };
        assert!(starter.starts_with("POST /api/v10/channels/828801/messages "));
        assert!(starter.contains(&format!("{CONNECT}:{THREAD}")));
        assert!(starter.contains(&format!("**{LABEL}**")) && !starter.contains("진행 중"));
        assert!(thread.starts_with("POST /api/v10/channels/828801/messages/828812/threads "));
    }

    #[tokio::test]
    async fn resumed_card_recovers_description_when_the_first_start_was_missed() {
        let start = MockDiscord::start_with(Arc::new(|method, _| {
            let body = if method.as_str() == "GET" {
                json!({"id":828_804, "type":0, "guild_id":"42", "name":"test"})
            } else {
                message_json(828_821, 828_804, 44, "", "2026-12-05T14:00:00Z")
            };
            Some((200, body))
        }));
        let mock = await_within(start, WAIT_CAP).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("parent.jsonl");
        let children = dir.path().join("parent/subagents");
        std::fs::create_dir_all(children.join("agent-..")).unwrap();
        for (agent, meta) in [
            ("child", r#"{"description":"Skill audit"}"#),
            ("../escape", r#"{"description":"escaped"}"#),
            ("broken", "{"),
        ] {
            std::fs::write(children.join(format!("agent-{agent}.meta.json")), meta).unwrap();
        }
        let at = Utc::now();
        let mut rows = String::new();
        for agent in ["child", "../escape", "broken", "missing"] {
            let resume = json!({"timestamp":at,"type":"user",
                "message":{"content":[{"type":"tool_result","tool_use_id":agent}]},
                "toolUseResult":{"success":true,"resumedAgentId":agent}});
            let done = json!({"timestamp":at,"type":"user","uuid":agent,"origin":{"kind":"task-notification"},
                "message":{"content":format!("<task-notification><task-id>{agent}</task-id><tool-use-id>{agent}</tool-use-id><status>completed</status><summary>Agent finished</summary></task-notification>")}});
            rows.push_str(&format!("{resume}\n{done}\n"));
        }
        std::fs::write(&path, rows).unwrap();
        let mut tail = Tail::default();
        let tick = tail.tick(&mock.http, ChannelId::new(828_804), &path, at);
        await_within(tick, WAIT_CAP).await.unwrap();
        CARDS.remove(&MessageId::new(828_821));

        let mut writes = mock.successful_requests_for(828_804);
        writes.retain(|call| !call.starts_with("GET "));
        assert_eq!(writes.len(), 8, "{writes:?}");
        for status in ["진행 중", "완료"] {
            let shown: Vec<_> = writes
                .iter()
                .filter_map(|call| {
                    let body: Value =
                        serde_json::from_str(&call[call.find('{').unwrap()..]).unwrap();
                    let text = body["components"][0]["components"][0]["content"].as_str()?;
                    let (header, _) = text.split_once(&format!("\n-# 상태 · {status} · "))?;
                    header
                        .strip_prefix("### 하위 작업")
                        .map(|name| name.trim().to_owned())
                })
                .collect();
            assert_eq!(shown, ["Skill audit", "", "", ""], "{status}");
        }
    }
}

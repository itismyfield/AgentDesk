use std::collections::{BTreeSet, HashMap};
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use crate::domain::ids::ChannelId;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::FutureExt;
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::Instant;

use super::activity::{Activity, Observed, Reading, Supervised, observed, reading_now_supervised};
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::tui_o::{cutover::with_boot_channels, turn_mode::transcript_turns};

pub const TICK: Duration = Duration::from_secs(3);
pub const TYPING_EVERY: Duration = Duration::from_secs(6);
const READ_GRACE: Duration = Duration::from_secs(1);
pub(super) const TYPING_RETRY: Duration = Duration::from_secs(30);
pub const NOTICE_EVERY: Duration = Duration::from_secs(30 * 60);
const HELD_CHECK_AFTER: Duration = Duration::from_secs(30);
const HELD_NOTICE_AFTER: Duration = Duration::from_secs(120);

pub static REGISTERED: LazyLock<Mutex<HashMap<String, BTreeSet<u64>>>> =
    LazyLock::new(Default::default);
pub(in crate::services::chat) static PRESENCE: LazyLock<Mutex<HashMap<u64, Arc<Mutex<Presence>>>>> =
    LazyLock::new(Default::default);
static STARTED: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);

pub struct Started(String);

impl Started {
    pub fn new(provider: &ProviderKind) -> Self {
        let provider = provider.as_str().to_string();
        *lock(&STARTED).entry(provider.clone()).or_default() += 1;
        Self(provider)
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        let mut started = lock(&STARTED);
        if let Some(count) = started.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                started.remove(&self.0);
            }
        }
    }
}

static PROCESS_STARTED: LazyLock<DateTime<Utc>> = LazyLock::new(Utc::now);

#[path = "unknown_notice_store.rs"]
pub(in crate::services::chat) mod notice_store;
#[path = "unknown_notice.rs"]
mod notices;

pub struct UnknownSnapshot {
    pub channel_id: u64,
    pub provider: String,
    pub agent_id: Option<String>,
    pub reason: String,
    pub hold_leaf: Option<String>,
    pub unknown_since: DateTime<Utc>,
    pub elapsed_secs: u64,
    pub observed_reason: String,
    pub observation_progress: String,
    pub notice_state: String,
    pub notice_store_error: Option<String>,
}

pub fn unknown_snapshots() -> Vec<UnknownSnapshot> {
    notices::snapshots()
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn register(provider: &ProviderKind, channels: &[u64]) {
    let _ = crate::services::cluster::node_registry::CHANNEL_PRESENCE.set(snapshot);
    if channels.is_empty() {
        return;
    }
    let mut registered = lock(&REGISTERED);
    let set = registered.entry(provider.as_str().to_string()).or_default();
    set.extend(channels.iter().copied().filter(|&channel| channel != 0));
}

pub fn registered(provider: &ProviderKind) -> Vec<u64> {
    let registered = lock(&REGISTERED);
    let set = registered.get(provider.as_str());
    set.map(|set| set.iter().copied().filter(|&c| supervised(c)).collect())
        .unwrap_or_default()
}

fn retired_thread(channel: u64) -> bool {
    with_boot_channels(|boot| boot.is_some_and(|boot| boot.child_retired(channel)))
}

fn supervised(channel: u64) -> bool {
    let stopped = crate::config::retired_providers::channel_binding_stopped;
    !retired_thread(channel)
        && transcript_turns(channel)
        && !crate::config_live_reload::current().is_some_and(|config| stopped(&config, channel))
}

fn watches(provider: &ProviderKind, channel: u64) -> bool {
    lock(&REGISTERED)
        .get(provider.as_str())
        .is_some_and(|set| set.contains(&channel))
        && supervised(channel)
}

pub fn observes(provider: &ProviderKind, channel: u64) -> bool {
    lock(&STARTED).contains_key(provider.as_str()) && watches(provider, channel)
}

pub fn spawn(shared: Arc<SharedData>, provider: ProviderKind) {
    super::activity::initialize_tail();
    LazyLock::force(&PROCESS_STARTED);
    let started = Started::new(&provider);
    let effects = Arc::new(LiveEffects { shared, provider });
    tokio::spawn(async move {
        let _started = started;
        Supervisor::new(effects).run().await;
    });
}

#[cfg(unix)]
pub fn binding_read_root() -> Option<std::path::PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(root) = crate::services::tui_prompt_dedupe::binding_events::test_root() {
        return Some(root);
    }
    None
}

#[cfg(unix)]
pub async fn observe_source_busy(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: u64,
    tmux: &str,
    binding: &crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
    _root: Option<std::path::PathBuf>,
) -> Option<bool> {
    if !observes(provider, channel) {
        return None;
    }
    let presence = lock(&PRESENCE).get(&channel)?.clone();
    let busy = super::activity::source_busy(
        provider,
        channel,
        tmux,
        binding,
        #[cfg(any(test, feature = "test-support"))]
        _root,
    )?;
    if busy {
        let effects = Arc::new(LiveEffects {
            shared: shared.clone(),
            provider: provider.clone(),
        });
        Supervisor::new(effects)
            .tick_channel(channel, &presence, Instant::now())
            .await;
    }
    Some(busy)
}

pub fn expect_compact_end(channel: u64, sent_at: DateTime<Utc>) {
    let presence = lock(&PRESENCE).entry(channel).or_default().clone();
    lock(&presence).compact.push(sent_at);
}

#[cfg(unix)]
pub fn compact_pending(channel: u64, nonce: &str) -> bool {
    let since =
        crate::services::tui_prompt_dedupe::binding_context::execution_context("codex", nonce)
            .ok()
            .map(|context| context.created_at);
    let presence = lock(&PRESENCE).get(&channel).cloned();
    presence.is_some_and(|p| {
        lock(&p)
            .compact
            .iter()
            .any(|sent| since.is_none_or(|since| *sent >= since))
    })
}

pub fn snapshot() -> serde_json::Value {
    let mut channels = adk_runtime::services::agy_acp::relay::launch::recorded_channels();
    channels.extend(lock(&PRESENCE).keys().copied());
    let signal =
        |p: &Presence| serde_json::json!([p.state(), p.activity_since.map(|at| at.timestamp())]);
    let read = |id: u64| Some((id.to_string(), query(id, signal)?));
    channels.into_iter().filter_map(read).collect()
}

pub fn turn_busy(channel: Option<&str>) -> Option<bool> {
    let channel = channel?.trim().parse().ok()?;
    match query(channel, |p| p.observed.activity)? {
        Activity::Busy => Some(true),
        Activity::Idle => Some(false),
        Activity::Unknown => None,
    }
}

fn query<T>(channel: u64, read: impl FnOnce(&Presence) -> T) -> Option<T> {
    if transcript_turns(channel) {
        if retired_thread(channel) {
            return None;
        }
        let presence = lock(&PRESENCE).get(&channel)?.clone();
        let presence = lock(&presence);
        return presence.notice.is_some().then(|| read(&presence));
    }
    use adk_runtime::services::agy_acp::relay::{
        launch::recorded_state,
        output::{RecordedTerminal::Stop, StopReason},
    };
    let turn = recorded_state(channel)?;
    let observed = match turn.terminal {
        None if turn.permission_pending => observed(Activity::Busy, "permission_pending"),
        None => observed(Activity::Busy, "working"),
        Some(Stop(StopReason::Cancelled)) => observed(Activity::Idle, "idle"),
        Some(Stop(StopReason::Other(_))) => return None,
        Some(Stop(StopReason::Refusal)) => observed(Activity::Idle, "error"),
        Some(Stop(_)) if !turn.failed => observed(Activity::Idle, "done"),
        Some(_) => observed(Activity::Idle, "error"),
    };
    Some(read(&Presence {
        observed,
        observed_at: turn.since,
        activity_since: turn.state_since,
        ..Presence::default()
    }))
}

pub fn status(channel: u64) -> Option<serde_json::Value> {
    query(channel, Presence::json)
}

#[derive(Debug, Default)]
pub struct Presence {
    observed: Observed,
    observed_at: Option<DateTime<Utc>>,
    session: Option<String>,
    source: Option<String>,
    last_state: Option<&'static str>,
    activity_since: Option<DateTime<Utc>>,
    generation: u64,
    typing: Option<(uuid::Uuid, u64)>,
    ticket: u64,
    pub next_typing_at: Option<Instant>,
    sending: Option<AbortHandle>,
    sent_ok_total: u64,
    late_ok_total: u64,
    last_ok_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
    pub last_notice_at: Option<Instant>,
    notice: Option<Arc<notices::Owner>>,
    kickoffs_total: u64,
    woken_head: Option<(u64, Instant)>,
    busy_woken: Option<u64>,
    queue_held: Option<(&'static str, DateTime<Utc>, Instant)>,
    held_noticed: bool,
    mismatch: Option<(String, String)>,
    compact: Vec<DateTime<Utc>>,
    compact_through: u64,
}

impl Presence {
    fn select_typing(&mut self, next: Option<(uuid::Uuid, u64)>) -> Option<Action> {
        if self.typing == next {
            return None;
        }
        self.typing = next;
        self.ticket += 1;
        if let Some(sending) = self.sending.take() {
            sending.abort();
        }
        self.next_typing_at = None;
        next.map(|_| Action::Typing(self.ticket))
    }

    fn state(&self) -> &'static str {
        match self.observed.reason {
            "osc_blocked" | "osc_permission" | "osc_question" | "osc_auth"
            | "permission_pending" => "blocked",
            "osc_done" | "done" | "closed" => "done",
            _ if self.observed.activity == Activity::Busy => "working",
            _ if self.observed.activity == Activity::Idle => "idle",
            _ => "unknown",
        }
    }

    pub fn json(&self) -> serde_json::Value {
        let held = self.queue_held.as_ref();
        serde_json::json!({
            "activity": name(self.observed.activity),
            "reason": self.observed.reason,
            "observed_at": self.observed_at,
            "session": self.session,
            "source_id": self.source,
            "activity_since": self.activity_since,
            "generation": self.generation,
            "typing": {
                "sent_ok_total": self.sent_ok_total,
                "late_ok_total": self.late_ok_total,
                "last_ok_at": self.last_ok_at,
                "last_error": self.last_error,
            },
            "unknown_notice": {"posted_at": self.notice.as_ref().and_then(|notice| notice.posted_at())},
            "kickoffs_total": self.kickoffs_total,
            "queue_held": {
                "reason": held.map(|held| held.0),
                "since": held.map(|held| held.1),
            },
            "process_started_at": *PROCESS_STARTED,
        })
    }

    fn may_notice(&self, now: Instant) -> bool {
        self.last_notice_at
            .is_none_or(|at| now.duration_since(at) >= NOTICE_EVERY)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Typing(u64),
    Kickoff,
    WakeOwner,
    CheckHeld(u64),
    Notice(String),
    UnknownDrive,
}

#[async_trait]
pub trait Effects: Send + Sync + 'static {
    fn channels(&self) -> Vec<u64>;
    #[cfg(unix)]
    fn presence_pool(&self) -> Option<&sqlx::PgPool> {
        None
    }
    fn supervises(&self, channel: u64) -> bool {
        self.channels().contains(&channel)
    }
    fn effect_read_pending(&self, _channel: u64) -> bool {
        false
    }
    fn notice_scope(&self, channel: u64) -> notice_store::Scope;
    fn agent_id(&self, _channel: u64) -> Option<String> {
        None
    }
    async fn read(&self, channel: u64, quiet: Supervised<'_>) -> Reading;
    async fn mailbox(&self, channel: u64) -> (bool, Option<u64>, bool);
    async fn typing(&self, channel: u64, turn: (uuid::Uuid, u64)) -> Result<(), String>;
    fn idle(&self, channel: u64, aborted: bool);
    fn kickoff(&self, channel: u64);
    fn wake_owner(&self, channel: u64);
    async fn legacy_gate_blocked(&self, channel: u64) -> bool;
    async fn notice(&self, channel: u64, text: String) -> Result<(), String>;
    async fn inject_target(&self, session: &str) -> Option<(String, String)>;
}

pub struct Supervisor<E: Effects> {
    effects: Arc<E>,
    channels: HashMap<u64, Arc<Mutex<Presence>>>,
    #[cfg(unix)]
    quiet_unbound: super::activity::unbound::live::Quiet,
}

#[cfg(unix)]
impl<E: Effects> Drop for Supervisor<E> {
    fn drop(&mut self) {
        for &channel in self.channels.keys() {
            let scope = self.effects.notice_scope(channel);
            super::activity::choice_window::forget(channel, &scope.token_hash, &scope.provider);
        }
    }
}

impl<E: Effects> Supervisor<E> {
    pub fn new(effects: Arc<E>) -> Self {
        Self {
            #[cfg(unix)]
            quiet_unbound: super::activity::unbound::live::Quiet::new(effects.presence_pool()),
            effects,
            channels: HashMap::new(),
        }
    }

    async fn run(mut self) {
        let mut workers = JoinSet::new();
        loop {
            self.reap_workers(&mut workers);
            for channel in self.effects.channels() {
                if self.channels.contains_key(&channel) {
                    continue;
                }
                let presence = self.presence(channel);
                let mut worker = Self::new(self.effects.clone());
                worker.channels.insert(channel, presence);
                workers.spawn(async move {
                    (
                        channel,
                        AssertUnwindSafe(worker.run_channel()).catch_unwind().await,
                    )
                });
            }
            tokio::time::sleep(TICK).await;
        }
    }

    fn reap_workers(&mut self, workers: &mut JoinSet<(u64, std::thread::Result<()>)>) {
        while let Some(result) = workers.try_join_next() {
            match result {
                Ok((channel, outcome)) => {
                    self.channels.remove(&channel);
                    if outcome.is_err() {
                        tracing::error!(channel, "[turn_presence] channel supervisor panicked");
                    }
                }
                Err(error) => {
                    tracing::error!(%error, "[turn_presence] channel supervisor failed");
                }
            }
        }
    }

    async fn run_channel(self) {
        while self.still_supervised() {
            let now = Instant::now();
            self.heartbeat(now);
            #[cfg(unix)]
            let wake = self.quiet_unbound.begin_tick();
            let mut tick = std::pin::pin!(self.tick(now));
            while tokio::time::timeout(READ_GRACE, &mut tick).await.is_err() {
                if !self.still_supervised() {
                    return;
                }
                self.heartbeat(Instant::now());
                self.send_due(Instant::now());
            }
            self.send_due(Instant::now());
            let next = now + TICK;
            let next = self.earliest_deadline().map_or(next, |due| due.min(next));
            #[cfg(unix)]
            self.quiet_unbound.wait(now, next, wake).await;
            #[cfg(not(unix))]
            tokio::time::sleep_until(next).await;
        }
    }

    fn still_supervised(&self) -> bool {
        self.channels
            .keys()
            .all(|&channel| self.effects.supervises(channel))
    }

    fn heartbeat(&self, now: Instant) {
        for presence in self.channels.values() {
            if let Some(notice) = &lock(presence).notice {
                notice.heartbeat(now);
            }
        }
    }

    pub fn presence(&mut self, channel: u64) -> Arc<Mutex<Presence>> {
        let presence = self.channels.entry(channel).or_insert_with(|| {
            let presence = lock(&PRESENCE).entry(channel).or_default().clone();
            lock(&presence)
                .notice
                .get_or_insert_with(|| notices::Owner::get(self.effects.notice_scope(channel)));
            presence
        });
        presence.clone()
    }

    pub(super) fn sync_recorded(
        &mut self,
        now: Instant,
        active: impl Fn(u64) -> Option<(uuid::Uuid, u64)>,
    ) {
        for channel in adk_runtime::services::agy_acp::relay::launch::recorded_channels() {
            let Some(active) = active(channel) else {
                if let Some(old) = self.channels.remove(&channel) {
                    lock(&old).select_typing(None);
                }
                continue;
            };
            let mut presence = lock(self.channels.entry(channel).or_default());
            if presence.select_typing(Some(active)).is_some() {
                presence.next_typing_at = Some(now);
            }
        }
        self.send_due(now);
    }

    pub(super) fn earliest_deadline(&self) -> Option<Instant> {
        let due = |presence: &Arc<Mutex<Presence>>| {
            let presence = lock(presence);
            presence
                .next_typing_at
                .filter(|_| presence.sending.is_none())
        };
        self.channels.values().filter_map(due).min()
    }

    pub(in crate::services::chat) async fn tick(&self, now: Instant) {
        for (&channel, presence) in &self.channels {
            self.tick_channel(channel, presence, now).await;
        }
    }

    async fn tick_channel(&self, channel: u64, presence: &Arc<Mutex<Presence>>, now: Instant) {
        if !self.effects.supervises(channel) {
            return;
        }
        if self.effects.effect_read_pending(channel) {
            tracing::debug!(
                channel,
                "[turn_presence] observation deferred to an effect read"
            );
            return;
        }
        #[cfg(unix)]
        if self
            .quiet_unbound
            .unchanged(channel, now, self.effects.mailbox(channel))
            .await
        {
            return;
        }
        #[cfg(unix)]
        let wake_gen = self.quiet_unbound.generation();
        #[cfg(unix)]
        let quiet = Some((&self.quiet_unbound, now));
        #[cfg(not(unix))]
        let quiet = None;
        let reading = self.effects.read(channel, quiet).await;
        let waiting = self.effects.mailbox(channel).await;
        let ends = reading.watch.as_ref().map(|w| lock(w).compact_ends());
        let published = reading
            .publish_if_current(|| {
                let mut presence = lock(presence);
                let mut actions = Vec::new();
                if presence.source.as_deref() != reading.source() {
                    presence.compact_through = 0;
                }
                for (offset, at, end) in ends.into_iter().flatten() {
                    if offset > presence.compact_through
                        && let Some(index) = presence.compact.iter().position(|sent| *sent <= at)
                    {
                        presence.compact_through = offset;
                        presence.compact.remove(index);
                        actions.push(Action::Notice(end.into()));
                    }
                }
                actions.extend(apply(
                    &mut presence,
                    channel,
                    now,
                    &reading,
                    waiting,
                    self.effects.agent_id(channel),
                ));
                if reading.observed.activity == Activity::Idle {
                    self.effects.idle(
                        channel,
                        reading
                            .closed_boundary()
                            .is_ok_and(|boundary| boundary.aborted),
                    );
                }
                actions
            })
            .await;
        let Some(actions) = published else {
            tracing::debug!(channel, "[turn_presence] superseded reading not published");
            return;
        };
        self.watch_target(channel, presence, &reading).await;
        for action in actions {
            self.act(channel, presence, action).await;
        }
        #[cfg(unix)]
        if matches!(waiting, (false, None, _))
            && (reading.observed.activity == Activity::Idle
                || matches!(
                    reading.observed.reason,
                    "watcher_unbound" | "session_identity_unresolved"
                ))
            && let Some(stamp) = reading.unbound
        {
            self.quiet_unbound.record(channel, now, wake_gen, stamp);
        }
    }

    fn send_due(&self, now: Instant) {
        for (&channel, presence) in &self.channels {
            let generation = {
                let presence = lock(presence);
                (presence.typing.is_some()
                    && presence.sending.is_none()
                    && presence.next_typing_at.is_some_and(|at| at <= now))
                .then_some(presence.ticket)
            };
            if let Some(generation) = generation {
                self.start_typing(channel, presence, generation, now);
            }
        }
    }

    fn start_typing(
        &self,
        channel: u64,
        presence: &Arc<Mutex<Presence>>,
        generation: u64,
        at: Instant,
    ) {
        let (effects, state) = (self.effects.clone(), presence.clone());
        let mut guard = lock(presence);
        let Some(turn) = guard.typing else {
            return;
        };
        if guard.ticket != generation || guard.sending.is_some() {
            return;
        }
        guard.next_typing_at = None;
        let task = tokio::spawn(async move {
            let sent = effects.typing(channel, turn).await;
            let mut presence = lock(&state);
            typed(&mut presence, channel, generation, at, sent);
        });
        guard.sending = Some(task.abort_handle());
    }

    async fn act(&self, channel: u64, presence: &Arc<Mutex<Presence>>, action: Action) {
        match action {
            Action::Typing(generation) => {
                self.start_typing(channel, presence, generation, Instant::now());
            }
            Action::Kickoff => {
                tracing::info!(channel, "[turn_presence] kickoff channel={channel}");
                self.effects.kickoff(channel);
            }
            Action::WakeOwner => self.effects.wake_owner(channel),
            Action::CheckHeld(head) => {
                let reason = if self.effects.legacy_gate_blocked(channel).await {
                    "legacy_tui_gate"
                } else {
                    "unknown"
                };
                let mut presence = lock(presence);
                let still = presence.observed.activity == Activity::Idle
                    && presence.woken_head.is_some_and(|(h, _)| h == head);
                if still && presence.queue_held.is_none() {
                    tracing::warn!(
                        channel,
                        "[turn_presence] queue_held channel={channel} reason={reason}"
                    );
                    presence.queue_held = Some((reason, Utc::now(), Instant::now()));
                }
            }
            Action::UnknownDrive => {
                let Some(owner) = lock(presence).notice.clone() else {
                    return;
                };
                let effects = self.effects.clone();
                let presence = presence.clone();
                tokio::spawn(async move {
                    owner
                        .drive(move |reason| async move {
                            lock(&presence).last_notice_at = Some(Instant::now());
                            effects.notice(channel, unknown_notice(&reason)).await
                        })
                        .await;
                });
            }
            Action::Notice(text) => {
                tracing::info!(channel, "[turn_presence] notice channel={channel}");
                if let Err(error) = self.effects.notice(channel, text).await {
                    tracing::warn!(channel, %error, "[turn_presence] notice failed");
                }
            }
        }
    }

    async fn watch_target(&self, channel: u64, presence: &Arc<Mutex<Presence>>, reading: &Reading) {
        let (Some(session), Some(source)) = (reading.session(), reading.source()) else {
            return;
        };
        let Some(inject) = self.effects.inject_target(session).await else {
            return;
        };
        let ours = (session.to_string(), source.to_string());
        let mut presence = lock(presence);
        let differs = inject != ours;
        if differs && presence.mismatch.as_ref() != Some(&inject) {
            tracing::warn!(
                channel,
                "[turn_presence] target_mismatch channel={channel} pr1={}:{} c1={}:{}",
                inject.0,
                inject.1,
                ours.0,
                ours.1
            );
        }
        presence.mismatch = differs.then_some(inject);
    }
}

fn name(activity: Activity) -> String {
    format!("{activity:?}").to_lowercase()
}

pub fn apply(
    presence: &mut Presence,
    channel: u64,
    now: Instant,
    reading: &Reading,
    mailbox: (bool, Option<u64>, bool),
    agent: Option<String>,
) -> Vec<Action> {
    let (token, head, owned) = mailbox;
    let (observed, mut actions) = (reading.observed, Vec::new());
    let first = presence.observed_at.is_none();
    let moved = presence.observed.activity != observed.activity;
    presence.observed_at = Some(Utc::now());
    presence.session = reading.session().map(str::to_string);
    presence.source = reading.source().map(str::to_string);
    if moved || first {
        tracing::info!(
            channel,
            "[turn_presence] activity channel={channel} from={} to={} reason={} session={}",
            name(presence.observed.activity),
            name(observed.activity),
            observed.reason,
            presence.session.as_deref().unwrap_or("-")
        );
        presence.generation += 1;
        (presence.woken_head, presence.queue_held) = (None, None);
        presence.busy_woken = None;
        presence.held_noticed = false;
    }
    actions.extend(presence.select_typing(reading.typing(presence.typing)));
    presence.observed = observed;
    let state = presence.state();
    if observed.reason == "closed" {
        presence.activity_since = reading.closed_boundary().ok().and_then(|end| end.ended_at);
        presence.last_state = Some(state);
    } else if state != "unknown" && presence.last_state != Some(state) {
        presence.activity_since = presence.last_state.replace(state).map(|_| Utc::now());
    }
    if let Some(notice) = &presence.notice {
        let unknown =
            (observed.activity == Activity::Unknown).then(|| reading.notice_observation());
        if notice.observe(unknown, token || head.is_some(), agent, now) {
            actions.push(Action::UnknownDrive);
        }
    }
    if observed.activity == Activity::Idle {
        let at = (now, moved || first);
        wake(presence, at, (token, head, owned), &mut actions);
    }
    if observed.activity == Activity::Busy
        && let Some(head) = head.filter(|_| owned)
        && presence.busy_woken.replace(head) != Some(head)
    {
        actions.push(Action::WakeOwner);
    }
    actions
}

fn wake(
    presence: &mut Presence,
    (now, turned_idle): (Instant, bool),
    (token, head, owned): (bool, Option<u64>, bool),
    actions: &mut Vec<Action>,
) {
    let Some(head) = head.filter(|_| !token) else {
        (presence.woken_head, presence.queue_held) = (None, None);
        presence.held_noticed = false;
        return;
    };
    if presence.woken_head.is_some_and(|(h, _)| h != head) {
        (presence.woken_head, presence.queue_held) = (None, None);
        presence.held_noticed = false;
    }
    if let Some((_, at)) = presence.woken_head
        && !owned
        && now.duration_since(at) > HELD_CHECK_AFTER
        && presence.queue_held.is_none()
    {
        actions.push(Action::CheckHeld(head));
    }
    if turned_idle || (!owned && presence.woken_head.is_none()) {
        presence.kickoffs_total += 1;
        presence.woken_head = Some((head, now));
        actions.push(match owned {
            true => Action::WakeOwner,
            false => Action::Kickoff,
        });
    }
    if let Some((reason, _, since)) = presence.queue_held
        && now.duration_since(since) >= HELD_NOTICE_AFTER
        && !presence.held_noticed
        && presence.may_notice(now)
    {
        presence.held_noticed = true;
        presence.last_notice_at = Some(now);
        actions.push(Action::Notice(held_notice(reason)));
    }
}

pub fn typed(
    presence: &mut Presence,
    channel: u64,
    generation: u64,
    at: Instant,
    sent: Result<(), String>,
) {
    let current = presence.ticket == generation && presence.typing.is_some();
    if !current {
        presence.late_ok_total += u64::from(sent.is_ok());
        return;
    }
    presence.sending = None;
    match sent {
        Ok(()) => {
            tracing::info!(
                channel,
                "[turn_presence] typing_sent channel={channel} status=2xx gen={generation}"
            );
            presence.sent_ok_total += 1;
            presence.last_ok_at = Some(Utc::now());
            presence.next_typing_at = Some(at + TYPING_EVERY);
        }
        Err(error) => {
            tracing::warn!(
                channel,
                "[turn_presence] typing_sent channel={channel} status={error} gen={generation}"
            );
            presence.last_error = Some(error);
            presence.next_typing_at = Some(Instant::now() + TYPING_RETRY);
        }
    }
}

fn clock() -> String {
    chrono::Local::now().format("%H:%M").to_string()
}

fn unknown_notice(reason: &str) -> String {
    let text = match reason {
        "open_without_progress" => "답변이 끝났는지 확인하지 못했어요. 답이 오지 않고 세션이 멈춘 것을 확인했다면 메시지를 다시 보내 주세요.".to_owned(),
        _ => format!("터미널 턴 상태를 확인하지 못했습니다 (사유: {reason}). 새 외부 입력은 실행 상태를 다시 확인하며, 전달할 수 없으면 사유를 알리고 폐기합니다."),
    };
    crate::services::chat::session_notice::subtext("⚠️", &format!("{} {text}", clock()))
}

fn held_notice(reason: &str) -> String {
    let text = match reason {
        "legacy_tui_gate" => format!("{} 대기열이 Legacy TUI 판정에 막혀 있습니다.", clock()),
        _ => format!("{} 대기열이 진행되지 않아 확인이 필요합니다.", clock()),
    };
    crate::services::chat::session_notice::subtext("⚠️", &text)
}

async fn waiting_input(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> (bool, Option<u64>, bool) {
    if let Some(mailbox) = shared.mailbox_peek(channel) {
        let owner = mailbox.v2_request(|slot| {
            Ok(slot
                .as_ref()
                .map(|owner| owner.front().map(|front| front.1.message_id)))
        });
        if let Ok(Some(front)) = owner.await {
            let token = super::super::mailbox_snapshot(shared, channel).await;
            return (token.cancel_token.is_some(), front, true);
        }
    }
    let snapshot = super::super::mailbox_snapshot(shared, channel).await;
    let waiting = crate::services::turn_orchestrator::read_channel_queue(
        provider,
        &shared.token_hash,
        channel,
    )
    .ok()
    .flatten()
    .and_then(|snapshot| snapshot.items.first().map(|item| item.message_id));
    (snapshot.cancel_token.is_some(), waiting, false)
}

pub struct LiveEffects {
    pub shared: Arc<SharedData>,
    pub provider: ProviderKind,
}

impl LiveEffects {
    pub(super) fn relay_typing(&self, channel: u64) -> Option<(uuid::Uuid, u64)> {
        use crate::services::tui_o::cutover::intake_route::relay_gate;
        use adk_runtime::services::agy_acp::relay::launch::recorded_typing;
        let gate = with_boot_channels(|boot| relay_gate(boot?, self.provider.as_str(), channel))?;
        recorded_typing(channel, &gate, &self.shared.token_hash)
    }
}

#[async_trait]
impl Effects for LiveEffects {
    fn notice_scope(&self, channel: u64) -> notice_store::Scope {
        notice_store::Scope {
            root: crate::services::chat::runtime_store::runtime_root(),
            provider: self.provider.as_str().into(),
            token_hash: self.shared.token_hash.clone(),
            channel,
        }
    }

    fn agent_id(&self, channel: u64) -> Option<String> {
        let config = crate::config_live_reload::current()?;
        config.agents.iter().find_map(|agent| {
            agent
                .channels
                .iter()
                .any(|(provider, binding)| {
                    binding.channel_id().and_then(|id| id.parse::<u64>().ok()) == Some(channel)
                        && binding.provider().as_deref().unwrap_or(provider)
                            == self.provider.as_str()
                })
                .then(|| agent.id.clone())
        })
    }

    #[cfg(unix)]
    fn presence_pool(&self) -> Option<&sqlx::PgPool> {
        self.shared.pg_pool.as_ref()
    }

    fn channels(&self) -> Vec<u64> {
        registered(&self.provider)
    }

    fn supervises(&self, channel: u64) -> bool {
        watches(&self.provider, channel)
    }

    fn effect_read_pending(&self, channel: u64) -> bool {
        super::activity::effect_reads::pending(channel)
    }

    async fn read(&self, channel: u64, quiet: Supervised<'_>) -> Reading {
        let read =
            reading_now_supervised(&self.shared, &self.provider, ChannelId::new(channel), quiet);
        crate::logging::pg_census::PRESENCE_READER
            .scope("turn_presence.supervisor", read)
            .await
    }

    async fn mailbox(&self, channel: u64) -> (bool, Option<u64>, bool) {
        waiting_input(&self.shared, &self.provider, ChannelId::new(channel)).await
    }

    async fn typing(&self, channel: u64, turn: (uuid::Uuid, u64)) -> Result<(), String> {
        if !self.supervises(channel) && self.relay_typing(channel) != Some(turn) {
            return Err("typing owner changed".into());
        }
        (self.shared.runtime_ports.typing)(&self.shared.http, ChannelId::new(channel)).await
    }

    fn kickoff(&self, channel: u64) {
        crate::services::chat::schedule_deferred_idle_queue_kickoff_immediate(
            self.shared.clone(),
            self.provider.clone(),
            ChannelId::new(channel),
            "turn_presence_idle",
        );
    }

    fn wake_owner(&self, channel: u64) {
        tracing::info!(channel, "[turn_presence] owner wake channel={channel}");
        #[cfg(unix)]
        self.shared.owner_wake(ChannelId::new(channel));
        #[cfg(not(unix))]
        self.kickoff(channel);
    }

    fn idle(&self, channel: u64, aborted: bool) {
        self.shared.turn_view_reconciler.clear_busy_injected(
            self.shared.clone(),
            ChannelId::new(channel),
            (!aborted).then_some(('✅', true, "busy_inject_idle")),
        );
    }

    async fn legacy_gate_blocked(&self, channel: u64) -> bool {
        use crate::services::chat::input::start::tui_followup::hosted_tui_promote_readiness_blocked as blocked;
        blocked(&self.shared, &self.provider, ChannelId::new(channel)).await
    }

    async fn notice(&self, channel: u64, text: String) -> Result<(), String> {
        self.shared.say(ChannelId::new(channel), &text, false).await
    }

    async fn inject_target(&self, session: &str) -> Option<(String, String)> {
        if self.provider != ProviderKind::Claude {
            return None;
        }
        let found = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(session)?;
        Some((session.to_string(), found.relay_output_path().to_string()))
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "supervisor_fixture_test_support.rs"]
pub mod tests;

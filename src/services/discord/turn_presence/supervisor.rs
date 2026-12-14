//! One supervisor per provider runtime over its confirmed turn-mode channels: typing while a direct
//! turn reads busy, notices when unknown affects a token or waiting input, and idle queue wakeups.

use std::collections::{BTreeSet, HashMap};
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::FutureExt;
use poise::serenity_prelude::ChannelId;
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::Instant;

use super::activity::{Activity, Reading, reading_now};
use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;

pub(super) const SAFEGUARD_PAUSED: &str = "safeguard_paused";

pub const TICK: Duration = Duration::from_secs(3);
pub const TYPING_EVERY: Duration = Duration::from_secs(6);
const TYPING_RETRY: Duration = Duration::from_secs(30);
pub const NOTICE_EVERY: Duration = Duration::from_secs(30 * 60);
const WAKE_EVERY: Duration = Duration::from_secs(30);
// A remote database update may not raise a local watcher event.
#[cfg(unix)]
const UNBOUND_REFRESH: Duration = Duration::from_secs(15);
/// Wakes on the same queue head before the supervisor asks why it does not move.
const HELD_AFTER_WAKES: u32 = 2;
const HELD_NOTICE_AFTER: Duration = Duration::from_secs(120);

/// Channels each provider runtime confirmed into turn mode.
pub static REGISTERED: LazyLock<Mutex<HashMap<String, BTreeSet<u64>>>> =
    LazyLock::new(Default::default);
/// What each supervised channel last published, for the turn endpoint.
pub(in crate::services::discord) static PRESENCE: LazyLock<
    Mutex<HashMap<u64, Arc<Mutex<Presence>>>>,
> = LazyLock::new(Default::default);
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
pub(in crate::services::discord) mod notice_store;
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

/// Adds channels a confirmation point returned; only their names are kept.
pub fn register(provider: &ProviderKind, channels: &[u64]) {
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

/// Watched and health-reported only on turn mode and while config leaves its binding running.
fn supervised(channel: u64) -> bool {
    let stopped = crate::config::retired_providers::channel_binding_stopped;
    crate::services::tui_o::turn_mode::transcript_turns(channel)
        && !crate::config_live_reload::current().is_some_and(|config| stopped(&config, channel))
}

/// A pending hourglass is safe only while this provider supervises the confirmed channel.
pub fn observes(provider: &ProviderKind, channel: u64) -> bool {
    lock(&STARTED).contains_key(provider.as_str()) && registered(provider).contains(&channel)
}

/// Spawns the provider's supervisor; call once its bot token is set so no send precedes HTTP.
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

/// The binding root a test installed; a plain build always reads the real one.
#[cfg(unix)]
pub fn binding_read_root() -> Option<std::path::PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    return crate::services::tui_prompt_dedupe::binding_events::test_root();
    #[cfg(not(any(test, feature = "test-support")))]
    None
}

/// An attachment's Busy read joins the existing stamped presence publication and effects.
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
    let effects = Arc::new(LiveEffects {
        shared: shared.clone(),
        provider: provider.clone(),
    });
    let waiting = effects.mailbox(channel).await;
    let mut actions = Vec::new();
    let busy = super::activity::with_busy_source(
        provider,
        channel,
        tmux,
        binding,
        #[cfg(any(test, feature = "test-support"))]
        _root,
        |reading| {
            actions = apply(
                &mut lock(&presence),
                channel,
                Instant::now(),
                reading,
                waiting,
                effects.agent_id(channel),
            );
        },
    )?;
    let supervisor = Supervisor::new(effects);
    for action in actions {
        supervisor.act(channel, &presence, action).await;
    }
    Some(busy)
}

/// The turn endpoint's `turn_presence` block, or `None` outside turn mode.
pub fn status(channel: u64) -> Option<serde_json::Value> {
    if !crate::services::tui_o::turn_mode::transcript_turns(channel) {
        return None;
    }
    let presence = lock(&PRESENCE).get(&channel).cloned()?;
    Some(lock(&presence).json())
}

#[derive(Debug)]
pub struct Presence {
    activity: Activity,
    reason: &'static str,
    observed_at: Option<DateTime<Utc>>,
    session: Option<String>,
    source: Option<String>,
    activity_since: DateTime<Utc>,
    /// Moves on every activity transition; a send from an older generation counts nothing.
    generation: u64,
    pub next_typing_at: Option<Instant>,
    sending: Option<AbortHandle>,
    sent_ok_total: u64,
    late_ok_total: u64,
    last_ok_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
    pub last_notice_at: Option<Instant>,
    notice: Option<Arc<notices::Owner>>,
    kickoffs_total: u64,
    last_kick_at: Option<Instant>,
    /// The queue head the latest wakes were for and how many there were.
    woken_head: Option<(u64, u32)>,
    /// The owned front this busy spell already handed to its owner for a mid-turn inject.
    busy_woken: Option<u64>,
    queue_held: Option<(&'static str, DateTime<Utc>, Instant)>,
    held_noticed: bool,
    mismatch: Option<(String, String)>,
}

impl Presence {
    pub fn new() -> Self {
        Self {
            activity: Activity::Unknown,
            reason: "not_observed",
            observed_at: None,
            session: None,
            source: None,
            activity_since: Utc::now(),
            generation: 0,
            next_typing_at: None,
            sending: None,
            sent_ok_total: 0,
            late_ok_total: 0,
            last_ok_at: None,
            last_error: None,
            last_notice_at: None,
            notice: None,
            kickoffs_total: 0,
            last_kick_at: None,
            woken_head: None,
            busy_woken: None,
            queue_held: None,
            held_noticed: false,
            mismatch: None,
        }
    }

    pub fn json(&self) -> serde_json::Value {
        let held = self.queue_held.as_ref();
        serde_json::json!({
            "activity": name(self.activity),
            "reason": self.reason,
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

/// What a published observation asks the supervisor to do after releasing its locks.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Typing(u64),
    Kickoff,
    /// The idle transition or busy spell of a channel whose input owner holds the queue wakes it.
    WakeOwner,
    CheckHeld(u64),
    Notice(String),
    UnknownDrive,
}

/// Everything the supervisor reads or sends outside its own state; tests script it.
#[async_trait]
pub trait Effects: Send + Sync + 'static {
    fn channels(&self) -> Vec<u64>;
    fn supervises(&self, channel: u64) -> bool {
        self.channels().contains(&channel)
    }
    /// Whether an effect point is reading the channel; a read now would supersede it.
    fn effect_read_pending(&self, _channel: u64) -> bool {
        false
    }
    fn notice_scope(&self, channel: u64) -> notice_store::Scope;
    fn agent_id(&self, _channel: u64) -> Option<String> {
        None
    }
    async fn read(&self, channel: u64) -> Reading;
    /// Whether a mailbox token holds the channel, its oldest waiting input, and whether an input
    /// owner holds that queue.
    async fn mailbox(&self, channel: u64) -> (bool, Option<u64>, bool);
    async fn typing(&self, channel: u64) -> Result<(), String>;
    fn idle(&self, channel: u64, aborted: bool);
    fn kickoff(&self, channel: u64);
    fn wake_owner(&self, channel: u64);
    async fn legacy_gate_blocked(&self, channel: u64) -> bool;
    /// The durable row's hold on the channel's queue, when a prior process's Herdr turn owns it.
    async fn row_hold(&self, _channel: u64) -> Option<&'static str> {
        None
    }
    async fn notice(&self, channel: u64, text: String) -> Result<(), String>;
    #[cfg(unix)]
    async fn safeguard_notice(&self, _: u64, _: super::safeguard::Episode) -> Result<(), String> {
        Ok(())
    }
    /// The tmux session and transcript a busy inject would pick, by the same candidate order.
    async fn inject_target(&self, channel: u64) -> Option<(String, String)>;
}

pub struct Supervisor<E: Effects> {
    effects: Arc<E>,
    channels: HashMap<u64, Arc<Mutex<Presence>>>,
    #[cfg(unix)]
    quiet_unbound: Mutex<HashMap<u64, (Instant, Arc<super::activity::unbound::live::Stamp>)>>,
}

impl<E: Effects> Supervisor<E> {
    pub fn new(effects: Arc<E>) -> Self {
        Self {
            effects,
            channels: HashMap::new(),
            #[cfg(unix)]
            quiet_unbound: Mutex::new(HashMap::new()),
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
                let worker = Self {
                    effects: self.effects.clone(),
                    channels: HashMap::from([(channel, presence)]),
                    #[cfg(unix)]
                    quiet_unbound: Mutex::new(HashMap::new()),
                };
                // Preserve the channel key when the worker unwinds.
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
        // Each channel observes independently; slow reads cannot hold another channel's Idle.
        tokio::select! {
            biased;
            () = self.observe() => {},
            () = self.refresh_typing() => {},
        }
    }

    /// A worker ends once its channel leaves the supervised set, taking typing and heartbeats along.
    fn still_supervised(&self) -> bool {
        self.channels
            .keys()
            .all(|&channel| self.effects.supervises(channel))
    }

    async fn observe(&self) {
        loop {
            if !self.still_supervised() {
                return;
            }
            let now = Instant::now();
            self.tick(now).await;
            tokio::time::sleep_until(now + TICK).await;
        }
    }

    async fn refresh_typing(&self) {
        loop {
            if !self.still_supervised() {
                return;
            }
            for presence in self.channels.values() {
                if let Some(notice) = &lock(presence).notice {
                    notice.heartbeat(Instant::now());
                }
            }
            self.send_due(Instant::now());
            let now = Instant::now();
            let next_poll = now + TICK;
            let deadline = self
                .earliest_deadline()
                .map_or(next_poll, |d| d.min(next_poll));
            tokio::time::sleep_until(deadline).await;
        }
    }

    pub fn presence(&mut self, channel: u64) -> Arc<Mutex<Presence>> {
        let presence = self.channels.entry(channel).or_insert_with(|| {
            let mut state = Presence::new();
            state.notice = Some(notices::Owner::get(self.effects.notice_scope(channel)));
            let presence = Arc::new(Mutex::new(state));
            lock(&PRESENCE).insert(channel, presence.clone());
            presence
        });
        presence.clone()
    }

    fn earliest_deadline(&self) -> Option<Instant> {
        let due = |presence: &Arc<Mutex<Presence>>| {
            let presence = lock(presence);
            presence
                .next_typing_at
                .filter(|_| presence.sending.is_none())
        };
        self.channels.values().filter_map(due).min()
    }

    pub(in crate::services::discord) async fn tick(&self, now: Instant) {
        for (&channel, presence) in &self.channels {
            if !self.effects.supervises(channel) {
                continue;
            }
            if self.effects.effect_read_pending(channel) {
                tracing::debug!(
                    channel,
                    "[turn_presence] observation deferred to an effect read"
                );
                continue;
            }
            #[cfg(unix)]
            {
                let previous = lock(&self.quiet_unbound).get(&channel).cloned();
                if let Some((read_at, stamp)) = previous
                    && matches!(self.effects.mailbox(channel).await, (false, None, _))
                {
                    let local_stamp = stamp.clone();
                    let local_same =
                        tokio::task::spawn_blocking(move || local_stamp.local_poll_unchanged())
                            .await
                            .unwrap_or(false);
                    if local_same {
                        if now.saturating_duration_since(read_at) < UNBOUND_REFRESH {
                            continue;
                        }
                        if let Some(checked_at) = stamp
                            .remote_db_unchanged(now, read_at, UNBOUND_REFRESH)
                            .await
                        {
                            lock(&self.quiet_unbound).insert(channel, (checked_at, stamp));
                            continue;
                        }
                    }
                }
                lock(&self.quiet_unbound).remove(&channel);
            }
            let reading = self.effects.read(channel).await;
            let waiting = self.effects.mailbox(channel).await;
            // A judgment a later read or rebuild already moved past is never published.
            let published = reading
                .publish_if_current(|| {
                    let mut presence = lock(presence);
                    let actions = apply(
                        &mut presence,
                        channel,
                        now,
                        &reading,
                        waiting,
                        self.effects.agent_id(channel),
                    );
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
                continue;
            };
            self.watch_target(channel, presence, &reading).await;
            for action in actions {
                self.act(channel, presence, action).await;
            }
            #[cfg(unix)]
            if let Some(episode) = reading.safeguard.clone()
                && let Err(error) = self.effects.safeguard_notice(channel, episode).await
            {
                tracing::warn!(channel, %error, "Claude safeguard notice not confirmed");
            }
            // An unchanged Idle or unbound hold reads PG again only at the refresh.
            #[cfg(unix)]
            if matches!(waiting, (false, None, _))
                && (reading.observed.activity == Activity::Idle
                    || matches!(
                        reading.observed.reason,
                        "watcher_unbound" | "session_identity_unresolved"
                    ))
                && let Some(stamp) = reading.unbound
            {
                lock(&self.quiet_unbound).insert(channel, (now, Arc::new(stamp)));
            }
        }
    }

    /// The published Busy generation owns the refresh, including turns with a mailbox token.
    fn send_due(&self, now: Instant) {
        for (&channel, presence) in &self.channels {
            let generation = {
                let presence = lock(presence);
                (presence.activity == Activity::Busy
                    && presence.sending.is_none()
                    && presence.next_typing_at.is_some_and(|at| at <= now))
                .then_some(presence.generation)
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
        if guard.activity != Activity::Busy
            || guard.generation != generation
            || guard.sending.is_some()
        {
            return;
        }
        guard.next_typing_at = None;
        let task = tokio::spawn(async move {
            let sent = effects.typing(channel).await;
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
                let reason = match self.effects.row_hold(channel).await {
                    Some(reason) => reason,
                    None if self.effects.legacy_gate_blocked(channel).await => "legacy_tui_gate",
                    None => "unknown",
                };
                let mut presence = lock(presence);
                let still = presence.activity == Activity::Idle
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
            // Posted off the tick like typing, so a slow notice holds no other channel.
            Action::Notice(text) => {
                tracing::warn!(channel, "[turn_presence] unknown_notice channel={channel}");
                let effects = self.effects.clone();
                let notice = async move {
                    if let Err(error) = effects.notice(channel, text).await {
                        tracing::warn!(channel, %error, "[turn_presence] notice failed");
                    }
                };
                tokio::spawn(notice);
            }
        }
    }

    /// Logs once per change when the busy inject would pick another pane or transcript.
    async fn watch_target(&self, channel: u64, presence: &Arc<Mutex<Presence>>, reading: &Reading) {
        let (Some(session), Some(source)) = (reading.session(), reading.source()) else {
            return;
        };
        let Some(inject) = self.effects.inject_target(channel).await else {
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

/// The lowercase activity name the endpoint and log markers share.
fn name(activity: Activity) -> String {
    format!("{activity:?}").to_lowercase()
}

/// Applies one published observation and returns what to do outside the locks.
pub fn apply(
    presence: &mut Presence,
    channel: u64,
    now: Instant,
    reading: &Reading,
    mailbox: (bool, Option<u64>, bool),
    agent: Option<String>,
) -> Vec<Action> {
    let (token, head, owned) = mailbox;
    let observed = reading.observed;
    let mut actions = Vec::new();
    let first = presence.observed_at.is_none();
    let moved = presence.activity != observed.activity;
    presence.observed_at = Some(Utc::now());
    presence.reason = observed.reason;
    presence.session = reading.session().map(str::to_string);
    presence.source = reading.source().map(str::to_string);
    if moved || first {
        tracing::info!(
            channel,
            "[turn_presence] activity channel={channel} from={} to={} reason={} session={}",
            name(presence.activity),
            name(observed.activity),
            observed.reason,
            presence.session.as_deref().unwrap_or("-")
        );
        presence.generation += 1;
        if let Some(sending) = presence.sending.take() {
            sending.abort();
        }
        presence.next_typing_at = None;
        presence.activity = observed.activity;
        presence.activity_since = Utc::now();
        presence.woken_head = None;
        presence.busy_woken = None;
        presence.queue_held = None;
        presence.held_noticed = false;
        match observed.activity {
            Activity::Busy => actions.push(Action::Typing(presence.generation)),
            Activity::Idle | Activity::Unknown => {}
        }
    }
    if let Some(notice) = &presence.notice {
        let unknown = (observed.activity == Activity::Unknown
            && observed.reason != SAFEGUARD_PAUSED)
            .then(|| reading.notice_observation());
        if notice.observe(unknown, token || head.is_some(), agent, now) {
            actions.push(Action::UnknownDrive);
        }
    }
    if observed.activity == Activity::Idle {
        let at = (now, moved || first);
        wake(presence, at, (token, head, owned), &mut actions);
    }
    // A busy pane takes its owned front mid-turn, even behind a token an older turn still holds.
    if observed.activity == Activity::Busy
        && let Some(head) = head.filter(|_| owned)
        && presence.busy_woken.replace(head) != Some(head)
    {
        actions.push(Action::WakeOwner);
    }
    actions
}

/// Level-triggered: an idle channel with a queue and no token is woken at once on the transition
/// and every 30 seconds after; a head that two wakes did not move is looked into once. An owned
/// queue is woken only on the transition: an unchanged Idle is no event.
fn wake(
    presence: &mut Presence,
    (now, turned_idle): (Instant, bool),
    (token, head, owned): (bool, Option<u64>, bool),
    actions: &mut Vec<Action>,
) {
    let Some(head) = head else {
        (presence.woken_head, presence.queue_held) = (None, None);
        presence.held_noticed = false;
        return;
    };
    if presence.woken_head.is_some_and(|(h, _)| h != head) {
        (presence.woken_head, presence.queue_held) = (None, None);
        presence.held_noticed = false;
    }
    // Counted before this tick's wake, so the check runs on a tick after the second wake.
    let wakes = presence.woken_head.map_or(0, |(_, n)| n);
    if wakes >= HELD_AFTER_WAKES && presence.queue_held.is_none() {
        actions.push(Action::CheckHeld(head));
    }
    let due = !owned
        && presence
            .last_kick_at
            .is_none_or(|at| now.duration_since(at) >= WAKE_EVERY);
    if !token && (turned_idle || due) {
        presence.last_kick_at = Some(now);
        presence.kickoffs_total += 1;
        presence.woken_head = Some((head, wakes + 1));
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

/// Counts a send only for the generation that started it while the channel still reads busy.
pub fn typed(
    presence: &mut Presence,
    channel: u64,
    generation: u64,
    at: Instant,
    sent: Result<(), String>,
) {
    let current = presence.generation == generation && presence.activity == Activity::Busy;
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
        "open_without_progress" => "답변이 끝났는지 확인하지 못해 진행 표시를 멈췄어요. 답이 오지 않고 세션이 멈춘 것을 확인했다면 메시지를 다시 보내 주세요.".to_owned(),
        _ => format!("터미널 턴 상태를 확인하지 못해 진행 표시를 멈췄습니다 (사유: {reason}). 새 외부 입력은 실행 상태를 다시 확인하며, 전달할 수 없으면 사유를 알리고 폐기합니다."),
    };
    crate::services::discord::session_notice::subtext("⚠️", &format!("{} {text}", clock()))
}

fn held_notice(reason: &str) -> String {
    let text = match reason {
        "legacy_tui_gate" => format!(
            "{} 진행 표시는 끝났지만 대기열이 Legacy TUI 판정에 막혀 있습니다.",
            clock()
        ),
        "restarted_herdr_row" | "restarted_herdr_row_unread" => format!(
            "{} 진행 표시는 끝났지만 대기열이 재시작 전 턴의 정리를 기다리고 있습니다.",
            clock()
        ),
        _ => format!("{} 대기열이 진행되지 않아 확인이 필요합니다.", clock()),
    };
    crate::services::discord::session_notice::subtext("⚠️", &text)
}

/// The mailbox token and the oldest waiting input, read without minting a mailbox: an owner's
/// unattempted front, else queue head, reservation, then the on-disk marker a failed requeue left.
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
    let head = snapshot.intervention_queue.first().map(|i| i.message_id);
    let waiting = head.or(snapshot.pending_user_dispatch).or_else(|| {
        let load = crate::services::turn_orchestrator::load_channel_pending_dispatch_marker;
        load(provider, &shared.token_hash, channel).map(|(marker, _)| marker.message_id)
    });
    (
        snapshot.cancel_token.is_some(),
        waiting.map(|id| id.get()),
        false,
    )
}

pub struct LiveEffects {
    pub shared: Arc<SharedData>,
    pub provider: ProviderKind,
}

#[async_trait]
impl Effects for LiveEffects {
    fn notice_scope(&self, channel: u64) -> notice_store::Scope {
        notice_store::Scope {
            root: crate::services::discord::runtime_store::runtime_root(),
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

    fn channels(&self) -> Vec<u64> {
        registered(&self.provider)
    }

    fn supervises(&self, channel: u64) -> bool {
        lock(&REGISTERED)
            .get(self.provider.as_str())
            .is_some_and(|set| set.contains(&channel))
            && supervised(channel)
    }

    fn effect_read_pending(&self, channel: u64) -> bool {
        super::activity::effect_reads::pending(channel)
    }

    async fn read(&self, channel: u64) -> Reading {
        let channel = ChannelId::new(channel);
        let reading = reading_now(&self.shared, &self.provider, channel).await;
        #[cfg(unix)]
        let reading = if self.provider == ProviderKind::Claude {
            let mut reading = reading;
            super::safeguard::annotate(&self.shared, channel, &mut reading).await;
            reading
        } else {
            reading
        };
        reading
    }

    #[cfg(unix)]
    async fn safeguard_notice(
        &self,
        channel: u64,
        episode: super::safeguard::Episode,
    ) -> Result<(), String> {
        super::safeguard::post(&self.shared, ChannelId::new(channel), episode).await
    }

    async fn mailbox(&self, channel: u64) -> (bool, Option<u64>, bool) {
        waiting_input(&self.shared, &self.provider, ChannelId::new(channel)).await
    }

    async fn typing(&self, channel: u64) -> Result<(), String> {
        let http = self.shared.serenity_http_or_token_fallback();
        let http = http.ok_or_else(|| "no http".to_string())?;
        let broadcast = ChannelId::new(channel).broadcast_typing(&http);
        broadcast.await.map_err(|error| error.to_string())
    }

    fn kickoff(&self, channel: u64) {
        crate::services::discord::schedule_deferred_idle_queue_kickoff_immediate(
            self.shared.clone(),
            self.provider.clone(),
            ChannelId::new(channel),
            "turn_presence_idle",
        );
    }

    fn wake_owner(&self, channel: u64) {
        tracing::info!(channel, "[turn_presence] owner wake channel={channel}");
        #[cfg(unix)]
        (self.shared.router_ports.owner_wake)(&self.shared, ChannelId::new(channel));
        #[cfg(not(unix))]
        self.kickoff(channel);
    }

    fn idle(&self, channel: u64, aborted: bool) {
        self.shared.turn_view_reconciler.clear_busy_injected(
            self.shared.clone(),
            ChannelId::new(channel),
            aborted,
        );
    }

    async fn legacy_gate_blocked(&self, channel: u64) -> bool {
        let blocked = self.shared.router_ports.promote_readiness_blocked;
        blocked(&self.shared, &self.provider, ChannelId::new(channel)).await
    }

    #[cfg(unix)]
    async fn row_hold(&self, channel: u64) -> Option<&'static str> {
        let hold =
            crate::services::discord::recovery_engine::herdr_row_end::owner::restarted_herdr_hold;
        let generation = self.shared.restart.current_generation;
        hold(&self.provider, channel, generation).map(|hold| hold.reason())
    }

    async fn notice(&self, channel: u64, text: String) -> Result<(), String> {
        let http = self.shared.serenity_http_or_token_fallback();
        let http = http.ok_or_else(|| "no http".to_string())?;
        let said = ChannelId::new(channel).say(&*http, text).await;
        said.map(|_| ()).map_err(|error| error.to_string())
    }

    async fn inject_target(&self, channel: u64) -> Option<(String, String)> {
        if self.provider != ProviderKind::Claude {
            return None;
        }
        let channel_id = ChannelId::new(channel);
        let watcher = self.shared.tmux_watchers.channel_binding(&channel_id);
        let read = crate::services::discord::inflight::load_inflight_state_read_only;
        let row = read(&self.provider, channel);
        let named = {
            let core = self.shared.core.lock().await;
            let session = core.sessions.get(&channel_id);
            session.and_then(|session| session.channel_name.clone())
        };
        let candidates = [
            watcher.map(|binding| binding.tmux_session_name),
            row.and_then(|row| row.tmux_session_name),
            named.map(|name| self.provider.build_tmux_session_name(&name)),
        ];
        let binding = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session;
        candidates.into_iter().flatten().find_map(|session| {
            let found = binding(&session)?;
            Some((session, found.relay_output_path().to_string()))
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "supervisor_fixture_test_support.rs"]
pub mod tests;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use sqlx::{Acquire, PgPool};
use tokio::sync::{Notify, broadcast, watch};
use tokio::time::Instant;

pub const FALLBACK: Duration = Duration::from_secs(60);
const RECONNECT_MIN: Duration = Duration::from_secs(1);
const INTAKE: &str = "adk_cluster_intake";
const THREAD: &str = "discord-thread";
const DASHBOARD: &str = "adk_dashboard";
const DASHBOARD_BACKLOG: usize = 256;

static HUBS: Mutex<Vec<Weak<Hub>>> = Mutex::new(Vec::new());

#[cfg(any(test, feature = "test-support"))]
type FixtureListener = (Weak<PgConnectOptions>, tokio::task::JoinHandle<()>);

#[cfg(any(test, feature = "test-support"))]
static FIXTURE_LISTENERS: Mutex<Vec<FixtureListener>> = Mutex::new(Vec::new());

#[cfg(any(test, feature = "test-support"))]
pub(crate) async fn close_fixture_pool(pool: &PgPool) {
    pool.close().await;
    let key = Arc::downgrade(&pool.connect_options());
    let tasks: Vec<_> = FIXTURE_LISTENERS
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .extract_if(.., |(parent, _)| parent.ptr_eq(&key))
        .collect();
    for (_, task) in tasks {
        task.await.expect("fixture PG wakeup listener stopped");
    }
}

#[derive(Clone, Copy)]
pub enum Topic {
    Outbox,
    RoutineDue,
    DelegationResult,
    OwnerControl,
    PresenceUnbound,
    UserPairing,
    ProjectEngine,
    GlobalStop,
    SessionChoice,
    ChannelControl,
    Handoff,
    ApiFriction,
}

const TOPICS: &[(Topic, &str)] = &[
    (Topic::Outbox, "adk_outbox"),
    (Topic::RoutineDue, "adk_routine_due"),
    (Topic::DelegationResult, "adk_delegation_result"),
    (Topic::OwnerControl, "adk_owner_control"),
    (Topic::PresenceUnbound, "adk_presence_unbound"),
    (Topic::UserPairing, "adk_user_pairing"),
    (Topic::ProjectEngine, "adk_project_engine"),
    (Topic::GlobalStop, "adk_global_stop"),
    (Topic::SessionChoice, "adk_session_choice"),
    (Topic::ChannelControl, "adk_channel_control"),
    (Topic::Handoff, "adk_handoff"),
    (Topic::ApiFriction, "adk_api_friction"),
];

#[derive(Clone)]
pub enum DashboardNotice {
    Changed(String),
    Missed,
}

#[derive(Default)]
struct Signal {
    generation: AtomicU64,
    notify: Notify,
}

impl Signal {
    fn pulse(&self) {
        self.generation.fetch_add(1, Ordering::Release);
        self.notify.notify_waiters();
    }
}

type IntakeKey = (String, String);

pub(crate) struct Hub {
    options: Arc<PgConnectOptions>,
    dropped: Arc<Notify>,
    topics: [Signal; TOPICS.len()],
    dashboard: broadcast::Sender<DashboardNotice>,
    switches: broadcast::Sender<Option<u64>>,
    listening: watch::Sender<bool>,
    intake: Mutex<HashMap<IntakeKey, Weak<Signal>>>,
}

impl Hub {
    fn intake_signal(&self, target: &str, provider: &str) -> Arc<Signal> {
        let mut signals = self.intake.lock().unwrap_or_else(|err| err.into_inner());
        signals.retain(|_, signal| signal.strong_count() != 0);
        let key = (target.to_owned(), provider.to_owned());
        if let Some(signal) = signals.get(&key).and_then(Weak::upgrade) {
            return signal;
        }
        let signal = Arc::new(Signal::default());
        signals.insert(key, Arc::downgrade(&signal));
        signal
    }

    fn wake_intake(&self, key: Option<&IntakeKey>) {
        let mut signals = self.intake.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(key) = key.filter(|key| key.0 == THREAD) {
            if let Some(signal) = signals.get(key).and_then(Weak::upgrade) {
                signal.pulse();
            }
            return;
        }
        signals.retain(|candidate, signal| {
            let Some(signal) = signal.upgrade() else {
                return false;
            };
            if candidate.0 != THREAD
                && key.is_none_or(|key| {
                    key == candidate
                        || (key.0 == "queue-release"
                            && candidate.0.starts_with("queue-release:")
                            && (key.1.is_empty() || key.1 == candidate.1))
                })
            {
                signal.pulse();
            }
            true
        });
    }

    fn wake_all(&self) {
        for signal in &self.topics {
            signal.pulse();
        }
        let _ = self.dashboard.send(DashboardNotice::Missed);
        let _ = self.switches.send(None);
        self.wake_intake(None);
        self.listening.send_replace(true);
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.dropped.notify_one();
    }
}

#[derive(Clone)]
enum SubscriptionSource {
    Topic(Topic),
    Intake(Arc<Signal>),
}

impl SubscriptionSource {
    fn signal<'a>(&'a self, hub: &'a Hub) -> &'a Signal {
        match self {
            Self::Topic(topic) => &hub.topics[*topic as usize],
            Self::Intake(signal) => signal,
        }
    }
}

#[derive(Clone)]
pub struct Subscription {
    hub: Arc<Hub>,
    source: SubscriptionSource,
    seen: u64,
    sampled: Instant,
}

pub type PoolKey = (String, u16, String);

impl Subscription {
    pub fn is_fresh(&self, seen: u64, at: Instant, now: Instant) -> bool {
        self.generation() == seen && now.saturating_duration_since(at) < FALLBACK
    }
    pub fn unchanged(&self) -> bool {
        self.is_fresh(self.seen, self.sampled, Instant::now())
    }
    pub(super) fn signaled(&self) -> bool {
        self.generation() != self.seen
    }
    pub fn pool_key(pool: &sqlx::PgPool) -> PoolKey {
        let options = pool.connect_options();
        let db = options
            .get_database()
            .unwrap_or_else(|| options.get_username());
        (
            options.get_host().to_owned(),
            options.get_port(),
            db.to_owned(),
        )
    }

    fn new(hub: Arc<Hub>, source: SubscriptionSource) -> Self {
        let seen = source.signal(&hub).generation.load(Ordering::Acquire);
        Self {
            hub,
            source,
            seen,
            sampled: Instant::now(),
        }
    }

    pub fn into_stream(self) -> impl futures::Stream<Item = ()> + Send {
        futures::stream::unfold(self, |mut subscription| async move {
            subscription.changed().await;
            Some(((), subscription))
        })
    }

    pub fn begin_read(&mut self) {
        self.sampled = Instant::now();
        self.seen = self.generation();
    }

    pub(crate) fn generation(&self) -> u64 {
        self.source
            .signal(&self.hub)
            .generation
            .load(Ordering::Acquire)
    }

    #[cfg(unix)]
    pub(crate) fn listener(&self) -> Weak<Hub> {
        Arc::downgrade(&self.hub)
    }

    pub async fn changed(&mut self) {
        let signal = self.source.signal(&self.hub);
        loop {
            let notified = signal.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let generation = signal.generation.load(Ordering::Acquire);
            if generation != self.seen {
                self.seen = generation;
                return;
            }
            notified.await;
        }
    }
}

pub fn subscribe(pool: &PgPool, topic: Topic) -> Subscription {
    Subscription::new(hub(pool), SubscriptionSource::Topic(topic))
}

pub(super) fn wake_local(topic: Topic) {
    let hubs = HUBS.lock().unwrap_or_else(|err| err.into_inner());
    for hub in hubs.iter().filter_map(Weak::upgrade) {
        hub.topics[topic as usize].pulse();
    }
}

pub fn wake_intake(pool: &PgPool, target: &str, provider: &str) {
    hub(pool).wake_intake(Some(&(target.into(), provider.into())));
}

pub fn subscribe_intake(pool: &PgPool, target: &str, provider: &str) -> Subscription {
    let hub = hub(pool);
    let signal = hub.intake_signal(target, provider);
    Subscription::new(hub, SubscriptionSource::Intake(signal))
}

pub fn subscribe_queue_release(pool: &PgPool, provider: &str, channel: &str) -> Subscription {
    subscribe_intake(pool, &format!("queue-release:{provider}"), channel)
}

pub struct ChannelSwitches {
    _hub: Arc<Hub>,
    events: broadcast::Receiver<Option<u64>>,
}

pub fn subscribe_channel_switches(pool: &PgPool) -> ChannelSwitches {
    let hub = hub(pool);
    let events = hub.switches.subscribe();
    ChannelSwitches { _hub: hub, events }
}

impl ChannelSwitches {
    pub async fn changed(&mut self) -> Option<u64> {
        self.events.recv().await.unwrap_or_default()
    }
}

pub(super) fn subscribe_thread(pool: &PgPool, channel: u64) -> Subscription {
    subscribe_intake(pool, THREAD, &channel.to_string())
}

pub(super) async fn thread_opened(pool: &PgPool, channel: u64) {
    wake_intake(pool, THREAD, &channel.to_string());
    let key = serde_json::json!([THREAD, channel.to_string()]);
    if let Err(error) = sqlx::query("SELECT pg_notify($1, $2)")
        .bind(INTAKE)
        .bind(key.to_string())
        .execute(pool)
        .await
    {
        tracing::warn!(%error, channel, "thread notification failed");
    }
}

pub fn subscribe_dashboard(
    pool: &PgPool,
) -> impl futures::Stream<Item = DashboardNotice> + Send + use<> {
    let hub = hub(pool);
    let notices = hub.dashboard.subscribe();
    futures::stream::unfold((hub, notices), |(hub, mut notices)| async move {
        let notice = match notices.recv().await {
            Ok(notice) => notice,
            Err(broadcast::error::RecvError::Lagged(_)) => DashboardNotice::Missed,
            Err(broadcast::error::RecvError::Closed) => return None,
        };
        Some((notice, (hub, notices)))
    })
}

#[cfg(any(test, feature = "test-support"))]
pub async fn listening_for_tests(pool: &PgPool) -> Subscription {
    let subscription = subscribe(pool, Topic::Outbox);
    dashboard_listening(pool)
        .wait_for(|ready| *ready)
        .await
        .unwrap();
    subscription
}

pub fn dashboard_listening(pool: &PgPool) -> watch::Receiver<bool> {
    hub(pool).listening.subscribe()
}

fn hub(pool: &PgPool) -> Arc<Hub> {
    let options = pool.connect_options();
    let mut hubs = HUBS.lock().unwrap_or_else(|err| err.into_inner());
    hubs.retain(|hub| hub.strong_count() != 0);
    if let Some(hub) = hubs
        .iter()
        .filter_map(Weak::upgrade)
        .find(|hub| Arc::ptr_eq(&hub.options, &options))
    {
        return hub;
    }

    let listener_pool = PgPoolOptions::new()
        .max_connections(1)
        .max_lifetime(None)
        .idle_timeout(None)
        .acquire_timeout(Duration::from_secs(5))
        .connect_lazy_with((*options).clone().application_name("agentdesk-pg-wakeup"));
    let hub = Arc::new(Hub {
        options,
        dropped: Arc::new(Notify::new()),
        topics: Default::default(),
        dashboard: broadcast::Sender::new(DASHBOARD_BACKLOG),
        switches: broadcast::Sender::new(256),
        listening: watch::Sender::new(false),
        intake: Mutex::new(HashMap::new()),
    });
    let close = pool.close_event();
    let dropped = Arc::clone(&hub.dropped);
    let weak = Arc::downgrade(&hub);
    hubs.push(weak.clone());
    let spawn_listener = tokio::spawn;
    #[cfg(any(test, feature = "test-support"))]
    let spawn_listener = |future| {
        let mut tasks = FIXTURE_LISTENERS
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        tasks.retain(|(_, task)| !task.is_finished());
        tasks.push((Arc::downgrade(&hub.options), spawn_listener(future)));
    };
    spawn_listener(async move {
        tokio::select! {
            _ = close => {},
            _ = dropped.notified() => {},
            () = run_listener(&listener_pool, &weak) => {},
        }
        listener_pool.close().await;
    });
    hub
}

async fn run_listener(pool: &PgPool, hub: &Weak<Hub>) {
    let mut delay = RECONNECT_MIN;
    loop {
        let started = Instant::now();
        let Err(error) = receive(pool, hub).await else {
            return;
        };
        stopped_listening(hub);
        tracing::warn!(%error, "postgres worker notifications disconnected");
        if started.elapsed() >= FALLBACK {
            delay = RECONNECT_MIN;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(FALLBACK);
    }
}

fn stopped_listening(hub: &Weak<Hub>) {
    if let Some(hub) = hub.upgrade() {
        hub.listening.send_replace(false);
    }
}

async fn receive(pool: &PgPool, hub: &Weak<Hub>) -> Result<(), sqlx::Error> {
    let mut listener = PgListener::connect_with(pool).await?;
    listener.eager_reconnect(false);
    let channels = TOPICS.iter().map(|&(_, name)| name);
    listener
        .listen_all(channels.chain([INTAKE, DASHBOARD]))
        .await?;
    let Some(connected) = hub.upgrade() else {
        return Ok(());
    };
    connected.wake_all();
    drop(connected);

    loop {
        let notice = listener.try_recv().await?;
        if notice.is_none() {
            stopped_listening(hub);
            (&mut listener).acquire().await?;
        }
        let Some(connected) = hub.upgrade() else {
            return Ok(());
        };
        if let Some(notice) = notice {
            match notice.channel() {
                DASHBOARD => {
                    let changed = DashboardNotice::Changed(notice.payload().to_owned());
                    let _ = connected.dashboard.send(changed);
                }
                INTAKE if notice.payload().is_empty() => connected.wake_intake(None),
                INTAKE => {
                    if let Ok(key) = serde_json::from_str::<IntakeKey>(notice.payload()) {
                        if key.0 == "channel-ai" {
                            let _ = connected
                                .switches
                                .send(key.1.parse().ok().filter(|id| *id != 0));
                        } else {
                            connected.wake_intake(Some(&key));
                        }
                    }
                }
                channel => {
                    if let Some(&(topic, _)) = TOPICS.iter().find(|(_, name)| *name == channel) {
                        connected.topics[topic as usize].pulse();
                    }
                }
            }
        } else {
            connected.wake_all();
        }
    }
}

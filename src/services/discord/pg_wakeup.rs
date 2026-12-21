use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use sqlx::{Acquire, PgPool};
use tokio::sync::Notify;
use tokio::time::Instant;

pub const FALLBACK: Duration = Duration::from_secs(60);
const RECONNECT_MIN: Duration = Duration::from_secs(1);
const OUTBOX: &str = "adk_outbox";
const INTAKE: &str = "adk_cluster_intake";
const ROUTINE_DUE: &str = "adk_routine_due";
const DELEGATION_RESULT: &str = "adk_delegation_result";
const PRESENCE_UNBOUND: &str = "adk_presence_unbound";
const OWNER_CONTROL: &str = "adk_owner_control";

static HUBS: Mutex<Vec<Weak<Hub>>> = Mutex::new(Vec::new());

#[derive(Clone, Copy)]
pub enum Topic {
    Outbox,
    RoutineDue,
    DelegationResult,
    OwnerControl,
    PresenceUnbound,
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

#[derive(Debug, serde::Deserialize)]
#[serde(untagged)]
enum IntakeNotice {
    Worker(IntakeKey),
    Route { route: String },
}

pub(crate) struct Hub {
    options: Arc<PgConnectOptions>,
    dropped: Arc<Notify>,
    outbox: Signal,
    routine: Signal,
    delegation_result: Signal,
    owner_control: Signal,
    presence_unbound: Signal,
    intake: Mutex<HashMap<IntakeKey, Weak<Signal>>>,
    routes: Mutex<HashMap<IntakeKey, Weak<Signal>>>,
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
        pulse_matching(&self.intake, |candidate| {
            key.is_none_or(|key| key == candidate)
        });
    }

    fn wake_route(&self, channel: Option<&str>) {
        pulse_matching(&self.routes, |(candidate, _)| {
            channel.is_none_or(|id| id == candidate)
        });
    }

    fn wake_all(&self) {
        self.outbox.pulse();
        self.routine.pulse();
        self.delegation_result.pulse();
        self.owner_control.pulse();
        self.presence_unbound.pulse();
        self.wake_intake(None);
        self.wake_route(None);
    }
}

fn pulse_matching(
    signals: &Mutex<HashMap<IntakeKey, Weak<Signal>>>,
    matches: impl Fn(&IntakeKey) -> bool,
) {
    let mut signals = signals.lock().unwrap_or_else(|err| err.into_inner());
    signals.retain(|candidate, signal| {
        let Some(signal) = signal.upgrade() else {
            return false;
        };
        if matches(candidate) {
            signal.pulse();
        }
        true
    });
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
            Self::Topic(Topic::Outbox) => &hub.outbox,
            Self::Topic(Topic::RoutineDue) => &hub.routine,
            Self::Topic(Topic::DelegationResult) => &hub.delegation_result,
            Self::Topic(Topic::OwnerControl) => &hub.owner_control,
            Self::Topic(Topic::PresenceUnbound) => &hub.presence_unbound,
            Self::Intake(signal) => signal,
        }
    }
}

#[derive(Clone)]
pub struct Subscription {
    hub: Arc<Hub>,
    source: SubscriptionSource,
    seen: u64,
}

impl Subscription {
    fn new(hub: Arc<Hub>, source: SubscriptionSource) -> Self {
        let seen = source.signal(&hub).generation.load(Ordering::Acquire);
        Self { hub, source, seen }
    }

    pub fn into_stream(self) -> impl futures::Stream<Item = ()> + Send {
        futures::stream::unfold(self, |mut subscription| async move {
            subscription.changed().await;
            Some(((), subscription))
        })
    }

    pub fn begin_read(&mut self) {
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

pub fn subscribe_intake(pool: &PgPool, target: &str, provider: &str) -> Subscription {
    let hub = hub(pool);
    let signal = hub.intake_signal(target, provider);
    Subscription::new(hub, SubscriptionSource::Intake(signal))
}

pub(crate) fn watch_route(pool: &PgPool, channel: &str, scope: &str) -> Option<Subscription> {
    let hub = hub(pool);
    let signal = {
        let mut routes = hub.routes.lock().unwrap_or_else(|err| err.into_inner());
        routes.retain(|_, signal| signal.strong_count() != 0);
        let key = (channel.to_owned(), scope.to_owned());
        if routes.get(&key).and_then(Weak::upgrade).is_some() {
            return None;
        }
        let signal = Arc::new(Signal::default());
        routes.insert(key, Arc::downgrade(&signal));
        signal
    };
    Some(Subscription::new(hub, SubscriptionSource::Intake(signal)))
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
        outbox: Signal::default(),
        routine: Signal::default(),
        delegation_result: Signal::default(),
        owner_control: Signal::default(),
        presence_unbound: Signal::default(),
        intake: Mutex::new(HashMap::new()),
        routes: Mutex::new(HashMap::new()),
    });
    let close = pool.close_event();
    let dropped = Arc::clone(&hub.dropped);
    let weak = Arc::downgrade(&hub);
    hubs.push(weak.clone());
    tokio::spawn(async move {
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
        tracing::warn!(%error, "postgres worker notifications disconnected");
        if started.elapsed() >= FALLBACK {
            delay = RECONNECT_MIN;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(FALLBACK);
    }
}

async fn receive(pool: &PgPool, hub: &Weak<Hub>) -> Result<(), sqlx::Error> {
    let mut listener = PgListener::connect_with(pool).await?;
    listener.eager_reconnect(false);
    listener
        .listen_all([
            OUTBOX,
            INTAKE,
            ROUTINE_DUE,
            DELEGATION_RESULT,
            OWNER_CONTROL,
            PRESENCE_UNBOUND,
        ])
        .await?;
    let Some(connected) = hub.upgrade() else {
        return Ok(());
    };
    connected.wake_all();
    drop(connected);

    loop {
        let notice = listener.try_recv().await?;
        if notice.is_none() {
            (&mut listener).acquire().await?;
        }
        let Some(connected) = hub.upgrade() else {
            return Ok(());
        };
        if let Some(notice) = notice {
            match notice.channel() {
                OUTBOX => connected.outbox.pulse(),
                ROUTINE_DUE => connected.routine.pulse(),
                DELEGATION_RESULT => connected.delegation_result.pulse(),
                OWNER_CONTROL => connected.owner_control.pulse(),
                PRESENCE_UNBOUND => connected.presence_unbound.pulse(),
                INTAKE => match serde_json::from_str::<IntakeNotice>(notice.payload()) {
                    Ok(IntakeNotice::Worker(key)) => connected.wake_intake(Some(&key)),
                    Ok(IntakeNotice::Route { route }) => connected.wake_route(Some(&route)),
                    Err(_) if notice.payload().is_empty() => {
                        connected.wake_intake(None);
                        connected.wake_route(None);
                    }
                    Err(_) => {}
                },
                _ => {}
            }
        } else {
            connected.wake_all();
        }
    }
}

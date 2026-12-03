//! The Unbound read a supervisor tick makes. A channel whose non-database inputs all still equal
//! its last published read reuses that answer for up to [`REREAD`] instead of reading PG again.
use super::*;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use tracing::Instrument as _;

/// How long a published read stands while its inputs hold; past it PG is read again.
const REREAD: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct Memo {
    at: Instant,
    provider: ProviderKind,
    stamp: (u64, u64),
    answer: Observed,
    hold: Option<HoldLeaf>,
    snapshot: Snapshot,
    namespace: Observation,
    notice: crate::services::discord::turn_presence::activity::NoticeObservation,
    basis: Option<String>,
    config: Option<Arc<Config>>,
}
static MEMOS: LazyLock<Mutex<HashMap<u64, Memo>>> = LazyLock::new(Default::default);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static REUSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// Lets this thread's reads reuse a standing answer; other fixtures read PG every time.
#[cfg(any(test, feature = "test-support"))]
pub fn reuse_for_tests() {
    REUSE.with(|reuse| reuse.set(true));
}

pub async fn read(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    watch: Arc<Mutex<Watch>>,
) -> (Observed, Stamp) {
    async {
        match reuse(shared, provider, channel, &watch).await {
            Some(reused) => reused,
            None => read_fresh(shared, provider, channel, watch).await,
        }
    }
    .instrument(crate::logging::pg_census::path("turn_presence.unbound"))
    .await
}

fn remember(provider: &ProviderKind, stamp: &Stamp, answer: Observed, hold: Option<&HoldLeaf>) {
    let (Some(snapshot), Some(namespace)) = (&stamp.snapshot, &stamp.namespace) else {
        return;
    };
    let memo = Memo {
        at: Instant::now(),
        provider: provider.clone(),
        stamp: (stamp.generation, stamp.revision),
        answer,
        hold: hold.cloned(),
        snapshot: snapshot.clone(),
        namespace: namespace.clone(),
        notice: stamp.notice.clone(),
        basis: stamp.basis.clone(),
        config: stamp.config.clone(),
    };
    lock(&MEMOS).insert(stamp.channel.get(), memo);
}

/// The last published read of `channel`, while it is young, its watch has not moved and
/// [`Snapshot::still`] finds every non-database input unchanged.
async fn reuse(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    watch: &Mutex<Watch>,
) -> Option<(Observed, Stamp)> {
    #[cfg(any(test, feature = "test-support"))]
    if !REUSE.with(std::cell::Cell::get) {
        return None;
    }
    let unmoved = |memo: &Memo| {
        let guard = lock(watch);
        guard.key.is_none() && (guard.generation, guard.revision) == memo.stamp
    };
    let memo = lock(&MEMOS).get(&channel.get()).cloned();
    let memo = memo.filter(|m| m.at.elapsed() < REREAD && m.provider == *provider)?;
    if !unmoved(&memo) || !memo.snapshot.still(&memo.namespace).await || !unmoved(&memo) {
        lock(&MEMOS).remove(&channel.get());
        return None;
    }
    hold_leaf::settle(channel.get(), memo.answer.reason, memo.hold.as_ref());
    let stamp = Stamp {
        shared: Arc::downgrade(shared),
        channel,
        basis: memo.basis,
        config: memo.config,
        runtime_root: memo.snapshot.runtime_root.clone(),
        generation: memo.stamp.0,
        revision: memo.stamp.1,
        snapshot: Some(memo.snapshot),
        namespace: Some(memo.namespace),
        superseded: false,
        reused: true,
        notice: memo.notice,
    };
    Some((memo.answer, stamp))
}

impl Snapshot {
    /// Whether every input this snapshot read outside the database still reads the same: memory
    /// fences, the thread's known registration, the channel files and the tmux inventory.
    pub(super) async fn still(&self, namespace: &Observation) -> bool {
        let registration = known_registration(&self.config, self.channel);
        if !self.memory_current() || registration.unwrap_or(self.channel.get()) != self.registration
        {
            return false;
        }
        let (provider, channel, basis, ports) = (
            self.provider.clone(),
            self.channel.get(),
            self.basis.clone(),
            self.ports.clone(),
        );
        let files = tokio::task::spawn_blocking(move || {
            Files::collect(&provider, channel, basis.as_deref(), &ports)
        });
        let Ok(Ok(mut files)) = files.await else {
            return false;
        };
        if let Some(name) = &self.files.recovered
            && files.recover(name).is_err()
        {
            return false;
        }
        if let Some(Ok(proof)) = &self.legacy_absence
            && files.include_legacy(proof).is_err()
        {
            return false;
        }
        let fresh = tokio::task::spawn_blocking(move || observe_inventory(channel)).await;
        let Ok(fresh) = fresh else {
            return false;
        };
        self.files.same(&files)
            && namespace.same_namespace(&fresh)
            && namespace.inventory == fresh.inventory
            && fresh.current()
            && self.memory_current()
    }
}

async fn read_fresh(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    watch: Arc<Mutex<Watch>>,
) -> (Observed, Stamp) {
    // Invalidate before the first core, DB or tmux await; old workers cannot install afterwards.
    let (generation, revision) = {
        let mut guard = lock(&watch);
        guard.key = None;
        guard.outcome = crate::services::discord::turn_presence::activity::Outcome::Rebuilding;
        guard.generation += 1;
        guard.revision += 1;
        (guard.generation, guard.revision)
    };
    let config = crate::config_live_reload::current();
    let runtime_root = crate::config::runtime_root();
    let basis = shared
        .core
        .lock()
        .await
        .sessions
        .get(&channel)
        .and_then(|s| s.channel_name.clone());
    let ports = Arc::new(LivePorts {
        #[cfg(any(test, feature = "test-support"))]
        root: crate::services::tui_prompt_dedupe::binding_events::test_root(),
    });
    let result = collect(shared, provider, channel, ports).await;
    let superseded = result
        .as_ref()
        .is_err_and(|error| ownership::superseded_error(error));
    let (mut answer, snapshot, namespace, hold) = match result {
        Ok((answer, snapshot, namespace, hold)) => (answer, Some(snapshot), Some(namespace), hold),
        Err(error) => (
            observed(
                Activity::Unknown,
                if ownership::superseded_error(&error) {
                    "superseded"
                } else {
                    "session_probe_failed"
                },
            ),
            None,
            None,
            None,
        ),
    };
    let notice = snapshot.as_ref().map_or_else(
        || {
            crate::services::discord::turn_presence::activity::NoticeObservation::bound(
                answer.reason,
                None,
            )
        },
        |snapshot| snapshot.notice(shared, answer, hold.as_ref()),
    );
    let stamp = Stamp {
        notice,
        shared: Arc::downgrade(shared),
        channel,
        basis,
        config,
        runtime_root,
        generation,
        revision,
        snapshot,
        namespace,
        superseded,
        reused: false,
    };
    if stamp.publish(&watch, || ()).await.is_none() {
        answer = observed(Activity::Unknown, "superseded");
    } else {
        remember(provider, &stamp, answer, hold.as_ref());
    }
    hold_leaf::settle(channel.get(), answer.reason, hold.as_ref());
    let inputs = stamp
        .snapshot
        .as_ref()
        .map(|s| (&s.files.candidates, s.scope(shared).result));
    tracing::debug!(channel_id = channel.get(), ?inputs, namespace = ?stamp.namespace.as_ref().map(|n| n.diagnostics()), inventory = ?stamp.namespace.as_ref().map(|n| &n.inventory), result = ?answer, "unbound activity observation");
    (answer, stamp)
}
async fn collect(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    ports: Arc<LivePorts>,
) -> Result<(Observed, Snapshot, Observation, Option<HoldLeaf>), String> {
    let (snapshot, namespace, next) =
        Snapshot::collect_pair(shared, provider, channel, ports).await?;
    let candidates = snapshot.files.candidates.clone();
    let owners = snapshot.effective_owners();
    let verdict = snapshot.verdict(shared, &namespace.inventory);
    if !snapshot.same_inputs(&next) {
        return Ok((
            observed(Activity::Unknown, "superseded"),
            snapshot,
            namespace,
            None,
        ));
    }
    let (exact, canonical) = (&snapshot.exact, &snapshot.canonical);
    let (answer, hold) = match verdict {
        Verdict::Absent(_) => (observed(Activity::Idle, "no_session"), None),
        Verdict::Hold("watcher_unbound") => (observed(Activity::Unknown, "watcher_unbound"), None),
        Verdict::Hold("probe_failed") => {
            (observed(Activity::Unknown, "session_probe_failed"), None)
        }
        Verdict::Hold(leaf) => (
            observed(Activity::Unknown, "session_identity_unresolved"),
            Some(HoldLeaf::of(
                leaf,
                &candidates,
                exact,
                canonical,
                &namespace.inventory,
                &owners,
            )),
        ),
    };
    Ok((answer, snapshot, namespace, hold))
}

#[cfg(unix)]
use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::services::session_host::with_tmux_source_authority;
#[cfg(unix)]
use crate::services::session_host::{
    model::{BlockedKind, HostError, HostStatusObservation, Osc7501Record, Osc7501State},
    registry::CoreExecution,
    thread_host::{ReattachRoute, reattach_route_for},
};
#[cfg(unix)]
use adk_runtime::services::agent_protocol::choice::permission_open;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::domain::ids::ChannelId;
use tracing::Instrument as _;

use crate::domain::human_input::ExternalHold;
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
pub use crate::services::codex_tui::busy_inject::STALE_OPEN_AFTER;
use crate::services::provider::session_probe::SessionLiveness;
use crate::services::tui_o::shadow::capture::MAX_PARTIAL_BYTES;
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding};
use crate::services::tui_o::writer::adoption::{Hold, logged};
use crate::services::tui_o::writer::binding::{BindingEvent, BindingEvents, ChannelBindingLog};
use crate::services::tui_o::writer::input_facts::{InputFacts, Resume, TurnState};
pub(in crate::services::chat) mod claude_activity;

pub mod notice_identity;
use notice_identity::{NoticeObservation, progress};
mod effort_restart;
pub mod native_input;
pub mod operator_boundary;

pub const CHUNK_BUDGET: u64 = 4 * 1024 * 1024;
pub const MAX_TRANSCRIPT_BYTES: u64 = 256 * 1024 * 1024;
const UNREADABLE_RETRY_AFTER: Duration = Duration::from_secs(30);
const WORKER_BUDGET: u64 = MAX_PARTIAL_BYTES as u64 + 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Idle,
    Busy,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observed {
    pub activity: Activity,
    pub reason: &'static str,
}

impl Default for Observed {
    fn default() -> Self {
        observed(Activity::Unknown, "not_observed")
    }
}

pub const fn observed(activity: Activity, reason: &'static str) -> Observed {
    Observed { activity, reason }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Bound(String),
    #[cfg(all(unix, any(test, feature = "test-support")))]
    Unbound(Option<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    channel: u64,
    provider: ShadowProvider,
    session: String,
    seq: u64,
}

pub enum Outcome {
    Rebuilding,
    Source {
        facts: Box<InputFacts>,
        from_start: bool,
    },
    Tail(Box<tail::TailReader>),
    NoSource,
    Pending,
    Unreadable {
        retry_at: Instant,
    },
    Halted,
    TooLarge,
}

#[derive(Default)]
struct Display {
    scope: uuid::Uuid,
    turn: crate::services::tui_o::turn_mode::TurnTyping,
    #[cfg(unix)]
    rest_settled: bool,
}

pub struct Watch {
    display: Display,
    pub key: Option<Key>,
    pub generation: u64,
    pub revision: u64,
    pub outcome: Outcome,
    notice: NoticeObservation,
    through: u64,
    grew_at: Instant,
    restart_version: u64,
    released: Option<operator_boundary::Boundary>,
    #[cfg(unix)]
    osc: Option<Arc<HostReading>>,
}

impl Watch {
    fn facts(&self) -> Option<&InputFacts> {
        match &self.outcome {
            Outcome::Source { facts, .. } => Some(facts),
            Outcome::Tail(reader) => Some(&reader.facts),
            _ => None,
        }
    }

    fn typing(&self) -> Option<(uuid::Uuid, u64)> {
        Some((self.display.scope, self.display.turn.active()?))
    }

    fn typing_stopped(&self, nonce: &str) -> bool {
        use crate::services::claude_tui::readiness::stopped_in;
        use crate::services::codex_tui::readiness::stop_hook_matches;
        let Some(facts) = self.facts() else {
            return false;
        };
        let source = &facts.binding().source;
        let Some(start) = self.display.turn.active() else {
            return false;
        };
        match facts.binding().provider {
            ShadowProvider::Claude => stopped_in(source, nonce, start - 1..self.through),
            ShadowProvider::Codex => facts
                .open_turn()
                .flatten()
                .zip(facts.typing.activity)
                .is_some_and(|(turn, at)| stop_hook_matches(&source.path, nonce, turn, Some(at))),
        }
    }

    fn close_typing(&mut self) {
        self.display.turn.close();
        match &mut self.outcome {
            Outcome::Source { facts, .. } => facts.typing.turn.close(),
            Outcome::Tail(reader) => reader.facts.typing.turn.close(),
            _ => {}
        }
        self.revision += 1;
    }

    pub fn compact_ends(&self) -> Vec<(u64, chrono::DateTime<chrono::Utc>, &'static str)> {
        self.facts()
            .map(|facts| facts.compact_ends.clone())
            .unwrap_or_default()
    }
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            display: Display::default(),
            key: None,
            generation: 0,
            revision: 0,
            outcome: Outcome::Rebuilding,
            notice: NoticeObservation::legacy("not_observed", ""),
            through: 0,
            grew_at: Instant::now(),
            restart_version: 0,
            released: None,
            #[cfg(unix)]
            osc: None,
        }
    }
}

pub(in crate::services::chat) type Job = Box<dyn FnOnce() + Send>;

pub trait Ports: Send + Sync + 'static {
    fn binding_seq(&self, channel: u64) -> Result<u64, String>;
    fn binding_events(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> Result<Vec<BindingEvent>, String>;
    #[cfg(all(unix, any(test, feature = "test-support")))]
    fn session_present(&self, session: &str) -> bool;
    fn final_ready(&self, session: &str) -> bool;
    fn claude_busy(&self, session: &str) -> claude_activity::Busy;
    fn liveness(&self, provider: ShadowProvider, channel: u64, session: &str) -> SessionLiveness;
    fn spawn(&self, job: Job) -> bool;
    fn restart_version(&self, _channel: u64) -> u64 {
        0
    }
    fn restart_ends(
        &self,
        _channel: u64,
    ) -> Result<Vec<crate::services::tui_o::store::restart_end::RestartEnd>, String> {
        Ok(Vec::new())
    }
}

pub static WATCHES: LazyLock<Mutex<HashMap<u64, Arc<Mutex<Watch>>>>> =
    LazyLock::new(Default::default);

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(any(test, feature = "test-support"))]
fn supersede_unstamped(watch: &Mutex<Watch>) {
    lock(watch).revision += 1;
}

pub async fn activity_now(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Observed {
    let _effect = effect_reads::begin(channel.get());
    reading_now(shared, provider, channel).await.observed
}

pub async fn external_turn_hold(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Option<ExternalHold> {
    if !crate::services::tui_o::turn_mode::transcript_turns(channel_id.get()) {
        return None;
    }
    match activity_now(shared, provider, channel_id).await.activity {
        Activity::Idle => None,
        Activity::Busy => Some(ExternalHold::Busy),
        Activity::Unknown => Some(ExternalHold::Unknown),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    typing: Option<(uuid::Uuid, u64)>,
    pub key: Key,
    pub generation: u64,
    pub revision: u64,
    activity: Option<crate::services::claude_tui::activity::Snapshot>,
    released: Option<operator_boundary::Boundary>,
    #[cfg(unix)]
    osc: Option<Arc<HostReading>>,
    pub source: Option<String>,
    notice: NoticeObservation,
    closed: Result<ClosedBoundary, NoBoundary>,
}

mod closed_boundary;
pub use closed_boundary::{ClosedBoundary, NoBoundary};

pub struct Reading {
    pub observed: Observed,
    notice: NoticeObservation,
    pub stamp: Option<Stamp>,
    pub watch: Option<Arc<Mutex<Watch>>>,
    #[cfg(unix)]
    pub unbound: Option<unbound::live::Stamp>,
}

impl Reading {
    pub fn notice_observation(&self) -> NoticeObservation {
        self.notice.clone()
    }

    pub fn bound(
        observed: Observed,
        stamp: Option<Stamp>,
        watch: Option<Arc<Mutex<Watch>>>,
        label: Option<&str>,
    ) -> Self {
        let notice = stamp
            .as_ref()
            .map(|s| s.notice.clone())
            .unwrap_or_else(|| NoticeObservation::bound(observed.reason, label));
        Self {
            observed,
            notice,
            stamp,
            watch,
            #[cfg(unix)]
            unbound: None,
        }
    }

    pub(super) fn typing(&self, previous: Option<(uuid::Uuid, u64)>) -> Option<(uuid::Uuid, u64)> {
        if let Some(stamp) = &self.stamp {
            return stamp.typing;
        }
        #[cfg(unix)]
        if self.unbound.as_ref().is_some_and(|s| s.snapshot.is_some())
            && self.observed.reason != "session_probe_failed"
        {
            return None;
        }
        previous
    }

    pub fn session(&self) -> Option<&str> {
        self.stamp.as_ref().map(|stamp| stamp.key.session.as_str())
    }

    pub fn closed_boundary(&self) -> Result<&ClosedBoundary, NoBoundary> {
        let stamp = self
            .stamp
            .as_ref()
            .ok_or(NoBoundary::because("unstamped"))?;
        stamp.closed.as_ref().map_err(|no| *no)
    }

    pub fn source(&self) -> Option<&str> {
        self.stamp
            .as_ref()
            .and_then(|stamp| stamp.source.as_deref())
    }

    pub async fn publish_if_current<R>(&self, publish: impl FnOnce() -> R) -> Option<R> {
        #[cfg(unix)]
        if let (Some(stamp), Some(watch)) = (&self.unbound, &self.watch) {
            return stamp.publish(watch, publish).await;
        }
        let (Some(stamp), Some(watch)) = (&self.stamp, &self.watch) else {
            return Some(publish());
        };
        #[cfg(unix)]
        if let Some(host) = &stamp.osc
            && !host.current(&stamp.key, &stamp.notice)
        {
            return None;
        }
        if !stamp.notice.current() {
            return None;
        }
        let guard = lock(watch);
        let current = guard.key.as_ref() == Some(&stamp.key)
            && (guard.generation, guard.revision) == (stamp.generation, stamp.revision)
            && claude_activity::publication_current(&stamp.activity)
            && stamp
                .released
                .as_ref()
                .is_none_or(operator_boundary::Boundary::current);
        #[cfg(unix)]
        let current = current && (stamp.osc.is_none() || guard.osc == stamp.osc);
        if !current {
            return None;
        }
        #[cfg(unix)]
        if let Some(host) = &stamp.osc {
            choice_window::note(stamp.key.channel, host, guard.facts());
        }
        Some(publish())
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Reading {
    #[cfg(unix)]
    pub async fn supervised_for_tests(shared: &Arc<SharedData>, channel: ChannelId) -> Self {
        let quiet = unbound::live::Quiet::new(None);
        let tick = Some((&quiet, tokio::time::Instant::now()));
        reading_now_supervised(shared, &shared.provider, channel, tick).await
    }

    pub fn unwatched_for_tests(
        observed: Observed,
        session: Option<&str>,
        source: Option<&str>,
    ) -> Self {
        let stamp = session.map(|session| Stamp {
            typing: (observed.activity == Activity::Busy).then_some((uuid::Uuid::nil(), 1)),
            key: Key {
                channel: 0,
                provider: ShadowProvider::Claude,
                session: session.into(),
                seq: 0,
            },
            generation: 0,
            revision: 0,
            activity: None,
            released: None,
            #[cfg(unix)]
            osc: None,
            source: source.map(str::to_string),
            notice: NoticeObservation::legacy(observed.reason, session),
            closed: Err(NoBoundary::because("unread")),
        });
        let mut reading = Self::bound(observed, stamp, None, session);
        reading.notice = NoticeObservation::legacy(observed.reason, session.unwrap_or_default());
        reading
    }

    pub(in crate::services::chat) fn overtaken_for_tests(observed: Observed) -> Self {
        let key = Key {
            channel: 0,
            provider: ShadowProvider::Claude,
            session: "overtaken".into(),
            seq: 1,
        };
        let watch = Watch {
            key: Some(key.clone()),
            generation: 1,
            revision: 1,
            ..Watch::default()
        };
        let stamp = Stamp {
            typing: None,
            key,
            generation: 1,
            revision: 0,
            activity: None,
            released: None,
            #[cfg(unix)]
            osc: None,
            source: None,
            notice: NoticeObservation::legacy(observed.reason, "overtaken"),
            closed: Err(NoBoundary::because("unread")),
        };
        Self::bound(
            observed,
            Some(stamp),
            Some(Arc::new(Mutex::new(watch))),
            None,
        )
    }
}

pub(in crate::services::chat) type Answer = (Observed, Option<Stamp>);

fn at(guard: &Watch, answer: Observed) -> Answer {
    let source = guard
        .facts()
        .map(|facts| facts.binding().source.path.display().to_string());
    let stamp = guard.key.clone().map(|key| Stamp {
        typing: guard.typing(),
        key,
        generation: guard.generation,
        revision: guard.revision,
        activity: None,
        released: None,
        #[cfg(unix)]
        osc: None,
        source,
        notice: guard.notice.clone().observed(answer),
        closed: closed_boundary::closed_boundary(guard, answer),
    });
    let answer = (answer, stamp);
    if matches!(guard.outcome, Outcome::Rebuilding) {
        progress(answer)
    } else {
        answer
    }
}

#[cfg(unix)]
pub(super) fn source_busy(
    provider: &ProviderKind,
    channel: u64,
    tmux: &str,
    binding: &crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
    #[cfg(any(test, feature = "test-support"))] root: Option<std::path::PathBuf>,
) -> Option<bool> {
    let shadow = match provider {
        ProviderKind::Claude => ShadowProvider::Claude,
        ProviderKind::Codex => ShadowProvider::Codex,
        _ => return None,
    };
    with_tmux_source_authority(tmux, |authority| {
        let current = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session_under_source_authority(authority)?;
        if (
            current.runtime_kind,
            &current.session_id,
            &current.output_path,
        ) != (
            binding.runtime_kind,
            &binding.session_id,
            &binding.output_path,
        ) {
            return None;
        }
        let ports = LivePorts {
            #[cfg(any(test, feature = "test-support"))]
            root,
        };
        let seq = ports.binding_seq(channel).ok()?;
        let watch = lock(&WATCHES).get(&channel)?.clone();
        #[cfg(any(test, feature = "test-support"))]
        if !claude_activity::busy_source_permitted() {
            return None;
        }
        let guard = lock(&watch);
        let key = guard.key.as_ref()?;
        if key.channel != channel
            || key.provider != shadow
            || key.session != tmux
            || key.seq != seq
            || !guard.notice.current()
        {
            return None;
        }
        let source = &guard.facts()?.binding().source;
        if binding.session_id.as_deref() != Some(source.session_id.as_str())
            || std::path::Path::new(&binding.output_path) != source.path
            || crate::services::tui_o::shadow::binding_reader::source_id_for(
                &source.session_id,
                &source.path,
            )
            .ok()
            .as_ref()
                != Some(source)
        {
            return None;
        }
        Some(
            !effort_restart::closed_at_eof(&guard)
                && crate::services::tui_turn_state::observe_provider_jsonl_turn_state(
                    provider,
                    std::path::Path::new(&binding.output_path),
                )
                .is_busy(),
        )
    })
}

pub async fn reading_now(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Reading {
    reading_now_supervised(shared, provider, channel, None).await
}
#[cfg(unix)]
pub type Supervised<'a> = Option<(&'a unbound::live::Quiet, tokio::time::Instant)>;
#[cfg(not(unix))]
pub type Supervised<'a> = Option<&'a ()>;
pub(super) async fn reading_now_supervised(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    quiet: Supervised<'_>,
) -> Reading {
    let label = crate::logging::pg_census::PRESENCE_READER
        .try_with(|&name| name)
        .unwrap_or("turn_presence.read");
    Box::pin(read_now(shared, provider, channel, quiet))
        .instrument(crate::logging::pg_census::path(label))
        .await
}
async fn read_now(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    _quiet: Supervised<'_>,
) -> Reading {
    initialize_tail();
    let unstamped = |observed| Reading::bound(observed, None, None, None);
    let shadow = match provider {
        ProviderKind::Claude => ShadowProvider::Claude,
        ProviderKind::Codex => ShadowProvider::Codex,
        _ => return unstamped(observed(Activity::Unknown, "provider_unsupported")),
    };
    #[cfg(unix)]
    let tick = _quiet.map_or_else(Instant::now, |(_, now)| now.into_std());
    #[cfg(unix)]
    use crate::services::claude_tui::busy_inject::Screen;
    #[cfg(unix)]
    let observe = async |nonce: &str, screen: Option<Screen>| {
        let Some(mailbox) = shared.mailbox_peek(channel) else {
            return Some(false);
        };
        let nonce = nonce.to_owned();
        let now = crate::services::chat::queue::input_owner::drive::wall_ms(channel.get());
        let observed = mailbox
            .v2_request(move |slot| {
                let Some(owner) = slot else {
                    return Ok((false, false));
                };
                let wake = match screen {
                    Some(screen) => owner.observe_first_screen(&nonce, screen)?,
                    None => false,
                };
                Ok((wake, owner.missing_start(now) == Some(nonce.as_str())))
            })
            .await;
        match observed {
            Ok((wake, missing_start)) => {
                if wake {
                    shared.owner_wake(channel);
                }
                Some(missing_start)
            }
            Err(error) => {
                tracing::warn!(%channel, %error, "first screen observation not recorded");
                None
            }
        }
    };
    #[cfg(unix)]
    let mut awaiting_start = None;
    #[cfg(unix)]
    let (bound, admitted) = match _quiet {
        Some((quiet, now)) => {
            let mut run = quiet.hosted_view(shared, provider, channel, now).await;
            if let Some(pending) = run.take_if(|run| run.record.state == HostedState::Pending) {
                if let Ok(read) =
                    tokio::task::spawn_blocking(move || HostReading::read(pending, tick)).await
                    && reattach_route_for(channel.get(), provider.as_str()).as_ref()
                        == Some(&read.route)
                {
                    if read.first_screen && *provider == ProviderKind::Claude {
                        match (read.liveness, read.status.as_ref().map(|s| s.state)) {
                            (SessionLiveness::Missing, _) => {
                                choice_window::note(channel.get(), &read, None);
                                let _ = observe(&read.nonce, Some(Screen::Gone)).await;
                            }
                            (SessionLiveness::ProbeFailed, _) => {}
                            (_, Some(Osc7501State::Blocked)) => {
                                match observe(&read.nonce, Some(Screen::Blocked)).await {
                                    Some(true) => awaiting_start = Some(read),
                                    Some(false) => choice_window::note(channel.get(), &read, None),
                                    None => {}
                                }
                            }
                            _ => awaiting_start = Some(read),
                        }
                    } else {
                        choice_window::note(channel.get(), &read, None);
                    }
                }
            } else if let Some(bound) = &run {
                if *provider == ProviderKind::Claude {
                    let _ = observe(&bound.record.execution_nonce, Some(Screen::Ready)).await;
                }
            } else {
                choice_window::forget(channel.get(), &shared.token_hash, provider.as_str());
            }
            (
                run.as_ref().map(|r| r.record.owner.logical_key.clone()),
                run,
            )
        }
        None => (admitted_session(shared, provider, channel).await, None),
    };
    #[cfg(not(unix))]
    let bound = admitted_session(shared, provider, channel).await;
    #[cfg(unix)]
    if bound.is_some() {
        unbound::hold_leaf::rearm(channel.get());
    }
    let target = match bound {
        Some(session) => Target::Bound(session),
        None => {
            let watch = lock(&WATCHES).entry(channel.get()).or_default().clone();
            #[cfg(unix)]
            {
                let read = unbound::live::read(shared, provider, channel, watch.clone());
                let (observed, stamp) = Box::pin(read).await;
                if _quiet.is_some()
                    && *provider == ProviderKind::Claude
                    && observed.reason != "superseded"
                {
                    let signal = stamp
                        .snapshot
                        .as_ref()
                        .and_then(|s| s.first_screen_signal());
                    if let Some(read) = awaiting_start {
                        let status = signal
                            .filter(|(nonce, _)| *nonce == read.nonce)
                            .map(|(_, s)| s);
                        match observe(&read.nonce, status).await {
                            Some(true)
                                if stamp
                                    .snapshot
                                    .as_ref()
                                    .is_some_and(|s| s.pending_start(&read.nonce)) =>
                            {
                                choice_window::starting(channel.get(), &read)
                            }
                            Some(false) if status.is_some() => {
                                choice_window::clear(channel.get(), &read.nonce)
                            }
                            Some(false) => choice_window::note(channel.get(), &read, None),
                            Some(true) | None => {}
                        }
                    } else if let Some((nonce, Screen::Gone)) = signal {
                        let _ = observe(nonce, Some(Screen::Gone)).await;
                    }
                }
                return Reading {
                    observed,
                    notice: stamp.notice.clone(),
                    stamp: None,
                    watch: Some(watch),
                    unbound: Some(stamp),
                };
            }
            #[cfg(not(unix))]
            {
                let mut guard = lock(&watch);
                guard.key = None;
                guard.outcome = Outcome::Rebuilding;
                guard.generation += 1;
                guard.revision += 1;
                drop(guard);
                return unstamped(observed(Activity::Unknown, "session_probe_failed"));
            }
        }
    };
    let label = match &target {
        Target::Bound(label) => label.clone(),
        #[cfg(all(unix, any(test, feature = "test-support")))]
        Target::Unbound(label) => label.clone().unwrap_or_default(),
    };
    let watch = lock(&WATCHES).entry(channel.get()).or_default().clone();
    let ports: Arc<dyn Ports> = Arc::new(LivePorts {
        #[cfg(any(test, feature = "test-support"))]
        root: crate::services::tui_prompt_dedupe::binding_events::test_root(),
    });
    let held = watch.clone();
    let judged = tokio::task::spawn_blocking(move || {
        #[cfg(all(unix, any(test, feature = "test-support")))]
        crate::services::tui_o::shadow::capture::io_trace::take();
        let answer = judge(&held, &ports, shadow, channel.get(), target);
        #[cfg(unix)]
        let answer = HostReading::observe(&held, admitted, answer, tick);
        #[cfg(all(unix, any(test, feature = "test-support")))]
        observation_hook_test_support::record_io(
            channel.get(),
            "effect",
            crate::services::tui_o::shadow::capture::io_trace::take(),
        );
        answer
    });
    match judged.await {
        Ok((observed, stamp)) => Reading::bound(observed, stamp, Some(watch), Some(&label)),
        Err(_) => unstamped(observed(Activity::Unknown, "probe_failed")),
    }
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
struct HostReading {
    first_screen: bool,
    route: ReattachRoute,
    nonce: String,
    turn: Option<u64>,
    working_from: Option<(u64, u64)>,
    owner: crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    location: Option<crate::db::dispatched_sessions::hosted_execution::HostedLocation>,
    status: Option<Osc7501Record>,
    menu: Result<Option<choice_window::WindowQuestion>, HostError>,
    liveness: SessionLiveness,
}

#[cfg(unix)]
impl HostReading {
    fn current(&self, key: &Key, notice: &NoticeObservation) -> bool {
        reattach_route_for(
            key.channel,
            match key.provider {
                ShadowProvider::Claude => "claude",
                ShadowProvider::Codex => "codex",
            },
        )
        .as_ref()
            == Some(&self.route)
            && !matches!(&notice.identity, notice_identity::ExecutionIdentity::Nonce(n) if n != &self.nonce)
            && crate::services::tui_prompt_dedupe::hosted_listing(&key.session)
                .is_some_and(|(nonce, admitted)| admitted && nonce == self.nonce)
            && !crate::services::session_host::execution_closing(&self.nonce)
    }

    fn read(
        unbound::hosted_bound::View { record, route }: unbound::hosted_bound::View,
        tick: Instant,
    ) -> Self {
        use HostStatusObservation::*;
        use SessionLiveness::*;
        let read = |core: &CoreExecution| match core.observed_status(tick) {
            Reported(status) => (Some(status), Alive),
            Exited => (None, Missing),
            Unavailable(_) => (None, ProbeFailed),
            Silent | Unsupported => (None, Unknown),
        };
        let core = CoreExecution::of(&record);
        let (status, liveness) = core.as_ref().map_or((None, Unknown), read);
        let menu = match (&core, &status) {
            (Some(core), Some(s))
                if record.state == HostedState::Bound
                    && record.external().is_none()
                    && matches!(record.owner.provider.as_str(), "claude" | "codex")
                    && !permission_open(core.execution_nonce()) =>
            {
                choice_window::screen_question(&record.owner.provider, core, s)
            }
            _ => Ok(None),
        };
        Self {
            menu,
            first_screen: record.state == HostedState::Pending
                && (record.owner.provider == "claude"
                    || status
                        .as_ref()
                        .is_some_and(|r| r.status_id.as_deref() == Some("startup/trust"))),
            nonce: record.execution_nonce,
            route,
            turn: status.as_ref().and_then(|r| r.turn),
            working_from: None,
            owner: record.owner,
            location: record.location,
            status,
            liveness,
        }
    }

    fn observe(
        watch: &Mutex<Watch>,
        run: Option<unbound::hosted_bound::View>,
        mut answer: Answer,
        tick: Instant,
    ) -> Answer {
        use BlockedKind::{Auth, Permission, Question};
        use Osc7501State::*;
        let (Some(run), Some(stamp)) = (run, &mut answer.1) else {
            return answer;
        };
        let mut next = Self::read(run, tick);
        let mut guard = lock(watch);
        let previous = guard.osc.as_ref().filter(|last| last.nonce == next.nonce);
        let last = previous.and_then(|last| last.turn);
        next.turn = next.turn.or(last);
        let same_work = last == next.turn
            || next.status.as_ref().is_some_and(|s| s.state == Blocked)
                && last.and_then(|turn| turn.checked_add(1)) == next.turn;
        let baseline = previous
            .and_then(|prior| prior.working_from)
            .filter(|(generation, _)| same_work && *generation == guard.generation);
        let known = answer.0.activity != Activity::Unknown;
        next.working_from = match next.status.as_ref() {
            Some(status) if status.rests() => known.then_some((guard.generation, guard.through)),
            Some(_) if known && baseline.is_none() => guard.facts().map(|facts| {
                let prior = previous.and_then(|p| p.status.as_ref());
                let began = prior.is_some_and(|s| s.rests() || !same_work);
                let closed = facts.last_closed_range().filter(|_| began);
                (guard.generation, closed.map_or(0, |(_, end)| end))
            }),
            _ => baseline,
        };
        let next = Arc::new(next);
        let status = next.status.as_ref();
        stamp.osc = Some(next.clone());
        if guard.key.as_ref() != Some(&stamp.key)
            || (guard.generation, guard.revision) != (stamp.generation, stamp.revision)
            || status.is_some_and(|r| r.older_than(last))
        {
            return answer;
        }
        let before = stamp.typing;
        let fallback = matches!(guard.outcome, Outcome::NoSource | Outcome::Pending);
        if !stamp.notice.progress && (guard.facts().is_some() || fallback) {
            let rest = status.is_some_and(|s| s.rests());
            let stale = status
                .and_then(|s| s.reported_at)
                .zip(guard.facts().and_then(|f| f.typing.started))
                .is_some_and(|(at, start)| at < start);
            if (rest && !guard.display.rest_settled && !stale) || guard.typing_stopped(&next.nonce)
            {
                guard.close_typing();
            } else if fallback
                && guard.display.rest_settled
                && previous
                    .and_then(|p| p.status.as_ref())
                    .is_some_and(|s| s.rests())
                && status.is_some_and(|s| s.state == Working)
            {
                guard.display.turn.resume();
            }
            if status.is_some() {
                guard.display.rest_settled = rest;
            }
            stamp.typing = guard.typing();
        }
        if next.liveness == SessionLiveness::Missing {
            stamp.typing = None;
        }
        if guard.osc != stamp.osc || stamp.typing != before {
            guard.osc = Some(next.clone());
            guard.revision += 1;
        }
        stamp.revision = guard.revision;
        if let Some(status) = status {
            let closed = stamp.closed.as_ref().ok().and_then(|end| end.range);
            let unproven = match next.working_from {
                Some((_, from)) => closed.is_some_and(|((open, _), _)| open >= from),
                None => answer.0.reason == "catching_up",
            };
            answer.0 = match (status.state, status.kind) {
                (Working, _) if unproven => answer.0,
                (Working, _) => observed(Activity::Busy, "osc_working"),
                (Blocked, Some(Permission)) => observed(Activity::Busy, "osc_permission"),
                (Blocked, Some(Question)) => observed(Activity::Busy, "osc_question"),
                (Blocked, Some(Auth)) => observed(Activity::Busy, "osc_auth"),
                (Blocked, None) => observed(Activity::Busy, "osc_blocked"),
                (Idle, _) => observed(Activity::Idle, "osc_idle"),
                (Done, _) => observed(Activity::Idle, "osc_done"),
                (Error, _) => observed(Activity::Idle, "osc_error"),
            };
            stamp.notice.reason = answer.0.reason;
        }
        if matches!(answer.0.reason, "closed" | "osc_idle" | "osc_done")
            && next.liveness != SessionLiveness::Missing
            && guard
                .facts()
                .is_some_and(|facts| facts.question_pending.is_some())
        {
            answer.0.reason = "osc_question";
            stamp.notice.reason = answer.0.reason;
        }
        answer
    }
}

pub fn judge(
    watch: &Arc<Mutex<Watch>>,
    ports: &Arc<dyn Ports>,
    provider: ShadowProvider,
    channel: u64,
    target: Target,
) -> Answer {
    judge_with_policy(watch, ports, provider, channel, target, false)
}

fn judge_with_policy(
    watch: &Arc<Mutex<Watch>>,
    ports: &Arc<dyn Ports>,
    provider: ShadowProvider,
    channel: u64,
    target: Target,
    strict: bool,
) -> Answer {
    let session = match target {
        Target::Bound(session) => session,
        #[cfg(all(unix, any(test, feature = "test-support")))]
        Target::Unbound(Some(session)) if ports.session_present(&session) => {
            return (observed(Activity::Unknown, "watcher_unbound"), None);
        }
        #[cfg(all(unix, any(test, feature = "test-support")))]
        Target::Unbound(_) => {
            return (
                observed(Activity::Unknown, "session_identity_unresolved"),
                None,
            );
        }
    };
    let seq = match ports.binding_seq(channel) {
        Ok(seq) => seq,
        Err(_) => return (observed(Activity::Unknown, "binding_unreadable"), None),
    };
    let key = Key {
        channel,
        provider,
        session,
        seq,
    };
    let notice = NoticeObservation::bound("not_observed", Some(&key.session));
    let mut guard = lock(watch);
    guard.notice = notice;
    let retry =
        matches!(guard.outcome, Outcome::Unreadable { retry_at } if Instant::now() >= retry_at);
    let restart_changed = effort_restart::version_changed(&mut guard, ports.as_ref(), channel);
    if guard.key.as_ref() != Some(&key) {
        guard.display = Display {
            scope: uuid::Uuid::new_v4(),
            ..Default::default()
        };
    }
    if guard.key.as_ref() != Some(&key) || retry || restart_changed {
        guard.key = Some(key.clone());
        return rebuild(watch, guard, ports, channel, key, None);
    }
    let stored = |reason| observed(Activity::Unknown, reason);
    let (polled, from_start, allows_idle) = match &mut guard.outcome {
        Outcome::Rebuilding => return at(&guard, stored("catching_up")),
        Outcome::NoSource => {
            return ask_pane(watch, guard, &key, strict, || {
                no_turn_evidence(ports.as_ref(), &key)
            });
        }
        Outcome::Pending => return at(&guard, stored("binding_pending")),
        Outcome::Unreadable { .. } => return at(&guard, stored("binding_unreadable")),
        Outcome::Halted => return at(&guard, stored("facts_halted")),
        Outcome::TooLarge => return at(&guard, stored("transcript_too_large")),
        Outcome::Source { facts, from_start } => {
            let result = facts.poll(CHUNK_BUDGET).map(|fact| {
                (
                    fact,
                    facts.caught_up().unwrap_or(false),
                    (facts.awaiting_boundary(), facts.saw_turn_evidence()),
                )
            });
            (result, *from_start, true)
        }
        Outcome::Tail(reader) => {
            let result = reader.poll_installed().map(|fact| {
                (
                    fact,
                    reader.facts.caught_up().unwrap_or(false),
                    (
                        reader.facts.awaiting_boundary(),
                        reader.facts.saw_turn_evidence(),
                    ),
                )
            });
            let proof = result
                .as_ref()
                .is_ok_and(|(fact, caught, _)| reader.allows_idle(fact, *caught));
            (result, false, proof)
        }
    };
    let (fact, caught_up, (awaiting, evidence)) = match polled {
        Ok(polled) => polled,
        Err(_) => {
            let resume = match std::mem::replace(&mut guard.outcome, Outcome::Halted) {
                Outcome::Source { facts, .. } => facts
                    .resume_point()
                    .cloned()
                    .map(|resume| Reload::Full(facts.binding().clone(), resume)),
                Outcome::Tail(reader) if reader.facts.resume_point().is_some() => {
                    Some(Reload::Tail(reader))
                }
                _ => None,
            };
            if let Some(resume) = resume {
                let (_, mut stamp) = rebuild(watch, guard, ports, channel, key, Some(resume));
                if let Some(stamp) = &mut stamp {
                    stamp.notice.reason = "facts_resumed";
                }
                return (observed(Activity::Unknown, "facts_resumed"), stamp);
            }
            guard.revision += 1;
            return at(&guard, observed(Activity::Unknown, "facts_halted"));
        }
    };
    let advanced = fact.through > guard.through;
    if advanced {
        (guard.through, guard.grew_at) = (fact.through, Instant::now());
    }
    if advanced || !caught_up {
        guard.revision += 1;
    }
    if !caught_up {
        return progress(at(&guard, observed(Activity::Unknown, "catching_up")));
    }
    if effort_restart::needs_refresh(&guard) {
        let outcome = std::mem::replace(&mut guard.outcome, Outcome::Rebuilding);
        return rebuild(
            watch,
            guard,
            ports,
            channel,
            key,
            Some(Reload::Proof(outcome)),
        );
    }
    if let Some(facts) = guard.facts() {
        guard.display.turn = facts.typing.turn.with_closures(guard.display.turn);
    }
    if let notice_identity::ExecutionIdentity::Nonce(nonce) = &guard.notice.identity
        && guard.typing_stopped(nonce)
    {
        guard.close_typing();
    }
    if let Some(boundary) = operator_boundary::released(&guard, &fact) {
        return operator_boundary::observe(watch, guard, &key, strict, ports.as_ref(), boundary);
    }
    match fact.state {
        TurnState::Idle if effort_restart::closed(&guard) => {
            at(&guard, observed(Activity::Idle, "effort_restart_ended"))
        }
        TurnState::Idle if allows_idle => at(&guard, observed(Activity::Idle, "closed")),
        TurnState::Idle => at(&guard, observed(Activity::Unknown, "no_turn_boundary")),
        TurnState::Open { .. } if fact.local => at(&guard, observed(Activity::Idle, "local_only")),
        TurnState::Open { .. } if guard.grew_at.elapsed() < STALE_OPEN_AFTER => {
            at(&guard, observed(Activity::Busy, "open"))
        }
        TurnState::Open { .. } if provider == ShadowProvider::Claude => {
            claude_activity::supplement(watch, guard, &key, strict, &fact, || {
                ports.claude_busy(&key.session)
            })
        }
        TurnState::Open { .. } => at(&guard, observed(Activity::Unknown, "open_without_progress")),
        TurnState::Unknown if awaiting => at(&guard, observed(Activity::Unknown, "facts_resumed")),
        TurnState::Unknown if from_start && !evidence => {
            ask_pane(watch, guard, &key, strict, || {
                no_turn_evidence(ports.as_ref(), &key)
            })
        }
        TurnState::Unknown => at(&guard, observed(Activity::Unknown, "no_turn_boundary")),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::chat) fn judge_presence(
    watch: &Arc<Mutex<Watch>>,
    ports: &Arc<dyn Ports>,
    provider: ShadowProvider,
    channel: u64,
    target: Target,
) -> Answer {
    let (answer, stamp) = judge_with_policy(watch, ports, provider, channel, target, true);
    let Some(stamp) = stamp else {
        supersede_unstamped(watch);
        return (answer, None);
    };
    if answer.activity == Activity::Unknown {
        let mut guard = lock(watch);
        if guard.key.as_ref() == Some(&stamp.key)
            && (guard.generation, guard.revision) == (stamp.generation, stamp.revision)
        {
            guard.revision += 1;
            let mut fresh = at(&guard, answer);
            if let Some(fresh) = &mut fresh.1 {
                fresh.notice = stamp.notice;
            }
            return fresh;
        }
        return (observed(Activity::Unknown, "superseded"), Some(stamp));
    }
    let liveness = ports.liveness(provider, channel, &stamp.key.session);
    let mut guard = lock(watch);
    if guard.key.as_ref() != Some(&stamp.key)
        || (guard.generation, guard.revision) != (stamp.generation, stamp.revision)
    {
        return (observed(Activity::Unknown, "superseded"), Some(stamp));
    }
    let answer = match liveness {
        SessionLiveness::Alive => answer,
        SessionLiveness::Missing => observed(Activity::Unknown, "host_dead"),
        SessionLiveness::ProbeFailed => observed(Activity::Unknown, "host_probe_failed"),
        SessionLiveness::Unknown => observed(Activity::Unknown, "host_unobservable"),
    };
    if liveness != SessionLiveness::Alive {
        guard.revision += 1;
        return at(&guard, answer);
    }
    (answer, Some(stamp))
}

fn ask_pane(
    watch: &Mutex<Watch>,
    guard: MutexGuard<'_, Watch>,
    key: &Key,
    strict: bool,
    ask: impl FnOnce() -> Observed,
) -> Answer {
    let read = (guard.generation, guard.revision);
    let original = strict.then(|| at(&guard, observed(Activity::Unknown, "superseded")));
    drop(guard);
    let answer = ask();
    let guard = lock(watch);
    match guard.key.as_ref() == Some(key) && (guard.generation, guard.revision) == read {
        true => at(&guard, answer),
        false => original.unwrap_or_else(|| at(&guard, observed(Activity::Unknown, "superseded"))),
    }
}

fn no_turn_evidence(ports: &dyn Ports, key: &Key) -> Observed {
    match key.provider == ShadowProvider::Claude && ports.final_ready(&key.session) {
        true => observed(Activity::Idle, "no_turn_evidence_ready"),
        false => observed(Activity::Unknown, "no_turn_evidence"),
    }
}

enum Reload {
    Proof(Outcome),
    Full(SourceBinding, Resume),
    Tail(Box<tail::TailReader>),
}

fn rebuild(
    watch: &Arc<Mutex<Watch>>,
    mut guard: MutexGuard<'_, Watch>,
    ports: &Arc<dyn Ports>,
    channel: u64,
    key: Key,
    resume: Option<Reload>,
) -> Answer {
    guard.generation += 1;
    guard.outcome = Outcome::Rebuilding;
    let generation = guard.generation;
    let answer = at(&guard, observed(Activity::Unknown, "catching_up"));
    drop(guard);
    let (worker, worker_ports, failed) = (watch.clone(), ports.clone(), key.clone());
    let spawned = ports.spawn(Box::new(move || {
        #[cfg(all(unix, any(test, feature = "test-support")))]
        let stage = if resume.is_some() {
            "resume"
        } else {
            "initial"
        };
        #[cfg(all(unix, any(test, feature = "test-support")))]
        crate::services::tui_o::shadow::capture::io_trace::take();
        let (outcome, grown) = match resume {
            Some(Reload::Proof(outcome)) => effort_restart::refresh(outcome, worker_ports.as_ref(), &key),
            Some(Reload::Full(binding, resume)) => {
                read_from(InputFacts::resume(binding, &resume), false, worker_ports.as_ref(), &key)
            }
            Some(Reload::Tail(mut reader)) => match reader.resume() {
                Ok(()) => read_tail(*reader, &key, worker_ports.as_ref()),
                Err(_) => (Outcome::Halted, None),
            },
            None => locate(worker_ports.as_ref(), channel, &key),
        };
        if let Outcome::Source { facts, .. } = &outcome {
            tracing::debug!(source = %facts.binding().source.path.display(), channel_id = channel, seq = key.seq,
                mode = "full", start = 0, through = facts.observation_progress().0,
                size = ?facts.source_len(), "activity rebuild complete");
        }
        #[cfg(all(unix, any(test, feature = "test-support")))]
        observation_hook_test_support::record_io(
            channel,
            stage,
            crate::services::tui_o::shadow::capture::io_trace::take(),
        );
        install(&worker, &key, generation, outcome, grown);
    }));
    if !spawned {
        install(
            watch,
            &failed,
            generation,
            effort_restart::unreadable(),
            None,
        );
    }
    answer
}

fn install(watch: &Mutex<Watch>, key: &Key, generation: u64, outcome: Outcome, grown: Grown) {
    let mut guard = lock(watch);
    if guard.key.as_ref() == Some(key) && guard.generation == generation {
        guard.outcome = outcome;
        if let Some((through, grew_at)) = grown {
            (guard.through, guard.grew_at) = (through, grew_at);
        }
    }
}

type Grown = Option<(u64, Instant)>;

fn locate(ports: &dyn Ports, channel: u64, key: &Key) -> (Outcome, Grown) {
    use effort_restart::unreadable;
    let Ok(events) = ports.binding_events(channel, key.provider) else {
        return (unreadable(), None);
    };
    let events: Vec<_> = events
        .into_iter()
        .filter(|event| event.tmux_session == key.session)
        .collect();
    let source = match logged(&events) {
        Ok((sources, _)) => sources.last().map(|source| (*source).clone()),
        Err(refused) if refused.hold == Hold::Binding => return (Outcome::Pending, None),
        Err(refused) if refused.hold == Hold::Final => return (Outcome::NoSource, None),
        Err(_) => None,
    };
    let Some(source) = source else {
        return (unreadable(), None);
    };
    let binding = SourceBinding {
        channel_id: channel,
        provider: key.provider,
        source,
    };
    match std::fs::metadata(&binding.source.path) {
        Err(_) => (unreadable(), None),
        Ok(meta) if meta.len() > tail::limits(channel).full => {
            if !tail::enabled() {
                return (Outcome::TooLarge, None);
            }
            match tail::TailReader::open(binding, tail::limits(channel)) {
                Ok(reader) => read_tail(reader, key, ports),
                Err(_) => (unreadable(), None),
            }
        }
        Ok(_) => match InputFacts::open(binding) {
            Ok(facts) => read_from(Ok(facts), true, ports, key),
            Err(_) => (unreadable(), None),
        },
    }
}

fn read_tail(mut reader: tail::TailReader, key: &Key, ports: &dyn Ports) -> (Outcome, Grown) {
    if effort_restart::install(&mut reader.facts, ports, key).is_err() {
        return (effort_restart::unreadable(), None);
    }
    let result = reader.bootstrap();
    let (start, end, remaining, bytes) = reader.diagnostics();
    tracing::debug!(source = %reader.facts.binding().source.path.display(), seq = key.seq, mode = "tail", start, end, remaining, forward_bytes = bytes, result = ?result, "activity rebuild");
    if result.is_err() {
        return (Outcome::Halted, None);
    }
    let through = reader.facts.observation_progress().0;
    let grown = native_input::modified_at(&reader.facts).map(|at| (through, at));
    (Outcome::Tail(Box::new(reader)), grown)
}

pub(super) fn initialize_tail() {
    let _ = tail::enabled();
}

fn read_from(
    facts: Result<InputFacts, String>,
    mut from_start: bool,
    ports: &dyn Ports,
    key: &Key,
) -> (Outcome, Grown) {
    let mut facts = match effort_restart::worker_facts(facts, ports, key) {
        Ok(facts) => facts,
        Err(outcome) => return (outcome, None),
    };
    let mut through = 0;
    loop {
        match facts.poll(WORKER_BUDGET) {
            Err(_) => {
                let Some(resume) = facts.resume_point().cloned() else {
                    return (Outcome::Halted, None);
                };
                match effort_restart::worker_facts(
                    InputFacts::resume(facts.binding().clone(), &resume),
                    ports,
                    key,
                ) {
                    Ok(next) => (facts, from_start, through) = (next, false, 0),
                    Err(outcome) => return (outcome, None),
                }
            }
            Ok(fact) if fact.through > through => through = fact.through,
            Ok(_) => break,
        }
        if facts.caught_up().unwrap_or(false) {
            break;
        }
    }
    let grown = native_input::modified_at(&facts).map(|at| (through, at));
    let facts = Box::new(facts);
    (Outcome::Source { facts, from_start }, grown)
}

#[derive(Default)]
pub struct LivePorts {
    #[cfg(any(test, feature = "test-support"))]
    pub root: Option<std::path::PathBuf>,
}

mod binding_scope;

pub fn observed_alive(provider: &str, channel: u64, session: &str) -> Option<bool> {
    let provider = ShadowProvider::parse(provider)?;
    match LivePorts::default().liveness(provider, channel, session) {
        SessionLiveness::Alive => Some(true),
        SessionLiveness::Missing => Some(false),
        SessionLiveness::Unknown | SessionLiveness::ProbeFailed => None,
    }
}

impl Ports for LivePorts {
    fn restart_version(&self, channel: u64) -> u64 {
        effort_restart::version(channel)
    }
    fn restart_ends(
        &self,
        channel: u64,
    ) -> Result<Vec<crate::services::tui_o::store::restart_end::RestartEnd>, String> {
        self.scoped(|| effort_restart::read(self, channel))
    }
    fn liveness(&self, _provider: ShadowProvider, _id: u64, _name: &str) -> SessionLiveness {
        #[cfg(unix)]
        let watch = lock(&WATCHES).get(&_id).cloned();
        #[cfg(unix)]
        if let Some(watch) = watch
            && let Ok(guard) = watch.try_lock()
            && let (Some(key), Some(host)) = (&guard.key, &guard.osc)
            && key.provider == _provider
            && key.session == _name
            && host.current(key, &guard.notice)
        {
            return host.liveness;
        }
        SessionLiveness::Unknown
    }
    fn binding_seq(&self, channel: u64) -> Result<u64, String> {
        use crate::services::tui_prompt_dedupe::binding_events::subscribe_binding_events;
        self.scoped(|| subscribe_binding_events(channel))
            .map(|seq| *seq.borrow())
            .map_err(|e| e.to_string())
    }

    fn binding_events(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> Result<Vec<BindingEvent>, String> {
        let log = ChannelBindingLog::new(channel, provider);
        self.scoped(|| log.binding_events_since(channel, 0))
    }

    #[cfg(all(unix, any(test, feature = "test-support")))]
    fn session_present(&self, _: &str) -> bool {
        true
    }

    fn final_ready(&self, session: &str) -> bool {
        #[cfg(all(unix, any(test, feature = "test-support")))]
        if observation_hook_test_support::pane_ready_for_tests(session) {
            return true;
        }
        self.scoped(|| claude_activity::ready(session))
    }

    fn claude_busy(&self, session: &str) -> claude_activity::Busy {
        self.scoped(|| claude_activity::busy(session))
    }

    fn spawn(&self, job: Job) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        let job: Job = {
            let ports = LivePorts {
                root: self.root.clone(),
            };
            Box::new(move || ports.scoped(job))
        };
        let spawned = std::thread::Builder::new()
            .name("turn-presence-rebuild".into())
            .spawn(job);
        if let Err(error) = &spawned {
            tracing::warn!(%error, "turn presence rebuild could not start");
        }
        spawned.is_ok()
    }
}

#[cfg(all(unix, any(test, feature = "test-support")))]
#[path = "activity_observation_hook_test_support.rs"]
pub mod observation_hook_test_support;

#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "activity_fixture_test_support.rs"]
pub mod tests;

#[cfg(all(test, unix))]
#[path = "activity_notice_tests.rs"]
mod notice_tests;

#[cfg(unix)]
pub mod choice_window;
pub mod effect_reads;
pub mod tail;
#[cfg(unix)]
pub mod unbound;

#[cfg(all(test, unix))]
#[path = "activity/effort_restart_baseline_tests.rs"]
mod effort_restart_baseline_tests;

#[cfg(all(test, unix))]
mod claude_activity_tests;

#[cfg(not(unix))]
pub async fn admitted_session(_: &SharedData, _: &ProviderKind, _: ChannelId) -> Option<String> {
    None
}

#[cfg(unix)]
pub async fn admitted_session(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<String> {
    choice_window::admitted_execution(shared, provider, channel, None)
        .await
        .map(|run| run.owner.logical_key)
}

#[cfg(not(unix))]
pub async fn admitted_sessions(
    _: &SharedData,
    _: &ProviderKind,
    _: &[ChannelId],
) -> HashMap<ChannelId, String> {
    HashMap::new()
}

#[cfg(unix)]
pub async fn admitted_sessions(
    shared: &SharedData,
    provider: &ProviderKind,
    channels: &[ChannelId],
) -> HashMap<ChannelId, String> {
    unbound::hosted_bound::read_admitted_names(shared, provider, channels).await
}

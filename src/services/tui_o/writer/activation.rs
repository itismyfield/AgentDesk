use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use chrono::Utc;
use sha2::{Digest, Sha256};

use super::adoption::logged;
use super::binding::BindingEvents;
use crate::services::session_host::surface_policy::VerifiedSurface;
use crate::services::tui_o::channel_policy::{Adoption, Candidate};
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::capture::same_file;
use crate::services::tui_o::store::{InitOrigin, InitSource, Initialized, OStore};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivationFacts {
    pub open_intake: i64,
    pub runner_sessions: i64,
    pub node_override: Option<String>,
}

impl ActivationFacts {
    pub(super) fn final_blocker(&self, candidate: &Candidate) -> Option<String> {
        self.node_blocker()
            .filter(|_| candidate.child_surface().is_none())
    }

    fn node_blocker(&self) -> Option<String> {
        if self.runner_sessions != 0 {
            return Some(format!("{} sessions on another node", self.runner_sessions));
        }
        self.node_override
            .as_ref()
            .map(|node| format!("node override to {node}"))
    }

    pub fn transient_blocker(&self) -> Option<String> {
        (self.open_intake != 0).then(|| format!("{} open intake rows", self.open_intake))
    }
}

static ACTIVATING: Mutex<()> = Mutex::new(());

pub fn activate<B: BindingEvents>(
    store: &OStore,
    channel: u64,
    facts: Result<ActivationFacts, String>,
    bindings: &B,
    local_custody: impl FnOnce() -> Result<bool, String>,
    candidate: &Candidate,
) -> Result<(), String> {
    let sources = || empty_sources(bindings, channel);
    activate_with(store, channel, facts, local_custody, candidate, sources)
}

pub fn activate_with(
    store: &OStore,
    channel: u64,
    facts: Result<ActivationFacts, String>,
    local_custody: impl FnOnce() -> Result<bool, String>,
    candidate: &Candidate,
    sources: impl FnOnce() -> Result<Vec<InitSource>, String>,
) -> Result<(), String> {
    let origin = InitOrigin::Fresh;
    let plan = || Ok((sources()?, None));
    activate_as(
        store,
        channel,
        facts,
        local_custody,
        candidate,
        plan,
        origin,
    )
}

pub(crate) fn activate_prelaunch(
    store: &OStore,
    channel: u64,
    (facts, queued_bodies): (ActivationFacts, i64),
    local: impl FnOnce() -> Result<bool, String>,
    candidate: &Candidate,
    settled: impl FnOnce() -> Result<(Vec<InitSource>, u64), String>,
) -> Result<(), String> {
    let plan = || match queued_bodies {
        0 => settled().map(|(sources, floor)| (sources, Some(floor))),
        queued => Err(format!("{queued} queued Legacy bodies")),
    };
    let origin = InitOrigin::Fresh;
    activate_as(store, channel, Ok(facts), local, candidate, plan, origin)
}

type Plan = (Vec<InitSource>, Option<u64>);

fn activate_as(
    store: &OStore,
    channel: u64,
    facts: Result<ActivationFacts, String>,
    local_custody: impl FnOnce() -> Result<bool, String>,
    candidate: &Candidate,
    plan: impl FnOnce() -> Result<Plan, String>,
    origin: InitOrigin,
) -> Result<(), String> {
    #[cfg(any(test, feature = "test-support"))]
    test_hook::run(channel, test_hook::Step::BeforeLock)?;
    let asked = Instant::now();
    let _serial = ACTIVATING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut adoption = candidate.lock();
    let locked = Instant::now();
    let mut spent = Spent::default();
    let result = adopt(
        &mut adoption,
        candidate,
        store,
        (channel, facts),
        local_custody,
        plan,
        (origin, &mut spent),
    );
    if !matches!(*adoption, Adoption::Pending | Adoption::Deferred) {
        candidate.settle_first();
    }
    tracing::info!(
        channel,
        adoption = ?*adoption,
        lock_wait_us = locked.duration_since(asked).as_micros() as u64,
        lock_held_us = locked.elapsed().as_micros() as u64,
        check_us = spent.check,
        write_us = spent.write,
        settle_us = spent.settle,
        "[tui_o] first activation decided the adoption"
    );
    result
}

#[cfg(any(test, feature = "test-support"))]
pub fn activate_codex_takeover(
    store: &OStore,
    channel: u64,
    facts: ActivationFacts,
    queued_bodies: i64,
    local_custody: impl FnOnce() -> Result<bool, String>,
    candidate: &Candidate,
    sources: impl FnOnce() -> Result<Vec<InitSource>, String>,
) -> Result<(), String> {
    activate_takeover(
        store,
        channel,
        (facts, queued_bodies),
        local_custody,
        candidate,
        sources,
        InitOrigin::LateCodexTakeover,
    )
}

pub(crate) fn activate_takeover(
    store: &OStore,
    channel: u64,
    (facts, queued_bodies): (ActivationFacts, i64),
    local_custody: impl FnOnce() -> Result<bool, String>,
    candidate: &Candidate,
    sources: impl FnOnce() -> Result<Vec<InitSource>, String>,
    origin: InitOrigin,
) -> Result<(), String> {
    let facts = ActivationFacts {
        open_intake: 0,
        ..facts
    };
    let plan = || match queued_bodies {
        0 => Ok((sources()?, None)),
        queued => Err(format!("{queued} queued Legacy bodies")),
    };
    activate_as(
        store,
        channel,
        Ok(facts),
        local_custody,
        candidate,
        plan,
        origin,
    )
}

#[derive(Default)]
struct Spent {
    check: u64,
    write: u64,
    settle: u64,
}

fn since(at: Instant) -> u64 {
    at.elapsed().as_micros() as u64
}

fn adopt(
    adoption: &mut Adoption,
    candidate: &Candidate,
    store: &OStore,
    (channel, facts): (u64, Result<ActivationFacts, String>),
    local_custody: impl FnOnce() -> Result<bool, String>,
    plan: impl FnOnce() -> Result<Plan, String>,
    (origin, spent): (InitOrigin, &mut Spent),
) -> Result<(), String> {
    if !matches!(*adoption, Adoption::Pending | Adoption::Deferred) {
        return Err(format!("adoption is already {adoption:?}"));
    }
    if let Some(detail) = facts.as_ref().ok().and_then(ActivationFacts::node_blocker) {
        return Err(detail);
    }
    let at = Instant::now();
    let checked = facts
        .and_then(|facts| facts.transient_blocker().map_or(Ok(()), Err))
        .and_then(|()| match local_custody()? {
            true => Err("Legacy retains delivery custody".into()),
            false => Ok(()),
        })
        .and_then(|()| plan());
    spent.check = since(at);
    let plan = checked.inspect_err(|_| {
        if *adoption == Adoption::Pending {
            *adoption = Adoption::Released;
        }
    })?;
    #[cfg(any(test, feature = "test-support"))]
    test_hook::run(channel, test_hook::Step::BeforeWrite)?;
    let at = Instant::now();
    let created = candidate.init_scope(channel).and_then(|scope| {
        let child = candidate.child_surface();
        create(store, (channel, child), plan, origin, &scope)
    });
    #[cfg(any(test, feature = "test-support"))]
    let created = created.and_then(|()| test_hook::run(channel, test_hook::Step::AfterWrite));
    spent.write = since(at);
    let Err(detail) = created else {
        *adoption = Adoption::Committed;
        return Ok(());
    };
    let at = Instant::now();
    *adoption = settled(store, channel);
    spent.settle = since(at);
    match *adoption {
        Adoption::Committed => {
            tracing::error!(
                channel,
                detail,
                "[tui_o] the init is readable after a failed write"
            );
            Ok(())
        }
        _ => Err(detail),
    }
}

pub(crate) fn settled(store: &OStore, channel: u64) -> Adoption {
    let recovered = match store.read_era() {
        Ok(Some(era)) => match store.open_channel(&era, channel) {
            Ok(Some(opened)) => Some(opened.init().channel == channel),
            Ok(None) => None,
            Err(_) => Some(false),
        },
        Ok(None) => match store.read_init(channel) {
            Ok(None) => None,
            _ => Some(false),
        },
        Err(_) => Some(false),
    };
    match recovered {
        Some(true) => Adoption::Committed,
        None if !store.has_channel_dir(channel) => Adoption::Released,
        _ => Adoption::Held,
    }
}

fn create(
    store: &OStore,
    (channel, child): (u64, Option<VerifiedSurface>),
    (sources, initial_binding_seq): Plan,
    origin: InitOrigin,
    scope: &crate::services::session_host::surface_policy::InitScope,
) -> Result<(), String> {
    if store.has_channel_dir(channel) {
        return Err("the channel has store files but no init".into());
    }
    let init = Initialized {
        policy_parent: child.as_ref().map(VerifiedSurface::parent),
        channel,
        sources,
        initial_anchor: 0,
        build_digest: env!("CARGO_PKG_VERSION").into(),
        at: Utc::now(),
        initial_binding_seq,
    };
    let created = store.begin_era_as(&init, origin, scope, child.as_ref());
    created.map_err(|error| format!("init: {error:?}"))?;
    let count = init.sources.len();
    tracing::info!(
        channel,
        sources = count,
        floor = ?init.initial_binding_seq,
        "[tui_o] writer host created the channel's init"
    );
    Ok(())
}

pub(super) fn empty_sources<B: BindingEvents>(
    bindings: &B,
    channel: u64,
) -> Result<Vec<InitSource>, String> {
    let events = bindings.binding_events_since(channel, 0);
    let events = events.map_err(|error| format!("binding log: {error}"))?;
    let events = super::renumbered::first_named(events);
    let (bound, named) = logged(&events).map_err(|refused| refused.to_string())?;
    for source in bound.iter().chain(&named) {
        still_empty(source)?;
    }
    let empty_hash = hex::encode(Sha256::digest(b""));
    let mut attached: Vec<InitSource> = Vec::new();
    for source in bound {
        if !attached.iter().any(|s| s.source_id == *source) {
            attached.push(InitSource {
                source_id: source.clone(),
                delivery_start: 0,
                prefix_hash: empty_hash.clone(),
            });
        }
    }
    Ok(attached)
}

pub(super) fn still_empty(source: &SourceId) -> Result<(), String> {
    let path = source.path.display();
    let current = source_id_for(&source.session_id, &source.path);
    let current = current.map_err(|error| format!("source {path}: {error}"))?;
    if !same_file(&current, source) {
        return Err(format!("source {path} was replaced"));
    }
    let len = std::fs::metadata(&source.path).map_err(|error| format!("source {path}: {error}"));
    match len?.len() {
        0 => Ok(()),
        len => Err(format!("source {path} already holds {len} bytes")),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_hook {
    use std::sync::Mutex;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Step {
        Snapshot,
        DeferredStarted,
        DeferredTick,
        BeforeFence,
        AfterFence,
        BeforeAdmit,
        BeforeLock,
        BeforeWrite,
        AfterWrite,
        CustodyRead,
    }

    type Hook = Box<dyn FnOnce() -> Result<(), String> + Send>;
    static HOOKS: Mutex<Vec<(u64, Step, Hook)>> = Mutex::new(Vec::new());
    static REFUSED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

    pub(crate) fn note_refused(channel: u64) {
        REFUSED.lock().unwrap().push(channel);
    }

    pub(crate) fn refused(channel: u64) -> usize {
        REFUSED
            .lock()
            .unwrap()
            .iter()
            .filter(|c| **c == channel)
            .count()
    }

    pub fn set(
        channel: u64,
        step: Step,
        hook: impl FnOnce() -> Result<(), String> + Send + 'static,
    ) {
        HOOKS.lock().unwrap().push((channel, step, Box::new(hook)));
    }

    pub fn run(channel: u64, step: Step) -> Result<(), String> {
        let mut hooks = HOOKS.lock().unwrap();
        let Some(at) = hooks
            .iter()
            .position(|(c, s, _)| *c == channel && *s == step)
        else {
            return Ok(());
        };
        let (_, _, hook) = hooks.remove(at);
        drop(hooks);
        hook()
    }
}

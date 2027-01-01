use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, Once, OnceLock, PoisonError, Weak};
use std::time::Instant;

use anyhow::{Context, Result, ensure};

use crate::config::Config;
pub use crate::config::runtime_validation::tui_o_of;
use crate::config::runtime_validation::{
    SelectedChannelKind, ValidatedWriter, agent_bindings, normalized_id, registered_kinds,
    validate_writer,
};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_o::alarm::AlarmRouter;
use crate::services::tui_o::ownership::execution::{OwnerPermit, ReadError, View};
use crate::services::tui_o::writer::WriterAlarm;

mod adoption;
mod agy;
mod children;
#[cfg(any(test, feature = "test-support"))]
pub use adoption::stored;
pub use adoption::{Adoption, Candidate, FirstPause, Site};
pub(crate) use children::RetirementTicket;

#[derive(Clone, Debug, Default)]
pub struct BootChannels {
    updates: Arc<crate::config_live_reload::ChannelUpdates>,
    channels: BTreeSet<u64>,
    bindings: BTreeSet<u64>,
    hosting: BTreeMap<u64, [bool; 3]>,
    children: children::ChildEntries,
    pub(super) child_alarm_clock: Option<tokio::runtime::Handle>,
    init_scope: Arc<OnceLock<Arc<crate::services::session_host::surface_policy::InitScope>>>,
    selected: BTreeSet<u64>,
    agy: agy::AgySelection,
    agy_acp_enabled: bool,
    tui_bindings: BTreeSet<u64>,
    dormant_channels: BTreeSet<u64>,
    late_adopt_capable: bool,
    turn: crate::services::tui_o::turn_mode::TurnConfig,
    pub(super) kinds: BTreeMap<u64, RuntimeHandoffKind>,
    fallback_site: Site,
    sites: BTreeMap<u64, Site>,
    configured_id: Option<String>,
    candidates: BTreeMap<u64, Candidate>,
    foreign_stores: BTreeMap<u64, Arc<Once>>,
    recovering: Arc<Mutex<BTreeMap<u64, RuntimeHandoffKind>>>,
    settled: Arc<Mutex<BTreeSet<u64>>>,
    store_root: Option<std::path::PathBuf>,
    execution: Arc<Mutex<BTreeMap<(u64, String), View>>>,
    execution_install: Arc<Mutex<()>>,
    execution_refresh: Arc<crate::services::session_transition::SessionTransitionLocks>,
    execution_read_pool: Arc<Mutex<Option<ExecutionReadPool>>>,
}

#[derive(Debug)]
struct ExecutionReadPool {
    source: Weak<sqlx::postgres::PgConnectOptions>,
    pool: sqlx::PgPool,
}

impl PartialEq for BootChannels {
    fn eq(&self, other: &Self) -> bool {
        fn selected(boot: &BootChannels) -> impl PartialEq + '_ {
            let kinds = boot.kinds.iter().filter(|(c, _)| boot.selected.contains(c));
            let kinds: Vec<_> = kinds.collect();
            (
                &boot.selected,
                &boot.agy.selected,
                &boot.dormant_channels,
                kinds,
                &boot.fallback_site,
                &boot.sites,
                &boot.configured_id,
            )
        }
        selected(self) == selected(other)
    }
}

static BOOT: OnceLock<std::sync::RwLock<Arc<BootChannels>>> = OnceLock::new();

impl View {
    fn active(permit: Arc<OwnerPermit>, channel_candidate: Option<Candidate>) -> Self {
        Self {
            permit: Ok(permit),
            channel_candidate,
            retained: None,
            temporary: false,
            remote_owner: None,
        }
    }

    fn held(error: ReadError, channel_candidate: Option<Candidate>) -> Self {
        Self {
            permit: Err(error.reason),
            channel_candidate,
            retained: None,
            temporary: error.temporary,
            remote_owner: error.remote_owner,
        }
    }
}

pub use crate::services::session_host::surface_policy::provider_kind;

impl BootChannels {
    pub fn validate(config: &Config) -> Result<Self> {
        let tui_o = tui_o_of(config);
        let ValidatedWriter {
            kinds,
            dormant_channels,
            site,
            configured_id,
            sites,
        } = validate_writer(config)?;
        let (agy, kinds) = agy::AgySelection::project(kinds);
        let channels = kinds.keys().copied().collect::<BTreeSet<_>>();
        Ok(Self {
            updates: Arc::default(),
            agy_acp_enabled: config.agy_acp.enabled,
            selected: channels.clone(),
            agy,
            hosting: agent_bindings(config)
                .map(|(id, _, binding, _)| {
                    (
                        id,
                        ["claude", "codex", "antigravity"].map(|p| {
                            crate::config::runtime_settings::channel_effective_tui_request(
                                config, binding, p,
                            )
                        }),
                    )
                })
                .collect(),
            bindings: agent_bindings(config).map(|(id, ..)| id).collect(),
            children: children::ChildEntries::default(),
            child_alarm_clock: tokio::runtime::Handle::try_current().ok(),
            init_scope: Arc::default(),
            tui_bindings: crate::config::tui_binding_ids(config, false)
                .flatten()
                .collect(),
            dormant_channels,
            late_adopt_capable: tui_o.writer.late_adopt(),
            turn: tui_o.turn.clone(),
            channels,
            kinds,
            fallback_site: site,
            sites,
            configured_id,
            candidates: BTreeMap::new(),
            foreign_stores: BTreeMap::new(),
            recovering: Arc::default(),
            settled: Arc::default(),
            store_root: None,
            execution: Arc::default(),
            execution_install: Arc::default(),
            execution_refresh: Arc::default(),
            execution_read_pool: Arc::default(),
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn reboot_from_store_for_test(config: &Config, root: &std::path::Path) -> Result<Self> {
        let seeded = children::seeded_from_store(Self::validate(config)?, config, Some(root))?;
        seeded.recover_writers();
        Ok(seeded)
    }

    fn recover_writers(&self) {
        use super::store::OStore;
        use super::writer::binding::{BindingEvents, BindingLog, BindingRecord};
        let Some(store) = self.store_root.as_deref().and_then(OStore::existing) else {
            return;
        };
        for id in self.output_channels() {
            if self.kind(id).is_none() || store.read_init(id).ok().flatten().is_none() {
                continue;
            }
            if self.stored_output_settled(id) == Some(true) {
                if !self.child_dormant(id) {
                    self.settled().insert(id);
                }
            } else if let Ok(events) = BindingLog.binding_history(id)
                && let Some(last) = events.into_iter().rfind(|e| {
                    e.channel_id == id && matches!(e.record, BindingRecord::Bound { .. })
                })
                && let Some(kind) = last.provider.provider().terminal_kind()
            {
                self.recovering().insert(id, kind);
            }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn seeded_for_test(
        self,
        config: &Config,
        stored: impl FnOnce(&BTreeSet<u64>, bool) -> std::io::Result<BTreeMap<u64, Adoption>>,
    ) -> Result<Self> {
        self.seeded(config, stored)
    }

    pub(crate) fn seeded(
        mut self,
        config: &Config,
        stored: impl FnOnce(&BTreeSet<u64>, bool) -> std::io::Result<BTreeMap<u64, Adoption>>,
    ) -> Result<Self> {
        if self.selected.is_empty() && self.agy.selected.is_empty() {
            return Ok(self);
        }
        let alarms = AlarmRouter::for_process(None, None);
        let keep_unselected = !config.cluster.enabled
            || config.cluster.preferred_node().as_deref() == self.configured_id();
        let local = keep_unselected || self.sites.values().any(|site| *site == Site::Home);
        let mut states = stored(&self.selected, local)?;
        states.retain(|&channel, state| {
            if self
                .sites
                .get(&channel)
                .map_or(keep_unselected, |site| *site == Site::Home)
            {
                return true;
            }
            if *state != Adoption::Pending {
                self.foreign_stores
                    .entry(channel)
                    .or_insert_with(|| Arc::new(Once::new()));
            }
            false
        });
        if local {
            states.retain(|id, _| !self.agy_selected(*id));
            let kept: BTreeSet<u64> = states
                .keys()
                .filter(|channel| !self.selected.contains(channel))
                .copied()
                .collect();
            let kinds = registered_kinds(config, "o_store", &kept)
                .context("a channel committed to O here left the writer selection")?;
            let (_, kinds) = agy::AgySelection::project(kinds);
            let mut unconfigured = 0usize;
            for &channel in &kept {
                if !self.configured_binding(channel)
                    && states[&channel] == Adoption::Committed
                    && self.stored_output_settled(channel) == Some(true)
                {
                    unconfigured += 1;
                    continue;
                }
                let alarm = if kinds.contains_key(&channel) {
                    tracing::warn!(
                        channel,
                        "[tui_o] committed channel missing from writer selection"
                    );
                    WriterAlarm::SelectionMissing
                } else {
                    WriterAlarm::BindingMissing
                };
                alarms.raise_at(channel, &alarm, Instant::now());
            }
            if unconfigured > 0 {
                tracing::info!(
                    channels = unconfigured,
                    "[tui_o] committed channels without a configured binding"
                );
            }
            self.kinds.extend(kinds);
            self.channels.extend(kept);
            let candidate = |(channel, state)| (channel, self.seed_candidate(channel, state));
            self.candidates = states.into_iter().map(candidate).collect();
        }
        Ok(self)
    }

    fn foreign_store_alarm(&self, channel: u64, reported: &Once) {
        if let Site::Foreign { home } = self.site(channel) {
            if self.stored_output_settled(channel) == Some(true) {
                reported.call_once(|| tracing::info!(channel, %home, "[tui_o] non-home local O store has no undelivered output"));
                return;
            }
            AlarmRouter::for_process(None, None).raise_at(
                channel,
                &WriterAlarm::Halted {
                    detail: format!("non-home node ignores its local O store; O home is {home}"),
                },
                Instant::now(),
            );
        }
    }

    fn seed_candidate(&self, channel: u64, state: Adoption) -> Candidate {
        let reserve = self.late_adopt_capable
            && self.selected.contains(&channel)
            && self.kind(channel).is_some()
            && state == Adoption::Pending;
        if reserve {
            Candidate::reserved_late()
        } else {
            Candidate::new(state)
        }
    }

    pub fn channels(&self) -> &BTreeSet<u64> {
        &self.channels
    }

    pub(crate) fn selected(&self) -> &BTreeSet<u64> {
        &self.selected
    }

    pub fn tui_bound(&self, channel: u64) -> bool {
        self.tui_bindings.contains(&channel)
    }

    fn refuse_explicit_off(&self, config: &Config) -> Result<()> {
        let writer = &tui_o_of(config).writer;
        let left: Vec<u64> = self
            .tui_bindings
            .difference(&self.channels)
            .copied()
            .collect();
        let setting = if writer.late_adopt == Some(false) && !self.tui_bindings.is_empty() {
            Some("tui_o.writer.late_adopt: false")
        } else if left.is_empty() || (writer.all_tui.is_none() && writer.channels.is_empty()) {
            None
        } else if writer.channels.is_empty() {
            Some("tui_o.writer.all_tui: false")
        } else {
            Some("tui_o.writer.channels")
        };
        let Some(setting) = setting else {
            return Ok(());
        };
        let bound: Vec<u64> = if left.is_empty() {
            self.tui_bindings.iter().copied().collect()
        } else {
            left
        };
        anyhow::bail!(
            "{setting} leaves TUI-bound channels {bound:?} without the O writer, and Legacy no \
             longer posts TUI bodies; remove the setting"
        )
    }

    pub(crate) fn dormant_channels(&self) -> &BTreeSet<u64> {
        &self.dormant_channels
    }

    pub(crate) fn late_adopt_capable(&self) -> bool {
        self.late_adopt_capable
    }

    pub fn turn(&self) -> &crate::services::tui_o::turn_mode::TurnConfig {
        &self.turn
    }

    pub fn kind(&self, channel: u64) -> Option<RuntimeHandoffKind> {
        if let Some(kind) = self.recovering().get(&channel) {
            return Some(*kind);
        }
        let configured = self.kinds.get(&channel).copied();
        let base = configured.or_else(|| Some(self.execution_child(channel)?.ok()?.kind))?;
        Some(crate::services::session_host::surface_policy::writer_kind(channel).unwrap_or(base))
    }

    pub fn site(&self, channel: u64) -> &Site {
        self.sites
            .get(&self.writer_policy_channel(channel))
            .unwrap_or(&self.fallback_site)
    }

    pub(crate) fn site_home(&self, channel: u64) -> Option<(u64, String, bool)> {
        let policy = self.writer_policy_channel(channel);
        let site = self.sites.get(&policy)?;
        let home = match site {
            Site::Home => self.configured_id()?,
            Site::Foreign { home } => home,
            Site::Unassigned => return None,
        };
        Some((policy, home.to_owned(), site != &self.fallback_site))
    }

    pub fn configured_home(&self, channel: u64) -> Option<(u64, String, bool)> {
        self.site_home(channel)
    }

    pub fn home_for(&self, channel: u64, provider: &str) -> Option<(u64, String, bool)> {
        let (policy, home, routed) = self.site_home(channel)?;
        let routed = routed
            || self
                .execution_for(channel, provider)
                .is_some_and(|v| matches!(v.remote_owner, Some((_, true))));
        Some((policy, home, routed))
    }

    pub(super) fn requires_fresh_session(
        &self,
        channel: Option<&str>,
        previous: Option<&str>,
    ) -> bool {
        let Some(channel) = channel.and_then(|id| id.parse().ok()) else {
            return false;
        };
        let previous = normalized_id(previous);
        self.configured_id()
            .zip(previous)
            .is_some_and(|(local, owner)| local != owner)
            && self.kind(channel).is_some()
            && self.site(channel) == &Site::Home
    }

    pub fn configured_id(&self) -> Option<&str> {
        self.configured_id.as_deref()
    }

    pub fn candidate(&self, channel: u64) -> Option<&Candidate> {
        self.candidates.get(&channel)
    }

    pub fn execution_read_pool(&self, runtime_pool: &sqlx::PgPool) -> sqlx::PgPool {
        if runtime_pool.is_closed() {
            return runtime_pool.clone();
        }
        let source = runtime_pool.connect_options();
        let mut cached = self
            .execution_read_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = cached.as_ref()
            && std::ptr::eq(cached.source.as_ptr(), Arc::as_ptr(&source))
        {
            return cached.pool.clone();
        }
        let pool = runtime_pool
            .options()
            .clone()
            .min_connections(0)
            .max_connections(2)
            .connect_lazy_with((*source).clone());
        *cached = Some(ExecutionReadPool {
            source: Arc::downgrade(&source),
            pool: pool.clone(),
        });
        pool
    }

    fn executions(&self) -> std::sync::MutexGuard<'_, BTreeMap<(u64, String), View>> {
        self.execution
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn execution(&self, channel: u64) -> Option<View> {
        self.execution_for(channel, self.pane_provider(channel)?)
    }
    fn recovering(&self) -> std::sync::MutexGuard<'_, BTreeMap<u64, RuntimeHandoffKind>> {
        self.recovering
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn settled(&self) -> std::sync::MutexGuard<'_, BTreeSet<u64>> {
        self.settled.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn writer_aligned(&self, channel: u64) -> bool {
        let current = super::writer::host::process_readiness().hosted_kind(channel);
        current.is_some()
            && current == self.kind(channel)
            && !self.recovering().contains_key(&channel)
    }

    pub fn finish_writer_recovery(&self, channel: u64) {
        self.recovering().remove(&channel);
    }

    pub fn pane_provider(&self, channel: u64) -> Option<&'static str> {
        match self.kind(channel).and_then(RuntimeHandoffKind::provider) {
            Some(provider) => Some(provider.as_str()),
            None if self.agy_target(channel).is_some() => Some("antigravity"),
            None => None,
        }
    }
    pub fn receives(&self, channel: u64) -> bool {
        let policy = self.writer_policy_channel(channel);
        self.selected.contains(&policy) || self.agy_selected(policy)
    }
    pub fn execution_for(&self, channel: u64, provider: &str) -> Option<View> {
        self.executions().get(&(channel, provider.into())).cloned()
    }

    pub async fn lock_execution_refresh(&self, channel: u64) -> tokio::sync::OwnedMutexGuard<()> {
        self.execution_refresh
            .lock(crate::domain::ids::ChannelId::new(channel))
            .lock_owned()
            .await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn output_candidate_for_test(&self, channel: u64) -> Option<Candidate> {
        self.output_candidate(channel)
    }

    pub(crate) fn output_candidate(&self, channel: u64) -> Option<Candidate> {
        self.execution(channel)
            .and_then(|view| view.channel_candidate)
            .or_else(|| self.candidate(channel).cloned())
            .or_else(|| Some(self.child(channel)?.ok()?.candidate))
            .map(|candidate| candidate.with_init_scope(self.init_scope_view()))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn install_execution(
        &self,
        channel: u64,
        permit: Option<Result<Arc<OwnerPermit>, String>>,
    ) {
        self.install_execution_observation(
            channel,
            permit.transpose().map_err(ReadError::identity),
        );
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn install_execution_observation(
        &self,
        channel: u64,
        result: Result<Option<Arc<OwnerPermit>>, ReadError>,
    ) {
        if let Ok(Some(permit)) = &result {
            let provider = permit.identity.provider().to_owned();
            self.observe_for(&provider, channel, result);
        } else if let Some(provider) = self.pane_provider(channel) {
            self.observe_for(provider, channel, result);
        }
    }
    pub fn observe_for(
        &self,
        provider: &str,
        channel: u64,
        result: Result<Option<Arc<OwnerPermit>>, ReadError>,
    ) {
        if !matches!(&result, Ok(Some(_)))
            && let Some(reported) = self.foreign_stores.get(&channel)
        {
            self.foreign_store_alarm(channel, reported);
        }

        let _install = self
            .execution_install
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let old = self.execution_for(channel, provider);
        if let (Some(old), Ok(Some(new))) = (&old, &result)
            && let Ok(prior) = &old.permit
            && let Some(bound) = prior.refresh_binding(new)
        {
            self.executions().insert(
                (channel, provider.into()),
                View::active(bound, old.channel_candidate.clone()),
            );
            return;
        }
        if let Some(old) = old
            && let Ok(old) = old.permit
        {
            old.gate().close();
        }
        let view = match result {
            Ok(None) => {
                self.executions().remove(&(channel, provider.into()));
                return;
            }
            Err(error) => View::held(error, None),
            Ok(Some(permit)) => {
                let candidate = self.channels.contains(&channel).then(|| {
                    let selected = BTreeSet::from([channel]);
                    let root = crate::config::runtime_root();
                    let state = adoption::stored(root.as_deref(), &selected)[&channel];
                    self.seed_candidate(channel, state)
                });
                View::active(permit, candidate)
            }
        };
        self.executions().insert((channel, provider.into()), view);
    }

    pub fn suspend_execution_observation(&self, provider: &str, channel: u64, error: ReadError) {
        let _install = self
            .execution_install
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let old = self.execution_for(channel, provider);
        let prior = old.as_ref().and_then(View::verified);
        if let Some(prior) = &prior {
            if error.temporary {
                prior.gate().uncertain();
            } else {
                prior.gate().close();
            }
        }
        let mut view = View::held(error, old.and_then(|view| view.channel_candidate));
        view.retained = prior.filter(|_| view.temporary);
        self.executions().insert((channel, provider.into()), view);
    }

    pub fn resume_for(
        &self,
        provider: &str,
        channel: u64,
        next: Option<&Arc<OwnerPermit>>,
    ) -> bool {
        let _install = self
            .execution_install
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(old) = self.execution_for(channel, provider) else {
            return false;
        };
        let Some(next) = next else {
            if old.verified().is_some() {
                return false;
            }
            self.executions().remove(&(channel, provider.into()));
            return true;
        };
        let Some(prior) = old.verified() else {
            return false;
        };
        let Some(restored) = prior.refresh_binding(next) else {
            return false;
        };
        if restored.gate().current().epoch().is_none() && restored.gate().reacquired().is_none() {
            return false;
        }
        self.executions().insert(
            (channel, provider.into()),
            View::active(restored, old.channel_candidate),
        );
        true
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn adopted(mut self, state: Adoption) -> Self {
        self.candidates = self
            .channels
            .iter()
            .map(|&c| (c, Candidate::new(state)))
            .collect();
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn foreign(mut self, home: &str) -> Self {
        self.sites.clear();
        self.fallback_site = Site::Foreign { home: home.into() };
        self.channels = self.selected.clone();
        self.candidates.clear();
        self
    }
}

pub fn install(config: &Config) -> Result<()> {
    super::cutover::install_relation();
    let candidate = BootChannels::validate(config)?;
    super::writer::host::install_fresh_start_checks();
    let installed = match BOOT.get() {
        Some(installed) => installed,
        None => {
            let root = crate::config::runtime_root();
            let seeded = children::seeded_from_store(candidate.clone(), config, root.as_deref())?;
            seeded.refuse_explicit_off(config)?;
            seeded.recover_writers();
            BOOT.get_or_init(|| std::sync::RwLock::new(Arc::new(seeded)))
        }
    };
    ensure!(
        installed
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            == &candidate,
        "channel policy already installed with different bindings"
    );
    Ok(())
}

impl BootChannels {
    fn changed_channels(&self, next: &Self) -> BTreeSet<u64> {
        let binding = |boot: &Self, id: &u64| {
            (
                boot.hosting.get(id).copied(),
                boot.tui_bindings.contains(id),
                boot.selected().contains(id),
                boot.agy.selected.contains(id),
                boot.dormant_channels.contains(id),
                boot.kinds.get(id).copied(),
                boot.sites.get(id).cloned(),
            )
        };
        let mut changed: BTreeSet<_> = self
            .bindings
            .union(&next.bindings)
            .filter(|id| binding(self, id) != binding(next, id))
            .copied()
            .collect();
        for (id, _, parent) in self.thread_relations() {
            if parent.is_some_and(|p| changed.contains(&p)) {
                changed.insert(id);
            }
        }
        for id in self.agy_destinations() {
            if self
                .agy_target(id)
                .is_some_and(|t| changed.contains(&t.logical_channel))
            {
                changed.insert(id);
            }
        }
        changed
    }

    fn retain_running(&mut self, old: &Self, changed: &BTreeSet<u64>) {
        old.children.replace_changed(&self.children, changed);
        self.recovering = old.recovering.clone();
        self.updates = old.updates.clone();
        self.children = old.children.clone();
        let mut agy = old.agy.clone();
        agy.selected = std::mem::take(&mut self.agy.selected);
        self.agy = agy;
        for (&id, candidate) in &old.candidates {
            if !changed.contains(&id) {
                self.candidates.insert(id, candidate.clone());
            }
        }
        self.execution = old.execution.clone();
        self.execution_install = old.execution_install.clone();
        self.execution_refresh = old.execution_refresh.clone();
        self.execution_read_pool = old.execution_read_pool.clone();
        self.executions().retain(|(id, _), _| !changed.contains(id));
        self.turn = old.turn.clone();
    }
}

pub async fn reconcile_channels<G>(
    config: &Arc<Config>,
    idle: impl AsyncFnOnce(BTreeSet<u64>) -> Option<G>,
) -> bool {
    let Some(old) = boot() else { return false };
    old.updates
        .reconcile_channels(config, async || refresh(config, idle).await)
        .await
}

async fn refresh<G>(
    config: &Config,
    idle: impl AsyncFnOnce(BTreeSet<u64>) -> Option<G>,
) -> Result<bool> {
    let Some(old) = boot() else { return Ok(false) };
    let mut next = BootChannels::validate(config)?;
    next.agy_acp_enabled = old.agy_acp_enabled;
    ensure!(
        old.configured_id == next.configured_id,
        "node identity changed"
    );
    if *old == next && old.hosting == next.hosting && old.tui_bindings == next.tui_bindings {
        crate::config::session_hosts::refresh_bindings(config)?;
        return Ok(true);
    }
    let changed = old.changed_channels(&next);
    let Some(_gates) = idle(changed.clone()).await else {
        return Ok(false);
    };
    next.late_adopt_capable = old.late_adopt_capable;
    let root = old.store_root.clone();
    let config_for_store = config.clone();
    let mut next = tokio::task::spawn_blocking(move || {
        children::seeded_from_store(next, &config_for_store, root.as_deref())
    })
    .await??;
    next.refuse_explicit_off(config)?;
    crate::config::session_hosts::refresh_bindings(config)?;
    for &id in &changed {
        super::writer::host::process_readiness().retire(id).await;
    }
    next.retain_running(&old, &changed);
    *BOOT
        .get()
        .expect("installed channel policy")
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Arc::new(next);
    Ok(true)
}

pub fn writer_boot() -> Option<crate::config::runtime_settings::BootWriter> {
    let boot = boot()?;
    Some(crate::config::runtime_settings::BootWriter {
        late_adopt: boot.late_adopt_capable(),
    })
}

pub fn boot() -> Option<Arc<BootChannels>> {
    Some(
        BOOT.get()?
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone(),
    )
}

pub fn with_boot_channels<R>(evaluate: impl FnOnce(Option<&BootChannels>) -> R) -> R {
    fn actual<R>(evaluate: impl FnOnce(Option<&BootChannels>) -> R) -> R {
        evaluate(boot().as_deref())
    }
    let access = actual;
    #[cfg(any(test, feature = "test-support"))]
    let access = |evaluate| super::cutover::test_override::with_channels_override(evaluate, access);
    access(evaluate)
}

pub fn execution_is_remote(channel: u64) -> bool {
    with_boot_channels(|snapshot| {
        let Some(boot) = snapshot else { return false };
        let _install = boot
            .execution_install
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        boot.execution(channel)
            .is_some_and(|view| view.remote_owner.is_some())
    })
}

pub(crate) fn owns_output(
    channels: &BTreeSet<u64>,
    channel: u64,
    kind: Option<RuntimeHandoffKind>,
) -> bool {
    channels.contains(&channel)
        && matches!(
            kind,
            Some(RuntimeHandoffKind::ClaudeTui | RuntimeHandoffKind::CodexTui)
        )
}

#[cfg(test)]
mod tests;

//! Writer membership is fixed for the process. Gateway placement seeds legacy adoption;
//! PG execution authority is read separately before foreign-store diagnostics.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, Once, OnceLock, PoisonError, Weak};
use std::time::Instant;

use anyhow::{Context, Result, ensure};

use crate::config::{AgentChannelConfig, Config};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::provider_hosting::RuntimeMode;
use crate::services::tui_o::alarm::AlarmRouter;
use crate::services::tui_o::shadow::tap::TuiOConfig;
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
    /// The selection and, on the home, each committed channel the selection left out.
    channels: BTreeSet<u64>,
    bindings: BTreeSet<u64>,
    children: children::ChildEntries,
    pub(super) child_alarm_clock: Option<tokio::runtime::Handle>,
    init_scope: Arc<OnceLock<Arc<crate::services::session_host::surface_policy::InitScope>>>,
    selected: BTreeSet<u64>,
    agy: agy::AgySelection,
    /// Every TUI binding in the boot config, selected or not.
    tui_bindings: BTreeSet<u64>,
    dormant_channels: BTreeSet<u64>,
    /// Initial reservations can only be installed before this snapshot is published.
    late_adopt_capable: bool,
    /// The boot turn selection, which live reloads never change.
    turn: crate::services::tui_o::turn_mode::TurnConfig,
    kinds: BTreeMap<u64, RuntimeHandoffKind>,
    fallback_site: Site,
    sites: BTreeMap<u64, Site>,
    preferences: Arc<dashmap::DashMap<u64, crate::db::channel_home_preferences::Preference>>,
    configured_id: Option<String>,
    candidates: BTreeMap<u64, Candidate>,
    foreign_stores: BTreeMap<u64, Arc<Once>>,
    store_root: Option<std::path::PathBuf>,
    execution: Arc<Mutex<BTreeMap<u64, super::ownership::execution::View>>>,
    execution_install: Arc<Mutex<()>>,
    execution_read_pool: Arc<Mutex<Option<ExecutionReadPool>>>,
}

#[derive(Debug)]
struct ExecutionReadPool {
    source: Weak<sqlx::postgres::PgConnectOptions>,
    pool: sqlx::PgPool,
}

/// Membership as configured; the adoption states and kept committed channels are process state.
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

static BOOT: OnceLock<BootChannels> = OnceLock::new();

/// The config's `tui_o` section, or its defaults when the config has none.
pub fn tui_o_of(config: &Config) -> &TuiOConfig {
    TuiOConfig::or_default(config.tui_o.as_ref())
}

/// The channels the config selects: the explicit list, or with `all_tui` every TUI binding.
pub(crate) fn configured_channels(config: &Config) -> BTreeSet<u64> {
    let writer = &tui_o_of(config).writer;
    if !writer.all_tui() {
        return writer.channels.clone();
    }
    selected_kinds(config, false)
        .map(|kinds| kinds.into_keys().collect())
        .unwrap_or_default()
}

/// Dormant membership as configured; only validation decides whether these writers are selected.
pub(crate) fn configured_dormant_channels(config: &Config) -> BTreeSet<u64> {
    tui_o_of(config).writer.dormant_channels.clone()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedChannelKind {
    Tui(RuntimeHandoffKind),
    Agy,
}

/// The selected channels' kinds. An unset `all_tui` that cannot apply here (no cluster ids, or a
/// binding it would reject) selects nothing instead of failing the boot.
fn selected_kinds(config: &Config, warn: bool) -> Result<BTreeMap<u64, SelectedChannelKind>> {
    let writer = &tui_o_of(config).writer;
    if writer.all_tui.is_none() && writer.all_tui() {
        let kinds = all_tui_kinds(config).and_then(|kinds| {
            sites(config, &kinds.keys().copied().collect())?;
            Ok(kinds)
        });
        return Ok(kinds.unwrap_or_else(|error| {
            if warn {
                tracing::warn!(%error, "[tui_o] default writer selection is off on this node");
            }
            BTreeMap::new()
        }));
    }
    if writer.all_tui() {
        ensure!(
            writer.channels.is_empty(),
            "tui_o.writer.all_tui cannot be combined with a non-empty tui_o.writer.channels"
        );
        return all_tui_kinds(config);
    }
    ensure!(
        !writer.channels.contains(&0),
        "tui_o.writer.channels rejects channel 0"
    );
    listed_kinds(config, "tui_o.writer.channels", &writer.channels)
}

/// The TUI kind `channel` runs as. The inner error names why it is not a TUI; the outer one is a
/// binding whose kind cannot be told.
fn tui_kind(
    config: &Config,
    key: &str,
    id: u64,
    channel_provider: &str,
    channel: &AgentChannelConfig,
) -> Result<std::result::Result<SelectedChannelKind, String>> {
    let provider = channel
        .provider()
        .unwrap_or_else(|| channel_provider.to_owned());
    let provider = provider.trim().to_ascii_lowercase();
    let kind = match provider.as_str() {
        "claude" => RuntimeHandoffKind::ClaudeTui,
        "codex" => RuntimeHandoffKind::CodexTui,
        "antigravity" | "agy" => return Ok(Ok(SelectedChannelKind::Agy)),
        _ => {
            return Ok(Err(format!(
                "{key}: channel {id} has non-TUI provider {provider}"
            )));
        }
    };
    let mut provider_configs = config
        .providers
        .iter()
        .filter(|(key, _)| key.trim().eq_ignore_ascii_case(&provider));
    let provider_config = provider_configs.next().map(|(_, value)| value);
    ensure!(
        provider_configs.next().is_none(),
        "{key}: channel {id} has ambiguous provider settings"
    );
    let channel_runtime = channel.runtime_mode_raw();
    let raw_runtime = channel_runtime
        .as_deref()
        .or_else(|| provider_config.and_then(|config| config.runtime.as_deref()));
    let tui = match raw_runtime {
        Some(raw) => {
            let mode = RuntimeMode::parse(raw)
                .ok_or_else(|| anyhow::anyhow!("{key}: channel {id} has invalid runtime {raw}"))?;
            mode == RuntimeMode::Tui
        }
        None => channel
            .tui_hosting()
            .or_else(|| provider_config.and_then(|config| config.tui_hosting))
            .unwrap_or_else(|| crate::config::default_provider_tui_hosting(&provider)),
    };
    Ok(if tui {
        Ok(SelectedChannelKind::Tui(kind))
    } else {
        Err(format!("{key}: channel {id} is not TUI"))
    })
}

fn agent_bindings(
    config: &Config,
) -> impl Iterator<Item = (u64, &str, &AgentChannelConfig, Option<&str>)> {
    config.agents.iter().flat_map(|agent| {
        agent
            .channels
            .iter()
            .filter_map(move |(provider, channel)| {
                let id = channel.channel_id()?.parse::<u64>().ok()?;
                let home = normalized_id(channel.o_home.as_deref())
                    .or_else(|| normalized_id(agent.o_home.as_deref()));
                Some((id, provider, channel, home))
            })
    })
}

fn normalized_id(id: Option<&str>) -> Option<&str> {
    id.map(str::trim).filter(|id| !id.is_empty())
}

/// Kinds of the listed channels; each must be registered as a TUI with one provider.
fn listed_kinds(
    config: &Config,
    key: &str,
    channels: &BTreeSet<u64>,
) -> Result<BTreeMap<u64, SelectedChannelKind>> {
    let kinds = registered_kinds(config, key, channels)?;
    for id in channels {
        ensure!(
            kinds.contains_key(id),
            "{key}: channel {id} is not registered"
        );
    }
    Ok(kinds)
}

/// Resolves registered bindings, rejecting invalid kinds while leaving absent channels untyped.
fn registered_kinds(
    config: &Config,
    key: &str,
    channels: &BTreeSet<u64>,
) -> Result<BTreeMap<u64, SelectedChannelKind>> {
    let mut kinds = BTreeMap::new();
    for (id, channel_provider, channel, _) in agent_bindings(config) {
        if !channels.contains(&id) {
            continue;
        }
        let kind =
            tui_kind(config, key, id, channel_provider, channel)?.map_err(anyhow::Error::msg)?;
        if let Some(previous) = kinds.insert(id, kind) {
            ensure!(
                previous == kind,
                "{key}: channel {id} has conflicting providers"
            );
        }
    }
    Ok(kinds)
}

/// Every binding that resolves to a TUI; the rest are skipped, not rejected. A channel bound as a
/// TUI and as something else is a conflict.
fn all_tui_kinds(config: &Config) -> Result<BTreeMap<u64, SelectedChannelKind>> {
    const KEY: &str = "tui_o.writer.all_tui";
    let (mut kinds, mut skipped) = (BTreeMap::new(), BTreeSet::new());
    for (id, channel_provider, channel, _) in agent_bindings(config) {
        let Ok(kind) = tui_kind(config, KEY, id, channel_provider, channel)? else {
            skipped.insert(id);
            continue;
        };
        if let Some(previous) = kinds.insert(id, kind) {
            ensure!(
                previous == kind,
                "{KEY}: channel {id} has conflicting providers"
            );
        }
    }
    if let Some(id) = skipped.iter().find(|id| kinds.contains_key(id)) {
        anyhow::bail!("{KEY}: channel {id} has conflicting providers");
    }
    ensure!(!kinds.contains_key(&0), "{KEY} rejects channel 0");
    Ok(kinds)
}

impl BootChannels {
    pub(crate) fn validate_remote_agents(&self, config: &Config) -> Result<()> {
        let remote = &config.remote_agents;
        remote.validate(config.cluster.enabled)?;
        for caller in remote.callers.values().flatten() {
            ensure!(
                config.agents.iter().any(|agent| agent.id == *caller),
                "remote_agents caller {caller} is not a configured agent"
            );
        }
        for binding in &remote.bindings {
            let channel = binding.channel_id;
            let id = channel.to_string();
            ensure!(
                !config.session_hosts.herdr.channels.contains_key(&id)
                    && !config.session_hosts.tmux_channels.contains(&id)
                    && self.kind(channel).is_none()
                    && !config
                        .agents
                        .iter()
                        .flat_map(|agent| agent.channels.iter())
                        .any(|(_, role)| role.channel_id().as_deref() == Some(id.as_str())),
                "remote_agents channel {id} overlaps a local role, host or O writer"
            );
        }
        Ok(())
    }

    pub fn validate(config: &Config) -> Result<Self> {
        let tui_o = tui_o_of(config);
        let kinds = selected_kinds(config, true)?;
        let all_selected: BTreeSet<u64> = kinds.keys().copied().collect();
        let (agy, kinds) = agy::AgySelection::project(kinds);
        let channels = kinds.keys().copied().collect::<BTreeSet<_>>();
        let dormant_channels = configured_dormant_channels(config);
        ensure!(
            !dormant_channels.contains(&0),
            "tui_o.writer.dormant_channels rejects channel 0"
        );
        ensure!(
            dormant_channels.is_subset(&all_selected),
            "tui_o.writer.dormant_channels must be a subset of the selected O writer channels"
        );
        let (site, configured_id, sites) = sites(config, &all_selected)?;
        Ok(Self {
            selected: channels.clone(),
            agy,
            bindings: agent_bindings(config).map(|(id, ..)| id).collect(),
            children: children::ChildEntries::default(),
            child_alarm_clock: tokio::runtime::Handle::try_current().ok(),
            init_scope: Arc::default(),
            tui_bindings: crate::services::provider_hosting::tui_binding_ids(config)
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
            store_root: None,
            preferences: Arc::default(),
            execution: Arc::default(),
            execution_install: Arc::default(),
            execution_read_pool: Arc::default(),
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn reboot_from_store_for_test(config: &Config, root: &std::path::Path) -> Result<Self> {
        children::seeded_from_store(Self::validate(config)?, config, Some(root))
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
            || normalized_id(config.cluster.gateway_preferred_instance_id.as_deref())
                == self.configured_id();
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
            self.agy.isolate_pane_stores(&mut states);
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
                if !self.configured_binding(channel) && states[&channel] == Adoption::Committed {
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
            if self.foreign_output_settled(channel) == Some(true) {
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

    /// Every channel O may own here: the selection plus, on the home, its kept committed channels.
    pub fn channels(&self) -> &BTreeSet<u64> {
        &self.channels
    }

    /// The channels the boot config selected, for restart-required comparison.
    pub(crate) fn selected(&self) -> &BTreeSet<u64> {
        &self.selected
    }

    /// Whether the boot config binds `channel` as a TUI, so its body is O's whether selected or not.
    pub fn tui_bound(&self, channel: u64) -> bool {
        self.tui_bindings.contains(&channel)
    }

    /// An explicit setting leaving a TUI binding to Legacy, which no longer posts TUI bodies, refuses
    /// the boot; a committed channel the home keeps is O's, and an unset selection boots.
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

    /// Installed dormant policy, kept fixed across live config reloads.
    pub(crate) fn dormant_channels(&self) -> &BTreeSet<u64> {
        &self.dormant_channels
    }

    pub(crate) fn late_adopt_capable(&self) -> bool {
        self.late_adopt_capable
    }

    pub fn turn(&self) -> &crate::services::tui_o::turn_mode::TurnConfig {
        &self.turn
    }

    /// The boot kind of a member, or of the parent a resolved child inherits its policy from.
    pub fn kind(&self, channel: u64) -> Option<RuntimeHandoffKind> {
        let configured = self.kinds.get(&channel).copied();
        configured.or_else(|| Some(self.execution_child(channel)?.ok()?.kind))
    }

    pub fn site(&self, channel: u64) -> &Site {
        self.sites
            .get(&self.writer_policy_channel(channel))
            .unwrap_or(&self.fallback_site)
    }

    pub fn observe_home(&self, policy: u64, home: crate::db::channel_home_preferences::Preference) {
        self.preferences
            .entry(policy)
            .and_modify(|h| {
                if home.revision > h.revision {
                    *h = home.clone();
                }
            })
            .or_insert(home);
    }

    pub(crate) fn selected_home(&self, policy: u64) -> Option<String> {
        self.preferences.get(&policy)?.home_instance_id.clone()
    }

    pub fn configured_home(&self, channel: u64) -> Option<(u64, String, bool)> {
        let policy = self.writer_policy_channel(channel);
        if let Some(permit) = self.execution(channel).and_then(|view| view.verified())
            && permit.external().is_some()
        {
            return Some((policy, permit.executor.clone(), true));
        }
        let site = self.sites.get(&policy)?;
        let home = match site {
            Site::Home => self.configured_id()?,
            Site::Foreign { home } => home,
            Site::Unassigned => return None,
        };
        let routed = site != &self.fallback_site
            || self
                .execution(channel)
                .is_some_and(|v| matches!(v.remote_owner, Some((_, true))));
        Some((policy, home.to_owned(), routed))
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

    /// `cluster.instance_id` when clustering is on: the id the home judgement used.
    pub fn configured_id(&self) -> Option<&str> {
        self.configured_id.as_deref()
    }

    /// The adoption of a selected channel; none off the home or while the writer is off.
    pub fn candidate(&self, channel: u64) -> Option<&Candidate> {
        self.candidates.get(&channel)
    }

    /// Claude and Codex refreshes share two connections reserved for owner observations.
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

    pub fn execution(&self, channel: u64) -> Option<super::ownership::execution::View> {
        self.execution
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&channel)
            .cloned()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn output_candidate_for_test(&self, channel: u64) -> Option<Candidate> {
        self.output_candidate(channel)
    }

    pub(crate) fn output_candidate(&self, channel: u64) -> Option<Candidate> {
        self.execution(channel)
            .map(|view| view.candidate)
            .or_else(|| self.candidate(channel).cloned())
            .or_else(|| Some(self.child(channel)?.ok()?.candidate))
            .map(|candidate| candidate.with_init_scope(self.init_scope_view()))
    }

    pub fn install_execution(
        &self,
        channel: u64,
        permit: Option<Result<Arc<super::ownership::execution::OwnerPermit>, String>>,
    ) {
        self.install_execution_view(channel, permit, false, None);
    }

    pub fn install_execution_observation(
        &self,
        channel: u64,
        result: Result<
            Option<Arc<super::ownership::execution::OwnerPermit>>,
            super::ownership::execution::ReadError,
        >,
    ) {
        match result {
            Ok(permit) => self.install_execution(channel, permit.map(Ok)),
            Err(error) => self.install_execution_view(
                channel,
                Some(Err(error.reason)),
                error.temporary,
                error.remote_owner,
            ),
        }
    }

    fn install_execution_view(
        &self,
        channel: u64,
        permit: Option<Result<Arc<super::ownership::execution::OwnerPermit>, String>>,
        temporary: bool,
        remote_owner: Option<(String, bool)>,
    ) {
        use super::ownership::execution::View;
        if !matches!(&permit, Some(Ok(_)))
            && let Some(reported) = self.foreign_stores.get(&channel)
        {
            self.foreign_store_alarm(channel, reported);
        }

        let _install = self
            .execution_install
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let old = self.execution(channel);
        if let (Some(old), Some(Ok(new))) = (&old, &permit)
            && let Ok(old) = &old.permit
            && old.same_execution(new)
        {
            return;
        }
        if let (Some(old), Some(Ok(new))) = (&old, &permit)
            && let Ok(prior) = &old.permit
            && let Some(bound) = prior.first_binding(new)
        {
            self.execution
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(
                    channel,
                    View {
                        permit: Ok(bound),
                        candidate: old.candidate.clone(),
                        retained: None,
                        temporary: false,
                        remote_owner: None,
                    },
                );
            return;
        }
        if let Some(old) = old
            && let Ok(old) = old.permit
        {
            old.gate().close();
        }
        let view = match permit {
            None => {
                self.execution
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&channel);
                return;
            }
            Some(Err(reason)) => View {
                temporary,
                remote_owner,
                ..View::held(reason)
            },
            Some(Ok(permit)) => {
                // A child keeps its one adoption across permits; only a member is seeded anew.
                let candidate = match self.execution_child(channel) {
                    Some(Ok(child)) => child.candidate,
                    _ => {
                        let selected = BTreeSet::from([channel]);
                        let root = crate::config::runtime_root();
                        let state = adoption::stored(root.as_deref(), &selected)[&channel];
                        self.seed_candidate(channel, state)
                    }
                };
                View {
                    permit: Ok(permit),
                    candidate,
                    retained: None,
                    temporary: false,
                    remote_owner: None,
                }
            }
        };
        self.execution
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(channel, view);
    }

    pub fn suspend_execution(&self, channel: u64, reason: String, temporary: bool) {
        self.suspend_execution_view(channel, reason, temporary, None);
    }

    pub fn suspend_execution_observation(
        &self,
        channel: u64,
        error: super::ownership::execution::ReadError,
    ) {
        self.suspend_execution_view(channel, error.reason, error.temporary, error.remote_owner);
    }

    fn suspend_execution_view(
        &self,
        channel: u64,
        reason: String,
        temporary: bool,
        remote_owner: Option<(String, bool)>,
    ) {
        use super::ownership::execution::View;
        let _install = self
            .execution_install
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let old = self.execution(channel);
        let prior = old.as_ref().and_then(View::verified);
        if let Some(prior) = &prior {
            if temporary {
                prior.gate().uncertain();
            } else {
                prior.gate().close();
            }
        }
        let candidate = old
            .map(|view| view.candidate)
            .unwrap_or_else(|| View::held(reason.clone()).candidate);
        self.execution
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                channel,
                View {
                    permit: Err(reason),
                    candidate,
                    retained: prior.filter(|_| temporary),
                    temporary,
                    remote_owner,
                },
            );
    }

    pub fn resume_execution(
        &self,
        channel: u64,
        next: Option<&Arc<super::ownership::execution::OwnerPermit>>,
    ) -> bool {
        use super::ownership::execution::View;
        let _install = self
            .execution_install
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(old) = self.execution(channel) else {
            return false;
        };
        let Some(next) = next else {
            if old.verified().is_some() {
                return false;
            }
            self.execution
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&channel);
            return true;
        };
        let Some(prior) = old.verified() else {
            return false;
        };
        let restored = if prior.same_execution(next) {
            Some(prior)
        } else {
            prior.first_binding(next)
        };
        let Some(restored) = restored else {
            return false;
        };
        if restored.gate().current().epoch().is_none() && restored.gate().reacquired().is_none() {
            return false;
        }
        self.execution
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                channel,
                View {
                    permit: Ok(restored),
                    candidate: old.candidate,
                    retained: None,
                    temporary: false,
                    remote_owner: None,
                },
            );
        true
    }

    /// Every selected channel starts in `state`, as `seeded` would leave it on the home.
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

fn sites(
    config: &Config,
    selected: &BTreeSet<u64>,
) -> Result<(Site, Option<String>, BTreeMap<u64, Site>)> {
    let cluster = &config.cluster;
    if !cluster.enabled {
        return Ok(Default::default());
    }
    let preferred = normalized_id(cluster.gateway_preferred_instance_id.as_deref());
    let local = normalized_id(cluster.instance_id.as_deref());
    let judge = |home: &str| {
        if Some(home) == local {
            Site::Home
        } else {
            Site::Foreign {
                home: home.to_owned(),
            }
        }
    };
    let mut sites = BTreeMap::new();
    for (id, provider, channel, home) in agent_bindings(config) {
        if home.is_some() && home != preferred {
            let provider = channel.provider().unwrap_or_else(|| provider.to_owned());
            ensure!(
                !matches!(
                    provider.trim().to_ascii_lowercase().as_str(),
                    "antigravity" | "agy"
                ),
                "agy channel {id} does not support non-preferred o_home"
            );
        }
        if !selected.contains(&id) {
            continue;
        }
        let Some(home) = home.or(preferred) else {
            anyhow::bail!(
                "tui_o.writer.channels needs cluster.gateway_preferred_instance_id or o_home for channel {id}"
            );
        };
        let site = judge(home);
        if let Some(previous) = sites.insert(id, site.clone()) {
            ensure!(previous == site, "channel {id} has conflicting O homes");
        }
    }
    ensure!(
        selected.is_empty() || local.is_some(),
        "tui_o.writer.channels needs cluster.instance_id"
    );
    Ok((
        preferred.map(judge).unwrap_or(Site::Unassigned),
        local.map(str::to_owned),
        sites,
    ))
}

pub fn install(config: &Config) -> Result<()> {
    crate::services::session_host::surface_policy::install_relation(super::cutover::relation);
    let candidate = BootChannels::validate(config)?;
    super::writer::host::install_fresh_start_checks();
    let installed = match BOOT.get() {
        Some(installed) => installed,
        None => {
            let root = crate::config::runtime_root();
            let seeded = children::seeded_from_store(candidate.clone(), config, root.as_deref())?;
            seeded.refuse_explicit_off(config)?;
            BOOT.get_or_init(|| seeded)
        }
    };
    ensure!(
        installed == &candidate,
        "tui_o.writer.channels or tui_o.writer.dormant_channels requires a process restart"
    );
    Ok(())
}

pub fn boot() -> Option<&'static BootChannels> {
    BOOT.get()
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

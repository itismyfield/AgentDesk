//! Concrete Unbound reads and their publication identity; no start or cleanup authority.
use super::super::{Activity, LivePorts, Observed, Watch, lock, observed};
use super::hold_leaf::{self, HoldLeaf};
use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{HostedLookupKey, load_hosted_execution_pg};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::{SharedData, inflight, org_schema, runtime_store};
use crate::services::platform::tmux::session_inventory::{Observation, observe_inventory};
use crate::services::tmux_common;
use crate::services::tui_o::writer::binding::ChannelBindingLog;
use poise::serenity_prelude::ChannelId;
use std::sync::{Arc, Mutex, Weak};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::services::discord) struct LocalTrace {
    pub(in crate::services::discord) marker: HostKindMarker,
    pub(in crate::services::discord) runtime: Result<Option<RuntimeHandoffKind>, String>,
    pub(in crate::services::discord) process: Option<u32>,
}
pub(in crate::services::discord) fn marker_path(name: &str, extension: &str) -> std::path::PathBuf {
    let legacy = std::path::PathBuf::from(tmux_common::legacy_tmp_session_path(name, extension));
    match (tmux_common::persistent_sessions_dir(), legacy.file_name()) {
        (Some(dir), Some(filename)) => dir.join(filename),
        _ => legacy,
    }
}
pub(in crate::services::discord) fn local_trace(name: &str) -> LocalTrace {
    let runtime = {
        let extension = tmux_common::TMUX_RUNTIME_KIND_TEMP_EXT;
        let canonical = marker_path(name, extension);
        let legacy =
            std::path::PathBuf::from(tmux_common::legacy_tmp_session_path(name, extension));
        let read = std::fs::read_to_string(&canonical).or_else(|error| {
            if error.kind() == std::io::ErrorKind::NotFound && canonical != legacy {
                std::fs::read_to_string(&legacy)
            } else {
                Err(error)
            }
        });
        match read {
            Ok(raw) => RuntimeHandoffKind::from_str(&raw)
                .map(Some)
                .ok_or_else(|| "unrecognized runtime marker".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    };
    let marker = match std::fs::read_to_string(marker_path(name, "host_kind")) {
        Ok(raw) => match HostKind::from_persisted(raw.trim()) {
            Some(kind) => HostKindMarker::Known(kind),
            None => HostKindMarker::Unrecognized(raw),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => HostKindMarker::Absent,
        Err(error) => HostKindMarker::ReadFailed(error.to_string()),
    };
    LocalTrace {
        marker,
        runtime,
        process: crate::services::session_backend::process_session_pid(name),
    }
}
fn read_optional(path: Option<std::path::PathBuf>) -> Result<Option<Vec<u8>>, String> {
    let path = path.ok_or("runtime path unavailable")?;
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}
// Preserve registration precedence without config hardening or recovery-catalog mutation.
pub(in crate::services::discord) fn registrations() -> Result<Vec<RegisteredChannelBinding>, String>
{
    let mut bindings = BTreeMap::new();
    if let Some(bytes) = read_optional(runtime_store::org_schema_path())? {
        let text = std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
        let schema = org_schema::parse_org_schema(text)?;
        if let Some(by_id) = schema
            .channels
            .as_ref()
            .and_then(|channels| channels.by_id.as_ref())
        {
            for (id, binding) in by_id {
                let Ok(channel_id) = id.parse::<u64>() else {
                    continue;
                };
                if let Some(owner_provider) = binding
                    .provider
                    .as_deref()
                    .or_else(|| {
                        schema
                            .agents
                            .get(&binding.agent)
                            .and_then(|agent| agent.provider.as_deref())
                    })
                    .and_then(ProviderKind::from_str)
                    .filter(ProviderKind::is_supported)
                {
                    bindings.insert(
                        channel_id,
                        RegisteredChannelBinding {
                            channel_id,
                            owner_provider,
                            fallback_name: None,
                        },
                    );
                }
            }
        }
    }
    let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
    let config = if let Some(config) = crate::config::snapshot() {
        Some(config)
    } else {
        let path = crate::config::config_path::config_path_in(&root);
        read_optional(Some(path.clone()))?
            .map(|bytes| {
                serde_yaml::from_slice::<Config>(&bytes)
                    .map(Arc::new)
                    .map_err(|error| {
                        crate::config::config_path::warn_unloadable(&path, format_args!("{error}"));
                        error.to_string()
                    })
            })
            .transpose()?
    };
    if let Some(config) = config {
        for agent in &config.agents {
            for (key, channel) in agent.channels.iter() {
                if crate::services::provider::intern_provider_id(key).is_none() {
                    continue;
                }
                let Some(id) = channel.channel_id().and_then(|id| id.parse::<u64>().ok()) else {
                    continue;
                };
                let provider = channel.provider().unwrap_or_else(|| agent.provider.clone());
                let Some(owner_provider) =
                    ProviderKind::from_str(&provider).filter(ProviderKind::is_supported)
                else {
                    continue;
                };
                let fallback_name = channel
                    .channel_name()
                    .or_else(|| channel.aliases().into_iter().next());
                bindings.insert(
                    id,
                    RegisteredChannelBinding {
                        channel_id: id,
                        owner_provider,
                        fallback_name,
                    },
                );
            }
        }
    }
    Ok(bindings.into_values().collect())
}
#[derive(Clone)]
pub(in crate::services::discord) struct Files {
    fallback: Vec<RegisteredChannelBinding>,
    bindings: Vec<BindingEvent>,
    metadata: binding_metadata::Snapshot,
    pub(in crate::services::discord) candidates: Result<Candidates, String>,
    pub(in crate::services::discord) row: Result<Option<InflightTurnState>, String>,
    pub(in crate::services::discord) row_identity: String,
    seq: u64,
    seq_watch: tokio::sync::watch::Receiver<u64>,
    pub(in crate::services::discord) traces: BTreeMap<String, LocalTrace>,
    pub(in crate::services::discord) recovered: Option<String>,
}
impl Files {
    fn collect(
        provider: &ProviderKind,
        channel: u64,
        core: Option<&str>,
        ports: &LivePorts,
    ) -> Result<Self, String> {
        ports.scoped(|| {
            let fallback = registrations()?;
            let shadow = match provider {
                ProviderKind::Claude => ShadowProvider::Claude,
                _ => ShadowProvider::Codex,
            };
            let log = ChannelBindingLog::new(channel, shadow);
            let bindings = log.binding_events_since(channel, 0)?;
            let candidates = observe_candidates(channel, provider, core, &fallback, &log);
            let metadata = binding_metadata::collect(channel, provider, &bindings, &candidates)?;
            let candidates = candidates.and_then(|mut candidates| {
                metadata.supplement(&mut candidates)?;
                Ok(candidates)
            });
            let row = inflight::load_inflight_state_read_only_result(provider, channel);
            let row_identity = serde_json::to_string(&row).map_err(|e| e.to_string())?;
            let traces = candidates
                .as_ref()
                .map(|c| {
                    c.names
                        .iter()
                        .map(|c| (c.name.clone(), local_trace(&c.name)))
                        .collect()
                })
                .unwrap_or_default();
            let seq_watch =
                crate::services::tui_prompt_dedupe::binding_events::subscribe_binding_events(
                    channel,
                )
                .map_err(|e| e.to_string())?;
            let seq = *seq_watch.borrow();
            Ok(Self {
                fallback,
                bindings,
                metadata,
                candidates,
                row,
                row_identity,
                seq,
                seq_watch,
                traces,
                recovered: None,
            })
        })
    }
    fn include_legacy(&mut self, proof: &legacy_divergence::Proof) -> Result<(), String> {
        let candidates = self.candidates.as_mut().map_err(|error| error.clone())?;
        if !candidates
            .names
            .iter()
            .any(|candidate| candidate.name == proof.name)
        {
            candidates.names.push(Candidate {
                name: proof.name.clone(),
                origin: Origin::Canonical,
            });
        }
        self.traces
            .insert(proof.name.clone(), local_trace(&proof.name));
        Ok(())
    }
    pub(in crate::services::discord) fn same(&self, other: &Self) -> bool {
        self.fallback == other.fallback
            && self.bindings == other.bindings
            && self.metadata == other.metadata
            && self.candidates == other.candidates
            && self.row_identity == other.row_identity
            && self.seq == other.seq
            && self.traces == other.traces
            && self.recovered == other.recovered
    }

    fn context_changed(&self, other: &Self) -> Option<&'static str> {
        let checks = [
            (self.fallback == other.fallback, "fallback"),
            (self.bindings == other.bindings, "binding.events"),
            (self.metadata == other.metadata, "binding.metadata"),
            (self.candidates == other.candidates, "candidates"),
            (self.seq == other.seq, "binding.seq"),
            (self.traces == other.traces, "local_trace"),
            (self.recovered == other.recovered, "recovered"),
        ];
        checks
            .into_iter()
            .find_map(|(same, field)| (!same).then_some(field))
    }

    fn binding_only(&self) -> bool {
        matches!(self.row, Ok(None))
            && self.candidates.as_ref().is_ok_and(|candidates| {
                candidates.current.is_none()
                    && !candidates.conflict
                    && !candidates.inflight
                    && !candidates.names.is_empty()
                    && candidates
                        .names
                        .iter()
                        .all(|c| matches!(c.origin, Origin::Binding(_)))
            })
    }

    fn recover(&mut self, name: &str) -> Result<(), String> {
        if !self.binding_only() {
            return Err("canonical recovery inputs changed".into());
        }
        let candidates = self.candidates.as_mut().map_err(|error| error.clone())?;
        candidates.current = Some(name.into());
        candidates.names.push(Candidate {
            name: name.into(),
            origin: Origin::Canonical,
        });
        self.traces.insert(name.into(), local_trace(name));
        self.recovered = Some(name.into());
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct CoreExecutionBasis {
    present: bool,
    channel_name: Option<String>,
    session_id: Option<String>,
    cleared: bool,
}
impl CoreExecutionBasis {
    fn from_session(
        session: Option<&crate::services::discord::session_runtime::DiscordSession>,
    ) -> Self {
        Self {
            present: session.is_some(),
            channel_name: session.and_then(|s| s.channel_name.clone()),
            session_id: session.and_then(|s| s.session_id.clone()),
            cleared: session.is_some_and(|s| s.cleared),
        }
    }
    fn changed(&self, other: &Self) -> Option<&'static str> {
        if self.present != other.present {
            Some("core.present")
        } else if self.channel_name != other.channel_name {
            Some("core.channel_name")
        } else if self.session_id != other.session_id {
            Some("core.session_id")
        } else if self.cleared != other.cleared {
            Some("core.cleared")
        } else {
            None
        }
    }
}
#[derive(Clone)]
pub(in crate::services::discord) struct Snapshot {
    shared: Weak<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    pub(in crate::services::discord) basis: Option<String>,
    core_basis: CoreExecutionBasis,
    runtime_root: Option<std::path::PathBuf>,
    config: Arc<Config>,
    pub(in crate::services::discord) files: Files,
    pub(in crate::services::discord) exact: HostedLookup,
    pub(in crate::services::discord) canonical: HostedLookup,
    legacy_absence: Option<Result<Box<legacy_divergence::Proof>, String>>,
    canonical_target: Option<Result<canonical_target::CanonicalTarget, String>>,
    herdr_vacancy: Option<Result<Box<herdr_vacancy::Vacancy>, String>>,
    pub(in crate::services::discord) owners: BTreeMap<String, Option<u64>>,
    pub(in crate::services::discord) ownership: Option<ownership::OwnerInputs>,
    ports: Arc<LivePorts>,
}
impl Snapshot {
    pub(in crate::services::discord) async fn collect(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        ports: Arc<LivePorts>,
    ) -> Result<Self, String> {
        let config = crate::config_live_reload::current().ok_or("host config unavailable")?;
        let runtime_root = crate::config::runtime_root();
        let core_basis = {
            let core = shared.core.lock().await;
            CoreExecutionBasis::from_session(core.sessions.get(&channel))
        };
        let basis = core_basis.channel_name.clone();
        let (worker_ports, worker_provider, worker_basis) =
            (ports.clone(), provider.clone(), basis.clone());
        let mut files = tokio::task::spawn_blocking(move || {
            Files::collect(
                &worker_provider,
                channel.get(),
                worker_basis.as_deref(),
                &worker_ports,
            )
        })
        .await
        .map_err(|e| e.to_string())??;
        #[cfg(any(test, feature = "test-support"))]
        live_snapshot_hook_test_support::after_files(channel.get()).await;
        let pool = shared.pg_pool.as_ref().ok_or("database unavailable")?;
        let canonical_target = if files.binding_only()
            && local_registration(&config, channel.get(), provider)
        {
            Some(canonical_target::collect(pool, provider, &shared.token_hash, channel.get()).await)
        } else {
            None
        };
        if let Some(Ok(target)) = &canonical_target {
            files.recover(&target.name)?;
        }
        let name = files
            .candidates
            .as_ref()
            .map_err(Clone::clone)?
            .current
            .as_deref();
        let exact = match name {
            Some(name) => {
                let key =
                    adk_session::build_namespaced_session_key(&shared.token_hash, provider, name);
                load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(&key)).await
            }
            None => HostedLookup::Missing,
        };
        let channel_text = channel.to_string();
        let identity = CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &shared.token_hash,
            channel_id: &channel_text,
        };
        let canonical = load_hosted_execution_pg(
            pool,
            HostedLookupKey::Canonical {
                provider: provider.as_str(),
                identity,
            },
        )
        .await;
        let legacy_absence = match name {
            Some(name)
                if exact != canonical && local_registration(&config, channel.get(), provider) =>
            {
                Some(
                    Box::pin(legacy_divergence::collect(
                        pool,
                        provider,
                        &shared.token_hash,
                        channel.get(),
                        name,
                        &exact,
                        &canonical,
                    ))
                    .await
                    .map(Box::new),
                )
            }
            _ => None,
        };
        if let Some(Ok(proof)) = &legacy_absence {
            files.include_legacy(proof)?;
        }
        let herdr_vacancy = herdr_vacancy::collect(pool, provider, channel.get(), &exact).await;
        Ok(Self {
            shared: Arc::downgrade(shared),
            provider: provider.clone(),
            channel,
            basis,
            core_basis,
            runtime_root,
            config,
            files,
            exact,
            canonical,
            legacy_absence,
            canonical_target,
            herdr_vacancy,
            owners: BTreeMap::new(),
            ownership: None,
            ports,
        })
    }
    pub(in crate::services::discord) async fn collect_pair(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        ports: Arc<LivePorts>,
    ) -> Result<(Self, Observation, Self), String> {
        let membership = ownership::Membership::collect(shared).await?;
        let epoch = ownership::epoch()?;
        let mut before = Self::collect(shared, provider, channel, ports.clone()).await?;
        let inventory = tokio::task::spawn_blocking(move || observe_inventory(channel.get()))
            .await
            .map_err(|e| e.to_string())?;
        let mut names: Vec<_> = before
            .files
            .candidates
            .as_ref()
            .map_err(Clone::clone)?
            .names
            .iter()
            .map(|c| c.name.clone())
            .collect();
        if let Inventory::Sessions(live) = &inventory.inventory {
            names.extend(live.iter().cloned());
        }
        names.sort();
        names.dedup();
        let first = ownership::OwnerInputs::collect(
            shared,
            membership.clone(),
            epoch,
            &names,
            before.ports.clone(),
        )
        .await?;
        before.owners = first.effective_owners(channel.get());
        before.ownership = Some(first);
        let mut after = Self::collect(shared, provider, channel, ports).await?;
        let next =
            ownership::OwnerInputs::collect(shared, membership, epoch, &names, after.ports.clone())
                .await?;
        after.owners = next.effective_owners(channel.get());
        after.ownership = Some(next);
        Ok((before, inventory, after))
    }
    pub(in crate::services::discord) fn same_inputs(&self, other: &Self) -> bool {
        self.runtime_root == other.runtime_root
            && self.basis == other.basis
            && Arc::ptr_eq(&self.config, &other.config)
            && self.files.same(&other.files)
            && self.exact == other.exact
            && self.canonical == other.canonical
            && self.legacy_absence == other.legacy_absence
            && self.canonical_target == other.canonical_target
            && self.herdr_vacancy == other.herdr_vacancy
            && match (&self.ownership, &other.ownership) {
                (Some(old), Some(new)) => old.same(new),
                (None, None) => true,
                _ => false,
            }
    }
    pub(in crate::services::discord) fn same_inflight_inputs(
        &self,
        other: &Self,
        phase: &'static str,
    ) -> Result<inflight_identity::Kind, inflight_diagnostics::Rejection> {
        use inflight_diagnostics::Rejection;
        let changed = |field| Rejection::InputsChanged { phase, field };
        let checks = [
            (
                self.provider == other.provider
                    && self.channel == other.channel
                    && Weak::ptr_eq(&self.shared, &other.shared),
                "namespace",
            ),
            (self.runtime_root == other.runtime_root, "runtime_root"),
            (Arc::ptr_eq(&self.config, &other.config), "config"),
            (self.exact == other.exact, "db.exact"),
            (self.canonical == other.canonical, "db.canonical"),
            (
                self.legacy_absence == other.legacy_absence,
                "db.legacy_absence",
            ),
            (
                self.canonical_target == other.canonical_target,
                "db.canonical_target",
            ),
        ];
        if let Some(field) = checks
            .into_iter()
            .find_map(|(same, field)| (!same).then_some(field))
        {
            return Err(changed(field));
        }
        if let Some(field) = self
            .core_basis
            .changed(&other.core_basis)
            .or_else(|| self.files.context_changed(&other.files))
        {
            return Err(changed(field));
        }
        match (&self.ownership, &other.ownership) {
            (Some(a), Some(b)) => {
                if let Some(field) = a.changed_field(b) {
                    return Err(changed(field));
                }
            }
            _ => return Err(changed("owner.membership")),
        }
        inflight_identity::compare(&self.files, &other.files, phase)
    }
    pub(in crate::services::discord) fn verdict(
        &self,
        shared: &SharedData,
        inventory: &Inventory,
    ) -> Verdict {
        let mut candidates = self.files.candidates.clone();
        let mut inventory = inventory.clone();
        if matches!(self.scope(shared).result, Scope::LocalInventory)
            && let (Some(owners), Ok(candidates)) = (&self.ownership, &mut candidates)
            && !candidates.inflight
        {
            let completed: Vec<_> = owners
                .completed_scheduled_names(self.channel.get())
                .into_iter()
                .filter(|name| {
                    !candidates.names.iter().any(|candidate| {
                        candidate.name == *name && !matches!(candidate.origin, Origin::Binding(_))
                    })
                })
                .collect();
            candidates
                .names
                .retain(|candidate| !completed.contains(&candidate.name.as_str()));
            if let Inventory::Sessions(names) = &mut inventory {
                names.retain(|name| !completed.contains(&name.as_str()));
            }
        }
        let inventory_names = match &inventory {
            Inventory::Sessions(names) => names.as_slice(),
            Inventory::Empty(_) | Inventory::ProbeFailed(_) => &[],
        };
        let conflict = self.ownership.as_ref().is_some_and(|owners| {
            inventory_names
                .iter()
                .map(String::as_str)
                .chain(
                    candidates
                        .iter()
                        .flat_map(|c| c.names.iter().map(|c| c.name.as_str())),
                )
                .any(|name| owners.local_conflict(name))
        });
        let verdict = if conflict {
            // Conflicting exact claims keep the existing watcher Hold for every consumer.
            Verdict::Hold("watcher_unbound")
        } else {
            decide_unbound(
                candidates,
                self.scope(shared),
                &inventory,
                &self.effective_owners(),
            )
        };
        if matches!(verdict, Verdict::Absent(_))
            && (self.files.recovered.is_some() || matches!(self.legacy_absence, Some(Ok(_))))
            && !self.ownership.as_ref().is_some_and(|owners| {
                self.files
                    .candidates
                    .as_ref()
                    .is_ok_and(|c| owners.nonces_valid(c.names.iter().map(|c| c.name.as_str())))
            })
        {
            Verdict::Hold("probe_failed")
        } else {
            verdict
        }
    }
    pub(in crate::services::discord) fn effective_owners(&self) -> BTreeMap<String, Option<u64>> {
        self.owners.clone()
    }
    fn memory_current(&self) -> bool {
        let Some(shared) = self.shared.upgrade() else {
            return false;
        };
        if shared
            .tmux_watchers
            .channel_binding(&self.channel)
            .is_some()
            || crate::config::runtime_root() != self.runtime_root
        {
            return false;
        }
        let Ok(core) = shared.core.try_lock() else {
            return false;
        };
        if core
            .sessions
            .get(&self.channel)
            .and_then(|s| s.channel_name.as_ref())
            != self.basis.as_ref()
        {
            return false;
        }
        drop(core);
        if !crate::config_live_reload::current()
            .is_some_and(|config| Arc::ptr_eq(&config, &self.config))
        {
            return false;
        }
        *self.files.seq_watch.borrow() == self.files.seq
            && self
                .ownership
                .as_ref()
                .is_none_or(ownership::OwnerInputs::current)
    }
    fn inflight_memory_current(&self) -> Result<(), inflight_diagnostics::Rejection> {
        use inflight_diagnostics::Rejection;
        let reject = |field| Rejection::Superseded {
            phase: "publication_fence",
            field,
        };
        let shared = self.shared.upgrade().ok_or_else(|| reject("runtime"))?;
        if shared
            .tmux_watchers
            .channel_binding(&self.channel)
            .is_some()
        {
            return Err(reject("watcher_installed"));
        }
        if crate::config::runtime_root() != self.runtime_root {
            return Err(reject("runtime_root"));
        }
        let core = shared.core.try_lock().map_err(|_| reject("core_busy"))?;
        if let Some(field) = self.core_basis.changed(&CoreExecutionBasis::from_session(
            core.sessions.get(&self.channel),
        )) {
            return Err(reject(field));
        }
        drop(core);
        if !crate::config_live_reload::current()
            .is_some_and(|config| Arc::ptr_eq(&config, &self.config))
        {
            return Err(reject("config"));
        }
        if *self.files.seq_watch.borrow() != self.files.seq {
            return Err(reject("binding.seq"));
        }
        let owners = self
            .ownership
            .as_ref()
            .ok_or_else(|| reject("owner.membership"))?;
        owners
            .with_current(|| ())
            .map_err(|field| Rejection::collected("publication_fence", field))?;
        if let Some(field) = owners.files_changed_field() {
            return Err(reject(field));
        }
        Ok(())
    }
    async fn revalidate(&self, namespace: &Observation) -> bool {
        self.revalidate_with(namespace, inflight_identity::Comparison::Strict)
            .await
            .is_ok()
    }
    async fn revalidate_inflight(
        &self,
        namespace: &Observation,
    ) -> Result<(inflight_identity::Kind, Vec<&'static str>), inflight_diagnostics::Rejection> {
        let files = self
            .revalidate_with(namespace, inflight_identity::Comparison::Inflight)
            .await?;
        let kind = inflight_identity::compare(&self.files, &files, "publication_files")?;
        Ok((kind, inflight_identity::ignored(&self.files, &files)))
    }
    async fn revalidate_with(
        &self,
        namespace: &Observation,
        comparison: inflight_identity::Comparison,
    ) -> Result<Files, inflight_diagnostics::Rejection> {
        use inflight_diagnostics::Rejection;
        let fence = || Rejection::Superseded {
            phase: "publication_fence",
            field: "memory",
        };
        let shared = self.shared.upgrade().ok_or_else(fence)?;
        comparison.memory(self)?;
        let (before, fresh, next) =
            Self::collect_pair(&shared, &self.provider, self.channel, self.ports.clone())
                .await
                .map_err(|error| Rejection::collected("publication_pair", &error))?;
        comparison.snapshots(&before, &next, "publication_pair")?;
        comparison.snapshots(self, &next, "publication_pinned")?;
        if !namespace.same_namespace(&fresh)
            || namespace.inventory != fresh.inventory
            || !fresh.current()
        {
            return Err(Rejection::InputsChanged {
                phase: "publication_pair",
                field: "inventory.namespace",
            });
        }
        #[cfg(any(test, feature = "test-support"))]
        if matches!(comparison, inflight_identity::Comparison::Inflight) {
            live_snapshot_hook_test_support::after_files(self.channel.get()).await;
        }
        // Re-read files after the last DB/inventory await; final publication has no await.
        let mut files = Files::collect(
            &self.provider,
            self.channel.get(),
            self.basis.as_deref(),
            &self.ports,
        )
        .map_err(|_| Rejection::ReadFailed {
            phase: "publication_files",
            field: "files",
        })?;
        if let Some(name) = &self.files.recovered {
            files.recover(name).map_err(|_| Rejection::InputsChanged {
                phase: "publication_files",
                field: "recovered",
            })?;
        }
        if let Some(Ok(proof)) = &self.legacy_absence {
            files
                .include_legacy(proof)
                .map_err(|_| Rejection::InputsChanged {
                    phase: "publication_files",
                    field: "legacy",
                })?;
        }
        comparison.files(&self.files, &files, "publication_files")?;
        comparison.memory(self)?;
        Ok(files)
    }
    fn notice(
        &self,
        shared: &SharedData,
        answer: Observed,
        hold: Option<&HoldLeaf>,
    ) -> super::super::notice_identity::NoticeObservation {
        use super::super::notice_identity::{ExecutionIdentity, NoticeObservation};
        let label = self
            .files
            .candidates
            .as_ref()
            .ok()
            .and_then(|c| c.current.as_deref());
        let mut notice = NoticeObservation::bound(answer.reason, label);
        notice.hold_leaf = hold.map(HoldLeaf::leaf);
        if let HostedLookup::Found(found) = &self.canonical
            && let HostedRecord::Known(record) = &found.record
        {
            let owner = &record.owner;
            let node = crate::config::session_hosts::local_node();
            let root = self.runtime_root.as_ref().map(|p| p.display().to_string());
            if local_owner(
                owner,
                &self.provider,
                self.channel.get(),
                &shared.token_hash,
                &owner.logical_key,
                node.as_deref(),
            ) && root.as_deref() == Some(owner.runtime_root.as_str())
                && label.is_none_or(|label| label == owner.logical_key)
                && (self.exact == self.canonical || self.exact == HostedLookup::Missing)
            {
                notice.identity = ExecutionIdentity::Nonce(record.execution_nonce.clone());
                notice.target_label = Some(owner.logical_key.clone());
            } else {
                notice.identity = ExecutionIdentity::Unresolved;
                notice.target_label = None;
            }
        }
        notice
    }
    pub(in crate::services::discord) fn scope(&self, shared: &SharedData) -> HostScope {
        let candidates = self.files.candidates.as_ref().ok();
        let name = candidates.and_then(|c| c.current.as_deref());
        let hold = |reason| HostScope {
            channel: self.channel.get(),
            provider: self.provider.clone(),
            name: name.unwrap_or_default().into(),
            result: Scope::Hold(reason),
        };
        let Some(name) = name else {
            let registered =
                self.files.fallback.iter().any(|r| {
                    r.channel_id == self.channel.get() && r.owner_provider == self.provider
                });
            return if registered
                && candidates.is_some_and(|c| c.names.is_empty() && !c.inflight)
                && matches!(self.files.row, Ok(None))
                && self.exact == HostedLookup::Missing
                && self.canonical == HostedLookup::Missing
                && local_registration(&self.config, self.channel.get(), &self.provider)
            {
                HostScope {
                    result: Scope::LocalNameless,
                    ..hold("unused")
                }
            } else {
                hold("current_unresolved")
            };
        };
        for (candidate, trace) in &self.files.traces {
            if candidate == name {
                continue;
            }
            if trace.runtime.is_err() || matches!(trace.marker, HostKindMarker::ReadFailed(_)) {
                return hold("probe_failed");
            }
            if trace.process.is_some()
                || !matches!(
                    trace.marker,
                    HostKindMarker::Absent | HostKindMarker::Known(HostKind::Tmux)
                )
                || matches!(trace.runtime, Ok(Some(RuntimeHandoffKind::ProcessBackend)))
            {
                return hold("foreign_candidate_trace");
            }
        }
        let Some(trace) = self.files.traces.get(name) else {
            return hold("probe_failed");
        };
        let Ok(runtime) = trace.runtime else {
            return hold("probe_failed");
        };
        let key =
            adk_session::build_namespaced_session_key(&shared.token_hash, &self.provider, name);
        let owner = HostedOwner {
            provider: self.provider.as_str().into(),
            discord_token_hash: shared.token_hash.clone(),
            channel_id: self.channel.to_string(),
            logical_key: name.into(),
            owner_node: crate::config::session_hosts::local_node().unwrap_or_default(),
            runtime_root: self
                .runtime_root
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        };
        host_scope(HostReads {
            channel: self.channel.get(),
            provider: &self.provider,
            token_hash: &shared.token_hash,
            name,
            config: &self.config,
            expected_owner: &owner,
            exact_key: &key,
            exact: &self.exact,
            canonical: &self.canonical,
            legacy_absence: matches!(self.legacy_absence, Some(Ok(_))),
            herdr_legacy_vacant: matches!(self.herdr_vacancy, Some(Ok(_))),
            evidence: Ok(raw_evidence(
                Some(key.clone()),
                Some(name.into()),
                &self.exact,
                trace.marker.clone(),
                runtime,
                trace.process.is_some(),
            )),
            marker: trace.marker.clone(),
            inflight: &self.files.row,
        })
    }
}

pub(in crate::services::discord) struct Stamp {
    shared: Weak<SharedData>,
    channel: ChannelId,
    basis: Option<String>,
    config: Option<Arc<Config>>,
    runtime_root: Option<std::path::PathBuf>,
    generation: u64,
    revision: u64,
    pub(in crate::services::discord) snapshot: Option<Snapshot>,
    pub(in crate::services::discord) namespace: Option<Observation>,
    superseded: bool,
    pub(in crate::services::discord) notice: super::super::notice_identity::NoticeObservation,
}
#[path = "canonical_target.rs"]
mod canonical_target;
#[path = "completed_scheduled.rs"]
mod completed_scheduled;
#[path = "inflight_bound.rs"]
pub(in crate::services::discord) mod inflight_bound;
#[path = "inflight_diagnostics.rs"]
pub(in crate::services::discord) mod inflight_diagnostics;
#[path = "inflight_identity.rs"]
pub(in crate::services::discord) mod inflight_identity;
#[path = "legacy_divergence.rs"]
mod legacy_divergence;
#[path = "live_ownership.rs"]
mod ownership;
#[path = "live_publication.rs"]
mod publication;
#[cfg(any(test, feature = "test-support"))]
#[path = "publication_hook_test_support.rs"]
pub(in crate::services::discord) mod publication_hook_test_support;

pub(in crate::services::discord) async fn read(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    watch: Arc<Mutex<Watch>>,
) -> (Observed, Stamp) {
    // Invalidate before the first core, DB or tmux await; old workers cannot install afterwards.
    let (generation, revision) = {
        let mut guard = lock(&watch);
        guard.key = None;
        guard.outcome = super::super::Outcome::Rebuilding;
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
        || super::super::notice_identity::NoticeObservation::bound(answer.reason, None),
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
    };
    if stamp.publish(&watch, || ()).await.is_none() {
        answer = observed(Activity::Unknown, "superseded");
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

#[cfg(test)]
#[path = "live_tests.rs"]
pub(in crate::services::discord::turn_presence::activity) mod tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "live_snapshot_hook_test_support.rs"]
pub(in crate::services::discord) mod live_snapshot_hook_test_support;

#[cfg(test)]
#[path = "live_fixture_test_support.rs"]
pub(in crate::services::discord) mod fixture_tests;

impl super::super::Reading {
    /// Only a revalidated local Legacy absence releases queue admission, never teardown.
    pub(in crate::services::discord) async fn local_legacy_absence_for_start(
        &self,
        name: Option<&str>,
    ) -> bool {
        let proved = self
            .unbound
            .as_ref()
            .and_then(|stamp| stamp.snapshot.as_ref())
            .is_some_and(|snapshot| {
                matches!(snapshot.legacy_absence, Some(Ok(_)))
                    && snapshot.files.candidates.as_ref().is_ok_and(|c| {
                        c.current.is_some()
                            && name.is_none_or(|name| c.current.as_deref() == Some(name))
                    })
            });
        self.observed == observed(Activity::Idle, "no_session")
            && proved
            && self.publish_if_current(|| ()).await.is_some()
    }
}

#[cfg(test)]
#[path = "live_snapshot_tests.rs"]
mod snapshot_tests;

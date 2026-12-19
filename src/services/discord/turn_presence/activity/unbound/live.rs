//! Concrete Unbound reads and their publication identity; no start or cleanup authority.
use super::super::{Activity, LivePorts, Observed, Watch, lock, observed};
use super::hold_leaf::{self, HoldLeaf};
use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{HostedLookupKey, load_hosted_execution_pg};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::pg_wakeup::{self, FALLBACK, Subscription, Topic};
use crate::services::discord::{SharedData, inflight, runtime_store};
use crate::services::platform::tmux::session_inventory::{Observation, observe_inventory};
use crate::services::{
    session_host, tmux_common,
    tui_o::writer::binding::{BindingEvents, ChannelBindingLog},
};
use poise::serenity_prelude::ChannelId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use tokio::time::Instant;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalTrace {
    pub marker: HostKindMarker,
    pub runtime: Result<Option<RuntimeHandoffKind>, String>,
    pub process: Option<u32>,
}
pub fn marker_path(name: &str, extension: &str) -> std::path::PathBuf {
    let legacy = std::path::PathBuf::from(session_host::legacy_tmp_session_path(name, extension));
    match (session_host::persistent_sessions_dir(), legacy.file_name()) {
        (Some(dir), Some(filename)) => dir.join(filename),
        _ => legacy,
    }
}
pub fn local_trace(name: &str) -> LocalTrace {
    let runtime = {
        let extension = tmux_common::TMUX_RUNTIME_KIND_TEMP_EXT;
        let canonical = marker_path(name, extension);
        let legacy =
            std::path::PathBuf::from(session_host::legacy_tmp_session_path(name, extension));
        let read = std::fs::read_to_string(&canonical).or_else(|error| {
            if error.kind() == std::io::ErrorKind::NotFound && canonical != legacy {
                std::fs::read_to_string(&legacy)
            } else {
                Err(error)
            }
        });
        match read {
            Ok(raw) => RuntimeHandoffKind::from_label(&raw)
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
// Preserve registration precedence without config hardening or recovery-catalog mutation.
pub fn registrations() -> Result<Arc<[RegisteredChannelBinding]>, String> {
    let org_path = runtime_store::org_schema_path().ok_or("runtime path unavailable")?;
    let bytes = read_optional(Some(org_path.clone()))?;
    if let Some(config) = crate::config::snapshot() {
        let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
        return registration_cache::LIVE.collect(
            &root,
            &org_path,
            bytes.as_deref(),
            &config,
            registration_cache::decode,
        );
    }
    let document = bytes
        .as_deref()
        .map(registration_cache::decode)
        .transpose()?;
    let bindings = registration_cache::org_bindings(document.as_ref())?;
    let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
    let path = crate::config::config_path::config_path_in(&root);
    let config = read_optional(Some(path.clone()))?
        .map(|bytes| {
            serde_yaml::from_slice::<Config>(&bytes).map_err(|error| {
                crate::config::config_path::warn_unloadable(&path, format_args!("{error}"));
                error.to_string()
            })
        })
        .transpose()?;
    Ok(registration_cache::merge(bindings, config.as_ref()))
}
#[derive(Clone)]
pub struct Files {
    fallback: Arc<[RegisteredChannelBinding]>,
    bindings: Vec<BindingEvent>,
    metadata: binding_metadata::Snapshot,
    pub candidates: Result<Candidates, String>,
    pub row: Result<Option<InflightTurnState>, String>,
    pub row_identity: String,
    pristine_child: Option<crate::services::tui_o::store::Initialized>,
    seq: u64,
    seq_watch: tokio::sync::watch::Receiver<u64>,
    pub traces: BTreeMap<String, LocalTrace>,
    pub recovered: Option<String>,
}
impl Files {
    fn collect(
        provider: &ProviderKind,
        channel: u64,
        core: Option<&str>,
        child_parent: Option<u64>,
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
            let row = inflight::load_inflight_state_read_only_result(provider, channel);
            let candidates =
                observe_candidates(channel, provider, core, &fallback, &bindings, &row);
            let metadata = binding_metadata::collect(channel, provider, &bindings, &candidates)?;
            let candidates = candidates.and_then(|mut candidates| {
                metadata.supplement(&mut candidates)?;
                Ok(candidates)
            });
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
            let pristine_child = child_parent
                .filter(|_| {
                    bindings.is_empty()
                        && matches!(row, Ok(None))
                        && candidates.as_ref().is_ok_and(|candidate| {
                            candidate.names.is_empty() && !candidate.conflict
                        })
                })
                .and_then(|parent| scope::pristine_child_init(provider, channel, parent));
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
                pristine_child,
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
    pub fn same(&self, other: &Self) -> bool {
        self.row_identity == other.row_identity && self.context_changed(other).is_none()
    }

    fn context_changed(&self, other: &Self) -> Option<&'static str> {
        let checks = [
            (
                Arc::ptr_eq(&self.fallback, &other.fallback) || self.fallback == other.fallback,
                "fallback",
            ),
            (self.bindings == other.bindings, "binding.events"),
            (self.metadata == other.metadata, "binding.metadata"),
            (self.candidates == other.candidates, "candidates"),
            (
                self.pristine_child == other.pristine_child,
                "child.prelaunch",
            ),
            (self.seq == other.seq, "binding.seq"),
            (self.traces == other.traces, "local_trace"),
            (self.recovered == other.recovered, "recovered"),
        ];
        checks
            .into_iter()
            .find_map(|(same, field)| (!same).then_some(field))
    }

    fn binding_only(&self) -> bool {
        self.only_bindings(false)
    }

    fn only_bindings(&self, allow_empty: bool) -> bool {
        matches!(self.row, Ok(None))
            && self.candidates.as_ref().is_ok_and(|candidates| {
                candidates.current.is_none()
                    && !candidates.conflict
                    && !candidates.inflight
                    && (allow_empty || !candidates.names.is_empty())
                    && candidates
                        .names
                        .iter()
                        .all(|c| matches!(c.origin, Origin::Binding(_)))
            })
    }

    fn nameless_canonical_recoverable(&self, config: &Config, registration: u64) -> bool {
        use crate::services::session_host::surface_policy::{self, Relation};
        let Ok(candidates) = &self.candidates else {
            return false;
        };
        let channel = ChannelId::new(candidates.channel);
        let registered_thread = registration != channel.get()
            && crate::services::discord::session_runtime::known_thread_parent(channel)
                .is_none_or(|parent| parent == registration)
            && match surface_policy::relation(channel.get()) {
                Relation::NotChild => true,
                Relation::Child { parent } => parent == registration,
                Relation::Unresolved => false,
            };
        self.only_bindings(registered_thread)
            && registered_tui(config, registration, &candidates.provider)
            && !crate::config::session_hosts::has_herdr_endpoint(channel.get())
    }

    fn recover(&mut self, name: &str, config: &Config, registration: u64) -> Result<(), String> {
        if !self.nameless_canonical_recoverable(config, registration) {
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
#[derive(Clone, Copy, PartialEq, Eq)]
enum MemoryCheck {
    Publication,
    Inflight,
    IdlePoll,
}

#[derive(Clone)]
pub struct Snapshot {
    shared: Weak<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    pub basis: Option<String>,
    core_basis: CoreExecutionBasis,
    runtime_root: Option<std::path::PathBuf>,
    config: Arc<Config>,
    registration: Option<u64>,
    child_session_free: bool,
    pub files: Files,
    pub exact: HostedLookup,
    pub canonical: HostedLookup,
    legacy_absence: Option<Result<Box<legacy_divergence::Proof>, String>>,
    canonical_target: Option<Result<canonical_target::CanonicalTarget, String>>,
    pub owners: BTreeMap<String, Option<u64>>,
    pub ownership: Option<ownership::OwnerInputs>,
    db_digest: Option<publication::UnboundDbDigest>,
    ports: Arc<LivePorts>,
}
impl Snapshot {
    pub async fn collect(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        ports: Arc<LivePorts>,
    ) -> Result<Self, String> {
        let config = crate::config_live_reload::current().ok_or("host config unavailable")?;
        let registration = super::registration_channel(shared, &config, channel).await;
        let child_parent = scope::checked_child_parent(provider, channel, registration);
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
                child_parent,
                &worker_ports,
            )
        })
        .await
        .map_err(|e| e.to_string())??;
        #[cfg(any(test, feature = "test-support"))]
        live_snapshot_hook_test_support::after_files(channel.get()).await;
        let effective = files.effective_registration(channel, registration);
        let pool = shared.pg_pool.as_ref().ok_or("database unavailable")?;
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
        let child_session_free = files.pristine_child.is_some()
            && matches!(canonical, HostedLookup::Missing)
            && core_basis.session_id.is_none()
            && crate::db::o_channel_activation::saved_provider_session(
                pool,
                provider.as_str(),
                &channel_text,
            )
            .await
            .is_ok_and(|saved| !saved);
        let mut canonical_target = if matches!(canonical, HostedLookup::Found(_))
            && files.nameless_canonical_recoverable(&config, effective)
        {
            Some(canonical_target::collect(pool, provider, &shared.token_hash, channel.get()).await)
        } else {
            None
        };
        if let Some(Ok(target)) = &canonical_target {
            files.recover(&target.name, &config, effective)?;
        }
        let name = files
            .candidates
            .as_ref()
            .map_err(Clone::clone)?
            .current
            .as_deref();
        let exact = match name.or_else(|| files.historical_binding_name()) {
            Some(name) => {
                let key =
                    adk_session::build_namespaced_session_key(&shared.token_hash, provider, name);
                load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(&key)).await
            }
            None => HostedLookup::Missing,
        };
        if name.is_some()
            && crate::config::session_hosts::has_herdr_endpoint(channel.get())
            && matches!(files.row, Ok(None))
            && exact == canonical
            && matches!(&exact, HostedLookup::Found(found) if found.record == HostedRecord::Legacy)
        {
            canonical_target = Some(
                canonical_target::collect(pool, provider, &shared.token_hash, channel.get()).await,
            );
        }
        let legacy_absence = match name {
            Some(name)
                if exact != canonical
                    && local_registration(&config, channel.get(), effective, provider) =>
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
        Ok(Self {
            shared: Arc::downgrade(shared),
            provider: provider.clone(),
            channel,
            basis,
            core_basis,
            runtime_root,
            config,
            registration,
            child_session_free,
            files,
            exact,
            canonical,
            legacy_absence,
            canonical_target,
            owners: BTreeMap::new(),
            ownership: None,
            db_digest: None,
            ports,
        })
    }
    pub async fn collect_pair(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        ports: Arc<LivePorts>,
    ) -> Result<(Box<Self>, Observation, Box<Self>), String> {
        Self::pair(shared, provider, channel, ports, false).await
    }
    async fn pair(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        ports: Arc<LivePorts>,
        for_poll: bool,
    ) -> Result<(Box<Self>, Observation, Box<Self>), String> {
        let membership = ownership::Membership::collect(shared).await?;
        let epoch = ownership::epoch()?;
        let mut before =
            Box::new(Box::pin(Self::collect(shared, provider, channel, ports.clone())).await?);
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
            channel.get(),
        )
        .await?;
        before.owners = first.effective_owners(channel.get());
        before.ownership = Some(first);
        if for_poll {
            before.db_digest = before.db_digest(shared).await;
        }
        let mut after = Box::new(Box::pin(Self::collect(shared, provider, channel, ports)).await?);
        let next =
            ownership::OwnerInputs::collect(shared, membership, epoch, &names, channel.get())
                .await?;
        after.owners = next.effective_owners(channel.get());
        after.ownership = Some(next);
        Ok((before, inventory, after))
    }
    pub fn same_inputs(&self, other: &Self) -> bool {
        self.runtime_root == other.runtime_root
            && self.basis == other.basis
            && Arc::ptr_eq(&self.config, &other.config)
            && self.registration == other.registration
            && self.child_session_free == other.child_session_free
            && (!self.child_session_free || self.core_basis == other.core_basis)
            && self.files.same(&other.files)
            && self.exact == other.exact
            && self.canonical == other.canonical
            && self.legacy_absence == other.legacy_absence
            && self.canonical_target == other.canonical_target
            && match (&self.ownership, &other.ownership) {
                (Some(old), Some(new)) => old.changed_field(new).is_none(),
                (None, None) => true,
                _ => false,
            }
    }
    pub fn same_inflight_inputs(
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
    pub fn verdict(&self, shared: &SharedData, inventory: &Inventory) -> Verdict {
        let candidates = self.files.candidates.clone();
        let inventory_names = match inventory {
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
            decide_unbound(candidates, self.scope(shared), inventory, &self.owners)
        };
        if matches!(verdict, Verdict::Absent(_))
            && (self.files.recovered.is_some() || matches!(self.legacy_absence, Some(Ok(_))))
            && !self.ownership.as_ref().is_some_and(|owners| {
                self.files.candidates.as_ref().is_ok_and(|c| {
                    owners.recovery_reads_valid(c.names.iter().map(|c| c.name.as_str()))
                })
            })
        {
            Verdict::Hold("probe_failed")
        } else {
            verdict
        }
    }
    pub fn effective_owners(&self) -> &BTreeMap<String, Option<u64>> {
        &self.owners
    }
    fn memory_current(&self, check: MemoryCheck) -> Result<(), inflight_diagnostics::Rejection> {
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
        if let HostedLookup::Found(row) = &self.canonical
            && matches!(&row.record, HostedRecord::Known(record) if record.state == HostedState::Bound)
            && let Some(endpoint) =
                session_host::thread_host::execution_for(self.channel.get(), &self.provider)
                    .endpoint()
            && herdr_bound::admitted_at(&shared, &self.provider, self.channel, row, &endpoint)
                .is_some()
        {
            return Err(reject("herdr_admitted"));
        }
        if crate::config::runtime_root() != self.runtime_root {
            return Err(reject("runtime_root"));
        }
        let core = shared.core.try_lock().map_err(|_| reject("core_busy"))?;
        let session = core.sessions.get(&self.channel);
        if check == MemoryCheck::Publication && !self.child_session_free {
            if session.and_then(|s| s.channel_name.as_ref()) != self.basis.as_ref() {
                return Err(reject("core.channel_name"));
            }
        } else if let Some(field) = self
            .core_basis
            .changed(&CoreExecutionBasis::from_session(session))
        {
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
        match check {
            MemoryCheck::IdlePoll => owners.poll_current(),
            MemoryCheck::Inflight => owners.with_current(|| ()),
            MemoryCheck::Publication => {
                return owners
                    .with_current(|| ())
                    .map_err(ownership::rejected)
                    .map_err(|_| reject("memory"));
            }
        }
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
        use tracing::Instrument as _;
        let fence = || Rejection::Superseded {
            phase: "publication_fence",
            field: "memory",
        };
        let shared = self.shared.upgrade().ok_or_else(fence)?;
        comparison.memory(self)?;
        let (before, fresh, next) =
            Self::collect_pair(&shared, &self.provider, self.channel, self.ports.clone())
                .instrument(crate::logging::pg_census::path(
                    "turn_presence.publish.revalidate",
                ))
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
        let files = self.publication_files()?;
        comparison.files(&self.files, &files, "publication_files")?;
        comparison.memory(self)?;
        Ok(files)
    }

    fn publication_files(&self) -> Result<Files, inflight_diagnostics::Rejection> {
        use inflight_diagnostics::Rejection;
        let mut files = Files::collect(
            &self.provider,
            self.channel.get(),
            self.basis.as_deref(),
            scope::checked_child_parent(&self.provider, self.channel, self.registration),
            &self.ports,
        )
        .map_err(|_| Rejection::ReadFailed {
            phase: "publication_files",
            field: "files",
        })?;
        if let Some(name) = &self.files.recovered {
            let effective = files.effective_registration(self.channel, self.registration);
            files
                .recover(name, &self.config, effective)
                .map_err(|_| Rejection::InputsChanged {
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
        Ok(files)
    }

    fn local_inputs_current(&self, check: MemoryCheck) -> bool {
        self.memory_current(check).is_ok()
            && self
                .publication_files()
                .is_ok_and(|files| self.files.same(&files))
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
}

pub struct Stamp {
    shared: Weak<SharedData>,
    channel: ChannelId,
    basis: Option<String>,
    config: Option<Arc<Config>>,
    runtime_root: Option<std::path::PathBuf>,
    pub generation: u64,
    pub revision: u64,
    pub snapshot: Option<Box<Snapshot>>,
    pub namespace: Option<Observation>,
    superseded: bool,
    pub(in crate::services::discord) notice: super::super::notice_identity::NoticeObservation,
}

pub(in crate::services::discord::turn_presence) struct Quiet {
    wake: Option<Subscription>,
    entries: Mutex<HashMap<u64, QuietStamp>>,
}

struct QuietStamp {
    read_at: Instant,
    wake_gen: u64,
    stamp: Arc<Stamp>,
}

impl Quiet {
    pub(in crate::services::discord::turn_presence) fn new(pool: Option<&sqlx::PgPool>) -> Self {
        Self {
            wake: pool.map(|pool| pg_wakeup::subscribe(pool, Topic::PresenceUnbound)),
            entries: Mutex::default(),
        }
    }

    pub(in crate::services::discord::turn_presence) fn begin_tick(&self) -> Option<Subscription> {
        let mut wake = self.wake.clone()?;
        wake.begin_read();
        Some(wake)
    }

    pub(in crate::services::discord::turn_presence) async fn wait(
        &self,
        now: Instant,
        next: Instant,
        mut wake: Option<Subscription>,
    ) {
        let due = lock(&self.entries)
            .values()
            .map(|entry| entry.read_at + FALLBACK)
            .min();
        if let (Some(wake), Some(due)) = (&mut wake, due) {
            let deadline = if due > now { due.min(next) } else { next };
            tokio::select! {
                () = wake.changed() => {},
                () = tokio::time::sleep_until(deadline) => {},
            }
        } else {
            tokio::time::sleep_until(next).await;
        }
    }

    pub(in crate::services::discord::turn_presence) fn generation(&self) -> u64 {
        self.wake.as_ref().map_or(0, Subscription::generation)
    }

    pub(in crate::services::discord::turn_presence) fn record(
        &self,
        channel: u64,
        read_at: Instant,
        wake_gen: u64,
        stamp: Stamp,
    ) {
        lock(&self.entries).insert(
            channel,
            QuietStamp {
                read_at,
                wake_gen,
                stamp: Arc::new(stamp),
            },
        );
    }

    pub(in crate::services::discord::turn_presence) async fn unchanged(
        &self,
        channel: u64,
        now: Instant,
        mailbox: impl Future<Output = (bool, Option<u64>, bool)>,
    ) -> bool {
        let Some(mut entry) = lock(&self.entries).remove(&channel) else {
            return false;
        };
        if !matches!(mailbox.await, (false, None, _)) {
            return false;
        }
        let stamp = entry.stamp.clone();
        let local = tokio::task::spawn_blocking(move || stamp.local_poll_unchanged());
        if !local.await.unwrap_or(false) {
            return false;
        }
        let expired = now.saturating_duration_since(entry.read_at) >= FALLBACK;
        if expired || entry.wake_gen != self.generation() {
            let Some(wake) = &self.wake else { return false };
            let Some(refresh) = entry.stamp.remote_db_unchanged(now, wake).await else {
                return false;
            };
            (entry.read_at, entry.wake_gen) = refresh;
        }
        lock(&self.entries).insert(channel, entry);
        true
    }
}

#[path = "canonical_target.rs"]
mod canonical_target;
#[path = "inflight_bound.rs"]
pub(in crate::services::discord) mod inflight_bound;
#[path = "inflight_diagnostics.rs"]
pub mod inflight_diagnostics;
#[path = "inflight_identity.rs"]
pub mod inflight_identity;
#[path = "legacy_divergence.rs"]
mod legacy_divergence;
#[path = "live_ownership.rs"]
mod ownership;
#[path = "live_publication.rs"]
mod publication;
#[cfg(any(test, feature = "test-support"))]
#[path = "publication_hook_test_support.rs"]
pub mod publication_hook_test_support;
#[path = "registration_cache.rs"]
mod registration_cache;
#[path = "live_scope.rs"]
mod scope;

#[path = "live_read.rs"]
mod reading;
pub use reading::read;

#[cfg(test)]
#[path = "live_tests.rs"]
pub(in crate::services::discord::turn_presence::activity) mod tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "live_snapshot_hook_test_support.rs"]
pub mod live_snapshot_hook_test_support;

#[cfg(any(test, feature = "test-support"))]
#[path = "live_fixture_test_support.rs"]
pub mod fixture_tests;

impl super::super::Reading {
    /// Only a revalidated local Legacy absence releases queue admission, never teardown.
    pub async fn local_legacy_absence_for_start(&self, name: Option<&str>) -> bool {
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

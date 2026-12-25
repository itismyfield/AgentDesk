//! Concrete Unbound reads and their publication identity; no start or cleanup authority.
use super::super::{Activity, LivePorts, Observed, Watch, lock, observed};
use super::hold_leaf::{self, HoldLeaf};
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedLookupKey, load_hosted_execution_pg};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::pg_wakeup::{self, FALLBACK, Subscription, Topic};
use crate::services::discord::{SharedData, runtime_store};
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
            None if raw.trim() == "tmux" => HostKindMarker::Absent,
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
    metadata: Vec<crate::services::tui_prompt_dedupe::binding_events::BindingEvent>,
    pub candidates: Result<Candidates, String>,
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
            let candidates = observe_candidates(channel, provider, core, &fallback, &bindings);
            let metadata = binding_metadata::collect(channel, provider)?;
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
        self.context_changed(other).is_none()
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
        self.candidates.as_ref().is_ok_and(|candidates| {
            candidates.current.is_none()
                && !candidates.conflict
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
    Collected,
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
    policy_host: PolicyHost,
    nameless_session_free: bool,
    pane_may_run: Option<bool>,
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
#[cfg(unix)]
fn server_absent(socket: &std::path::Path) -> bool {
    use session_host::autostart::presence::{HostOs, Presence, classify};
    const SHARED_FOR: std::time::Duration = std::time::Duration::from_secs(2);
    static READINGS: std::sync::LazyLock<Mutex<HashMap<std::path::PathBuf, (Instant, bool)>>> =
        std::sync::LazyLock::new(Default::default);
    let mut readings = lock(&READINGS);
    if let Some((read_at, absent)) = readings.get(socket)
        && read_at.elapsed() < SHARED_FOR
    {
        return *absent;
    }
    let absent = matches!(classify(socket, &HostOs), Presence::Absent(_));
    readings.insert(socket.to_path_buf(), (Instant::now(), absent));
    absent
}
async fn unrecorded_pane(provider: &ProviderKind, channel: u64) -> bool {
    #[cfg(unix)]
    use crate::services::tui_prompt_dedupe::binding_context::{
        BindingContext, context_of_env_path, execution_context,
    };
    #[cfg(unix)]
    if let Some(host) = session_host::herdr_endpoints().launch_host() {
        let provider = provider.clone();
        let read = move || {
            let ours = |context: BindingContext| {
                context.provider == provider.as_str() && context.channel_id == Some(channel)
            };
            host.launch_may_run(
                |nonce| execution_context(provider.as_str(), nonce).is_ok_and(ours),
                |context| {
                    context_of_env_path(context).map_or(true, |context| context.is_some_and(ours))
                },
                server_absent,
            )
        };
        return tokio::task::spawn_blocking(read).await.unwrap_or(true);
    }
    let _ = (provider, channel);
    false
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
        let policy_host = thread_host::parent_policy(channel.get());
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
        let key = herdr_bound::canonical_key(shared, provider, &channel_text);
        let canonical = load_hosted_execution_pg(pool, key).await;
        let nameless_session_free = files
            .candidates
            .as_ref()
            .is_ok_and(|candidates| candidates.names.is_empty())
            && matches!(canonical, HostedLookup::Missing)
            && core_basis.session_id.is_none()
            && crate::db::o_channel_activation::saved_provider_session(
                pool,
                provider.as_str(),
                &channel_text,
            )
            .await
            .is_ok_and(|saved| !saved);
        let herdr_trace =
            |trace: &LocalTrace| trace.marker == HostKindMarker::Known(HostKind::Herdr);
        let rowless = matches!(canonical, HostedLookup::Missing)
            && files.pristine_child.is_none()
            && (nameless_session_free || files.traces.values().any(herdr_trace));
        let pane_may_run = match rowless {
            true => Some(unrecorded_pane(provider, channel.get()).await),
            false => None,
        };
        let recoverable = files.nameless_canonical_recoverable(&config, effective);
        let mut canonical_target = if recoverable
            && !matches!(
                policy_host,
                PolicyHost::Hosted {
                    via_parent: None,
                    ..
                }
            )
            && matches!(&canonical, HostedLookup::Found(found) if found.record == HostedRecord::Legacy)
        {
            Some(canonical_target::collect(pool, provider, &shared.token_hash, channel.get()).await)
        } else {
            None
        };
        if let Some(Ok(target)) = &canonical_target {
            files.recover(&target.name, &config, effective)?;
        } else if recoverable
            && let HostedLookup::Found(found) = &canonical
            && let Ok(Some(endpoint)) = registered_endpoint(&policy_host, effective)
            && let Some(record) = local_record_at(
                found,
                HostedState::Retired,
                endpoint,
                provider,
                channel.get(),
                &shared.token_hash,
                runtime_root.as_deref(),
            )
            && scope::logical_name(provider, &record.owner.logical_key)
        {
            files.recover(&record.owner.logical_key, &config, effective)?;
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
            && canonical_target.is_none()
            && matches!(registered_endpoint(&policy_host, effective), Ok(Some(_)))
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
            policy_host,
            nameless_session_free,
            pane_may_run,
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
    ) -> Result<(Box<Self>, Box<Self>), String> {
        Self::pair(shared, provider, channel, ports, false).await
    }
    async fn pair(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        ports: Arc<LivePorts>,
        for_poll: bool,
    ) -> Result<(Box<Self>, Box<Self>), String> {
        let membership = ownership::Membership::collect(shared).await?;
        let mut before =
            Box::new(Box::pin(Self::collect(shared, provider, channel, ports.clone())).await?);
        let mut names: Vec<_> = before
            .files
            .candidates
            .as_ref()
            .map_err(Clone::clone)?
            .names
            .iter()
            .map(|c| c.name.clone())
            .collect();
        names.sort();
        names.dedup();
        let first =
            ownership::OwnerInputs::collect(shared, membership.clone(), &names, channel.get())
                .await?;
        before.owners = first.effective_owners(channel.get());
        before.ownership = Some(first);
        if for_poll {
            before.db_digest = before.db_digest(shared).await;
        }
        let mut after = Box::new(Box::pin(Self::collect(shared, provider, channel, ports)).await?);
        let next =
            ownership::OwnerInputs::collect(shared, membership, &names, channel.get()).await?;
        after.owners = next.effective_owners(channel.get());
        after.ownership = Some(next);
        Ok((before, after))
    }
    pub fn same_inputs(&self, other: &Self) -> bool {
        self.runtime_root == other.runtime_root
            && self.basis == other.basis
            && Arc::ptr_eq(&self.config, &other.config)
            && self.registration == other.registration
            && self.policy_host == other.policy_host
            && self.nameless_session_free == other.nameless_session_free
            && self.pane_may_run == other.pane_may_run
            && (!self.nameless_session_free || self.core_basis == other.core_basis)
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
    pub fn verdict(&self, shared: &SharedData) -> Verdict {
        let verdict = decide_unbound(
            self.files.candidates.clone(),
            self.scope(shared),
            &self.owners,
        );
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
    fn policy_current(&self) -> bool {
        self.policy_host == thread_host::parent_policy(self.channel.get())
    }
    fn memory_current(&self, check: MemoryCheck) -> Result<(), &'static str> {
        let shared = self.shared.upgrade().ok_or("runtime")?;
        if let HostedLookup::Found(row) = &self.canonical
            && matches!(&row.record, HostedRecord::Known(record) if record.state == HostedState::Bound)
            && let Some(route) = session_host::thread_host::reattach_route(self.channel.get())
            && herdr_bound::admitted_at(&shared, &self.provider, self.channel, row, &route.endpoint)
                .is_some()
        {
            return Err("herdr_admitted");
        }
        if crate::config::runtime_root() != self.runtime_root {
            return Err("runtime_root");
        }
        let core = shared.core.try_lock().map_err(|_| "core_busy")?;
        let session = core.sessions.get(&self.channel);
        if check == MemoryCheck::Publication && !self.nameless_session_free {
            if session.and_then(|s| s.channel_name.as_ref()) != self.basis.as_ref() {
                return Err("core.channel_name");
            }
        } else if let Some(field) = self
            .core_basis
            .changed(&CoreExecutionBasis::from_session(session))
        {
            return Err(field);
        }
        drop(core);
        if !crate::config_live_reload::current()
            .is_some_and(|config| Arc::ptr_eq(&config, &self.config))
        {
            return Err("config");
        }
        if *self.files.seq_watch.borrow() != self.files.seq {
            return Err("binding.seq");
        }
        let owners = self.ownership.as_ref().ok_or("owner.membership")?;
        match check {
            MemoryCheck::IdlePoll => owners.poll_current(),
            MemoryCheck::Collected => owners.with_current(|| ()),
            MemoryCheck::Publication => {
                return owners
                    .with_current(|| ())
                    .map_err(ownership::rejected)
                    .map_err(|_| "memory");
            }
        }?;
        if let Some(field) = owners.files_changed_field() {
            return Err(field);
        }
        Ok(())
    }
    async fn revalidate(&self) -> bool {
        use tracing::Instrument as _;
        let Some(shared) = self.shared.upgrade() else {
            return false;
        };
        if self.memory_current(MemoryCheck::Publication).is_err() {
            return false;
        }
        let Ok((before, next)) =
            Self::collect_pair(&shared, &self.provider, self.channel, self.ports.clone())
                .instrument(crate::logging::pg_census::path(
                    "turn_presence.publish.revalidate",
                ))
                .await
        else {
            return false;
        };
        before.same_inputs(&next)
            && self.same_inputs(&next)
            && self
                .publication_files()
                .is_some_and(|files| self.files.same(&files))
            && self.memory_current(MemoryCheck::Publication).is_ok()
    }

    fn publication_files(&self) -> Option<Files> {
        let mut files = Files::collect(
            &self.provider,
            self.channel.get(),
            self.basis.as_deref(),
            scope::checked_child_parent(&self.provider, self.channel, self.registration),
            &self.ports,
        )
        .ok()?;
        if let Some(name) = &self.files.recovered {
            let effective = files.effective_registration(self.channel, self.registration);
            files.recover(name, &self.config, effective).ok()?;
        }
        if let Some(Ok(proof)) = &self.legacy_absence {
            files.include_legacy(proof).ok()?;
        }
        Some(files)
    }

    fn local_inputs_current(&self, check: MemoryCheck) -> bool {
        self.memory_current(check).is_ok()
            && self
                .publication_files()
                .is_some_and(|files| self.files.same(&files))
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
    superseded: bool,
    pub(in crate::services::discord) notice: super::super::notice_identity::NoticeObservation,
}

pub struct Quiet {
    wake: Option<Subscription>,
    herdr: Mutex<HashMap<u64, HerdrStamp>>,
    entries: Mutex<HashMap<u64, QuietStamp>>,
}

struct HerdrStamp {
    at: Instant,
    generation: u64,
    found: HostedObservation,
    route: session_host::thread_host::ReattachRoute,
    digest: publication::UnboundDbDigest,
}

struct QuietStamp {
    read_at: Instant,
    wake_gen: u64,
    stamp: Arc<Stamp>,
}

impl Quiet {
    pub(in crate::services::discord::turn_presence) async fn admitted_herdr(
        &self,
        shared: &SharedData,
        provider: &ProviderKind,
        channel: ChannelId,
        now: Instant,
    ) -> Option<String> {
        let id = channel.get();
        let pool = shared.pg_pool.as_ref()?;
        let old = lock(&self.herdr).remove(&id);
        if let Some(mut stamp) = old
            && let Some(wake) = &self.wake
        {
            let (keys, expected) = &stamp.digest;
            let sample = if wake.is_fresh(stamp.generation, stamp.at, now) {
                Some((stamp.at, stamp.generation))
            } else {
                publication::channel_digest_unchanged(pool, wake, now, keys, expected).await
            };
            let endpoint = &stamp.route.endpoint;
            if let Some((at, generation)) = sample
                && session_host::thread_host::reattach_route_is_current(id, provider, &stamp.route)
                && let Some(name) =
                    herdr_bound::admitted_at(shared, provider, channel, &stamp.found, endpoint)
            {
                (stamp.at, stamp.generation) = (at, generation);
                lock(&self.herdr).insert(id, stamp);
                return Some(name);
            }
        }
        let generation = self.generation();
        let (name, found, route) = herdr_bound::read_admitted(shared, provider, channel).await?;
        let keys = vec![channel.to_string()];
        if let Ok(index) = publication::query_index(pool, Some(&keys)).await
            && generation == self.generation()
        {
            let stamp = HerdrStamp {
                at: now,
                generation,
                found,
                route,
                digest: (keys, index),
            };
            lock(&self.herdr).insert(id, stamp);
        }
        Some(name)
    }

    pub(in crate::services::discord::turn_presence) fn new(pool: Option<&sqlx::PgPool>) -> Self {
        Self {
            wake: pool.map(|pool| pg_wakeup::subscribe(pool, Topic::PresenceUnbound)),
            herdr: Mutex::default(),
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
            .chain(lock(&self.herdr).values().map(|entry| entry.at + FALLBACK))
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
        let snapshot = entry.stamp.snapshot.as_deref();
        let Some(snapshot) = snapshot.filter(|snapshot| snapshot.policy_current()) else {
            return false;
        };
        if !local.await.unwrap_or(false) {
            return false;
        }
        if let Some(may_run) = snapshot.pane_may_run
            && may_run != unrecorded_pane(&snapshot.provider, channel).await
        {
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

#[cfg(test)]
#[path = "live_snapshot_tests.rs"]
mod snapshot_tests;

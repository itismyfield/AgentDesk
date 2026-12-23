//! Read-only Unbound evidence; no result here grants a start capability.
use std::collections::BTreeMap;

use crate::config::{Config, session_hosts::ChannelEndpoint};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedObservation, HostedOwner, HostedRecord, HostedState,
};
use crate::services::channel_roles::RegisteredChannelBinding;
use crate::services::discord::adk_session;
use crate::services::discord::inflight::marker_witness;
use crate::services::platform::tmux::session_inventory::Inventory;
use crate::services::provider::ProviderKind;
use crate::services::provider_hosting::channel_effective_tui_request;
use crate::services::session_host::{
    HostKind, HostWitness, SessionTargetEvidence, SessionTargetEvidenceSource, SessionTargetInput,
    TargetHost, resolve_session_target, session_record_witness,
};
use crate::services::session_host::{
    HostKindMarker,
    thread_host::{self, PolicyHost},
};
use crate::services::tui_o::{
    shadow::ShadowProvider,
    writer::binding::{BindingEvent, BindingRecord},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Core,
    Fallback,
    Binding(u64),
    Canonical,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub name: String,
    pub origin: Origin,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidates {
    channel: u64,
    provider: ProviderKind,
    pub current: Option<String>,
    pub names: Vec<Candidate>,
    pub conflict: bool,
    /// Every tmux name this channel's binding log ever named, earlier bindings included.
    pub bound_history: Vec<String>,
}

pub fn observe_candidates(
    channel: u64,
    provider: &ProviderKind,
    core: Option<&str>,
    fallback: &[RegisteredChannelBinding],
    events: &[BindingEvent],
) -> Result<Candidates, String> {
    #[cfg(any(test, feature = "test-support"))]
    dormancy_hook_test_support::reached(channel, dormancy_hook_test_support::Site::Collect);
    let shadow = match provider {
        ProviderKind::Claude => ShadowProvider::Claude,
        ProviderKind::Codex => ShadowProvider::Codex,
        _ => return Err("provider unsupported".into()),
    };
    let mut names = Vec::new();
    if let Some(basis) = core {
        if basis.trim().is_empty() {
            return Err("blank core basis".into());
        }
        names.push(Candidate {
            name: provider.build_tmux_session_name(basis),
            origin: Origin::Core,
        });
    }
    for registered in fallback
        .iter()
        .filter(|r| r.channel_id == channel && r.owner_provider == *provider)
    {
        if let Some(basis) = &registered.fallback_name {
            if basis.trim().is_empty() {
                return Err("blank fallback basis".into());
            }
            names.push(Candidate {
                name: provider.build_tmux_session_name(basis),
                origin: Origin::Fallback,
            });
        }
    }
    let current = names.first().map(|c| c.name.clone());
    let conflict = names.iter().any(|c| Some(&c.name) != current.as_ref());
    let mut previous = 0;
    for event in events {
        if event.channel_id != channel || event.provider != shadow || event.seq <= previous {
            return Err("foreign or unordered binding".into());
        }
        previous = event.seq;
    }
    if let Some(event) = events
        .iter()
        .rev()
        .find(|e| !matches!(e.record, BindingRecord::Rejected { .. }))
    {
        names.push(Candidate {
            name: event.tmux_session.clone(),
            origin: Origin::Binding(event.seq),
        });
    }
    if names.iter().any(|c| c.name.trim().is_empty()) {
        return Err("blank candidate".into());
    }
    Ok(Candidates {
        channel,
        provider: provider.clone(),
        current,
        names,
        conflict,
        bound_history: events.iter().map(|e| e.tmux_session.clone()).collect(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    LocalInventory,
    LocalNameless,
    LocalNamelessChild,
    HistoricalInventory,
    /// A Herdr channel's disconnected Legacy history: only its own candidates can be its tmux.
    HerdrHistorical,
    HerdrFirstCreate,
    HerdrRetired,
    Hold(&'static str),
}
pub struct HostScope {
    channel: u64,
    provider: ProviderKind,
    name: String,
    pub result: Scope,
}
struct HostReads<'a> {
    channel: u64,
    registration: u64,
    policy_host: &'a PolicyHost,
    provider: &'a ProviderKind,
    token_hash: &'a str,
    name: &'a str,
    config: &'a Config,
    expected_owner: &'a HostedOwner,
    exact_key: &'a str,
    exact: &'a HostedLookup,
    canonical: &'a HostedLookup,
    legacy_absence: bool,
    evidence: Result<SessionTargetEvidence, String>,
    marker: HostKindMarker,
}
struct Evidence(SessionTargetEvidence);
impl SessionTargetEvidenceSource for Evidence {
    fn read_evidence(&self, _: &SessionTargetInput) -> SessionTargetEvidence {
        self.0.clone()
    }
}
fn host_scope(reads: HostReads<'_>) -> HostScope {
    let (channel, provider, name) = (reads.channel, reads.provider.clone(), reads.name.to_owned());
    HostScope {
        channel,
        provider,
        name,
        result: host_scope_result(reads),
    }
}
fn registered_endpoint<'a>(
    policy: &'a PolicyHost,
    registration: u64,
    row: &HostedLookup,
) -> Result<Option<&'a ChannelEndpoint>, &'static str> {
    match policy {
        PolicyHost::Herdr {
            via_parent: Some(parent),
            ..
        } if *parent != registration => Err("herdr_owner_mismatch"),
        PolicyHost::Herdr {
            via_parent: Some(_),
            ..
        } if matches!(row, HostedLookup::Found(found) if found.record == HostedRecord::Legacy) => {
            Ok(None)
        }
        PolicyHost::Herdr { endpoint, .. } => Ok(Some(endpoint)),
        PolicyHost::Unknown(_) => Err("host_unresolved"),
        PolicyHost::Tmux => Ok(None),
    }
}
fn host_scope_result(reads: HostReads<'_>) -> Scope {
    #[cfg(any(test, feature = "test-support"))]
    dormancy_hook_test_support::reached(reads.channel, dormancy_hook_test_support::Site::Scope);
    let hold = Scope::Hold;
    let Ok(mut evidence) = reads.evidence else {
        return hold("probe_failed");
    };
    let witnesses = [
        &evidence.session_record,
        &evidence.inflight_locator,
        &evidence.host_marker,
    ];
    if witnesses
        .iter()
        .any(|w| matches!(w, HostWitness::ReadFailed(_)))
        || matches!(reads.exact, HostedLookup::Unknown(_))
        || matches!(reads.canonical, HostedLookup::Unknown(_))
    {
        return hold("probe_failed");
    }
    let marker = observed_marker(reads.marker);
    if matches!(marker, HostWitness::ReadFailed(_)) {
        return hold("probe_failed");
    }
    if evidence.host_marker != marker {
        return hold("marker_witness_mismatch");
    }
    let key =
        adk_session::build_namespaced_session_key(reads.token_hash, reads.provider, reads.name);
    if reads.exact_key != key
        || evidence.session_key.as_deref().is_some_and(|k| k != key)
        || evidence
            .session_name
            .as_deref()
            .is_some_and(|n| n != reads.name)
    {
        return hold("key_witness_mismatch");
    }
    if reads.exact != reads.canonical && !reads.legacy_absence {
        return hold("exact_canonical_mismatch");
    }
    evidence.session_key = Some(key.clone());
    evidence.session_name = Some(reads.name.into());
    if evidence.session_record != observed_row(reads.exact) {
        return hold("record_witness_mismatch");
    }
    if evidence.name_conflict.is_some() {
        return hold("inflight_name_conflict");
    }
    if evidence.runtime_kind_unrecognized
        || [
            &evidence.session_record,
            &evidence.inflight_locator,
            &evidence.host_marker,
        ]
        .iter()
        .any(|w| {
            matches!(
                w,
                HostWitness::Unrecognized(_) | HostWitness::RowConflict(_)
            )
        })
    {
        return hold("witness_unrecognized");
    }
    if !registered_tui(reads.config, reads.registration, reads.provider) {
        return hold("host_unsupported");
    }
    let quiet = evidence.inflight_locator == HostWitness::Absent
        && evidence.durable_runtime_kind.is_none()
        && evidence.inflight_runtime_kind.is_none()
        && evidence.runtime_kind_marker.is_none()
        && !evidence.process_registry_hit;
    let clean = quiet && evidence.host_marker == HostWitness::Absent;
    let retired_marker = matches!(
        evidence.host_marker,
        HostWitness::Absent
            | HostWitness::Known {
                kind: HostKind::Herdr,
                target: None
            }
    );
    let endpoint = match registered_endpoint(reads.policy_host, reads.registration, reads.exact) {
        Ok(endpoint) => endpoint,
        Err(reason) => return hold(reason),
    };
    if let Some(endpoint) = endpoint {
        let owner = reads.expected_owner;
        let (provider, token_hash) = (reads.provider, reads.token_hash);
        let node = crate::config::session_hosts::local_node();
        if !local_owner(
            owner,
            provider,
            reads.channel,
            token_hash,
            reads.name,
            node.as_deref(),
        ) {
            return hold("herdr_owner_mismatch");
        }
        return match reads.exact {
            HostedLookup::Missing if clean => Scope::HerdrFirstCreate,
            // A disconnected pre-hosting row never held an execution; the first turn installs one.
            HostedLookup::Found(found) if clean && found.legacy_disconnected() => {
                Scope::HerdrFirstCreate
            }
            HostedLookup::Found(found)
                if quiet
                    && retired_marker
                    && owner.owner_node == endpoint.execution_node
                    && herdr_record_at(found, HostedState::Retired, owner, endpoint) =>
            {
                Scope::HerdrRetired
            }
            _ => hold("hosted_active_or_unknown"),
        };
    }
    if matches!(reads.exact, HostedLookup::Missing) && clean {
        return Scope::LocalInventory;
    }
    let resolved = resolve_session_target(SessionTargetInput::SessionKey(key), &Evidence(evidence));
    match resolved.host {
        TargetHost::Known {
            kind: HostKind::Tmux,
            name,
            ..
        } if name == reads.name => Scope::LocalInventory,
        _ => hold("host_unresolved"),
    }
}

/// Whether `owner` names this channel's session `name` on this node, under a runtime root.
fn local_owner(
    owner: &HostedOwner,
    provider: &ProviderKind,
    channel: u64,
    token_hash: &str,
    name: &str,
    node: Option<&str>,
) -> bool {
    owner.provider == provider.as_str()
        && owner.channel_id == channel.to_string()
        && owner.discord_token_hash == token_hash
        && owner.logical_key == name
        && Some(owner.owner_node.as_str()) == node
        && !owner.runtime_root.trim().is_empty()
}

/// Whether `found` is a self-consistent record in `state`, owned by `owner` at `endpoint`, or a
/// retired one that never had a pane or evidence.
fn herdr_record_at(
    found: &HostedObservation,
    state: HostedState,
    owner: &HostedOwner,
    endpoint: &ChannelEndpoint,
) -> bool {
    let HostedRecord::Known(record) = &found.record else {
        return false;
    };
    HostedRecord::decode(serde_json::to_value(record).ok().as_ref()) == found.record
        && record.state == state
        && record.owner == *owner
        && match (&record.location, &record.expected) {
            (Some(at), _) => {
                at.host == "herdr"
                    && at.execution_node == endpoint.execution_node
                    && at.endpoint_config_key == endpoint.key
                    && at.socket_addr == endpoint.socket_path.to_string_lossy()
                    && at.named_session == endpoint.herdr_session
            }
            // A create proven unsent retires its execution before any pane existed.
            (None, None) => state == HostedState::Retired,
            (None, Some(_)) => false,
        }
}

fn local_record_at<'a>(
    found: &'a HostedObservation,
    state: HostedState,
    endpoint: &ChannelEndpoint,
    provider: &ProviderKind,
    channel: u64,
    token_hash: &str,
    runtime_root: Option<&std::path::Path>,
) -> Option<&'a HostedExecution> {
    let HostedRecord::Known(record) = &found.record else {
        return None;
    };
    let owner = &record.owner;
    (local_owner(
        owner,
        provider,
        channel,
        token_hash,
        &owner.logical_key,
        crate::config::session_hosts::local_node().as_deref(),
    ) && owner.owner_node == endpoint.execution_node
        && runtime_root.is_some_and(|root| root.to_string_lossy() == owner.runtime_root)
        && herdr_record_at(found, state, owner, endpoint))
    .then_some(record)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Absence {
    LocalInventory,
    HerdrFirstCreate,
    HerdrRetired,
    HerdrHistorical,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Absent(Absence),
    Hold(&'static str),
}
pub fn decide_unbound(
    candidates: Result<Candidates, String>,
    scope: HostScope,
    inventory: &Inventory,
    owners: &BTreeMap<String, Option<u64>>,
) -> Verdict {
    let Ok(candidates) = candidates else {
        return Verdict::Hold("probe_failed");
    };
    #[cfg(any(test, feature = "test-support"))]
    dormancy_hook_test_support::reached(
        candidates.channel,
        dormancy_hook_test_support::Site::Verdict,
    );
    if candidates.conflict {
        return Verdict::Hold("candidate_conflict");
    }
    if scope.channel != candidates.channel
        || scope.provider != candidates.provider
        || candidates
            .current
            .as_ref()
            .is_some_and(|name| name != &scope.name)
        || (matches!(
            scope.result,
            Scope::HistoricalInventory | Scope::HerdrHistorical
        ) && !candidates
            .names
            .iter()
            .any(|candidate| candidate.name == scope.name))
    {
        return Verdict::Hold("scope_mismatch");
    }
    if candidates.current.is_none()
        && !matches!(
            scope.result,
            Scope::LocalInventory
                | Scope::LocalNameless
                | Scope::LocalNamelessChild
                | Scope::HistoricalInventory
                | Scope::Hold(_)
        )
    {
        return Verdict::Hold("hosted_candidate_unresolved");
    }
    if matches!(
        scope.result,
        Scope::LocalNameless | Scope::LocalNamelessChild
    ) && candidates.current.is_some()
    {
        return Verdict::Hold("nameless_with_current");
    }
    let hosted = match scope.result {
        Scope::Hold(reason) => return Verdict::Hold(reason),
        Scope::HerdrFirstCreate => Some(Absence::HerdrFirstCreate),
        Scope::HerdrRetired => Some(Absence::HerdrRetired),
        Scope::HerdrHistorical => Some(Absence::HerdrHistorical),
        Scope::LocalInventory
        | Scope::LocalNameless
        | Scope::LocalNamelessChild
        | Scope::HistoricalInventory => None,
    };
    let names = match inventory {
        Inventory::Sessions(names) => names.as_slice(),
        Inventory::Empty(_) => &[],
        Inventory::ProbeFailed(_) => {
            let trace = candidates.names.iter().any(|c| {
                matches!(c.origin, Origin::Binding(_) | Origin::Canonical)
                    || owners.get(&c.name).is_some_and(Option::is_some)
            });
            // A Legacy history may still run its own candidate in tmux; only a listing shows it gone.
            return match (hosted, trace) {
                (Some(absence), false) if absence != Absence::HerdrHistorical => {
                    Verdict::Absent(absence)
                }
                _ => Verdict::Hold("probe_failed"),
            };
        }
    };
    if names.iter().any(|name| {
        candidates.names.iter().any(|c| c.name == *name)
            || owners.get(name) == Some(&Some(candidates.channel))
    }) {
        return Verdict::Hold("watcher_unbound");
    }
    // A Legacy history may still run the tmux an earlier binding of this channel named.
    if hosted == Some(Absence::HerdrHistorical)
        && names
            .iter()
            .any(|name| candidates.bound_history.contains(name))
    {
        return Verdict::Hold("owner_unresolved");
    }
    if let Some(absence) = hosted {
        return Verdict::Absent(absence);
    }
    // Only a name in AgentDesk's tmux namespace can be this channel's session under a name its
    // own evidence lacks; a session it names or owns already held above.
    let namespace = format!(
        "{}-",
        crate::domain::provider::naming::tmux_session_prefix()
    );
    if names.iter().any(|name| {
        name.starts_with(&namespace)
            && !matches!(owners.get(name), Some(Some(owner)) if *owner != candidates.channel)
    }) {
        return Verdict::Hold("owner_unresolved");
    }
    if candidates.current.is_none()
        && !matches!(scope.result, Scope::HistoricalInventory)
        && !(candidates.names.is_empty()
            && (matches!(scope.result, Scope::LocalNamelessChild)
                || matches!(scope.result, Scope::LocalNameless) && names.is_empty()))
    {
        return Verdict::Hold("candidate_unresolved");
    }
    Verdict::Absent(Absence::LocalInventory)
}

// Keep the existing read-only resolver adapter and its witnesses in one module.
fn observed_row(lookup: &HostedLookup) -> HostWitness {
    session_record_witness(lookup)
}
fn observed_marker(marker: HostKindMarker) -> HostWitness {
    marker_witness(marker)
}
fn raw_evidence(
    key: Option<String>,
    name: Option<String>,
    exact: &HostedLookup,
    marker: HostKindMarker,
    runtime: Option<crate::services::agent_protocol::RuntimeHandoffKind>,
    process: bool,
) -> SessionTargetEvidence {
    SessionTargetEvidence {
        session_key: key,
        session_name: name,
        session_record: observed_row(exact),
        inflight_locator: HostWitness::Absent,
        host_marker: observed_marker(marker),
        runtime_kind_marker: runtime,
        process_registry_hit: process,
        ..SessionTargetEvidence::unread()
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
fn bound_to(config: &Config, channel: u64) -> Vec<(&str, &crate::config::AgentChannel)> {
    let id = |b: &crate::config::AgentChannel| b.channel_id().and_then(|id| id.parse().ok());
    let all = config.agents.iter().flat_map(|a| a.channels.iter());
    all.filter(|(_, b)| id(b) == Some(channel)).collect()
}
async fn registration_channel(
    shared: &crate::services::discord::SharedData,
    config: &Config,
    channel: poise::serenity_prelude::ChannelId,
) -> Option<u64> {
    use crate::services::discord::session_runtime::{checked_thread_parent, known_thread_parent};
    if !bound_to(config, channel.get()).is_empty() {
        return Some(channel.get());
    }
    if let Some(parent) = known_thread_parent(channel) {
        return Some(parent);
    }
    let http = shared.serenity_http_or_token_fallback()?;
    let parent = checked_thread_parent(&http, channel).await.ok()?;
    Some(parent.unwrap_or(channel).get())
}
fn registered_tui(config: &Config, channel: u64, provider: &ProviderKind) -> bool {
    let bindings = bound_to(config, channel);
    !bindings.is_empty()
        && bindings.iter().all(|(name, binding)| {
            let name = binding
                .provider()
                .unwrap_or_else(|| (*name).into())
                .trim()
                .to_ascii_lowercase();
            name == provider.as_str() && channel_effective_tui_request(config, binding, &name)
        })
}
/// `registration` is what [`registration_channel`] read for `channel`; neither may be Herdr's.
fn local_registration(
    config: &Config,
    channel: u64,
    registration: u64,
    provider: &ProviderKind,
) -> bool {
    use crate::config::session_hosts::has_herdr_endpoint;
    registered_tui(config, registration, provider)
        && !has_herdr_endpoint(channel)
        && !has_herdr_endpoint(registration)
}

#[cfg(any(test, feature = "test-support"))]
pub mod dormancy_hook_test_support;
#[cfg(test)]
#[path = "unbound/unit_tests.rs"]
mod tests;

mod binding_metadata;
pub mod cross_runtime_owners;
pub mod exact_bound;
pub mod herdr_bound;
pub(super) mod hold_leaf;
pub mod live;
pub mod routine_owner;

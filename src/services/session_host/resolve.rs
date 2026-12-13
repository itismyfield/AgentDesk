// Only the keyed teardown gate calls the resolver so far; the rest waits for its consumers.
#![cfg_attr(not(test), allow(dead_code))]

use super::herdr_host::UnconfiguredHerdrHost;
use super::model::{HostKind, HostKindResolution, HostKindSource, HostSessionRef};
use super::process_host::ProcessHost;
use super::tmux_host::TmuxHost;
use super::traits::InteractiveSessionHost;
use crate::domain::session_identity::tmux_name_from_session_key;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::session_host::{HostKindMarker, read_host_kind_marker};

/// Host-kind evidence the caller already read at its own site. The resolver
/// performs no lookups, so each site keeps its probe order and timeouts.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostEvidence<'a> {
    pub session_name: Option<&'a str>,
    /// Turn-bound `runtime_kind` (inflight row or cancel token).
    pub durable_runtime_kind: Option<RuntimeHandoffKind>,
    /// `tmux_common::resolve_tmux_runtime_kind_marker(name)` as read by the caller.
    pub runtime_kind_marker: Option<RuntimeHandoffKind>,
    pub process_registry_hit: bool,
}

/// Pure: votes in fixed evidence order; disagreement reports the first vote and
/// the first vote that differs from it.
pub fn resolve_host_kind(evidence: HostEvidence<'_>) -> HostKindResolution {
    if !evidence
        .session_name
        .is_some_and(|name| !name.trim().is_empty())
    {
        return HostKindResolution::Unknown;
    }
    let mut votes: Vec<(HostKind, HostKindSource)> = Vec::with_capacity(3);
    if let Some(kind) = evidence.durable_runtime_kind {
        votes.push((kind_hint(kind), HostKindSource::DurableRuntimeKind));
    }
    if let Some(kind) = evidence.runtime_kind_marker {
        votes.push((kind_hint(kind), HostKindSource::RuntimeKindMarker));
    }
    if evidence.process_registry_hit {
        votes.push((HostKind::Process, HostKindSource::ProcessRegistry));
    }
    let Some(&first) = votes.first() else {
        return HostKindResolution::Unknown;
    };
    match votes.iter().copied().find(|(kind, _)| *kind != first.0) {
        None => HostKindResolution::Known {
            kind: first.0,
            source: first.1,
        },
        Some(second) => HostKindResolution::Conflict { first, second },
    }
}

// No wildcard arm: a new runtime kind must choose its host here.
fn kind_hint(kind: RuntimeHandoffKind) -> HostKind {
    match kind {
        RuntimeHandoffKind::ProcessBackend => HostKind::Process,
        RuntimeHandoffKind::LegacyTmuxWrapper
        | RuntimeHandoffKind::ClaudeTui
        | RuntimeHandoffKind::CodexTui => HostKind::Tmux,
    }
}

/// How a consumer names a session. The full key is kept as given: no host or
/// name is ever cut from its `:` suffix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionTargetInput {
    SessionKey(String),
    Canonical {
        provider: String,
        token_hash: String,
        channel_id: u64,
    },
    /// Raw name from a legacy compatibility API. Like every input, it reaches a tmux or process
    /// host only through a found sessions row with no hosted record, [`HostWitness::LegacyRow`].
    RawName(String),
}

/// One host-location witness as its reader saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostWitness {
    /// The reader confirmed nothing is recorded.
    Absent,
    /// `target` is the host session id (pane id for Herdr) when the witness names one.
    Known {
        kind: HostKind,
        target: Option<String>,
    },
    /// Present but unparsable, truncated or naming a host this binary does not know.
    Unrecognized(String),
    /// Not read, or the read failed; never taken as absent.
    ReadFailed(String),
    /// Sessions record only: the row was found and has no hosted record.
    LegacyRow,
    /// Sessions record only: no row matched, which never proves a legacy session.
    NoRow,
    /// Sessions record only: the key matched diverging rows or a foreign owner.
    RowConflict(String),
    /// Sessions record only: a retired Herdr record, read as the Herdr witness it holds unless
    /// the host marker shows its session came back to tmux.
    Retired(Box<HostWitness>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetSource {
    SessionRecord,
    InflightLocator,
    HostMarker,
    Legacy(HostKindSource),
}

/// Evidence an injected source read for one target. Start from `unread()` so a
/// witness the source skipped stays fail-closed instead of reading as absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTargetEvidence {
    /// Full key of the matched sessions row.
    pub session_key: Option<String>,
    /// Name the row records for a tmux/process host; never used for Herdr.
    pub session_name: Option<String>,
    pub session_record: HostWitness,
    pub inflight_locator: HostWitness,
    pub host_marker: HostWitness,
    /// Turn-bound kind the caller read itself, such as a cancel token's.
    pub durable_runtime_kind: Option<RuntimeHandoffKind>,
    /// Kind the inflight row stores; a separate vote, so a disagreement stays visible.
    pub inflight_runtime_kind: Option<RuntimeHandoffKind>,
    /// A runtime kind was stored but this binary does not know it.
    pub runtime_kind_unrecognized: bool,
    pub runtime_kind_marker: Option<RuntimeHandoffKind>,
    pub process_registry_hit: bool,
    /// Two readings named different sessions; a later merge never clears it.
    pub name_conflict: Option<String>,
}

impl SessionTargetEvidence {
    pub fn unread() -> Self {
        let unread = || HostWitness::ReadFailed("not read".to_string());
        Self {
            session_key: None,
            session_name: None,
            session_record: unread(),
            inflight_locator: unread(),
            host_marker: unread(),
            durable_runtime_kind: None,
            inflight_runtime_kind: None,
            runtime_kind_unrecognized: false,
            runtime_kind_marker: None,
            process_registry_hit: false,
            name_conflict: None,
        }
    }

    /// Reads the `.host_kind` marker under the matched key's tmux name, the name the
    /// launch writes it under and session cleanup reads it by. Without a key it stays unread.
    pub fn with_host_marker(mut self) -> Self {
        let Some(key) = self.session_key.as_deref() else {
            return self;
        };
        self.host_marker = match tmux_name_from_session_key(key) {
            None => HostWitness::Absent,
            Some(name) => match read_host_kind_marker(&name) {
                HostKindMarker::Absent => HostWitness::Absent,
                HostKindMarker::Known(kind) => HostWitness::Known {
                    kind,
                    target: matches!(kind, HostKind::Tmux | HostKind::Process).then_some(name),
                },
                HostKindMarker::Unrecognized(raw) => HostWitness::Unrecognized(raw),
                HostKindMarker::ReadFailed(error) => HostWitness::ReadFailed(error),
            },
        };
        self
    }
}

/// Reads host evidence for a target; the sessions-row adapter and test fakes implement it.
pub trait SessionTargetEvidenceSource {
    fn read_evidence(&self, input: &SessionTargetInput) -> SessionTargetEvidence;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnknownHost {
    NoHostEvidence,
    Unreadable {
        source: TargetSource,
        detail: String,
    },
    /// The host is known but no witness names the session on it.
    MissingTarget(HostKind),
    /// No sessions row matched the key.
    NoSessionRow,
    /// The sessions lookup matched diverging rows or a foreign owner.
    SessionRowConflict(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetHost {
    Known {
        kind: HostKind,
        source: TargetSource,
        name: String,
    },
    Unknown(UnknownHost),
    /// Two witnesses disagree on the host or on the session it names.
    Conflict {
        first: (HostKind, TargetSource),
        second: (HostKind, TargetSource),
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSessionTarget {
    pub input: SessionTargetInput,
    pub session_key: Option<String>,
    pub host: TargetHost,
}

impl ResolvedSessionTarget {
    /// A tmux/process ref for a known legacy host; Herdr, Unknown and Conflict get none.
    pub fn legacy_ref(&self) -> Option<HostSessionRef<'_>> {
        match &self.host {
            TargetHost::Known {
                kind: HostKind::Tmux,
                name,
                ..
            } => Some(HostSessionRef::tmux(name)),
            TargetHost::Known {
                kind: HostKind::Process,
                name,
                ..
            } => Some(HostSessionRef::process(name)),
            _ => None,
        }
    }
}

pub fn resolve_session_target(
    input: SessionTargetInput,
    source: &dyn SessionTargetEvidenceSource,
) -> ResolvedSessionTarget {
    let mut evidence = source.read_evidence(&input);
    evidence.session_record = settled_record(&evidence);
    // Every tmux or process answer needs a found legacy row (no hosted record, or a settled
    // returned one), whatever the input and whichever witness named the host.
    let host = match resolve_target_host(&evidence) {
        TargetHost::Known {
            kind: HostKind::Tmux | HostKind::Process,
            ..
        } if evidence.session_record != HostWitness::LegacyRow => {
            TargetHost::Unknown(UnknownHost::NoHostEvidence)
        }
        host => host,
    };
    ResolvedSessionTarget {
        input,
        host,
        session_key: evidence.session_key,
    }
}

/// A retired Herdr record whose session returned to tmux reads as a legacy row once the marker
/// names tmux; any other retired record keeps the row off tmux as before.
fn settled_record(evidence: &SessionTargetEvidence) -> HostWitness {
    let tmux = |w: &HostWitness| {
        matches!(
            w,
            HostWitness::Known {
                kind: HostKind::Tmux,
                ..
            }
        )
    };
    match &evidence.session_record {
        HostWitness::Retired(_) if tmux(&evidence.host_marker) => HostWitness::LegacyRow,
        HostWitness::Retired(herdr) => (**herdr).clone(),
        other => other.clone(),
    }
}

/// A name disagreement between readings turns any known host into a Conflict.
fn resolve_target_host(evidence: &SessionTargetEvidence) -> TargetHost {
    match (&evidence.name_conflict, witnessed_host(evidence)) {
        (Some(_), TargetHost::Known { kind, source, .. }) => TargetHost::Conflict {
            first: (kind, source),
            second: (kind, TargetSource::InflightLocator),
        },
        (_, host) => host,
    }
}

/// Explicit witnesses decide first; only a row with none of them keeps the
/// legacy runtime-kind reading.
fn witnessed_host(evidence: &SessionTargetEvidence) -> TargetHost {
    let witnesses = [
        (TargetSource::SessionRecord, &evidence.session_record),
        (TargetSource::InflightLocator, &evidence.inflight_locator),
        (TargetSource::HostMarker, &evidence.host_marker),
    ];
    let mut known = Vec::new();
    for (source, witness) in witnesses {
        match witness {
            HostWitness::Absent | HostWitness::LegacyRow => {}
            HostWitness::NoRow => return TargetHost::Unknown(UnknownHost::NoSessionRow),
            HostWitness::RowConflict(detail) => {
                return TargetHost::Unknown(UnknownHost::SessionRowConflict(detail.clone()));
            }
            HostWitness::Known { kind, target } => {
                let target = target.as_deref().filter(|name| !name.trim().is_empty());
                known.push((*kind, source, target));
            }
            HostWitness::Unrecognized(detail) | HostWitness::ReadFailed(detail) => {
                let detail = detail.clone();
                return TargetHost::Unknown(UnknownHost::Unreadable { source, detail });
            }
            HostWitness::Retired(_) => {
                let detail = "unsettled retired record".to_string();
                return TargetHost::Unknown(UnknownHost::Unreadable { source, detail });
            }
        }
    }
    if evidence.runtime_kind_unrecognized {
        return TargetHost::Unknown(UnknownHost::Unreadable {
            source: TargetSource::Legacy(HostKindSource::DurableRuntimeKind),
            detail: "unrecognized runtime kind".to_string(),
        });
    }
    let session_name = evidence
        .session_name
        .as_deref()
        .filter(|name| !name.trim().is_empty());
    let Some(&(kind, source, _)) = known.first() else {
        return legacy_target_host(evidence, session_name);
    };
    let first = (kind, source);
    let named = known.iter().find_map(|(_, _, target)| *target);
    let differs = known.iter().find(|(other, _, target)| {
        *other != kind || target.is_some_and(|target| Some(target) != named)
    });
    if let Some(&(other, second, _)) = differs {
        return TargetHost::Conflict {
            first,
            second: (other, second),
        };
    }
    if let Some(vote) = host_votes(evidence).find(|(other, _)| *other != kind) {
        return TargetHost::Conflict {
            first,
            second: (vote.0, TargetSource::Legacy(vote.1)),
        };
    }
    let name = match (kind, named) {
        // A Herdr pane id and a tmux name are different identifiers, so only tmux/process compare.
        (HostKind::Tmux | HostKind::Process, Some(name))
            if session_name.is_some_and(|recorded| recorded != name) =>
        {
            return TargetHost::Conflict {
                first,
                second: (kind, TargetSource::SessionRecord),
            };
        }
        (_, Some(name)) => name,
        (HostKind::Tmux | HostKind::Process, None) => match session_name {
            Some(name) => name,
            None => return TargetHost::Unknown(UnknownHost::MissingTarget(kind)),
        },
        (HostKind::Herdr, None) => return TargetHost::Unknown(UnknownHost::MissingTarget(kind)),
    };
    TargetHost::Known {
        kind,
        source,
        name: name.to_string(),
    }
}

/// Legacy votes that name a host. ClaudeTui/CodexTui run on any host, so they
/// never outvote an explicit witness.
fn host_votes(
    evidence: &SessionTargetEvidence,
) -> impl Iterator<Item = (HostKind, HostKindSource)> + '_ {
    let host_bound = |kind: &RuntimeHandoffKind| {
        !matches!(
            kind,
            RuntimeHandoffKind::ClaudeTui | RuntimeHandoffKind::CodexTui
        )
    };
    let durable = [
        evidence.durable_runtime_kind,
        evidence.inflight_runtime_kind,
    ]
    .into_iter()
    .flatten()
    .filter(host_bound)
    .map(|kind| (kind_hint(kind), HostKindSource::DurableRuntimeKind));
    let marker = evidence
        .runtime_kind_marker
        .filter(host_bound)
        .map(|kind| (kind_hint(kind), HostKindSource::RuntimeKindMarker));
    let registry = evidence
        .process_registry_hit
        .then_some((HostKind::Process, HostKindSource::ProcessRegistry));
    durable.chain(marker).chain(registry)
}

fn legacy_target_host(evidence: &SessionTargetEvidence, session_name: Option<&str>) -> TargetHost {
    let durable = match (
        evidence.durable_runtime_kind,
        evidence.inflight_runtime_kind,
    ) {
        (Some(caller), Some(row)) if kind_hint(caller) != kind_hint(row) => {
            let source = TargetSource::Legacy(HostKindSource::DurableRuntimeKind);
            return TargetHost::Conflict {
                first: (kind_hint(caller), source),
                second: (kind_hint(row), source),
            };
        }
        (caller, row) => caller.or(row),
    };
    let legacy = HostEvidence {
        session_name,
        durable_runtime_kind: durable,
        runtime_kind_marker: evidence.runtime_kind_marker,
        process_registry_hit: evidence.process_registry_hit,
    };
    match (resolve_host_kind(legacy), session_name) {
        (HostKindResolution::Known { kind, source }, Some(name)) => TargetHost::Known {
            kind,
            source: TargetSource::Legacy(source),
            name: name.to_string(),
        },
        // No host vote keeps the pre-Herdr tmux reading, still subject to the legacy-row check.
        (HostKindResolution::Unknown, Some(name)) => TargetHost::Known {
            kind: HostKind::Tmux,
            source: TargetSource::SessionRecord,
            name: name.to_string(),
        },
        (HostKindResolution::Conflict { first, second }, _) => TargetHost::Conflict {
            first: (first.0, TargetSource::Legacy(first.1)),
            second: (second.0, TargetSource::Legacy(second.1)),
        },
        _ => TargetHost::Unknown(UnknownHost::NoHostEvidence),
    }
}

static TMUX_HOST: TmuxHost = TmuxHost;
static PROCESS_HOST: ProcessHost = ProcessHost;
static UNCONFIGURED_HERDR_HOST: UnconfiguredHerdrHost = UnconfiguredHerdrHost;

/// Herdr gets the boot registry's one local endpoint, read-only since input goes through its
/// gate; without exactly one it gets the fail-closed host, never a default socket.
pub fn host_for(kind: HostKind) -> &'static dyn InteractiveSessionHost {
    match kind {
        HostKind::Tmux => &TMUX_HOST,
        HostKind::Process => &PROCESS_HOST,
        HostKind::Herdr => super::herdr_registry::registry()
            .sole_host()
            .unwrap_or(&UNCONFIGURED_HERDR_HOST),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use HostKindSource::{DurableRuntimeKind, ProcessRegistry, RuntimeKindMarker};
    use RuntimeHandoffKind as R;

    fn named() -> HostEvidence<'static> {
        HostEvidence {
            session_name: Some("AgentDesk-claude-test"),
            ..HostEvidence::default()
        }
    }

    fn known(kind: HostKind, source: HostKindSource) -> HostKindResolution {
        HostKindResolution::Known { kind, source }
    }

    #[test]
    fn durable_tmux_with_registry_hit_is_a_conflict() {
        let evidence = HostEvidence {
            durable_runtime_kind: Some(R::ClaudeTui),
            process_registry_hit: true,
            ..named()
        };
        assert_eq!(
            resolve_host_kind(evidence),
            HostKindResolution::Conflict {
                first: (HostKind::Tmux, DurableRuntimeKind),
                second: (HostKind::Process, ProcessRegistry),
            }
        );
    }

    #[test]
    fn process_host_advertises_no_capabilities() {
        use crate::services::session_host::model::{
            HostCapabilities, HostError, HostLiveness, HostMutation, HostPresence, HostRefusal,
        };
        let evidence = HostEvidence {
            durable_runtime_kind: Some(R::ProcessBackend),
            ..named()
        };
        assert_eq!(
            resolve_host_kind(evidence),
            known(HostKind::Process, DurableRuntimeKind)
        );
        let host = host_for(HostKind::Process);
        let target = HostSessionRef::process(evidence.session_name.unwrap());
        assert_eq!(host.kind(), HostKind::Process);
        assert_eq!(host.capabilities(), HostCapabilities::default());
        assert_eq!(host.presence(target), HostPresence::Missing);
        assert_eq!(host.liveness(target), HostLiveness::DeadOrAbsent);
        assert_eq!(
            host.send_text(target, "test"),
            Ok(HostMutation::Refused(HostRefusal::Unsupported {
                kind: HostKind::Process,
                op: "send_text",
            }))
        );
        assert_eq!(host.execution_pid(target), Ok(None));
        let other = HostSessionRef::herdr_pane(target.name);
        let error = HostError::Unsupported(HostKind::Herdr, "legacy_name");
        assert_eq!(host.presence(other), HostPresence::ProbeFailed);
        assert_eq!(host.liveness(other), HostLiveness::ProbeError);
        assert_eq!(host.send_text(other, "test"), Err(error.clone()));
        assert_eq!(host.execution_pid(other), Err(error));
    }

    struct FakeSource {
        evidence: SessionTargetEvidence,
        inputs: std::cell::RefCell<Vec<SessionTargetInput>>,
    }

    impl SessionTargetEvidenceSource for FakeSource {
        fn read_evidence(&self, input: &SessionTargetInput) -> SessionTargetEvidence {
            self.inputs.borrow_mut().push(input.clone());
            self.evidence.clone()
        }
    }

    fn resolve(
        input: SessionTargetInput,
        evidence: SessionTargetEvidence,
    ) -> ResolvedSessionTarget {
        let source = FakeSource {
            evidence,
            inputs: Default::default(),
        };
        let resolved = resolve_session_target(input.clone(), &source);
        assert_eq!(
            source.inputs.into_inner(),
            vec![input],
            "one read, whole input"
        );
        resolved
    }

    fn key(key: &str) -> SessionTargetInput {
        SessionTargetInput::SessionKey(key.to_string())
    }

    fn absent() -> SessionTargetEvidence {
        SessionTargetEvidence {
            session_record: HostWitness::Absent,
            inflight_locator: HostWitness::Absent,
            host_marker: HostWitness::Absent,
            ..SessionTargetEvidence::unread()
        }
    }

    fn witness(kind: HostKind, target: Option<&str>) -> HostWitness {
        HostWitness::Known {
            kind,
            target: target.map(str::to_string),
        }
    }

    fn target(kind: HostKind, source: TargetSource, name: &str) -> TargetHost {
        TargetHost::Known {
            kind,
            source,
            name: name.to_string(),
        }
    }

    const TUI_NAME: &str = "AgentDesk-claude-adk:cc";

    // A retired Herdr record reads as a legacy row only once the marker names tmux, which a
    // return writes after the execution ended; otherwise it stays the Herdr witness it holds.
    #[test]
    fn a_retired_herdr_record_is_a_legacy_row_only_once_its_marker_names_tmux() {
        let retired = |host_marker| SessionTargetEvidence {
            session_name: Some(TUI_NAME.to_string()),
            session_record: HostWitness::Retired(Box::new(witness(HostKind::Herdr, Some("w1-1")))),
            durable_runtime_kind: Some(R::ClaudeTui),
            host_marker,
            ..absent()
        };
        let returned = resolve(
            key("claude/h/mac-mini:x"),
            retired(witness(HostKind::Tmux, None)),
        );
        assert_eq!(
            returned.host,
            target(HostKind::Tmux, TargetSource::HostMarker, TUI_NAME)
        );
        for marker in [
            witness(HostKind::Herdr, Some("w1-1")),
            HostWitness::Absent,
            HostWitness::ReadFailed("unread".into()),
        ] {
            let kept = resolve(key("claude/h/mac-mini:x"), retired(marker.clone()));
            assert!(
                !matches!(
                    kept.host,
                    TargetHost::Known {
                        kind: HostKind::Tmux,
                        ..
                    }
                ),
                "{marker:?}: {:?}",
                kept.host
            );
        }
    }

    #[test]
    fn herdr_record_outlives_marker_and_inflight_loss() {
        let lost_marker = SessionTargetEvidence {
            session_name: Some(TUI_NAME.to_string()),
            session_record: witness(HostKind::Herdr, Some("w1-1")),
            durable_runtime_kind: Some(R::ClaudeTui),
            runtime_kind_marker: Some(R::ClaudeTui),
            ..absent()
        };
        let resolved = resolve(key("claude/h/mac-mini:x"), lost_marker.clone());
        assert_eq!(
            resolved.host,
            target(HostKind::Herdr, TargetSource::SessionRecord, "w1-1"),
            "TUI runtime kinds must not outvote the Herdr record"
        );
        assert_eq!(resolved.legacy_ref(), None);

        let legacy_row = SessionTargetEvidence {
            session_record: HostWitness::LegacyRow,
            ..lost_marker
        };
        assert_eq!(
            resolve(key("claude/h/mac-mini:x"), legacy_row).host,
            target(
                HostKind::Tmux,
                TargetSource::Legacy(DurableRuntimeKind),
                TUI_NAME
            ),
            "a row with no host witness keeps its legacy tmux reading"
        );
    }
}

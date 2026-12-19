//! Scope of read-only Unbound observations.
use super::*;

pub(super) fn checked_child_parent(
    provider: &ProviderKind,
    channel: ChannelId,
    registration: Option<u64>,
) -> Option<u64> {
    use crate::services::session_host::surface_policy::{self, Relation};
    if !matches!(
        provider,
        ProviderKind::Claude | ProviderKind::Codex | ProviderKind::Antigravity
    ) {
        return None;
    }
    let Relation::Child { parent } = surface_policy::relation(channel.get()) else {
        return None;
    };
    let known = crate::services::discord::session_runtime::known_thread_parent(channel);
    (parent != channel.get()
        && registration.is_none_or(|id| id == parent)
        && known.is_none_or(|id| id == parent))
    .then_some(parent)
}

pub(super) fn pristine_child_init(
    provider: &ProviderKind,
    channel: u64,
    parent: u64,
) -> Option<crate::services::tui_o::store::Initialized> {
    use crate::services::discord::{
        outbound::completed_turn_ledger::o_pending, terminal_delivery_custody,
        tui_direct_pending_start,
    };
    use crate::services::tui_o::store::OStore;
    use crate::services::tui_prompt_dedupe::binding_events::claude_fold;

    let root = crate::config::runtime_root()?;
    let init = OStore::existing(&root)?.pristine_child_prelaunch(channel, parent)?;
    ((*provider != ProviderKind::Claude
        || claude_fold::read_thread_resumes(channel).is_ok_and(|resumes| resumes.is_empty()))
        && tui_direct_pending_start::no_pending_channel_start(provider.as_str(), channel)
        && terminal_delivery_custody::retains_channel(channel) == Ok(false)
        && o_pending::no_pending(provider, channel))
    .then_some(init)
}

impl Files {
    pub(super) fn effective_registration(&self, id: ChannelId, raw: Option<u64>) -> u64 {
        raw.or_else(|| self.pristine_child.as_ref()?.policy_parent)
            .unwrap_or(id.get())
    }

    pub(super) fn historical_binding_name(&self) -> Option<&str> {
        if !self.binding_only() {
            return None;
        }
        let candidates = self.candidates.as_ref().ok()?;
        let name = &candidates.names.first()?.name;
        candidates
            .names
            .iter()
            .all(|c| c.name == *name)
            .then_some(name.as_str())
    }
}

impl Snapshot {
    fn historical_scope(&self, candidates: &Candidates, absent: Scope, registration: u64) -> Scope {
        if !registered_tui(&self.config, registration, &self.provider) {
            return Scope::Hold("historical_scope_unresolved");
        }
        let prefix = self.provider.build_tmux_session_name("");
        for candidate in &candidates.names {
            let label = &candidate.name;
            if !label.strip_prefix(&prefix).is_some_and(|basis| {
                !basis.is_empty() && self.provider.build_tmux_session_name(basis) == *label
            }) {
                return Scope::Hold("historical_scope_unresolved");
            }
            let Some(trace) = self.files.traces.get(label) else {
                return Scope::Hold("probe_failed");
            };
            let Ok(runtime) = trace.runtime else {
                return Scope::Hold("probe_failed");
            };
            if matches!(trace.marker, HostKindMarker::ReadFailed(_)) {
                return Scope::Hold("probe_failed");
            }
            let runtime_matches = match runtime {
                None | Some(RuntimeHandoffKind::LegacyTmuxWrapper) => true,
                Some(RuntimeHandoffKind::ClaudeTui) => self.provider == ProviderKind::Claude,
                Some(RuntimeHandoffKind::CodexTui) => self.provider == ProviderKind::Codex,
                Some(RuntimeHandoffKind::ProcessBackend) => false,
            };
            if trace.process.is_some()
                || !runtime_matches
                || !matches!(
                    trace.marker,
                    HostKindMarker::Absent | HostKindMarker::Known(HostKind::Tmux)
                )
            {
                return Scope::Hold("foreign_candidate_trace");
            }
            let nonce = self
                .files
                .bindings
                .iter()
                .rev()
                .find(|event| {
                    event.tmux_session == *label
                        && !matches!(event.record, BindingRecord::Rejected { .. })
                })
                .map(|event| event.execution_nonce.as_str());
            if !self.ownership.as_ref().is_some_and(|owners| {
                owners.admits(label, self.channel.get())
                    && owners.matches_historical_nonce(label, nonce)
            }) {
                return Scope::Hold("owner_unresolved");
            }
        }
        absent
    }

    pub fn scope(&self, shared: &SharedData) -> HostScope {
        let registration = self
            .files
            .effective_registration(self.channel, self.registration);
        let candidates = self.files.candidates.as_ref().ok();
        let name = candidates.and_then(|c| c.current.as_deref());
        if self
            .ownership
            .as_ref()
            .is_some_and(|owners| owners.routine_thread_running())
        {
            return HostScope {
                channel: self.channel.get(),
                provider: self.provider.clone(),
                name: name.unwrap_or_default().into(),
                result: Scope::Hold("routine_running"),
            };
        }
        let historical = match (&self.exact, &self.canonical) {
            (HostedLookup::Missing, HostedLookup::Missing) => self
                .files
                .historical_binding_name()
                .map(|name| (name, Scope::HistoricalInventory)),
            (HostedLookup::Found(row), HostedLookup::Found(_))
                if self.exact == self.canonical
                    && row.record == HostedRecord::Legacy
                    && matches!(self.files.row, Ok(None))
                    && crate::config::session_hosts::has_herdr_endpoint(self.channel.get()) =>
            {
                name.filter(|name| {
                    self.canonical_target.as_ref().is_some_and(|target| {
                        target
                            .as_ref()
                            .is_ok_and(|target| target.ended_legacy(row.session_id(), name))
                    })
                })
                .map(|name| (name, Scope::HerdrHistorical))
            }
            _ => None,
        };
        if let (Some((name, absent)), Some(candidates)) = (historical, candidates) {
            return HostScope {
                channel: self.channel.get(),
                provider: self.provider.clone(),
                name: name.into(),
                result: self.historical_scope(candidates, absent, registration),
            };
        }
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
            let child = self.child_session_free
                && self.files.pristine_child.is_some()
                && registered_tui(&self.config, registration, &self.provider)
                && self
                    .ownership
                    .as_ref()
                    .is_some_and(|owners| owners.recovery_reads_valid(std::iter::empty()));
            let id = self.channel.get();
            let local =
                registered && local_registration(&self.config, id, registration, &self.provider);
            return if (local || child)
                && candidates.is_some_and(|c| c.names.is_empty() && !c.inflight)
                && matches!(self.files.row, Ok(None))
                && self.exact == HostedLookup::Missing
                && self.canonical == HostedLookup::Missing
            {
                HostScope {
                    result: if child {
                        Scope::LocalNamelessChild
                    } else {
                        Scope::LocalNameless
                    },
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
            registration,
            provider: &self.provider,
            token_hash: &shared.token_hash,
            name,
            config: &self.config,
            expected_owner: &owner,
            exact_key: &key,
            exact: &self.exact,
            canonical: &self.canonical,
            legacy_absence: matches!(self.legacy_absence, Some(Ok(_))),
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

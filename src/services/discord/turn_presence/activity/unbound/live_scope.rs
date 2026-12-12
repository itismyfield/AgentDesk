//! Scope of read-only Unbound observations.
use super::*;

impl Files {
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
    fn historical_scope(&self, candidates: &Candidates, absent: Scope) -> Scope {
        if !registered_tui(&self.config, self.registration, &self.provider) {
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
                            .is_ok_and(|target| target.disconnected(row.session_id(), name))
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
                result: self.historical_scope(candidates, absent),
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
            return if registered
                && candidates.is_some_and(|c| c.names.is_empty() && !c.inflight)
                && matches!(self.files.row, Ok(None))
                && self.exact == HostedLookup::Missing
                && self.canonical == HostedLookup::Missing
                && local_registration(
                    &self.config,
                    self.channel.get(),
                    self.registration,
                    &self.provider,
                ) {
                HostScope {
                    result: Scope::LocalNameless,
                    ..hold("unused")
                }
            } else {
                hold("current_unresolved")
            };
        };
        if let (Some(_), Some(candidates)) = (&self.files.recovered, candidates)
            && let Scope::Hold(reason) = self.historical_scope(candidates, Scope::LocalInventory)
        {
            return hold(reason);
        }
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
            registration: self.registration,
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

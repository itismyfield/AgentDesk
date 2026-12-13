use serde::{Deserialize, Serialize};

use super::{AttemptId, ChannelStore, Refusal, SourceHandle, SourceId, State, StoreError};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceBinding {
    pub namespace: String,
    pub channel: u64,
    pub logical: String,
    pub nonce: String,
    pub ordinal: u64,
    pub session: String,
    pub file: [u64; 2],
    pub start: u64,
}

impl SourceBinding {
    pub(super) fn names(
        &self,
        attempt: &AttemptId,
        source: &crate::domain::human_input::native_source::Source,
        handle: &SourceHandle,
    ) -> bool {
        self.namespace == attempt.namespace
            && self.channel == handle.owner
            && self.ordinal == handle.ordinal
            && self.session == source.session_id
            && self.file == source.file
            && self.start == source.offset
            && source.target["owner"] == self.logical
            && source.target["execution_nonce"] == self.nonce
            && !self.logical.trim().is_empty()
            && !self.nonce.trim().is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRelease {
    pub serial: u64,
    pub from: SourceBinding,
    pub to: SourceBinding,
    pub to_attempt: AttemptId,
    pub through: u64,
    pub digest: String,
}

impl SourceRelease {
    pub(super) fn valid(&self) -> bool {
        self.serial > 0
            && self.from.channel != self.to.channel
            && self.from.namespace == self.to.namespace
            && self.to.namespace == self.to_attempt.namespace
            && !self.to_attempt.key.is_empty()
            && self.from.session == self.to.session
            && self.from.file[1] == self.to.file[1]
            && self.from.start <= self.through
            && self.through <= self.to.start
            && self.digest.len() == 64
            && self.digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceGrant {
    pub source: crate::domain::human_input::native_source::Source,
    pub release: SourceRelease,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSeal {
    pub binding: SourceBinding,
    pub through: u64,
    pub digest: String,
}

impl SourceSeal {
    fn valid(&self) -> bool {
        self.binding.start <= self.through
            && self.digest.len() == 64
            && self.digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRoute {
    pub serial: u64,
    pub binding: SourceBinding,
    pub floor: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<SourceRelease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<SourceRelease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seal: Option<SourceSeal>,
}

impl SourceRoute {
    pub(super) fn allows(&self, handle: &SourceHandle) -> bool {
        self.release.is_none()
            && self.binding.channel == handle.owner
            && self.floor <= handle.range[0]
    }
}

pub(super) fn bind(
    state: &mut State,
    attempt: &AttemptId,
    handle: &SourceHandle,
    binding: SourceBinding,
    from: Option<SourceRelease>,
) -> Result<bool, Refusal> {
    let saved = state.floor.routes.get(&handle.source);
    let route = if let Some(old) = saved.filter(|route| route.release.is_none()) {
        if from.is_some() || !old.allows(handle) {
            return Err(Refusal::ForeignSource);
        }
        if binding.ordinal < old.binding.ordinal {
            return Ok(false);
        }
        if binding.ordinal == old.binding.ordinal {
            if binding.logical != old.binding.logical
                || binding.nonce != old.binding.nonce
                || binding.session != old.binding.session
                || binding.file[1] != old.binding.file[1]
            {
                return Err(Refusal::ForeignSource);
            }
            return Ok(false);
        }
        SourceRoute {
            binding,
            seal: None,
            ..old.clone()
        }
    } else if let Some(from) = from {
        if !from.valid()
            || &from.to_attempt != attempt
            || from.to != binding
            || saved.is_some_and(|old| old.serial >= from.serial)
        {
            return Err(Refusal::ForeignSource);
        }
        let next = from.serial.checked_add(1).ok_or(Refusal::OverBudget)?;
        SourceRoute {
            serial: next,
            binding,
            floor: from.through,
            from: Some(from),
            release: None,
            seal: None,
        }
    } else {
        if saved.is_some() {
            return Err(Refusal::ForeignSource);
        }
        SourceRoute {
            serial: 1,
            floor: binding.start,
            binding,
            from: None,
            release: None,
            seal: None,
        }
    };
    state.floor.routes.insert(handle.source.clone(), route);
    state.floor.register_route(&handle.source, handle.ordinal);
    Ok(true)
}

pub(super) fn seal(
    state: &mut State,
    source: &SourceId,
    seal: SourceSeal,
) -> Result<bool, Refusal> {
    let route = state
        .floor
        .routes
        .get_mut(source)
        .ok_or(Refusal::ForeignSource)?;
    if route.binding != seal.binding || route.release.is_some() || !seal.valid() {
        return Err(Refusal::ForeignSource);
    }
    match &route.seal {
        Some(old) if *old == seal => Ok(false),
        Some(_) => Err(Refusal::ForeignSource),
        None => {
            route.seal = Some(seal);
            Ok(true)
        }
    }
}

fn closing_ordinals(
    state: &State,
    source: &SourceId,
    release: &SourceRelease,
) -> Result<Option<Vec<u64>>, Refusal> {
    let route = state
        .floor
        .routes
        .get(source)
        .ok_or(Refusal::ForeignSource)?;
    if route.release.as_ref() == Some(release) {
        return Ok(None);
    }
    if route.release.is_some()
        || route.serial != release.serial
        || route.binding != release.from
        || !release.valid()
        || route.seal.as_ref().is_none_or(|sealed| {
            sealed.binding != release.from
                || sealed.through != release.through
                || sealed.digest != release.digest
        })
    {
        return Err(Refusal::ForeignSource);
    }
    let mut closed = vec![route.binding.ordinal];
    for attempt in state.attempts.values() {
        if let Some(handle) = attempt
            .phase
            .source()
            .filter(|handle| &handle.source == source)
        {
            if super::retention::obligation(&state.floor, attempt)
                == super::retention::Obligation::Debt
                || handle.range[1] > release.through
            {
                return Err(Refusal::SourceLive);
            }
            closed.push(handle.ordinal);
        } else if attempt.phase.source().is_none() && attempt.phase.unresolved() {
            let proposed = attempt
                .attribution
                .as_ref()
                .map(|attr| &attr.key.attempt.source);
            use crate::services::turn_orchestrator::queued_head::v2_types::AttemptSource;
            if match proposed {
                Some(AttemptSource::PreSource {
                    expected_session_id,
                    expected_transcript,
                    ..
                }) => {
                    expected_session_id.as_ref() == Some(&route.binding.session)
                        || expected_transcript.as_ref() == Some(&source.path)
                }
                Some(AttemptSource::Existing {
                    session_id,
                    transcript,
                    file,
                    ..
                }) => {
                    session_id == &route.binding.session
                        && (transcript == &source.path || *file == route.binding.file)
                }
                None => false,
            } {
                return Err(Refusal::SourceLive);
            }
        }
    }
    Ok(Some(closed))
}

pub(super) fn close(
    state: &mut State,
    source: &SourceId,
    release: SourceRelease,
) -> Result<bool, Refusal> {
    let Some(closed) = closing_ordinals(state, source, &release)? else {
        return Ok(false);
    };
    for ordinal in closed {
        state.floor.close(ordinal);
    }
    state
        .floor
        .routes
        .get_mut(source)
        .ok_or(Refusal::ForeignSource)?
        .release = Some(release);
    Ok(true)
}

impl ChannelStore {
    pub fn source_route(&self, source: &SourceId) -> Option<&SourceRoute> {
        self.settlement().committed.floor.routes.get(source)
    }

    pub fn source_bindings(&self, nonce: &str) -> Vec<(SourceId, SourceBinding)> {
        self.settlement()
            .committed
            .floor
            .routes
            .iter()
            .filter(|(_, route)| {
                route.release.is_none() && route.seal.is_none() && route.binding.nonce == nonce
            })
            .map(|(source, route)| (source.clone(), route.binding.clone()))
            .collect()
    }

    #[cfg(unix)]
    pub async fn stage_source_grant(
        &mut self,
        attempt: &AttemptId,
        grant: SourceGrant,
    ) -> Result<(), StoreError> {
        self.commit_event(super::SettlementEvent::StageSourceGrant {
            attempt: attempt.clone(),
            grant,
        })
        .await
        .map(|_| ())
    }

    #[cfg(unix)]
    pub fn staged_source_grants(&self) -> Vec<(AttemptId, SourceGrant)> {
        self.settlement()
            .attempts()
            .filter_map(|(id, attempt)| {
                let grant = attempt
                    .attribution
                    .as_ref()?
                    .live
                    .as_ref()?
                    .source_grant
                    .as_ref()?;
                Some((id.clone(), grant.clone()))
            })
            .collect()
    }

    #[cfg(unix)]
    pub async fn seal_source(
        &mut self,
        source: SourceId,
        seal: SourceSeal,
    ) -> Result<(), StoreError> {
        self.commit_event(super::SettlementEvent::SealSource { source, seal })
            .await
            .map(|_| ())
    }

    #[cfg(unix)]
    pub fn check_source_release(
        &self,
        source: &SourceId,
        release: &SourceRelease,
    ) -> Result<(), StoreError> {
        closing_ordinals(&self.settlement().committed, source, release)
            .map(drop)
            .map_err(StoreError::Refused)
    }

    #[cfg(unix)]
    pub async fn release_source(
        &mut self,
        source: SourceId,
        release: SourceRelease,
    ) -> Result<(), StoreError> {
        self.commit_event(super::SettlementEvent::ReleaseSource { source, release })
            .await
            .map(|_| ())
    }

    pub(super) fn check_source_owner(
        &self,
        attempt: &AttemptId,
        range: Option<(u64, u64)>,
    ) -> Result<(), StoreError> {
        if !self.is_activated() {
            return Ok(());
        }
        let source = self
            .settlement()
            .attempt(attempt)
            .and_then(|attempt| attempt.phase.source())
            .ok_or(StoreError::Refused(Refusal::Unbound))?;
        if !self.source_route(&source.source).is_some_and(|route| {
            route.allows(source)
                && range.is_none_or(|(start, end)| {
                    route.floor <= start
                        && route.seal.as_ref().is_none_or(|seal| end <= seal.through)
                })
        }) {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        Ok(())
    }
}

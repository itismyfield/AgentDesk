//! A shared, derived view of thread children: each one's own adoption under its parent's policy.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, Once, PoisonError};
use std::time::{Duration, Instant};

use super::{Adoption, BootChannels, Candidate, Site};
use crate::db::dispatched_sessions::hosted_execution::record::HostedExecution;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::session_host::surface_policy::{Relation, VerifiedSurface};
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::shadow::capture::Fingerprint;
use crate::services::tui_o::store::{Initialized, OStore};

mod lifecycle;
pub(crate) use lifecycle::RetirementTicket;

const RECORD_RECHECK: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
struct RecordStamp {
    fingerprint: Fingerprint,
    checked: Instant,
}

#[derive(Clone, Debug, Default)]
struct ChildEntry {
    parent: Option<u64>,
    kind: Option<RuntimeHandoffKind>,
    candidate: Option<Candidate>,
    held: bool,
    conflict: bool,
    lookup_failed: bool,
    checked_non_thread: bool,
    record_unreadable: bool,
    record_stamp: Option<RecordStamp>,
    boot_discovered: bool,
    policy_alarm: Option<(tokio::time::Instant, bool)>,
    /// The checked relationship a placement resolved; only a child holding it can first init.
    surface: Option<VerifiedSurface>,
    life: lifecycle::Lifecycle,
}

/// A resolved child of an O parent, as every snapshot clone reads it.
#[derive(Clone, Debug)]
pub struct Child {
    pub(crate) parent: u64,
    pub(crate) kind: RuntimeHandoffKind,
    pub candidate: Candidate,
}

#[cfg(test)]
thread_local! {
    pub(crate) static OWNER_STATE_READ: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

impl Child {
    pub(crate) fn body_owner(&self) -> bool {
        let state = self.candidate.lock();
        #[cfg(test)]
        OWNER_STATE_READ.with(|hook| {
            let callback = hook.borrow_mut().take();
            if let Some(callback) = callback {
                callback();
            }
        });
        state.owned()
    }
}

impl ChildEntry {
    /// A boot reservation whose parent is still unknown: Legacy's, with its sends counted.
    fn unresolved_late(&self) -> Option<&Candidate> {
        let open = self.parent.is_none() && !self.held && !self.conflict;
        self.candidate
            .as_ref()
            .filter(|c| open && c.late_adopt_origin())
    }
}

/// A known child whose relationship is unresolved, conflicting or unreadable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildHeld;

impl ChildEntry {
    fn relation(&self) -> Relation {
        if self.held || self.conflict || self.lookup_failed {
            return Relation::Unresolved;
        }
        self.parent
            .map_or(Relation::NotChild, |parent| Relation::Child { parent })
    }

    /// `None` once the child resolved under a parent O does not select.
    fn read(&self) -> Option<Result<Child, ChildHeld>> {
        if self.unresolved_late().is_some() || (self.candidate.is_none() && !self.held) {
            return None;
        }
        let (Some(parent), false, false) = (self.parent, self.held, self.conflict) else {
            return Some(Err(ChildHeld));
        };
        let candidate = self.candidate.clone()?;
        // An adoption already bound under another parent never initializes under this one.
        if let Some(surface) = self.surface
            && (surface.parent() != parent || !candidate.bind_child(surface))
        {
            return Some(Err(ChildHeld));
        }
        Some(self.kind.map_or(Err(ChildHeld), |kind| {
            Ok(Child {
                parent,
                kind,
                candidate,
            })
        }))
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct ChildEntries {
    entries: Arc<Mutex<BTreeMap<u64, ChildEntry>>>,
    refresh: Arc<Mutex<()>>,
}

impl ChildEntries {
    fn record(
        &self,
        boot: &BootChannels,
        init: &Initialized,
        adoption: Adoption,
        stamp: Option<RecordStamp>,
    ) {
        let parent = init.policy_parent;
        let kind = parent.and_then(|parent| boot.kinds.get(&parent).copied());
        let held = parent.is_none_or(|parent| {
            parent == 0 || parent == init.channel || !boot.configured_binding(parent)
        }) || kind.is_none();
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        match entries.entry(init.channel) {
            std::collections::btree_map::Entry::Occupied(mut existing) => {
                let existing = existing.get_mut();
                // A conflict never replaces the candidate or opens a held entry.
                existing.conflict |= held || existing.parent != parent || existing.kind != kind;
                existing.held = existing.conflict;
                if existing.record_unreadable
                    && !existing.conflict
                    && let Some(candidate) = &existing.candidate
                {
                    *candidate.lock() = adoption;
                }
                existing.record_unreadable = false;
                existing.record_stamp = stamp;
                if existing.held
                    && let Some(candidate) = &existing.candidate
                {
                    *candidate.lock() = Adoption::Held;
                }
            }
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(ChildEntry {
                    parent,
                    kind,
                    candidate: Some(Candidate::new(if held { Adoption::Held } else { adoption })),
                    held,
                    conflict: held,
                    record_stamp: stamp,
                    boot_discovered: true,
                    ..ChildEntry::default()
                });
            }
        }
    }

    /// Applies one checked relationship, keeping any known adoption so the Legacy sends it counted
    /// still hold off the first init; returns whether O now hosts the child.
    fn resolve(
        &self,
        boot: &BootChannels,
        channel: u64,
        parent: u64,
        surface: Option<VerifiedSurface>,
        fresh: bool,
    ) -> bool {
        // A configured binding keeps its own member adoption; a second one would split its writer.
        let expected = (!boot.configured_binding(channel) && boot.configured_binding(parent))
            .then(|| boot.kinds.get(&parent).copied())
            .flatten();
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = entries.entry(channel).or_default();
        if entry.conflict {
            return false;
        }
        if entry.checked_non_thread
            || entry.parent.is_some_and(|known| known != parent)
            || surface.is_some_and(|surface| surface.relationship().0 != channel)
            || expected.is_some_and(|kind| {
                !surface.is_some_and(|surface| surface.matches(channel, parent, Some(kind)))
            })
        {
            entry.conflict = true;
            entry.held |= entry.candidate.is_some();
            return false;
        }
        entry.lookup_failed = false;
        if entry.parent.is_some() {
            return !entry.held && entry.candidate.is_some();
        }
        entry.parent = Some(parent);
        entry.kind = expected;
        entry.held = false;
        entry.surface = surface.filter(|_| expected.is_some());
        let late = entry.boot_discovered || !fresh;
        entry.candidate = expected.map(|_| {
            entry.candidate.take().unwrap_or_else(|| {
                if late {
                    Candidate::reserved_late()
                } else {
                    Candidate::new(Adoption::Pending)
                }
            })
        });
        entry.candidate.is_some()
    }

    /// A known thread left over from before boot: Legacy keeps its body, counted on its own late
    /// adoption, until a placement reads its parent.
    fn reserve(&self, channel: u64) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.entry(channel).or_insert_with(|| ChildEntry {
            candidate: Some(Candidate::reserved_late()),
            boot_discovered: true,
            ..ChildEntry::default()
        });
    }

    #[cfg(all(test, unix))]
    fn resolve_legacy(
        &self,
        boot: &BootChannels,
        mut checked: impl FnMut(u64) -> Result<VerifiedSurface, ()>,
    ) {
        let Ok(_refresh) = self.refresh.try_lock() else {
            return;
        };
        let unresolved = |entry: &ChildEntry| entry.parent.is_none() && !entry.conflict;
        // The checked read runs with no entry lock held, so the gate never waits on REST.
        let pending: Vec<(u64, bool)> = self
            .entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, entry)| unresolved(entry))
            .map(|(&channel, entry)| (channel, entry.boot_discovered))
            .collect();
        for (channel, boot_discovered) in pending {
            let Ok(surface) = checked(channel) else {
                continue;
            };
            // The entry may have been resolved or replaced while the read was in flight.
            let still = self
                .entries
                .lock()
                .unwrap()
                .get(&channel)
                .is_some_and(|entry| unresolved(entry) && entry.boot_discovered == boot_discovered);
            if still {
                self.resolve(
                    boot,
                    channel,
                    surface.parent(),
                    Some(surface),
                    !boot_discovered,
                );
            }
        }
    }

    fn refresh_records(&self, boot: &BootChannels, root: Option<&Path>) {
        let Ok(_refresh) = self.refresh.try_lock() else {
            return;
        };
        let channels: Vec<_> = self
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            // Only children boot read from the store; a checked one has no store record to lose yet.
            .filter(|(_, entry)| {
                entry.boot_discovered && entry.surface.is_none() && entry.parent.is_some()
            })
            .map(|(&id, _)| id)
            .collect();
        if channels.is_empty() {
            return;
        }
        let Some(store) = root.and_then(OStore::existing) else {
            return;
        };
        for channel in channels {
            let fingerprint = store.init_fingerprint(channel);
            if fingerprint.as_ref().is_some_and(|observed| {
                let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
                entries.get(&channel).is_some_and(|entry| {
                    !entry.held
                        && !entry.conflict
                        && entry.record_stamp.as_ref().is_some_and(|prior| {
                            prior.fingerprint == *observed
                                && prior.checked.elapsed() < RECORD_RECHECK
                        })
                })
            }) {
                continue;
            }
            match store.read_init(channel) {
                Ok(Some(init)) if init.policy_parent.is_some() => {
                    let stamp = fingerprint
                        .filter(|before| store.init_fingerprint(channel).as_ref() == Some(before))
                        .map(|fingerprint| RecordStamp {
                            fingerprint,
                            checked: Instant::now(),
                        });
                    self.record(boot, &init, Adoption::Committed, stamp);
                }
                _ => {
                    if let Some(entry) = self
                        .entries
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get_mut(&channel)
                    {
                        entry.held = true;
                        entry.record_unreadable = true;
                        entry.record_stamp = None;
                        if let Some(candidate) = &entry.candidate {
                            *candidate.lock() = Adoption::Held;
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn seeded_from_store(
    boot: BootChannels,
    config: &crate::config::Config,
    root: Option<&Path>,
) -> anyhow::Result<BootChannels> {
    let mut foreign = Vec::new();
    let states = |channels: &std::collections::BTreeSet<u64>, committed: bool| {
        if !committed {
            return Ok(super::adoption::stored(root, channels));
        }
        let mut states = super::adoption::stored_with_committed(root, channels)?;
        if let Some(store) = root.and_then(OStore::existing) {
            let mut children = Vec::new();
            for (&channel, &state) in &states {
                if boot.configured_binding(channel) {
                    continue;
                }
                if let Ok(Some(init)) = store.read_init(channel)
                    && let Some(parent) = init.policy_parent
                {
                    if boot.site(parent) != &Site::Home {
                        foreign.push((channel, Arc::new(Once::new())));
                    }
                    boot.children.record(&boot, &init, state, None);
                    boot.children.rehydrate(channel, &store);
                    children.push(channel);
                }
            }
            for channel in children {
                states.remove(&channel);
            }
        }
        Ok(states)
    };
    let mut seeded = boot.clone().seeded(config, states)?;
    seeded.store_root = root.map(Path::to_path_buf);
    seeded.foreign_stores.extend(foreign);
    if let Some(root) = root {
        seeded.report_agy_conflicts(root);
    }
    Ok(seeded)
}

impl BootChannels {
    pub(super) fn foreign_output_settled(&self, channel: u64) -> Option<bool> {
        let provider = self.kind(channel).and_then(|kind| match kind {
            RuntimeHandoffKind::ClaudeTui => Some(ShadowProvider::Claude),
            RuntimeHandoffKind::CodexTui => Some(ShadowProvider::Codex),
            _ => None,
        });
        OStore::foreign_output_settled(self.store_root.as_deref()?, channel, provider)
    }

    pub(in crate::services::tui_o) fn with_child_alarm<R>(
        &self,
        channel: u64,
        update: impl FnOnce(&mut Option<(tokio::time::Instant, bool)>) -> R,
    ) -> Option<R> {
        let mut entries = self
            .children
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Some(update(&mut entries.get_mut(&channel)?.policy_alarm))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn init_scope_view_for_test(
        &self,
    ) -> Arc<crate::services::session_host::surface_policy::InitScope> {
        self.init_scope_view()
    }

    pub(crate) fn init_scope_view(
        &self,
    ) -> Arc<crate::services::session_host::surface_policy::InitScope> {
        self.init_scope
            .get_or_init(|| {
                Arc::new(
                    crate::services::session_host::surface_policy::InitScope::from_boot(
                        &self.bindings,
                        &self.kinds,
                    ),
                )
            })
            .clone()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn record_child_fixture(&self, init: &Initialized) {
        self.children.record(self, init, Adoption::Committed, None);
    }

    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn child_fixture_held(&self, channel: u64) -> Option<bool> {
        self.children
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&channel)
            .and_then(|entry| entry.candidate.as_ref())
            .map(|candidate| candidate.peek() == Adoption::Held)
    }

    /// Called once per shared view before provider dispatch; recorded relationships need no REST.
    pub fn refresh_child_records(&self) {
        if self
            .children
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
        {
            return;
        }
        self.children
            .refresh_records(self, crate::config::runtime_root().as_deref());
    }

    pub fn configured_binding(&self, channel: u64) -> bool {
        self.bindings.contains(&channel)
    }

    /// What the shared view holds for `channel`: `None` leaves it to boot membership.
    pub fn child(&self, channel: u64) -> Option<Result<Child, ChildHeld>> {
        self.execution_child(channel).map(|child| {
            let child = child?;
            if self.site(child.parent) == &Site::Home
                || self
                    .execution(channel)
                    .is_some_and(|view| view.permit.is_ok())
            {
                Ok(child)
            } else {
                Err(ChildHeld)
            }
        })
    }

    pub(super) fn execution_child(&self, channel: u64) -> Option<Result<Child, ChildHeld>> {
        let entries = self
            .children
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        entries.get(&channel)?.read()
    }

    /// A boot reservation whose parent no placement has read yet; Legacy's, its sends counted.
    pub(crate) fn unresolved_child(&self, channel: u64) -> Option<Candidate> {
        let entries = self
            .children
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        entries.get(&channel)?.unresolved_late().cloned()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn resolve_child_for_test(
        &self,
        channel: u64,
        surface: VerifiedSurface,
        fresh: bool,
    ) -> bool {
        self.resolve_child(channel, surface.parent(), Some(surface), fresh)
    }

    /// Records a relationship Discord itself returned; `fresh` when no Legacy turn ever ran there.
    pub(crate) fn resolve_child(
        &self,
        channel: u64,
        parent: u64,
        surface: Option<VerifiedSurface>,
        fresh: bool,
    ) -> bool {
        self.children.resolve(self, channel, parent, surface, fresh)
    }

    pub fn adopt_external_thread(
        &self,
        record: &HostedExecution,
        kind: RuntimeHandoffKind,
    ) -> bool {
        VerifiedSurface::from_adoption(record, kind).is_some_and(|surface| {
            let (thread, parent, _) = surface.relationship();
            self.resolve_child(thread, parent, Some(surface), true)
        })
    }

    /// Reserves each unconfigured thread a boot read left open whose hinted parent O selects. The
    /// hint only picks the reservation; the parent is bound by a later checked read.
    pub fn reserve_boot_children(&self, threads: &[(u64, u64)]) {
        for &(channel, hinted) in threads {
            if !self.configured_binding(channel) && self.channels.contains(&hinted) {
                self.children.reserve(channel);
            }
        }
    }

    /// A checked non-thread clears an unresolved reservation and conflicts with a known parent.
    pub(crate) fn record_non_thread(&self, channel: u64) {
        let mut entries = self
            .children
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = entries.entry(channel).or_default();
        if entry.parent.is_some() {
            entry.conflict = true;
        } else if !entry.conflict {
            *entry = ChildEntry {
                checked_non_thread: true,
                ..ChildEntry::default()
            };
        }
    }

    pub(crate) fn record_thread_lookup_failure(&self, channel: u64) {
        if self.configured_binding(channel) {
            return;
        }
        let mut entries = self
            .children
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = entries.entry(channel).or_default();
        if entry.parent.is_none() && !entry.checked_non_thread {
            entry.lookup_failed = true;
        }
    }

    pub(crate) fn relation(&self, channel: u64) -> Relation {
        self.children
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&channel)
            .map_or(Relation::NotChild, ChildEntry::relation)
    }

    /// Boot membership plus every known child, held ones included so no reader drops them.
    pub fn output_channels(&self) -> std::collections::BTreeSet<u64> {
        let entries = self
            .children
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let children = entries
            .iter()
            .filter(|(_, entry)| entry.read().is_some())
            .map(|(&channel, _)| channel);
        self.channels.iter().copied().chain(children).collect()
    }

    /// Whether O may host `channel` here: a boot TUI member or a resolved child of one.
    pub(crate) fn hosts_output(&self, channel: u64) -> bool {
        super::owns_output(&self.channels, channel, self.kinds.get(&channel).copied())
            || matches!(self.child(channel), Some(Ok(_)))
    }

    /// The channel whose boot policy governs `channel`: a child's parent, or the channel itself.
    pub fn writer_policy_channel(&self, channel: u64) -> u64 {
        match self.execution_child(channel) {
            Some(Ok(child)) => child.parent,
            _ => channel,
        }
    }

    /// Whether `channel`'s writer reads dormant: a thread child reads as its parent does.
    pub(crate) fn dormant(&self, channel: u64) -> bool {
        self.dormant_channels()
            .contains(&self.writer_policy_channel(channel))
    }
}

#[cfg(all(test, unix))]
mod tests;

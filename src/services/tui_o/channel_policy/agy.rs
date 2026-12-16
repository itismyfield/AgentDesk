//! Record-only selection never enters the pane writer's adoption or body gate.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use poise::serenity_prelude::GuildChannel;

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::session_host::surface_policy::VerifiedSurface;
use crate::services::tui_o::alarm::AlarmRouter;
use crate::services::tui_o::store::agy_spool::replay::AgyTarget;

use super::{Adoption, BootChannels, Site};

#[derive(Clone, Debug, Default)]
pub(super) struct AgySelection {
    pub(super) selected: BTreeSet<u64>,
    channels: BTreeSet<u64>,
    children: Arc<Mutex<BTreeMap<u64, Option<u64>>>>,
}

impl AgySelection {
    pub(super) fn project(kinds: &mut BTreeMap<u64, RuntimeHandoffKind>) -> Self {
        let mut selection = Self::default();
        kinds.retain(|id, kind| {
            if *kind == RuntimeHandoffKind::ProcessBackend {
                selection.selected.insert(*id);
                false
            } else {
                true
            }
        });
        selection.channels.clone_from(&selection.selected);
        selection
    }

    pub(super) fn isolate_pane_stores(&mut self, pane_states: &mut BTreeMap<u64, Adoption>) {
        // Remove conflicts from both the shadow selection and the retained pane candidates.
        self.channels
            .retain(|channel| pane_states.remove(channel).is_none());
    }
}

impl BootChannels {
    /// Whether this boot found preserved pane state for a configured AGY channel.
    pub fn provider_conflict(&self, channel: u64) -> bool {
        self.agy.selected.contains(&channel) && !self.agy_selected(channel)
    }

    pub(super) fn report_agy_conflicts(&self, runtime_root: &Path) {
        let alarms = AlarmRouter::for_process(None, None);
        for &channel in self.agy.selected.difference(&self.agy.channels) {
            alarms.provider_conflict(channel, runtime_root);
        }
    }

    pub fn agy_home(&self) -> bool {
        self.fallback_site == Site::Home && !self.agy.channels.is_empty()
    }

    pub fn agy_channels(&self) -> &BTreeSet<u64> {
        &self.agy.channels
    }

    pub(crate) fn agy_selected(&self, channel: u64) -> bool {
        self.agy.channels.contains(&channel)
    }

    pub fn agy_target(&self, destination: u64) -> Option<AgyTarget> {
        if !self.agy_home() || self.provider_conflict(destination) {
            return None;
        }
        let logical_channel = if self.agy_selected(destination) {
            destination
        } else {
            self.agy
                .children
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&destination)
                .copied()
                .flatten()
                .filter(|parent| self.agy_selected(*parent))?
        };
        Some(AgyTarget {
            destination,
            logical_channel,
        })
    }

    /// Only a checked Discord thread can inherit selection. A conflicting read closes the child.
    pub fn record_agy_thread(&self, channel: &GuildChannel) -> bool {
        let destination = channel.id.get();
        if self.configured_binding(destination) || self.child(destination).is_some() {
            return false;
        }
        let parent =
            VerifiedSurface::checked_parent(channel).filter(|parent| self.agy_selected(*parent));
        self.record_agy_parent(destination, parent)
    }

    pub fn record_agy_dm(&self, destination: u64, parent: u64) -> bool {
        if self.configured_binding(destination)
            || self.child(destination).is_some()
            || destination == 0
            || destination == parent
        {
            return false;
        }
        self.record_agy_parent(destination, self.agy_selected(parent).then_some(parent))
    }

    fn record_agy_parent(&self, destination: u64, parent: Option<u64>) -> bool {
        if !self.agy_home() {
            return false;
        }
        let mut children = self
            .agy
            .children
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = children.get_mut(&destination) {
            if *existing != parent {
                *existing = None;
            }
            existing.is_some()
        } else if parent.is_some() {
            children.insert(destination, parent);
            true
        } else {
            false
        }
    }
}

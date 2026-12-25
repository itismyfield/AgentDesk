//! Record-only selection never enters the pane writer's adoption or body gate.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use poise::serenity_prelude::{ChannelId, GuildChannel, Timestamp};

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::session_host::surface_policy::{VerifiedSurface, remember_thread_parent};
use crate::services::tui_o::alarm::AlarmRouter;
use crate::services::tui_o::store::agy_spool::AgyTarget;

use super::{Adoption, BootChannels, SelectedChannelKind, Site};

#[derive(Clone, Debug, Default)]
pub(super) struct AgySelection {
    pub(super) selected: BTreeSet<u64>,
    channels: BTreeSet<u64>,
    children: Arc<Mutex<BTreeMap<u64, Option<AgyThread>>>>,
}

#[derive(Clone, Copy, Debug)]
struct AgyThread {
    parent: u64,
    created: Option<Timestamp>,
}

impl AgySelection {
    pub(super) fn project(
        kinds: BTreeMap<u64, SelectedChannelKind>,
    ) -> (Self, BTreeMap<u64, RuntimeHandoffKind>) {
        let mut selection = Self::default();
        let mut tui = BTreeMap::new();
        for (id, kind) in kinds {
            match kind {
                SelectedChannelKind::Tui(kind) => {
                    tui.insert(id, kind);
                }
                SelectedChannelKind::Agy => {
                    selection.selected.insert(id);
                }
            }
        }
        selection.channels.clone_from(&selection.selected);
        (selection, tui)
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

    pub fn agy_acp_enabled(&self) -> bool {
        !self.agy.channels.is_empty()
            && crate::services::agy_acp::ENABLED.load(std::sync::atomic::Ordering::Relaxed)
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
            self.agy_thread(destination)?.parent
        };
        Some(AgyTarget {
            destination,
            logical_channel,
        })
    }

    fn agy_thread(&self, destination: u64) -> Option<AgyThread> {
        self.agy
            .children
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&destination)
            .copied()
            .flatten()
            .filter(|thread| self.agy_selected(thread.parent))
    }

    pub fn agy_thread_created_at(&self, destination: u64) -> Option<Timestamp> {
        self.agy_thread(destination)?.created
    }

    /// Only a checked Discord thread can inherit selection. A conflicting read closes the child.
    pub fn record_agy_thread(&self, channel: &GuildChannel) -> bool {
        let destination = channel.id.get();
        if !self.agy_home()
            || self.configured_binding(destination)
            || self.child(destination).is_some()
        {
            return false;
        }
        let parent =
            VerifiedSurface::checked_parent(channel).filter(|parent| self.agy_selected(*parent));
        if let Some(parent) = parent {
            remember_thread_parent(channel.id, ChannelId::new(parent));
        }
        let created = channel
            .thread_metadata
            .as_ref()
            .and_then(|meta| meta.create_timestamp);
        let mut children = self
            .agy
            .children
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = children.get_mut(&destination) {
            if existing.map(|thread| thread.parent) != parent {
                *existing = None;
            } else if let Some(thread) = existing {
                thread.created = created.or(thread.created);
            }
            existing.is_some()
        } else if let Some(parent) = parent {
            children.insert(destination, Some(AgyThread { parent, created }));
            true
        } else {
            false
        }
    }
}

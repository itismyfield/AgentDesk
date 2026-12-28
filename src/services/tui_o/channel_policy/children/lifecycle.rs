use super::super::BootChannels;
use super::{ChildEntries, ChildEntry};
use crate::services::tui_o::store::OStore;
use crate::services::tui_o::store::thread_children::ChildLifecycle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Active,
    Moving,
    Retired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Lifecycle {
    phase: Phase,
    generation: u64,
    epoch: u64,
}

impl Default for Lifecycle {
    fn default() -> Self {
        Self {
            phase: Phase::Active,
            generation: 1,
            epoch: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RetirementTicket {
    channel: u64,
    generation: u64,
    epoch: u64,
}

impl RetirementTicket {
    pub(crate) fn channel(&self) -> u64 {
        self.channel
    }
}

impl ChildEntries {
    pub(super) fn rehydrate(&self, channel: u64, store: &OStore) {
        let life = match store.read_child_lifecycle(channel) {
            Ok(None) => Lifecycle::default(),
            Ok(Some(mark)) => Lifecycle {
                phase: if mark.retired {
                    Phase::Retired
                } else {
                    Phase::Active
                },
                generation: mark.generation,
                epoch: 0,
            },
            Err(error) => {
                tracing::warn!(
                    channel,
                    ?error,
                    "[tui_o] thread child lifecycle mark unreadable; the child stays active"
                );
                Lifecycle::default()
            }
        };
        let mut entries = self.lock();
        if let Some(entry) = entries.get_mut(&channel) {
            entry.awaiting_first_wake = life.phase == Phase::Retired;
            entry.life = life;
        }
    }
}

impl ChildEntry {
    fn retirement_ticket(&self, channel: u64) -> Option<RetirementTicket> {
        let life = self.life;
        (life.phase == Phase::Active && matches!(self.read(), Some(Ok(_)))).then_some(
            RetirementTicket {
                channel,
                generation: life.generation,
                epoch: life.epoch,
            },
        )
    }
}

impl BootChannels {
    fn with_life<R>(&self, channel: u64, change: impl FnOnce(&mut Lifecycle) -> R) -> Option<R> {
        self.with_entry(channel, |entry| change(&mut entry.life))
    }

    pub(crate) fn take_first_wake(&self, channel: u64) -> bool {
        self.with_entry(channel, |entry| {
            entry.life.phase == Phase::Active && std::mem::take(&mut entry.awaiting_first_wake)
        })
        .unwrap_or(false)
    }

    pub(crate) fn child_dormant(&self, channel: u64) -> bool {
        self.with_life(channel, |life| life.phase != Phase::Active)
            .unwrap_or(false)
    }

    pub fn child_retired(&self, channel: u64) -> bool {
        self.with_life(channel, |life| life.phase == Phase::Retired)
            .unwrap_or(false)
    }

    pub fn retire_released(&self, channel: u64) {
        self.with_life(channel, |life| life.phase = Phase::Retired);
    }

    pub fn proactive_channels(&self) -> std::collections::BTreeSet<u64> {
        let mut channels = self.output_channels();
        channels.retain(|channel| !self.child_dormant(*channel));
        channels
    }

    pub(crate) fn child_retirement_ticket(&self, channel: u64) -> Option<RetirementTicket> {
        self.with_entry(channel, |entry| entry.retirement_ticket(channel))?
    }

    pub fn pending_child_end(&self, channel: u64) -> Option<impl FnOnce() + use<>> {
        let ticket = self.child_retirement_ticket(channel)?;
        let children = self.children.clone();
        Some(move || {
            if let Some(entry) = children.lock().get_mut(&channel)
                && entry.retirement_ticket(channel) == Some(ticket)
            {
                entry.ended = Some(ticket);
            }
        })
    }

    pub(crate) fn unused_child_tickets(&self) -> Vec<RetirementTicket> {
        self.children
            .lock()
            .iter()
            .filter_map(|(&channel, entry)| {
                let ticket = entry.retirement_ticket(channel)?;
                (ticket.epoch == 0 || entry.ended == Some(ticket)).then_some(ticket)
            })
            .collect()
    }

    pub(crate) fn begin_child_retirement(&self, ticket: &RetirementTicket) -> bool {
        self.with_entry(ticket.channel, |entry| {
            let exact = entry.retirement_ticket(ticket.channel).as_ref() == Some(ticket);
            if exact {
                entry.life.phase = Phase::Moving;
            }
            exact
        })
        .unwrap_or(false)
    }

    pub(crate) fn abort_child_retirement(&self, ticket: &RetirementTicket) {
        self.with_life(ticket.channel, |life| {
            if life.phase == Phase::Moving && life.generation == ticket.generation {
                life.phase = Phase::Active;
            }
        });
    }

    pub(crate) fn commit_child_retirement(
        &self,
        ticket: &RetirementTicket,
    ) -> Result<bool, String> {
        let unchanged = self.with_life(ticket.channel, |life| {
            let held = life.phase == Phase::Moving && life.generation == ticket.generation;
            if held && life.epoch != ticket.epoch {
                life.phase = Phase::Active;
            }
            held && life.epoch == ticket.epoch
        });
        if unchanged != Some(true) {
            return Ok(false);
        }
        if let Err(error) = self.publish_child_mark(ticket.channel, ticket.generation, true) {
            self.abort_child_retirement(ticket);
            return Err(error);
        }
        let retired = self.with_life(ticket.channel, |life| {
            life.phase = Phase::Retired;
            life.epoch == ticket.epoch
        });
        if retired == Some(true) {
            return Ok(true);
        }
        self.supersede_child_retirement(ticket.channel)
            .map(|()| false)
    }

    fn supersede_child_retirement(&self, channel: u64) -> Result<(), String> {
        let retired = self.with_life(channel, |life| {
            (life.phase == Phase::Retired).then(|| {
                life.phase = Phase::Moving;
                life.generation
            })
        });
        let Some(Some(generation)) = retired else {
            return Ok(());
        };
        let published = self.publish_child_mark(channel, generation + 1, false);
        self.with_life(channel, |life| match &published {
            Ok(()) => {
                life.phase = Phase::Active;
                life.generation = generation + 1;
            }
            Err(_) => life.phase = Phase::Retired,
        });
        published
    }

    pub(crate) fn child_input_arrived(&self, channel: u64) -> Result<(), String> {
        let phase = self.with_life(channel, |life| {
            life.epoch += 1;
            life.phase
        });
        match phase {
            None | Some(Phase::Active) => Ok(()),
            Some(Phase::Moving) => Err(format!(
                "O thread {channel} is in a store lifecycle transition"
            )),
            Some(Phase::Retired) => self.supersede_child_retirement(channel),
        }
    }

    fn publish_child_mark(
        &self,
        channel: u64,
        generation: u64,
        retired: bool,
    ) -> Result<(), String> {
        let store = crate::config::runtime_root()
            .as_deref()
            .and_then(OStore::existing)
            .ok_or("O store unavailable for a child lifecycle mark")?;
        store
            .publish_child_lifecycle(channel, ChildLifecycle::new(generation, retired))
            .map_err(|error| format!("child lifecycle mark: {error:?}"))
    }
}

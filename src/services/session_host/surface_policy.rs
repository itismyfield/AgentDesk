use crate::config::session_hosts::boot::has_core_assignment;
use crate::domain::ids::ChannelId;

use super::terminal_choice::{Mode, choices, saved_mode, switch_mode};
use crate::domain::provider::ProviderKind;
use crate::services::agent_protocol::RuntimeHandoffKind;

pub fn mode(provider: &ProviderKind, channel: u64) -> Result<Mode, String> {
    let relation = relation(channel);
    let unset = |parent| match provider {
        ProviderKind::Antigravity => Mode::Stream,
        _ if cfg!(windows) && !has_core_assignment(channel, parent) => Mode::Stream,
        _ => Mode::default(),
    };
    use super::thread_host::{PolicyHost, configured_policy, selected_home};
    let direct = match relation {
        Relation::Child { parent } => {
            selected_home(parent).is_some_and(|node| match configured_policy(parent) {
                PolicyHost::Hosted { endpoint, .. } => endpoint.on_node(&node).is_none(),
                PolicyHost::Unconfigured => true,
                PolicyHost::Unknown(_) => false,
            })
        }
        _ => false,
    };
    let choices = choices();
    if let Some(error) = &choices.unread {
        return Err(error.clone());
    }
    let saved = |channel| choices.modes.get(&channel).cloned().unwrap_or(Ok(None));
    let moving = |channel| choices.switching.get(&channel)?.mode;
    let own = saved(channel)?.filter(|mode| *mode != Mode::Tui || !direct);
    let live = choices.live.get(&channel).map(|(_, mode)| *mode);
    match (moving(channel).or(live).or(own), relation) {
        (Some(mode), _) => Ok(mode),
        (None, Relation::NotChild) => Ok(unset(None)),
        (None, Relation::Child { parent }) => match (moving(parent), saved(parent)?) {
            (Some(mode), _) | (None, Some(mode)) => Ok(mode),
            (None, None) => Ok(unset(Some(parent))),
        },
        (None, Relation::Unresolved) => Err("thread parent unresolved".into()),
    }
}

pub fn current_mode(
    provider: &ProviderKind,
    channel: u64,
    keeps_old: bool,
) -> Result<Mode, String> {
    let now = mode(provider, channel)?;
    let own = switch_mode(channel).or_else(|| saved_mode(channel));
    let stays = keeps_old && own != Some(Mode::Tui);
    Ok(if stays { Mode::Stream } else { now })
}

pub fn relayed(channel: u64) -> bool {
    mode(&ProviderKind::Claude, channel) == Ok(Mode::Stream)
}

pub fn uses_relay(provider: &ProviderKind, channel: u64) -> bool {
    match provider {
        ProviderKind::Antigravity => true,
        ProviderKind::Claude | ProviderKind::Codex => relayed(channel),
        _ => false,
    }
}

pub(crate) fn policy_channel(channel: u64) -> u64 {
    match relation(channel) {
        Relation::Child { parent } => parent,
        Relation::NotChild | Relation::Unresolved => channel,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    NotChild,
    Child { parent: u64 },
    Unresolved,
}

static THREAD_PARENTS: std::sync::LazyLock<dashmap::DashMap<u64, u64>> =
    std::sync::LazyLock::new(Default::default);

pub fn remember_thread_parent(thread: ChannelId, parent: ChannelId) {
    THREAD_PARENTS.insert(thread.get(), parent.get());
}

pub fn known_thread_parent(thread: ChannelId) -> Option<u64> {
    THREAD_PARENTS.get(&thread.get()).map(|parent| *parent)
}

static RELATION: std::sync::OnceLock<fn(u64) -> Relation> = std::sync::OnceLock::new();

pub(crate) fn install_relation(read: fn(u64) -> Relation) {
    let _ = RELATION.set(read);
}

pub fn relation(channel: u64) -> Relation {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(forced) = FORCED_RELATIONS.with(|forced| forced.borrow().get(&channel).copied()) {
        return forced;
    }
    RELATION
        .get()
        .map_or(Relation::NotChild, |read| read(channel))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FORCED_RELATIONS: std::cell::RefCell<std::collections::BTreeMap<u64, Relation>> =
        const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

#[cfg(any(test, feature = "test-support"))]
pub struct ForcedRelation(u64);

#[cfg(any(test, feature = "test-support"))]
pub fn force_relation_for_test(channel: u64, relation: Relation) -> ForcedRelation {
    FORCED_RELATIONS.with(|forced| forced.borrow_mut().insert(channel, relation));
    ForcedRelation(channel)
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for ForcedRelation {
    fn drop(&mut self) {
        FORCED_RELATIONS.with(|forced| forced.borrow_mut().remove(&self.0));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedSurface {
    destination: u64,
    parent: u64,
    kind: RuntimeHandoffKind,
}

impl VerifiedSurface {
    pub(crate) fn matches(
        &self,
        destination: u64,
        parent: u64,
        kind: Option<RuntimeHandoffKind>,
    ) -> bool {
        self.destination == destination && self.parent == parent && kind == Some(self.kind)
    }

    pub(crate) fn parent(&self) -> u64 {
        self.parent
    }

    pub(crate) fn relationship(&self) -> (u64, u64, RuntimeHandoffKind) {
        (self.destination, self.parent, self.kind)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn from_discord_for_test(
        channel: &crate::domain::channel::ChannelInfo,
        kind: RuntimeHandoffKind,
    ) -> Option<Self> {
        Self::from_discord(channel, kind)
    }

    pub(crate) fn from_discord(
        channel: &crate::domain::channel::ChannelInfo,
        kind: RuntimeHandoffKind,
    ) -> Option<Self> {
        Self::checked_parent(channel).map(|parent| Self {
            destination: channel.id.get(),
            parent,
            kind,
        })
    }

    pub fn checked_parent(channel: &crate::domain::channel::ChannelInfo) -> Option<u64> {
        if channel.kind != crate::domain::channel::ChannelKind::Thread {
            return None;
        }
        let (destination, parent) = (channel.id.get(), channel.parent_id?.get());
        (destination != 0 && parent != 0 && destination != parent).then_some(parent)
    }
}

#[derive(Clone, Debug)]
pub struct InitScope {
    bindings: std::collections::BTreeSet<u64>,
    kinds: std::collections::BTreeMap<u64, RuntimeHandoffKind>,
}

impl InitScope {
    pub(crate) fn from_boot(
        bindings: &std::collections::BTreeSet<u64>,
        kinds: &std::collections::BTreeMap<u64, RuntimeHandoffKind>,
    ) -> Self {
        Self {
            bindings: bindings.clone(),
            kinds: kinds.clone(),
        }
    }

    pub(crate) fn configured(&self, channel: u64) -> bool {
        self.bindings.contains(&channel)
    }

    pub(crate) fn kind(&self, channel: u64) -> Option<RuntimeHandoffKind> {
        self.kinds.get(&channel).copied()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn fixture(channels: &[u64]) -> Self {
        Self {
            bindings: channels.iter().copied().collect(),
            kinds: Default::default(),
        }
    }
}

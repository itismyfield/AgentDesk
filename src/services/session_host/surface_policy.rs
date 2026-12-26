//! Verified destination/parent evidence; raw request metadata cannot construct it.

use poise::serenity_prelude::ChannelId;

use crate::db::dispatched_sessions::hosted_execution::record::{HostedExecution, HostedState};
use crate::services::agent_protocol::RuntimeHandoffKind;

pub(crate) fn policy_channel(channel: u64) -> u64 {
    match relation(channel) {
        Relation::Child { parent } => parent,
        Relation::NotChild | Relation::Unresolved => channel,
    }
}

/// What the boot view holds for a thread: its checked parent, or a child it could not resolve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    NotChild,
    Child {
        parent: u64,
    },
    /// A held or conflicting child: its parent is not known, so it reads as neither host.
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

type ExecutionNode = fn(u64) -> Option<Result<String, &'static str>>;
type PolicyReads = (fn(u64) -> Relation, ExecutionNode);
static RELATION: std::sync::OnceLock<PolicyReads> = std::sync::OnceLock::new();

pub(crate) fn install_relation(read: fn(u64) -> Relation, node: ExecutionNode) {
    let _ = RELATION.set((read, node));
}

pub(super) fn execution_node(channel: u64) -> Option<Result<String, &'static str>> {
    RELATION.get().and_then(|(_, node)| node(channel))
}

pub fn relation(channel: u64) -> Relation {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(forced) = FORCED_RELATIONS.with(|forced| forced.borrow().get(&channel).copied()) {
        return forced;
    }
    RELATION
        .get()
        .map_or(Relation::NotChild, |(read, _)| read(channel))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FORCED_RELATIONS: std::cell::RefCell<std::collections::BTreeMap<u64, Relation>> =
        const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

/// This thread's relation of `channel` until dropped, for a judgement no boot view is built for.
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

    /// The parent channel whose policy the destination thread follows.
    pub(crate) fn parent(&self) -> u64 {
        self.parent
    }

    pub(crate) fn relationship(&self) -> (u64, u64, RuntimeHandoffKind) {
        (self.destination, self.parent, self.kind)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn from_discord_for_test(
        channel: &poise::serenity_prelude::GuildChannel,
        kind: RuntimeHandoffKind,
    ) -> Option<Self> {
        Self::from_discord(channel, kind)
    }

    /// Only a channel Discord itself returned, of an actual thread kind, under a nonzero parent.
    pub(crate) fn from_discord(
        channel: &poise::serenity_prelude::GuildChannel,
        kind: RuntimeHandoffKind,
    ) -> Option<Self> {
        Self::checked_parent(channel).map(|parent| Self {
            destination: channel.id.get(),
            parent,
            kind,
        })
    }

    pub(crate) fn from_adoption(
        record: &HostedExecution,
        kind: RuntimeHandoffKind,
    ) -> Option<Self> {
        let adoption = record
            .external()
            .filter(|_| record.state == HostedState::Bound)?;
        Some(Self {
            destination: record.owner.channel_id.parse().ok()?,
            parent: adoption.parent_channel_id.parse().ok()?,
            kind,
        })
    }

    pub fn checked_parent(channel: &poise::serenity_prelude::GuildChannel) -> Option<u64> {
        use poise::serenity_prelude::ChannelType;
        if !matches!(
            channel.kind,
            ChannelType::PublicThread | ChannelType::PrivateThread | ChannelType::NewsThread
        ) {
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

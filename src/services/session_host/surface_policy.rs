use poise::serenity_prelude::ChannelId;

use super::terminal_choice::{Mode, choices};
use crate::domain::provider::ProviderKind;
use crate::services::agent_protocol::RuntimeHandoffKind;

pub fn mode(channel: u64) -> Result<Mode, String> {
    let relation = relation(channel);
    let choices = choices();
    if let Some(error) = &choices.unread {
        return Err(error.clone());
    }
    let saved = |channel| choices.modes.get(&channel).cloned().unwrap_or(Ok(None));
    let moving = |channel| choices.switching.get(&channel)?.mode;
    let own = saved(channel)?;
    let live = choices.live.get(&channel).map(|(_, mode)| *mode);
    match (moving(channel).or(live).or(own), relation) {
        (Some(mode), _) => Ok(mode),
        (None, Relation::NotChild) => Ok(Mode::default()),
        (None, Relation::Child { parent }) => match (moving(parent), saved(parent)?) {
            (Some(mode), _) | (None, Some(mode)) => Ok(mode),
            (None, None) => Ok(Mode::default()),
        },
        (None, Relation::Unresolved) => Err("thread parent unresolved".into()),
    }
}

pub(super) async fn saved_surfaces(
    pool: &sqlx::PgPool,
) -> Result<super::terminal_choice::Restored, String> {
    use super::terminal_choice::Restored;
    use crate::services::discord::runtime_store::channel_prefs::surfaces;
    let mut saved = Restored::default();
    for (channel, read) in surfaces(pool).await? {
        let mode = read.map(|surface| {
            saved.ranges.insert(channel, surface.ranges);
            surface.mode
        });
        saved.modes.insert(channel, mode);
    }
    Ok(saved)
}

#[cfg(windows)]
pub async fn restore_mode(pool: &sqlx::PgPool, channel: u64) -> Result<(), String> {
    use crate::services::discord::runtime_store::channel_prefs::terminal_moves;
    let seen = super::terminal_choice::changes();
    let mut saved = saved_surfaces(pool).await?;
    for (id, _) in terminal_moves(pool).await? {
        saved
            .modes
            .insert(id, Err("channel mode change pending".into()));
    }
    if !saved.install(seen) || !relayed(channel) {
        return Err("Windows requires a saved stream mode".into());
    }
    Ok(())
}

pub fn relayed(channel: u64) -> bool {
    mode(channel) == Ok(Mode::Stream)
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
        channel: &poise::serenity_prelude::GuildChannel,
        kind: RuntimeHandoffKind,
    ) -> Option<Self> {
        Self::from_discord(channel, kind)
    }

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

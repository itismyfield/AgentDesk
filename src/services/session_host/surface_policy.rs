use crate::config::session_hosts::boot::{core_on, has_core_assignment, hosting_request};
use crate::domain::{ids::ChannelId, provider::ProviderKind};
use std::sync::OnceLock;

use super::terminal_choice::{Mode, choices, saved_mode, switch_mode};
use crate::services::agent_protocol::RuntimeHandoffKind;

pub use super::terminal_choice::note_provider_live;

pub fn provider_kind(provider: &str) -> Option<RuntimeHandoffKind> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "claude" => Some(RuntimeHandoffKind::ClaudeTui),
        "codex" => Some(RuntimeHandoffKind::CodexTui),
        _ => None,
    }
}

pub(crate) fn writer_kind(channel: u64) -> Option<RuntimeHandoffKind> {
    let c = choices();
    for ((id, p), (_, mode)) in &c.live {
        if *id == channel && *mode == Mode::Tui {
            return provider_kind(p);
        }
    }
    let moving = c.switching.get(&channel).map(|m| &m.provider);
    provider_kind(moving.or_else(|| c.selected.get(&channel))?)
}

pub fn mode(provider: &ProviderKind, channel: u64) -> Result<Mode, String> {
    resolve_mode(channel, Some(provider))
}

pub(super) fn project_execution(channel: u64) -> bool {
    project_status(channel) == Some(true)
}

pub(crate) fn project_status(channel: u64) -> Option<bool> {
    PROJECT.get().map_or(Some(false), |status| status(channel))
}

fn resolve_mode(channel: u64, provider: Option<&ProviderKind>) -> Result<Mode, String> {
    let relation = relation(channel);
    let policy = match relation {
        Relation::Child { parent } if !has_core_assignment(channel, None) => parent,
        _ => channel,
    };
    let (home, explicit) = terminal_home(policy, provider.map_or("", ProviderKind::as_str));
    let direct = match home.as_ref() {
        Some(home) => core_on(policy, home).is_none(),
        None => !has_core_assignment(policy, None),
    };
    let automatic = direct && (cfg!(windows) || !explicit && home.is_some());
    let local = match provider {
        Some(ProviderKind::Antigravity) => false,
        Some(ProviderKind::Unsupported(_)) => true,
        _ => hosting_request(provider.map(ProviderKind::as_str), Some(policy))
            .is_some_and(|r| r.screen || !r.enabled),
    };
    let provider = provider.map_or("", ProviderKind::as_str);
    let project = project_execution(channel);
    let choices = choices();
    if let Some(error) = &choices.unread {
        return Err(error.clone());
    }
    let saved = |id| choices.modes.get(&id).cloned().unwrap_or(Ok(None));
    let moving = |id| choices.moving_for(id, provider)?.mode;
    let own = saved(channel)?.filter(|mode| !direct || *mode == Mode::Stream);
    let pending = choices.moving_for(channel, provider);
    let original = pending
        .and_then(|m| m.resume.as_ref())
        .and_then(|r| r.original.as_ref());
    let bound = provider != "antigravity" && original.is_some();
    let live = choices
        .live_for(channel, provider)
        .or_else(|| choices.live.get(&(channel, String::new())))
        .map(|(_, mode)| *mode)
        .or(bound.then_some(Mode::Tui));
    if let Some(mode) = moving(channel).or(live) {
        return Ok(mode);
    }
    if project
        || !provider.is_empty()
            && choices
                .selected
                .get(&channel)
                .is_some_and(|p| p != provider)
    {
        return Ok(Mode::Stream);
    }
    let default = Mode::running(automatic || !local);
    let kept = pending.filter(|m| m.was_screen).map(|_| Mode::Tui);
    match (own.or(kept), relation) {
        (Some(mode), _) => Ok(mode),
        (_, Relation::Unresolved) => Err("스레드의 부모 채널을 확인하지 못했어요.".into()),
        (_, Relation::Child { parent }) => {
            let inherited = saved(parent)?.filter(|_| !automatic);
            Ok(moving(parent).or(inherited).unwrap_or(default))
        }
        _ => Ok(default),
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
    let agy = AGY.get().is_some_and(|registered| registered(channel));
    agy || resolve_mode(
        channel,
        match writer_kind(channel) {
            Some(RuntimeHandoffKind::CodexTui) => Some(&ProviderKind::Codex),
            Some(RuntimeHandoffKind::ClaudeTui) => Some(&ProviderKind::Claude),
            _ => None,
        },
    ) == Ok(Mode::Stream)
}

pub fn uses_relay(provider: &ProviderKind, channel: u64) -> bool {
    match provider {
        ProviderKind::Antigravity => true,
        ProviderKind::Claude | ProviderKind::Codex => mode(provider, channel) == Ok(Mode::Stream),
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

type HomeLookup = fn(u64) -> Option<(String, bool)>;
type KnownChannels = fn() -> Option<std::collections::BTreeMap<u64, &'static str>>;

pub(crate) static RELATION: OnceLock<fn(u64) -> Relation> = OnceLock::new();
pub(crate) static PROJECT: OnceLock<fn(u64) -> Option<bool>> = OnceLock::new();
pub(crate) static AGY: OnceLock<fn(u64) -> bool> = OnceLock::new();
pub(crate) static EXECUTOR: OnceLock<fn(u64, &str) -> Option<String>> = OnceLock::new();
pub(crate) static HOME: OnceLock<HomeLookup> = OnceLock::new();
pub(crate) static KNOWN_CHANNELS: OnceLock<KnownChannels> = OnceLock::new();

pub(crate) fn selected_home(id: u64, provider: &str) -> Option<String> {
    let choices = choices();
    let homes = choices.homes.get(&id)?.iter();
    let (_, (_, home)) = homes.max_by_key(|(ai, (at, _))| (*ai == provider, *at))?;
    home.clone()
}

pub(super) fn terminal_home(id: u64, provider: &str) -> (Option<String>, bool) {
    let chosen = selected_home(id, provider);
    let explicit = chosen.is_some();
    let remote = || HOME.get()?(id).filter(|h| h.1).map(|h| h.0);
    (chosen.or_else(remote), explicit)
}

pub fn effective_home(channel: u64, provider: &str) -> Option<String> {
    let id = policy_channel(channel);
    selected_home(id, provider).or_else(|| Some(HOME.get()?(id)?.0))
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

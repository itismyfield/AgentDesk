use crate::domain::provider::ProviderKind;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::{Mutex, PoisonError};

use super::surface_policy::{Relation, policy_channel, relation, relayed, terminal_home};
use crate::config::session_hosts::boot::{
    ChannelEndpoint, assignment_held as held, core_endpoint, core_on, local_cores, local_node,
};
use crate::domain::host_observation::{EffortResume, HostKind};
use crate::domain::provider::naming::build_hosted_session_name;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyHost {
    Hosted {
        endpoint: ChannelEndpoint,
        via_parent: Option<u64>,
    },
    Unconfigured,
    Unknown(&'static str),
}

pub(crate) use super::surface_policy::selected_home;
pub use super::terminal_choice::{Mode, end_switch, note_live, registration, switch_resume};
use super::terminal_choice::{Moving, changing, choices};

#[cfg(unix)]
pub async fn order(channel: u64) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = {
        let orders = &mut choices().orders;
        orders.retain(|_, lock| lock.strong_count() > 0);
        let slot = orders.entry(channel).or_default();
        let lock = slot.upgrade().unwrap_or_default();
        *slot = std::sync::Arc::downgrade(&lock);
        lock
    };
    lock.lock_owned().await
}

pub fn install_choices(saved: HashMap<u64, HostKind>) {
    choices().saved = saved;
}

pub fn begin_switch(channel: u64, host: HostKind, resume: Option<EffortResume>) {
    begin_move(channel, host, resume, None);
}

pub fn begin_move(channel: u64, host: HostKind, resume: Option<EffortResume>, mode: Option<Mode>) {
    begin_for(channel, host, resume, mode, String::new());
}

pub fn begin_for(
    channel: u64,
    host: HostKind,
    resume: Option<EffortResume>,
    mode: Option<Mode>,
    provider: String,
) {
    let moving = Moving {
        host,
        resume,
        mode,
        provider,
        was_screen: false,
    };
    changing().switching.insert(channel, moving);
}

pub fn switching(channel: u64) -> Option<HostKind> {
    Some(choices().switching.get(&channel)?.host)
}

pub fn switching_to(channel: u64, mode: Mode) -> Option<HostKind> {
    let choices = choices();
    let target = choices.switching.get(&channel)?;
    target.mode.is_none_or(|m| m == mode).then_some(target.host)
}

fn chosen_host(
    channel: u64,
    parent: Option<u64>,
    provider: Option<&str>,
) -> Option<(HostKind, bool)> {
    let choices = choices();
    let provider = provider.unwrap_or_default();
    let moving = |id| choices.moving_for(id, provider).map(|m| m.host);
    let saved = |id| choices.saved.get(&id).copied();
    let live = parent.and_then(|_| choices.live_for(channel, provider).map(|entry| entry.0));
    let inherited = || moving(parent?).or(saved(parent?));
    moving(channel)
        .or(live)
        .or(saved(channel))
        .map(|host| (host, false))
        .or_else(|| Some((inherited()?, true)))
}

#[cfg(any(test, feature = "test-support"))]
pub fn saved_mode_for_test(channel: u64, mode: Option<Mode>) {
    let mut choices = changing();
    if let Some(mode) = mode {
        choices.modes.insert(channel, Ok(Some(mode)));
    } else {
        choices.modes.remove(&channel);
        choices.homes.remove(&channel);
    }
}

pub fn observe_home(channel: u64, provider: &str, updated_at: i64, node: Option<String>) {
    let mut choices = choices();
    let homes = choices.homes.entry(channel).or_default();
    let entry = homes.entry(provider.into()).or_default();
    if updated_at > entry.0 {
        *entry = (updated_at, node);
    }
}

pub fn parent_policy(channel: u64) -> PolicyHost {
    policy_for(channel, || relation(channel), true, None)
}

pub fn parent_policy_for(channel: u64, provider: &str) -> PolicyHost {
    policy_for(channel, || relation(channel), true, Some(provider))
}

pub fn configured_policy(channel: u64) -> PolicyHost {
    policy_for(channel, || relation(channel), false, None)
}

pub enum RecordedSeat {
    Core(ChannelEndpoint),
    Direct,
}

impl RecordedSeat {
    pub fn core(&self) -> Option<&ChannelEndpoint> {
        match self {
            Self::Core(endpoint) => Some(endpoint),
            Self::Direct => None,
        }
    }
}

pub fn direct_relay(channel: u64, provider: &ProviderKind) -> bool {
    super::surface_policy::uses_relay(provider, channel)
        && matches!(
            recorded_seat(channel, policy_channel(channel), provider.as_str()),
            Some(RecordedSeat::Direct)
        )
}

pub fn recorded_seat(channel: u64, logical: u64, provider: &str) -> Option<RecordedSeat> {
    resolve_recorded_seat(channel, logical, provider)
        .ok()
        .flatten()
}

pub fn resolve_recorded_seat(
    channel: u64,
    logical: u64,
    provider: &str,
) -> Result<Option<RecordedSeat>, &'static str> {
    let policy = if channel == logical {
        parent_policy_for(channel, provider)
    } else {
        policy_for(
            channel,
            || Relation::Child { parent: logical },
            true,
            Some(provider),
        )
    };
    let node = local_node().ok_or("local node unknown")?;
    Ok(match policy {
        PolicyHost::Hosted { endpoint, .. } => {
            (node == endpoint.execution_node).then_some(RecordedSeat::Core(endpoint))
        }
        PolicyHost::Unconfigured if allows_direct(channel) => {
            execution_home(channel, policy_channel(logical), Some(provider))
                .is_none_or(|home| home == node)
                .then_some(RecordedSeat::Direct)
        }
        PolicyHost::Unconfigured => None,
        PolicyHost::Unknown(reason) => return Err(reason),
    })
}

#[cfg(any(test, feature = "test-support"))]
pub static DIRECT_FOR_TEST: std::sync::Mutex<std::collections::BTreeSet<u64>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

pub fn project_seat(parent: u64, node: &str) -> bool {
    local_node().as_deref() == Some(node)
        && !held(parent)
        && (cfg!(any(windows, target_os = "linux")) || core_on(parent, node).is_some())
}

pub(crate) fn allows_direct(_channel: u64) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if DIRECT_FOR_TEST.lock().unwrap().contains(&_channel) {
        return true;
    }
    cfg!(windows) || cfg!(target_os = "linux") && super::surface_policy::project_execution(_channel)
}

fn execution_home(channel: u64, policy: u64, provider: Option<&str>) -> Option<String> {
    super::surface_policy::EXECUTOR
        .get()
        .and_then(|read| read(channel, provider?))
        .or_else(|| terminal_home(policy, provider.unwrap_or_default()).0)
}

fn policy_for(
    channel: u64,
    relation: impl FnOnce() -> Relation,
    selected: bool,
    provider: Option<&str>,
) -> PolicyHost {
    let (configured, via_parent) = match core_endpoint(channel) {
        Some(endpoint) => (Some(endpoint), None),
        None => match relation() {
            Relation::NotChild => (None, None),
            Relation::Unresolved => {
                return PolicyHost::Unknown("스레드의 부모 채널을 확인하지 못했어요");
            }
            Relation::Child { parent } => (core_endpoint(parent), Some(parent)),
        },
    };
    if held(channel) || via_parent.is_some_and(held) {
        return PolicyHost::Unknown("세션을 실행할 컴퓨터 지정이 보류됐어요");
    }
    let policy = via_parent.unwrap_or(channel);
    let home = selected
        .then(|| execution_home(channel, policy, provider))
        .flatten();
    let configured = match (configured, home) {
        (Some(base), Some(node)) => match base.on_node(&node) {
            Some(core) => Some(core),
            None if relayed(channel) => return PolicyHost::Unconfigured,
            None => return PolicyHost::Unknown("선택한 컴퓨터에 연결할 주소가 없어요"),
        },
        (base, _) => base,
    };
    let node = configured.as_ref().map(|endpoint| &endpoint.execution_node);
    let runs_here = node.is_none_or(|node| local_node().as_ref() == Some(node));
    let chosen = chosen_host(channel, via_parent, provider).filter(|_| runs_here);
    let mut endpoint = match (chosen, configured) {
        (None, None) => return PolicyHost::Unconfigured,
        (None, Some(endpoint)) => endpoint,
        (Some((host, _)), Some(endpoint)) if endpoint.host == host => endpoint,
        (Some((host, inherited)), base) => match local_cores()
            .into_iter()
            .find(|core| core.host == host)
        {
            Some(core) => core,
            None if inherited && super::surface_policy::project_execution(channel) => match base {
                Some(endpoint) => endpoint,
                None => return PolicyHost::Unconfigured,
            },
            None => return PolicyHost::Unknown("선택한 세션은 다른 컴퓨터에서 실행돼요"),
        },
    };
    endpoint.session_name = build_hosted_session_name(channel);
    PolicyHost::Hosted {
        endpoint,
        via_parent,
    }
}

#[cfg(unix)]
pub(crate) fn local_child_executor(channel: u64, provider: &str) -> Option<String> {
    let route = reattach_route_for(channel, provider)?;
    route.parent?;
    local_node().filter(|node| *node == route.endpoint.execution_node)
}

pub fn hosted_parent(channel: u64, provider: &str) -> Result<Option<u64>, &'static str> {
    match parent_policy_for(channel, provider) {
        PolicyHost::Hosted { via_parent, .. } => Ok(via_parent),
        PolicyHost::Unconfigured => Ok(None),
        PolicyHost::Unknown(reason) => Err(reason),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Execution {
    Hosted(ChannelEndpoint),
    NonTerminal,
    Unknown,
}

impl Execution {
    pub fn endpoint(self) -> Option<ChannelEndpoint> {
        match self {
            Self::Hosted(endpoint) => Some(endpoint),
            Self::NonTerminal | Self::Unknown => None,
        }
    }
}

static JUDGED: LazyLock<Mutex<HashMap<(u64, ProviderKind), ReattachRoute>>> =
    LazyLock::new(Default::default);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReattachRoute {
    pub endpoint: ChannelEndpoint,
    parent: Option<u64>,
}

pub fn reattach_route(channel: u64) -> Option<ReattachRoute> {
    route_from(parent_policy(channel))
}

pub fn reattach_route_for(channel: u64, provider: &str) -> Option<ReattachRoute> {
    route_from(parent_policy_for(channel, provider))
}

fn route_from(policy: PolicyHost) -> Option<ReattachRoute> {
    let PolicyHost::Hosted {
        endpoint,
        via_parent: parent,
    } = policy
    else {
        return None;
    };
    Some(ReattachRoute { endpoint, parent })
}

pub fn reattach_route_is_current(
    channel: u64,
    provider: &ProviderKind,
    expected: &ReattachRoute,
) -> bool {
    reattach_route_for(channel, provider.as_str()).as_ref() == Some(expected)
}

pub fn record_reconnected(channel: u64, provider: &ProviderKind, expected: ReattachRoute) -> bool {
    if reattach_route_for(channel, provider.as_str()).as_ref() != Some(&expected) {
        return false;
    }
    if expected.parent.is_none() {
        return true;
    }
    let mut judged = JUDGED.lock().unwrap_or_else(PoisonError::into_inner);
    judged.insert((channel, provider.clone()), expected);
    true
}

pub fn record_judged(channel: u64, provider: &ProviderKind, hosted: Option<bool>) {
    if !matches!(relation(channel), Relation::Child { .. }) {
        return;
    }
    let route = reattach_route_for(channel, provider.as_str());
    let mut judged = JUDGED.lock().unwrap_or_else(PoisonError::into_inner);
    match (hosted, route) {
        (Some(true), Some(route)) => judged.insert((channel, provider.clone()), route),
        _ => judged.remove(&(channel, provider.clone())),
    };
}

pub fn current_execution_cached(channel: u64) -> Execution {
    let claude = execution_for(channel, &ProviderKind::Claude);
    let codex = execution_for(channel, &ProviderKind::Codex);
    match (claude, codex) {
        (Execution::Unknown, other) | (other, Execution::Unknown) => other,
        (hosted @ Execution::Hosted(_), _) | (_, hosted @ Execution::Hosted(_)) => hosted,
        _ => Execution::NonTerminal,
    }
}

pub fn execution_for(channel: u64, provider: &ProviderKind) -> Execution {
    match parent_policy_for(channel, provider.as_str()) {
        PolicyHost::Hosted {
            endpoint,
            via_parent: None,
        } => Execution::Hosted(endpoint),
        PolicyHost::Unconfigured => Execution::NonTerminal,
        PolicyHost::Unknown(_) => Execution::Unknown,
        PolicyHost::Hosted {
            endpoint,
            via_parent: Some(current_parent),
        } => {
            let judged = JUDGED.lock().unwrap_or_else(PoisonError::into_inner);
            match judged.get(&(channel, provider.clone())) {
                Some(route)
                    if route.parent == Some(current_parent) && route.endpoint == endpoint =>
                {
                    Execution::Hosted(endpoint)
                }
                _ => Execution::Unknown,
            }
        }
    }
}

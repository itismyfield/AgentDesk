//! Intake for an O-owned channel runs only where that channel's writer can take it: the gateway
//! hosting a resumed actor while it holds the lease. A new placement is also held off the O home
//! and ends a pending adoption on it. Every other channel routes as before.

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::cluster::intake_router_hook::{TransientIntake, owner_record::OwnerIdentity};
use crate::services::session_host::thread_host::reattach_route;
use crate::services::tui_o::ownership::{self, GatewayOwnership};
use crate::services::tui_o::writer::host::{self, WriterState};

mod input;
pub use input::{
    accepts_queued_input, check_hold, classify_input_placement, for_claimed_input,
    for_input_placement, held_input_channels, observe_input_placement, transient_placement,
};
pub(crate) use input::{classify_text_input_placement, selected_codex_input};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntakeRoute {
    /// Not an O channel, or the writer is off: existing placement applies unchanged.
    Unselected,
    /// This process's writer can take the channel now.
    Gateway,
    /// An O channel this process must not run; held, never handed to Legacy.
    Hold(String),
}

/// The execution observation takes precedence over the configured O home.
#[derive(Debug)]
pub struct RemoteWriter {
    pub owner: String,
    detail: String,
}

impl RemoteWriter {
    fn hold(self) -> IntakeRoute {
        IntakeRoute::Hold(self.detail)
    }
}

pub(super) enum PlacementHold {
    Blocked(String),
    Remote(RemoteWriter),
}

pub fn remote_writer(provider: &str, channel: u64) -> Option<RemoteWriter> {
    super::test_override::with_channels(|snapshot| remote_in(snapshot?, provider, channel))
}

pub(crate) fn configured_home(provider: &str, channel: u64) -> Option<(u64, String, bool)> {
    super::with_boot_channels(|snapshot| {
        let boot = snapshot?;
        if boot.kind(channel)? != provider_kind(provider)? {
            return None;
        }
        boot.configured_home(channel)
    })
}

pub fn routed_home(provider: &str, channel: u64) -> Option<(u64, String)> {
    super::with_boot_channels(|boot| {
        let boot = boot?;
        if boot.kind(channel) != provider_kind(provider) || provider_kind(provider).is_none() {
            return None;
        }
        let policy = boot.writer_policy_channel(channel);
        if let Some(view) = boot.execution(channel) {
            if let Ok(permit) = view.permit {
                return Some((policy, permit.executor.clone()));
            }
            if let Some((owner, true)) = view.remote_owner {
                return Some((policy, owner));
            }
        }
        let (policy, home, routed) = boot.configured_home(channel)?;
        routed.then_some((policy, home))
    })
}

pub(crate) async fn opted_home(
    pool: Option<&sqlx::PgPool>,
    provider: &str,
    channel: u64,
) -> Result<bool, sqlx::Error> {
    if !provider_kind(provider).is_some_and(|kind| {
        super::with_boot_channels(|boot| boot.is_some_and(|boot| boot.kind(channel) == Some(kind)))
    }) {
        return Ok(false);
    }
    let Some(pool) = pool else { return Ok(false) };
    use crate::services::channel_roles::config_projection::inherited_settings_parent;
    let id = OwnerIdentity::new(provider, &channel.to_string());
    let parent = inherited_settings_parent(poise::serenity_prelude::ChannelId::new(channel));
    for id in std::iter::once(id.clone())
        .chain(parent.map(|(parent, _)| OwnerIdentity::new(provider, &parent.to_string())))
    {
        if crate::db::channel_home_preferences::read(pool, &id)
            .await?
            .is_some_and(|row| row.mode == "override")
        {
            return Ok(true);
        }
    }
    Ok(
        crate::services::cluster::intake_router_hook::owner_record::plan::channel_proof(pool, &id)
            .await?
            .is_some_and(|proof| proof["o_gateway"].is_string()),
    )
}

pub(crate) async fn dormant_routed_child(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    target: &str,
) -> Result<bool, sqlx::Error> {
    if !super::with_boot_channels(|boot| boot.is_some_and(|boot| boot.child_dormant(channel))) {
        return Ok(false);
    }
    if configured_home(provider, channel)
        .is_some_and(|(parent, home, _)| parent != channel && home == target)
    {
        return Ok(true);
    }
    opted_home(Some(pool), provider, channel).await
}

pub(crate) async fn routed_home_ready(
    provider: &str,
    channel: u64,
    raw: &str,
    parent: u64,
    target: &str,
    generation: Option<i64>,
) -> bool {
    if parent != channel
        && super::record_thread_child_by_id(channel, parent)
            .await
            .is_err()
    {
        return false;
    }
    super::with_boot_channels(|snapshot| {
        snapshot.is_some_and(|boot| {
            if boot.kind(channel) != provider_kind(provider)
                || boot.writer_policy_channel(channel) != parent
            {
                return false;
            }
            if boot.child_dormant(channel) && boot.child_input_arrived(channel).is_err() {
                return false;
            }
            boot.execution(channel)
                .and_then(|view| view.permit.ok())
                .is_some_and(|permit| {
                    permit.executor == target
                        && Some(permit.generation) == generation
                        && permit.gate().current().epoch().is_some()
                        && permit.identity.provider() == provider
                        && permit.identity.raw_channel_id() == raw
                })
        })
    })
}

pub fn worker_required(provider: &str) -> bool {
    super::with_boot_channels(|snapshot| {
        snapshot.is_some_and(|boot| {
            boot.channels().iter().any(|&channel| {
                boot.kind(channel)
                    .is_some_and(|kind| Some(kind) == provider_kind(provider))
                    && boot.configured_id().is_some()
                    && boot.site(channel) == &super::Site::Home
            })
        })
    })
}

pub(crate) fn agy_home_instance(provider: &str, channel: &str, leader: &str) -> Option<String> {
    if provider != crate::services::provider::ProviderKind::Antigravity.as_str() {
        return None;
    }
    super::with_boot_channels(|boot| {
        let boot = boot.filter(|b| b.agy_acp_enabled())?;
        boot.agy_target(channel.parse().ok()?)?;
        Some(boot.configured_id().unwrap_or(leader).to_owned())
    })
}

pub fn agy_parent(channel: u64) -> Option<u64> {
    super::with_boot_channels(|boot| {
        Some(
            boot.filter(|b| b.agy_acp_enabled())?
                .agy_target(channel)?
                .logical_channel(),
        )
    })
}

pub fn unread_writer(provider: &str, channel: u64) -> Option<RemoteWriter> {
    remote_writer(provider, channel).filter(|_| routed_home(provider, channel).is_none())
}

pub(super) fn remote_in(
    snapshot: &super::BootChannels,
    provider: &str,
    channel: u64,
) -> Option<RemoteWriter> {
    let agy = provider == crate::services::provider::ProviderKind::Antigravity.as_str()
        && snapshot.agy_acp_enabled()
        && snapshot.kind(channel).is_none();
    if !agy && snapshot.kind(channel)? != provider_kind(provider)? {
        return None;
    }
    if !agy && let Some(view) = snapshot.execution(channel) {
        return Some(RemoteWriter {
            owner: view.remote_owner?.0,
            detail: view.permit.err()?,
        });
    }
    let super::Site::Foreign { home } = snapshot.site(channel) else {
        return None;
    };
    Some(RemoteWriter {
        owner: home.clone(),
        detail: format!("O channel {channel} is served only on O home {home}"),
    })
}

pub fn route(provider: &str, channel: u64) -> IntakeRoute {
    route_parsed(provider, || Some(channel))
}

/// `route` for a claimed input row: unlike a readiness read, it supersedes a retired child store.
pub(crate) async fn route_claimed(provider: &str, channel: u64) -> IntakeRoute {
    match super::claimed_child_input(channel) {
        Ok(()) => input::claude_missing_route(provider, channel, route(provider, channel)).await,
        Err(detail) => IntakeRoute::Hold(detail),
    }
}

/// For a textual destination; an unparseable one is held once any channel is O-owned.
pub(crate) fn route_text(provider: &str, channel: &str) -> IntakeRoute {
    route_parsed(provider, || channel.parse().ok())
}

pub(crate) fn is_unselected_for_placement(provider: &str, channel: &str) -> bool {
    route_text_for_placement(provider, channel) == IntakeRoute::Unselected
}

pub(crate) fn route_text_for_placement(provider: &str, channel: &str) -> IntakeRoute {
    placed(provider, channel.parse().ok())
}

fn placed(provider: &str, channel: Option<u64>) -> IntakeRoute {
    placed_with(provider, channel, judge).unwrap_or_else(RemoteWriter::hold)
}

fn placed_with(
    provider: &str,
    channel: Option<u64>,
    judge: fn(&str, u64, RuntimeHandoffKind) -> IntakeRoute,
) -> Result<IntakeRoute, RemoteWriter> {
    match super::claim_for_placement(provider, channel) {
        Ok(()) => Ok(route_parsed_with(provider, || channel, judge)),
        Err(PlacementHold::Blocked(detail)) => Ok(IntakeRoute::Hold(detail)),
        Err(PlacementHold::Remote(remote)) => Err(remote),
    }
}

/// O-owned channels this process must not claim for `provider`, as stored in intake rows.
pub(crate) fn held_channels(provider: &str) -> Vec<String> {
    held_with(provider, judge)
}

fn held_with(
    provider: &str,
    judge: fn(&str, u64, RuntimeHandoffKind) -> IntakeRoute,
) -> Vec<String> {
    let owned = super::owned_channels();
    let held = |&(channel, kind): &(u64, RuntimeHandoffKind)| {
        let held = judge(provider, channel, kind) != IntakeRoute::Gateway;
        held.then_some(channel)
    };
    let mut channels: std::collections::BTreeSet<_> = owned.iter().filter_map(held).collect();
    channels.extend(super::held_children());
    super::test_override::with_channels(|snapshot| {
        if let Some(snapshot) = snapshot {
            channels.extend(
                snapshot
                    .channels()
                    .iter()
                    .filter(|&&channel| snapshot.kind(channel).is_none())
                    .copied(),
            );
            let claude = provider_kind(provider) == Some(RuntimeHandoffKind::ClaudeTui);
            let reserved = |&&channel: &&u64| claude && prelaunch_in(snapshot, channel);
            channels.extend(snapshot.channels().iter().filter(reserved).copied());
        }
    });
    channels
        .into_iter()
        .map(|channel| channel.to_string())
        .collect()
}

/// A known destination reads only its own adoption, so another channel's adoption in progress
/// never delays it; an unknown one is held once any channel is O-owned.
fn route_parsed(provider: &str, channel: impl FnOnce() -> Option<u64>) -> IntakeRoute {
    route_parsed_with(provider, channel, judge)
}

fn route_parsed_with(
    provider: &str,
    channel: impl FnOnce() -> Option<u64>,
    judge: impl FnOnce(&str, u64, RuntimeHandoffKind) -> IntakeRoute,
) -> IntakeRoute {
    match channel() {
        Some(channel) if super::child_held(channel) => {
            IntakeRoute::Hold(format!("O thread {channel} has no resolved parent policy"))
        }
        Some(channel) if super::child_dormant(channel) => IntakeRoute::Hold(format!(
            "O thread {channel} store is retired until its next input is placed"
        )),
        Some(channel) => match super::owned_kind(channel) {
            Some(kind) => judge(provider, channel, kind),
            None if provider_kind(provider) == Some(RuntimeHandoffKind::ClaudeTui)
                && prelaunch_reserved(channel) =>
            {
                writer_unready(channel)
            }
            None if super::test_override::with_channels(|snapshot| {
                snapshot
                    .is_some_and(|s| s.channels().contains(&channel) && s.kind(channel).is_none())
            }) =>
            {
                IntakeRoute::Hold(format!("O channel {channel} has no binding"))
            }
            None => IntakeRoute::Unselected,
        },
        None if super::owned_channels().is_empty() => IntakeRoute::Unselected,
        None => IntakeRoute::Hold("intake destination channel is unknown".into()),
    }
}

fn judge(provider: &str, channel: u64, kind: RuntimeHandoffKind) -> IntakeRoute {
    judge_with(provider, channel, kind, || writer_route(provider, channel))
}

#[cfg(unix)]
fn initial_child_host_is_local(provider: &str, channel: u64) -> bool {
    use crate::services::session_host::thread_host::local_child_executor;
    use crate::services::tui_o::{ownership, writer::host};

    let Some(executor) = local_child_executor(channel) else {
        return false;
    };
    if host::channel_startup_failure(channel).is_some() {
        return false;
    }
    super::with_boot_channels(|boot| {
        let Some(boot) = boot else { return false };
        match boot.execution(channel) {
            Some(view) => view.permits_fresh_writer(provider, channel, &executor),
            None => {
                matches!(boot.site(channel), super::Site::Home)
                    && ownership::gate(provider).current().epoch().is_some()
            }
        }
    })
}

#[cfg(unix)]
pub async fn wait_initial_child_writer(provider: &str, channel: u64) {
    use super::channel_policy::Adoption;
    use crate::services::tui_o::store::wake::Listener;

    let wake = Listener::new(channel);
    loop {
        if route(provider, channel) != writer_unready(channel)
            || !initial_child_host_is_local(provider, channel)
            || !super::with_boot_channels(|boot| {
                boot.and_then(|boot| boot.child(channel))
                    .and_then(Result::ok)
                    .is_some_and(|child| match child.candidate.peek() {
                        Adoption::Pending | Adoption::Committed => true,
                        Adoption::Deferred => child.candidate.late_adopt_origin(),
                        _ => false,
                    })
            })
        {
            return;
        }
        wake.notified().await;
    }
}

pub fn prelaunch_reserved(channel: u64) -> bool {
    super::test_override::with_channels(|s| s.is_some_and(|s| prelaunch_in(s, channel)))
}

fn prelaunch_in(snapshot: &super::BootChannels, channel: u64) -> bool {
    use super::channel_policy::Adoption;
    let reserved = snapshot.output_candidate(channel).is_some_and(|candidate| {
        candidate.peek() == Adoption::Deferred
            && candidate.late_adopt_origin()
            && candidate.child_surface().is_none()
    });
    reserved
        && snapshot.child(channel).is_none()
        && snapshot.hosts_output(channel)
        && matches!(snapshot.site(channel), super::Site::Home)
        && snapshot.kind(channel) == Some(RuntimeHandoffKind::ClaudeTui)
        && reattach_route(channel).is_some()
}

fn judge_with(
    provider: &str,
    channel: u64,
    kind: RuntimeHandoffKind,
    accept: impl FnOnce() -> IntakeRoute,
) -> IntakeRoute {
    if provider_kind(provider) != Some(kind) {
        return IntakeRoute::Hold(format!(
            "O channel {channel} is {kind:?}, not provider {provider}"
        ));
    }
    accept()
}

pub fn provider_kind(provider: &str) -> Option<RuntimeHandoffKind> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "claude" => Some(RuntimeHandoffKind::ClaudeTui),
        "codex" => Some(RuntimeHandoffKind::CodexTui),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Claim {
    NoSnapshot,
    OtherKind,
    Foreign,
    Home,
    Prelaunch,
    Reading,
    Unverified,
    OtherIdentity,
    Permitted(GatewayOwnership),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Observed {
    pub(super) gateway: GatewayOwnership,
    pub(super) writer: WriterState,
    pub(super) claim: Claim,
}

impl Observed {
    fn now(provider: &str, channel: u64) -> Self {
        let claim = super::with_boot_channels(|snapshot| {
            let Some(snapshot) = snapshot else {
                return Claim::NoSnapshot;
            };
            let home = matches!(snapshot.site(channel), super::Site::Home);
            let kind = snapshot.kind(channel);
            if kind.is_none() || kind != provider_kind(provider) {
                return Claim::OtherKind;
            }
            if prelaunch_in(snapshot, channel) {
                return Claim::Prelaunch;
            }
            let Some(view) = snapshot.execution(channel) else {
                return if home { Claim::Home } else { Claim::Foreign };
            };
            let reading = view.temporary && view.remote_owner.is_none();
            let identity = OwnerIdentity::new(provider, &channel.to_string());
            match view.verified() {
                permit if reading && (home || permit.is_some()) => Claim::Reading,
                None => Claim::Unverified,
                Some(permit) if permit.identity != identity => Claim::OtherIdentity,
                Some(permit) => Claim::Permitted(permit.gate().current()),
            }
        });
        Self {
            gateway: ownership::gate(provider).current(),
            writer: host::process_readiness().writer_state(channel),
            claim,
        }
    }

    fn judge(self) -> Result<Option<TransientIntake>, &'static str> {
        use {GatewayOwnership::*, TransientIntake::*};
        match (self.gateway, self.writer, self.claim) {
            (Lost, ..) => Err("gateway_lost"),
            (_, WriterState::Failed, _) => Err("startup_failed"),
            (.., Claim::NoSnapshot) => Err("boot_snapshot_missing"),
            (.., Claim::OtherKind) => Err("writer_kind_mismatch"),
            (_, writer, Claim::Foreign) if writer != WriterState::Down => Err("execution_missing"),
            (.., Claim::Unverified) => Err("execution_unverified"),
            (.., Claim::OtherIdentity) => Err("execution_identity_mismatch"),
            (.., Claim::Permitted(Lost)) => Err("execution_lost"),
            (_, WriterState::Down, _) => Err("writer_stopped"),
            (.., Claim::Reading | Claim::Permitted(Unknown)) => Ok(Some(ExecutionRead)),
            (Unknown, ..) => Ok(Some(GatewayLease)),
            _ => Ok(Some(WriterStarting)),
        }
    }

    fn runs(self) -> bool {
        self.writer == WriterState::Ready
    }

    pub(super) fn wait(self) -> Option<TransientIntake> {
        self.judge().ok().flatten()
    }

    pub(super) fn hold(self) -> Result<(), &'static str> {
        self.judge().map(drop)
    }
}

pub fn local_writer_starting(provider: &str, channel: u64) -> bool {
    let seen = Observed::now(provider, channel);
    seen.writer == WriterState::Starting
        && super::owned_kind(channel).is_some()
        && seen.wait() == Some(TransientIntake::WriterStarting)
}

fn writer_route(provider: &str, channel: u64) -> IntakeRoute {
    let writer = writer_seen(channel);
    let seen = Observed::now(provider, channel);
    if (Observed { writer, ..seen }).runs() {
        IntakeRoute::Gateway
    } else {
        writer_unready(channel)
    }
}

#[cfg(unix)]
fn can_check_claude_missing(provider: &str, channel: u64, route: &IntakeRoute) -> bool {
    provider_kind(provider) == Some(RuntimeHandoffKind::ClaudeTui)
        && host::has_claude_missing_claim(channel)
        && super::owned_kind(channel) == Some(RuntimeHandoffKind::ClaudeTui)
        && *route == writer_unready(channel)
}

fn writer_unready(channel: u64) -> IntakeRoute {
    IntakeRoute::Hold(format!(
        "O channel {channel} runs only on the gateway with its writer ready"
    ))
}

pub fn local_writer_pending(provider: &str, channel: u64, route: &IntakeRoute) -> bool {
    use crate::services::tui_o::writer::host;
    *route == writer_unready(channel)
        && remote_writer(provider, channel).is_none()
        && host::channel_startup_failure(channel).is_none()
        && host::live_writer_can_resume(channel)
            .unwrap_or_else(|| Observed::now(provider, channel).wait().is_some())
}

/// A known terminal startup failure of this provider's current local O writer.
pub fn startup_failed(provider: &str, channel: u64) -> bool {
    host::channel_startup_failure(channel).is_some()
        && provider_kind(provider).is_some_and(|kind| super::owned_kind(channel) == Some(kind))
        && remote_writer(provider, channel).is_none()
}

fn writer_seen(channel: u64) -> WriterState {
    #[cfg(any(test, feature = "test-support"))]
    match test_probe::answer(channel) {
        Some(true) => return WriterState::Ready,
        Some(false) => return WriterState::Starting,
        None => {}
    }
    host::process_readiness().writer_state(channel)
}

pub(super) fn accepts(channel: u64) -> bool {
    writer_seen(channel) == WriterState::Ready
}

/// Stands in for this process's writer readiness on the current thread.
#[cfg(any(test, feature = "test-support"))]
pub mod test_probe {
    use std::cell::RefCell;

    pub fn route_for_placement(provider: &str, channel: u64) -> super::IntakeRoute {
        super::placed(provider, Some(channel))
    }

    type Probe = Box<dyn FnMut(u64) -> bool>;

    thread_local! {
        static PROBE: RefCell<Option<Probe>> = const { RefCell::new(None) };
    }

    pub struct ProbeGuard(Option<Probe>);

    pub fn answer_with(probe: impl FnMut(u64) -> bool + 'static) -> ProbeGuard {
        ProbeGuard(PROBE.with(|cell| cell.replace(Some(Box::new(probe)))))
    }

    /// Each readiness read takes the next answer; a read past the list fails the test.
    pub fn answers(answers: &[bool]) -> ProbeGuard {
        let mut answers = answers.to_vec().into_iter();
        answer_with(move |channel| {
            answers
                .next()
                .unwrap_or_else(|| panic!("unexpected readiness read for channel {channel}"))
        })
    }

    pub(super) fn answer(channel: u64) -> Option<bool> {
        PROBE.with(|cell| cell.borrow_mut().as_mut().map(|probe| probe(channel)))
    }

    impl Drop for ProbeGuard {
        fn drop(&mut self) {
            PROBE.with(|cell| cell.replace(self.0.take()));
        }
    }
}

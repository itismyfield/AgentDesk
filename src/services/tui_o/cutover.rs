use super::channel_policy::{self, BootChannels, Candidate, Site};
use crate::domain::channel::{ChannelInfo, ChannelKind};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::session_host::{
    surface_policy::{Relation, mode, relayed},
    terminal_choice::Mode,
};

mod channel_gate;
pub mod claude_thread;
pub mod intake_route;
pub use channel_gate::{CleanupReach, cleanup_reach};
pub use channel_gate::{IdentityError, peek_o_owns_tui_output_for_channel};
#[cfg(all(test, unix))]
mod channel_lookup_tests;

pub use super::channel_policy::with_boot_channels;

pub fn requires_fresh_session(channel: Option<&str>, previous: Option<&str>) -> bool {
    with_boot_channels(|boot| {
        boot.is_some_and(|boot| boot.requires_fresh_session(channel, previous))
    })
}

pub fn boot_snapshot() -> Option<BootChannels> {
    with_boot_channels(|snapshot| snapshot.cloned())
}

type BootOwnership = (u64, Option<RuntimeHandoffKind>, Option<Candidate>);

fn judge_boot_ownership(
    snapshot: &BootChannels,
    channel: u64,
    dir_fsync_flushes: bool,
) -> BootOwnership {
    let kind = snapshot.kind(channel);
    let hosted = snapshot.hosts_output(channel);
    let blocked = snapshot
        .execution(channel)
        .is_some_and(|view| view.permit.is_err());
    let candidate = snapshot.output_candidate(channel).filter(|candidate| {
        let adoption = candidate.peek();
        hosted
            && !blocked
            && !snapshot.child_dormant(channel)
            && (adoption != channel_policy::Adoption::Released
                || snapshot.channels().contains(&channel))
            && (dir_fsync_flushes || adoption.owned())
    });
    (channel, kind, candidate)
}

pub fn boot_ownership_for(channel: u64) -> Option<BootOwnership> {
    with_boot_channels(|snapshot| {
        let snapshot = snapshot?;
        if !snapshot.channels().contains(&channel) && snapshot.child(channel).is_none() {
            return None;
        }
        Some(judge_boot_ownership(
            snapshot,
            channel,
            crate::domain::file_sync::PARENT_DIR_FSYNC_FLUSHES,
        ))
    })
}

pub fn boot_ownership() -> Vec<BootOwnership> {
    boot_ownership_with(crate::domain::file_sync::PARENT_DIR_FSYNC_FLUSHES)
}

pub(super) fn boot_ownership_with(dir_fsync_flushes: bool) -> Vec<BootOwnership> {
    with_boot_channels(|snapshot| {
        let Some(snapshot) = snapshot else {
            return Vec::new();
        };
        snapshot
            .output_channels()
            .into_iter()
            .map(|channel| judge_boot_ownership(snapshot, channel, dir_fsync_flushes))
            .collect()
    })
}

fn owned_channels() -> Vec<(u64, RuntimeHandoffKind)> {
    with_boot_channels(|snapshot| {
        let Some(snapshot) = snapshot else {
            return Vec::new();
        };
        let owned = |channel: u64| Some((channel, owned_in(snapshot, channel)?));
        let channels = snapshot.output_channels();
        channels.into_iter().filter_map(owned).collect()
    })
}

pub fn owns_output(channel: u64) -> bool {
    owned_kind(channel).is_some()
}

fn owned_kind(channel: u64) -> Option<RuntimeHandoffKind> {
    managed_kind(channel).filter(|_| !relayed(channel))
}

pub(crate) fn manages_output(channel: u64) -> bool {
    managed_kind(channel).is_some()
}

fn managed_kind(channel: u64) -> Option<RuntimeHandoffKind> {
    with_boot_channels(|snapshot| owned_in(snapshot?, channel))
}

fn owned_in(snapshot: &BootChannels, channel: u64) -> Option<RuntimeHandoffKind> {
    let kind = snapshot.kind(channel);
    let child = snapshot.child(channel);
    if snapshot.execution(channel).is_some() {
        return kind;
    }
    let kept = relayed(channel)
        || matches!(&child, Some(Ok(_)))
        || snapshot
            .output_candidate(channel)
            .is_some_and(|candidate| candidate.peek().owned());
    kind.filter(|_| kept && snapshot.hosts_output(channel))
}

fn child_held(channel: u64) -> bool {
    with_boot_channels(|snapshot| {
        snapshot.is_some_and(|snapshot| matches!(snapshot.child(channel), Some(Err(_))))
    })
}

pub fn child_dormant(channel: u64) -> bool {
    with_boot_channels(|snapshot| snapshot.is_some_and(|s| s.child_dormant(channel)))
}

pub(crate) fn thread_child(channel: u64) -> bool {
    with_boot_channels(|snapshot| snapshot.is_some_and(|s| s.child(channel).is_some()))
}

pub(crate) type ChannelLookup = std::sync::Arc<
    dyn Fn(u64) -> futures::future::BoxFuture<'static, Result<Option<ChannelInfo>, String>>
        + Send
        + Sync,
>;

type ChannelLookups = std::collections::BTreeMap<String, ChannelLookup>;
static CHANNEL_LOOKUPS: std::sync::LazyLock<std::sync::Mutex<ChannelLookups>> =
    std::sync::LazyLock::new(Default::default);

fn with_lookups<R, F: FnOnce(&mut ChannelLookups) -> R>(evaluate: F) -> R {
    let access = |evaluate: F| {
        let mut lookups = CHANNEL_LOOKUPS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        evaluate(&mut lookups)
    };
    #[cfg(any(test, feature = "test-support"))]
    let access = |evaluate| test_override::with_lookups_override(evaluate, access);
    access(evaluate)
}

pub fn install_channel_lookup(provider: &str, lookup: ChannelLookup) {
    with_lookups(|lookups| {
        lookups.insert(provider.to_owned(), lookup);
    });
}

pub fn channel_lookup(provider: &str) -> Option<ChannelLookup> {
    with_lookups(|lookups| lookups.get(provider).cloned())
}

pub(crate) async fn resolve_reserved_child(provider: &str, channel: u64) -> Result<(), String> {
    resolve_reserved_with(channel, channel_lookup(provider))
        .await
        .map_err(|detail| format!("provider={provider}: {detail}"))
}

async fn resolve_reserved_with(channel: u64, lookup: Option<ChannelLookup>) -> Result<(), String> {
    let Some(snapshot) = boot_snapshot() else {
        return Ok(());
    };
    if snapshot.unresolved_child(channel).is_none() {
        return Ok(());
    }
    let read = match lookup {
        Some(lookup) => lookup(channel).await,
        None => Err(format!("O thread {channel} has no checked parent read")),
    };
    record_read(
        Some(&snapshot),
        channel,
        read.as_ref().map(Option::as_ref).map_err(Clone::clone),
    )
    .map(|_| ())
}

pub fn record_thread_child(channel: &ChannelInfo) -> bool {
    with_boot_channels(|snapshot| {
        record_read(snapshot, channel.id.get(), Ok(Some(channel))).unwrap_or(false)
    })
}

pub fn record_discord_channel_read(
    channel: u64,
    read: Result<Option<ChannelInfo>, String>,
) -> Result<bool, String> {
    let read = read.as_ref().map(Option::as_ref).map_err(Clone::clone);
    with_boot_channels(|snapshot| record_read(snapshot, channel, read))
}

pub(crate) async fn record_thread_child_by_id(
    channel: u64,
    hinted_parent: u64,
) -> Result<bool, String> {
    let provider = with_boot_channels(|snapshot| {
        let snapshot = snapshot?;
        if snapshot.agy_selected(hinted_parent) {
            return Some("antigravity");
        }
        if !snapshot.channels().contains(&hinted_parent) || snapshot.child(channel).is_some() {
            return None;
        }
        match snapshot.kind(hinted_parent)? {
            RuntimeHandoffKind::ClaudeTui => Some("claude"),
            RuntimeHandoffKind::CodexTui => Some("codex"),
            _ => None,
        }
    });
    let Some(provider) = provider else {
        return Ok(false);
    };
    let read = match channel_lookup(provider) {
        Some(lookup) => lookup(channel).await,
        None => Err("no checked channel read installed".into()),
    };
    with_boot_channels(|snapshot| {
        record_read(
            snapshot,
            channel,
            read.as_ref().map(Option::as_ref).map_err(Clone::clone),
        )
    })
    .map_err(|detail| format!("provider={provider}: {detail}"))
}

fn record_read(
    snapshot: Option<&BootChannels>,
    channel: u64,
    read: Result<Option<&ChannelInfo>, String>,
) -> Result<bool, String> {
    use crate::services::session_host::surface_policy::VerifiedSurface;
    let checked = read.and_then(|read| {
        let Some(read) = read else { return Ok(None) };
        if read.id.get() != channel {
            return Err(format!(
                "Discord returned channel {} for {channel}",
                read.id
            ));
        }
        if let Some(snapshot) = snapshot {
            snapshot.record_agy_thread(read);
        }
        match read.kind {
            ChannelKind::Thread => VerifiedSurface::checked_parent(read)
                .map(|parent| Some((read, parent)))
                .ok_or_else(|| format!("Discord thread {channel} has no valid parent")),
            _ => Ok(None),
        }
    });
    let Some(snapshot) = snapshot else {
        return checked.map(|_| false);
    };
    let (read, parent) = match checked {
        Ok(Some(thread)) => thread,
        Ok(None) => {
            snapshot.record_non_thread(channel);
            return Ok(false);
        }
        Err(detail) => {
            snapshot.record_thread_lookup_failure(channel);
            return Err(detail);
        }
    };
    let kind = snapshot.kinds.get(&parent).copied();
    let surface = kind.and_then(|kind| VerifiedSurface::from_discord(read, kind));
    Ok(snapshot.resolve_child(channel, parent, surface))
}

pub(crate) fn child_retirement_ticket(channel: u64) -> Option<channel_policy::RetirementTicket> {
    with_boot_channels(|snapshot| snapshot?.child_retirement_ticket(channel))
}

pub(crate) fn unused_child_tickets() -> Vec<channel_policy::RetirementTicket> {
    with_boot_channels(|snapshot| {
        snapshot.map_or_else(Vec::new, BootChannels::unused_child_tickets)
    })
}

pub fn claimed_child_input(channel: u64) -> Result<(), String> {
    with_boot_channels(|snapshot| {
        snapshot.map_or(Ok(()), |snapshot| snapshot.child_input_arrived(channel))
    })
}

fn held_children() -> Vec<u64> {
    with_boot_channels(|snapshot| {
        let Some(snapshot) = snapshot else {
            return Vec::new();
        };
        let held = |channel: &u64| matches!(snapshot.child(*channel), Some(Err(_)));
        snapshot
            .output_channels()
            .into_iter()
            .filter(held)
            .collect()
    })
}

pub fn writer_policy_channel(channel: u64) -> u64 {
    with_boot_channels(|snapshot| snapshot.map_or(channel, |s| s.writer_policy_channel(channel)))
}

pub(crate) fn project_execution(id: u64) -> bool {
    project_status(id) == Some(true)
}

fn project_status(id: u64) -> Option<bool> {
    let Some(view) = with_boot_channels(|boot| boot?.execution(id)) else {
        return Some(false);
    };
    if view.temporary {
        return None;
    }
    Some(
        view.permit
            .is_ok_and(|p| p.project_run.is_some() && p.gate().current().epoch().is_some()),
    )
}

pub(crate) fn install_relation() {
    use crate::services::session_host::surface_policy::{
        AGY, EXECUTOR, HOME, KNOWN_CHANNELS, PROJECT, RELATION,
    };
    let _ = EXECUTOR.set(intake_route::current_executor);
    let _ = PROJECT.set(project_status);
    let _ = AGY.set(|id| with_boot_channels(|b| b.is_some_and(|b| b.agy_target(id).is_some())));
    let _ = HOME.set(|id| {
        with_boot_channels(|boot| {
            let boot = boot?;
            let (_, home, routed) = boot.configured_home(id)?;
            let remote = routed && boot.configured_id() != Some(home.as_str());
            Some((home, remote))
        })
    });
    let _ = KNOWN_CHANNELS.set(|| {
        with_boot_channels(|boot| {
            let boot = boot?;
            let agy = boot.agy_channels().iter().map(|&id| (id, "antigravity"));
            let tui = boot
                .selected()
                .iter()
                .filter_map(|&id| match boot.kind(id)? {
                    RuntimeHandoffKind::ClaudeTui => Some((id, "claude")),
                    RuntimeHandoffKind::CodexTui => Some((id, "codex")),
                    _ => None,
                });
            Some(tui.chain(agy).collect())
        })
    });
    let _ = RELATION.set(relation);
}

pub(crate) fn relation(channel: u64) -> Relation {
    with_boot_channels(|boot| boot.map_or(Relation::NotChild, |b| b.relation(channel)))
}

pub fn pause_codex_first(channel: u64) -> Option<channel_policy::FirstPause> {
    with_boot_channels(|boot| {
        let boot = boot.filter(|b| b.kind(channel) == Some(RuntimeHandoffKind::CodexTui))?;
        Some(boot.output_candidate(channel)?.pause_first())
    })
}

fn claim_for_placement(
    provider: &str,
    channel: Option<u64>,
) -> Result<(), intake_route::PlacementHold> {
    use intake_route::PlacementHold;
    with_boot_channels(|snapshot| {
        let Some(snapshot) = snapshot else {
            return Ok(());
        };
        let child = channel.and_then(|channel| snapshot.child(channel));
        if child.is_none()
            && channel.map_or_else(
                || snapshot.channels().is_empty(),
                |id| {
                    !snapshot.channels().contains(&id)
                        && !intake_route::matches_target(snapshot, provider, id)
                },
            )
        {
            return Ok(());
        }
        if let Some(remote) =
            channel.and_then(|channel| intake_route::remote_in(snapshot, provider, channel))
        {
            return Err(PlacementHold::Remote(remote));
        }
        if let Some(channel) = channel.filter(|_| child.is_some()) {
            snapshot
                .child_input_arrived(channel)
                .map_err(PlacementHold::Blocked)?;
        }
        if let Some(channel) = channel
            && let Some(view) = snapshot.execution_for(channel, provider)
        {
            return view.permit.map(|_| ()).map_err(PlacementHold::Blocked);
        }
        match snapshot.site(channel.unwrap_or_default()) {
            Site::Home => {}
            Site::Unassigned => return Err(PlacementHold::Blocked("O home is unknown".into())),
            Site::Foreign { home } => {
                let channel = channel.map_or("an unknown channel".into(), |c| c.to_string());
                return Err(PlacementHold::Blocked(format!(
                    "O channel {channel} is served only on O home {home}"
                )));
            }
        }
        if let Some(channel) = channel.filter(|_| child.is_none())
            && let Some(candidate) = snapshot.candidate(channel)
        {
            candidate.claim(channel);
        }
        Ok(())
    })
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_override {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::tui_o::channel_policy::{Adoption, BootChannels};
    use std::cell::RefCell;

    type Lookups = super::ChannelLookups;
    thread_local! {
        static LOOKUPS: RefCell<Option<Lookups>> = const { RefCell::new(None) };
    }

    pub struct LookupsGuard(Option<Lookups>);

    pub fn force_channel_lookups() -> LookupsGuard {
        LookupsGuard(LOOKUPS.with(|cell| cell.replace(Some(Lookups::new()))))
    }

    impl Drop for LookupsGuard {
        fn drop(&mut self) {
            LOOKUPS.with(|cell| cell.replace(self.0.take()));
        }
    }

    pub(super) fn with_lookups_override<R, F: FnOnce(&mut Lookups) -> R>(
        read: F,
        fallback: impl FnOnce(F) -> R,
    ) -> R {
        LOOKUPS.with(|cell| {
            if let Some(lookups) = cell.borrow_mut().as_mut() {
                read(lookups)
            } else {
                fallback(read)
            }
        })
    }

    pub const CHANNELS_ENV: &str = "ADK_TEST_O_TUI_CHANNELS";
    thread_local! {
        static CHANNELS: RefCell<Option<BootChannels>> = const { RefCell::new(None) };
    }

    fn snapshot(channels: &[(u64, RuntimeHandoffKind)]) -> BootChannels {
        unadopted(channels).adopted(Adoption::Committed)
    }

    fn unadopted(channels: &[(u64, RuntimeHandoffKind)]) -> BootChannels {
        let agents: Vec<_> = channels
            .iter()
            .map(|(id, kind)| {
                let provider = match kind {
                    RuntimeHandoffKind::ClaudeTui => "claude",
                    RuntimeHandoffKind::CodexTui => "codex",
                    _ => panic!("test writer channel must be TUI"),
                };
                serde_json::json!({"id": format!("writer-{id}"), "name": "Writer", "channels": {
                    provider: {"id": id.to_string(), "runtime": "tui"}
                }})
            })
            .collect();
        let ids: Vec<_> = channels.iter().map(|(id, _)| *id).collect();
        let config = serde_json::from_value(serde_json::json!({
            "server": {}, "agents": agents,
            "tui_o": {"writer": {"channels": ids, "all_tui": false}, "turn": {"all_owned": false}}
        }))
        .unwrap();
        BootChannels::validate(&config).unwrap()
    }

    use crate::config::session_hosts::screen_test_support::Screen;

    pub struct ChannelsGuard {
        previous: Option<BootChannels>,
        screen: Option<Screen>,
    }

    impl ChannelsGuard {
        pub fn with_screen(mut self) -> Self {
            self.screen = CHANNELS.with(|cell| {
                let channels = cell.borrow();
                let boot = channels.as_ref()?;
                let bindings = boot.output_channels().into_iter().filter_map(|id| {
                    let provider = match boot.kind(id)? {
                        RuntimeHandoffKind::ClaudeTui => "claude",
                        RuntimeHandoffKind::CodexTui => "codex",
                        _ => return None,
                    };
                    Some((id, provider))
                });
                Some(Screen::new(bindings))
            });
            self
        }
    }

    pub fn force_channels(channels: &[(u64, RuntimeHandoffKind)]) -> ChannelsGuard {
        force_snapshot(snapshot(channels))
    }

    pub fn force_candidates(channels: &[(u64, RuntimeHandoffKind)]) -> ChannelsGuard {
        force_snapshot(unadopted(channels).adopted(Adoption::Pending))
    }

    pub fn force_foreign(channels: &[(u64, RuntimeHandoffKind)], home: &str) -> ChannelsGuard {
        force_snapshot(unadopted(channels).foreign(home))
    }

    pub fn bind_and_retire_child(
        boot: &BootChannels,
        mut store: crate::services::tui_o::store::ChannelStore,
    ) {
        let channel = store.init().channel;
        let rotation = store.rotation().unwrap();
        store.commit_binding(&rotation, 1, None, None).unwrap();
        drop(store);
        let ticket = boot.child_retirement_ticket(channel).unwrap();
        assert!(boot.begin_child_retirement(&ticket));
        assert!(boot.commit_child_retirement(&ticket).unwrap());
    }

    pub fn force_boot(snapshot: BootChannels) -> ChannelsGuard {
        force_snapshot(snapshot)
    }

    pub fn shared_channels() -> impl Fn() -> ChannelsGuard + Send + Sync + 'static {
        let snapshot = CHANNELS.with(|cell| cell.borrow().clone());
        move || {
            force_snapshot(
                snapshot
                    .clone()
                    .expect("channels are forced on this thread"),
            )
        }
    }

    fn force_snapshot(snapshot: BootChannels) -> ChannelsGuard {
        super::super::writer::host::install_fresh_start_checks();
        super::install_relation();
        ChannelsGuard {
            previous: CHANNELS.with(|cell| cell.replace(Some(snapshot))),
            screen: None,
        }
    }

    impl Drop for ChannelsGuard {
        fn drop(&mut self) {
            CHANNELS.with(|cell| cell.replace(self.previous.take()));
        }
    }

    pub(in crate::services::tui_o) fn with_channels_override<
        R,
        F: FnOnce(Option<&BootChannels>) -> R,
    >(
        evaluate: F,
        fallback: impl FnOnce(F) -> R,
    ) -> R {
        CHANNELS.with(|cell| {
            let value = cell.borrow();
            if let Some(snapshot) = value.as_ref() {
                return evaluate(Some(snapshot));
            }
            if let Ok(raw) = std::env::var(CHANNELS_ENV) {
                super::super::writer::host::install_fresh_start_checks();
                let entries = serde_json::from_str::<Vec<(u64, RuntimeHandoffKind)>>(&raw).unwrap();
                return evaluate(Some(&snapshot(&entries)));
            }
            fallback(evaluate)
        })
    }

    pub fn in_empty_list_process(name: &str) -> bool {
        if std::env::var_os(CHANNELS_ENV).is_some() {
            return true;
        }
        let qualified = name.split_once("::").unwrap().1;
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", qualified, "--nocapture"])
            .env(CHANNELS_ENV, "[]")
            .env_remove("RUST_MIN_STACK")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(
            stdout.contains("1 passed; 0 failed; 0 ignored;"),
            "{stdout}"
        );
        false
    }

    pub fn isolated_binding_case(name: &str) -> bool {
        const CHILD: &str = "ADK_TEST_O_BINDING_CASE";
        if std::env::var(CHILD).as_deref() == Ok(name) {
            return true;
        }
        let qualified = name.split_once("::").unwrap().1;
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", qualified, "--nocapture"])
            .env(CHILD, name)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed; 0 ignored;"));
        false
    }
}

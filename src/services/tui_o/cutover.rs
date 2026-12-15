//! Channel ownership uses the immutable boot policy and, for a selected channel, this process's
//! adoption of it.
//! Uncertain identities withhold the body.
//! This is an ownership fact, never delivery evidence; evidence readers must not consult it.

use super::channel_policy::{self, BootChannels, Candidate, Site};
use crate::services::agent_protocol::RuntimeHandoffKind;
use poise::serenity_prelude::{Channel, ChannelType, GuildChannel};

mod channel_gate;
pub mod claude_thread;
pub mod intake_route;
#[cfg(unix)]
pub use channel_gate::peek_o_owns_tui_output_for_channel_quiet;
pub use channel_gate::{
    BodyClaim, BodySend, BodySite, BodyTransport, IdentityError, claim_then_send,
    claim_then_send_at, claim_then_send_held_at, legacy_sends_report, o_keeps_body,
    o_owns_tui_output_for_channel_reserving, peek_o_owns_tui_output_for_channel,
    peek_o_owns_tui_output_for_channel_tmux, resolve_process_thread, selects_process_parent,
};
pub use channel_gate::{CleanupReach, cleanup_reach};
#[cfg(all(test, unix))]
mod channel_lookup_tests;
#[cfg(any(test, feature = "test-support"))]
pub use channel_gate::{
    claims_judged, o_owns_tui_output_for_channel, o_owns_tui_output_for_channel_tmux,
};

pub fn with_boot_channels<R>(evaluate: impl FnOnce(Option<&BootChannels>) -> R) -> R {
    test_override::with_channels(evaluate)
}

pub fn requires_fresh_session(channel: Option<&str>, previous: Option<&str>) -> bool {
    with_boot_channels(|boot| {
        boot.is_some_and(|boot| boot.requires_fresh_session(channel, previous))
    })
}

pub fn boot_snapshot() -> Option<BootChannels> {
    with_boot_channels(|snapshot| snapshot.cloned())
}

/// Let Claude preserve predecessor evidence for channels reserved for first adoption.
#[cfg(unix)]
pub(super) fn install_first_claude_writer_end_policy() {
    use super::channel_policy::Adoption;

    crate::services::claude::tui_session_launch::first_writer_end::install_selection(|channel| {
        boot_snapshot()
            .and_then(|snapshot| snapshot.output_candidate(channel))
            .is_some_and(|candidate| {
                candidate.peek() == Adoption::Deferred && candidate.child_surface().is_none()
            })
    });
}

/// Each boot-snapshot channel with its boot kind and, where this node may host it, its adoption;
/// the writer host derives its channels from this, never from a reloaded config.
pub fn boot_ownership() -> Vec<(u64, Option<RuntimeHandoffKind>, Option<Candidate>)> {
    let evaluate = |snapshot: Option<&channel_policy::BootChannels>| {
        let Some(snapshot) = snapshot else {
            return Vec::new();
        };
        let judged = |channel: u64| {
            let kind = snapshot.kind(channel);
            let hosted = snapshot.hosts_output(channel);
            let blocked = snapshot
                .execution(channel)
                .is_some_and(|view| view.permit.is_err());
            // A retired or mid-transition child keeps its adoption and gets no writer.
            let candidate = snapshot
                .output_candidate(channel)
                .filter(|_| hosted && !blocked && !snapshot.child_dormant(channel));
            (channel, kind, candidate)
        };
        snapshot.output_channels().into_iter().map(judged).collect()
    };
    test_override::with_channels(evaluate)
}

/// The channels O owns with their boot kind.
fn owned_channels() -> Vec<(u64, RuntimeHandoffKind)> {
    test_override::with_channels(|snapshot| {
        let Some(snapshot) = snapshot else {
            return Vec::new();
        };
        let owned = |channel: u64| Some((channel, owned_in(snapshot, channel)?));
        let channels = snapshot.output_channels();
        channels.into_iter().filter_map(owned).collect()
    })
}

/// The boot kind of `channel` when O owns it; no other channel's adoption is read.
fn owned_kind(channel: u64) -> Option<RuntimeHandoffKind> {
    test_override::with_channels(|snapshot| owned_in(snapshot?, channel))
}

fn owned_in(snapshot: &BootChannels, channel: u64) -> Option<RuntimeHandoffKind> {
    let kind = snapshot.kind(channel);
    let child = snapshot.child(channel);
    if snapshot.execution(channel).is_some() {
        return kind;
    }
    let kept = matches!(&child, Some(Ok(_)))
        || snapshot
            .output_candidate(channel)
            .is_some_and(|candidate| candidate.peek().owned());
    kind.filter(|_| kept && snapshot.hosts_output(channel))
}

/// Whether the shared view knows `channel` as a child it cannot resolve: held, never Legacy's.
fn child_held(channel: u64) -> bool {
    test_override::with_channels(|snapshot| {
        snapshot.is_some_and(|snapshot| matches!(snapshot.child(channel), Some(Err(_))))
    })
}

/// Whether `channel` is a child whose store is retired or mid-transition: held until an input at
/// its placement or claim boundary supersedes the retirement.
fn child_dormant(channel: u64) -> bool {
    test_override::with_channels(|snapshot| snapshot.is_some_and(|s| s.child_dormant(channel)))
}

/// Whether the shared view knows `channel` as a thread child, resolved or not.
pub(crate) fn thread_child(channel: u64) -> bool {
    test_override::with_channels(|snapshot| snapshot.is_some_and(|s| s.child(channel).is_some()))
}

/// A checked Discord read of one channel: `Ok(None)` for a channel that is no guild channel,
/// and an error when the read itself failed. Each writer runtime installs its provider's client.
pub(crate) type ChannelLookup = std::sync::Arc<
    dyn Fn(u64) -> futures::future::BoxFuture<'static, Result<Option<GuildChannel>, String>>
        + Send
        + Sync,
>;

type ChannelLookups = std::collections::BTreeMap<String, ChannelLookup>;
static CHANNEL_LOOKUPS: std::sync::LazyLock<std::sync::Mutex<ChannelLookups>> =
    std::sync::LazyLock::new(Default::default);

pub fn install_channel_lookup(provider: &str, lookup: ChannelLookup) {
    // A restarted provider replaces its old client; other providers keep their own credentials.
    test_override::with_lookups(|lookups| {
        lookups.insert(provider.to_owned(), lookup);
    });
}

pub(super) fn channel_lookup(provider: &str) -> Option<ChannelLookup> {
    test_override::with_lookups(|lookups| lookups.get(provider).cloned())
}

/// Before an input is placed on a boot reservation, its parent is read once: a failed read holds
/// the input, and a channel that is no thread of an O parent stays Legacy's for good.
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
        false,
    )
    .map(|_| ())
}

/// Records the relationship Discord returned. `fresh` means no Legacy turn has run there.
/// Returns whether a pane writer candidate is available for the child.
pub fn record_thread_child(channel: &GuildChannel, fresh: bool) -> bool {
    test_override::with_channels(|snapshot| {
        record_read(snapshot, channel.id.get(), Ok(Some(channel)), fresh).unwrap_or(false)
    })
}

/// Records a channel read made with the caller's Discord client.
pub fn record_discord_channel_read(
    channel: u64,
    read: Result<&Channel, String>,
) -> Result<bool, String> {
    let read = read.and_then(|read| match read {
        Channel::Guild(guild) => Ok(Some(guild)),
        _ if read.id().get() == channel => Ok(None),
        _ => Err(format!(
            "Discord returned channel {} for {channel}",
            read.id()
        )),
    });
    test_override::with_channels(|snapshot| record_read(snapshot, channel, read, false))
}

/// As `record_thread_child` for a channel known by id, read through the checked lookup; only
/// when `hinted_parent`, which is no evidence, names a channel O selects.
pub(crate) async fn record_thread_child_by_id(
    channel: u64,
    hinted_parent: u64,
) -> Result<bool, String> {
    let provider = test_override::with_channels(|snapshot| {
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
    test_override::with_channels(|snapshot| {
        record_read(
            snapshot,
            channel,
            read.as_ref().map(Option::as_ref).map_err(Clone::clone),
            false,
        )
    })
    .map_err(|detail| format!("provider={provider}: {detail}"))
}

fn record_read(
    snapshot: Option<&BootChannels>,
    channel: u64,
    read: Result<Option<&GuildChannel>, String>,
    fresh: bool,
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
            ChannelType::PublicThread | ChannelType::PrivateThread | ChannelType::NewsThread => {
                VerifiedSurface::checked_parent(read)
                    .map(|parent| Some((read, parent)))
                    .ok_or_else(|| format!("Discord thread {channel} has no valid parent"))
            }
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
    let kind = snapshot.kind(parent);
    let surface = kind.and_then(|kind| VerifiedSurface::from_discord(read, kind));
    let hosted = snapshot.resolve_child(channel, parent, surface, fresh);
    #[cfg(unix)]
    if hosted && kind == Some(RuntimeHandoffKind::ClaudeTui) {
        crate::services::claude::tui_session_launch::install_thread_writer_policy(
            claude_thread::launch_policy,
            claude_thread::reserve_resume,
        );
    }
    Ok(hosted)
}

/// What thread_gc pins for `channel` before its row delete; none unless it is an active child.
pub(crate) fn child_retirement_ticket(channel: u64) -> Option<channel_policy::RetirementTicket> {
    test_override::with_channels(|snapshot| snapshot?.child_retirement_ticket(channel))
}

/// A claimed input row reached its child again; see `BootChannels::child_input_arrived`.
fn claimed_child_input(channel: u64) -> Result<(), String> {
    test_override::with_channels(|snapshot| {
        snapshot.map_or(Ok(()), |snapshot| snapshot.child_input_arrived(channel))
    })
}

/// Every known child that cannot be resolved; they carry no kind, so no provider may claim them.
fn held_children() -> Vec<u64> {
    test_override::with_channels(|snapshot| {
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

/// The boot turn selection while a selected Codex channel O owns has not confirmed turn mode.
pub fn codex_turn_awaited(channel: u64) -> Option<crate::services::tui_o::turn_mode::TurnConfig> {
    if owned_kind(channel) != Some(RuntimeHandoffKind::CodexTui)
        || super::turn_mode::transcript_turns(channel)
    {
        return None;
    }
    let turn = test_override::with_channels(|snapshot| snapshot.map(|s| s.turn().clone()));
    turn.filter(|turn| turn.selects(writer_policy_channel(channel)))
}

/// Whether the boot turn selection names `channel`, so a Codex input there may wait for turn mode.
pub fn turn_selected(channel: u64) -> bool {
    test_override::with_channels(|snapshot| {
        snapshot.is_some_and(|s| s.turn().selects(s.writer_policy_channel(channel)))
    })
}

/// The channel whose boot policy governs `channel`: a resolved thread child's parent, or itself.
pub fn writer_policy_channel(channel: u64) -> u64 {
    test_override::with_channels(|snapshot| {
        snapshot.map_or(channel, |s| s.writer_policy_channel(channel))
    })
}

/// The shared view's relation of `channel`: a held child stays unresolved, never its own parent.
pub(crate) fn relation(channel: u64) -> crate::services::session_host::surface_policy::Relation {
    use crate::services::session_host::surface_policy::Relation;
    test_override::with_channels(|snapshot| {
        snapshot.map_or(Relation::NotChild, |snapshot| snapshot.relation(channel))
    })
}

/// Installs the hold before spawning the provider, only for a fresh local Codex turn.
pub fn admit_codex_first(
    channel: u64,
    provider: &crate::services::provider::ProviderKind,
    session: Option<&str>,
    prompt: &str,
    token: &crate::services::provider::CancelToken,
    tmux: Option<&str>,
) -> Option<channel_policy::FirstAdmission> {
    use super::writer::binding::{BindingEvents, ChannelBindingLog};
    if *provider != crate::services::provider::ProviderKind::Codex || session.is_some() {
        return None;
    }
    token
        .with_live_admission(|| {
            test_override::with_channels(|boot| {
                let boot = boot.filter(|b| {
                    b.late_adopt_capable()
                        && b.site(channel) == &Site::Home
                        && b.kind(channel) == Some(RuntimeHandoffKind::CodexTui)
                })?;
                boot.output_candidate(channel)?.admit_first(
                    channel,
                    token.turn_nonce()?,
                    prompt,
                    tmux?,
                    || {
                        ChannelBindingLog::new(channel, super::shadow::ShadowProvider::Codex)
                            .binding_events_since(channel, 0)
                            .map(|events| events.last().map_or(0, |event| event.seq))
                    },
                )
            })
        })
        .flatten()
}

pub(crate) fn attach_codex_first(
    context: &crate::services::tui_prompt_dedupe::binding_context::BindingContext,
    prompt: &str,
    nonce: Option<&str>,
) {
    test_override::with_channels(|boot| {
        if let Some(candidate) = context
            .channel_id
            .and_then(|channel| boot?.output_candidate(channel))
        {
            candidate.attach_first_execution(context, prompt, nonce);
        }
    });
}

pub fn pause_codex_first(channel: u64) -> Option<channel_policy::FirstPause> {
    test_override::with_channels(|boot| {
        let boot = boot.filter(|b| b.kind(channel) == Some(RuntimeHandoffKind::CodexTui))?;
        Some(boot.output_candidate(channel)?.pause_first())
    })
}

pub fn invalidate_codex_first(channel: Option<u64>, nonce: Option<&str>, tmux: Option<&str>) {
    test_override::with_channels(|boot| {
        if let Some(boot) = boot {
            for id in boot.channels() {
                if channel.is_none_or(|channel| channel == *id)
                    && let Some(candidate) = boot.output_candidate(*id)
                {
                    candidate.invalidate_first(nonce, tmux);
                }
            }
        }
    });
}

pub async fn wait_codex_first(channel: u64, nonce: Option<&str>) {
    wait_codex_first_id(channel, nonce.map(channel_policy::first_nonce_id)).await;
}

async fn wait_codex_first_id(channel: u64, nonce: Option<[u8; 32]>) {
    let candidate = test_override::with_channels(|boot| boot?.output_candidate(channel));
    if let Some(candidate) = candidate {
        candidate.wait_first(nonce).await;
    }
}

/// Before a new placement: a non-home node holds a selected channel, and the home releases a
/// pending adoption so the placed Legacy turn never shares the channel with O.
fn claim_for_placement(
    provider: &str,
    channel: Option<u64>,
) -> Result<(), intake_route::PlacementHold> {
    use intake_route::PlacementHold;
    test_override::with_channels(|snapshot| {
        let Some(snapshot) = snapshot.filter(|s| !s.channels().is_empty()) else {
            return Ok(());
        };
        // An unparseable destination may be any selected channel.
        let child = channel.and_then(|channel| snapshot.child(channel));
        if channel.is_some_and(|channel| !snapshot.channels().contains(&channel)) && child.is_none()
        {
            return Ok(());
        }
        if let Some(remote) =
            channel.and_then(|channel| intake_route::remote_in(snapshot, provider, channel))
        {
            return Err(PlacementHold::Remote(remote));
        }
        // The input stales any older retirement ticket and supersedes a retired store.
        if let Some(channel) = channel.filter(|_| child.is_some()) {
            snapshot
                .child_input_arrived(channel)
                .map_err(PlacementHold::Blocked)?;
        }
        if let Some(channel) = channel
            && let Some(view) = snapshot.execution(channel)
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
        // A placement never releases a child's adoption to Legacy.
        if let Some(channel) = channel.filter(|_| child.is_none())
            && let Some(candidate) = snapshot.candidate(channel)
        {
            candidate.claim(channel);
        }
        Ok(())
    })
}

#[cfg(not(any(test, feature = "test-support")))]
mod test_override {
    use super::channel_policy::{self, BootChannels};

    pub(super) fn with_channels<R>(evaluate: impl FnOnce(Option<&BootChannels>) -> R) -> R {
        evaluate(channel_policy::boot())
    }

    pub(super) fn with_lookups<R>(evaluate: impl FnOnce(&mut super::ChannelLookups) -> R) -> R {
        evaluate(
            &mut super::CHANNEL_LOOKUPS
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }
}

/// Test builds (and `test-support` dependents) force the boot channel snapshot per thread or for a whole child process.
#[cfg(any(test, feature = "test-support"))]
pub mod test_override {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use std::path::Path;

    pub fn assert_first_open_send(report: &str, expected_file: &Path, expected_stage: &str) {
        let (_, open) = report
            .split_once("oldest_open=seq=1,origin=")
            .expect(report);
        let (location, stage) = open.split_once(",stage=").expect(report);
        let (stage, _) = stage.split_once(",open_secs=").expect(report);
        let source = location.rsplitn(3, ':').nth(2).expect(report);
        assert_eq!(Path::new(source), expected_file, "{report}");
        assert_eq!(stage, expected_stage, "{report}");
    }

    /// Keeps a tmux runtime binding registered until dropped, so a panicking test cannot leave it behind.
    pub struct TuiSessionGuard(String);

    pub fn bind_claude_tui_session(tmux_session: &str, output_path: &str) -> TuiSessionGuard {
        bind_tui_session(tmux_session, RuntimeHandoffKind::ClaudeTui, output_path)
    }

    /// Binds a tmux session as a Claude or Codex TUI until dropped.
    pub fn bind_tui_session(
        tmux_session: &str,
        runtime_kind: RuntimeHandoffKind,
        output_path: &str,
    ) -> TuiSessionGuard {
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
            tmux_session,
            crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                runtime_kind,
                output_path: output_path.to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: None,
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        TuiSessionGuard(tmux_session.to_string())
    }

    impl Drop for TuiSessionGuard {
        fn drop(&mut self) {
            crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&self.0);
        }
    }
    use crate::services::tui_o::channel_policy::{self, Adoption, BootChannels};
    use std::cell::RefCell;

    type Lookups = super::ChannelLookups;
    thread_local! {
        static LOOKUPS: RefCell<Option<Lookups>> = const { RefCell::new(None) };
    }

    pub fn channel_lookup_providers() -> Vec<String> {
        with_lookups(|lookups| lookups.keys().cloned().collect())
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

    pub(super) fn with_lookups<R>(read: impl FnOnce(&mut Lookups) -> R) -> R {
        LOOKUPS.with(|cell| {
            if let Some(lookups) = cell.borrow_mut().as_mut() {
                read(lookups)
            } else {
                read(
                    &mut super::CHANNEL_LOOKUPS
                        .lock()
                        .unwrap_or_else(|error| error.into_inner()),
                )
            }
        })
    }

    pub const CHANNELS_ENV: &str = "ADK_TEST_O_TUI_CHANNELS";
    thread_local! {
        static CHANNELS: RefCell<Option<BootChannels>> = const { RefCell::new(None) };
    }

    /// Set to a file path, every forced channel is a recorded thread child of its own selected
    /// parent instead, and each forced child is appended to that file.
    pub const AS_CHILD_ENV: &str = "ADK_TEST_O_TUI_AS_CHILD";

    /// Selected channels read as committed, as if each already had its store.
    fn snapshot(channels: &[(u64, RuntimeHandoffKind)]) -> BootChannels {
        match std::env::var_os(AS_CHILD_ENV) {
            Some(marks) => as_children(channels, std::path::Path::new(&marks)),
            None => unadopted(channels).adopted(Adoption::Committed),
        }
    }

    fn as_children(
        channels: &[(u64, RuntimeHandoffKind)],
        marks: &std::path::Path,
    ) -> BootChannels {
        use std::io::Write;
        let parent = |channel: u64| channel ^ (1 << 52);
        let parents: Vec<_> = channels
            .iter()
            .map(|&(id, kind)| (parent(id), kind))
            .collect();
        let boot = unadopted(&parents).adopted(Adoption::Committed);
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(marks)
            .unwrap();
        for &(channel, _) in channels {
            boot.record_child_fixture(&crate::services::tui_o::store::Initialized {
                initial_binding_seq: None,
                channel,
                sources: Vec::new(),
                initial_anchor: 0,
                build_digest: "fixture".into(),
                at: chrono::Utc::now(),
                policy_parent: Some(parent(channel)),
            });
            writeln!(file, "{channel} {}", parent(channel)).unwrap();
        }
        boot
    }

    /// Re-runs the funnel test at crate path `name` with its O channels as thread children.
    #[cfg(unix)]
    pub fn funnel_as_child(name: &str) {
        let marks = tempfile::NamedTempFile::new().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(AS_CHILD_ENV, marks.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(
            stdout.contains("1 passed; 0 failed; 0 ignored;"),
            "{stdout}"
        );
        let forced = std::fs::read_to_string(marks.path()).unwrap();
        assert!(
            !forced.trim().is_empty(),
            "{name} forced no O channel as a child"
        );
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

    pub struct ChannelsGuard {
        previous: Option<BootChannels>,
    }

    pub fn force_channels(channels: &[(u64, RuntimeHandoffKind)]) -> ChannelsGuard {
        force_snapshot(snapshot(channels))
    }

    /// Selected channels on the home with no store yet: each adoption starts pending.
    pub fn force_candidates(channels: &[(u64, RuntimeHandoffKind)]) -> ChannelsGuard {
        force_snapshot(unadopted(channels).adopted(Adoption::Pending))
    }

    /// Selected channels as a node other than the O home `home` sees them.
    pub fn force_foreign(channels: &[(u64, RuntimeHandoffKind)], home: &str) -> ChannelsGuard {
        force_snapshot(unadopted(channels).foreign(home))
    }

    /// Installs a booted snapshot, as `channel_policy::install` would leave it.
    pub fn force_boot(snapshot: BootChannels) -> ChannelsGuard {
        force_snapshot(snapshot)
    }

    /// This thread's forced channels for another thread, over the same candidate locks.
    pub fn shared_channels() -> impl FnOnce() -> ChannelsGuard + Send + 'static {
        let snapshot = CHANNELS.with(|cell| cell.borrow().clone());
        move || force_snapshot(snapshot.expect("channels are forced on this thread"))
    }

    fn force_snapshot(snapshot: BootChannels) -> ChannelsGuard {
        super::super::writer::host::install_fresh_start_checks();
        crate::services::session_host::surface_policy::install_relation(super::relation);
        #[cfg(unix)]
        super::install_first_claude_writer_end_policy();
        ChannelsGuard {
            previous: CHANNELS.with(|cell| cell.replace(Some(snapshot))),
        }
    }

    impl Drop for ChannelsGuard {
        fn drop(&mut self) {
            CHANNELS.with(|cell| cell.replace(self.previous.take()));
        }
    }

    pub fn with_channels<R>(evaluate: impl FnOnce(Option<&BootChannels>) -> R) -> R {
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
            // Uninstalled stays None as in production; fixtures that need the empty list set it.
            evaluate(channel_policy::boot())
        })
    }

    /// Re-runs `name` in a child whose whole process reads the empty writer list, for bodies that
    /// reach the gate from runtime worker threads; returns whether this is that child.
    pub fn in_empty_list_process(name: &str) -> bool {
        if std::env::var_os(CHANNELS_ENV).is_some() {
            return true;
        }
        let qualified = name.split_once("::").unwrap().1;
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", qualified, "--nocapture"])
            .env(CHANNELS_ENV, "[]")
            // Debug-build intake futures can exceed libtest's 2 MiB thread stack under CI codegen.
            .env("RUST_MIN_STACK", "8388608")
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

    // Registry-reset tests run concurrently, so binding-dependent fixtures use their own process.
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

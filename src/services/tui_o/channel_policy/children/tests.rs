use super::*;
use crate::services::tui_o::cutover::test_override;

fn config() -> crate::config::Config {
    serde_json::from_value(serde_json::json!({
        "server": {},
        "agents": [{"id":"a","name":"A","channels":{"claude":{"id":"42","runtime":"tui"},"codex":{"id":"44","runtime":"tui"}}}],
        "tui_o":{"writer":{"all_tui":false,"channels":[42,44]}}
    })).unwrap()
}

fn init(channel: u64, parent: Option<u64>) -> Initialized {
    serde_json::from_value(serde_json::json!({
        "channel":channel,"policy_parent":parent,"sources":[],"initial_anchor":100,
        "build_digest":"fixture","at":"2026-11-12T00:00:00Z"
    }))
    .unwrap()
}

fn store(root: &Path, init: &Initialized) {
    let channel = root.join("o_store").join(init.channel.to_string());
    std::fs::create_dir_all(&channel).unwrap();
    std::fs::write(channel.join("init"), serde_json::to_vec(init).unwrap()).unwrap();
}

fn thread(
    channel: u64,
    parent: u64,
) -> crate::services::session_host::surface_policy::VerifiedSurface {
    let channel = crate::domain::channel::ChannelInfo::thread_for_test(channel, parent);
    crate::services::session_host::surface_policy::VerifiedSurface::from_discord(
        &channel,
        RuntimeHandoffKind::ClaudeTui,
    )
    .unwrap()
}

fn legacy_owns(
    channel: u64,
    kind: RuntimeHandoffKind,
) -> Result<bool, crate::services::tui_o::cutover::IdentityError> {
    crate::services::tui_o::cutover::peek_o_owns_tui_output_for_channel(channel, Some(kind))
        .map(|owned| !owned)
}

#[test]
fn health_channel_ownership_matches_writer_boot_selection() {
    use crate::services::tui_o::cutover::{boot_ownership, boot_ownership_for};

    let config = config();
    let root = crate::config::TestRuntimeRootGuard::new();
    store(root.path(), &init(42, None));
    store(root.path(), &init(43, Some(42)));
    let boot = seeded_from_store(
        BootChannels::validate(&config).unwrap(),
        &config,
        Some(root.path()),
    )
    .unwrap();
    let _forced = test_override::force_boot(boot.clone());
    let check = |channel| {
        let row = boot_ownership().into_iter().find(|row| row.0 == channel);
        let state =
            |(id, kind, candidate): (u64, Option<RuntimeHandoffKind>, Option<Candidate>)| {
                (id, kind, candidate.map(|c| c.peek()))
            };
        let single = boot_ownership_for(channel).map(state);
        assert_eq!(single, row.map(state));
        single.map(|(_, _, adoption)| adoption)
    };

    assert_eq!(check(42), Some(Some(Adoption::Committed)));
    assert_eq!(check(43), Some(Some(Adoption::Committed)));
    boot.output_candidate(44).unwrap().release(44);
    assert_eq!(check(44), Some(Some(Adoption::Released)));
    assert_eq!(check(45), None);

    let ticket = boot.child_retirement_ticket(43).unwrap();
    assert!(boot.begin_child_retirement(&ticket));
    assert_eq!(boot.commit_child_retirement(&ticket), Ok(true));
    assert_eq!(check(43), Some(None));
    boot.install_execution(42, Some(Err("blocked".into())));
    assert_eq!(check(42), Some(None));
}

#[tokio::test]
async fn thread_children_gate_never_hands_an_unresolved_or_undecided_child_to_legacy() {
    use crate::domain::channel::ChannelInfo;
    use crate::services::tui_o::cutover::{self, IdentityError};
    use RuntimeHandoffKind::{ClaudeTui, CodexTui};
    let boot = BootChannels::validate(&config())
        .unwrap()
        .adopted(Adoption::Committed);
    for (channel, parent) in [(43, 42), (45, 42), (45, 44)] {
        boot.record_child_fixture(&init(channel, Some(parent)));
    }
    boot.reserve_boot_children(&[(46, 42), (48, 42), (49, 42)]);
    let _forced = test_override::force_boot(boot);
    let reserved = Err(IdentityError::ChildDeliveryHeld);
    for channel in [46, 48, 49] {
        assert_eq!(legacy_owns(channel, ClaudeTui), reserved);
    }
    assert!(cutover::record_discord_channel_read(46, Err("lookup failed".into())).is_err());
    assert_eq!(legacy_owns(46, ClaudeTui), reserved);
    assert_eq!(legacy_owns(45, ClaudeTui), Err(IdentityError::ChildHeld));
    assert!(matches!(
        legacy_owns(43, CodexTui),
        Err(IdentityError::KindMismatch { .. })
    ));
    assert!(!cutover::record_thread_child(
        &ChannelInfo::thread_for_test(49, 99)
    ));
    assert_eq!(legacy_owns(49, ClaudeTui), Ok(true));
    for channel in [47, 48] {
        let root = crate::config::TestRuntimeRootGuard::new();
        let child = ChannelInfo::thread_for_test(channel, 42);
        assert!(cutover::record_thread_child(&child));
        let output = || legacy_owns(channel, ClaudeTui);
        assert_eq!(output(), Err(IdentityError::ChildHeld));
        check_fresh_child_permit(channel, root.path());
        assert_eq!(output(), Err(IdentityError::ChildHeld));
    }
    assert_eq!(legacy_owns(43, ClaudeTui), Ok(false));
    assert_eq!(legacy_owns(42, ClaudeTui), Ok(false));

    let mut config = config();
    config.cluster.enabled = true;
    config.cluster.instance_id = Some("gateway".into());
    config.cluster.gateway_preferred_instance_id = Some("gateway".into());
    config.agents[0].o_home = Some("worker".into());
    let root = tempfile::tempdir().unwrap();
    let child = 8_734_005;
    store(root.path(), &init(child, Some(42)));
    let validated = BootChannels::validate(&config).unwrap();
    let foreign = seeded_from_store(validated, &config, Some(root.path())).unwrap();
    let halted = format!("tui_o:halted:{child}");
    assert!(!crate::services::tui_o::alarm::health_reasons().contains(&halted));
    foreign.install_execution(child, None);
    assert!(crate::services::tui_o::alarm::health_reasons().contains(&halted));
    assert!(foreign.resolve_child(45, 42, Some(thread(45, 42))));
    let forced = test_override::force_boot(foreign.clone());
    for id in [child, 45] {
        assert_eq!(foreign.writer_policy_channel(id), 42);
        assert_eq!(foreign.kind(id), Some(ClaudeTui));
        assert!(foreign.proactive_channels().contains(&id));
        assert!(!foreign.hosts_output(id));
        assert!(foreign.output_candidate(id).is_none());
        assert_eq!(legacy_owns(id, ClaudeTui), Err(IdentityError::ChildHeld));
    }
    drop(forced);
}

#[cfg(unix)]
fn check_fresh_child_permit(channel: u64, root: &Path) {
    use crate::config::session_hosts::force_for_test;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedObservation, HostedOwner, HostedState,
        test_support::{owner, record},
    };
    use crate::services::hosted_launch::{
        ChildLaunchPermit, ChildLaunchPlan, force_writer_accepts, o_store_for_test, o_writer_ready,
    };
    use crate::services::tui_o::cutover::claude_thread::launch_policy;
    let hosts = force_for_test(Some("test-node"), &[(42, "test-node"), (44, "test-node")]);
    let writer = force_writer_accepts(Some(true));
    let endpoint = crate::services::turn_host::launch_endpoint(
        crate::services::session_host::thread_host::reattach_route(channel)
            .unwrap()
            .endpoint,
    );
    let mut child = owner(&channel.to_string());
    child.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
    let issue = |owner: &HostedOwner, parent, read: &Result<Option<HostedObservation>, String>| {
        ChildLaunchPlan::issue(
            owner,
            &endpoint,
            parent,
            read,
            None,
            launch_policy,
            o_writer_ready,
        )
    };
    let (store, era) = o_store_for_test(root, &[42]);
    assert!(issue(&child, 42, &Ok(None)).is_err());
    store
        .open_channel(&era, 42)
        .unwrap()
        .unwrap()
        .set_binding_checkpoint(1)
        .unwrap();
    let eligible = |id, parent, execution, read: &Result<_, _>| {
        ChildLaunchPermit::eligible(id, parent, execution, read, launch_policy, o_writer_ready)
    };
    for read in [Ok(None), Ok(Some(HostedObservation::for_test(1, None)))] {
        assert!(eligible(channel, 42, true, &read));
        assert!(!eligible(channel, 42, false, &read));
        assert!(!eligible(channel, 44, true, &read));
        let plan = issue(&child, 42, &read).unwrap();
        assert_eq!(plan.check(&child, &endpoint), Ok(42));
    }
    for other in [43, 45, 46, 49] {
        assert!(
            !eligible(other, 42, true, &Ok(None)),
            "unexpected first launch for {other}"
        );
    }
    for (state, id) in [
        (HostedState::Pending, channel),
        (HostedState::Bound, 43),
        (HostedState::Retired, channel),
    ] {
        let mut prior = child.clone();
        prior.channel_id = id.to_string();
        let read = Ok(Some(HostedObservation::known_fixture(record(
            &prior, "first", state,
        ))));
        assert!(!eligible(channel, 42, true, &read));
        assert!(issue(&child, 42, &read).is_err());
    }
    let failed = Err("unreadable".into());
    assert!(!eligible(channel, 42, true, &failed));
    assert!(issue(&child, 42, &failed).is_err());
    assert!(issue(&child, 44, &Ok(None)).is_err());
    let mut codex = child.clone();
    codex.provider = "codex".into();
    assert!(issue(&codex, 42, &Ok(None)).is_err());
    let plan = issue(&child, 42, &Ok(None)).unwrap();
    let stopped = force_writer_accepts(Some(false));
    assert!(plan.check(&child, &endpoint).is_err());
    assert!(issue(&child, 42, &Ok(None)).is_err());
    drop((stopped, writer, hosts));
}

#[cfg(unix)]
#[test]
fn child_record_refresh_reads_replacements_and_errors_but_reuses_unchanged_metadata() {
    let root = tempfile::tempdir().unwrap();
    let channel = 43;
    let valid = init(channel, Some(42));
    store(root.path(), &valid);
    let boot = BootChannels::validate(&config()).unwrap();
    boot.children
        .record(&boot, &valid, Adoption::Committed, None);
    let refresh = || boot.children.refresh_records(&boot, Some(root.path()));
    let checked = || {
        boot.children.entries.lock().unwrap()[&channel]
            .record_stamp
            .as_ref()
            .map(|stamp| stamp.checked)
    };

    refresh();
    let earlier = checked().unwrap() - Duration::from_secs(1);
    let set_checked = |checked| {
        boot.children
            .entries
            .lock()
            .unwrap()
            .get_mut(&channel)
            .unwrap()
            .record_stamp
            .as_mut()
            .unwrap()
            .checked = checked;
    };
    set_checked(earlier);
    refresh();
    refresh();
    assert_eq!(checked(), Some(earlier));

    set_checked(earlier - RECORD_RECHECK);
    refresh();
    assert!(checked().unwrap() > earlier);

    let path = root.path().join("o_store/43/init");
    let replacement = path.with_extension("new");
    std::fs::write(&replacement, "{").unwrap();
    std::fs::rename(&replacement, &path).unwrap();
    refresh();
    assert!(matches!(boot.child(channel), Some(Err(ChildHeld))));
    assert_eq!(checked(), None);

    std::fs::remove_file(&path).unwrap();
    refresh();
    assert!(matches!(boot.child(channel), Some(Err(ChildHeld))));
    store(root.path(), &valid);
    refresh();
    let child = boot.child(channel).unwrap().unwrap();
    assert_eq!(child.parent, 42);
    assert_eq!(child.candidate.peek(), Adoption::Committed);
    assert!(checked().is_some());

    boot.record_non_thread(channel);
    refresh();
    assert_eq!(child.candidate.peek(), Adoption::Held);
}

#[test]
fn thread_children_retirement_yields_to_any_input_and_survives_only_as_a_readable_mark() {
    let config = config();
    let root = crate::config::TestRuntimeRootGuard::new();
    store(root.path(), &init(43, Some(42)));
    let boot = || {
        let validated = BootChannels::validate(&config).unwrap();
        seeded_from_store(validated, &config, Some(root.path())).unwrap()
    };
    let mark = root.path().join("o_store/43/child_lifecycle");
    let live = boot();
    let ticket = live.child_retirement_ticket(43).unwrap();
    assert!(live.begin_child_retirement(&ticket));
    assert!(live.child_dormant(43) && live.child_retirement_ticket(43).is_none());
    {
        use crate::services::tui_o::cutover::intake_route::{self, IntakeRoute};
        let _forced = test_override::force_boot(live.clone());
        let _ready = intake_route::test_probe::answer_with(|_| true);
        let observed = intake_route::route("claude", 43);
        assert!(matches!(observed, IntakeRoute::Hold(_)), "{observed:?}");
        let placed = intake_route::test_probe::route_for_placement("claude", 43);
        assert!(matches!(placed, IntakeRoute::Hold(_)), "{placed:?}");
    }
    assert_eq!(live.commit_child_retirement(&ticket), Ok(false));
    assert!(!live.child_dormant(43) && !mark.exists());
    assert!(!live.begin_child_retirement(&ticket));
    let ticket = live.child_retirement_ticket(43).unwrap();
    assert!(live.begin_child_retirement(&ticket));
    assert_eq!(live.commit_child_retirement(&ticket), Ok(true));
    assert!(live.child_dormant(43));
    assert!(!live.proactive_channels().contains(&43) && live.output_channels().contains(&43));
    assert!(
        matches!(live.child(43), Some(Ok(_))),
        "retired stays O's child"
    );
    let restarted = boot();
    assert!(restarted.child_dormant(43) && restarted.child_retirement_ticket(43).is_none());
    assert_eq!(restarted.child_input_arrived(43), Ok(()));
    assert!(!restarted.child_dormant(43));
    let read: serde_json::Value = serde_json::from_slice(&std::fs::read(&mark).unwrap()).unwrap();
    assert_eq!(
        read,
        serde_json::json!({"schema":1,"generation":2,"retired":false})
    );
    assert!(
        !restarted.begin_child_retirement(&ticket),
        "the old generation is refused"
    );
    for unreadable in [
        &b"{\"schema\":1,\"generation\":2,\"reti"[..],
        br#"{"schema":2,"generation":2,"retired":true}"#,
    ] {
        std::fs::write(&mark, unreadable).unwrap();
        assert!(!boot().child_dormant(43));
    }
    std::fs::remove_file(root.path().join("o_store/43/init")).unwrap();
    std::fs::remove_file(&mark).unwrap();
    let ticket = live.child_retirement_ticket(43);
    assert!(
        ticket.is_none(),
        "the live view still holds the retired entry"
    );
    let fresh = restarted.child_retirement_ticket(43).unwrap();
    assert!(restarted.begin_child_retirement(&fresh));
    assert!(restarted.commit_child_retirement(&fresh).is_err());
    assert!(!restarted.child_dormant(43) && !mark.exists());
}

fn store_at(root: &Path) -> OStore {
    use crate::services::tui_o::store::StoreConfig;
    OStore::open_if_enabled(&StoreConfig { enabled: true }, root)
        .unwrap()
        .unwrap()
}

fn first_init(store: &OStore, channel: u64, host: &Candidate) -> Result<(), String> {
    use crate::services::tui_o::writer::activation::{ActivationFacts, activate_with};
    let facts = Ok(ActivationFacts::default());
    activate_with(store, channel, facts, host, || Ok(Vec::new()))
}

#[test]
fn provider_switch_isolates_only_conflicting_writer_store() {
    use crate::services::tui_o::alarm::health_reasons;
    use crate::services::tui_o::store::{INIT_FILE, LEDGER_FILE, STORE_DIR_NAME};

    const PEER_PANE: u64 = 44;
    const PEER_AGY: u64 = 45;

    for (channel, starts_with_agy) in [(8_654_001_u64, false), (8_654_002, true)] {
        let root = tempfile::tempdir().unwrap();
        let disk = store_at(root.path());
        let boot = |provider: &str| {
            let config = serde_json::from_value(serde_json::json!({
                "server": {},
                "agents": [
                    {"id":"switch","name":"Switch","channels":{
                        provider: {"id":channel.to_string(),"runtime":"tui"}}},
                    {"id":"peer","name":"Peer","channels":{
                        "codex":{"id":PEER_PANE.to_string(),"runtime":"tui"},
                        "agy":{"id":PEER_AGY.to_string()}}}
                ],
                "tui_o":{"writer":{"channels":[channel,PEER_PANE,PEER_AGY]}}
            }))
            .unwrap();
            let configured = BootChannels::validate(&config).unwrap();
            let boot = seeded_from_store(configured.clone(), &config, Some(root.path()))
                .unwrap_or_else(|error| panic!("{provider} boot for {channel}: {error:#}"));
            boot.refuse_explicit_off(&config).unwrap();
            assert_eq!(boot, configured, "boot must keep the configured selection");
            boot
        };
        let activate = |boot: &BootChannels, id| {
            let candidate = boot.output_candidate(id).unwrap();
            first_init(&disk, id, &candidate).unwrap();
            assert_eq!(candidate.peek(), Adoption::Committed);
        };
        let dir = root.path().join(STORE_DIR_NAME).join(channel.to_string());
        let read_bytes = |paths: &[std::path::PathBuf]| {
            paths
                .iter()
                .map(|path| std::fs::read(path).unwrap())
                .collect::<Vec<_>>()
        };
        if starts_with_agy {
            let agy = boot("agy");
            assert!(agy.agy_target(channel).is_some());
            assert!(agy.output_candidate(channel).is_none());
        }

        let claude = boot("claude");
        assert!(claude.agy_target(channel).is_none());
        activate(&claude, channel);
        let child = channel + 100;
        assert!(claude.resolve_child(child, channel, Some(thread(child, channel))));
        activate(&claude, child);
        let pane_files = [dir.join(INIT_FILE), dir.join(LEDGER_FILE)];
        let pane_bytes = read_bytes(&pane_files);

        let agy = boot("agy");
        assert!(agy.agy_target(PEER_AGY).is_some());
        assert!(agy.agy_target(channel).is_some());
        assert!(!agy.output_channels().contains(&channel));
        assert!(agy.output_candidate(channel).is_none());
        assert!(agy.output_candidate(child).is_none());
        let agy_thread =
            crate::domain::channel::ChannelInfo::thread_for_test(channel + 200, channel);
        assert!(agy.record_agy_thread(&agy_thread));
        assert_eq!(
            agy.agy_target(channel + 200).unwrap().logical_channel(),
            channel
        );
        activate(&agy, PEER_PANE);
        assert!(!health_reasons().contains(&format!("tui_o:provider_conflict:{channel}")));
        assert_eq!(read_bytes(&pane_files), pane_bytes);

        let claude = boot("claude");
        for id in [channel, child, PEER_PANE] {
            assert_eq!(
                claude.output_candidate(id).unwrap().peek(),
                Adoption::Committed
            );
        }
        assert_eq!(read_bytes(&pane_files), pane_bytes);
    }
}

#[tokio::test(start_paused = true)]
async fn thread_child_refused_first_init_is_held_visibly_and_never_handed_to_legacy() {
    const CHILD: u64 = 4_803;
    let boot = BootChannels::validate(&config())
        .unwrap()
        .adopted(Adoption::Committed);
    let wrong = crate::domain::channel::ChannelInfo::thread_for_test(CHILD, 42);
    let wrong = crate::services::session_host::surface_policy::VerifiedSurface::from_discord(
        &wrong,
        RuntimeHandoffKind::CodexTui,
    )
    .unwrap();
    boot.children.entries.lock().unwrap().insert(
        CHILD,
        ChildEntry {
            parent: Some(42),
            kind: Some(RuntimeHandoffKind::ClaudeTui),
            candidate: Some(Candidate::reserved_late()),
            held: false,
            conflict: false,
            boot_discovered: true,
            surface: Some(wrong),
            ..ChildEntry::default()
        },
    );
    let root = tempfile::tempdir().unwrap();
    let store = store_at(root.path());
    let host = boot.output_candidate(CHILD).unwrap();
    let refused = first_init(&store, CHILD, &host).unwrap_err();
    assert!(
        refused.contains("child output requires verified surface and complete activation"),
        "{refused}"
    );
    assert!(!store.has_channel_dir(CHILD));
    assert!(!root.path().join("o_store/thread_children.floor").exists());
    assert_eq!(host.peek(), Adoption::Released);
    let _forced = test_override::force_boot(boot.clone());
    assert!(
        !crate::services::tui_o::cutover::boot_ownership_for(CHILD)
            .is_some_and(|(_, _, candidate)| candidate.is_some())
    );
    assert_eq!(
        legacy_owns(CHILD, RuntimeHandoffKind::ClaudeTui),
        Err(crate::services::tui_o::cutover::IdentityError::ChildHeld)
    );
    let halted = format!("tui_o:halted:{CHILD}");
    assert!(!crate::services::tui_o::alarm::health_reasons().contains(&halted));
    tokio::time::advance(Duration::from_secs(5)).await;
    tokio::task::yield_now().await;
    assert!(crate::services::tui_o::alarm::health_reasons().contains(&halted));
}

#[tokio::test]
async fn another_ai_permit_opens_the_child_without_a_local_writer() {
    use crate::services::tui_o::{cutover, ownership::execution};
    let boot = BootChannels::validate(&config()).unwrap().foreign("mac-a");
    assert!(boot.resolve_child(43, 42, Some(thread(43, 42))));
    let _forced = test_override::force_boot(boot.clone());
    let owned = || cutover::boot_ownership_for(43).is_some_and(|(_, _, writer)| writer.is_some());
    assert!(matches!(boot.child(43), Some(Err(ChildHeld))));

    let refused = execution::ReadError::temporary("owner unread");
    boot.observe_for("antigravity", 43, Err(refused));
    assert!(matches!(boot.child(43), Some(Err(ChildHeld))));
    let permit = |provider| execution::tests::fresh_permit(provider, 43, "mac-b");
    boot.observe_for("antigravity", 44, Ok(Some(permit("antigravity"))));
    assert!(matches!(boot.child(43), Some(Err(ChildHeld))));

    boot.observe_for("antigravity", 43, Ok(Some(permit("antigravity"))));
    assert!(matches!(boot.child(43), Some(Ok(_))));
    assert!(boot.execution_for(43, "claude").is_none());
    assert!(!owned(), "an agy permit must not start a Claude writer");
    boot.observe_for("claude", 43, Ok(Some(permit("claude"))));
    assert!(owned());
}

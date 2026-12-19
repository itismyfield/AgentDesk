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
    let channel = serde_json::from_value(serde_json::json!({
        "id": channel.to_string(), "parent_id": parent.to_string(), "type": 11, "name": "fixture"
    }))
    .unwrap();
    crate::services::session_host::surface_policy::VerifiedSurface::from_discord(
        &channel,
        RuntimeHandoffKind::ClaudeTui,
    )
    .unwrap()
}

fn unresolved(boot: &BootChannels, channel: u64, boot_discovered: bool) {
    boot.children.entries.lock().unwrap().insert(
        channel,
        ChildEntry {
            parent: None,
            kind: None,
            candidate: None,
            held: true,
            conflict: false,
            lookup_failed: false,
            checked_non_thread: false,
            record_unreadable: false,
            record_stamp: None,
            boot_discovered,
            surface: None,
            life: Default::default(),
        },
    );
}

/// Whether Legacy sent a body offered for `channel` at a census body site.
async fn legacy_sent(
    channel: u64,
    kind: RuntimeHandoffKind,
) -> Result<bool, crate::services::tui_o::cutover::IdentityError> {
    use crate::services::tui_o::cutover::{BodyClaim, BodySend, BodySite, claim_then_send_at};
    let claim = Some(BodyClaim::new(channel, Some(kind)));
    let sent = claim_then_send_at(BodySite::BridgeTerminal, claim, || async {}).await?;
    Ok(matches!(sent, BodySend::Sent(())))
}

#[tokio::test]
async fn thread_children_gate_never_hands_an_unresolved_or_undecided_child_to_legacy() {
    use crate::services::tui_o::cutover::IdentityError;
    use RuntimeHandoffKind::{ClaudeTui, CodexTui};
    let boot = BootChannels::validate(&config())
        .unwrap()
        .adopted(Adoption::Committed);
    boot.children
        .record(&boot, &init(43, Some(42)), Adoption::Committed, None);
    boot.children
        .record(&boot, &init(45, Some(42)), Adoption::Committed, None);
    boot.children
        .record(&boot, &init(45, Some(44)), Adoption::Committed, None);
    for (channel, boot_discovered) in [(46, true), (47, false), (48, true), (49, true)] {
        unresolved(&boot, channel, boot_discovered);
    }
    let _forced = test_override::force_boot(boot.clone());
    assert_eq!(
        legacy_sent(46, ClaudeTui).await,
        Err(IdentityError::ChildHeld)
    );
    boot.children
        .resolve_legacy(&boot, |channel| match channel {
            46 => Err(()),
            49 => Ok(thread(49, 99)),
            channel => Ok(thread(channel, 42)),
        });
    // Unresolved and conflicting children are held; a kind other than the parent's is refused.
    assert_eq!(
        legacy_sent(46, ClaudeTui).await,
        Err(IdentityError::ChildHeld)
    );
    assert_eq!(
        legacy_sent(45, ClaudeTui).await,
        Err(IdentityError::ChildHeld)
    );
    assert!(matches!(
        legacy_sent(43, CodexTui).await,
        Err(IdentityError::KindMismatch { .. })
    ));
    // An undecided adoption is held as it is: the claim does not release it to Legacy.
    let undecided = boot.child(47).unwrap().unwrap().candidate;
    assert_eq!(
        legacy_sent(47, ClaudeTui).await,
        Err(IdentityError::ChildHeld)
    );
    assert_eq!(undecided.peek(), Adoption::Pending);
    let late = boot.child(48).unwrap().unwrap().candidate;
    assert!(matches!(
        legacy_sent(48, ClaudeTui).await,
        Err(IdentityError::ChildHeld | IdentityError::ChildDeliveryHeld)
    ));
    assert_eq!((late.peek(), late.sends()), (Adoption::Deferred, (0, 0)));
    #[cfg(unix)]
    check_fresh_child_permit();
    // A thread whose parent O does not select stays an ordinary Legacy channel.
    assert!(boot.child(49).is_none());
    assert_eq!(legacy_sent(49, ClaudeTui).await, Ok(true));
    // The parent and the sibling keep their own state throughout.
    assert_eq!(legacy_sent(43, ClaudeTui).await, Ok(false));
    assert_eq!(boot.candidate(42).unwrap().peek(), Adoption::Committed);
    assert_eq!(boot.candidate(42).unwrap().sends(), (0, 0));

    let mut config = config();
    config.cluster.enabled = true;
    config.cluster.instance_id = Some("gateway".into());
    config.cluster.gateway_preferred_instance_id = Some("gateway".into());
    config.agents[0].o_home = Some("worker".into());
    let root = tempfile::tempdir().unwrap();
    store(root.path(), &init(43, Some(42)));
    let validated = BootChannels::validate(&config).unwrap();
    let foreign = seeded_from_store(validated, &config, Some(root.path())).unwrap();
    assert!(foreign.foreign_stores.contains(&43));
    assert!(foreign.resolve_child(45, 42, Some(thread(45, 42)), true));
    let forced = test_override::force_boot(foreign.clone());
    for id in [43, 45] {
        assert_eq!(foreign.writer_policy_channel(id), 42);
        assert_eq!(foreign.kind(id), Some(ClaudeTui));
        assert!(foreign.proactive_channels().contains(&id));
        assert!(!foreign.hosts_output(id));
        assert!(foreign.output_candidate(id).is_none());
        assert_eq!(
            legacy_sent(id, ClaudeTui).await,
            Err(IdentityError::ChildHeld)
        );
    }
    drop(forced);
}

#[cfg(unix)]
fn check_fresh_child_permit() {
    use crate::config::session_hosts::force_for_test;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedObservation, HostedOwner, HostedState,
        test_support::{owner, record},
    };
    use crate::services::herdr_launch::{
        ChildLaunchPermit, ChildLaunchPlan, force_writer_accepts, o_store_for_test,
    };
    use crate::services::session_host::surface_policy::force_relation_for_test;
    use crate::services::tui_o::cutover::claude_thread::launch_policy;
    let root = crate::config::TestRuntimeRootGuard::new();
    let hosts = force_for_test(Some("test-node"), &[(42, "test-node"), (44, "test-node")]);
    let relation = force_relation_for_test(48, Relation::Child { parent: 42 });
    let writer = force_writer_accepts(Some(true));
    let endpoint = crate::services::turn_host::launch_endpoint(
        crate::services::session_host::thread_host::reattach_route(42)
            .unwrap()
            .endpoint,
    );
    let mut child = owner("48");
    child.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
    let issue = |owner: &HostedOwner, parent, read: &Result<Option<HostedObservation>, String>| {
        ChildLaunchPlan::issue(
            owner,
            &endpoint,
            parent,
            read,
            None,
            launch_policy,
            crate::services::herdr_launch::o_writer_ready,
        )
    };
    let (store, era) = o_store_for_test(root.path(), &[42]);
    assert!(issue(&child, 42, &Ok(None)).is_err());
    store
        .open_channel(&era, 42)
        .unwrap()
        .unwrap()
        .set_binding_checkpoint(1)
        .unwrap();
    for read in [Ok(None), Ok(Some(HostedObservation::for_test(1, None)))] {
        assert!(ChildLaunchPermit::eligible(
            48,
            42,
            true,
            &read,
            launch_policy,
            crate::services::herdr_launch::o_writer_ready
        ));
        assert!(!ChildLaunchPermit::eligible(
            48,
            42,
            false,
            &read,
            launch_policy,
            crate::services::herdr_launch::o_writer_ready
        ));
        assert!(!ChildLaunchPermit::eligible(
            48,
            44,
            true,
            &read,
            launch_policy,
            crate::services::herdr_launch::o_writer_ready
        ));
        let plan = issue(&child, 42, &read).unwrap();
        assert_eq!(plan.check(&child, &endpoint), Ok(42));
    }
    for other in [43, 45, 46, 47] {
        assert!(!ChildLaunchPermit::eligible(
            other,
            42,
            true,
            &Ok(None),
            launch_policy,
            crate::services::herdr_launch::o_writer_ready
        ));
    }
    for (state, id) in [
        (HostedState::Pending, "48"),
        (HostedState::Bound, "43"),
        (HostedState::Retired, "48"),
    ] {
        let mut prior = child.clone();
        prior.channel_id = id.into();
        let read = Ok(Some(HostedObservation::known_fixture(record(
            &prior, "first", state,
        ))));
        assert!(!ChildLaunchPermit::eligible(
            48,
            42,
            true,
            &read,
            launch_policy,
            crate::services::herdr_launch::o_writer_ready
        ));
        assert!(issue(&child, 42, &read).is_err());
    }
    let failed = Err("unreadable".into());
    assert!(!ChildLaunchPermit::eligible(
        48,
        42,
        true,
        &failed,
        launch_policy,
        crate::services::herdr_launch::o_writer_ready
    ));
    assert!(issue(&child, 42, &failed).is_err());
    assert!(issue(&child, 44, &Ok(None)).is_err());
    let mut codex = child.clone();
    codex.provider = "codex".into();
    assert!(issue(&codex, 42, &Ok(None)).is_err());
    let plan = issue(&child, 42, &Ok(None)).unwrap();
    let stopped = force_writer_accepts(Some(false));
    assert!(plan.check(&child, &endpoint).is_err());
    assert!(issue(&child, 42, &Ok(None)).is_err());
    drop((stopped, writer, relation, hosts));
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
    // An input in the middle of the transition is held, and the retirement gives way to it.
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
    // The ticket of an older input epoch takes nothing.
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
    // A restart keeps the retirement; the next input supersedes it under a new generation.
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
    // A mark that cannot be read whole, or of a later schema, never retires the child.
    for unreadable in [
        &b"{\"schema\":1,\"generation\":2,\"reti"[..],
        br#"{"schema":2,"generation":2,"retired":true}"#,
    ] {
        std::fs::write(&mark, unreadable).unwrap();
        assert!(!boot().child_dormant(43));
    }
    // A child without a readable init takes no mark at all.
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
    activate_with(store, channel, facts, || Ok(false), host, || Ok(Vec::new()))
}

#[test]
fn provider_switch_isolates_only_conflicting_writer_store() {
    use crate::services::tui_o::alarm::health_reasons;
    use crate::services::tui_o::store::agy_spool::{AgyReservation, AgySpool, CHECKPOINT, SEGMENT};
    use crate::services::tui_o::store::{INIT_FILE, LEDGER_FILE, STORE_DIR_NAME};

    const PEER_PANE: u64 = 44;
    const PEER_AGY: u64 = 45;
    const MESSAGE: u64 = 61;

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
        let spool_dir = dir.join(format!("agy/v1/{MESSAGE}"));
        let spool_files = [spool_dir.join(SEGMENT), spool_dir.join(CHECKPOINT)];
        let spool_bytes = starts_with_agy.then(|| {
            let agy = boot("agy");
            assert!(agy.agy_target(channel).is_some());
            assert!(agy.output_candidate(channel).is_none());
            let mut spool = AgySpool::reserve(
                root.path(),
                AgyReservation {
                    destination: channel,
                    logical_channel: channel,
                    message: MESSAGE,
                    nonce: uuid::Uuid::new_v4(),
                    session_key: "provider-switch",
                    writer_generation: std::num::NonZeroU64::MIN,
                    resume: None,
                },
            )
            .unwrap();
            spool.delta("recorded before switching to a pane").unwrap();
            read_bytes(&spool_files)
        });

        let claude = boot("claude");
        assert!(claude.agy_target(channel).is_none());
        activate(&claude, channel);
        let child = channel + 100;
        assert!(claude.resolve_child(child, channel, Some(thread(child, channel)), true));
        activate(&claude, child);
        let pane_files = [dir.join(INIT_FILE), dir.join(LEDGER_FILE)];
        let pane_bytes = read_bytes(&pane_files);

        let agy = boot("agy");
        assert!(agy.agy_target(PEER_AGY).is_some());
        assert!(agy.agy_target(channel).is_none());
        assert!(!agy.output_channels().contains(&channel));
        assert!(agy.output_candidate(channel).is_none());
        assert!(agy.output_candidate(child).is_none());
        let agy_thread = serde_json::from_value(serde_json::json!({
            "id": (channel + 200).to_string(), "parent_id": channel.to_string(),
            "type": 11, "name": "fixture"
        }))
        .unwrap();
        assert!(!agy.record_agy_thread(&agy_thread));
        assert!(agy.agy_target(channel + 200).is_none());
        activate(&agy, PEER_PANE);
        assert!(health_reasons().contains(&format!("tui_o:provider_conflict:{channel}")));
        assert_eq!(read_bytes(&pane_files), pane_bytes);

        let claude = boot("claude");
        for id in [channel, child, PEER_PANE] {
            assert_eq!(
                claude.output_candidate(id).unwrap().peek(),
                Adoption::Committed
            );
        }
        assert_eq!(read_bytes(&pane_files), pane_bytes);
        if let Some(bytes) = spool_bytes {
            assert_eq!(read_bytes(&spool_files), bytes);
        }
    }
}

#[tokio::test]
async fn thread_child_refused_first_init_is_held_visibly_and_never_handed_to_legacy() {
    const CHILD: u64 = 4_803;
    let boot = BootChannels::validate(&config())
        .unwrap()
        .adopted(Adoption::Committed);
    // A relationship whose kind is not the parent's: the store refuses the child's init.
    let wrong = serde_json::from_value(serde_json::json!({
        "id": CHILD.to_string(), "parent_id": "42", "type": 11, "name": "fixture"
    }))
    .unwrap();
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
            lookup_failed: false,
            checked_non_thread: false,
            record_unreadable: false,
            record_stamp: None,
            boot_discovered: true,
            surface: Some(wrong),
            life: Default::default(),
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
    assert_eq!(
        legacy_sent(CHILD, RuntimeHandoffKind::ClaudeTui).await,
        Err(crate::services::tui_o::cutover::IdentityError::ChildHeld)
    );
    let halted = format!("tui_o:halted:{CHILD}");
    assert!(crate::services::tui_o::alarm::health_reasons().contains(&halted));
}

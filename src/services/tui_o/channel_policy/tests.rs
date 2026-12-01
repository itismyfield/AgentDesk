#![cfg(unix)]

use super::*;

#[test]
fn ownership_uses_flag_membership_and_tui_kind_together() {
    let channels = BTreeSet::from([41]);
    for (channel, selected) in [(41, true), (42, false)] {
        for (kind, tui) in [
            (Some(RuntimeHandoffKind::ClaudeTui), true),
            (Some(RuntimeHandoffKind::CodexTui), true),
            (Some(RuntimeHandoffKind::LegacyTmuxWrapper), false),
            (Some(RuntimeHandoffKind::ProcessBackend), false),
            (None, false),
        ] {
            assert_eq!(owns_output(&channels, channel, kind), selected && tui);
            assert!(!owns_output(&BTreeSet::new(), channel, kind));
        }
    }
}

#[test]
fn boot_membership_survives_reload_until_restart() {
    const CHILD: &str = "ADK_TEST_WRITER_BOOT_SNAPSHOT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "services::tui_o::channel_policy::tests::boot_membership_survives_reload_until_restart", "--nocapture"])
            .env(CHILD, "1")
            .env("AGENTDESK_ROOT_DIR", tempfile::tempdir().unwrap().path())
            .output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // A filter that matches nothing also exits 0; require the child to have run this test.
        assert!(stdout.contains("1 passed; 0 failed; 0 ignored"), "{stdout}");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("agentdesk.yaml");
    // A TUI binding the list leaves out refuses the boot, so 42 is a TUI only while listed.
    let write = |channels: &str| {
        let codex = if channels.contains("42") {
            "tui"
        } else {
            "pipe"
        };
        std::fs::write(&path, format!(
            "server: {{}}\nagents:\n  - id: fixture\n    name: Fixture\n    channels:\n      claude: {{id: '41', runtime: tui}}\n      codex: {{id: '42', runtime: {codex}}}\ntui_o:\n  writer:\n    channels: {channels}\n"
        )).unwrap();
    };
    write("[41]");
    let original = crate::config::load_from_path(&path).unwrap();
    install(&original).unwrap();
    crate::config_live_reload::install(original);
    write("[42]");
    for _ in 0..2 {
        let outcome = crate::config_live_reload::reload_from_path(&path);
        assert!(
            matches!(outcome, crate::config_live_reload::ReloadOutcome::Applied { restart_required } if restart_required.contains(&"tui_o.writer.channels"))
        );
        let snapshot = boot().unwrap();
        assert!(owns_output(
            snapshot.channels(),
            41,
            Some(RuntimeHandoffKind::ClaudeTui)
        ));
        assert!(!owns_output(
            snapshot.channels(),
            42,
            Some(RuntimeHandoffKind::CodexTui)
        ));
    }
    assert!(install(&crate::config::load_from_path(&path).unwrap()).is_err());
    write("[41]");
    assert!(
        matches!(crate::config_live_reload::reload_from_path(&path), crate::config_live_reload::ReloadOutcome::Applied { restart_required } if !restart_required.contains(&"tui_o.writer.channels"))
    );
    write("[0]");
    assert!(matches!(
        crate::config_live_reload::reload_from_path(&path),
        crate::config_live_reload::ReloadOutcome::Rejected { .. }
    ));
    assert!(owns_output(
        boot().unwrap().channels(),
        41,
        Some(RuntimeHandoffKind::ClaudeTui)
    ));
}

fn writer_config(channels: &[u64], cluster: serde_json::Value) -> Config {
    serde_json::from_value(serde_json::json!({
        "server": {}, "cluster": cluster, "tui_o": {"writer": {"channels": channels, "all_tui": false}},
        "agents": [{"id": "w", "name": "W", "channels": {"claude": {"id": "41", "runtime": "tui"}}}],
    }))
    .unwrap()
}

#[test]
fn readers_s1b_boot_equality_includes_normalized_dormant_membership() {
    let config = |dormant: serde_json::Value| {
        let mut value = serde_json::to_value(writer_config(&[41], serde_json::json!({}))).unwrap();
        value["tui_o"]["writer"]["dormant_channels"] = dormant;
        serde_json::from_value::<Config>(value).unwrap()
    };
    let off = BootChannels::validate(&config(serde_json::json!([]))).unwrap();
    let on = BootChannels::validate(&config(serde_json::json!([41]))).unwrap();
    let duplicate = BootChannels::validate(&config(serde_json::json!([41, 41]))).unwrap();
    assert_eq!(
        off.selected(),
        on.selected(),
        "dormancy grants no ownership"
    );
    assert_ne!(off, on, "a dormant policy change requires a fresh BOOT");
    assert_eq!(
        on, duplicate,
        "repeated IDs do not change the installed policy"
    );
}

#[test]
fn readers_s1b_boot_dormant_selection_requires_install_restart() {
    const CHILD: &str = "ADK_TEST_READERS_S1B_INSTALL_CHILD";
    let Some(initial) = std::env::var_os(CHILD) else {
        for initial in ["off", "on"] {
            let root = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "services::tui_o::channel_policy::tests::readers_s1b_boot_dormant_selection_requires_install_restart",
                    "--nocapture",
                ])
                .env(CHILD, initial)
                .env("AGENTDESK_ROOT_DIR", root.path())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "{initial}: {stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(stdout.contains("1 passed; 0 failed; 0 ignored"), "{stdout}");
        }
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("agentdesk.yaml");
    let write = |on: bool| {
        let dormant = if on { "[41]" } else { "[]" };
        std::fs::write(
            &path,
            format!(
                "server: {{}}\nagents:\n  - id: fixture\n    name: Fixture\n    channels:\n      claude: {{id: '41', runtime: tui}}\ntui_o:\n  writer:\n    channels: [41]\n    dormant_channels: {dormant}\n"
            ),
        )
        .unwrap();
        crate::config::load_from_path(&path).unwrap()
    };
    let on = initial == "on";
    let original = write(on);
    install(&original).unwrap();
    let installed = BootChannels::validate(&original).unwrap();
    let candidate = write(!on);
    assert!(
        install(&candidate).is_err(),
        "an opposite dormant setting cannot replace installed BOOT"
    );
    assert_eq!(boot().unwrap(), &installed);
    install(&write(on)).expect("returning to installed policy requires no restart");
    assert_eq!(boot().unwrap(), &installed);
}

#[test]
fn only_an_enabled_home_with_a_list_reads_the_store_and_adopts() {
    use serde_json::json;
    type Stored = std::io::Result<BTreeMap<u64, Adoption>>;
    let untouched = |_: &BTreeSet<u64>, _: bool| -> Stored { panic!("store read") };
    let found = |_: &BTreeSet<u64>, _: bool| Ok(BTreeMap::from([(41, Adoption::Committed)]));
    let off = json!({});
    let boot =
        |channels: &[u64], cluster| BootChannels::validate(&writer_config(channels, cluster));
    fn seed(
        boot: Result<BootChannels>,
        stored: impl FnOnce(&BTreeSet<u64>, bool) -> Stored,
    ) -> BootChannels {
        let config = writer_config(&[41], serde_json::json!({}));
        boot.unwrap().seeded(&config, stored).unwrap()
    }
    let seeded = seed(boot(&[], off.clone()), untouched);
    assert!(seeded.candidate(41).is_none(), "empty list");
    let seeded = seed(boot(&[41], off), found);
    assert_eq!(
        seeded.candidate(41).map(Candidate::peek),
        Some(Adoption::Committed)
    );

    let home = json!({"enabled": true, "instance_id": "a", "gateway_preferred_instance_id": "a"});
    let home = boot(&[41], home).unwrap();
    assert_eq!(
        (home.site(), home.configured_id()),
        (&Site::Home, Some("a"))
    );
    let foreign =
        json!({"enabled": true, "instance_id": "b", "gateway_preferred_instance_id": "a"});
    let foreign = boot(&[41], foreign).unwrap();
    assert_eq!(foreign.site(), &Site::Foreign { home: "a".into() });
    assert!(
        seed(Ok(foreign), found).candidate(41).is_none(),
        "a non-home node adopts nothing"
    );
    for unnamed in [
        json!({"enabled": true, "instance_id": "a"}),
        json!({"enabled": true, "gateway_preferred_instance_id": "a"}),
    ] {
        assert!(boot(&[41], unnamed.clone()).is_err(), "{unnamed}");
        assert!(boot(&[], unnamed).is_ok(), "no list needs no home");
    }
}

#[test]
fn a_selected_channel_starts_committed_only_over_a_readable_init() {
    use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};
    let root = tempfile::tempdir().unwrap();
    let channels = BTreeSet::from([1, 2, 3, 4, 5]);
    let all = |state| {
        channels
            .iter()
            .map(|&c| (c, state))
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(
        adoption::stored(Some(root.path()), &channels),
        all(Adoption::Pending),
        "no store"
    );
    assert_eq!(
        adoption::stored(None, &channels),
        all(Adoption::Held),
        "no runtime root"
    );
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root.path());
    let at = chrono::Utc::now();
    let init = |channel| {
        let (sources, initial_anchor, build_digest) = (Vec::new(), 0, "b".into());
        Ok(Initialized {
            policy_parent: None,
            channel,
            sources,
            initial_anchor,
            build_digest,
            at,
        })
    };
    store
        .unwrap()
        .unwrap()
        .begin_fixture_era(&[1, 2], at, init)
        .unwrap();
    let dir = root.path().join("o_store");
    std::fs::remove_file(dir.join("2/init")).unwrap();
    std::fs::create_dir(dir.join("3")).unwrap();
    std::fs::create_dir(dir.join("5")).unwrap();
    std::fs::write(dir.join("5/init"), b"{").unwrap();
    let expected = BTreeMap::from([
        (1, Adoption::Committed),
        (2, Adoption::Held),
        (3, Adoption::Held),
        (4, Adoption::Pending),
        (5, Adoption::Held),
    ]);
    assert_eq!(adoption::stored(Some(root.path()), &channels), expected);
}

#[test]
fn a_body_releases_a_pending_adoption_while_a_peek_or_another_channel_leaves_it() {
    use crate::services::tui_o::cutover::{self, IdentityError, test_override};
    use RuntimeHandoffKind::{ClaudeTui, CodexTui};
    let _candidates = test_override::force_candidates(&[(41, ClaudeTui)]);
    let state = || test_override::with_channels(|boot| boot.unwrap().candidate(41).unwrap().peek());
    assert_eq!(
        cutover::peek_o_owns_tui_output_for_channel(41, Some(ClaudeTui)),
        Ok(false)
    );
    assert_eq!(cutover::o_owns_tui_output_for_channel(42, None), Ok(false));
    let mismatch = cutover::o_owns_tui_output_for_channel(41, Some(CodexTui));
    assert!(matches!(mismatch, Err(IdentityError::KindMismatch { .. })));
    assert_eq!(state(), Adoption::Pending, "no body was judged for 41");
    assert_eq!(
        cutover::o_owns_tui_output_for_channel(41, Some(ClaudeTui)),
        Ok(false)
    );
    assert_eq!(state(), Adoption::Released);
    assert_eq!(
        cutover::peek_o_owns_tui_output_for_channel(41, Some(ClaudeTui)),
        Ok(false)
    );

    let _committed = test_override::force_channels(&[(41, ClaudeTui)]);
    assert_eq!(
        cutover::o_owns_tui_output_for_channel(41, Some(ClaudeTui)),
        Ok(true)
    );
    assert_eq!(
        cutover::peek_o_owns_tui_output_for_channel(41, Some(ClaudeTui)),
        Ok(true)
    );
    let _foreign = test_override::force_foreign(&[(41, ClaudeTui)], "a");
    assert_eq!(
        cutover::o_owns_tui_output_for_channel(41, Some(ClaudeTui)),
        Ok(false)
    );
}

/// The check the site tests rely on: a bodiless claim, a body before its claim, and the body on
/// another channel each fail it; the body on the watched channel after its claim settles it.
#[test]
fn the_body_check_fails_a_bodiless_claim_and_a_body_before_its_claim() {
    use crate::services::tui_o::channel_policy::SinkOp::{Patch, Post};
    use crate::services::tui_o::cutover::{self, test_override};
    use RuntimeHandoffKind::ClaudeTui;
    let settled = |check: &BodyCheck| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check.assert_settled())).is_ok()
    };
    let claim = |channel| cutover::o_owns_tui_output_for_channel(channel, Some(ClaudeTui));
    let channels = [(41, ClaudeTui), (43, ClaudeTui), (45, ClaudeTui)];
    let _candidates = test_override::force_candidates(&channels);
    let (claimed, early, elsewhere) = (
        BodyCheck::watch(41, "answer"),
        BodyCheck::watch(43, "answer"),
        BodyCheck::watch(45, "answer"),
    );
    assert_eq!(claim(41), Ok(false));
    claimed.sink(41, Post, "a notice without it");
    assert!(!settled(&claimed), "released with no body shown");
    claimed.sink(41, Patch, "the answer, banner and all");
    assert!(settled(&claimed));

    early.sink(43, Post, "the answer");
    assert_eq!(claim(43), Ok(false));
    assert!(
        !settled(&early),
        "the body left while the adoption was pending"
    );

    assert_eq!(claim(45), Ok(false));
    elsewhere.sink(46, Post, "the answer");
    assert!(
        elsewhere.bodiless_release(),
        "another channel's body settles nothing"
    );
    elsewhere.sink_request("PATCH", "/api/v10/channels/45/messages/7", "the answer");
    assert!(!elsewhere.bodiless_release());
    assert!(
        !settled(&elsewhere),
        "the body went to another channel first"
    );
}

#[test]
fn a_placement_is_held_off_the_home_and_ends_a_pending_adoption_on_it() {
    use crate::services::tui_o::cutover::intake_route::{self, IntakeRoute};
    use crate::services::tui_o::cutover::test_override;
    use RuntimeHandoffKind::ClaudeTui;
    let held = |route| matches!(route, IntakeRoute::Hold(detail) if detail.contains("O home a"));
    let _foreign = test_override::force_foreign(&[(41, ClaudeTui)], "a");
    assert!(held(intake_route::route_for_placement("claude", 41)));
    assert!(held(intake_route::route_text_for_placement(
        "claude",
        "not-a-channel"
    )));
    assert_eq!(
        intake_route::route_for_placement("claude", 42),
        IntakeRoute::Unselected
    );
    assert_eq!(
        intake_route::route("claude", 41),
        IntakeRoute::Unselected,
        "claims are not held"
    );
    assert!(intake_route::held_channels("claude").is_empty());

    let _candidates = test_override::force_candidates(&[(41, ClaudeTui)]);
    let check = BodyCheck::watch(41, "placed turn");
    assert_eq!(
        intake_route::route_for_placement("claude", 42),
        IntakeRoute::Unselected
    );
    check.assert_settled();
    assert_eq!(
        intake_route::route_for_placement("claude", 41),
        IntakeRoute::Unselected
    );
    assert_eq!(check.adoption(), Adoption::Released);
    // The one release with no body by design: the placed Legacy turn takes the channel.
    assert!(check.bodiless_release());
}

#[test]
fn a_deferred_adoption_survives_legacy_bodies_and_placements_until_its_host_releases_it() {
    use crate::services::tui_o::cutover::intake_route::{self, IntakeRoute};
    use crate::services::tui_o::cutover::{self, test_override};
    use RuntimeHandoffKind::ClaudeTui;
    let _candidates = test_override::force_candidates(&[(41, ClaudeTui)]);
    let candidate = test_override::with_channels(|boot| boot.unwrap().candidate(41).cloned());
    let candidate = candidate.unwrap();
    assert!(candidate.defer(41));
    assert!(candidate.defer(41), "a deferred adoption stays deferred");
    assert_eq!(
        cutover::o_owns_tui_output_for_channel(41, Some(ClaudeTui)),
        Ok(false),
        "Legacy sends its body"
    );
    assert_eq!(
        intake_route::route_for_placement("claude", 41),
        IntakeRoute::Unselected
    );
    assert_eq!(candidate.peek(), Adoption::Deferred);

    let _candidates = test_override::force_candidates(&[(41, ClaudeTui)]);
    let candidate = test_override::with_channels(|boot| boot.unwrap().candidate(41).cloned());
    let candidate = candidate.unwrap();
    assert!(candidate.defer(41));
    candidate.release(41);
    assert_eq!(candidate.peek(), Adoption::Released);
    assert!(
        !candidate.defer(41),
        "a released adoption is never deferred again"
    );
}

/// A placement carries no body: it ends a pending adoption or leaves a deferred one without
/// counting a Legacy send, so it never reads as delivery progress.
#[test]
fn a_placement_ends_or_leaves_an_adoption_without_counting_a_legacy_send() {
    use crate::services::tui_o::cutover::intake_route::{self, IntakeRoute};
    use crate::services::tui_o::cutover::test_override;
    use RuntimeHandoffKind::ClaudeTui;
    let _candidates = test_override::force_candidates(&[(41, ClaudeTui), (42, ClaudeTui)]);
    let candidate =
        |channel| test_override::with_channels(|boot| boot?.candidate(channel).cloned()).unwrap();
    let (pending, deferred) = (candidate(41), candidate(42));
    assert!(deferred.defer(42));
    for _ in 0..3 {
        for channel in [41, 42] {
            let placed = intake_route::route_for_placement("claude", channel);
            assert_eq!(placed, IntakeRoute::Unselected);
        }
    }
    assert_eq!(
        (pending.peek(), pending.sends()),
        (Adoption::Released, (0, 0))
    );
    assert_eq!(
        (deferred.peek(), deferred.sends()),
        (Adoption::Deferred, (0, 0))
    );
}

#[test]
fn a_placement_never_waits_on_another_channels_adoption_in_progress() {
    use crate::services::tui_o::cutover::intake_route::{self, IntakeRoute, test_probe};
    use crate::services::tui_o::cutover::test_override;
    use RuntimeHandoffKind::ClaudeTui;
    use std::sync::mpsc;
    let _candidates = test_override::force_candidates(&[(41, ClaudeTui), (43, ClaudeTui)]);
    let candidate = |channel| {
        test_override::with_channels(|boot| boot.unwrap().candidate(channel).cloned()).unwrap()
    };
    assert!(candidate(43).confirm_store());
    // 41's activation holds its lock (init I/O) until every route below has returned.
    let (locked_tx, locked) = mpsc::channel();
    let (done, done_rx) = mpsc::channel::<()>();
    let adopting = candidate(41);
    let holder = std::thread::spawn(move || {
        let _held = adopting.lock();
        locked_tx.send(()).unwrap();
        done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .is_ok()
    });
    locked.recv().unwrap();
    let _ready = test_probe::answers(&[true]);
    let routes = [
        intake_route::route_for_placement("claude", 42),
        intake_route::route("claude", 42),
        intake_route::route_for_placement("claude", 43),
    ];
    done.send(()).ok();
    assert!(holder.join().unwrap(), "a route waited for 41's lock");
    assert_eq!(
        routes,
        [
            IntakeRoute::Unselected,
            IntakeRoute::Unselected,
            IntakeRoute::Gateway
        ]
    );
    assert_eq!(candidate(41).peek(), Adoption::Pending);
}

/// Runs `test` once per role, each in a child process with its own runtime root, and returns
/// `None`; inside such a child returns its role.
fn boot_role(test: &str, roles: &[&str]) -> Option<String> {
    const ROLE: &str = "ADK_TEST_WRITER_BOOT_ROLE";
    if let Ok(role) = std::env::var(ROLE) {
        return Some(role);
    }
    for role in roles {
        let root = tempfile::tempdir().unwrap();
        let name = format!("services::tui_o::channel_policy::tests::{test}");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture"])
            .env(ROLE, role)
            .env("AGENTDESK_ROOT_DIR", root.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{role}: {stdout}\n{stderr}");
        assert!(
            stdout.contains("1 passed; 0 failed; 0 ignored"),
            "{role}: {stdout}"
        );
    }
    None
}

/// A config registering each channel as a Claude TUI and selecting `selected`.
fn boot_config(selected: &[u64], registered: &[u64], cluster: serde_json::Value) -> Config {
    let agent = |id: &u64| {
        let binding = serde_json::json!({"claude": {"id": id.to_string(), "runtime": "tui"}});
        serde_json::json!({"id": format!("a{id}"), "name": "A", "channels": binding})
    };
    let agents: Vec<_> = registered.iter().map(agent).collect();
    serde_json::from_value(serde_json::json!({
        "server": {}, "cluster": cluster, "agents": agents,
        "tui_o": {"writer": {"channels": selected, "all_tui": false}},
    }))
    .unwrap()
}

/// Commits `era` through the era and `later` by a first `init` after it, in this child's root.
fn commit_on_disk(era: &[u64], later: &[u64]) -> std::path::PathBuf {
    use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};
    let root = crate::config::runtime_root().unwrap();
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, &root);
    let store = store.unwrap().unwrap();
    let at = chrono::Utc::now();
    let init = |channel| Initialized {
        policy_parent: None,
        channel,
        sources: Vec::new(),
        initial_anchor: 0,
        build_digest: "b".into(),
        at,
    };
    store.begin_fixture_era(era, at, |c| Ok(init(c))).unwrap();
    for &channel in later {
        store.init_fixture_channel(&init(channel)).unwrap();
    }
    root.join(crate::services::tui_o::store::STORE_DIR_NAME)
}

fn selection_missing() -> Vec<String> {
    let reasons = crate::services::tui_o::alarm::health_reasons();
    let missing = reasons
        .into_iter()
        .filter(|r| r.contains(":selection_missing:"));
    missing.collect()
}

fn o_owns(channel: u64) -> bool {
    let owns = super::super::cutover::o_owns_tui_output_for_channel;
    owns(channel, Some(RuntimeHandoffKind::ClaudeTui)).unwrap()
}

/// On the home, a channel committed on disk stays O's when the selection drops it, with one alarm
/// per such channel; a full list boots as before and the explicit empty list refuses the boot.
#[test]
fn a_committed_channel_left_out_of_the_selection_stays_o_on_the_home() {
    let test = "a_committed_channel_left_out_of_the_selection_stays_o_on_the_home";
    let roles = ["dropped", "listed", "empty", "unregistered", "agy"];
    let Some(role) = boot_role(test, &roles) else {
        return;
    };
    let store = if role == "rebound" {
        crate::config::runtime_root()
            .unwrap()
            .join(crate::services::tui_o::store::STORE_DIR_NAME)
    } else {
        let store = commit_on_disk(&[41, 42], &[43]);
        std::fs::create_dir(store.join("44")).unwrap();
        std::fs::write(store.join("44/init"), b"{").unwrap();
        std::fs::create_dir(store.join("045")).unwrap();
        std::fs::write(store.join("045/init"), b"{").unwrap();
        store
    };
    let saved_init = std::fs::read(store.join("43/init")).unwrap();
    // 46 is bound to no runtime: a TUI binding left out uncommitted would refuse the boot.
    let registered = [41, 42, 43, 44];
    let selected: &[u64] = match role.as_str() {
        "dropped" | "unregistered" | "agy" | "rebound" => &[41],
        "listed" => &[41, 42, 43, 44],
        _ => &[],
    };
    let unregistered = matches!(role.as_str(), "unregistered" | "agy");
    let registered = if unregistered {
        &registered[..2]
    } else {
        &registered[..]
    };
    let mut config = boot_config(selected, registered, serde_json::json!({}));
    if role == "agy" {
        let agent =
            serde_json::json!({"id": "agy", "name": "A", "channels": {"agy": {"id": "43"}}});
        config.agents.push(serde_json::from_value(agent).unwrap());
    }
    if role == "empty" {
        let error = install(&config).unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains("tui_o.writer.all_tui: false"), "{error}");
        return;
    }
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .with_writer(log.reopen().unwrap())
        .finish();
    let _tracing = tracing::subscriber::set_default(subscriber);
    install(&config).unwrap();
    assert_eq!(std::fs::read(store.join("43/init")).unwrap(), saved_init);
    let owned: Vec<_> = [41, 42, 43, 44, 46]
        .into_iter()
        .filter(|&c| o_owns(c))
        .collect();
    let held = boot().unwrap().candidate(44).map(Candidate::peek);
    assert_eq!((owned, held), (vec![41, 42, 43, 44], Some(Adoption::Held)));
    let missing = match role.as_str() {
        "dropped" | "rebound" => vec![42, 43, 44],
        "unregistered" | "agy" => vec![42],
        _ => vec![],
    };
    let missing: Vec<_> = missing
        .into_iter()
        .map(|c| format!("tui_o:selection_missing:{c}"))
        .collect();
    assert_eq!(selection_missing(), missing);
    install(&config).unwrap();
    let changes = crate::config_live_reload::restart_required_changes(&config, &config);
    assert!(!changes.contains(&"tui_o.writer.channels"), "{changes:?}");
    // Only a readable store of a channel absent from the config is noted instead of alarmed.
    let alarmed: &[u64] = match role.as_str() {
        "unregistered" => &[44],
        "agy" => &[43, 44],
        _ => &[],
    };
    let mut reasons = crate::services::tui_o::alarm::health_reasons();
    reasons.retain(|reason| reason.starts_with("tui_o:binding_missing:"));
    let expected = alarmed.iter().map(|c| format!("tui_o:binding_missing:{c}"));
    assert_eq!(reasons, expected.collect::<Vec<_>>(), "{role}");
    let text = std::fs::read_to_string(log.path()).unwrap();
    let is_info = |line: &&str| line.trim_start().starts_with("INFO ");
    let (mut notes, alarms): (Vec<_>, Vec<_>) = text.lines().partition(is_info);
    notes.retain(|line| line.contains("without a configured binding"));
    assert_eq!(notes.len(), usize::from(role == "unregistered"), "{text}");
    assert!(notes.iter().all(|n| n.ends_with(" channels=1")), "{text}");
    if unregistered {
        for channel in [43, 44] {
            assert_eq!(boot().unwrap().kind(channel), None);
            let warnings: Vec<_> = alarms
                .iter()
                .filter(|line| line.contains(&format!("channel={channel}")))
                .collect();
            let expected = usize::from(alarmed.contains(&channel));
            assert_eq!(warnings.len(), expected, "{text}");
            for warning in warnings {
                assert!(warning.contains("BindingMissing"), "{text}");
                assert!(warning.contains("no binding; writer not started"), "{text}");
            }
        }
    }
    if role == "unregistered" {
        let warnings: Vec<_> = alarms
            .iter()
            .filter(|line| line.contains("channel=42"))
            .collect();
        assert_eq!(warnings.len(), 2, "{text}");
        assert!(
            warnings
                .iter()
                .any(|line| line.contains("committed channel missing from writer selection")),
            "{text}"
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("services::tui_o::channel_policy::tests::{test}"),
                "--nocapture",
            ])
            .env("ADK_TEST_WRITER_BOOT_ROLE", "rebound")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed; 0 ignored"));
    } else if role == "rebound" {
        assert_eq!(
            boot().unwrap().kind(43),
            Some(RuntimeHandoffKind::ClaudeTui)
        );
        assert_eq!(
            boot().unwrap().candidate(43).unwrap().peek(),
            Adoption::Committed
        );
        let (_, kind, candidate) = super::super::cutover::boot_ownership()
            .into_iter()
            .find(|(id, _, _)| *id == 43)
            .unwrap();
        assert_eq!(kind, Some(RuntimeHandoffKind::ClaudeTui));
        assert_eq!(candidate.unwrap().peek(), Adoption::Committed);
    }
}

#[test]
fn an_unbound_member_holds_claimed_placed_and_discovered_intake() {
    use crate::services::tui_o::cutover::{intake_route, test_override};
    use intake_route::IntakeRoute;
    let config = boot_config(&[41], &[41, 42], serde_json::json!({}));
    let snapshot = BootChannels::validate(&config)
        .unwrap()
        .seeded(&config, |_, _| {
            Ok(BTreeMap::from([
                (41, Adoption::Committed),
                (43, Adoption::Committed),
            ]))
        })
        .unwrap();
    let _boot = test_override::force_boot(snapshot);
    let _ready = intake_route::test_probe::answer_with(|_| true);
    for provider in ["claude", "codex", "other"] {
        let expected = IntakeRoute::Hold("O channel 43 has no binding".into());
        assert_eq!(intake_route::route(provider, 43), expected);
        assert_eq!(intake_route::route_for_placement(provider, 43), expected);
        assert_eq!(intake_route::route_text(provider, "43"), expected);
        assert_eq!(
            intake_route::route_text_for_placement(provider, "43"),
            expected
        );
        assert!(intake_route::held_channels(provider).contains(&"43".into()));
        assert_eq!(intake_route::route(provider, 99), IntakeRoute::Unselected);
    }
    assert_eq!(intake_route::route("claude", 41), IntakeRoute::Gateway);
    assert_eq!(intake_route::held_channels("claude"), ["43"]);
}

#[test]
fn only_unbound_unselected_home_members_may_lack_a_kind() {
    for selected in [&[][..], &[41][..]] {
        for local in ["home", "foreign"] {
            let config = boot_config(
                selected,
                &[41, 42],
                serde_json::json!({
                    "enabled": true, "instance_id": local, "gateway_preferred_instance_id": "home"
                }),
            );
            let snapshot = BootChannels::validate(&config)
                .unwrap()
                .seeded(&config, |_, _| {
                    Ok(BTreeMap::from([
                        (41, Adoption::Committed),
                        (42, Adoption::Committed),
                        (43, Adoption::Committed),
                        (44, Adoption::Held),
                    ]))
                })
                .unwrap();
            let untyped: BTreeSet<_> = snapshot
                .channels()
                .iter()
                .filter(|&&id| snapshot.kind(id).is_none())
                .copied()
                .collect();
            for id in &untyped {
                assert_eq!(snapshot.site(), &Site::Home);
                assert!(
                    !snapshot.selected().contains(id),
                    "selected member {id} lost its kind"
                );
                assert!(
                    !agent_bindings(&config).any(|(bound, _, _)| bound == *id),
                    "bound member {id} lost its kind"
                );
            }
            let expected = if local == "home" && !selected.is_empty() {
                BTreeSet::from([43, 44])
            } else {
                BTreeSet::new()
            };
            assert_eq!(untyped, expected);
        }
    }
}

/// The unsupported two-node drift: the home keeps its committed channel with an alarm, while a
/// standby whose selection also dropped it refuses the boot, as that channel would be Legacy's.
#[test]
fn a_channel_both_nodes_dropped_stays_o_on_the_home_and_turns_legacy_on_the_standby() {
    use crate::services::tui_o::cutover::intake_route::{IntakeRoute, route_for_placement};
    let test = "a_channel_both_nodes_dropped_stays_o_on_the_home_and_turns_legacy_on_the_standby";
    let Some(role) = boot_role(test, &["home", "standby"]) else {
        return;
    };
    // The standby's store is a leftover it must not act on.
    commit_on_disk(&[41], &[42]);
    let local = if role == "home" { "a" } else { "b" };
    let cluster = serde_json::json!({
        "enabled": true, "instance_id": local, "gateway_preferred_instance_id": "a",
    });
    let installed = install(&boot_config(&[41], &[41, 42], cluster));
    if role == "home" {
        installed.unwrap();
        assert!(o_owns(42));
        let placed = route_for_placement("claude", 42);
        assert!(matches!(placed, IntakeRoute::Hold(_)), "{placed:?}");
        assert_eq!(selection_missing(), ["tui_o:selection_missing:42"]);
    } else {
        let error = format!("{:#}", installed.unwrap_err());
        assert!(
            error.contains("tui_o.writer.channels") && error.contains("[42]"),
            "{error}"
        );
        assert!(selection_missing().is_empty());
    }
}

fn tui_bound(writer: serde_json::Value, cluster: serde_json::Value) -> Config {
    serde_json::from_value(serde_json::json!({
        "server": {}, "cluster": cluster, "tui_o": {"writer": writer},
        "agents": [{"id": "w", "name": "W", "channels": {
            "claude": {"id": "41", "runtime": "tui"}, "codex": {"id": "42", "runtime": "tui"}
        }}, {"id": "p", "name": "P", "channels": {"claude": {"id": "43", "runtime": "pipe"}}}],
    }))
    .unwrap()
}

/// An explicit setting that leaves a TUI binding without the O writer refuses the boot and names
/// the setting; with only a pipe binding left out the same settings boot.
#[test]
fn explicit_writer_off_refuses_the_boot_while_tui_bindings_exist() {
    let test = "explicit_writer_off_refuses_the_boot_while_tui_bindings_exist";
    if boot_role(test, &["child"]).is_none() {
        return;
    }
    let cases = [
        (
            serde_json::json!({"all_tui": false}),
            "tui_o.writer.all_tui: false",
            "[41, 42]",
        ),
        (
            serde_json::json!({"channels": [41]}),
            "tui_o.writer.channels",
            "[42]",
        ),
        (
            serde_json::json!({"late_adopt": false}),
            "tui_o.writer.late_adopt: false",
            "[41, 42]",
        ),
    ];
    for (writer, setting, channels) in cases {
        let error = install(&tui_bound(writer.clone(), serde_json::json!({}))).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains(setting) && message.contains(channels),
            "{writer}: {message}"
        );
    }
    let pipe_only: Config = serde_json::from_value(serde_json::json!({
        "server": {}, "tui_o": {"writer": {"all_tui": false, "late_adopt": false}},
        "agents": [{"id": "p", "name": "P", "channels": {"claude": {"id": "43", "runtime": "pipe"}}}],
    }))
    .unwrap();
    let boot = BootChannels::validate(&pipe_only).unwrap();
    boot.refuse_explicit_off(&pipe_only).unwrap();
}

/// A cluster node without ids boots with the unset selection off; its TUI bindings are held with
/// an alarm while its pipe binding stays Legacy's.
#[test]
fn implicit_default_off_boots_and_holds_tui_bindings() {
    use crate::services::tui_o::cutover::{IdentityError, peek_o_owns_tui_output_for_channel};
    let name = concat!(
        module_path!(),
        "::implicit_default_off_boots_and_holds_tui_bindings"
    );
    if !crate::services::tui_o::cutover::test_override::isolated_binding_case(name) {
        return;
    }
    install(&tui_bound(
        serde_json::json!({}),
        serde_json::json!({"enabled": true}),
    ))
    .unwrap();
    assert!(boot().unwrap().selected().is_empty());
    let peek = |channel, kind| peek_o_owns_tui_output_for_channel(channel, Some(kind));
    assert_eq!(
        peek(41, RuntimeHandoffKind::ClaudeTui),
        Err(IdentityError::UnselectedTui)
    );
    assert_eq!(
        peek(42, RuntimeHandoffKind::CodexTui),
        Err(IdentityError::UnselectedTui)
    );
    assert_eq!(peek(43, RuntimeHandoffKind::ProcessBackend), Ok(false));
    let reasons = crate::services::tui_o::alarm::health_reasons();
    let halted: Vec<_> = reasons
        .iter()
        .filter(|r| r.starts_with("tui_o:halted:"))
        .collect();
    assert_eq!(
        halted,
        ["tui_o:halted:41", "tui_o:halted:42"],
        "{reasons:?}"
    );
}

#[test]
fn kept_registered_channels_still_reject_invalid_provider_and_runtime() {
    for (binding, expected) in [
        (
            serde_json::json!({"id": "42", "provider": "codex", "runtime": "tui"}),
            "conflicting providers",
        ),
        (
            serde_json::json!({"id": "42", "runtime": "pipe"}),
            "is not TUI",
        ),
        (
            serde_json::json!({"id": "42", "runtime": "invalid"}),
            "invalid runtime",
        ),
        (
            serde_json::json!({"id": "42", "provider": "other"}),
            "non-TUI provider",
        ),
    ] {
        let mut value =
            serde_json::to_value(boot_config(&[41], &[41, 42], serde_json::json!({}))).unwrap();
        value["agents"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "id": "extra", "name": "Extra", "channels": {"claude": binding},
            }));
        let config = serde_json::from_value::<Config>(value).unwrap();
        let error = BootChannels::validate(&config)
            .unwrap()
            .seeded(&config, |_, _| {
                Ok(BTreeMap::from([
                    (41, Adoption::Committed),
                    (42, Adoption::Committed),
                ]))
            })
            .unwrap_err();
        assert!(format!("{error:#}").contains(expected), "{error:#}");
    }
}

#[test]
fn agy_shadow_accepts_explicit_process_bindings_without_tui_body_ownership() {
    for provider in ["antigravity", "agy"] {
        let config = serde_json::from_value(serde_json::json!({
            "server": {}, "tui_o": {"writer": {"channels": [41]}},
            "agents": [{"id": "agy", "name": "AGY",
                "channels": {provider: {"id": "41"}}}]
        }))
        .unwrap();
        let snapshot = BootChannels::validate(&config).unwrap();
        assert!(!snapshot.hosts_output(41));
        assert_eq!(snapshot.kind(41), None);
    }
}

#[test]
fn agy_shadow_child_inherits_verified_parent_without_claiming_legacy_body() {
    let config = serde_json::from_value(serde_json::json!({
        "server": {}, "agents": [{"id": "agy", "name": "AGY",
            "channels": {"agy": {"id": "41"}}}]
    }))
    .unwrap();
    let snapshot = BootChannels::validate(&config).unwrap();
    assert!(snapshot.agy_selected(41));
    let thread = |parent, kind| {
        serde_json::from_value(serde_json::json!({
            "id": "43", "parent_id": parent, "type": kind, "name": "fixture"
        }))
        .unwrap()
    };
    assert_eq!(snapshot.agy_target(43), None);
    assert!(!snapshot.record_agy_thread(&thread("41", 0)));
    assert!(!snapshot.record_agy_thread(&thread("99", 11)));
    assert!(snapshot.record_agy_thread(&thread("41", 11)));
    let target = snapshot.agy_target(43).unwrap();
    assert_eq!((target.destination, target.logical_channel), (43, 41));
    assert!(!snapshot.hosts_output(43));
    assert!(!snapshot.record_agy_thread(&thread("99", 11)));
    assert_eq!(snapshot.agy_target(43), None);
    assert!(!snapshot.record_agy_thread(&thread("41", 11)));
}

#[test]
fn agy_shadow_selection_rejects_a_committed_pane_store_for_the_same_channel() {
    let config = serde_json::from_value(serde_json::json!({
        "server": {}, "agents": [{"id": "agy", "name": "AGY",
            "channels": {"antigravity": {"id": "41"}}}]
    }))
    .unwrap();
    let snapshot = BootChannels::validate(&config).unwrap();
    assert!(
        snapshot
            .seeded(&config, |_, _| {
                Ok(BTreeMap::from([(41, Adoption::Committed)]))
            })
            .is_err()
    );
}

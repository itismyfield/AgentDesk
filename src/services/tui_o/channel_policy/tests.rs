#![cfg(unix)]

use super::*;
use crate::services::tui_o::cutover::with_boot_channels;

#[tokio::test]
async fn live_channel_membership_changes_after_current_input_finishes() {
    const CHILD: &str = "ADK_TEST_WRITER_BOOT_SNAPSHOT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "services::tui_o::channel_policy::tests::live_channel_membership_changes_after_current_input_finishes", "--nocapture"])
            .env(CHILD, "1")
            .env("AGENTDESK_ROOT_DIR", tempfile::tempdir().unwrap().path())
            .output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stdout.contains("1 passed; 0 failed; 0 ignored"), "{stdout}");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("agentdesk.yaml");
    use crate::config_live_reload::{self as live, ReloadOutcome};
    use crate::services::tui_o::cutover::intake_route::worker_required;
    use RuntimeHandoffKind::{ClaudeTui, CodexTui};
    let write = |channels: &str| {
        std::fs::write(&path, format!(
            "server: {{}}\ncluster: {{enabled: true, instance_id: node, gateway_preferred_instance_id: node}}\nagents:\n  - id: fixture\n    name: Fixture\n{channels}\ntui_o:\n  writer:\n    all_tui: true\n"
        )).unwrap();
    };
    let reload = |channels| {
        write(channels);
        assert!(matches!(live::reload_from_path(&path, writer_boot),
            ReloadOutcome::Applied { restart_required } if !restart_required.contains(&"tui_o.writer.channels")));
        live::current().unwrap()
    };
    write("    provider: claude\n    channel: {id: '41', runtime: tui}");
    let original = crate::config::load_from_path(&path).unwrap();
    install(&original).unwrap();
    live::install(original);
    assert!(worker_required("codex"));
    let added = reload(
        "    provider: claude\n    channel: {id: '41', runtime: tui}\n  - id: second\n    name: Second\n    provider: codex\n    channel: {id: '42', runtime: tui, workspace: first}",
    );
    assert!(reconcile_channels(&added, async |_| Some(())).await);
    assert!(worker_required("codex"));
    assert_eq!(boot().unwrap().kind(42), Some(CodexTui));
    let workspace = || {
        crate::services::channel_roles::resolve_workspace(
            crate::domain::ids::ChannelId::new(42),
            None,
        )
    };
    assert_eq!(workspace().as_deref(), Some("first"));
    let screens = crate::config::session_hosts::boot::screen_bindings();
    for provider in ["claude", "codex"] {
        assert!(screens[&42].iter().any(|p| p == provider));
    }
    let replaced =
        reload("    provider: claude\n    channel: {id: '42', runtime: tui, workspace: second}");
    let gate = Arc::new(tokio::sync::RwLock::new(()));
    let turn = gate.read().await;
    let idle = |_: BTreeSet<u64>| std::future::ready(gate.clone().try_write_owned().ok());
    assert!(!reconcile_channels(&replaced, idle).await);
    assert_eq!(boot().unwrap().kind(42), Some(CodexTui));
    drop(turn);
    assert!(reconcile_channels(&replaced, idle).await);
    assert_eq!(boot().unwrap().kind(42), Some(ClaudeTui));
    assert_eq!(boot().unwrap().kind(41), None);
    assert_eq!(boot().unwrap().pane(41, "codex"), None);
    assert_eq!(boot().unwrap().pane(42, "codex"), Some(false));
    assert!(worker_required("codex"));
    assert_eq!(workspace().as_deref(), Some("second"));
    assert!(!crate::config::session_hosts::boot::screen_bindings().contains_key(&41));
    std::fs::write(&path, "server: {}\ntui_o: {writer: {channels: [0]}}\n").unwrap();
    assert!(matches!(
        live::reload_from_path(&path, writer_boot),
        ReloadOutcome::Rejected { .. }
    ));
    assert_eq!(boot().unwrap().kind(42), Some(ClaudeTui));
}

#[test]
fn a_deferred_adoption_survives_legacy_bodies_and_placements_until_its_host_releases_it() {
    use crate::services::tui_o::cutover::intake_route::{self, IntakeRoute};
    use crate::services::tui_o::cutover::{self, test_override};
    use RuntimeHandoffKind::ClaudeTui;
    let _candidates = test_override::force_candidates(&[(41, ClaudeTui)]);
    let candidate = with_boot_channels(|boot| boot.unwrap().candidate(41).cloned());
    let candidate = candidate.unwrap();
    assert!(candidate.defer(41));
    assert!(candidate.defer(41), "a deferred adoption stays deferred");
    assert_eq!(
        cutover::peek_o_owns_tui_output_for_channel(41, Some(ClaudeTui)),
        Ok(false),
        "Legacy sends its body"
    );
    assert_eq!(
        intake_route::test_probe::route_for_placement("claude", 41),
        IntakeRoute::Unselected
    );
    assert_eq!(candidate.peek(), Adoption::Deferred);

    let _candidates = test_override::force_candidates(&[(41, ClaudeTui)]);
    let candidate = with_boot_channels(|boot| boot.unwrap().candidate(41).cloned());
    let candidate = candidate.unwrap();
    assert!(candidate.defer(41));
    candidate.release(41);
    assert_eq!(candidate.peek(), Adoption::Released);
    assert!(
        !candidate.defer(41),
        "a released adoption is never deferred again"
    );
}

#[test]
fn a_placement_releases_a_pending_adoption_and_keeps_a_deferred_one() {
    use crate::services::tui_o::cutover::intake_route::{self, IntakeRoute};
    use crate::services::tui_o::cutover::test_override;
    use RuntimeHandoffKind::ClaudeTui;
    let _candidates = test_override::force_candidates(&[(41, ClaudeTui), (42, ClaudeTui)]);
    let candidate = |channel| with_boot_channels(|boot| boot?.candidate(channel).cloned()).unwrap();
    let (pending, deferred) = (candidate(41), candidate(42));
    assert!(deferred.defer(42));
    for _ in 0..3 {
        for channel in [41, 42] {
            let placed = intake_route::test_probe::route_for_placement("claude", channel);
            assert_eq!(placed, IntakeRoute::Unselected);
        }
    }
    assert_eq!(pending.peek(), Adoption::Released);
    assert_eq!(deferred.peek(), Adoption::Deferred);
}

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

fn boot_config(selected: &[u64], registered: &[u64], cluster: serde_json::Value) -> Config {
    let agent = |id: &u64| serde_json::json!({"id": format!("a{id}"), "name": "A", "provider": "claude", "channel": {"id": id.to_string(), "runtime": "tui"}});
    let agents: Vec<_> = registered.iter().map(agent).collect();
    serde_json::from_value(serde_json::json!({
        "server": {}, "cluster": cluster, "agents": agents,
        "tui_o": {"writer": {"channels": selected, "all_tui": false}},
    }))
    .unwrap()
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
        assert_eq!(
            intake_route::test_probe::route_for_placement(provider, 43),
            expected
        );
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

fn tui_bound(writer: serde_json::Value, cluster: serde_json::Value) -> Config {
    serde_json::from_value(serde_json::json!({
        "server": {}, "cluster": cluster, "tui_o": {"writer": writer},
        "agents": [{"id": "w", "name": "W", "channel":{"id": "41", "runtime": "tui"}}, {"id":"w-1","name":"w-1","provider":"codex","channel":{"id": "42", "runtime": "tui"}}, {"id": "p", "name": "P", "channel":{"id": "43", "tui_hosting": false}}],
    }))
    .unwrap()
}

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
        "agents": [{"id": "p", "name": "P", "channel":{"id": "43", "tui_hosting": false}}],
    }))
    .unwrap();
    let boot = BootChannels::validate(&pipe_only).unwrap();
    boot.refuse_explicit_off(&pipe_only).unwrap();
}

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
    assert_eq!(peek(43, RuntimeHandoffKind::LegacyTmuxWrapper), Ok(false));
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
fn o_home_routes_channel_before_agent_then_gateway() {
    use crate::services::tui_o::cutover::{intake_route, test_override};

    for local in ["worker", "agent-node", "gateway"] {
        let config: Config = serde_json::from_value(serde_json::json!({
            "server": {},
            "cluster": {
                "enabled": true, "instance_id": local, "gateway_preferred_instance_id": "gateway"
            },
            "agents": [
                {"id": "one", "name": "One", "o_home": "agent-node", "channel":{"id": "41", "runtime": "tui", "o_home": "worker"}}, {"id":"one-1","name":"one-1","o_home": "agent-node","provider":"codex","channel":{"id": "42", "runtime": "tui"}},
                {"id": "two", "name": "Two", "channel":{"id": "43", "runtime": "tui"}}
            ],
            "tui_o": {"writer": {"all_tui": true}}
        }))
        .unwrap();
        let root = tempfile::tempdir().unwrap();
        let snapshot = BootChannels::validate(&config)
            .unwrap()
            .seeded(&config, |channels, _| {
                Ok(stored(Some(root.path()), channels))
            })
            .unwrap();
        let _boot = test_override::force_boot(snapshot.clone());
        for p in ["claude", "codex"] {
            assert!(intake_route::worker_required(p));
        }
        assert!(!intake_route::worker_required("other"));
        let thread = crate::domain::channel::ChannelInfo::thread_for_test(44, 41);
        assert!(crate::services::tui_o::cutover::record_thread_child(
            &thread
        ));
        for (provider, channel, home) in [
            ("claude", 41, "worker"),
            ("codex", 41, "worker"),
            ("antigravity", 41, "worker"),
            ("codex", 42, "agent-node"),
            ("claude", 43, "gateway"),
            ("claude", 44, "worker"),
        ] {
            let remote = intake_route::remote_writer(provider, channel);
            assert_eq!(
                remote.as_ref().map(|writer| writer.owner.as_str()),
                (local != home).then_some(home),
                "local={local} channel={channel}"
            );
            assert_eq!(snapshot.site(channel) == &Site::Home, local == home);
            assert_eq!(snapshot.output_candidate(channel).is_some(), local == home);
            assert_eq!(
                crate::services::tui_o::cutover::boot_ownership()
                    .iter()
                    .any(|(id, _, candidate)| *id == channel && candidate.is_some()),
                local == home
            );
            assert_eq!(
                intake_route::unread_writer(provider, channel).is_some(),
                channel == 43 && local != home
            );
            assert_eq!(
                intake_route::routed_home(provider, channel),
                (channel != 43)
                    .then(|| (if channel == 44 { 41 } else { channel }, home.to_owned()))
            );
        }
    }
}

#[test]
fn explicit_home_without_a_gateway_does_not_admit_an_unknown_destination() {
    use crate::services::tui_o::cutover::{intake_route, test_override};
    let config: Config = serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster": {"enabled": true, "instance_id": "worker"},
        "agents": [{"id":"one", "name":"One", "o_home":"worker",
            "channel":{"id":"41","runtime":"tui"}}],
        "tui_o":{"writer":{"all_tui":true}}
    }))
    .unwrap();
    let boot = BootChannels::validate(&config).unwrap();
    assert_eq!(boot.site(41), &Site::Home);
    assert_eq!(boot.site(0), &Site::Unassigned);
    let forced = test_override::force_boot(boot);
    assert!(matches!(
        intake_route::route_text_for_placement("claude", "unknown"),
        intake_route::IntakeRoute::Hold(_)
    ));
    drop(forced);
}

#[test]
fn agy_routes_to_its_configured_home_without_a_pane() {
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster":{"enabled":true,"instance_id":"gateway","gateway_preferred_instance_id":"gateway"},
        "agents":[{"id":"moved","name":"Moved","o_home":"worker",
            "provider":"antigravity","channel":{"id":"50","runtime":"tui"}}],
        "tui_o":{"writer":{"channels":[50],"all_tui":false}}
    })).unwrap();
    let boot = BootChannels::validate(&config).unwrap();
    assert_eq!(boot.configured_home(50), Some((50, "worker".into(), true)));
    assert!(boot.kind(50).is_none());
}

#[test]
fn agy_aliases_stay_out_of_pane_kinds_when_seeded() {
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster":{"enabled":true,"instance_id":"gateway","gateway_preferred_instance_id":"gateway"},
        "agents":[
            {"id":"one","name":"One","provider":"agy","channel":"50"}, {"id":"one-1","name":"one-1","provider":"antigravity","channel":"51"},
            {"id":"two","name":"Two","provider":"agy","channel":"52"}, {"id":"two-1","name":"two-1","provider":"codex","channel":{"id":"53","runtime":"tui"}}
        ],
        "tui_o":{"writer":{"channels":[50,51],"all_tui":false}}
    })).unwrap();
    let boot = BootChannels::validate(&config).unwrap();
    for id in [50, 51] {
        assert!(boot.agy_selected(id));
        assert_eq!(boot.agy_target(id).unwrap().logical_channel, id);
        assert_eq!(boot.kind(id), None);
    }
    let seeded = boot
        .seeded(&config, |_, _| {
            Ok([51, 52, 53].map(|id| (id, Adoption::Committed)).into())
        })
        .unwrap();
    assert!(seeded.agy_selected(50));
    assert_eq!(seeded.agy_target(50).unwrap().destination, 50);
    assert_eq!(seeded.agy_target(51).unwrap().destination, 51);
    assert!(seeded.output_candidate(51).is_none());
    assert!(!seeded.agy_selected(52));
    assert!(seeded.agy_target(52).is_none());
    assert_eq!(seeded.kind(52), None);
    assert_eq!(seeded.kind(53), Some(RuntimeHandoffKind::CodexTui));
    let kinds = registered_kinds(&config, "o_store", &BTreeSet::from([50, 51, 52])).unwrap();
    for id in [50, 51, 52] {
        assert_eq!(kinds[&id], SelectedChannelKind::Agy);
    }
}

#[test]
fn agy_acp_standby_leaves_channel_and_thread_unread() {
    use crate::domain::channel::ChannelInfo;
    use crate::services::tui_o::cutover::{intake_route, record_thread_child, test_override};
    let name = concat!(
        module_path!(),
        "::agy_acp_standby_leaves_channel_and_thread_unread"
    );
    if !test_override::isolated_binding_case(name) {
        return;
    }
    for (local, preferred, enabled, expected) in [
        ("book", "book", true, None),
        ("mini", "mini", true, None),
        ("mini", "book", false, None),
        ("mini", "book", true, Some("book")),
    ] {
        let config: Config = serde_json::from_value(serde_json::json!({
            "server": {},
            "cluster":{"enabled":true,"instance_id":local,"gateway_preferred_instance_id":preferred},
            "agents":[{"id":"one","name":"One","provider":"agy","channel":"50"}],
            "agy_acp":{"enabled":enabled},
            "tui_o":{"writer":{"channels":[50],"all_tui":false}}
        })).unwrap();
        crate::services::agy_acp::install(&config);
        let _boot = test_override::force_boot(BootChannels::validate(&config).unwrap());
        for channel in [50, 51] {
            let writer = intake_route::unread_writer("antigravity", channel);
            assert_eq!(writer.as_ref().map(|w| w.owner.as_str()), expected);
            for provider in ["claude", "codex"] {
                assert!(intake_route::unread_writer(provider, channel).is_none());
            }
        }
        if let Some(home) = expected {
            assert!(intake_route::is_unselected_for_placement(
                "antigravity",
                "51"
            ));
            record_thread_child(&ChannelInfo::thread_for_test(51, 50));
            assert_eq!(
                intake_route::configured_home("antigravity", 51),
                Some((50, home.to_owned(), false))
            );
        }
    }
}

#[test]
fn foreign_store_health_distinguishes_confirmed_pending_and_unreadable_delivery() {
    use super::super::shadow::{ShadowProvider, UnitKey, UnitKind};
    use super::super::store::ledger::LedgerEntry;
    use super::super::store::{Initialized, LEDGER_FILE, OStore, STORE_DIR_NAME, StoreConfig};
    if boot_role(
        "foreign_store_health_distinguishes_confirmed_pending_and_unreadable_delivery",
        &["child"],
    )
    .is_none()
    {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let ids = [8_734_001, 8_734_002, 8_734_003, 8_734_004];
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root.path())
        .unwrap()
        .unwrap();
    let now = chrono::Utc::now();
    let era = store
        .begin_fixture_era(&ids, now, |channel| {
            Ok(Initialized {
                channel,
                sources: vec![],
                initial_anchor: 100,
                build_digest: "fixture".into(),
                at: now,
                policy_parent: None,
                initial_binding_seq: None,
            })
        })
        .unwrap();
    for &channel in &ids[..2] {
        let mut opened = store.open_channel(&era, channel).unwrap().unwrap();
        opened
            .append_ledger(LedgerEntry::Prepared {
                serial: 0,
                unit_key: UnitKey {
                    channel_id: channel,
                    provider: ShadowProvider::Claude,
                    native_key: "body".into(),
                    kind: UnitKind::Body,
                },
                piece_index: 0,
                payload: "answer".into(),
                anchor_id: 100,
                epoch: 1,
                tool_card_members: vec![],
                reply_to: None,
                nonce: None,
                local_retry: None,
                summary: None,
                notice_origin: None,
            })
            .unwrap();
        if channel == ids[0] {
            opened
                .append_ledger(LedgerEntry::Posted {
                    serial: 0,
                    msg_id: 101,
                    tool_card_members: vec![],
                    confirmation: None,
                    settled_coord: None,
                })
                .unwrap();
        }
    }
    let ledger = |channel: u64| {
        root.path()
            .join(STORE_DIR_NAME)
            .join(channel.to_string())
            .join(LEDGER_FILE)
    };
    std::fs::write(ledger(ids[2]), b"{").unwrap();
    let held = std::fs::File::open(ledger(ids[3])).unwrap();
    held.try_lock().unwrap();
    let config = boot_config(
        &ids,
        &ids,
        serde_json::json!({"enabled":true,"instance_id":"old","gateway_preferred_instance_id":"new"}),
    );
    let boot = BootChannels::reboot_from_store_for_test(&config, root.path()).unwrap();
    for channel in ids {
        assert!(boot.candidate(channel).is_none());
        boot.install_execution(channel, None);
        let alarms = super::super::alarm::health_reasons();
        assert_eq!(
            alarms.contains(&format!("tui_o:halted:{channel}")),
            channel != ids[0]
        );
        assert!(boot.execution(channel).is_none());
    }
    assert_eq!(std::fs::read(ledger(ids[2])).unwrap(), b"{");
}

#[test]
fn external_callers_must_be_configured_agents() {
    let validate = |caller: &str| {
        let config = serde_json::from_value(serde_json::json!({
            "server": {},
            "agents": [{"id":"asker", "name":"Asker"}],
            "remote_agents": {
                "callers": {"dot": [caller]},
                "mailbox": {"home_node":"single-node",
                    "register":"127.0.0.1:43101", "replies":"127.0.0.1:43102"}
            }
        }))
        .unwrap();
        crate::config::runtime_validation::validate_writer(&config)
            .unwrap()
            .validate_remote_agents(&config)
    };
    validate("asker").unwrap();
    assert!(validate("absent").is_err());
}

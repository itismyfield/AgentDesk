use std::cell::{Cell, RefCell};

use super::*;
use crate::config::session_hosts::approval_store::FileApprovalStore;
use crate::config::session_hosts::{EndpointMode, HerdrSection};
use crate::db::dispatched_sessions::hosted_execution::test_support::{owner, record};

const CHANNEL: u64 = 41;

struct Observed {
    hosts: BootSessionHosts,
    meta: super::super::BootMigration,
}

impl std::ops::Deref for Observed {
    type Target = BootSessionHosts;

    fn deref(&self) -> &Self::Target {
        &self.hosts
    }
}

impl Observed {
    fn migration(&self) -> Option<&Diagnostic> {
        self.meta.migration()
    }

    fn admission_stopped(&self) -> bool {
        self.meta.admission_stopped()
    }
}

impl HostsBootSelection {
    fn into_hosts(self) -> Observed {
        let (hosts, meta) = self.into_parts();
        Observed { hosts, meta }
    }
}

struct CountWrites<'a> {
    inner: &'a FileApprovalStore,
    writes: Cell<usize>,
}

impl ApprovalStore for CountWrites<'_> {
    fn load(&self) -> Loaded {
        self.inner.load()
    }

    fn save(&self, hosts: &BootSessionHosts) -> Result<(), String> {
        self.writes.set(self.writes.get() + 1);
        self.inner.save(hosts)
    }

    fn recovery_action(&self, reason: &str, stopped: bool) -> String {
        self.inner.recovery_action(reason, stopped)
    }
}

struct Store {
    approved: Option<BootSessionHosts>,
    saved: RefCell<Vec<Projection>>,
}

impl Store {
    fn new(approved: Option<BootSessionHosts>) -> Self {
        Self {
            approved,
            saved: RefCell::new(Vec::new()),
        }
    }
}

impl ApprovalStore for Store {
    fn load(&self) -> Loaded {
        if let Some(hosts) = &self.approved {
            Loaded::Known(hosts.clone(), None)
        } else {
            Loaded::Missing
        }
    }

    fn save(&self, hosts: &BootSessionHosts) -> Result<(), String> {
        self.saved.borrow_mut().push(Projection::of(hosts));
        Ok(())
    }
}

struct Rows {
    result: RefCell<Result<Vec<MigrationRow>, String>>,
    requested: RefCell<Vec<BTreeSet<u64>>>,
}

impl Rows {
    fn new(rows: Vec<MigrationRow>) -> Self {
        Self {
            result: RefCell::new(Ok(rows)),
            requested: RefCell::new(Vec::new()),
        }
    }
}

impl RowSource for Rows {
    async fn rows(&self, channels: &BTreeSet<u64>) -> Result<Vec<MigrationRow>, String> {
        self.requested.borrow_mut().push(channels.clone());
        self.result
            .replace(Err("unexpected second row lookup".into()))
    }
}

struct Holds {
    calls: Cell<usize>,
    result: Result<Vec<u64>, String>,
}

impl Holds {
    fn new(result: Result<Vec<u64>, String>) -> Self {
        Self {
            calls: Cell::new(0),
            result,
        }
    }

    fn empty() -> Self {
        Self::new(Ok(Vec::new()))
    }
}

impl HoldSource for Holds {
    async fn unresolved(&self, _: &BTreeSet<u64>) -> Result<Vec<u64>, String> {
        self.calls.set(self.calls.get() + 1);
        self.result.clone()
    }
}

fn fixture() -> BootSessionHosts {
    let config = crate::config::session_hosts::SessionHostsConfig {
        herdr: serde_json::from_value(serde_json::json!({
            "endpoints": {"one": {
                "mode": "user_default",
                "execution_node": "test-node", "socket_path": "/fixture/herdr.sock",
                "herdr_home": "/fixture/herdr", "herdr_session": "agentdesk"
            }},
            "channels": {"41": "one"}
        }))
        .unwrap(),
        ..Default::default()
    };
    Projection {
        hosts: config,
        local_node: Some("test-node".into()),
    }
    .into_hosts()
    .unwrap()
}

fn legacy_fixture() -> BootSessionHosts {
    let mut hosts = fixture();
    hosts.config.herdr.endpoints.get_mut("one").unwrap().mode = EndpointMode::LegacyDedicated;
    hosts
}

fn remap(mut hosts: BootSessionHosts, socket: &str) -> BootSessionHosts {
    hosts
        .config
        .herdr
        .endpoints
        .get_mut("one")
        .unwrap()
        .socket_path = socket.into();
    hosts.channels.get_mut(&CHANNEL).unwrap().socket_path = socket.into();
    hosts
}

fn located(state: HostedState) -> HostedRecord {
    let mut value = record(&owner(&CHANNEL.to_string()), "migration-execution", state);
    value.location = Some(
        crate::db::dispatched_sessions::hosted_execution::HostedLocation {
            host: "herdr".into(),
            execution_node: "test-node".into(),
            endpoint_config_key: "one".into(),
            socket_addr: "/fixture/herdr.sock".into(),
            named_session: "agentdesk".into(),
            pane_id: "pane-1".into(),
        },
    );
    HostedRecord::Known(Box::new(value))
}

fn row(record: HostedRecord) -> MigrationRow {
    MigrationRow {
        id: 123,
        channel: CHANNEL,
        record,
    }
}

fn reason(hosts: &Observed) -> Option<&str> {
    hosts.migration().map(|diagnostic| diagnostic.reason)
}

#[tokio::test]
async fn migration_live_row_variants_refuse_moves_and_legacy_or_retired_allow_them() {
    let mut remote = located(HostedState::Bound);
    if let HostedRecord::Known(value) = &mut remote {
        value.location.as_mut().unwrap().execution_node = "another-node".into();
    }
    for (name, value, refuses) in [
        (
            "pending without location",
            HostedRecord::Known(Box::new(record(&owner("41"), "n", HostedState::Pending))),
            true,
        ),
        ("pending with location", located(HostedState::Pending), true),
        ("bound", located(HostedState::Bound), true),
        ("remote node", remote, true),
        (
            "unknown",
            HostedRecord::Unknown(serde_json::json!({"schema": 999})),
            true,
        ),
        ("retired", located(HostedState::Retired), false),
        ("legacy", HostedRecord::Legacy, false),
    ] {
        let old = fixture();
        let candidate = remap(old.clone(), "/fixture/new.sock");
        let store = Store::new(Some(old.clone()));
        let rows = Rows::new(vec![row(value)]);
        let selected = select(candidate.clone(), &store, &rows, &Holds::empty(), false)
            .await
            .into_hosts();
        let expected = if refuses { &old } else { &candidate };
        assert_eq!(
            Projection::of(&selected),
            Projection::of(expected),
            "{name}"
        );
        assert_eq!(
            reason(&selected),
            refuses.then_some("session_hosts_migration_refused"),
            "{name}"
        );
        assert_eq!(store.saved.borrow().len(), usize::from(!refuses), "{name}");
        if refuses {
            assert_eq!(
                selected.migration().unwrap().blockers,
                ["channel 41 row 123"]
            );
            assert!(
                !selected.migration().unwrap().action.contains("interrupted"),
                "refused migration action must not claim an interrupted approval: {name}"
            );
        }
    }
}

#[tokio::test]
async fn migration_endpoint_identity_changes_and_endpoint_removal_refuse_live_rows() {
    type Edit = (&'static str, fn(&mut BootSessionHosts));
    let edits: [Edit; 7] = [
        ("socket", |h| {
            h.config.herdr.endpoints.get_mut("one").unwrap().socket_path =
                "/fixture/new.sock".into();
            h.channels.get_mut(&CHANNEL).unwrap().socket_path = "/fixture/new.sock".into();
        }),
        ("node", |h| {
            h.config
                .herdr
                .endpoints
                .get_mut("one")
                .unwrap()
                .execution_node = "another-node".into();
            h.channels.get_mut(&CHANNEL).unwrap().execution_node = "another-node".into();
        }),
        ("named session", |h| {
            h.config
                .herdr
                .endpoints
                .get_mut("one")
                .unwrap()
                .herdr_session = "new-session".into();
            h.channels.get_mut(&CHANNEL).unwrap().herdr_session = "new-session".into();
        }),
        ("home/config source", |h| {
            h.config.herdr.endpoints.get_mut("one").unwrap().herdr_home =
                "/fixture/new-home".into();
            h.channels.get_mut(&CHANNEL).unwrap().herdr_home = "/fixture/new-home".into();
        }),
        ("mode", |h| {
            h.config.herdr.endpoints.get_mut("one").unwrap().mode = EndpointMode::UserDefault;
        }),
        ("local node", |h| {
            h.local_node = Some("another-node".into());
        }),
        ("endpoint removed", |h| {
            h.channels.clear();
            h.config.herdr = HerdrSection::default();
        }),
    ];
    for (name, edit) in edits {
        let old = if name == "mode" {
            legacy_fixture()
        } else {
            fixture()
        };
        let mut candidate = old.clone();
        edit(&mut candidate);
        let store = Store::new(Some(old.clone()));
        let rows = Rows::new(vec![row(located(HostedState::Bound))]);
        let selected = select(candidate, &store, &rows, &Holds::empty(), false)
            .await
            .into_hosts();
        assert_eq!(Projection::of(&selected), Projection::of(&old), "{name}");
        assert_eq!(
            reason(&selected),
            Some("session_hosts_migration_refused"),
            "{name}"
        );
        assert!(store.saved.borrow().is_empty(), "{name}");
    }
}

fn unmapped(hosts: &mut BootSessionHosts) {
    hosts.channels.clear();
    hosts.config.herdr.channels.clear();
}

#[tokio::test]
async fn migration_approves_matching_remote_mirror_mapping() {
    const ROW_BLOCKER: &str = "channel 41 row 123";
    const HOLD_BLOCKER: &str = "channel 41 unresolved hold";
    let matching = located(HostedState::Bound);
    let mut other_socket = matching.clone();
    let HostedRecord::Known(other) = &mut other_socket else {
        unreachable!();
    };
    other.location.as_mut().unwrap().socket_addr = "/fixture/other.sock".into();
    let mirror = Some("mirror-node");
    for (name, local_node, record, held, blocker) in [
        (
            "same remote execution",
            mirror,
            matching.clone(),
            false,
            None,
        ),
        (
            "local execution",
            Some("test-node"),
            matching.clone(),
            false,
            Some(ROW_BLOCKER),
        ),
        (
            "different socket",
            mirror,
            other_socket,
            false,
            Some(ROW_BLOCKER),
        ),
        (
            "pending execution",
            mirror,
            located(HostedState::Pending),
            false,
            Some(ROW_BLOCKER),
        ),
        (
            "unknown row location",
            mirror,
            HostedRecord::Known(Box::new(record(
                &owner("41"),
                "unlocated",
                HostedState::Pending,
            ))),
            false,
            Some(ROW_BLOCKER),
        ),
        (
            "unknown local node",
            None,
            matching.clone(),
            false,
            Some(ROW_BLOCKER),
        ),
        (
            "unresolved hold",
            mirror,
            matching,
            true,
            Some(HOLD_BLOCKER),
        ),
    ] {
        let mut candidate = fixture();
        candidate.local_node = local_node.map(str::to_owned);
        candidate
            .config
            .herdr
            .endpoints
            .get_mut("one")
            .unwrap()
            .mode = EndpointMode::UserDefault;
        let mut old = candidate.clone();
        unmapped(&mut old);
        let store = Store::new(Some(old.clone()));
        let rows = Rows::new(vec![row(record)]);
        let holds = Holds::new(Ok(if held { vec![CHANNEL] } else { vec![] }));

        let selected = select(candidate.clone(), &store, &rows, &holds, false)
            .await
            .into_hosts();

        assert_eq!(
            reason(&selected),
            blocker.map(|_| "session_hosts_migration_refused"),
            "{name}"
        );
        if let Some(blocker) = blocker {
            assert_eq!(selected.migration().unwrap().blockers, [blocker], "{name}");
            assert_eq!(Projection::of(&selected), Projection::of(&old), "{name}");
            assert!(store.saved.borrow().is_empty(), "{name}");
        } else {
            let expected = Projection::of(&candidate);
            assert_eq!(Projection::of(&selected), expected, "{name}");
            assert_eq!(*store.saved.borrow(), [expected], "{name}");
        }
    }
}

// A remote user_default endpoint has no local socket path; the Bound row keeps the remote one.
#[test]
fn migration_remote_user_default_logical_socket_matches_bound_remote_row() {
    use EndpointMode::{LegacyDedicated as Legacy, UserDefault as User};
    let HostedRecord::Known(mut bound) = located(HostedState::Bound) else {
        unreachable!();
    };
    bound.location.as_mut().unwrap().socket_addr = "/Users/remote/herdr.sock".into();
    for (node, socket, mode, blocked) in [
        ("mirror-node", "", User, false),
        ("test-node", "", User, true),
        ("mirror-node", "/fixture/herdr.sock", User, true),
        ("mirror-node", "", Legacy, true),
    ] {
        let mut new = remap(fixture(), socket);
        new.local_node = Some(node.into());
        new.config.herdr.endpoints.get_mut("one").unwrap().mode = mode;
        let mut old = new.clone();
        unmapped(&mut old);
        let row = row(HostedRecord::Known(bound.clone()));
        assert_eq!(
            blocks(&row, &old, &new),
            blocked,
            "{node} {socket} {mode:?}"
        );
    }
}

// Removing only a channel's mapping lets its Bound local Claude execution return to tmux on its
// first turn; any other row, or any other change to the endpoint it runs on, still refuses.
#[tokio::test]
async fn migration_mapping_removal_alone_approves_only_a_bound_local_claude_row() {
    let old = fixture();
    let mut candidate = old.clone();
    unmapped(&mut candidate);
    let store = Store::new(Some(old.clone()));
    let rows = Rows::new(vec![row(located(HostedState::Bound))]);
    let selected = select(candidate.clone(), &store, &rows, &Holds::empty(), false)
        .await
        .into_hosts();
    assert_eq!(Projection::of(&selected), Projection::of(&candidate));
    assert_eq!(reason(&selected), None);

    let codex = || {
        let mut record = located(HostedState::Bound);
        if let HostedRecord::Known(known) = &mut record {
            known.owner.provider = "codex".into();
        }
        record
    };
    type Case = (&'static str, fn(&mut BootSessionHosts), HostedRecord);
    let cases: [Case; 8] = [
        ("pending", |_| {}, located(HostedState::Pending)),
        ("codex", |_| {}, codex()),
        (
            "socket",
            |h| {
                h.config.herdr.endpoints.get_mut("one").unwrap().socket_path =
                    "/fixture/new.sock".into();
            },
            located(HostedState::Bound),
        ),
        (
            "named session",
            |h| {
                h.config
                    .herdr
                    .endpoints
                    .get_mut("one")
                    .unwrap()
                    .herdr_session = "new-session".into();
            },
            located(HostedState::Bound),
        ),
        (
            "home",
            |h| {
                h.config.herdr.endpoints.get_mut("one").unwrap().herdr_home =
                    "/fixture/new-home".into();
            },
            located(HostedState::Bound),
        ),
        (
            "mode",
            |h| {
                h.config.herdr.endpoints.get_mut("one").unwrap().mode = EndpointMode::UserDefault;
            },
            located(HostedState::Bound),
        ),
        (
            "endpoint node",
            |h| {
                h.config
                    .herdr
                    .endpoints
                    .get_mut("one")
                    .unwrap()
                    .execution_node = "another-node".into();
            },
            located(HostedState::Bound),
        ),
        (
            "local node",
            |h| h.local_node = Some("another-node".into()),
            located(HostedState::Bound),
        ),
    ];
    for (name, edit, record) in cases {
        let old = if name == "mode" {
            legacy_fixture()
        } else {
            old.clone()
        };
        let mut candidate = old.clone();
        unmapped(&mut candidate);
        edit(&mut candidate);
        let store = Store::new(Some(old.clone()));
        let rows = Rows::new(vec![row(record)]);
        let selected = select(candidate, &store, &rows, &Holds::empty(), false)
            .await
            .into_hosts();
        assert_eq!(Projection::of(&selected), Projection::of(&old), "{name}");
        assert_eq!(
            reason(&selected),
            Some("session_hosts_migration_refused"),
            "{name}"
        );
        assert!(store.saved.borrow().is_empty(), "{name}");
    }
}

#[tokio::test]
async fn migration_hold_blocks_even_without_rows_and_hold_failure_is_unverified() {
    for (held, expected) in [
        (Ok(vec![CHANNEL]), "session_hosts_migration_refused"),
        (
            Err("hold lookup unavailable".into()),
            "session_hosts_migration_unverified",
        ),
    ] {
        let mut old = fixture();
        old.config.herdr.endpoints.get_mut("one").unwrap().mode = EndpointMode::UserDefault;
        let store = Store::new(Some(old.clone()));
        let rows = Rows::new(Vec::new());
        let holds = Holds::new(held);
        let selected = select(
            remap(old.clone(), "/fixture/new.sock"),
            &store,
            &rows,
            &holds,
            false,
        )
        .await
        .into_hosts();
        assert_eq!(Projection::of(&selected), Projection::of(&old));
        assert_eq!(reason(&selected), Some(expected));
        assert_eq!(holds.calls.get(), 1);
        assert!(store.saved.borrow().is_empty());
    }
    let mut old = fixture();
    old.config.herdr.endpoints.get_mut("one").unwrap().mode = EndpointMode::UserDefault;
    let candidate = remap(old.clone(), "/fixture/new.sock");
    let store = Store::new(Some(old));
    let holds = Holds::new(Ok(Vec::new()));
    let selected = select(
        candidate.clone(),
        &store,
        &Rows::new(Vec::new()),
        &holds,
        false,
    )
    .await
    .into_hosts();
    assert_eq!(Projection::of(&selected), Projection::of(&candidate));
    assert_eq!(reason(&selected), None);
    assert_eq!(holds.calls.get(), 1);
    assert_eq!(store.saved.borrow().len(), 1);
}

#[tokio::test]
async fn migration_read_only_cli_uses_approved_hosts_and_never_seeds_or_saves() {
    let old = fixture();
    let candidate = remap(old.clone(), "/fixture/new.sock");
    let rows = Rows::new(Vec::new());
    let holds = Holds::new(Err("CLI does not approve migrations".into()));
    let store = Store::new(Some(old.clone()));
    let selected = select(candidate.clone(), &store, &rows, &holds, true)
        .await
        .into_hosts();
    assert_eq!(Projection::of(&selected), Projection::of(&old));
    assert_eq!(reason(&selected), Some("session_hosts_migration_pending"));
    assert!(store.saved.borrow().is_empty());
    let absent = Store::new(None);
    let selected = select(candidate.clone(), &absent, &rows, &holds, true)
        .await
        .into_hosts();
    assert_eq!(Projection::of(&selected), Projection::of(&candidate));
    assert!(absent.saved.borrow().is_empty());
    assert!(rows.requested.borrow().is_empty());
    assert_eq!(holds.calls.get(), 0);
}

fn snapshot(schema: u64, hosts: &BootSessionHosts) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({"schema": schema, "projection": Projection::of(hosts)}))
        .unwrap()
}

fn known(loaded: Loaded) -> (BootSessionHosts, Option<&'static str>) {
    match loaded {
        Loaded::Known(hosts, warning) => (hosts, warning),
        Loaded::Missing => panic!("expected known snapshot, found absent"),
        Loaded::Unavailable(reason) => panic!("expected known snapshot: {reason}"),
    }
}

#[test]
fn migration_file_store_old_schema_decodes_same_hosts_and_new_schema_is_not_corrupt() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let temp = tempfile::tempdir().unwrap();
    let store = FileApprovalStore(Some(temp.path().to_owned()));
    let candidate = legacy_fixture();
    let path = temp.path().join("current.json");
    let mut old: serde_json::Value = serde_json::from_slice(&snapshot(0, &candidate)).unwrap();
    old["projection"]["local_node"] = serde_json::json!(" test-node ");
    old["projection"]["hosts"]["claude_guard_channels"] = serde_json::json!([41]);
    std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
    let (decoded, warning) = known(store.load());
    assert_eq!(Projection::of(&decoded), Projection::of(&candidate));
    assert_eq!(warning, None);
    assert_eq!(
        decoded.config().herdr.endpoints["one"].mode,
        EndpointMode::LegacyDedicated
    );
    let before = crate::services::session_host::HerdrRegistry::build(&candidate);
    let after = crate::services::session_host::HerdrRegistry::build(&decoded);
    assert!(!before.is_empty());
    assert_eq!(before.is_empty(), after.is_empty());
    assert_eq!(before.sole_host().is_some(), after.sole_host().is_some());
    let HostedRecord::Known(row) = located(HostedState::Bound) else {
        panic!("fixture must contain a located Bound record");
    };
    assert!(before.view(&row).is_some());
    assert!(after.view(&row).is_some());
    std::fs::write(
        &path,
        br#"{"schema": 999, "projection": "unknown newer layout"}"#,
    )
    .unwrap();
    assert!(matches!(
        store.load(),
        Loaded::Unavailable("approval_snapshot_newer")
    ));
}

#[tokio::test]
async fn migration_refuses_retired_candidate_and_legacy_snapshot_installation() {
    let user = fixture();
    let legacy = legacy_fixture();
    let mut explicit = serde_json::to_value(Projection::of(&legacy)).unwrap();
    explicit["hosts"]["herdr"]["endpoints"]["one"]["mode"] = serde_json::json!("legacy_dedicated");
    let explicit = serde_json::from_value::<Projection>(explicit)
        .unwrap()
        .into_hosts()
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let file = FileApprovalStore(Some(temp.path().to_owned()));
    let previous = snapshot(0, &legacy);
    std::fs::write(temp.path().join("current.json"), &previous).unwrap();
    let (omitted, warning) = known(file.load());
    assert_eq!(warning, None);
    assert_eq!(
        omitted.config().herdr.endpoints["one"].mode,
        EndpointMode::LegacyDedicated
    );

    for (candidate, approved, read_only, live, pending, installable, why, writes) in [
        (
            explicit.clone(),
            None,
            false,
            false,
            Ok(vec![]),
            false,
            Some("legacy_dedicated_retired"),
            0,
        ),
        (
            explicit,
            Some(user.clone()),
            false,
            false,
            Ok(vec![]),
            true,
            Some("legacy_dedicated_retired"),
            0,
        ),
        (
            user.clone(),
            Some(omitted.clone()),
            true,
            false,
            Ok(vec![]),
            false,
            Some("session_hosts_migration_pending"),
            0,
        ),
        (
            user.clone(),
            Some(omitted.clone()),
            false,
            true,
            Ok(vec![]),
            false,
            Some("session_hosts_migration_refused"),
            0,
        ),
        (
            user.clone(),
            Some(omitted.clone()),
            false,
            false,
            Ok(vec![CHANNEL]),
            false,
            Some("session_hosts_migration_refused"),
            0,
        ),
        (
            user.clone(),
            Some(omitted.clone()),
            false,
            false,
            Err("hold inventory unreadable".into()),
            false,
            Some("session_hosts_migration_unverified"),
            0,
        ),
        (
            user.clone(),
            Some(omitted),
            false,
            false,
            Ok(vec![]),
            true,
            None,
            1,
        ),
        (user.clone(), None, false, false, Ok(vec![]), true, None, 1),
    ] {
        let store = Store::new(approved);
        let rows = Rows::new(if live {
            vec![row(located(HostedState::Bound))]
        } else {
            vec![]
        });
        let holds = Holds::new(pending);
        let selected = select(candidate, &store, &rows, &holds, read_only).await;
        assert_eq!(selected.check_installable().is_ok(), installable, "{why:?}");
        assert_eq!(store.saved.borrow().len(), writes);
        assert_eq!(
            selected.diagnostic.as_ref().map(|notice| notice.reason),
            why
        );
        if installable {
            assert_eq!(Projection::of(selected.hosts()), Projection::of(&user));
        } else {
            let refused = super::super::install_selected(selected)
                .unwrap_err()
                .to_string();
            assert!(
                refused.contains("legacy_dedicated endpoint installation refused"),
                "{refused}"
            );
        }
    }
    assert_eq!(
        std::fs::read(temp.path().join("current.json")).unwrap(),
        previous
    );
}

#[cfg(unix)]
#[tokio::test]
async fn migration_failed_publication_keeps_server_and_read_only_cli_on_old_generation() {
    for cleanup in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let store = FileApprovalStore(Some(temp.path().to_owned()));
        let old = fixture();
        store.save(&old).unwrap();
        let candidate = remap(old.clone(), "/fixture/new.sock");
        if cleanup {
            super::super::approval_store::FAIL_CLEANUP_SYNC.with(|fault| fault.set(true));
        } else {
            super::super::approval_store::FAIL_CURRENT_SYNC.with(|fault| fault.set(true));
        }
        let selected = select(
            candidate.clone(),
            &store,
            &Rows::new(vec![]),
            &Holds::empty(),
            false,
        )
        .await
        .into_hosts();
        assert_eq!(Projection::of(&selected), Projection::of(&old));
        assert_eq!(reason(&selected), Some("approval_snapshot_not_durable"));
        assert!(
            String::from_utf8(std::fs::read(temp.path().join("current.json")).unwrap())
                .unwrap()
                .contains("new.sock"),
            "fault happened after publication"
        );
        let (loaded, warning) = known(store.load());
        assert_eq!(Projection::of(&loaded), Projection::of(&old));
        assert_eq!(warning, Some("approval_snapshot_not_durable"));
        let counted = CountWrites {
            inner: &store,
            writes: Cell::new(0),
        };
        let cli = select(
            candidate,
            &counted,
            &Rows::new(vec![]),
            &Holds::empty(),
            true,
        )
        .await
        .into_hosts();
        assert_eq!(Projection::of(&cli), Projection::of(&old));
        assert_eq!(
            counted.writes.get(),
            0,
            "the read-only CLI must not repair a pending commit"
        );
    }
}

#[tokio::test]
async fn migration_interrupted_update_retries_commit_and_keeps_live_guard() {
    for (retry_changed, live) in [(true, false), (false, false), (true, true)] {
        let temp = tempfile::tempdir().unwrap();
        let store = FileApprovalStore(Some(temp.path().to_owned()));
        let old = fixture();
        store.save(&old).unwrap();
        let proposed = remap(old.clone(), "/fixture/new.sock");
        super::super::approval_store::FAIL_CLEANUP_SYNC.with(|fault| fault.set(true));
        assert!(store.save(&proposed).is_err());
        let marker: serde_json::Value =
            serde_json::from_slice(&std::fs::read(temp.path().join("pending")).unwrap()).unwrap();
        assert_eq!(
            marker,
            serde_json::json!({"state": "pending", "had_previous": true})
        );
        let (loaded, warning) = known(store.load());
        assert_eq!(Projection::of(&loaded), Projection::of(&old));
        assert_eq!(warning, Some("approval_snapshot_not_durable"));
        let retry = if retry_changed { proposed } else { old.clone() };
        let rows = Rows::new(if live {
            vec![row(located(HostedState::Bound))]
        } else {
            Vec::new()
        });
        let counted = CountWrites {
            inner: &store,
            writes: Cell::new(0),
        };
        let selected = select(retry.clone(), &counted, &rows, &Holds::empty(), false)
            .await
            .into_hosts();
        assert_eq!(
            counted.writes.get(),
            usize::from(!live),
            "pending update recovery must attempt exactly one commit"
        );
        let expected = if live { &old } else { &retry };
        assert_eq!(Projection::of(&selected), Projection::of(expected));
        assert_eq!(
            reason(&selected),
            live.then_some("session_hosts_migration_refused")
        );
        assert!(!selected.admission_stopped());
        assert_eq!(rows.requested.borrow().len(), usize::from(retry_changed));
        if live {
            let (loaded, warning) = known(store.load());
            assert_eq!(Projection::of(&loaded), Projection::of(&old));
            assert_eq!(warning, Some("approval_snapshot_not_durable"));
        } else {
            assert_eq!(
                std::fs::read(temp.path().join("pending")).unwrap(),
                b"committed"
            );
            let (loaded, warning) = known(store.load());
            assert_eq!(Projection::of(&loaded), Projection::of(&retry));
            assert_eq!(warning, None);
        }
    }
}

#[tokio::test]
async fn migration_unavailable_pending_marker_requires_snapshot_and_marker_repair() {
    let temp = tempfile::tempdir().unwrap();
    let store = FileApprovalStore(Some(temp.path().to_owned()));
    let candidate = fixture();
    std::fs::write(temp.path().join("current.json"), snapshot(1, &candidate)).unwrap();
    std::fs::write(
        temp.path().join("pending"),
        br#"{"state":"pending","had_previous":true}"#,
    )
    .unwrap();
    let counted = CountWrites {
        inner: &store,
        writes: Cell::new(0),
    };
    let rows = Rows::new(Vec::new());
    let selected = select(candidate, &counted, &rows, &Holds::empty(), false)
        .await
        .into_hosts();
    assert!(selected.admission_stopped());
    assert_eq!(reason(&selected), Some("approval_snapshot_not_durable"));
    assert_eq!(counted.writes.get(), 0);
    assert!(rows.requested.borrow().is_empty());
    let action = &selected.migration().unwrap().action;
    assert!(
        !action.contains("Restart to retry"),
        "unavailable_pending_recovery_requires_repair_contract: {action}"
    );
    for name in ["previous.json", "current.json", "pending"] {
        assert!(action.contains(&temp.path().join(name).display().to_string()));
    }
    assert!(action.contains("Restore") && action.contains("repair or remove"));
    assert!(action.contains("restart"));
}

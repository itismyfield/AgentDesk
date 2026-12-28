use std::cell::{Cell, RefCell};

use super::*;
use crate::config::session_hosts::approval_store::FileApprovalStore;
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
    async fn rows(
        &self,
        channels: &BTreeSet<u64>,
        _: &[ChannelEndpoint],
    ) -> Result<Vec<MigrationRow>, String> {
        self.requested.borrow_mut().push(channels.clone());
        self.result
            .replace(Err("unexpected second row lookup".into()))
    }
}

fn fixture() -> BootSessionHosts {
    on_core("herdr_core")
}

fn remap(mut hosts: BootSessionHosts, socket: &str) -> BootSessionHosts {
    hosts
        .config
        .herdr_core
        .endpoints
        .get_mut("one")
        .unwrap()
        .socket_path = socket.into();
    hosts.cores.get_mut(&CHANNEL).unwrap().socket_path = socket.into();
    hosts
}

fn located(state: HostedState) -> HostedRecord {
    let mut value = record(&owner(&CHANNEL.to_string()), "migration-execution", state);
    value.location = Some(
        crate::db::dispatched_sessions::hosted_execution::HostedLocation {
            host: "herdr_core".into(),
            execution_node: "test-node".into(),
            endpoint_config_key: "one".into(),
            socket_addr: "/fixture/core.sock".into(),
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
    let mut old = record(&owner("41"), "old-execution", HostedState::Bound);
    old.location.as_mut().unwrap().host = "herdr".into();
    let mut pending = record(&owner("41"), "old-pending", HostedState::Pending);
    pending.launch = None;
    let decode = |record| HostedRecord::decode(Some(&serde_json::to_value(record).unwrap()));
    for (name, value, refuses) in [
        ("retired host bound", decode(old), false),
        ("retired host unplaced", decode(pending), false),
        (
            "hc pending",
            decode(record(&owner("41"), "n", HostedState::Pending)),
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
        let selected = select(candidate.clone(), &store, &rows, false)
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

fn on_core(host: &str) -> BootSessionHosts {
    let hosts = serde_json::json!({host: {
        "endpoints": {"one": {"execution_node": "test-node", "socket_path": "/fixture/core.sock"}},
        "channels": {"41": "one"}
    }});
    Projection {
        hosts: serde_json::from_value(hosts).unwrap(),
        local_node: Some("test-node".into()),
    }
    .into_hosts()
    .unwrap()
}

#[tokio::test]
async fn first_assignment_admits_a_session_already_on_that_core() {
    let new = fixture();
    let mut old = fixture();
    old.config.herdr_core.channels.clear();
    old.cores.clear();
    let store = Store::new(Some(old));
    let rows = Rows::new(vec![row(located(HostedState::Bound))]);
    let selected = select(new.clone(), &store, &rows, false).await.into_hosts();
    assert_eq!(reason(&selected), None);
    assert_eq!(*selected, new);
}

#[tokio::test]
async fn saved_engine_keeps_the_live_socket_during_first_assignment() {
    use crate::services::session_host::{HostKind, thread_host};
    use crate::services::tui_o::cutover::test_override::isolated_binding_case;
    if !isolated_binding_case(concat!(
        module_path!(),
        "::saved_engine_keeps_the_live_socket_during_first_assignment"
    )) {
        return;
    }
    let mut old = fixture();
    old.cores.clear();
    old.config.herdr_core.channels.clear();
    let config = serde_json::from_value(serde_json::json!({
        "server": {}, "cluster": {"instance_id": "test-node"},
        "agents": [
            {"id": "one", "name": "one", "channels": {
                "claude": {"id": "41", "runtime": "tui"}, "codex": {"id": "42", "runtime": "tui"}}},
            {"id": "other", "name": "other", "channels": {"claude": {"id": "43", "runtime": "tui"}}}
        ],
        "session_hosts": {
            "herdr_core": {"default_endpoint": "one", "endpoints": {
                "one": {"execution_node": "test-node", "socket_path": "/fixture/new.sock"}}},
            "rex": {"channels": {"43": "two"}, "endpoints": {
                "two": {"execution_node": "test-node", "socket_path": "/fixture/rex.sock"}}}
        }
    }))
    .unwrap();
    let new = BootSessionHosts::from_config(&config).unwrap();
    let rows = Rows::new(vec![row(located(HostedState::Bound))]);
    let store = Store::new(Some(old));
    let selected = select_for_boot(new.clone(), &store, &rows).await;
    assert_eq!(
        selected.hosts().core_endpoint(43).unwrap().host,
        HostKind::Rex
    );
    let _boot = super::super::force_selected_for_test(selected);
    thread_host::install_choices([(CHANNEL, HostKind::HerdrCore)].into());
    let route = thread_host::reattach_route(CHANNEL).unwrap();
    assert_eq!(
        route.endpoint.socket_path,
        std::path::Path::new("/fixture/core.sock")
    );
    let rows = Rows::new(vec![row(located(HostedState::Retired))]);
    let saved = store.saved.borrow()[0].clone().into_hosts().unwrap();
    let retry = select_for_boot(new.clone(), &Store::new(Some(saved)), &rows).await;
    assert_eq!(retry.hosts(), &new);
}

#[tokio::test]
async fn a_live_channel_does_not_block_other_default_assignments() {
    let mut empty = fixture();
    empty.cores.clear();
    empty.config.herdr_core.channels.clear();
    for (old, mut candidate, host) in [
        (empty, fixture(), "rex"),
        (on_core("rex"), fixture(), "rex"),
    ] {
        let hc = &mut candidate.config.herdr_core;
        hc.default_endpoint = hc.channels.remove("41");
        candidate
            .cores
            .insert(42, candidate.cores[&CHANNEL].clone());
        let mut live = located(HostedState::Bound);
        let HostedRecord::Known(record) = &mut live else {
            unreachable!()
        };
        record.location.as_mut().unwrap().host = host.into();
        let store = Store::new(Some(old.clone()));
        let rows = Rows::new(vec![row(live)]);
        let selected = select(candidate.clone(), &store, &rows, false)
            .await
            .into_hosts();
        assert_eq!(selected.migration().unwrap().channels, [CHANNEL]);
        assert_eq!(selected.core_endpoint(CHANNEL), old.core_endpoint(CHANNEL));
        assert_eq!(selected.core_endpoint(42), candidate.core_endpoint(42));
        let saved = store.saved.borrow()[0].clone().into_hosts().unwrap();
        assert_eq!(saved, *selected);
        let retry = select(
            candidate.clone(),
            &Store::new(Some(saved)),
            &Rows::new(vec![]),
            false,
        )
        .await
        .into_hosts();
        assert_eq!(*retry, candidate);
    }
}

#[tokio::test]
async fn a_core_a_channel_was_moved_to_keeps_its_socket_while_the_session_lives() {
    let hosts = |rex: &str| {
        let core = |socket: &str| serde_json::json!({"one": {"execution_node": "test-node", "socket_path": socket}});
        let hosts = serde_json::json!({
            "herdr_core": {"endpoints": core("/fixture/core.sock"), "channels": {"41": "one"}},
            "rex": {"endpoints": core(rex)}
        });
        let hosts = serde_json::from_value(hosts).unwrap();
        let local_node = Some("test-node".into());
        Projection { hosts, local_node }.into_hosts().unwrap()
    };
    let (old, new) = (
        hosts("/fixture/rex-old.sock"),
        hosts("/fixture/rex-new.sock"),
    );
    for (state, refuses) in [(HostedState::Bound, true), (HostedState::Retired, false)] {
        let mut moved = located(state);
        let HostedRecord::Known(record) = &mut moved else {
            unreachable!();
        };
        let at = record.location.as_mut().unwrap();
        (at.host, at.endpoint_config_key) = ("rex".into(), "one".into());
        at.socket_addr = "/fixture/rex-old.sock".into();
        let (store, rows) = (Store::new(Some(old.clone())), Rows::new(vec![row(moved)]));
        let selected = select(new.clone(), &store, &rows, false).await.into_hosts();
        let refused = refuses.then_some("session_hosts_migration_refused");
        assert_eq!(reason(&selected), refused, "{state:?}");
        assert_eq!(
            *selected,
            if refuses { old.clone() } else { new.clone() },
            "{state:?}"
        );
    }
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
fn migration_file_store_round_trips_core_and_recognizes_newer_schema() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let temp = tempfile::tempdir().unwrap();
    let store = FileApprovalStore(
        Some(temp.path().to_owned()),
        crate::services::discord::runtime_store::atomic_write,
    );
    let candidate = fixture();
    let path = temp.path().join("current.json");
    let mut old: serde_json::Value = serde_json::from_slice(&snapshot(1, &candidate)).unwrap();
    old["projection"]["hosts"]["herdr"]["idle_workspace_minutes"] = serde_json::json!(360);
    old["projection"]["local_node"] = serde_json::json!(" test-node ");
    std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
    let (decoded, warning) = known(store.load());
    assert_eq!(Projection::of(&decoded), Projection::of(&candidate));
    assert_eq!(warning, None);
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
async fn migration_refuses_unknown_engine_in_snapshot() {
    let user = fixture();
    let temp = tempfile::tempdir().unwrap();
    let file = FileApprovalStore(
        Some(temp.path().to_owned()),
        crate::services::discord::runtime_store::atomic_write,
    );
    let path = temp.path().join("current.json");
    let mut persisted: serde_json::Value = serde_json::from_slice(&snapshot(1, &user)).unwrap();
    persisted["projection"]["hosts"]["unknown"] = serde_json::json!({});
    assert!(serde_json::from_value::<Projection>(persisted["projection"].clone()).is_err());
    let bytes = serde_json::to_vec(&persisted).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let selected = select(user.clone(), &file, &Rows::new(vec![]), false)
        .await
        .into_hosts();
    assert!(selected.admission_stopped());
    assert_eq!(reason(&selected), Some("approval_snapshot_corrupt"));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[cfg(unix)]
#[tokio::test]
async fn migration_failed_publication_keeps_server_and_read_only_cli_on_old_generation() {
    for cleanup in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let store = FileApprovalStore(
            Some(temp.path().to_owned()),
            crate::services::discord::runtime_store::atomic_write,
        );
        let old = fixture();
        store.save(&old).unwrap();
        let candidate = remap(old.clone(), "/fixture/new.sock");
        if cleanup {
            super::super::approval_store::FAIL_CLEANUP_SYNC.with(|fault| fault.set(true));
        } else {
            super::super::approval_store::FAIL_CURRENT_SYNC.with(|fault| fault.set(true));
        }
        let selected = select(candidate.clone(), &store, &Rows::new(vec![]), false)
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
        let cli = select(candidate, &counted, &Rows::new(vec![]), true)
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
        let store = FileApprovalStore(
            Some(temp.path().to_owned()),
            crate::services::discord::runtime_store::atomic_write,
        );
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
        let selected = select(retry.clone(), &counted, &rows, false)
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
    let store = FileApprovalStore(
        Some(temp.path().to_owned()),
        crate::services::discord::runtime_store::atomic_write,
    );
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
    let selected = select(candidate, &counted, &rows, false).await.into_hosts();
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

#[tokio::test]
async fn refused_configuration_does_not_route_to_the_old_approved_endpoint() {
    use crate::config::session_hosts::{core_endpoint, force_selected_for_test};
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::session_host::thread_host::{self, PolicyHost};

    let approved = fixture();
    let mut candidate = approved.clone();
    candidate.cores.remove(&CHANNEL);
    candidate
        .held
        .insert(CHANNEL, "channel is not registered".into());
    let store = Store::new(Some(approved.clone()));
    let rows = Rows::new(vec![row(located(HostedState::Bound))]);
    let selection = select(candidate, &store, &rows, false).await;
    assert_eq!(
        selection.hosts().core_endpoint(CHANNEL),
        approved.core_endpoint(CHANNEL)
    );
    let _boot = force_selected_for_test(selection);
    let _relation = force_relation_for_test(CHANNEL, Relation::NotChild);
    assert!(core_endpoint(CHANNEL).is_none());
    assert!(matches!(
        thread_host::parent_policy(CHANNEL),
        PolicyHost::Unknown(_)
    ));
}

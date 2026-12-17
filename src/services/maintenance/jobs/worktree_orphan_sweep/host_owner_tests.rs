use super::git_pointer_fallback_tests::with_worktree;
use super::live_owners::{paths_from, with_sessions};
use super::{Config, SweepReport, sweep_with_owners};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedObservation, HostedState, test_support as hosted,
};
use crate::services::platform::tmux::session_inventory::{EmptyReason, Inventory};
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};
use serde_json::json;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

fn sweep(path: &Path, owners: Option<HashSet<String>>) -> SweepReport {
    let config = Config {
        worktrees_root: path.parent().unwrap().into(),
        dry_run: false,
    };
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(sweep_with_owners(
            &config,
            SweepReport::default(),
            &HashSet::new(),
            owners,
        ))
        .unwrap()
}

fn herdr_answer(rig: &HerdrRig, cwd: &Path, foreground: Option<&Path>) {
    rig.show_panes(&[PANE]);
    rig.answer(
        "pane.get",
        json!({"type":"pane_info","pane":{
            "pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","revision":1,
            "cwd":cwd,"foreground_cwd":foreground
        }}),
    );
}

fn no_server() -> Inventory {
    Inventory::Empty(EmptyReason::NoServer(PathBuf::from("/absent")))
}

#[test]
fn sweep_without_tmux_server_still_deletes_unowned_stale_worktree() {
    for inventory in [
        no_server(),
        Inventory::Empty(EmptyReason::MissingSocket("/absent".into())),
    ] {
        with_worktree(|path| {
            let retired = hosted::record(&hosted::owner("42"), "old", HostedState::Retired);
            let lookup = HostedLookup::Found(HostedObservation::for_test(
                42,
                Some(hosted::wire(&retired)),
            ));
            let owners = paths_from(&inventory, |_| None).and_then(|paths| {
                with_sessions(paths, vec![(Some(path.display().to_string()), lookup)])
            });
            let report = sweep(&path, owners);
            assert_eq!(report.removed_dirs, 1);
            assert!(!path.exists());
        });
    }
}

#[test]
fn sweep_keeps_worktree_used_by_live_herdr_execution() {
    with_worktree(|path| {
        let rig = HerdrRig::start();
        let registry = rig.registry_on_this_thread();
        herdr_answer(&rig, &path, None);
        let recorded = path.with_file_name("wt-recorded");
        std::fs::create_dir(&recorded).unwrap();
        let mut owner = hosted::owner("42");
        owner.owner_node = NODE.into();
        let mut record = hosted::record(&owner, "live", HostedState::Bound);
        let location = record.location.as_mut().unwrap();
        location.execution_node = NODE.into();
        location.endpoint_config_key = KEY.into();
        location.socket_addr = rig.socket().display().to_string();
        location.named_session = SESSION.into();
        location.pane_id = PANE.into();
        let lookup =
            HostedLookup::Found(HostedObservation::for_test(42, Some(hosted::wire(&record))));
        let owners = paths_from(&Inventory::Sessions(vec![]), |_| None).and_then(|paths| {
            with_sessions(paths, vec![(Some(recorded.display().to_string()), lookup)])
        });
        let report = sweep(&path, owners);
        assert!(path.is_dir() && recorded.is_dir());
        assert!(report.scanned_dirs > 0);
        assert_eq!(report.orphan_count, 0);
        drop(registry);
    });
}

#[test]
fn sweep_keeps_live_host_path_nested_under_worktree() {
    with_worktree(|path| {
        let nested = path.join("src");
        std::fs::create_dir(&nested).unwrap();
        let alias = path.with_file_name("alias");
        std::os::unix::fs::symlink(&nested, &alias).unwrap();
        let rig = HerdrRig::start();
        let registry = rig.registry_on_this_thread();
        herdr_answer(&rig, Path::new("/other"), Some(&alias));
        let report = sweep(&path, paths_from(&no_server(), |_| None));
        assert!(report.scanned_dirs > 0);
        assert_eq!(report.orphan_count, 0);
        assert!(nested.is_dir());
        drop(registry);
    });
}

#[test]
fn sweep_keeps_service_auth_worktree_after_tmux_retirement() {
    for name in ["AgentDesk-dcserver-release-manual", "adk-login-claude-work"] {
        with_worktree(|path| {
            let inventory = Inventory::Sessions(vec![name.into(), "unrelated".into()]);
            let owners = paths_from(&inventory, |session| {
                (session == name).then(|| path.clone())
            });
            let report = sweep(&path, owners);
            assert!(report.scanned_dirs > 0);
            assert_eq!(report.orphan_count, 0);
            assert!(path.is_dir());
        });
    }
}

#[test]
fn sweep_skips_deletion_when_host_owner_inventory_is_unknown() {
    with_worktree(|path| {
        let check = |owners| {
            let report = sweep(&path, owners);
            assert_eq!(report.scanned_dirs, 0);
            assert!(path.is_dir());
        };
        check(paths_from(&Inventory::ProbeFailed("denied".into()), |_| {
            None
        }));
        check(with_sessions(
            HashSet::new(),
            vec![(None, HostedLookup::Unknown("invalid".into()))],
        ));
        let rig = HerdrRig::start();
        let registry = rig.registry_on_this_thread();
        rig.show_panes(&[PANE]);
        check(paths_from(&Inventory::Sessions(vec![]), |_| None));
        herdr_answer(&rig, Path::new("relative"), None);
        check(paths_from(&no_server(), |_| None));
        drop(registry);
    });
}

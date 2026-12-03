use super::*;
use crate::services::discord::runtime_store::durable_probe::{Gate, Plan, Step, Watch};
use adk_test_support::test_support::wait::{WAIT_CAP, join_within};
use std::sync::Arc;

fn parent_sync_failure(path: &std::path::Path) -> Watch {
    Watch::new(
        path,
        Plan {
            fail: vec![Step::ParentSync],
            ..Default::default()
        },
    )
}

#[test]
fn adopt_sync_failure_blocks_restored_commit() {
    let _root = TestRuntimeRootGuard::new();
    let (channel, namespace) = (727_926, "scope-727926");
    let mut seeded = owner(channel);
    seeded.enqueue(&item(921)).unwrap();
    let path = seeded.path.clone();
    let saved = std::fs::read(&path).unwrap();
    drop(seeded);
    let watch = parent_sync_failure(&path);
    assert!(Owner::adopt(path.clone(), namespace.into()).is_err());
    assert_eq!(watch.count(Step::ParentSync), 1);
    assert_eq!(watch.count(Step::CreateTemp), 0);
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    drop(watch);
    let new_dir = path.parent().unwrap().join("unsynced-ancestors");
    std::fs::create_dir(&new_dir).unwrap();
    let copied = new_dir.join(path.file_name().unwrap());
    std::fs::write(&copied, &saved).unwrap();
    for step in [Step::ConfirmFileSync, Step::Ancestors] {
        let watch = Watch::new(
            &copied,
            Plan {
                fail: vec![step],
                ..Default::default()
            },
        );
        assert!(Owner::adopt(copied.clone(), namespace.into()).is_err());
        assert_eq!(watch.count(step), 1);
        assert_eq!(watch.count(Step::CreateTemp), 0);
        assert_eq!(std::fs::read(&copied).unwrap(), saved);
    }
    assert_eq!(
        Owner::adopt(path, namespace.into())
            .unwrap()
            .snapshot
            .items
            .len(),
        1
    );
}

#[test]
fn adopt_file_replaced_during_durability_barrier_rechecks_identity() {
    let _root = TestRuntimeRootGuard::new();
    let mut owner = owner(727_927);
    owner.enqueue(&item(100)).unwrap();
    let path = owner.path.clone();
    let namespace = owner.snapshot.namespace.clone().unwrap();
    let replacement = path.with_extension("replacement");
    std::fs::copy(&path, &replacement).unwrap();
    let gate = Arc::new(Gate::default());
    let _watch = Watch::new(
        &path,
        Plan {
            block: Some(gate.clone()),
            ..Default::default()
        },
    );
    let adopt_path = path.clone();
    let adoption = std::thread::spawn(move || Owner::adopt(adopt_path, namespace));
    let entered = gate.wait_entered(std::time::Duration::from_secs(3));
    let swapped = entered.then(|| std::fs::rename(&replacement, &path));
    gate.release();
    let result = join_within(adoption, WAIT_CAP);
    assert!(entered, "adopt reached the actual directory barrier");
    swapped.unwrap().unwrap();
    assert!(
        result.is_err(),
        "identical bytes on a different inode need readoption"
    );
}

#[test]
fn commit_identical_bytes_never_bypasses_unconfirmed_sync() {
    let _root = TestRuntimeRootGuard::new();
    let mut owner = owner(727_928);
    let path = owner.path.clone();
    let replacement = path.with_extension("replacement");
    std::fs::copy(&path, &replacement).unwrap();
    std::fs::rename(&replacement, &path).unwrap();
    let watch = parent_sync_failure(&path);
    assert!(
        owner.clear_waiting().is_err(),
        "only the confirmed base may skip publication"
    );
    assert_eq!(watch.count(Step::CreateTemp), 0);
    assert!(Owner::adopt(path, owner.snapshot.namespace.clone().unwrap()).is_err());
    assert_eq!(watch.count(Step::ParentSync), 1);
}

#[test]
fn clear_sync_failure_process_restart_readopt_requires_durable_confirmation() {
    const STAGE: &str = "ADK_8526_RESTART_STAGE";
    let (channel, namespace) = (727_929, "scope-727929");
    if let Ok(stage) = std::env::var(STAGE) {
        let path = path(channel);
        if stage == "publish" {
            let mut owner = owner(channel);
            owner.enqueue(&item(100)).unwrap();
            let watch = parent_sync_failure(&path);
            assert!(owner.clear_waiting().is_err());
            assert!(
                watch
                    .events()
                    .iter()
                    .any(|event| event.step == Step::ParentSync && !event.ok)
            );
            let bytes = std::fs::read(&path).unwrap();
            assert!(
                serde_json::from_slice::<Value>(&bytes).unwrap()["items"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        } else {
            let watch = parent_sync_failure(&path);
            assert!(Owner::adopt(path.clone(), namespace.into()).is_err());
            assert_eq!(watch.count(Step::ParentSync), 1);
            assert_eq!(watch.count(Step::CreateTemp), 0);
            drop(watch);
            let mut adopted = Owner::adopt(path, namespace.into()).unwrap();
            adopted.clear_waiting().unwrap();
            assert!(adopted.snapshot.items.is_empty());
        }
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let exact = format!(
        "{}::clear_sync_failure_process_restart_readopt_requires_durable_confirmation",
        module_path!().split_once("::").unwrap().1
    );
    for stage in ["publish", "adopt"] {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &exact, "--nocapture"])
            .env(STAGE, stage)
            .env("AGENTDESK_ROOT_DIR", tmp.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && stdout.contains("1 passed; 0 failed"),
            "{stage}: {stdout}\n{}",
            String::from_utf8_lossy(&child.stderr)
        );
    }
}

#[test]
fn adopt_unflushed_platform_does_not_claim_durable() {
    let _root = TestRuntimeRootGuard::new();
    let mut seeded = owner(727_930);
    seeded.enqueue(&item(100)).unwrap();
    let path = seeded.path.clone();
    let namespace = seeded.snapshot.namespace.take().unwrap();
    let old = std::fs::read(&path).unwrap();
    let watch = Watch::new(
        &path,
        Plan {
            fail: vec![Step::UnflushedPlatform],
            ..Default::default()
        },
    );
    assert!(
        matches!(Owner::adopt(path.clone(), namespace), Err(error) if error.contains("durability unsupported"))
    );
    assert_eq!(watch.count(Step::UnflushedPlatform), 1);
    assert_eq!(watch.count(Step::CreateTemp), 0);
    assert_eq!(std::fs::read(path).unwrap(), old);
}

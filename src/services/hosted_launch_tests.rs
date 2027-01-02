use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedRecord, HostedState,
};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::hosted_launch::*;
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
use sqlx::PgPool;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(unix)]
#[path = "hosted_launch/clear_epoch/launch_pg_tests.rs"]
mod clear_epoch_tests;
#[cfg(unix)]
#[path = "hosted_launch/restart_resume_pg_tests.rs"]
mod restart_resume_tests;
use crate::db::dispatched_sessions::hosted_execution::test_support::{
    expected, location, owner, pending, record,
};
const CHANNEL: &str = "1479671299170000000";
const SESSION_KEY: &str = "claude/discord_0123456789abcdef/test-node:AgentDesk-claude-hosted";

use crate::services::hosted_launch::o_ready_at_for_test as o_ready_at;
#[cfg(unix)]
use crate::services::session_host::{
    HostKind, hosted_turn_launch::tests::start_session, registry::session_core_rig_tests::FakeCore,
};
#[cfg(unix)]
fn core() -> FakeCore {
    let host = FakeCore::start(HostKind::HerdrCore);
    host.world().pid = Some(std::process::id());
    host
}
#[cfg(unix)]
fn endpoint(host: &FakeCore) -> HostedLaunchEndpoint {
    HostedLaunchEndpoint {
        execution_node: "test-node".into(),
        config_key: "core".into(),
        socket_addr: host.socket().display().to_string(),
        session_name: "agentdesk".into(),
    }
}

fn launch(endpoint: Option<HostedLaunchEndpoint>) -> HostedLaunchRequest {
    HostedLaunchRequest {
        child: None,
        endpoint,
        owner: owner(CHANNEL),
        channel_id: Some(CHANNEL.parse().unwrap()),
        expected_native_session_id: None,
        resume: false,
        provider_root: None,
        resume_start: None,
    }
}

fn command(_: &PreparedIncarnation) -> Result<HostedLaunchCommand, String> {
    Ok(HostedLaunchCommand {
        cwd: "/tmp".into(),
        command: "bash launch.sh".into(),
    })
}
async fn seed_row(pool: &PgPool, raw: Option<Value>) {
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, identity_kind,
                               discord_token_hash, channel_id, hosted_execution)
         VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4)",
    )
    .bind(SESSION_KEY)
    .bind(&owner(CHANNEL).discord_token_hash)
    .bind(CHANNEL)
    .bind(raw)
    .execute(pool)
    .await
    .unwrap();
}

async fn stored(pool: &PgPool) -> Option<Value> {
    sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE session_key = $1")
        .bind(SESSION_KEY)
        .fetch_optional(pool)
        .await
        .unwrap()
        .flatten()
}

fn wire(record: &HostedExecution) -> Value {
    serde_json::to_value(record).unwrap()
}

fn decoded(raw: Option<Value>) -> HostedRecord {
    HostedRecord::decode(raw.as_ref())
}

fn store_tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut tree = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            tree.push((path, Vec::new()));
        } else {
            tree.push((path.clone(), std::fs::read(&path).unwrap()));
        }
    }
    tree.sort();
    tree
}

#[test]
fn hosted_launch_gate_needs_an_owned_ready_channel_with_a_checkpoint_and_changes_no_store() {
    use crate::services::tui_o::cutover::test_override::{
        force_candidates, force_channels, force_foreign,
    };
    use crate::services::tui_o::store::STORE_DIR_NAME;
    use crate::services::tui_o::store::rotation::CHECKPOINT_FILE;
    let (owned, other, misnamed, garbled) = (7, 8, 9, 10);
    let channels: Vec<_> = [owned, other, misnamed, garbled]
        .map(|channel| (channel, RuntimeHandoffKind::ClaudeTui))
        .into();
    let root = tempfile::tempdir().unwrap();
    let ready = |channel| o_ready_at(Some(root.path()), channel, RuntimeHandoffKind::ClaudeTui);
    let _gate = force_writer_accepts(Some(true));
    if cfg!(windows) {
        use crate::services::tui_o::store::{OStore, StoreConfig};
        let opened = OStore::open_if_enabled(&StoreConfig { enabled: true }, root.path());
        let refused = opened.err().map(|error| error.kind());
        assert_eq!(refused, Some(std::io::ErrorKind::Unsupported));
        let _owned = force_channels(&channels);
        assert!(!ready(owned));
        return;
    }
    let (store, era) = o_store_for_test(root.path(), &[owned]);
    {
        let _owned = force_channels(&channels);
        assert!(
            !ready(owned),
            "a store without a checkpoint has no baseline"
        );
    }
    let mut opened = store.open_channel(&era, owned).unwrap().unwrap();
    opened.set_binding_checkpoint(5).unwrap();
    let dir = |channel: u64| root.path().join(STORE_DIR_NAME).join(channel.to_string());
    for channel in [misnamed, garbled] {
        std::fs::create_dir_all(dir(channel)).unwrap();
    }
    let checkpoint = dir(owned).join(CHECKPOINT_FILE);
    std::fs::copy(&checkpoint, dir(misnamed).join(CHECKPOINT_FILE)).unwrap();
    std::fs::write(dir(garbled).join(CHECKPOINT_FILE), b"{").unwrap();
    let before = store_tree(root.path());

    {
        let _owned = force_channels(&channels);
        assert!(ready(owned), "owned, accepting and checkpointed");
        assert!(!ready(other), "the channel has no store");
        assert!(!ready(misnamed), "the checkpoint names another channel");
        assert!(!ready(garbled), "the checkpoint is unreadable");
        assert!(
            !o_ready_at(None, owned, RuntimeHandoffKind::ClaudeTui),
            "no runtime root"
        );
        let empty = tempfile::tempdir().unwrap();
        assert!(
            !o_ready_at(Some(empty.path()), owned, RuntimeHandoffKind::ClaudeTui),
            "no O store at all"
        );
        assert!(
            store_tree(empty.path()).len() == 1,
            "the empty root gains nothing"
        );
        let _refusing = force_writer_accepts(Some(false));
        assert!(!ready(owned), "the writer does not accept work");
    }
    {
        let _pending = force_candidates(&channels);
        assert!(!ready(owned), "the adoption is still pending");
    }
    {
        let _foreign = force_foreign(&channels, "another-node");
        assert!(!ready(owned), "another node is the O home");
    }
    assert_eq!(
        store_tree(root.path()),
        before,
        "the gate only reads the store"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn an_owned_accepting_writer_stays_ready_across_a_checkpoint_publication() {
    use crate::services::tui_o::cutover::test_override::force_channels;
    use crate::services::tui_o::store::STORE_DIR_NAME;
    use crate::test_support::wait::{WAIT_CAP, join_within};
    use std::os::unix::fs::MetadataExt;

    let root = tempfile::tempdir().unwrap();
    let (channel, kind) = (7, RuntimeHandoffKind::ClaudeTui);
    let (store, era) = o_store_for_test(root.path(), &[channel]);
    store
        .open_channel(&era, channel)
        .unwrap()
        .unwrap()
        .set_binding_checkpoint(5)
        .unwrap();
    let ready_at = |path: &Path| {
        let _owned = force_channels(&[(channel, kind)]);
        let _accepts = force_writer_accepts(Some(true));
        o_ready_at(Some(path), channel, kind)
    };
    assert!(ready_at(root.path()));

    let dir = root.path().join(STORE_DIR_NAME).join(channel.to_string());
    let publication = std::fs::File::open(&dir).unwrap();
    publication.lock().unwrap();
    let inode = publication.metadata().unwrap().ino().to_string();
    let pid = std::process::id().to_string();
    let reader_root = root.path().to_path_buf();
    let reader = std::thread::spawn(move || {
        let _owned = force_channels(&[(channel, kind)]);
        let _accepts = force_writer_accepts(Some(true));
        o_ready_at(Some(&reader_root), channel, kind)
    });
    let started = std::time::Instant::now();
    let mut timed_out = false;
    let queued = loop {
        if std::fs::read_to_string("/proc/locks")
            .unwrap()
            .lines()
            .any(|line| {
                let tokens: Vec<_> = line.split_whitespace().take(7).collect();
                matches!(
                    tokens.as_slice(),
                    [_, "->", "FLOCK", _, "READ", lock_pid, dev_inode]
                        if *lock_pid == pid
                            && matches!(
                                dev_inode.split(':').collect::<Vec<_>>().as_slice(),
                                [_, _, lock_inode] if *lock_inode == inode
                            )
                )
            })
        {
            break true;
        }
        if reader.is_finished() {
            break false;
        }
        if started.elapsed() >= WAIT_CAP {
            timed_out = true;
            break false;
        }
        std::thread::yield_now();
    };
    drop(publication);
    let ready = join_within(reader, WAIT_CAP);
    assert!(!timed_out, "no shared waiter for the locked channel");
    assert!(ready, "the completed publication is still seeded");
    assert!(
        queued,
        "the checkpoint must not be read through an active publication"
    );
    std::fs::write(dir.join("source_refresh"), b"{}").unwrap();
    assert!(
        !ready_at(root.path()),
        "an interrupted publication is not ready"
    );
}

#[cfg(unix)]
#[test]
fn a_late_reserved_channel_is_not_o_owned_for_a_hosted_turn() {
    use crate::services::tui_o::channel_policy::{self, BootChannels};
    use crate::services::tui_o::cutover::{self, test_override};
    const LATE: u64 = 9_300_000_000_000_201;
    let root = tempfile::tempdir().unwrap();
    let config: crate::config::Config = serde_json::from_value(serde_json::json!({
        "server": {},
        "tui_o": {"writer": {"channels": [LATE], "late_adopt": true}},
        "agents": [{"id": "late", "name": "Late", "channels": {
            "claude": {"id": LATE.to_string(), "runtime": "tui"}
        }}]
    }))
    .unwrap();
    let snapshot = BootChannels::validate(&config)
        .unwrap()
        .seeded_for_test(&config, |channels, _| {
            Ok(channel_policy::stored(Some(root.path()), channels))
        })
        .unwrap();
    let _boot = test_override::force_boot(snapshot);
    let reserved = cutover::boot_ownership_for(LATE);
    let candidate = reserved
        .and_then(|(.., candidate)| candidate)
        .expect("a candidate");
    assert!(
        candidate.late_adopt_origin(),
        "the boot reserved it for late adoption"
    );
    let _accepts = force_writer_accepts(Some(true));
    let (store, era) = o_store_for_test(root.path(), &[LATE]);
    let mut opened = store.open_channel(&era, LATE).unwrap().unwrap();
    opened.set_binding_checkpoint(0).unwrap();
    assert_eq!(
        cutover::peek_o_owns_tui_output_for_channel(LATE, Some(RuntimeHandoffKind::ClaudeTui)),
        Ok(false),
        "a late reservation leaves the output Legacy's"
    );
    assert!(!o_ready_at(
        Some(root.path()),
        LATE,
        RuntimeHandoffKind::ClaudeTui
    ));
}

#[cfg(unix)]
#[path = "hosted_launch_tests/retired_hold_tests.rs"]
mod retired_hold_tests;

#[cfg(unix)]
#[path = "hosted_launch_tests/runtime_marker_launch_tests.rs"]
mod runtime_marker_launch_tests;

use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, load_hosted_execution_pg,
};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::commands::control::codex_clear_relaunch_tests::settled_owner_observation;
use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
use crate::services::discord::turn_presence::activity::unbound::live::live_snapshot_hook_test_support::{
    PAUSES, Pause, PauseGuard,
};
use crate::services::discord::turn_presence::activity::unbound::live::{
    Snapshot, Stamp, local_trace, marker_path, read,
};
use crate::services::discord::turn_presence::activity::unbound::{Scope, Verdict};
use crate::services::discord::turn_presence::activity::{
    Activity, Observed, Watch, lock, observed,
};
use crate::services::discord::adk_session;
use crate::services::provider::ProviderKind;
use crate::services::tmux_common;
use crate::services::session_host::{self, HostKindMarker};
use poise::serenity_prelude::ChannelId;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[path = "collection_publication_tests.rs"]
mod collection_publication_tests;
#[path = "effect_read_defer_tests.rs"]
mod effect_read_defer_tests;
#[path = "session_hosts_reload_tests.rs"]
mod session_hosts_reload_tests;

async fn publish(stamp: &Stamp, watch: &Mutex<Watch>) -> Option<()> {
    let calls = AtomicUsize::new(0);
    let result = stamp
        .publish(watch, || {
            calls.fetch_add(1, Ordering::SeqCst);
        })
        .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        usize::from(result.is_some()),
        "publication callback disagrees with accepted result"
    );
    result
}

#[derive(Clone, Copy, Debug)]
enum Changed {
    Marker,
    Fallback,
    Exact,
    Canonical,
}
async fn changed_publication(kind: Changed, id: u64) {
    let rig = Rig::new_on(make, id, true, false).await;
    let watch = rig.watch();
    let (answer, stamp) = settled_owner_observation(
        "A2_STABLE_OBSERVATION superseded_retries",
        || {
            read(
                &rig.shared,
                &ProviderKind::Claude,
                rig.channel,
                watch.clone(),
            )
        },
        |sample| sample.0.reason == "superseded",
    )
    .await;
    assert_eq!(
        answer,
        observed(Activity::Idle, "no_session"),
        "positive absence failed: {kind:?}"
    );
    assert!(
        stamp.snapshot.is_some(),
        "Unknown error stamp is not an absence control"
    );
    assert!(publish(&stamp, &watch).await.is_some());
    match kind {
        Changed::Marker => {
            let path = marker_path(&rig.name(), "host_kind");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "process").unwrap();
        }
        Changed::Fallback => {
            let mut config = rig.config.clone();
            let mut channel = config.agents[0].channels.get("claude").unwrap().clone();
            match &mut channel {
                crate::config::AgentChannel::Detailed(c) => c.name = Some("D".into()),
                _ => panic!("detailed fixture"),
            };
            config.agents[0].channels.insert("claude", channel);
            std::fs::write(
                crate::runtime_layout::config_file_path(rig.root.path()),
                serde_yaml::to_string(&config).unwrap(),
            )
            .unwrap();
            assert!(
                publish(&stamp, &watch).await.is_some(),
                "disk-only edit replaced the last validated fallback"
            );
            crate::config_live_reload::install(config);
        }
        Changed::Exact | Changed::Canonical => {
            let name = if matches!(kind, Changed::Exact) {
                rig.name()
            } else {
                ProviderKind::Claude.build_tmux_session_name("other")
            };
            let key = adk_session::build_namespaced_session_key(
                &rig.shared.token_hash,
                &ProviderKind::Claude,
                &name,
            );
            crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_hashed(
                rig.shared.pg_pool.as_ref().unwrap(),
                &key,
                id,
                &rig.shared.token_hash,
                None,
            )
            .await;
            let changed =
                Snapshot::collect(&rig.shared, &ProviderKind::Claude, rig.channel, rig.ports())
                    .await
                    .unwrap();
            let original = stamp.snapshot.as_ref().unwrap();
            assert!(
                changed.exact != original.exact || changed.canonical != original.canonical,
                "seeded row did not change the lookup used by this observation"
            );
        }
    }
    assert!(
        publish(&stamp, &watch).await.is_none(),
        "stale {kind:?} input published an old absence"
    );
}
#[tokio::test(flavor = "current_thread")]
async fn s1e_publication_marker_change_pg() {
    changed_publication(Changed::Marker, 69_182_001).await;
}
#[tokio::test(flavor = "current_thread")]
async fn s1e_publication_fallback_change_pg() {
    changed_publication(Changed::Fallback, 69_182_003).await;
}
#[tokio::test(flavor = "current_thread")]
async fn s1e_publication_exact_change_pg() {
    changed_publication(Changed::Exact, 69_182_004).await;
}
#[tokio::test(flavor = "current_thread")]
async fn s1e_publication_canonical_change_pg() {
    changed_publication(Changed::Canonical, 69_182_005).await;
}

struct LegacyFile(PathBuf);
impl Drop for LegacyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
#[test]
fn s1e_runtime_marker_restore_preserves_legacy_and_canonical_priority() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let name = format!("s1-runtime-{}", uuid::Uuid::new_v4());
    let legacy = LegacyFile(PathBuf::from(session_host::legacy_tmp_session_path(
        &name,
        tmux_common::TMUX_RUNTIME_KIND_TEMP_EXT,
    )));
    let canonical = marker_path(&name, tmux_common::TMUX_RUNTIME_KIND_TEMP_EXT);
    std::fs::create_dir_all(canonical.parent().unwrap()).unwrap();
    std::fs::write(&legacy.0, "legacy_tmux_wrapper").unwrap();
    assert_eq!(
        local_trace(&name).runtime,
        Ok(Some(RuntimeHandoffKind::LegacyTmuxWrapper)),
        "legacy runtime evidence disappeared"
    );
    assert_eq!(
        tmux_common::resolve_tmux_runtime_kind_marker(&name),
        Some(RuntimeHandoffKind::LegacyTmuxWrapper)
    );
    std::fs::write(&canonical, "claude_tui").unwrap();
    assert_eq!(
        local_trace(&name).runtime,
        Ok(Some(RuntimeHandoffKind::ClaudeTui))
    );
    std::fs::remove_file(&canonical).unwrap();
    std::fs::create_dir(&canonical).unwrap();
    assert!(
        local_trace(&name).runtime.is_err(),
        "canonical read failure fell through to legacy"
    );
    std::fs::remove_dir(&canonical).unwrap();
    std::fs::write(&legacy.0, "unknown-runtime").unwrap();
    assert!(local_trace(&name).runtime.is_err());
    let legacy_host = LegacyFile(PathBuf::from(session_host::legacy_tmp_session_path(
        &name,
        "host_kind",
    )));
    std::fs::write(&legacy_host.0, "process").unwrap();
    assert_eq!(
        local_trace(&name).marker,
        HostKindMarker::Absent,
        "host-kind must remain canonical-only"
    );
}

struct ProcessTrace(String);
impl ProcessTrace {
    fn install(name: &str) -> Self {
        crate::services::session_backend::insert_process_session(
            name,
            crate::services::session_backend::SessionHandle::TestProcess {
                pid: 424_260,
                alive: Arc::new(true.into()),
            },
        );
        Self(name.into())
    }
}
impl Drop for ProcessTrace {
    fn drop(&mut self) {
        crate::services::session_backend::remove_process_session(&self.0);
    }
}
#[tokio::test(flavor = "current_thread")]
async fn s1e_historical_host_traces_survive_current_absence_pg() {
    for (index, hosted, retired) in [(0, false, false), (1, true, false), (2, true, true)] {
        let rig = Rig::new_on(make, 69_182_100 + index, hosted, retired).await;
        let history_name = format!("s1-history-H-{}", rig.channel);
        let name = history_name.as_str();
        rig.history(name);
        let snapshot =
            Snapshot::collect(&rig.shared, &ProviderKind::Claude, rig.channel, rig.ports())
                .await
                .unwrap();
        let decide = |s: &Snapshot| s.verdict(&rig.shared);
        let prior = decide(&snapshot);
        assert_eq!(
            matches!(prior, Verdict::Absent(_)),
            hosted,
            "hosted={hosted} retired={retired}: {prior:?}"
        );
        let runtime = marker_path(name, tmux_common::TMUX_RUNTIME_KIND_TEMP_EXT);
        std::fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        let marker = marker_path(name, "host_kind");
        std::fs::write(&marker, "tmux").unwrap();
        std::fs::write(&runtime, "claude_tui").unwrap();
        let legacy =
            Snapshot::collect(&rig.shared, &ProviderKind::Claude, rig.channel, rig.ports())
                .await
                .unwrap();
        assert_eq!(
            decide(&legacy),
            prior,
            "an ended tmux trace held the channel"
        );
        std::fs::remove_file(&marker).unwrap();
        std::fs::remove_file(&runtime).unwrap();
        for trace in ["marker", "runtime", "runtime_io", "process"] {
            let marker = marker_path(name, "host_kind");
            let process = match trace {
                "marker" => {
                    std::fs::write(&marker, "process").unwrap();
                    None
                }
                "runtime" => {
                    std::fs::write(&runtime, "unknown-runtime").unwrap();
                    None
                }
                "runtime_io" => {
                    std::fs::create_dir(&runtime).unwrap();
                    None
                }
                _ => Some(ProcessTrace::install(name)),
            };
            let next =
                Snapshot::collect(&rig.shared, &ProviderKind::Claude, rig.channel, rig.ports())
                    .await
                    .unwrap();
            assert!(
                matches!(decide(&next), Verdict::Hold(_)),
                "historical {trace} discarded for hosted={hosted} retired={retired}"
            );
            if trace == "process" {
                assert!(
                    next.files.traces[name].process.is_some(),
                    "process registry witness was invisible"
                );
            }
            drop(process);
            let _ = std::fs::remove_file(marker);
            if trace == "runtime_io" {
                std::fs::remove_dir(&runtime).unwrap();
            } else {
                let _ = std::fs::remove_file(&runtime);
            }
            let clean =
                Snapshot::collect(&rig.shared, &ProviderKind::Claude, rig.channel, rig.ports())
                    .await
                    .unwrap();
            assert!(
                decide(&clean) == prior,
                "fixture left an unrelated hold after {trace}"
            );
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn s1e_marker_change_during_second_snapshot_db_await_pg() {
    let rig = Rig::new_on(make, 69_182_006, false, false).await;
    use futures::FutureExt as _;
    assert!(
        crate::services::discord::turn_presence::activity::unbound::live::live_snapshot_hook_test_support::after_files(rig.channel.get())
            .now_or_never()
            .is_some(),
        "no snapshot pause is installed"
    );
    let pause = Arc::new(Pause {
        at: 2,
        count: AtomicUsize::new(0),
        entered: Default::default(),
        resume: Default::default(),
    });
    lock(&PAUSES).insert(rig.channel.get(), pause.clone());
    let _pause = PauseGuard(rig.channel.get());
    let (shared, channel, watch) = (rig.shared.clone(), rig.channel, rig.watch());
    let task =
        tokio::spawn(async move { read(&shared, &ProviderKind::Claude, channel, watch).await });
    tokio::time::timeout(std::time::Duration::from_secs(10), pause.entered.notified())
        .await
        .unwrap();
    let marker = marker_path(&rig.name(), "host_kind");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(marker, "process").unwrap();
    pause.resume.notify_one();
    let (answer, _) = task.await.unwrap();
    assert_eq!(
        answer.activity,
        Activity::Unknown,
        "file changed after its last read but before the final DB await"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn s1e_actual_reading_revalidates_absence_and_has_no_busy_identity_pg() {
    let rig = Rig::new_on(make, 69_182_007, true, false).await;
    let first = settled_owner_observation(
        "A2_STABLE_OBSERVATION superseded_retries",
        || {
            crate::services::discord::turn_presence::activity::reading_now(
                &rig.shared,
                &ProviderKind::Claude,
                rig.channel,
            )
        },
        |sample| sample.observed.reason == "superseded",
    )
    .await;
    assert_eq!(first.observed, observed(Activity::Idle, "no_session"));
    assert!(first.session().is_none() && first.source().is_none());
    assert!(first.publish_if_current(|| ()).await.is_some());
    let second = settled_owner_observation(
        "A2_STABLE_OBSERVATION superseded_retries",
        || {
            crate::services::discord::turn_presence::activity::reading_now(
                &rig.shared,
                &ProviderKind::Claude,
                rig.channel,
            )
        },
        |sample| sample.observed.reason == "superseded",
    )
    .await;
    assert_eq!(second.observed.activity, Activity::Idle);
    assert!(
        first.publish_if_current(|| ()).await.is_none(),
        "newer successful absence supersedes old publication"
    );
    assert!(second.publish_if_current(|| ()).await.is_some());
    let core = rig.shared.core.lock().await;
    assert!(
        second.publish_if_current(|| ()).await.is_none(),
        "unverifiable core must fail closed"
    );
    drop(core);
    assert!(second.publish_if_current(|| ()).await.is_some());
    let marker = marker_path(&rig.name(), "host_kind");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(marker, "process").unwrap();
    assert!(
        second.publish_if_current(|| ()).await.is_none(),
        "Reading bypassed stamp host revalidation"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn s1e_herdr_first_create_keeps_legacy_runtime_trace_pg() {
    let rig = Rig::new_on(make, 69_182_008, true, false).await;
    let read = settled_owner_observation(
        "A2_STABLE_OBSERVATION superseded_retries",
        || {
            crate::services::discord::turn_presence::activity::activity_now(
                &rig.shared,
                &ProviderKind::Claude,
                rig.channel,
            )
        },
        |sample| sample.reason == "superseded",
    )
    .await;
    assert_eq!(read, observed(Activity::Idle, "no_session"));
    let name = rig.name();
    let legacy = LegacyFile(PathBuf::from(session_host::legacy_tmp_session_path(
        &name,
        tmux_common::TMUX_RUNTIME_KIND_TEMP_EXT,
    )));
    assert!(
        !legacy.0.exists(),
        "fixture name collided with another legacy marker"
    );
    std::fs::write(&legacy.0, "claude_tui").unwrap();
    let read = settled_owner_observation(
        "A2_STABLE_OBSERVATION superseded_retries",
        || {
            crate::services::discord::turn_presence::activity::activity_now(
                &rig.shared,
                &ProviderKind::Claude,
                rig.channel,
            )
        },
        |sample| sample.reason == "superseded",
    )
    .await;
    assert_eq!(
        read.activity,
        Activity::Unknown,
        "first-create discarded a legacy execution trace"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn s1e_successful_unbound_reads_complete_in_reverse_order_pg() {
    let rig = Rig::new_on(make, 69_182_010, true, false).await;
    let pause = Arc::new(Pause {
        at: 2,
        count: AtomicUsize::new(0),
        entered: Default::default(),
        resume: Default::default(),
    });
    lock(&PAUSES).insert(rig.channel.get(), pause.clone());
    let _pause = PauseGuard(rig.channel.get());
    let (shared, channel) = (rig.shared.clone(), rig.channel);
    let first = tokio::spawn(async move {
        crate::services::discord::turn_presence::activity::reading_now(
            &shared,
            &ProviderKind::Claude,
            channel,
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), pause.entered.notified())
        .await
        .unwrap();
    let second = settled_owner_observation(
        "A2_STABLE_OBSERVATION superseded_retries",
        || {
            crate::services::discord::turn_presence::activity::reading_now(
                &rig.shared,
                &ProviderKind::Claude,
                rig.channel,
            )
        },
        |sample| sample.observed.reason == "superseded",
    )
    .await;
    assert_eq!(second.observed, observed(Activity::Idle, "no_session"));
    assert!(second.publish_if_current(|| ()).await.is_some());
    pause.resume.notify_one();
    let first = first.await.unwrap();
    assert_eq!(first.observed, observed(Activity::Unknown, "superseded"));
    let calls = AtomicUsize::new(0);
    assert!(
        first
            .publish_if_current(|| {
                calls.fetch_add(1, Ordering::SeqCst);
            })
            .await
            .is_none()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(second.publish_if_current(|| ()).await.is_some());
}
#[tokio::test(flavor = "current_thread")]
async fn s1e_unbound_publication_rejects_native_seq_and_namespace_changes_pg() {
    use crate::services::tui_prompt_dedupe::binding_events as p5;
    let rig = Rig::new_on(make, 69_182_011, true, false).await;
    let watch = rig.watch();
    let (answer, stamp) = settled_owner_observation(
        "A2_STABLE_OBSERVATION superseded_retries",
        || {
            read(
                &rig.shared,
                &ProviderKind::Claude,
                rig.channel,
                watch.clone(),
            )
        },
        |sample| sample.0.reason == "superseded",
    )
    .await;
    assert_eq!(answer, observed(Activity::Idle, "no_session"));
    assert!(publish(&stamp, &watch).await.is_some());
    let other = tempfile::tempdir().unwrap();
    let root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        other.path(),
    );
    assert!(publish(&stamp, &watch).await.is_none());
    drop(root);
    assert!(publish(&stamp, &watch).await.is_some());
    let path = rig.root.path().join("pending.jsonl");
    let proposal = p5::Proposal {
        channel_id: rig.channel.get(),
        provider: "claude",
        tmux_session: "s1-pending-native",
        session_id: Some("pending"),
        path: path.to_str().unwrap(),
        replaced: None,
        cause: p5::CauseSource::Observed,
        hook: None,
    };
    assert_eq!(
        p5::record_pending(&proposal).unwrap(),
        p5::PendingRecord::Recorded
    );
    assert!(
        publish(&stamp, &watch).await.is_none(),
        "native append did not invalidate the old sequence witness"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn s1e_marker_change_during_publication_db_await_pg() {
    let rig = Rig::new_on(make, 69_182_012, true, false).await;
    let watch = rig.watch();
    let (answer, stamp) = settled_owner_observation(
        "A2_STABLE_OBSERVATION superseded_retries",
        || {
            read(
                &rig.shared,
                &ProviderKind::Claude,
                rig.channel,
                watch.clone(),
            )
        },
        |sample| sample.0.reason == "superseded",
    )
    .await;
    assert_eq!(answer, observed(Activity::Idle, "no_session"));
    assert!(publish(&stamp, &watch).await.is_some());
    let pause = Arc::new(Pause {
        at: 2,
        count: AtomicUsize::new(0),
        entered: Default::default(),
        resume: Default::default(),
    });
    lock(&PAUSES).insert(rig.channel.get(), pause.clone());
    let _pause = PauseGuard(rig.channel.get());
    let calls = Arc::new(AtomicUsize::new(0));
    let published = calls.clone();
    let task = tokio::spawn(async move {
        stamp
            .publish(&watch, || published.fetch_add(1, Ordering::SeqCst))
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), pause.entered.notified())
        .await
        .unwrap();
    let marker = marker_path(&rig.name(), "host_kind");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(marker, "process").unwrap();
    pause.resume.notify_one();
    assert!(
        task.await.unwrap().is_none(),
        "publication used files read before its last DB await"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "stale publication callback ran"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn unbound_notice_keeps_the_canonical_nonce_and_hold_leaf_in_its_publication_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedOwner, HostedState, test_support::record,
    };
    use crate::services::discord::turn_presence::activity::notice_identity::ExecutionIdentity;
    let id = 69_182_119;
    let rig = Rig::new_on(make, id, true, false).await;
    let name = ProviderKind::Claude.build_tmux_session_name(&format!("s1e-{id}"));
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: rig.shared.token_hash.clone(),
        channel_id: id.to_string(),
        logical_key: name.clone(),
        owner_node: "test-node".into(),
        runtime_root: rig.root.path().display().to_string(),
    };
    let key = crate::services::discord::adk_session::build_namespaced_session_key(
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        &name,
    );
    let execution = record(&owner, "notice-unbound-execution", HostedState::Pending);
    let pool: &sqlx::PgPool = rig.shared.pg_pool.as_ref().unwrap();
    crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_hashed(
        pool,
        &key,
        id,
        &rig.shared.token_hash,
        Some(serde_json::to_value(execution).unwrap()),
    )
    .await;
    let reading = crate::services::discord::turn_presence::activity::reading_now(
        &rig.shared,
        &ProviderKind::Claude,
        rig.channel,
    )
    .await;
    assert_eq!(reading.session(), None);
    assert_eq!(reading.observed.reason, "session_identity_unresolved");
    let notice = reading.notice_observation();
    assert_eq!(
        notice.identity,
        ExecutionIdentity::Nonce("notice-unbound-execution".into())
    );
    assert_eq!(notice.target_label.as_deref(), Some(name.as_str()));
    assert_eq!(notice.hold_leaf, Some("hosted_active_or_unknown"));
    assert!(!notice.progress);
    assert!(reading.publish_if_current(|| ()).await.is_some());
}

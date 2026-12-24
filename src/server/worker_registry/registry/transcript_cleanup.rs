use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, SystemTime};

use sqlx::PgPool;
use uuid::Uuid;

mod kernel;

use crate::services::tui_input::human_frame::history::v2::transcript_evidence;
use kernel::TranscriptProtection;
pub(super) use transcript_evidence::MAX_IDLE;

const EVERY: Duration = Duration::from_secs(24 * 3_600);
const DB_WAIT: Duration = Duration::from_secs(5);

type GroupGone = fn(u32, u32, Option<u128>, Option<u128>) -> bool;

fn cadence() -> tokio::time::Interval {
    let mut timer = tokio::time::interval(EVERY);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    timer
}

pub(super) async fn run<F>(
    pool: Arc<PgPool>,
    shutdown: Arc<AtomicBool>,
    local: impl Fn() -> Option<(PathBuf, PathBuf, Option<String>)> + Copy + Send + 'static,
    protected_ids: impl Fn(Arc<PgPool>, Duration) -> F + Copy + Send + 'static,
    group_gone: GroupGone,
) where
    F: std::future::Future<Output = Option<std::collections::HashSet<Uuid>>>,
{
    let mut timer = cadence();
    loop {
        timer.tick().await;
        if shutdown.load(Ordering::Acquire) {
            return;
        }
        let Some((home, runtime_root, local_node)) = local() else {
            continue;
        };
        let shutdown = shutdown.clone();
        let pool = pool.clone();
        let runtime = tokio::runtime::Handle::current();
        let worker = tokio::task::spawn_blocking(move || {
            let lookup = || {
                if shutdown.load(Ordering::Acquire)
                    || !local().is_some_and(|(current_home, current_root, node)| {
                        current_home == home && current_root == runtime_root && node == local_node
                    })
                {
                    return (None, None);
                }
                runtime.block_on(protection(
                    &pool,
                    &runtime_root,
                    local_node.as_deref(),
                    protected_ids(pool.clone(), DB_WAIT),
                    group_gone,
                ))
            };
            let report = kernel::cleanup(
                &home,
                &runtime_root,
                SystemTime::now(),
                || shutdown.load(Ordering::Acquire),
                lookup,
            );
            tracing::info!(
                codex_deleted_files = report.codex_deleted_files,
                codex_freed_bytes = report.codex_freed_bytes,
                agy_deleted_dirs = report.agy_deleted_dirs,
                agy_freed_bytes = report.agy_freed_bytes,
                "local transcript retention checked"
            );
        });
        drop(worker.await);
    }
}

async fn protection(
    pool: &PgPool,
    runtime_root: &std::path::Path,
    local_node: Option<&str>,
    ids: impl std::future::Future<Output = Option<std::collections::HashSet<Uuid>>>,
    group_gone: GroupGone,
) -> (Option<TranscriptProtection>, Option<TranscriptProtection>) {
    let Some(ids) = ids.await else {
        return (None, None);
    };
    let Ok(paths) = transcript_evidence::protected_paths() else {
        return (None, None);
    };
    let codex = async {
        let stored = crate::db::dispatched_sessions::load_local_codex_retained_sources_pg(
            pool, local_node, MAX_IDLE,
        )
        .await
        .ok()?;
        local_path_protection(
            ids.clone(),
            paths
                .iter()
                .cloned()
                .chain(stored.into_iter().map(PathBuf::from)),
        )
    };
    let agy = || {
        let mut evidence = local_path_protection(ids.clone(), paths.iter().cloned())?;
        evidence.ids.extend(
            local_agy_conversation_ids(runtime_root, group_gone, &mut evidence.channels).ok()?,
        );
        Some(evidence)
    };
    let codex = tokio::time::timeout(DB_WAIT, codex).await.ok().flatten();
    (codex, agy())
}

fn local_agy_conversation_ids(
    root: &std::path::Path,
    group_gone: GroupGone,
    channels: &mut adk_runtime::services::agy_acp::retention::Channels,
) -> std::io::Result<std::collections::HashSet<Uuid>> {
    adk_runtime::services::agy_acp::retention::protected_conversation_ids(
        channels, root, group_gone,
    )
}

fn local_path_protection(
    ids: std::collections::HashSet<Uuid>,
    paths: impl IntoIterator<Item = PathBuf>,
) -> Option<TranscriptProtection> {
    let mut evidence = TranscriptProtection {
        ids,
        ..Default::default()
    };
    for path in paths {
        if !path.is_absolute() {
            if let Some(windows) = path.to_str().filter(|path| windows_path(path)) {
                evidence.ids.extend(foreign_windows_rollout_id(windows));
                continue;
            }
            return None;
        }
        match path.canonicalize() {
            Ok(resolved) => {
                evidence.paths.insert(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        evidence.paths.insert(path);
    }
    evidence
        .ids
        .extend(evidence.paths.iter().filter_map(|path| {
            let stem = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(kernel::rollout_stem)
                .or_else(|| path.file_stem()?.to_str())?;
            Uuid::parse_str(stem.get(stem.len().checked_sub(36)?..)?).ok()
        }));
    Some(evidence)
}

fn windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    let drive = bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1) == Some(&b':')
        && matches!(bytes.get(2), Some(b'/' | b'\\'));
    drive || path.starts_with(r"\\")
}

fn foreign_windows_rollout_id(path: &str) -> Option<Uuid> {
    if !windows_path(path) {
        return None;
    }
    let name = path.rsplit(['/', '\\']).next()?;
    let stem = kernel::rollout_stem(name)?;
    Uuid::parse_str(stem.get(stem.len().checked_sub(36)?..)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_runtime::services::agy_acp::relay::{Header, Relay, launch};

    fn relay_fixture_home() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let home = temp.path().canonicalize().unwrap();
        let root = home.join("rt");
        std::fs::create_dir_all(root.join("ar")).unwrap();
        (temp, home, root)
    }

    fn prepared_relay(root: &std::path::Path, channel: u64) -> (PathBuf, Header, PathBuf) {
        use std::fs;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

        let nonce = Uuid::new_v4();
        let header = Header::new(channel, nonce, "fixture".into());
        let base = root.join("ar").join(nonce.simple().to_string());
        fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
        let spec = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(base.join("spec.json"))
            .unwrap();
        serde_json::to_writer(
            spec,
            &serde_json::json!({
                "header":header,"dir":base.join("relay"),"program":"/usr/bin/true",
                "args":[],"cwd":root,"env":[],"unset_env":[]
            }),
        )
        .unwrap();
        (base, header, scratch_file(root, channel, "scratch"))
    }

    fn scratch_file(root: &std::path::Path, channel: u64, name: &str) -> PathBuf {
        let tmp = root.join(format!("agy_acp/{channel}/tmp"));
        std::fs::create_dir_all(&tmp).unwrap();
        let scratch = tmp.join(name);
        std::fs::write(&scratch, b"old").unwrap();
        scratch
    }

    fn survivors(paths: impl IntoIterator<Item = (&'static str, PathBuf)>) -> Vec<&'static str> {
        paths
            .into_iter()
            .filter_map(|(name, path)| path.exists().then_some(name))
            .collect()
    }

    #[tokio::test]
    async fn expires_only_old_finished_relays_and_idle_channel_tmp() {
        use std::fs;

        let (_temp, home, root) = relay_fixture_home();
        let prepare = |channel| prepared_relay(&root, channel);
        let (closed, _, old) = prepare(41);
        let (active, header, busy) = prepare(42);
        let (unknown, _, ambiguous) = prepare(43);
        let (recent, _, fresh) = prepare(44);
        let (bound, _, pinned) = prepare(45);
        let (pending, _, unposted) = prepare(46);
        let (running, _, used) = prepare(47);
        use adk_runtime::services::tui_o::store::agy_spool::{AgyReservation, AgySpool};
        let _spool = AgySpool::reserve(
            &root,
            AgyReservation {
                destination: 46,
                logical_channel: 46,
                message: 100_000_000_000_000_000,
                nonce: Uuid::new_v4(),
                session_key: "agy:46",
                writer_generation: std::num::NonZeroU64::MIN,
                resume: Some(Uuid::new_v4()),
            },
        )
        .unwrap();
        let pid = std::process::id();
        fs::write(
            root.join("agy_acp/47/child.json"),
            serde_json::to_vec(&serde_json::json!({
                "pid":pid,"pgid":pid,"conversation":Uuid::new_v4()
            }))
            .unwrap(),
        )
        .unwrap();
        let _listener = Relay::create(&active.join("relay"), header).unwrap();
        for base in [&closed, &recent, &bound, &pending, &running] {
            launch::serve(&base.join("spec.json")).await.unwrap();
        }
        let leftover = scratch_file(&root, 44, "leftover");
        let orphan = scratch_file(&root, 48, "orphan");
        let now = SystemTime::now() + Duration::from_secs(31 * 86_400);
        let sibling = old.with_file_name("recent");
        fs::write(&sibling, b"new").unwrap();
        for path in [&recent, &fresh, &sibling] {
            fs::File::open(path).unwrap().set_modified(now).unwrap();
        }
        kernel::cleanup(
            &home,
            &root,
            now,
            || false,
            || {
                let mut held =
                    local_path_protection(Default::default(), [bound.join("relay/relay.log")])
                        .unwrap();
                held.ids.extend(
                    local_agy_conversation_ids(
                        &root,
                        crate::services::process::recorded_group_gone,
                        &mut held.channels,
                    )
                    .unwrap(),
                );
                (None, Some(held))
            },
        );
        for kept in [
            active, busy, unknown, ambiguous, recent, fresh, sibling, bound, pinned, pending,
            unposted, running, used,
        ] {
            assert!(kept.exists(), "lost {}", kept.display());
        }
        assert_eq!(
            survivors([
                ("sealed relay", closed),
                ("scratch beside it", old),
                ("scratch of a recently sealed relay", leftover),
                ("scratch of a channel whose relay is gone", orphan),
            ]),
            [""; 0]
        );
    }

    #[tokio::test]
    async fn relays_named_by_a_session_or_an_open_delivery_outlive_the_age_limit_pg() {
        let _runtime = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (_temp, home, root) = relay_fixture_home();
        let relays = [51, 52, 53, 54, 55].map(|channel| prepared_relay(&root, channel));
        for (base, _, _) in &relays {
            launch::serve(&base.join("spec.json")).await.unwrap();
        }
        for (index, state, days) in [(0, "bound", 60), (1, "retired", 2), (2, "retired", 60)] {
            let header = &relays[index].1;
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, last_heartbeat, created_at, hosted_execution)
                 VALUES ($1, 'antigravity', 'idle', NOW() - make_interval(days => $2), NOW() - make_interval(days => 90), $3)",
            )
            .bind(format!("relay-retention-{index}"))
            .bind(days)
            .bind(serde_json::json!({
                "schema":1,"state":state,"execution_nonce":header.execution_nonce.simple().to_string()
            }))
            .execute(&pool)
            .await
            .unwrap();
        }
        for (index, ended) in [(3, None), (4, Some("Cleared"))] {
            let header = &relays[index].1;
            let journals = root.join(format!("o_store/{}/agy-delivery", header.destination));
            std::fs::create_dir_all(&journals).unwrap();
            std::fs::write(
                journals.join("100000000000000001.json"),
                serde_json::json!({
                    "version":5,"key":{
                        "destination":header.destination,"id":100_000_000_000_000_001_u64,
                        "nonce":Uuid::new_v4()
                    },
                    "revision":1,"fingerprint":vec![0_u8; 32],"last_seq":0,"receipts":[],
                    "footer":null,"attempt":null,"ended":ended,
                    "live":{"execution_nonce":header.execution_nonce,"origin":null,"cards":[]}
                })
                .to_string(),
            )
            .unwrap();
        }
        let evidence = protection(
            &pool,
            &root,
            Some("local"),
            super::super::protected_transcript_ids(Arc::new(pool.clone()), DB_WAIT),
            crate::services::process::recorded_group_gone,
        )
        .await;
        let now = SystemTime::now() + Duration::from_secs(31 * 86_400);
        kernel::cleanup(&home, &root, now, || false, || evidence);
        let [bound, resumable, expired, undelivered, delivered] = relays.map(|(base, _, _)| base);
        assert_eq!(
            survivors([
                ("bound", bound),
                ("resumable", resumable),
                ("expired", expired),
                ("undelivered", undelivered),
                ("delivered", delivered),
            ]),
            ["bound", "resumable", "undelivered"]
        );
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn due_at_boot_and_at_each_day() {
        let first = tokio::time::Instant::now();
        let mut timer = cadence();
        assert_eq!(timer.tick().await, first);
        tokio::time::advance(EVERY).await;
        assert_eq!(timer.tick().await, first + EVERY);
    }

    #[test]
    fn unreadable_and_live_provider_process_list_protects_ambiguous_agy() {
        let runtime = tempfile::tempdir().unwrap();
        let actor = runtime.path().join("agy_acp/1");
        std::fs::create_dir_all(&actor).unwrap();
        let path = actor.join("child.json");
        std::fs::write(&path, b"not a process record").unwrap();
        let protected = || {
            local_agy_conversation_ids(
                runtime.path(),
                crate::services::process::recorded_group_gone,
                &mut Default::default(),
            )
        };
        assert!(protected().is_err());
        let pid = std::process::id();
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({"pid":pid,"pgid":pid})).unwrap(),
        )
        .unwrap();
        assert!(protected().is_err());
        let id = Uuid::new_v4();
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({"pid":pid,"pgid":pid,"conversation":id}))
                .unwrap(),
        )
        .unwrap();
        assert!(protected().unwrap().contains(&id));
        let spool = runtime.path().join("o_store/1/agy/v1/2");
        std::fs::create_dir_all(spool).unwrap();
        assert!(protected().is_err());
    }

    #[test]
    fn foreign_windows_rollout_protects_the_id_not_a_local_path() {
        let id = Uuid::from_u128(15);
        let path = format!(r"C:\fixture\.codex\sessions\rollout-2026-01-01-{id}.jsonl");
        assert_eq!(foreign_windows_rollout_id(&path), Some(id));
        assert_eq!(foreign_windows_rollout_id(&format!("{path}.zst")), Some(id));
        let local = format!("/fixture/rollout-2026-01-01-{id}.jsonl");
        assert_eq!(foreign_windows_rollout_id(&local), None);
    }
    #[test]
    fn prunes_only_expired_unprotected_compressed_codex_rollouts() {
        use std::fs;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let root = home.join(".codex/archived_sessions");
        fs::create_dir_all(&root).unwrap();
        let now = SystemTime::now();
        let archive = |id: Uuid| root.join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl.zst"));
        let [closed, recent, open, bound, child, nested, mismatch, broken] =
            [1, 2, 3, 4, 5, 6, 7, 8].map(Uuid::from_u128);
        let stamp = |path: &std::path::Path, days: u64| {
            fs::File::open(path)
                .unwrap()
                .set_modified(now - Duration::from_secs(days * 86_400))
                .unwrap();
        };
        for (id, days, meta_id, parent, spawn_parent) in [
            (closed, 31, closed, None, None),
            (recent, 29, recent, None, None),
            (open, 31, open, None, None),
            (bound, 31, bound, None, None),
            (child, 31, child, Some(open), None),
            (nested, 31, nested, None, Some(bound)),
            (mismatch, 31, open, None, None),
        ] {
            let meta = serde_json::json!({"type":"session_meta","payload":{
                "id":meta_id,"parent_thread_id":parent,
                "source":{"subagent":{"thread_spawn":{"parent_thread_id":spawn_parent}}}
            }});
            fs::write(
                archive(id),
                zstd::stream::encode_all(format!("{meta}\n").as_bytes(), 1).unwrap(),
            )
            .unwrap();
            stamp(&archive(id), days);
        }
        fs::write(archive(broken), b"not zstd").unwrap();
        stamp(&archive(broken), 31);
        let malformed = root.join("rollout-2026-01-01T00-00-00-no-id.jsonl.zst");
        let bytes = fs::copy(archive(closed), &malformed).unwrap();
        stamp(&malformed, 31);
        let source = home.join("bound-session");
        let bound_path = home.join(archive(bound).file_name().unwrap());
        fs::write(&bound_path, b"").unwrap();
        std::os::unix::fs::symlink(&bound_path, &source).unwrap();
        let report = kernel::cleanup(
            &home,
            &home,
            now,
            || false,
            || (local_path_protection([open].into(), [source]), None),
        );
        assert!(!archive(closed).exists());
        assert_eq!(
            (report.codex_deleted_files, report.codex_freed_bytes),
            (1, bytes)
        );
        assert!(malformed.exists());
        for id in [recent, open, bound, child, nested, mismatch, broken] {
            assert!(archive(id).exists(), "{id}");
        }
    }

    #[tokio::test]
    async fn long_disconnected_session_no_longer_protects_its_expired_rollout_pg() {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let root = home.join(".codex/archived_sessions");
        std::fs::create_dir_all(&root).unwrap();
        let [
            closed,
            recent_closed,
            fresh,
            stale,
            busy,
            occupied,
            hosted,
            closed_hosted,
            child,
        ] = std::array::from_fn(|_| Uuid::new_v4());
        let archive = |id: Uuid| root.join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl.zst"));
        let now = SystemTime::now();
        for id in [
            closed,
            stale,
            fresh,
            busy,
            occupied,
            hosted,
            closed_hosted,
            child,
        ] {
            let meta = serde_json::json!({"type":"session_meta","payload":{
                "id":id,"parent_thread_id":(id == child).then_some(busy)
            }});
            let path = archive(id);
            std::fs::write(
                &path,
                zstd::stream::encode_all(format!("{meta}\n").as_bytes(), 1).unwrap(),
            )
            .unwrap();
            std::fs::File::open(path)
                .unwrap()
                .set_modified(now - Duration::from_secs(31 * 86_400))
                .unwrap();
        }
        for (key, status, days, id) in [
            ("retention-closed", "disconnected", 8, closed),
            ("retention-recent-closed", "disconnected", 2, recent_closed),
            ("retention-fresh", "idle", 6, fresh),
            ("retention-stale", "idle", 8, stale),
            ("retention-busy", "turn_active", 60, busy),
            ("retention-occupied", "idle", 60, occupied),
            ("retention-hosted", "idle", 60, hosted),
            ("retention-closed-hosted", "disconnected", 8, closed_hosted),
        ] {
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, last_heartbeat, created_at,
                 raw_provider_session_id, hosted_execution, active_dispatch_id)
                 VALUES ($1, 'codex', $2, NOW() - make_interval(days => $3), NOW() - make_interval(days => 90), $4, $5, $6)",
            )
            .bind(key)
            .bind(status)
            .bind(days)
            .bind(id.to_string())
            .bind([closed, stale, hosted, closed_hosted].contains(&id).then(|| serde_json::json!({
                "schema":1,"state":if id == hosted { "pending" } else if id == closed_hosted { "bound" } else { "retired" },
                "owner":{"owner_node":"unix-fixture"},"source_ref":{"initial_source":archive(id)}
            })))
            .bind((id == occupied).then_some("fixture-dispatch"))
            .execute(&pool)
            .await
            .unwrap();
        }
        for (status, turn_start_nonce) in [("turn_active", Some("last-turn")), ("idle", None)] {
            crate::db::dispatched_sessions::upsert_hook_session_pg(
                &pool,
                crate::db::dispatched_sessions::HookSessionUpsert {
                    session_key: "retention-stale",
                    instance_id: None,
                    agent_id: None,
                    provider: "codex",
                    status,
                    session_info: None,
                    model: None,
                    tokens: None,
                    cwd: None,
                    active_dispatch_id: None,
                    thread_channel_id: None,
                    channel_id: None,
                    claude_session_id: None,
                    raw_provider_session_id: None,
                    turn_start_nonce,
                    dispatched_origin: false,
                },
            )
            .await
            .unwrap();
        }
        sqlx::query(
            "UPDATE sessions SET last_heartbeat = NOW() - INTERVAL '8 days'
             WHERE session_key = 'retention-stale'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let ids = super::super::protected_transcript_ids(Arc::new(pool.clone()), DB_WAIT);
        let evidence = protection(
            &pool,
            runtime.path(),
            Some("unix-fixture"),
            ids,
            crate::services::process::recorded_group_gone,
        )
        .await;
        let held = &evidence.0.as_ref().unwrap().ids;
        assert!(held.contains(&recent_closed));
        let report = kernel::cleanup(&home, runtime.path(), now, || false, || evidence);
        assert!(
            !archive(stale).exists(),
            "expired idle row still protects its archive"
        );
        assert!(
            !archive(closed).exists(),
            "expired closed row still protects its archive"
        );
        assert_eq!(report.codex_deleted_files, 2);
        for id in [fresh, busy, occupied, hosted, closed_hosted, child] {
            assert!(archive(id).exists(), "{id}");
        }
        let bound = crate::db::dispatched_sessions::load_live_bound_session_ids_pg(&pool)
            .await
            .unwrap();
        assert!(bound.contains(&closed.to_string()) && bound.contains(&stale.to_string()));
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn foreign_codex_row_and_live_agy_do_not_block_other_expired_artifacts_pg() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let runtime = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let foreign = serde_json::json!({
            "owner": {"owner_node": "win-desktop"},
            "source_ref": {"initial_source": r"C:\fixture\foreign-only.jsonl"}
        });
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, hosted_execution)
             VALUES ('retention-foreign-codex', 'codex', $1)",
        )
        .bind(foreign)
        .execute(&pool)
        .await
        .unwrap();
        let active = Uuid::new_v4();
        let actor = runtime.path().join("agy_acp/1");
        fs::create_dir_all(&actor).unwrap();
        let pid = std::process::id();
        fs::write(
            actor.join("child.json"),
            serde_json::to_vec(&serde_json::json!({"pid":pid,"pgid":pid,"conversation":active}))
                .unwrap(),
        )
        .unwrap();
        let home = tempfile::tempdir().unwrap();
        let home_path = home.path().canonicalize().unwrap();
        let brain = home_path.join(".gemini/antigravity-acp/brain");
        let now = SystemTime::now();
        let codex = home_path.join(".codex/sessions");
        fs::create_dir_all(&codex).unwrap();
        let codex_paths = [31, 29].map(|days| {
            let id = Uuid::new_v4();
            let path = codex.join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl"));
            let header = serde_json::json!({
                "type":"session_meta","payload":{"id":id,"cwd":home_path},
            });
            fs::write(&path, format!("{header}\n")).unwrap();
            fs::File::open(&path)
                .unwrap()
                .set_modified(now - Duration::from_secs(days * 86_400))
                .unwrap();
            path
        });
        let mut files = Vec::new();
        for (id, days) in [(Uuid::new_v4(), 31), (active, 31), (Uuid::new_v4(), 29)] {
            let top = brain.join(id.to_string());
            fs::create_dir_all(&top).unwrap();
            fs::set_permissions(&top, fs::Permissions::from_mode(0o775)).unwrap();
            let leaf = top.join("artifact.metadata.json");
            fs::write(&leaf, b"{}").unwrap();
            fs::set_permissions(&leaf, fs::Permissions::from_mode(0o664)).unwrap();
            for path in [&leaf, &top] {
                fs::File::open(path)
                    .unwrap()
                    .set_modified(now - Duration::from_secs(days * 86_400))
                    .unwrap();
            }
            files.push(leaf);
        }
        let ids = super::super::protected_transcript_ids(Arc::new(pool.clone()), DB_WAIT);
        let snapshot = protection(
            &pool,
            runtime.path(),
            Some("unix-fixture"),
            ids,
            crate::services::process::recorded_group_gone,
        )
        .await;
        assert!(snapshot.0.is_some());
        assert!(snapshot.1.as_ref().unwrap().ids.contains(&active));
        let report = kernel::cleanup(&home_path, runtime.path(), now, || false, || snapshot);
        assert_eq!(
            (report.codex_deleted_files, report.agy_deleted_dirs),
            (1, 1)
        );
        assert!(!codex_paths[0].exists() && codex_paths[1].exists());
        assert!(!files[0].exists());
        assert!(files[1].exists() && files[2].exists());
        pool.close().await;
        db.drop().await;
    }
}

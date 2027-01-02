use super::replay::{Progress, Replay};
use super::*;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::store::agy_delivery::TurnKey;
use crate::services::tui_o::{store::agy_delivery::survey, writer::DeliveryLease};
use std::io::Write;
use std::num::NonZeroU64;
use std::path::PathBuf;
use uuid::Uuid;

impl Replay<'_> {
    pub(super) fn confirmed_bytes(&self) -> usize {
        let end = self.journal.state().receipts.len();
        self.plan.body[..end]
            .last()
            .map_or(0, |piece| piece.source.end)
    }
}

fn lease() -> TurnLease {
    TurnLease {
        key: TurnKey {
            destination: NonZeroU64::new(7).unwrap(),
            id: NonZeroU64::new(100).unwrap(),
            nonce: Uuid::new_v4(),
        },
        revision: NonZeroU64::MIN,
    }
}

struct History(PathBuf, String);

impl History {
    async fn finish(&self, replay: &mut Replay<'_>) {
        for _ in 0..20 {
            match replay.advance(self, self, self).await.unwrap() {
                Progress::More => (),
                Progress::Complete => return,
                Progress::UnconfirmedPost(_) => {
                    tokio::time::advance(
                        crate::services::tui_o::repost::probe::evidence::SECOND_PASS_AFTER,
                    )
                    .await
                }
                Progress::Held(reason) => panic!("{reason}"),
            }
        }
        panic!("recorded delivery did not complete");
    }

    fn posted(&self) -> Vec<String> {
        std::fs::read_to_string(&self.0)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl DeliveryLease for History {
    type Held = ();
    fn try_acquire(&self, _: u64, _: u64) -> Option<()> {
        Some(())
    }
}

impl Projection for History {
    async fn apply(&self, _: TurnLease, _: Effect) -> Result<(), String> {
        Ok(())
    }
    async fn wake_queue(&self, _: TurnLease) -> Result<QueueEvidence, String> {
        Ok(QueueEvidence::CheckedEmpty)
    }
}

impl Transport for History {
    fn bot(&self) -> Option<NonZeroU64> {
        NonZeroU64::new(9)
    }
    async fn check_history_access(&self, _: u64) -> Result<(), String> {
        Ok(())
    }
    async fn history_before(
        &self,
        channel: u64,
        before: Option<NonZeroU64>,
    ) -> Result<Vec<Evidence>, String> {
        let mut messages = vec!["prior".to_owned()];
        messages.extend(self.posted());
        Ok(messages
            .into_iter()
            .enumerate()
            .rev()
            .map(|(i, content)| Evidence {
                id: NonZeroU64::new(1000 + i as u64).unwrap(),
                channel,
                bot: 9,
                content,
            })
            .filter(|e| before.is_none_or(|b| e.id < b))
            .collect())
    }
    async fn post(&self, _: u64, piece: &Piece) -> Post {
        if self.1 == "before" {
            std::process::exit(71)
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0)
            .unwrap();
        writeln!(file, "{}", serde_json::to_string(&piece.payload).unwrap()).unwrap();
        if self.1 == "after" {
            std::process::exit(72)
        }
        Post::Created(NonZeroU64::new(1000 + self.posted().len() as u64).unwrap())
    }
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn first_reply_recovers_after_restart_without_a_prior_bot_message() {
    use super::recovery_ports::delivery_fixture::{Delivery, Wire};
    use crate::services::tui_o::repost::probe::evidence::{FIRST_PASS_AFTER, SECOND_PASS_AFTER};
    use std::sync::atomic::Ordering::Relaxed;
    use tokio::time::{Duration, advance};

    for (user, delivered, lose_again) in [
        (true, false, false),
        (false, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut lease = lease();
        lease.key.destination = NonZeroU64::new(71).unwrap();
        let thread = lease.key.destination.get();
        let plan = Plan::sealed_answer_for_test(root.path(), lease, Uuid::new_v4(), "first reply");
        let wire = Wire::default();
        wire.own(900, &plan.body[0].payload);
        wire.append_unrelated(thread, usize::from(user));
        let effects = History(root.path().join("unused"), String::new());
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        let mut replay = Replay::recover_recorded(root.path(), &gate, epoch, &plan).unwrap();
        wire.lose_next();
        for _ in 0..4 {
            if matches!(
                replay.advance(&wire, &Delivery, &effects).await.unwrap(),
                Progress::UnconfirmedPost(_)
            ) {
                break;
            }
        }
        assert_eq!(wire.posts(), 1);
        let original = wire.messages.lock().unwrap().last().unwrap().id;
        drop(replay);
        if !delivered {
            wire.drop_last();
        }
        let saved = Plan::restore(&survey(root.path(), thread).unwrap()[0]).unwrap();
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        let reopen = || Replay::recover_recorded(root.path(), &gate, epoch, &saved).unwrap();
        let mut replay = reopen();
        let step = async |replay: &mut Replay<'_>| {
            replay.advance(&wire, &Delivery, &effects).await.unwrap()
        };
        if delivered {
            assert_eq!(step(&mut replay).await, Progress::More);
            assert_eq!(replay.journal.state().receipts[0].message, original);
            assert_eq!(wire.posts(), 1);
            continue;
        }
        let tick = Duration::from_secs(1);
        for elapsed in [
            Duration::ZERO,
            FIRST_PASS_AFTER - tick,
            tick,
            SECOND_PASS_AFTER - tick,
        ] {
            advance(elapsed).await;
            assert!(matches!(
                step(&mut replay).await,
                Progress::UnconfirmedPost(_)
            ));
            assert_eq!(wire.posts(), 1);
        }
        advance(tick).await;
        if !lose_again {
            wire.history_access_denied.store(true, Relaxed);
            assert!(matches!(
                step(&mut replay).await,
                Progress::UnconfirmedPost(_)
            ));
            assert_eq!(wire.posts(), 1);
            wire.history_access_denied.store(false, Relaxed);
            for elapsed in [Duration::ZERO, FIRST_PASS_AFTER] {
                advance(elapsed).await;
                assert!(matches!(
                    step(&mut replay).await,
                    Progress::UnconfirmedPost(_)
                ));
            }
            advance(SECOND_PASS_AFTER).await;
        }
        assert_eq!(step(&mut replay).await, Progress::More);
        if lose_again {
            wire.lose_next();
            assert!(matches!(
                step(&mut replay).await,
                Progress::UnconfirmedPost(_)
            ));
            wire.drop_last();
            drop(replay);
            let mut replay = reopen();
            for _ in 0..4 {
                advance(SECOND_PASS_AFTER).await;
                assert!(matches!(
                    step(&mut replay).await,
                    Progress::UnconfirmedPost(_)
                ));
            }
        } else {
            assert_eq!(step(&mut replay).await, Progress::More);
            assert_eq!(
                replay.journal.state().receipts[0].message,
                wire.messages.lock().unwrap().last().unwrap().id
            );
        }
        assert_eq!(wire.posts(), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn recorded_post_survives_exit_before_send_after_send_and_after_receipt() {
    const ROOT: &str = "ADK_TEST_POST_ROOT";
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    if let Some(root) = std::env::var_os(ROOT) {
        let root = PathBuf::from(root);
        let history = History(
            root.join("history"),
            std::env::var("ADK_TEST_POST_STOP").unwrap(),
        );
        let plan = Plan::sealed_answer_for_test(&root, lease(), Uuid::new_v4(), "answer");
        let mut replay = Replay::recover_recorded(&root, &gate, epoch, &plan).unwrap();
        for _ in 0..4 {
            replay.advance(&history, &history, &history).await.unwrap();
            if replay.confirmed_bytes() > 0 {
                std::process::exit(73)
            }
        }
        panic!("did not reach send");
    }
    for (stop, code) in [("before", 71), ("after", 72), ("receipt", 73)] {
        let root = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(format!(
                "{}::recorded_post_survives_exit_before_send_after_send_and_after_receipt",
                module_path!().split_once("::").unwrap().1
            ))
            .env(ROOT, root.path())
            .env("ADK_TEST_POST_STOP", stop)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(code));
        let history = History(root.path().join("history"), String::new());
        let plan = Plan::restore(&survey(root.path(), 7).unwrap()[0]).unwrap();
        let mut replay = Replay::recover_recorded(root.path(), &gate, epoch, &plan).unwrap();
        history.finish(&mut replay).await;
        assert_eq!(
            settled_input(root.path(), 7, plan.key.id).unwrap(),
            Some(SettledInput::Reported)
        );
        assert_eq!(
            history.posted(),
            [&plan.body[0].payload, &plan.footer.payload].map(String::as_str)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn foreign_store_health_requires_all_recorded_replies_to_be_delivered() {
    use crate::services::tui_o::{alarm, channel_policy::BootChannels, cutover::test_override};

    let name = concat!(
        module_path!(),
        "::foreign_store_health_requires_all_recorded_replies_to_be_delivered"
    );
    if !test_override::isolated_binding_case(name) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let history = History(root.join("history"), String::new());
    for (channel, fault) in [
        (12, "expired"),
        (7, "pending"),
        (8, "receipt"),
        (9, "torn"),
        (10, "pane"),
        (11, "unreadable"),
    ] {
        let config = serde_json::from_value(serde_json::json!({
            "server": {},
            "cluster": {"enabled": true, "instance_id": "old", "gateway_preferred_instance_id": "new"},
            "agents": [{"id": "a", "name": "A", "channels": {
                "claude": {"id": channel.to_string(), "runtime": "tui"}
            }}],
            "tui_o": {"writer": {"channels": [channel], "all_tui": false}}
        })).unwrap();
        let halted = || {
            let boot = BootChannels::reboot_from_store_for_test(&config, root).unwrap();
            boot.install_execution(channel, None);
            alarm::health_reasons().contains(&format!("tui_o:halted:{channel}"))
        };
        let seal = |message| {
            let mut turn = lease();
            turn.key.destination = NonZeroU64::new(channel).unwrap();
            turn.key.id = NonZeroU64::new(message).unwrap();
            Plan::sealed_answer_for_test(root, turn, Uuid::new_v4(), "answer")
        };
        for message in 100..103 {
            let plan = seal(message);
            let mut replay = Replay::recover_recorded(root, &gate, epoch, &plan).unwrap();
            history.finish(&mut replay).await;
        }
        let dir = root.join("o_store").join(channel.to_string());
        let path = dir.join("agy-delivery/antigravity/done/101.json");
        let bytes = std::fs::read(&path).unwrap();
        assert!(!halted());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        if fault == "expired" {
            let later = std::time::SystemTime::now() + std::time::Duration::from_secs(31 * 86400);
            crate::services::tui_o::store::agy_delivery::purge_done(root, later).unwrap();
            assert!(!path.exists());
            assert!(!halted(), "expired history is not undelivered output");
            continue;
        }
        match fault {
            "pending" => {
                seal(103);
            }
            "receipt" => {
                let mut record: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                record["receipts"] = serde_json::json!([]);
                std::fs::write(path, record.to_string()).unwrap();
            }
            "torn" => std::fs::write(path, b"{").unwrap(),
            "pane" => std::fs::write(dir.join("ledger.jsonl"), b"{").unwrap(),
            "unreadable" => std::fs::create_dir(path.with_file_name("103.json")).unwrap(),
            _ => unreachable!(),
        }
        assert!(halted(), "{fault}");
    }
}

#[test]
fn lost_owner_cannot_discard_or_replace_a_recorded_reservation() {
    let root = tempfile::tempdir().unwrap();
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let (lease, id) = (lease(), Uuid::new_v4());
    let live =
        LiveReplay::reserve_recorded(root.path(), &gate, epoch, lease, (id, &[], None), None)
            .unwrap();
    gate.lost();
    let current = gate.acquired();
    assert!(matches!(live.discard_unsent(), Err(Error::Authority)));
    assert!(
        LiveReplay::open_recorded(root.path(), &gate, current, lease, Uuid::new_v4(), None)
            .is_err()
    );
    LiveReplay::open_recorded(root.path(), &gate, current, lease, id, None)
        .unwrap()
        .discard_unsent()
        .unwrap();
    assert!(unfinished(root.path(), 7).unwrap().is_empty());
}

#[cfg(windows)]
#[test]
fn recorded_storage_rejects_another_owner_and_junctions() {
    use crate::services::platform::open_owned;
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32")
        .join("kernel32.dll");
    assert!(std::fs::File::open(&system).is_ok());
    assert_eq!(
        open_owned(&system, false, false).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let link = root.path().join("junction");
    let status = std::process::Command::new("cmd.exe")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(&link)
        .arg(outside.path())
        .status()
        .unwrap();
    assert!(status.success());
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    assert!(
        LiveReplay::reserve_recorded(
            &link,
            &gate,
            epoch,
            lease(),
            (Uuid::new_v4(), &[], None),
            None
        )
        .is_err()
    );
    assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
}

#[tokio::test]
async fn execution_owned_direct_launch_reaches_clear_refusal_without_stalling() {
    use crate::services::agy_acp::relay::launch::{RelayLaunch, recorded_fixture::TestRelay};
    use crate::services::hosted_launch::clear_epoch::begin_clear;
    #[cfg(unix)]
    use crate::services::session_host::thread_host::DIRECT_FOR_TEST;
    use crate::services::tui_o::{cutover, ownership::execution};
    use crate::test_support::wait::{WAIT_CAP, join_within};

    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let channel = 11_360_003;
    let mut plan = TestRelay::plan();
    plan.logical_channel = channel;
    plan.core = None;
    plan.owner.channel_id = channel.to_string();
    plan.owner.runtime_root = root.path().display().to_string();
    if cfg!(unix) {
        plan.owner.provider = "claude".into();
    }
    let owner = &plan.owner;
    let permit = execution::tests::fresh_permit(&owner.provider, channel, &owner.owner_node);
    permit.pool.close().await;
    let _clear = begin_clear(&owner.provider, &owner.discord_token_hash, channel);
    let cli = crate::services::agy_acp::Launch {
        program: "unused".into(),
        resolution: None,
        cwd: root.path().into(),
        args: vec![],
        env: vec![],
        unset_env: vec![],
    };
    let entry = std::env::current_exe().unwrap();
    let dir = root.path().join("ar");
    let relay = RelayLaunch::prepare(&dir, plan, &cli, "direct".into(), &entry).unwrap();
    #[cfg(unix)]
    DIRECT_FOR_TEST.lock().unwrap().insert(channel);
    let runtime = tokio::runtime::Handle::current();
    let launch = std::thread::spawn(move || {
        let _node = crate::config::session_hosts::force_for_test(Some(&permit.executor), &[]);
        let _channels = cutover::test_override::force_channels(&[]);
        let boot = cutover::boot_snapshot().unwrap();
        boot.install_execution(channel, Some(Ok(permit.clone())));
        let provider = &relay.plan().owner.provider;
        let gate = cutover::intake_route::relay_gate(&boot, provider, channel).unwrap();
        let epoch = gate.current().epoch().unwrap();
        let relay = relay.into();
        let start = super::producer::launch_bound(&permit.pool, channel, &relay, &gate, epoch);
        runtime.block_on(start)
    });
    let result = join_within(launch, WAIT_CAP);
    #[cfg(unix)]
    DIRECT_FOR_TEST.lock().unwrap().remove(&channel);
    assert!(result.unwrap_err().contains("clear is in progress"));
}

#[cfg(windows)]
#[test]
fn relay_started_without_a_terminal() {
    if let Some(served) = crate::services::agy_acp::relay::launch::run_from_env(|_, _| {}) {
        served.unwrap();
    }
}

#[cfg(windows)]
#[test]
fn windows_launch_answers_ends_and_launches_again_pg() {
    const ROLE: &str = "ADK_TEST_DIRECT_SERVER";
    if std::env::var_os(ROLE).is_none() {
        let name = format!(
            "{}::windows_launch_answers_ends_and_launches_again_pg",
            module_path!().split_once("::").unwrap().1
        );
        let log = tempfile::NamedTempFile::new().unwrap();
        let server = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture"])
            .env(ROLE, "1")
            .stdout(std::process::Stdio::null())
            .stderr(log.reopen().unwrap())
            .status()
            .unwrap();
        let printed = std::fs::read_to_string(log.path()).unwrap();
        assert!(server.success(), "{printed}");
        return;
    }
    crate::services::platform::windows_job::own_runtime_children().unwrap();
    let named = || crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
    let _named = named();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .on_thread_start(move || std::mem::forget(named()))
        .build()
        .unwrap()
        .block_on(launch_twice_per_provider());
}

#[cfg(windows)]
async fn launch_twice_per_provider() {
    use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedRecord, HostedState, load_hosted_execution_pg, test_support,
    };
    use crate::services::agy_acp::plan::RecordedStdio;
    use crate::services::agy_acp::relay::launch::RelayLaunch;
    use crate::services::agy_acp::relay::{Action, Direction, Prefix, Record};
    use crate::services::hosted_launch::{direct, runtime_marker};
    use crate::test_support::wait::{WAIT_CAP, poll_within};

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let gate = std::sync::Arc::new(OwnershipGate::default());
    let epoch = gate.acquired();
    for (channel, provider) in [(11_360_001, "claude"), (11_360_002, "codex")] {
        let root = tempfile::tempdir().unwrap();
        let mut owner = test_support::owner(&channel.to_string());
        owner.provider = provider.into();
        owner.logical_key = format!("AgentDesk-{provider}-hosted");
        owner.runtime_root = root.path().display().to_string();
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind,
                 discord_token_hash, channel_id, instance_id)
             VALUES ($1, $2, 'idle', 'discord_channel', $3, $4, $5)",
        )
        .bind(format!(
            "{provider}/{}/{}:{}",
            owner.discord_token_hash, owner.owner_node, owner.logical_key
        ))
        .bind(provider)
        .bind(&owner.discord_token_hash)
        .bind(&owner.channel_id)
        .bind(&owner.owner_node)
        .execute(&pool)
        .await
        .unwrap();
        let echo = crate::services::agy_acp::Launch {
            program: "powershell.exe".into(),
            resolution: None,
            args: [
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::WriteLine('answer to ' + [Console]::ReadLine())",
            ]
            .map(String::from)
            .to_vec(),
            cwd: root.path().into(),
            env: vec![],
            unset_env: vec![],
        };
        let bound = async || {
            let key = super::producer::lookup(&owner, SessionIdentityKind::DiscordChannel);
            let HostedLookup::Found(row) = load_hosted_execution_pg(&pool, key).await else {
                panic!("session row disappeared");
            };
            let HostedRecord::Known(record) = row.record else {
                panic!("execution was not recorded");
            };
            *record
        };
        for text in ["one", "two"] {
            let plan = RecordedStdio {
                logical_channel: channel,
                core: None,
                owner: owner.clone(),
                identity: SessionIdentityKind::DiscordChannel,
                execution_nonce: Uuid::new_v4(),
            };
            let relay = RelayLaunch::prepare(
                &root.path().join("ar"),
                plan,
                &echo,
                "fixture".into(),
                &std::env::current_exe().unwrap(),
            )
            .unwrap();
            let relay = std::sync::Arc::new(relay);
            super::producer::launch_bound(&pool, channel, &relay, &gate, epoch)
                .await
                .unwrap();
            let record = bound().await;
            assert_eq!(record.state, HostedState::Bound);
            assert!(record.direct && record.location.is_none());
            let mut turn = relay.attach(WAIT_CAP).await.unwrap();
            let cause = turn.intent(serde_json::json!({"turn": 1})).await.unwrap();
            turn.accept(Action {
                key: text.into(),
                cause: cause.start,
                members: vec![],
                direction: Direction::Notification,
                rpc_id: None,
                raw: format!("{text}\n").into_bytes(),
            })
            .await
            .unwrap();
            let settled = poll_within(
                async || match direct::settle(&pool, &record, Ok(())).await {
                    Ok(HostedState::Retired) => Ok(()),
                    other => Err(format!("{other:?}")),
                },
                WAIT_CAP,
                "the relay to end",
            );
            settled.await.unwrap();
            let mut log = Prefix::open(relay.dir(), relay.header()).unwrap();
            let end = log.durable_end().unwrap();
            let mut answers = Vec::new();
            while let Some(entry) = log.next_until(end).unwrap() {
                if let Record::Inbound { raw, .. } = entry.record {
                    answers.push(String::from_utf8(raw).unwrap().trim().to_owned());
                }
            }
            assert_eq!(answers, [format!("answer to {text}")]);
            let cleared = runtime_marker::clear_retired(&bound().await).await;
            assert_eq!(cleared, Ok(false));
        }
    }
    pool.close().await;
    db.drop().await;
}

#[cfg(windows)]
#[test]
fn recorded_storage_accepts_administrators_and_system_but_no_other_owner() {
    use crate::services::platform::open_owned;
    let root = tempfile::tempdir().unwrap();
    for (sid, accepted) in [
        ("S-1-5-32-544", true),
        ("S-1-5-18", true),
        ("S-1-5-32-545", false),
    ] {
        let dir = root.path().join(sid);
        std::fs::create_dir(&dir).unwrap();
        let status = std::process::Command::new("icacls.exe")
            .arg(&dir)
            .args(["/setowner", &format!("*{sid}")])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(open_owned(&dir, false, false).is_ok(), accepted, "{sid}");
        assert!(open_owned(&dir, true, false).is_err(), "{sid}");
        assert_eq!(scan_recorded_custody(&dir).is_ok(), accepted, "{sid}");
    }
}

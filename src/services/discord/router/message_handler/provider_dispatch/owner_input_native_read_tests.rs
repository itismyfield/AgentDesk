use super::*;
use discord::queue_io::input_owner::drive::wake;
use tokio::sync::oneshot;

#[path = "owner_input_codex_native_tests.rs"]
pub(super) mod codex;

const PERMISSION_MODE: &str =
    "{\"type\":\"permission-mode\",\"permissionMode\":\"bypassPermissions\"}\n";
const TARGET_WAITS: &str = "NotSent(\"start_target_unready\")";

pub(super) async fn recover_and_wait_for_held_front(rig: &IntakeRig) {
    use super::super::super::{RootRecoveryDriveEvent, install_root_recovery_drive_probe};
    use crate::test_support::wait::{WAIT_CAP, recv_within};

    let message_id = rig
        .mailbox
        .v2_request(|slot| {
            let front = slot.as_ref().unwrap().front().ok_or("missing front")?;
            Ok(front.1.message_id)
        })
        .await
        .unwrap();
    let (_probe, handoffs) = install_root_recovery_drive_probe(rig.channel, false);
    discord::router::message_handler::owner_recover(&rig.shared, rig.channel).await;
    let observed = tokio::task::block_in_place(|| recv_within(&handoffs, WAIT_CAP));
    let RootRecoveryDriveEvent::Handoff(message, result) = observed else {
        panic!("expected the queued start's handoff: {}", rig.trace.text());
    };
    let conflict = format!(
        "another turn's durable inflight row holds channel {}",
        rig.channel.get()
    );
    let held = Err(format!("NotSent({conflict:?})"));
    assert_eq!(
        (message, result),
        (message_id, held),
        "{}",
        rig.trace.text()
    );
}

struct Shim {
    dir: std::path::PathBuf,
}

impl Shim {
    fn install(rig: &IntakeRig) -> Self {
        let root = rig._tmux.root.path();
        let dir = root.join("native-read");
        fs::create_dir_all(&dir).unwrap();
        let (shim, inner) = (root.join("tmux"), root.join("tmux-inner"));
        fs::rename(&shim, &inner).unwrap();
        let script = format!(
            "#!/bin/sh\nd='{dir}'\n\
             case \"$*\" in *capture-pane*) [ -f \"$d/screen\" ] && {{ cat \"$d/screen\"; exit 0; }} ;; esac\n\
             case \"$*\" in *pane_current_path*)\n\
               if [ -f \"$d/busy-armed\" ] && [ -f \"$(cat \"$d/row-path\")\" ]; then\n\
                 rm -f \"$d/busy-armed\"; cat \"$d/busy-rows\" >> \"$(cat \"$d/transcript\")\"\n\
               fi ;;\n\
             esac\n\
             case \"$*\" in *list-panes*pane_dead*)\n\
               n=$(cat \"$d/reads\" 2>/dev/null || echo 0); n=$((n+1)); echo \"$n\" > \"$d/reads\"\n\
               if [ \"$(cat \"$d/park-at\" 2>/dev/null)\" = \"$n\" ]; then\n\
                 : > \"$d/parked\"; while [ ! -f \"$d/release\" ]; do sleep 0.02; done\n\
               fi ;;\n\
             esac\n\
             exec '{inner}' \"$@\"\n",
            dir = dir.display(),
            inner = inner.display()
        );
        fs::write(&shim, script).unwrap();
        fs::set_permissions(&shim, fs::metadata(&inner).unwrap().permissions()).unwrap();
        Self { dir }
    }

    /// The pane draws a running spinner, so its composer would not take a send.
    fn composer_busy(&self) {
        fs::write(self.dir.join("screen"), "✻ Thinking… (esc to interrupt)\n").unwrap();
    }

    fn composer_ready(&self) {
        let _ = fs::remove_file(self.dir.join("screen"));
    }

    /// The pane's second liveness read, the first after the early one, waits for `release`.
    fn park_second_read(&self) {
        fs::write(self.dir.join("park-at"), "2").unwrap();
    }

    fn rows_once_claimed(&self, row: &Path, transcript: &Path, rows: &str) {
        fs::write(self.dir.join("row-path"), row.display().to_string()).unwrap();
        fs::write(
            self.dir.join("transcript"),
            transcript.display().to_string(),
        )
        .unwrap();
        fs::write(self.dir.join("busy-rows"), rows).unwrap();
        fs::write(self.dir.join("busy-armed"), "").unwrap();
    }

    async fn parked(&self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !self.dir.join("parked").exists() {
            assert!(std::time::Instant::now() < deadline, "no read parked");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn release(&self) {
        fs::write(self.dir.join("release"), "").unwrap();
    }
}

/// How the start's pane reads when it meets it, and how that read clears.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Read {
    /// Unknown before the claim: session markers with a composer that would not take a send.
    Early,
    LateUnknown,
    MarkedRow,
    CancelledBootFront,
}

use crate::services::session_host::herdr_socket_rig_tests as herdr;
async fn start_meets(id: u64, case: Read, host: Option<herdr::HerdrRig>) {
    use crate::services::agents::input_result::{InputResult, OriginChannel, lookup};
    const ORIGIN: &str = "G-native-read";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut rig = IntakeRig::turn_start_stored(id, pool.clone(), ORIGIN).await;
    if host.is_some() {
        Arc::get_mut(&mut rig.shared)
            .unwrap()
            .restart
            .current_generation = 5;
    }
    let early = case == Read::Early;
    let key = discord::adk_session::build_adk_session_key(
        &rig.shared,
        rig.channel,
        &ProviderKind::Claude,
        None,
    );
    let key = key.await.expect("channel session key");
    discord::inflight::seed_session_row_keyed(&pool, &key, rig.channel.get(), None).await;
    let native = rig.renderer.join("transcript");
    let initial = if early {
        format!("{IDLE}{PERMISSION_MODE}")
    } else {
        IDLE.to_string()
    };
    fs::write(&native, initial).unwrap();
    fs::remove_file(&rig.transcript).unwrap();
    fs::hard_link(&native, &rig.transcript).unwrap();
    let append = |rows: &str| {
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&rig.transcript)
            .unwrap();
        std::io::Write::write_all(&mut file, rows.as_bytes()).unwrap();
    };
    let shim = Shim::install(&rig);
    if early {
        shim.composer_busy();
    } else if case == Read::LateUnknown {
        shim.park_second_read();
    }
    let channels = [OriginChannel {
        provider: "claude".into(),
        channel_id: rig.channel.get(),
    }];
    let answer = || lookup(&pool, "agent", ORIGIN, &channels);
    assert!(matches!(
        answer().await,
        Ok(Some(InputResult::Accepted { .. }))
    ));
    let name = ProviderKind::Claude.build_tmux_session_name(&format!("a1-rollback-{id}"));
    let headless = format!("[session-strategy] channel={id}");
    let (drive, mut settled) = rig.drive();
    if let Some(host) = host {
        use super::super::super::{
            RootRecoveryDriveEvent, claimed_root_recovery_launch, install_root_recovery_drive_probe,
        };
        let (orphan, _session) = Orphan::install_bound(&rig.shared, rig.channel, host).await;
        let original = rig
            .mailbox
            .v2_request(|slot| slot.as_ref().unwrap().front().ok_or("missing front".into()))
            .await
            .unwrap();
        let (_probe, launches) = install_root_recovery_drive_probe(rig.channel, true);
        assert_eq!(case, Read::CancelledBootFront);
        use discord::queue_io::input_owner::{ingress::Intake, routine, start};
        let text = "queued successor";
        fs::write(rig.renderer.join("own"), view(text, true)).unwrap();
        let turn = format!("discord:{id}:{}", original.1.message_id + 1);
        let (item, ticket) = routine::synthetic_original(&turn, id, text, 1).unwrap();
        let expected = (Some(ticket.as_str().to_owned()), item.clone());
        let accepted = start::admit_synthetic(
            drive.clone(),
            (Execution::LocalTui, InputOrigin::HttpStart),
            (&item, ticket),
            json!({"origin":"headless","source":"http","turn_id":turn}),
            async { Ok(()) },
        )
        .await;
        assert!(matches!(accepted, Some(Intake::Accepted)));
        assert_eq!(
            next_settle(&mut settled, &rig.trace).await,
            Err(TARGET_WAITS.into())
        );
        orphan.lose_pane();
        use discord::queue_io::{input_owner::held_watch, mailbox_cancel_queued_primary_message};
        use poise::serenity_prelude::MessageId;
        assert!(held_watch::has_watch(id));
        let before = rig.state().await;
        assert_eq!(before["items"][0]["message_id"], original.1.message_id);
        assert_eq!(before["items"][1]["message_id"], expected.1.message_id);
        let cancel = mailbox_cancel_queued_primary_message(
            &rig.shared,
            &ProviderKind::Claude,
            rig.channel,
            MessageId::new(original.1.message_id),
        )
        .await;
        assert!(cancel.persistence_error.is_none() && cancel.removed.is_some());
        assert_eq!(origin_receipts(&pool, ORIGIN).await, ["cancelled"]);
        if let Ok(result) = tokio::time::timeout(Duration::from_secs(10), settled.recv()).await {
            assert_eq!(result, Some(Err(TARGET_WAITS.into())));
        }
        assert!(events(&rig.renderer).is_empty());
        assert!(!native_prepare::boot_ready(&rig.shared, rig.channel).await);
        orphan.assert_bound().await;
        let mut held_expected = false;
        for event in launches.try_iter() {
            match event {
                RootRecoveryDriveEvent::Handoff(message, held) => {
                    held_expected |= message == expected.1.message_id;
                    assert_eq!(held, Err(TARGET_WAITS.into()))
                }
                RootRecoveryDriveEvent::Launch { .. } => {
                    panic!("claimed the start while its provider was alive")
                }
            }
        }
        orphan.exit_provider();
        assert!(native_prepare::boot_ready(&rig.shared, rig.channel).await);
        let transcript = rig.transcript.clone();
        let prompt = expected.1.text.clone();
        tokio::task::spawn_blocking(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            loop {
                match launches
                    .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                    .expect("the ended provider must wake the waiting start")
                {
                    RootRecoveryDriveEvent::Handoff(_, held) => {
                        assert_eq!(held, Err(TARGET_WAITS.into()))
                    }
                    RootRecoveryDriveEvent::Launch { owner, text, reply } => {
                        assert_eq!(owner.front().0, expected.0);
                        assert_eq!(owner.front().1.message_id, expected.1.message_id);
                        assert_eq!(text, expected.1.text);
                        let hook =
                            claimed_root_recovery_launch(*owner, &text, InputOrigin::HttpStart);
                        let sent = submit_on_created_pane(hook, &name, &transcript);
                        reply.send(sent.clone()).unwrap();
                        assert_eq!(sent, Ok(()));
                        break;
                    }
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(next_settle(&mut settled, &rig.trace).await, Ok(()));
        assert!(
            held_expected,
            "the delivered front must first receive its own boot hold"
        );
        assert_eq!(events(&rig.renderer), ["paste", "Enter"]);
        assert_eq!(
            fs::read_to_string(rig.renderer.join("body")).unwrap(),
            prompt
        );
        assert!(rig.state().await["items"].as_array().unwrap().is_empty());
        orphan.assert_bound().await;
        drop(rig);
        pool.close().await;
        db.drop().await;
        return;
    }
    if case == Read::MarkedRow {
        seed_marked_row(&rig);
        let (completed, bridge) = tokio::sync::oneshot::channel();
        *discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
            .lock()
            .unwrap() = Some((rig.channel, completed));
        wake(drive);
        runs_once(&rig, &pool, ORIGIN, &mut settled, bridge, append).await;
        assert_eq!(origin_receipts(&pool, MARKED_ORIGIN).await, ["completed"]);
        drop(rig);
        pool.close().await;
        db.drop().await;
        return;
    }
    crate::services::discord::queue_io::input_owner::drive::wake(drive);
    if case == Read::LateUnknown {
        shim.parked().await;
        append(PERMISSION_MODE);
        shim.composer_busy();
        shim.release();
    }
    let held = next_settle(&mut settled, &rig.trace).await;
    let live = matches!(
        crate::services::platform::tmux::pane_liveness(&name),
        crate::services::platform::tmux::PaneLiveness::Live
    );
    let busy = (
        held,
        events(&rig.renderer),
        live,
        rig.trace.text().contains("killing tmux session"),
        origin_receipts(&pool, ORIGIN).await,
    );
    let expected = (
        Err(TARGET_WAITS.to_string()),
        Vec::<String>::new(),
        true,
        false,
        Vec::<String>::new(),
    );
    assert_eq!(busy, expected, "{}", rig.trace.text());
    if early {
        // Held before its claim: no headless turn began and nothing was posted.
        let started = rig.trace.text().contains(&headless);
        let posted = (rig.mock.written_texts().len(), rig.mock.deleted().len());
        assert_eq!((started, posted), (false, (0, 0)), "{}", rig.trace.text());
    }
    let state = rig.state().await;
    assert_eq!(state["items"].as_array().unwrap().len(), 1, "{state}");
    assert!(state["head_injection"].is_null(), "unattempted: {state}");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !matches!(answer().await, Ok(Some(InputResult::Accepted { .. }))) {
        assert!(std::time::Instant::now() < deadline, "not accepted again");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let again = tokio::time::timeout(Duration::from_secs(6), settled.recv()).await;
    assert!(again.is_err(), "handed while unreadable: {again:?}");
    assert!(events(&rig.renderer).is_empty());
    let (completed, bridge) = tokio::sync::oneshot::channel();
    *discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
        .lock()
        .unwrap() = Some((rig.channel, completed));
    append(IDLE);
    shim.composer_ready();
    runs_once(&rig, &pool, ORIGIN, &mut settled, bridge, append).await;
    drop(rig);
    pool.close().await;
    db.drop().await;
}

/// The start, now on an idle pane, runs once as its own turn: one Enter, one completed receipt,
/// and an empty queue after the final drive pass.
async fn runs_once(
    rig: &IntakeRig,
    pool: &sqlx::PgPool,
    origin: &str,
    settled: &mut tokio::sync::mpsc::UnboundedReceiver<Result<(), String>>,
    bridge: oneshot::Receiver<()>,
    append: impl Fn(&str),
) {
    let outbox = pool.clone();
    let worker = tokio::spawn(async move {
        loop {
            let sent = "UPDATE message_outbox SET status = 'sent' WHERE status = 'pending'";
            let _ = sqlx::query(sent).execute(&outbox).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    let ran = next_settle(settled, &rig.trace).await;
    assert_eq!(ran, Ok(()), "{}", rig.trace.text());
    wait("the start's own user row", || {
        fs::read_to_string(&rig.transcript)
            .unwrap()
            .lines()
            .any(|line| {
                serde_json::from_str::<Value>(line).is_ok_and(|row| {
                    row["type"] == "user"
                        && row["message"]["content"]
                            .as_str()
                            .is_some_and(|s| s.contains(PROMPT))
                })
            })
    });
    let answer = json!({"type":"assistant","uuid":"own-answer","apiBlockIndex":0,"message":
        {"id":"own-answer","role":"assistant","content":[{"type":"text","text":"own turn answer"}],
        "stop_reason":"end_turn"}});
    append(&format!("{answer}\n{IDLE}"));
    tokio::time::timeout(Duration::from_secs(90), bridge)
        .await
        .unwrap_or_else(|_| panic!("{}", rig.trace.text()))
        .unwrap();
    let again = tokio::time::timeout(Duration::from_secs(6), settled.recv())
        .await
        .ok()
        .flatten();
    worker.abort();
    let enters = events(&rig.renderer)
        .iter()
        .filter(|e| *e == "Enter")
        .count();
    let after = (enters, origin_receipts(pool, origin).await);
    assert_eq!(
        after,
        (1, vec!["completed".to_string()]),
        "{}",
        rig.trace.text()
    );
    assert!(again.is_none(), "a second handoff: {again:?}");
    assert!(rig.state().await["items"].as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_legacy_pane_releases_an_empty_mirror_for_imessage_pg() {
    idle_mirror_releases(
        "idle_legacy_pane_releases_an_empty_mirror_for_imessage_pg",
        7_772_610,
        "imessage",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_legacy_pane_releases_an_empty_mirror_for_http_pg() {
    idle_mirror_releases(
        "idle_legacy_pane_releases_an_empty_mirror_for_http_pg",
        7_772_611,
        "http",
    )
    .await;
}

async fn idle_mirror_releases(test: &str, id: u64, source: &str) {
    let prefix = "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::native_read::";
    if !creator_child(&format!("{prefix}{test}")) {
        return;
    }
    let root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let origin = format!("idle-mirror-{source}");
    let provider = ProviderKind::Claude;
    let rig = IntakeRig::build(
        id,
        true,
        provider.clone(),
        Some(pool.clone()),
        Some(false),
        Some((source, &origin)),
        None,
    )
    .await;
    let old_name = format!("a1-rollback-{id}");
    let pane = provider.build_tmux_session_name(&old_name);
    let key =
        discord::adk_session::build_adk_session_key(&rig.shared, rig.channel, &provider, None)
            .await
            .unwrap();
    discord::inflight::seed_session_row_hashed(&pool, &key, id, &rig.shared.token_hash, None).await;
    rig.shared
        .core
        .lock()
        .await
        .sessions
        .get_mut(&rig.channel)
        .unwrap()
        .channel_name = Some(format!("renamed-{id}"));
    let native = rig.renderer.join("transcript");
    fs::write(&native, IDLE).unwrap();
    fs::remove_file(&rig.transcript).unwrap();
    fs::hard_link(&native, &rig.transcript).unwrap();
    let mut mirror = inflight::InflightTurnState::new(
        provider.clone(),
        id,
        Some(old_name),
        0,
        0,
        0,
        String::new(),
        None,
        Some(pane.clone()),
        Some(rig.transcript.display().to_string()),
        None,
        0,
    );
    mirror.turn_source = inflight::TurnSource::ExternalInput;
    mirror.turn_start_offset = Some(0);
    mirror.session_key = Some(key);
    inflight::save_inflight_state_create_new(&mirror).unwrap();
    let (completed, bridge) = tokio::sync::oneshot::channel();
    *discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
        .lock()
        .unwrap() = Some((rig.channel, completed));
    let (drive, mut settled) = rig.drive();
    wake(drive);
    let append = |rows: &str| {
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&rig.transcript)
            .unwrap();
        std::io::Write::write_all(&mut file, rows.as_bytes()).unwrap();
    };
    runs_once(&rig, &pool, &origin, &mut settled, bridge, append).await;
    drop(rig);
    pool.close().await;
    db.drop().await;
    drop(root);
}

use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{self as rows, HostedState};
use crate::services::discord::{inflight, turn_finalizer::native_prepare};
use crate::services::session_host::test_support::InjectedPresenceGuard;
use crate::services::session_host::{self, HostPresence, HostSessionRef};
use crate::services::tui_input::human_frame::history::v2::native_support::Fixture as NativeFixture;
use crate::services::tui_input::human_frame::history::v2::{Registry, native};

const MARKED_ORIGIN: &str = "previous-marked-input";

fn seed_marked_row(rig: &IntakeRig) {
    let channel = rig.channel.get();
    let mut row = inflight::InflightTurnState::new(
        ProviderKind::Claude,
        channel,
        None,
        7,
        channel + 1,
        0,
        "earlier turn".into(),
        None,
        None,
        None,
        None,
        0,
    );
    row.turn_nonce = Some("earlier-turn".into());
    row.hosted_execution_nonce = Some("earlier-execution".into());
    row.born_generation = 1;
    row.input_origin_ids.push(MARKED_ORIGIN.to_string());
    row.terminal_receipt = Some(inflight::TerminalReceiptStamp {
        outcome: crate::db::turns::TerminalOutcome::Completed,
        confirmed_at: chrono::Utc::now(),
    });
    inflight::save_inflight_state_create_new(&row).unwrap();
    assert!(discord::recovery_engine::herdr_row_end::owner::holds_rest(
        &ProviderKind::Claude,
        channel
    ));
}

struct Orphan {
    channel: ChannelId,
    nonce: String,
    token: String,
    history: Registry,
    namespace: String,
    ticket: native::Ticket,
    rig: herdr::HerdrRig,
    pool: sqlx::PgPool,
}

impl Orphan {
    async fn install_bound(
        shared: &Arc<discord::SharedData>,
        channel: ChannelId,
        rig: herdr::HerdrRig,
    ) -> (Self, InjectedPresenceGuard) {
        let root = discord::runtime_store::runtime_root().unwrap();
        let pool = shared.pg_pool.as_ref().unwrap().clone();
        let token = shared.token_hash.clone();
        let nonce = format!("{:032x}", channel.get());
        let owner = ProviderKind::Claude.build_tmux_session_name(&format!("orphan-{channel}"));
        let history = Registry::at(root.join("injected_frames.json"));
        let id = channel.get() * 10;
        let target = json!({"host":"herdr","owner":owner,"root":"/orphan","execution_nonce":nonce});
        let mut input =
            NativeFixture::at_target(root.join(format!("warm-{id}.json")), id, false, target).input;
        input["identity"] = json!({
            "primary":id, "queued_generation":1, "sources":[{"message_id":id,"queued_generation":1}]
        });
        let key = json!({"identity":input["identity"],"attempt":input["attempt"]});
        let namespace = format!("claude/{token}");
        history.prepare(&namespace, &input).unwrap();
        let ticket = native::Ticket {
            source: Some(history.source(&namespace, &key).unwrap()),
            key,
            channel_id: channel.get(),
            owning_episode: None,
            extra: Default::default(),
        };
        history.prepare_native(&namespace, &ticket).unwrap();

        let mut basis = rows::test_support::owner(&channel.to_string());
        basis.discord_token_hash.clone_from(&token);
        basis.logical_key.clone_from(&owner);
        basis.owner_node = herdr::NODE.into();
        basis.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
        let mut record = rows::test_support::record(&basis, &nonce, HostedState::Bound);
        record.expected = Some(rig.expected(&nonce));
        record.location = Some(rows::HostedLocation {
            host: "herdr".into(),
            execution_node: herdr::NODE.into(),
            endpoint_config_key: herdr::KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            named_session: herdr::SESSION.into(),
            pane_id: herdr::PANE.into(),
        });
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash,
                 channel_id, hosted_execution, returned_hosted_execution, status)
             VALUES ($1, 'claude', 'discord_channel', $2, $3, $4, NULL, 'disconnected')
             ON CONFLICT (session_key) DO UPDATE SET hosted_execution = EXCLUDED.hosted_execution,
                 returned_hosted_execution = EXCLUDED.returned_hosted_execution",
        )
        .bind(format!("claude/{token}/test-node:{owner}"))
        .bind(&token)
        .bind(channel.to_string())
        .bind(rows::test_support::wire(&record))
        .execute(&pool)
        .await
        .unwrap();
        rig.run_provider(&rig.context(&nonce), false);
        rig.exists(herdr::PROVIDER, true);
        rig.foreground(&[herdr::PROVIDER]);
        rig.show_panes(&[herdr::PANE]);
        for (kind, value) in [("host_kind", "herdr"), ("spawn_nonce", nonce.as_str())] {
            let path = session_host::session_temp_path(&owner, kind);
            fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
            fs::write(path, value).unwrap();
        }
        let session =
            InjectedPresenceGuard::set(HostSessionRef::tmux(&owner), HostPresence::Missing);
        let orphan = Self {
            channel,
            nonce,
            token,
            history,
            namespace,
            ticket,
            rig,
            pool,
        };
        use discord::recovery_engine::host_reconcile::{HostReconcile, reconcile_hosted};
        let reader = session_host::SocketHerdrReader::of(&record).unwrap();
        assert_eq!(
            reconcile_hosted(&orphan.lookup().await, &reader),
            HostReconcile::Herdr(session_host::HerdrExecutionMatch::Match),
        );
        native_prepare::BootInputs::prepare_off_worker(root, shared.restart.current_generation)
            .await
            .unwrap()
            .restore(shared)
            .await
            .unwrap();
        assert!(!native_prepare::boot_ready(shared, channel).await);
        (orphan, session)
    }

    fn lose_pane(&self) {
        self.rig.show_panes(&[]);
    }

    fn exit_provider(&self) {
        self.rig.exists(herdr::PROVIDER, false);
    }

    async fn lookup(&self) -> rows::HostedLookup {
        let id = self.channel.to_string();
        let identity = CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &self.token,
            channel_id: &id,
        };
        rows::load_hosted_execution_pg(
            &self.pool,
            rows::HostedLookupKey::Canonical {
                provider: "claude",
                identity,
            },
        )
        .await
    }

    async fn assert_bound(&self) {
        let rows::HostedLookup::Found(row) = self.lookup().await else {
            panic!("lost earlier row");
        };
        assert!(matches!(row.record, rows::HostedRecord::Known(ref record)
            if record.state == HostedState::Bound && record.execution_nonce == self.nonce));
        assert!(
            !self
                .history
                .native_settlement(&self.namespace, &self.ticket)
                .unwrap()
                .cleanup_complete
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn i8457r_marked_row_is_settled_by_the_waiting_start_pg() {
    native_read_pg(
        "i8457r_marked_row_is_settled_by_the_waiting_start_pg",
        8_457_103,
        Read::MarkedRow,
    )
    .await;
}

#[test]
fn i8457_md_cancelling_the_boot_watched_front_delivers_only_its_successor_pg() {
    if creator_child(concat!(
        module_path!(),
        "::i8457_md_cancelling_the_boot_watched_front_delivers_only_its_successor_pg"
    )) {
        earlier_bound_pg(8_457_106, Read::CancelledBootFront);
    }
}

fn earlier_bound_pg(id: u64, case: Read) {
    let host = herdr::HerdrRig::start();
    let _registry = host.registry_on_this_thread();
    let install = host.thread_installer(herdr::NODE, herdr::KEY, host.socket(), herdr::SESSION);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(install)
        .build()
        .unwrap()
        .block_on(start_meets(id, case, Some(host)));
}

/// Runs `start_meets` in its own child process, as its tmux and Postgres fixtures need.
async fn native_read_pg(name: &str, id: u64, case: Read) {
    let test =
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::";
    if creator_child(&format!("{test}rollback::native_read::{name}")) {
        start_meets(id, case, None).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_waits_unclaimed_while_its_pane_reads_unknown_pg() {
    native_read_pg(
        "a_start_waits_unclaimed_while_its_pane_reads_unknown_pg",
        7_772_101,
        Read::Early,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_held_late_by_an_unreadable_pane_runs_once_after_it_recovers_pg() {
    native_read_pg(
        "a_start_held_late_by_an_unreadable_pane_runs_once_after_it_recovers_pg",
        7_772_103,
        Read::LateUnknown,
    )
    .await;
}

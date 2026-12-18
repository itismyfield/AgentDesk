use super::*;
use crate::test_support::wait::{WAIT_CAP, await_within};
use discord::queue_io::input_owner::drive::{Drive, wake};
use tokio::sync::oneshot;

#[path = "owner_input_codex_native_tests.rs"]
pub(super) mod codex;

const PERMISSION_MODE: &str =
    "{\"type\":\"permission-mode\",\"permissionMode\":\"bypassPermissions\"}\n";
const START_WAITS: &str = "NotSent(\"start_target_unready\")";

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

/// The shim counts native source and liveness reads separately; only a third source lookup fails.
/// A selected liveness read can wait for an explicit release.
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
               c=$(cat \"$d/cwds\" 2>/dev/null || echo 0); echo $((c+1)) > \"$d/cwds\"\n\
               if [ -f \"$d/source-limit\" ] && [ ! -f \"$d/failed\" ] && \
                  [ \"$c\" -ge \"$(cat \"$d/source-limit\")\" ]; then\n\
                 : > \"$d/failed\"; echo 'native source requery refused' >&2; exit 1\n\
               fi\n\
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

    /// A third source resolution fails; independent physical-liveness checks stay available.
    fn guard_cached_source(&self) {
        fs::write(self.dir.join("source-limit"), "2").unwrap();
    }

    /// The next read made while the channel's inflight row `row` exists, so after a claim, finds a
    /// native turn opened in `transcript`, once.
    fn busy_once_claimed(&self, row: &Path, transcript: &Path) {
        fs::write(self.dir.join("row-path"), row.display().to_string()).unwrap();
        fs::write(
            self.dir.join("transcript"),
            transcript.display().to_string(),
        )
        .unwrap();
        fs::write(self.dir.join("busy-rows"), BUSY).unwrap();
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
    Early,
    /// A native turn opens between the early and the late read.
    LateBusy,
    /// Busy at the early read; its turn ends while the pane reads unknown.
    Armed,
    /// Idle at both reads; a later read of the pane's liveness fails once.
    CachedSource,
    /// A native turn opens after each claim, three times; the pane then reads idle.
    LateAgain,
    Registered,
    Unlooked,
    UnsettledBootInput,
    IdleBootWake,
    LiveWake,
    LiveDiscord,
    RestartedRow,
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
    let mut rig = if case == Read::LiveDiscord {
        IntakeRig::build(
            id,
            true,
            ProviderKind::Claude,
            Some(pool.clone()),
            None,
            None,
            None,
        )
        .await
    } else if matches!(case, Read::IdleBootWake | Read::LiveWake) {
        IntakeRig::build_with_source(
            id,
            true,
            ProviderKind::Claude,
            Some(pool.clone()),
            Some(false),
            ("wake-watch", Some(ORIGIN)),
            None,
        )
        .await
    } else {
        IntakeRig::turn_start_stored(id, pool.clone(), ORIGIN).await
    };
    if host.is_some() {
        Arc::get_mut(&mut rig.shared)
            .unwrap()
            .restart
            .current_generation = 5;
    }
    let early = matches!(case, Read::Early | Read::Registered | Read::Unlooked);
    let key = discord::adk_session::build_adk_session_key(
        &rig.shared,
        rig.channel,
        &ProviderKind::Claude,
        None,
    );
    let key = key.await.expect("channel session key");
    discord::inflight::seed_session_row_keyed(&pool, &key, rig.channel.get(), None).await;
    if matches!(case, Read::Registered | Read::Unlooked) {
        let mut core = rig.shared.core.lock().await;
        core.sessions.get_mut(&rig.channel).unwrap().channel_name = None;
    }
    if case == Read::Registered {
        rig.mock.unname_channel(id);
        let config = rig._tmux.root.path().join("cg-d1-fixture.yaml");
        let yaml = fs::read_to_string(&config).unwrap();
        let bound = format!("claude: {{id: '{id}', runtime: tui}}");
        let named = format!("claude: {{id: '{id}', name: 'a1-rollback-{id}', runtime: tui}}");
        assert!(yaml.contains(&bound));
        fs::write(&config, yaml.replace(&bound, &named)).unwrap();
    }
    let native = rig.renderer.join("transcript");
    if case == Read::Unlooked {
        rig.mock.fail_channel(id);
    }
    let initial = match case {
        Read::Armed | Read::LiveWake | Read::LiveDiscord => BUSY.to_string(),
        Read::Early => {
            let mode = json!({"type":"mode","mode":"normal"});
            format!("{IDLE}{mode}\n{PERMISSION_MODE}")
        }
        Read::Unlooked => IDLE.to_string(),
        _ if early => format!("{IDLE}{PERMISSION_MODE}"),
        _ => IDLE.to_string(),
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
    match case {
        Read::Unlooked => {}
        Read::Early => fs::write(shim.dir.join("screen"), "unrecognized pane").unwrap(),
        Read::Registered => shim.composer_busy(),
        Read::LateBusy => shim.park_second_read(),
        Read::CachedSource => shim.guard_cached_source(),
        _ => {}
    }
    if matches!(case, Read::LiveWake | Read::LiveDiscord) {
        let _gate = discord::router::busy_inject_support::open_gate(rig.channel.get());
        let _debt = BootDebt::submit(&rig, None, false).await;
        shim.composer_ready();
        let (drive, mut settled) = rig.drive();
        wake(drive.clone());
        let result = next_settle(&mut settled, &rig.trace).await;
        assert_eq!(result, Ok(()), "{}", rig.trace.text());
        assert_eq!(
            events(&rig.renderer)
                .iter()
                .filter(|e| *e == "Enter")
                .count(),
            1,
            "{}",
            rig.trace.text()
        );
        assert!(
            fs::read_to_string(rig.renderer.join("body"))
                .unwrap()
                .contains(PROMPT)
        );
        assert!(rig.state().await["items"].as_array().unwrap().is_empty());
        drop(drive);
        drop(rig);
        pool.close().await;
        db.drop().await;
        return;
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
    let (mut drive, mut settled) = rig.drive();
    let held_watch = (case == Read::Unlooked).then(|| drive.clone());
    if matches!(case, Read::UnsettledBootInput | Read::RestartedRow) {
        let blocker = RecoveryHold::install(&rig, case).await;
        let final_pass = (case == Read::RestartedRow).then(|| {
            let pass = DrivePass::observe(&mut drive);
            FinalPass::Wake(drive.clone(), pass)
        });
        let (completed, bridge) = tokio::sync::oneshot::channel();
        *discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
            .lock()
            .unwrap() = Some((rig.channel, completed));
        // Observe the real handoff on subsequent production wakes as well as on the initial drive.
        let observed = drive.clone();
        discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests(
            rig.channel,
            Some(Arc::new(move || wake(observed.clone()))),
        );
        wake(drive);
        assert_eq!(
            next_settle(&mut settled, &rig.trace).await,
            Err(START_WAITS.into())
        );
        assert!(events(&rig.renderer).is_empty());
        let state = rig.state().await;
        assert_eq!(state["items"].as_array().unwrap().len(), 1);
        assert!(state["head_injection"].is_null());

        blocker.settle(&rig).await;
        runs_once(
            &rig,
            &pool,
            ORIGIN,
            &mut settled,
            bridge,
            append,
            final_pass,
        )
        .await;
        discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests(
            rig.channel,
            None,
        );
        drop(rig);
        pool.close().await;
        db.drop().await;
        return;
    }
    if let Some(host) = host {
        use super::super::super::{
            RootRecoveryDriveEvent, claimed_root_recovery_launch, install_root_recovery_drive_probe,
        };
        let (orphan, _session) = super::super::super::start_wait::tests::Orphan::install_bound(
            &rig.shared,
            rig.channel,
            host,
        )
        .await;
        let debt = BootDebt::seed(&rig, Some(orphan.bound_source_target().await)).await;
        let original = rig
            .mailbox
            .v2_request(|slot| slot.as_ref().unwrap().front().ok_or("missing front".into()))
            .await
            .unwrap();
        let (_probe, launches) = install_root_recovery_drive_probe(rig.channel, true);
        let successor = if case == Read::CancelledBootFront {
            use discord::queue_io::input_owner::{ingress::Intake, routine, start};
            let text = "queued successor";
            fs::write(rig.renderer.join("own"), view(text, true)).unwrap();
            let turn = format!("discord:{id}:{}", original.1.message_id + 1);
            let (item, ticket) = routine::synthetic_original(&turn, id, text, 1).unwrap();
            let expected = (Some(ticket.as_str().to_owned()), item.clone());
            // Admission of B supplies the initial production wake. A still leads.
            let accepted = start::admit_synthetic(
                drive.clone(),
                (Execution::LocalTui, InputOrigin::HttpStart),
                (&item, ticket),
                json!({"origin":"headless","source":"http","turn_id":turn}),
                async { Ok(()) },
            )
            .await;
            assert!(matches!(accepted, Some(Intake::Accepted)));
            Some(expected)
        } else {
            discord::queue_io::input_owner::drive::wake(drive.clone());
            None
        };
        assert_eq!(
            next_settle(&mut settled, &rig.trace).await,
            Err(START_WAITS.into())
        );
        orphan.lose_pane();
        let expected = if let Some(successor) = successor {
            use discord::queue_io::{
                input_owner::held_watch, mailbox_cancel_queued_primary_message,
            };
            use poise::serenity_prelude::MessageId;
            assert!(held_watch::has_watch(id));
            let before = rig.state().await;
            assert_eq!(before["items"][0]["message_id"], original.1.message_id);
            assert_eq!(before["items"][1]["message_id"], successor.1.message_id);
            let cancel = mailbox_cancel_queued_primary_message(
                &rig.shared,
                &ProviderKind::Claude,
                rig.channel,
                MessageId::new(original.1.message_id),
            )
            .await;
            assert!(cancel.persistence_error.is_none() && cancel.removed.is_some());
            assert_eq!(origin_receipts(&pool, ORIGIN).await, ["cancelled"]);
            // Keep the provider alive through the moved-front look. On the broken path that
            // watch ends silently; still open the gate below and check actual delivery.
            if let Ok(result) = tokio::time::timeout(Duration::from_secs(10), settled.recv()).await
            {
                assert_eq!(result, Some(Err(START_WAITS.into())));
            }
            successor
        } else {
            tokio::time::sleep(Duration::from_secs(3)).await;
            original
        };
        assert!(events(&rig.renderer).is_empty());
        assert!(!orphan.execution_ended().await);
        orphan.assert_bound().await;
        let mut held_expected = false;
        for event in launches.try_iter() {
            match event {
                RootRecoveryDriveEvent::Handoff(message, held) => {
                    held_expected |= message == expected.1.message_id;
                    assert_eq!(held, Err(START_WAITS.into()))
                }
                RootRecoveryDriveEvent::Launch { .. } => {
                    panic!("claimed the start while its provider was alive")
                }
            }
        }
        orphan.exit_provider();
        assert!(orphan.execution_ended().await);
        debt.settle(&rig).await;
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
                        assert_eq!(held, Err(START_WAITS.into()))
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
    if matches!(
        case,
        Read::Early | Read::CachedSource | Read::MarkedRow | Read::IdleBootWake
    ) {
        if case == Read::Early {
            use crate::services::claude_tui::input::{
                final_prompt_ready, prompt_readiness_snapshot,
            };
            use crate::services::tui_turn_state::{TuiTurnState, observe_claude_jsonl_turn_state};
            assert_eq!(
                observe_claude_jsonl_turn_state(&rig.transcript),
                TuiTurnState::Unknown
            );
            assert!(!final_prompt_ready(&prompt_readiness_snapshot(&name)));
            let front = rig
                .mailbox
                .v2_request(|slot| {
                    let owner = slot.as_ref().ok_or("no owner")?;
                    owner.front().ok_or_else(|| "no front".to_string())
                })
                .await
                .unwrap();
            let context = front_context(&rig.mailbox, &front).await.unwrap().unwrap();
            let wait = start_waits(&rig.shared, rig.channel, &context, false).await;
            assert!(matches!(wait, Wait::Go));
            shim.composer_ready();
        }
        if case == Read::MarkedRow {
            RecoveryHold::install(&rig, case).await;
        }
        let _prior = if case == Read::IdleBootWake {
            shim.composer_ready();
            let prior = RecoveryHold::install(&rig, Read::UnsettledBootInput).await;
            let front = rig
                .mailbox
                .v2_request(|slot| {
                    slot.as_ref()
                        .unwrap()
                        .front()
                        .ok_or("missing wake-watch".into())
                })
                .await
                .unwrap();
            let context = front_context(&rig.mailbox, &front).await.unwrap().unwrap();
            assert_eq!(context["source"], "wake-watch");
            assert_eq!(context["metadata"]["human_input"]["origin_id"], ORIGIN);
            Some(prior)
        } else {
            None
        };
        let final_pass = (case == Read::CachedSource)
            .then(|| FinalPass::Observe(DrivePass::observe(&mut drive).next_completion(None)));
        let (completed, bridge) = tokio::sync::oneshot::channel();
        *discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
            .lock()
            .unwrap() = Some((rig.channel, completed));
        wake(drive.clone());
        runs_once(
            &rig,
            &pool,
            ORIGIN,
            &mut settled,
            bridge,
            append,
            final_pass,
        )
        .await;
        if case == Read::MarkedRow {
            assert_eq!(origin_receipts(&pool, MARKED_ORIGIN).await, ["completed"]);
        }
        if case == Read::CachedSource {
            assert_eq!(
                fs::read_to_string(shim.dir.join("cwds")).unwrap().trim(),
                "2",
                "native source must use the cached late read"
            );
            assert!(
                !shim.dir.join("failed").exists(),
                "native source must not be resolved a third time"
            );
        }
        drop(rig);
        pool.close().await;
        db.drop().await;
        return;
    }
    if case == Read::LateAgain {
        let row = discord::runtime_store::discord_inflight_root().unwrap();
        let row = row.join("claude").join(format!("{id}.json"));
        shim.busy_once_claimed(&row, &rig.transcript);
        crate::services::discord::queue_io::input_owner::drive::wake(drive);
        for round in 0..3 {
            // Each late hold is a scheduling hold: no start failure, retained input or notice.
            let held = next_settle(&mut settled, &rig.trace).await;
            assert_eq!(held, Err(START_WAITS.into()), "round {round}");
            assert!(
                !shim.dir.join("busy-armed").exists(),
                "round {round}: no claimed read"
            );
            let state = rig.state().await;
            let count = |key: &str| state[key].as_array().unwrap().len();
            let queued = (count("items"), count("retained_inputs"));
            assert_eq!(queued, (1, 0), "round {round}: {state}");
            let owed = "SELECT count(*) FROM message_outbox WHERE source='retained_input_notice'";
            let owed: i64 = sqlx::query_scalar(owed).fetch_one(&pool).await.unwrap();
            assert_eq!(owed, 0, "round {round}");
            wait("the held attempt's row cleared", || !row.exists());
            if round < 2 {
                shim.busy_once_claimed(&row, &rig.transcript);
            }
            append(IDLE);
        }
        let (completed, bridge) = tokio::sync::oneshot::channel();
        *discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
            .lock()
            .unwrap() = Some((rig.channel, completed));
        runs_once(&rig, &pool, ORIGIN, &mut settled, bridge, append, None).await;
        drop(rig);
        pool.close().await;
        db.drop().await;
        return;
    }
    crate::services::discord::queue_io::input_owner::drive::wake(drive);
    if case == Read::LateBusy {
        shim.parked().await;
        append(BUSY);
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
        Err(START_WAITS.to_string()),
        Vec::<String>::new(),
        true,
        false,
        Vec::<String>::new(),
    );
    assert_eq!(busy, expected, "{}", rig.trace.text());
    if early || case == Read::Armed {
        // Held before its claim: no headless turn began and nothing was posted.
        let started = rig.trace.text().contains(&headless);
        let posted = (rig.mock.written_texts().len(), rig.mock.deleted().len());
        assert_eq!((started, posted), (false, (0, 0)), "{}", rig.trace.text());
    }
    if case == Read::Unlooked {
        assert!(rig.mock.failed_channel_reads() > 0, "no lookup failed");
    }
    let state = rig.state().await;
    assert_eq!(state["items"].as_array().unwrap().len(), 1, "{state}");
    assert!(state["head_injection"].is_null(), "unattempted: {state}");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !matches!(answer().await, Ok(Some(InputResult::Accepted { .. }))) {
        assert!(std::time::Instant::now() < deadline, "not accepted again");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if case == Read::Armed {
        // The native turn ends while the pane reads unknown.
        append(&format!("{IDLE}{PERMISSION_MODE}"));
        shim.composer_busy();
    }
    // While the pane reads busy or unknown, the watch hands nothing.
    if let Some(drive) = held_watch {
        observe_held_front(&rig, drive, &mut settled).await;
    } else {
        let again = tokio::time::timeout(Duration::from_secs(6), settled.recv()).await;
        assert!(again.is_err(), "handed while unreadable: {again:?}");
    }
    assert!(events(&rig.renderer).is_empty());
    let (completed, bridge) = tokio::sync::oneshot::channel();
    *discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
        .lock()
        .unwrap() = Some((rig.channel, completed));
    match case {
        Read::LateBusy => append(IDLE),
        Read::Unlooked => rig.mock.heal_channel(id),
        _ => {
            append(IDLE);
            shim.composer_ready();
        }
    }
    runs_once(&rig, &pool, ORIGIN, &mut settled, bridge, append, None).await;
    drop(rig);
    pool.close().await;
    db.drop().await;
}

async fn observe_held_front(
    rig: &IntakeRig,
    drive: Arc<discord::queue_io::input_owner::drive::Drive>,
    settled: &mut tokio::sync::mpsc::UnboundedReceiver<Result<(), String>>,
) {
    use discord::queue_io::input_owner::held_watch::{self, Verdict};
    use tokio::sync::mpsc::error::TryRecvError;

    let started = std::time::Instant::now();
    let message = rig
        .mailbox
        .v2_request(|slot| {
            let front = slot.as_ref().unwrap().front().ok_or("missing held front")?;
            Ok(front.1.message_id)
        })
        .await
        .unwrap();
    assert!(
        held_watch::has_watch(drive.channel) && !held_watch::armed(drive.channel),
        "the drive starts the held front's watch"
    );
    let (generation, completed) = held_watch::watch_observed(drive.clone(), message);
    crate::test_support::wait::await_within(
        async {
            let first = completed.await.unwrap();
            assert_eq!(
                (first.generation, first.verdict),
                (generation, Verdict::Keep)
            );
            let (_, completed) = held_watch::watch_observed(drive, message);
            let second = completed.await.unwrap();
            assert_eq!(
                (second.generation, second.verdict),
                (generation, Verdict::Keep)
            );
        },
        Duration::from_secs(10),
    )
    .await;
    assert!(
        matches!(settled.try_recv(), Err(TryRecvError::Empty)),
        "handed before the pane was ready"
    );
    let held = rig.state().await;
    assert_eq!(held["items"][0]["message_id"], message);
    assert!(held["head_injection"].is_null(), "unattempted: {held}");
    eprintln!("held front observation: {:?}", started.elapsed());
}

#[derive(Clone, Default)]
struct DrivePass(Arc<std::sync::Mutex<Option<oneshot::Sender<()>>>>);

impl DrivePass {
    fn observe(drive: &mut Arc<Drive>) -> Self {
        let pass = Self::default();
        let observed = pass.clone();
        let drive = Arc::get_mut(drive).unwrap();
        let settled = drive
            .settled
            .take()
            .expect("the intake rig reports handoffs");
        drive.settled = Some(Arc::new(move || {
            let completed = observed.0.lock().unwrap().take();
            let settled = settled();
            Box::pin(async move {
                settled.await;
                if let Some(completed) = completed {
                    let _ = completed.send(());
                }
            })
        }));
        pass
    }

    fn next_completion(&self, drive: Option<Arc<Drive>>) -> oneshot::Receiver<()> {
        let (completed, completion) = oneshot::channel();
        let mut pending = self.0.lock().unwrap();
        *pending = Some(completed);
        // The awakened pass can take the sender only once it is armed.
        if let Some(drive) = drive {
            wake(drive);
        }
        completion
    }
}

enum FinalPass {
    Observe(oneshot::Receiver<()>),
    Wake(Arc<Drive>, DrivePass),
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
    final_pass: Option<FinalPass>,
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
    let pass = match final_pass {
        Some(FinalPass::Observe(pass)) => Some(pass),
        Some(FinalPass::Wake(drive, pass)) => {
            assert_eq!(origin_receipts(pool, origin).await, ["completed"]);
            // Arm after completion so the blocked pass and the handoff cannot signal it.
            Some(pass.next_completion(Some(drive)))
        }
        None => None,
    };
    let again = if let Some(pass) = pass {
        await_within(pass, WAIT_CAP)
            .await
            .expect("the observed drive finished its pass");
        settled.try_recv().ok()
    } else {
        tokio::time::timeout(Duration::from_secs(6), settled.recv())
            .await
            .ok()
            .flatten()
    };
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

use crate::services::discord::inflight;
use crate::services::discord::shared_state::ChannelOwners;
use crate::services::discord::turn_finalizer::native_effects::{
    NativeEffectPorts, capture_evidence,
};
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding, SourceId};
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, boot::ActivationRoot,
};

struct BootDebt {
    id: AttemptId,
    source: SourceId,
}

impl BootDebt {
    async fn seed(rig: &IntakeRig, target: Option<Value>) -> Self {
        Self::submit(rig, target, true).await
    }

    async fn submit(rig: &IntakeRig, target: Option<Value>, restart: bool) -> Self {
        use crate::services::claude_tui::owner_input as scope;
        use crate::services::discord::queue_io::input_owner::{effect, pump};
        use crate::services::tui_input::human_frame::history::v2::{Source, native::Intent};
        use crate::services::tui_o::shadow::capture::file_identity;
        let base = discord::runtime_store::agentdesk_root()
            .unwrap()
            .canonicalize()
            .unwrap();
        let channel = rig.channel.get();
        let (queue, namespace) = crate::services::turn_orchestrator::v2_queue(
            &discord::queue_persistence_context(&rig.shared, &ProviderKind::Claude, rig.channel),
            rig.channel,
        )
        .unwrap();
        let singleton = crate::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        let activate =
            || ActivationRoot::activate(&singleton, &base, &namespace, || Ok(())).unwrap();
        let previous = Arc::new(ChannelOwners::new(activate()).unwrap());
        let id = AttemptId {
            namespace: namespace.clone(),
            key: format!("earlier-debt-{channel}"),
        };
        let path = base.join(format!("earlier-{channel}.jsonl"));
        let session = format!("prior-{channel}");
        let line = format!("{}\n", json!({"sessionId":session}));
        fs::write(&path, &line).unwrap();
        let (dev, ino) = file_identity(&fs::metadata(&path).unwrap());
        let source = SourceId {
            session_id: session,
            path,
            dev,
            ino,
        };
        let target = target.unwrap_or_else(|| {
            json!({"host":"herdr","owner":format!("prior-input-{channel}"),
            "root":base,"execution_nonce":format!("{channel:032x}")})
        });
        let offset = line.len() as u64;
        let prior_mailboxes = crate::services::turn_orchestrator::ChannelMailboxRegistry::default();
        let prior_mailbox = prior_mailboxes.handle(rig.channel);
        prior_mailbox
            .v2_adopt(
                queue.with_file_name(format!("previous-{channel}.json")),
                namespace.clone(),
            )
            .await
            .unwrap();
        let original = channel + 9;
        let earlier = serde_json::from_value(json!({
            "author_id":7,"message_id":original,"channel_id":channel,
            "source_message_ids":[original],"queued_generation":1,"text":"earlier queued input",
        }))
        .unwrap();
        assert!(matches!(
            admit(&prior_mailbox, &earlier, AdmissionTicket::new()).await,
            Admission::Accepted(_)
        ));
        let owner = previous.channel(channel).await.unwrap();
        let input = effect::PreparedPayload {
            frame: "earlier queued input".into(),
            sources: vec![original.to_string()],
            attempt: json!({"nonce":id.key,"provider":"claude","target":target,"source":{
                "kind":"existing","session_id":source.session_id,"transcript":source.path,
                "file":[source.dev,source.ino],"offset":offset
            }}),
        };
        let captured = Source {
            target,
            provider: "claude".into(),
            session_id: source.session_id.clone(),
            transcript: source.path.clone(),
            file: [dev, ino],
            offset,
            binding_watermark: None,
        };
        let lease = previous.clone();
        let prior = id.clone();
        let leaf: effect::Leaf = Box::new(move |_| {
            tokio::runtime::Handle::current()
                .block_on(lease.bind_source_for_tests(channel, &prior, captured, 1))?;
            scope::ready_payload().map_err(|error| format!("{error:?}"))?;
            scope::start_payload()?;
            scope::keyed();
            Ok(effect::Completion::Submitted)
        });
        let now = Arc::new(|| chrono::Utc::now().timestamp_millis().max(0) as u64);
        assert_eq!(
            pump::submit_channel_front(
                &prior_mailbox,
                None,
                input,
                Intent::Follower,
                now,
                leaf,
                owner.clone()
            )
            .await
            .unwrap(),
            effect::Completion::Submitted
        );
        drop(owner);
        let restored = if restart {
            drop(previous);
            ChannelOwners::new(activate()).unwrap()
        } else {
            Arc::try_unwrap(previous)
                .unwrap_or_else(|_| panic!("live channel owners still borrowed"))
        };
        assert!(
            rig.shared
                .restart
                .native_channel_owners
                .set(restored)
                .is_ok()
        );
        let owner = rig
            .shared
            .restart
            .native_channel_owners
            .get()
            .unwrap()
            .existing(channel)
            .await
            .unwrap()
            .unwrap();
        let store = owner.lock().await;
        assert!(matches!(
            store.settlement().attempt(&id).unwrap().phase,
            AttemptPhase::Keyed {
                source: Some(_),
                ..
            }
        ));
        assert_eq!(store.has_pending_recovery(), restart);
        Self { id, source }
    }

    async fn settle(self, rig: &IntakeRig) {
        use crate::services::tui_o::writer::input_facts::native::Projection;
        use sha2::Digest;
        let channel = rig.channel.get();
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&self.source.path)
            .unwrap();
        for row in [
            json!({"type":"queue-operation","operation":"enqueue","content":"earlier queued input"}),
            json!({"type":"queue-operation","operation":"popAll"}),
        ] {
            use std::io::Write;
            writeln!(file, "{row}").unwrap();
        }
        file.sync_all().unwrap();
        let prefix = fs::read(&self.source.path).unwrap();
        let through = prefix.len() as u64;
        let digest = hex::encode(sha2::Sha256::digest(&prefix));
        let binding = SourceBinding {
            channel_id: channel,
            provider: ShadowProvider::Claude,
            source: self.source,
        };
        let (_, projection) = Projection::reopen(binding, through, &digest).unwrap();
        let owner = rig
            .shared
            .restart
            .native_channel_owners
            .get()
            .unwrap()
            .channel(channel)
            .await
            .unwrap();
        {
            let mut store = owner.lock().await;
            let evidence = projection
                .unwrap()
                .analyze(&store.native_evidence_registrations())
                .unwrap()
                .evidence
                .pop()
                .unwrap();
            assert_eq!(evidence.disposition, crate::services::tui_input::human_frame::history::v2::native::Disposition::WithdrawnNotExecuted);
            let (command, capture) = capture_evidence(
                store.settlement().attempt(&self.id).unwrap(),
                &self.id,
                &evidence,
                None,
                None,
                None,
                true,
            )
            .unwrap();
            store
                .publish_effect(self.id.clone(), command, capture)
                .await
                .unwrap();
        }
        assert!(
            NativeEffectPorts::new(&rig.shared)
                .drive(&owner, &self.id)
                .await
                .unwrap()
        );
        assert!(matches!(
            owner
                .lock()
                .await
                .settlement()
                .attempt(&self.id)
                .unwrap()
                .phase,
            AttemptPhase::Retired { .. }
        ));
        assert!(
            crate::services::discord::turn_finalizer::native_prepare::ingress_ready(
                &rig.shared,
                rig.channel
            )
            .await
        );
    }
}

const MARKED_ORIGIN: &str = "previous-marked-input";

enum RecoveryHold {
    Boot(BootDebt),
    Row,
}

impl RecoveryHold {
    async fn install(rig: &IntakeRig, case: Read) -> Self {
        let channel = rig.channel.get();
        if case == Read::UnsettledBootInput {
            return Self::Boot(BootDebt::seed(rig, None).await);
        }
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
        if case == Read::MarkedRow {
            row.input_origin_ids.push(MARKED_ORIGIN.to_string());
        }
        row.terminal_receipt =
            (case == Read::MarkedRow).then_some(inflight::TerminalReceiptStamp {
                outcome: crate::db::turns::TerminalOutcome::Completed,
                confirmed_at: chrono::Utc::now(),
            });
        inflight::save_inflight_state_create_new(&row).unwrap();
        assert!(discord::recovery_engine::herdr_row_end::owner::holds_rest(
            &ProviderKind::Claude,
            channel
        ));
        Self::Row
    }

    async fn settle(self, rig: &IntakeRig) {
        let id = rig.channel.get();
        match self {
            Self::Boot(input) => input.settle(rig).await,
            Self::Row => {
                // Another owner finishes the previously unmarked row after the first hold.
                let provider = &rig.shared.provider;
                let row = inflight::load_inflight_state_read_only(provider, id).unwrap();
                let stamp = inflight::TerminalReceiptStamp {
                    outcome: crate::db::turns::TerminalOutcome::Completed,
                    confirmed_at: chrono::Utc::now(),
                };
                assert_eq!(
                    inflight::stamp_terminal_receipt_if_matches_identity(
                        provider,
                        id,
                        &inflight::InflightTurnIdentity::from_state(&row),
                        row.turn_nonce.as_deref(),
                        stamp
                    ),
                    inflight::GuardedSaveOutcome::Saved
                );
                assert!(
                    discord::receipt_settle::settle_marked_row(
                        &rig.shared,
                        &ProviderKind::Claude,
                        id
                    )
                    .await
                );
                assert!(!discord::recovery_engine::herdr_row_end::owner::holds_rest(
                    &ProviderKind::Claude,
                    id
                ));
            }
        }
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
async fn a_start_runs_once_despite_unknown_transcript_and_unrecognized_pane_pg() {
    native_read_pg(
        "a_start_runs_once_despite_unknown_transcript_and_unrecognized_pane_pg",
        7_772_101,
        Read::Early,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claimed_start_owing_a_receipt_runs_once_after_a_late_busy_turn_pg() {
    native_read_pg(
        "a_claimed_start_owing_a_receipt_runs_once_after_a_late_busy_turn_pg",
        7_772_107,
        Read::LateBusy,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restarted_idle_pane_delivers_wake_watch_without_waiting_for_prior_settlement_pg() {
    native_read_pg(
        "restarted_idle_pane_delivers_wake_watch_without_waiting_for_prior_settlement_pg",
        8_705_100,
        Read::IdleBootWake,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_unsettled_input_does_not_delay_queued_wake_pg() {
    native_read_pg(
        "live_unsettled_input_does_not_delay_queued_wake_pg",
        8705111,
        Read::LiveWake,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_unsettled_input_does_not_delay_queued_discord_pg() {
    native_read_pg(
        "live_unsettled_input_does_not_delay_queued_discord_pg",
        8705112,
        Read::LiveDiscord,
    )
    .await;
}

//! Durable recovery and pane naming before a queued start may claim its front.
use super::*;
use crate::test_support::wait::{WAIT_CAP, await_within};
use discord::queue_io::input_owner::drive::{Drive, wake};
use tokio::sync::oneshot;

#[path = "owner_input_codex_native_tests.rs"]
pub(super) mod codex;

const START_RECOVERY_PENDING: &str = "NotSent(\"start_recovery_pending\")";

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

#[derive(Clone, Copy, PartialEq, Debug)]
enum Read {
    Unlooked,
    UnsettledBootInput,
    RestartedRow,
    MarkedRow,
    EarlierBound,
    CancelledBootFront,
}

use crate::services::session_host::herdr_socket_rig_tests as herdr;
async fn start_meets(id: u64, case: Read, host: Option<herdr::HerdrRig>) {
    use crate::services::agents::input_result::{InputResult, OriginChannel, lookup};
    const ORIGIN: &str = "G-native-read";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut rig = IntakeRig::turn_start_stored(id, pool.clone(), ORIGIN).await;
    if host.is_some() {
        Arc::get_mut(&mut rig.shared)
            .unwrap()
            .restart
            .current_generation = 5;
    }
    let key = discord::adk_session::build_adk_session_key(
        &rig.shared,
        rig.channel,
        &ProviderKind::Claude,
        None,
    );
    let key = key.await.expect("channel session key");
    discord::inflight::seed_session_row_keyed(&pool, &key, rig.channel.get(), None).await;
    if case == Read::Unlooked {
        let mut core = rig.shared.core.lock().await;
        core.sessions.get_mut(&rig.channel).unwrap().channel_name = None;
    }
    let native = rig.renderer.join("transcript");
    if case == Read::Unlooked {
        rig.mock.fail_channel(id);
    }
    fs::write(&native, IDLE).unwrap();
    fs::remove_file(&rig.transcript).unwrap();
    fs::hard_link(&native, &rig.transcript).unwrap();
    let append = |rows: &str| {
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&rig.transcript)
            .unwrap();
        std::io::Write::write_all(&mut file, rows.as_bytes()).unwrap();
    };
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
    let (mut drive, mut settled) = rig.drive();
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
            Err(START_RECOVERY_PENDING.into())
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
            Err(START_RECOVERY_PENDING.into())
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
                assert_eq!(result, Some(Err(START_RECOVERY_PENDING.into())));
            }
            successor
        } else {
            tokio::time::sleep(Duration::from_secs(3)).await;
            original
        };
        assert!(events(&rig.renderer).is_empty());
        assert!(!native_prepare::boot_ready(&rig.shared, rig.channel).await);
        orphan.assert_bound().await;
        let mut held_expected = false;
        for event in launches.try_iter() {
            match event {
                RootRecoveryDriveEvent::Handoff(message, held) => {
                    held_expected |= message == expected.1.message_id;
                    assert_eq!(held, Err(START_RECOVERY_PENDING.into()))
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
                        assert_eq!(held, Err(START_RECOVERY_PENDING.into()))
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
        RecoveryHold::install(&rig, case).await;
    } else {
        wake(drive.clone());
        assert_eq!(
            next_settle(&mut settled, &rig.trace).await,
            Err(START_RECOVERY_PENDING.into())
        );
        assert!(rig.mock.failed_channel_reads() > 0, "no lookup failed");
        assert!(events(&rig.renderer).is_empty());
        assert!(rig.state().await["head_injection"].is_null());
        rig.mock.heal_channel(id);
    }
    let (completed, bridge) = oneshot::channel();
    *discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
        .lock()
        .unwrap() = Some((rig.channel, completed));
    if case == Read::MarkedRow {
        wake(drive);
    }
    runs_once(&rig, &pool, ORIGIN, &mut settled, bridge, append, None).await;
    if case == Read::MarkedRow {
        assert_eq!(origin_receipts(&pool, MARKED_ORIGIN).await, ["completed"]);
    }
    drop(rig);
    pool.close().await;
    db.drop().await;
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

use crate::services::discord::{inflight, turn_finalizer::native_prepare};
use crate::services::tui_input::human_frame::history::v2::native_support::Fixture as NativeFixture;

const MARKED_ORIGIN: &str = "previous-marked-input";

enum RecoveryHold {
    Boot(Box<NativeFixture>),
    Row,
}

impl RecoveryHold {
    async fn install(rig: &IntakeRig, case: Read) -> Self {
        let channel = rig.channel.get();
        if case == Read::UnsettledBootInput {
            let root = discord::runtime_store::runtime_root().unwrap();
            let input = NativeFixture::at(root.join("injected_frames.json"), channel, false);
            input
                .history
                .note_native_any_key("native-fixture", &input.ticket)
                .unwrap();
            native_prepare::BootInputs::prepare_off_worker(root, 2)
                .await
                .unwrap()
                .restore(&rig.shared)
                .await
                .unwrap();
            assert!(!native_prepare::boot_ready(&rig.shared, rig.channel).await);
            return Self::Boot(Box::new(input));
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
            Self::Boot(input) => {
                use crate::services::tui_input::human_frame::history::v2::native::Disposition;
                use crate::services::tui_o::writer::{
                    binding::BindingLog, input_facts::native::Evidence,
                };
                let ns = "native-fixture";
                let mut outcome = NativeFixture::outcome(Disposition::Cancelled);
                let evidence = Evidence::completed_for_test(
                    ns.into(),
                    input.ticket.clone(),
                    1,
                    (1, 2, 3),
                    "earlier-member".into(),
                    outcome.disposition.clone(),
                );
                outcome.range = Some([1, 3]);
                outcome.extra.insert("native_proof".into(), json!(evidence));
                input
                    .history
                    .record_native_outcome(ns, &input.ticket, &outcome)
                    .unwrap();
                let writer =
                    native_prepare::supply_port(id, rig.shared.clone(), Arc::new(BindingLog));
                writer.inner.retry().await;
                assert!(
                    input
                        .history
                        .native_settlement(ns, &input.ticket)
                        .unwrap()
                        .cleanup_complete
                );
                assert!(
                    rig.shared
                        .turn_finalizer
                        .native_boot_ready(rig.channel)
                        .await
                );
            }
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
async fn a_start_behind_an_unsettled_boot_input_is_delivered_once_it_settles_pg() {
    native_read_pg(
        "a_start_behind_an_unsettled_boot_input_is_delivered_once_it_settles_pg",
        8_457_101,
        Read::UnsettledBootInput,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_behind_a_restarted_herdr_row_is_delivered_once_it_settles_pg() {
    native_read_pg(
        "a_start_behind_a_restarted_herdr_row_is_delivered_once_it_settles_pg",
        8_457_102,
        Read::RestartedRow,
    )
    .await;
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
fn i8457r_a_bound_provider_exits_without_retire_and_the_waiting_start_is_delivered_pg() {
    if !creator_child(concat!(
        module_path!(),
        "::i8457r_a_bound_provider_exits_without_retire_and_the_waiting_start_is_delivered_pg"
    )) {
        return;
    }
    earlier_bound_pg(8_457_104, Read::EarlierBound);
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
async fn a_start_whose_pane_name_lookup_failed_waits_unclaimed_until_named_pg() {
    native_read_pg(
        "a_start_whose_pane_name_lookup_failed_waits_unclaimed_until_named_pg",
        7_772_111,
        Read::Unlooked,
    )
    .await;
}

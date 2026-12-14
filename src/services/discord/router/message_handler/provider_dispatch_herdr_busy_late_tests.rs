//! A real owned late hold recovers only its unchanged front through a verified clear.
use super::*;
use crate::services::discord::queue_io::input_owner::drive::{Drive, Handoff, wake};
use crate::services::discord::queue_io::input_owner::refusal::Failure;
use crate::services::discord::router::message_handler::provider_dispatch as dispatch;
use tokio::sync::mpsc;

enum Pass {
    Handoff(Option<Result<(), String>>),
}

type Passes = mpsc::UnboundedReceiver<Pass>;

fn actual_drive(intake: &Intake) -> (Arc<Drive>, mpsc::UnboundedSender<Pass>, Passes) {
    let shared = intake.shared.clone();
    let channel = ChannelId::new(CHANNEL);
    let idle: Handoff = Arc::new(move |front| {
        let shared = shared.clone();
        Box::pin(async move {
            dispatch::start_idle_for_test(shared, channel, front)
                .await
                .map_err(Failure::legacy)
        })
    });
    let mut drive = dispatch::owner_drive_for_test(
        (intake.mailbox.clone(), intake.shared.pg_pool.clone()),
        (ProviderKind::Claude, CHANNEL),
        idle,
        Some(intake.shared.clone()),
    );
    let actual = drive.handoff.clone();
    let result = Arc::new(Mutex::new(None));
    let handed = result.clone();
    Arc::get_mut(&mut drive).unwrap().handoff = Arc::new(move |front| {
        let (actual, handed) = (actual.clone(), handed.clone());
        Box::pin(async move {
            let result = actual(front).await;
            *handed.lock().unwrap() = Some(result.clone().map_err(String::from));
            result
        })
    });
    let settled = drive.settled.clone();
    let (sender, receiver) = mpsc::unbounded_channel();
    let handoff_sender = sender.clone();
    Arc::get_mut(&mut drive).unwrap().settled = Some(Arc::new(move || {
        let (result, settled, sender) = (result.clone(), settled.clone(), handoff_sender.clone());
        Box::pin(async move {
            if let Some(settled) = settled {
                settled().await;
            }
            let _ = sender.send(Pass::Handoff(result.lock().unwrap().take()));
        })
    }));
    (drive, sender, receiver)
}

async fn queued(intake: &Intake) -> PendingQueueItem {
    let original = serde_json::from_value(json!({
        "author_id":7, "message_id":MESSAGE, "channel_id":CHANNEL,
        "source_message_ids":[MESSAGE], "queued_generation":1, "text":INPUT
    }))
    .unwrap();
    assert!(matches!(
        admit(&intake.mailbox, &original, AdmissionTicket::new()).await,
        OwnerAdmission::Accepted(_)
    ));
    intake
        .mailbox
        .v2_request(|slot| {
            let front = slot.as_ref().ok_or("no owner")?.front().ok_or("no front")?;
            Ok(front.1)
        })
        .await
        .unwrap()
}

async fn state(intake: &Intake) -> Value {
    intake
        .mailbox
        .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json())
        .await
        .unwrap()
}

async fn next_pass(passes: &mut Passes) -> Pass {
    tokio::time::timeout(LIMIT, passes.recv())
        .await
        .expect("the actual owner drive settles")
        .expect("the drive stays observed")
}

async fn next_handoff_pass(passes: &mut Passes) -> Option<Result<(), String>> {
    match next_pass(passes).await {
        Pass::Handoff(result) => result,
    }
}

fn hide_bound_source(started: &Started) {
    std::fs::rename(&started.path, started.path.with_extension("unavailable")).unwrap();
    assert!(host::channel_accepts(CHANNEL));
}

async fn late_missing_source(
    fx: &Fixture,
    intake: &Intake,
    started: &Started,
) -> (Arc<Drive>, Passes, PendingQueueItem) {
    let before = dispatch::OwnerTurn::probes(CHANNEL);
    let original = queued(intake).await;
    let heads = write_on_enter(fx, intake, &started.session, &started.path, false);
    let (drive, _, mut passes) = actual_drive(intake);
    let (entered, release) = dispatch::OwnerTurn::pause_late(CHANNEL);
    wake(drive.clone());
    if let Err(error) = entered.recv_timeout(LIMIT) {
        let result = next_handoff_pass(&mut passes)
            .await
            .expect("the real intake ran");
        assert_eq!(result, Ok(()), "the baseline actual Idle caller completes");
        let heads = heads.lock().unwrap();
        assert_eq!(
            heads.len(),
            2,
            "the baseline actual caller pasted and entered"
        );
        for head in heads.iter() {
            assert_eq!(head["original"]["message_id"], original.message_id);
            assert_eq!(
                head["original"]["queued_generation"],
                original.queued_generation
            );
        }
        assert!(
            dispatch::OwnerTurn::probes(CHANNEL).1 > before.1,
            "actual execute_owned sent the original without entering its late source observation: {error}"
        );
        panic!("the late observation did not publish its requested pause: {error}");
    }
    hide_bound_source(started);
    release.send(()).unwrap();
    let result = next_handoff_pass(&mut passes)
        .await
        .expect("the first pass ran an actual intake");
    assert!(
        result
            .as_ref()
            .is_err_and(|error| error.starts_with("NotSent(")),
        "the unreadable late source must hold before any key: {result:?}"
    );
    let after = dispatch::OwnerTurn::probes(CHANNEL);
    assert_eq!((after.0 - before.0, after.1 - before.1), (1, 1));
    let held = state(intake).await;
    assert!(
        host::channel_accepts(CHANNEL),
        "the source hold is not an O ownership refusal"
    );
    assert_eq!(held["items"], json!([original]), "{held}");
    assert!(held["head_injection"].is_null(), "{held}");
    assert_eq!(held["retained_inputs"], json!([]), "{held}");
    (drive, passes, original)
}

async fn awaited(fx: &Fixture, nonce: &str, session: &str) -> PathBuf {
    let path = tokio::task::block_in_place(|| reconnect::clear_pending(fx, session));
    assert!(!path.exists(), "a clear Pending precedes its new JSONL");
    let clear = crate::services::claude::herdr_turn::awaited_clear(CHANNEL, fx.logical(), nonce)
        .expect("the same execution's canonical clear is verified");
    assert_eq!(clear.session_id, session);
    assert_eq!(clear.transcript.as_deref(), path.to_str());
    let raw: Option<Value> =
        sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id = $1")
            .bind(CHANNEL.to_string())
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    let HostedRecord::Known(record) = HostedRecord::decode(raw.as_ref()) else {
        panic!("the same Bound execution remains recorded")
    };
    assert_eq!(record.execution_nonce, nonce);
    assert_eq!(record.state, HostedState::Bound);
    path
}

pub(super) fn write_on_enter(
    fx: &Fixture,
    intake: &Intake,
    session: &str,
    path: &Path,
    fresh: bool,
) -> Arc<Mutex<Vec<Value>>> {
    let (path, session) = (path.to_path_buf(), session.to_string());
    let body = Arc::new(Mutex::new(String::new()));
    let heads = Arc::new(Mutex::new(Vec::new()));
    let (seen, mailbox, runtime) = (
        heads.clone(),
        intake.mailbox.clone(),
        intake.runtime.handle().clone(),
    );
    fx.rig.on_send(move |params| {
        let snapshot = runtime
            .block_on(mailbox.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json()))
            .unwrap();
        seen.lock().unwrap().push(snapshot["head_injection"].clone());
        if let Some(text) = params["text"].as_str() {
            let text = text
                .strip_prefix("\u{1b}[200~")
                .and_then(|text| text.strip_suffix("\u{1b}[201~"))
                .unwrap_or(text);
            *body.lock().unwrap() = text.to_string();
        }
        if params["keys"] == json!(["enter"]) {
            if fresh {
                assert!(!path.exists(), "no JSONL existed before the actual Enter");
            }
            let now = chrono::Utc::now().to_rfc3339();
            let answer_id = uuid();
            append(&path, &[
                json!({"type":"user","uuid":uuid(),"sessionId":session,
                    "timestamp":now,"message":{"role":"user","content":body.lock().unwrap().clone()}}),
                json!({"type":"assistant","uuid":answer_id,"sessionId":session,
                    "apiBlockIndex":0,"timestamp":now,"message":{"id":answer_id,"role":"assistant",
                        "content":[{"type":"text","text":"the cleared session answered"}],"stop_reason":"end_turn"}}),
                json!({"type":"system","subtype":"turn_duration","sessionId":session,"timestamp":now}),
            ]);
        }
    });
    heads
}

#[test]
fn a_clear_discarded_late_held_original_never_returns_on_verified_clear_pg() {
    let fx = Fixture::new("busy-late-discard-entry", None);
    let launcher = Arc::new(Launcher::default());
    let (nonce, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::new(&fx, &started);
    intake.runtime.block_on(async {
        let (drive, mut passes, original) = late_missing_source(&fx, &intake, &started).await;
        let persistence = discord::queue_persistence_context(
            &intake.shared,
            &ProviderKind::Claude,
            ChannelId::new(CHANNEL),
        );
        let cleared = intake.mailbox.clear(persistence).await;
        assert!(
            cleared
                .discarded_message_ids
                .contains(&MessageId::new(original.message_id))
        );
        let path = awaited(&fx, &nonce, &uuid()).await;
        for _ in 0..2 {
            wake(drive.clone());
            assert_eq!(
                next_handoff_pass(&mut passes).await,
                None,
                "there is no front to retry"
            );
        }
        assert!(
            tokio::time::timeout(Duration::from_secs(5), passes.recv())
                .await
                .is_err(),
            "the obsolete held watch revives nothing"
        );
        assert!(!path.exists());
        assert_eq!(fx.rig.sends().len(), before);
        assert_eq!(state(&intake).await["items"], json!([]));
    });
}

#[test]
fn unavailable_herdr_output_keeps_owned_input_in_custody_pg() {
    use crate::services::claude_tui::host_input::busy::BusyState;

    let fx = Fixture::new("busy-output-unavailable", None);
    let (_, started) = reconnect::launch(&fx, &Arc::new(Launcher::default()));
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::with_parked_writer(&fx, &started);
    intake.runtime.block_on(async {
        http_start::native_busy(&started);
        intake.install_holder(&fx, &started).await;
        let front = intake.front().await;
        let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL).unwrap();
        let host = crate::services::turn_host::for_turn(
            Some(&fx.pool),
            &ProviderKind::Claude,
            CHANNEL,
            row.session_key.as_deref(),
        )
        .await;
        let read = || {
            claude_handoff::observe_busy(CHANNEL, fx.logical(), &host, &intake.shared.token_hash)
        };
        let ready = read();
        let intended = crate::services::claude_tui::busy_inject::Request {
            session: fx.logical(),
            transcript: &started.path,
            source: "discord",
            author: "7",
            name: "discord:7",
            nonce: "receipt",
            text: INPUT,
        };
        assert_eq!(ready.transcript(), Some(started.path.as_path()));
        assert!(ready.admits_for_test(&intended));
        let before = fx.rig.sends().len();
        let _unselected = test_override::force_channels(&[]);
        let observed = read();
        assert_eq!(observed.state(), BusyState::Held);
        assert_eq!(observed.held_reason(), Some("output_not_ready"));
        assert!(observed.transcript().is_none());
        assert!(
            !ready.admits_for_test(&intended),
            "lost output custody must revoke the write permit"
        );
        let result = dispatch::hand_busy(
            (intake.mailbox.clone(), Some(fx.pool.clone())),
            ProviderKind::Claude,
            (CHANNEL, front.clone()),
            Some(intake.shared.clone()),
        )
        .await;
        assert!(
            result.is_err(),
            "an input with no output reader must stay unsent"
        );
        assert_eq!(state(&intake).await["items"], json!([front.1]));
        assert_eq!(fx.rig.sends().len(), before);
    });
}

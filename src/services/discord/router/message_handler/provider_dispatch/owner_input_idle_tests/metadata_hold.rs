use super::*;

const METADATA: &str = concat!(
    "{\"type\":\"last-prompt\"}\n",
    "{\"type\":\"ai-title\"}\n",
    "{\"type\":\"mode\"}\n",
    "{\"type\":\"permission-mode\"}\n",
    "{\"type\":\"session-owner\"}\n",
    "{\"type\":\"atis-latch\"}\n",
);

type Handoffs = std::sync::mpsc::Receiver<(Front, Settled)>;

fn notice_drive(
    rig: &Rig,
    pool: sqlx::PgPool,
) -> (Arc<Drive>, Handoffs, std::sync::mpsc::Receiver<()>) {
    let (fronts, inbox) = std::sync::mpsc::channel::<(Front, Settled)>();
    let idle: Handoff = Arc::new(move |front| {
        let (settled, answer) = tokio::sync::oneshot::channel();
        let sent = fronts.send((front, settled));
        Box::pin(async move {
            sent.map_err(|e| e.to_string())?;
            answer.await.map_err(|e| e.to_string())?
        })
    });
    let pump = owner_drive(
        (rig.mailbox.clone(), Some(pool)),
        (ProviderKind::Claude, rig.channel),
        idle,
        None,
    );
    pump.settled
        .as_ref()
        .expect("owner attaches its actual notice drain");
    let (pump, passes) = observe_pass(pump);
    (pump, inbox, passes)
}

pub(super) fn observe_pass(mut pump: Arc<Drive>) -> (Arc<Drive>, std::sync::mpsc::Receiver<()>) {
    let driver = Arc::get_mut(&mut pump).unwrap();
    let drain = driver.settled.take();
    let (passed, passes) = std::sync::mpsc::channel();
    driver.settled = Some(Arc::new(move || {
        let pending = drain.as_ref().map(|drain| drain());
        let passed = passed.clone();
        Box::pin(async move {
            if let Some(pending) = pending {
                pending.await;
            }
            let _ = passed.send(());
        })
    }));
    (pump, passes)
}

pub(super) fn assert_finished_pass(passes: &std::sync::mpsc::Receiver<()>, inbox: &Handoffs) {
    let started = std::time::Instant::now();
    crate::test_support::wait::recv_within(passes, Duration::from_secs(3));
    assert!(inbox.try_recv().is_err(), "nothing more is handed on");
    eprintln!("idle two-front observation: {:?}", started.elapsed());
}

#[test]
fn tmux_metadata_only_followup_delivers_once_without_a_refusal_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = rig(
        "oi-tmux-metadata-held",
        7_272_714,
        "normal",
        view("", false),
        METADATA,
    );
    let native = uuid::Uuid::new_v4().to_string();
    rehydrate(&rig, &native);
    let transcript = rig.transcript();
    assert_eq!(
        crate::services::tui_turn_state::observe_claude_jsonl_turn_state(&transcript),
        crate::services::tui_turn_state::TuiTurnState::Unknown
    );
    let elsewhere = tempfile::tempdir().unwrap();
    let (db, pool) = rig.runtime.block_on(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        (db, pool)
    });
    let (pump, inbox, passes) = notice_drive(&rig, pool.clone());

    let mut answering = answers(&rig);
    rig.wake(&pump);
    let front = crate::test_support::wait::recv_within(&inbox, WAIT_CAP);
    let (result, sent) = idle_turn(
        &rig,
        (&native, elsewhere.path()),
        answering.token(),
        front,
        |_| None,
    );
    answering.finish();
    assert_eq!(result, Ok(()));
    assert_finished_pass(&passes, &inbox);
    assert_eq!(enters(&rig.renderer), 1);
    assert_eq!(sent.iter().filter(|message| matches!(message, StreamMessage::Text { content } if content.contains("answer 1"))).count(), 1);
    let snapshot = rig.snapshot();
    assert_eq!(snapshot["items"], json!([]));
    assert_eq!(snapshot["retained_inputs"], json!([]));
    assert!(matches!(rig.bind(), TurnBind::Settled(_)));
    let notices: i64 = rig.runtime.block_on(sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_outbox WHERE reason_code = 'refused.readiness_unproven'",
    ).fetch_one(&pool)).unwrap();
    assert_eq!(notices, 0);
    rig.runtime.block_on(async {
        pool.close().await;
        db.drop().await;
    });
    crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&rig.name);
}

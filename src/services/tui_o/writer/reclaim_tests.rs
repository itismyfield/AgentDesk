//! A Pending its pane moved past, driven from the hook receiver through the real binding judgment
//! to O: a later Pending, or a later prompt of the bound session, supersedes it and O passes it.

use super::*;
use crate::services::claude_tui::hook_server::adoption_retry::retry_deferred_claude_adoptions;
use crate::services::claude_tui::hook_server::observation_ingress::{
    observe_binding_hook, tests::backdate_fixture_pin,
};
use crate::services::claude_tui::hook_server::relay_receipts::RELAY_PUBLISHED_AT_HEADER;
use crate::services::session_host;
use crate::services::tui_o::store::rotation::Boundary;
use crate::services::tui_o::writer::binding::BindingLog;
use crate::services::tui_prompt_dedupe::binding_context::{
    BINDING_HEADER, BindingContext, CapturedContext, HookBindingEnvelope, PreparedIncarnation,
};

impl ProducerPane {
    fn history(&self) -> crate::services::claude_tui::source_verify::SourceHistory {
        let marker = session_host::session_temp_path(self.tmux, "spawn_nonce");
        let nonce = std::fs::read_to_string(marker).unwrap();
        p5::claude_history(CHANNEL, self.tmux, Some(nonce.trim()))
            .unwrap()
            .1
    }
}

/// A channel whose O store starts on launch session `a`'s transcript, and that transcript's path.
fn launched(a: &str) -> (Harness, PathBuf) {
    let mut bound_a = None;
    let harness = Harness::build(|runtime| {
        let path = runtime.join(format!("{a}.jsonl"));
        let body = session_row(a);
        std::fs::write(&path, &body).unwrap();
        let source_id = source_id_for(a, &path).unwrap();
        bound_a = Some(path);
        let delivery_start = body.len() as u64;
        let prefix_hash = hex::encode(Sha256::digest(&body));
        vec![InitSource {
            source_id,
            delivery_start,
            prefix_hash,
        }]
    });
    harness.gate.acquired();
    (harness, bound_a.unwrap())
}

fn execution_headers(pane: &ProducerPane, session: &str, path: &Path) -> axum::http::HeaderMap {
    let marker = session_host::session_temp_path(pane.tmux, "spawn_nonce");
    let execution_nonce = std::fs::read_to_string(marker).unwrap();
    let prepared = PreparedIncarnation::create(BindingContext {
        schema: 1,
        provider: "claude".into(),
        created_at: pane.base,
        execution_nonce,
        tmux_session: pane.tmux.into(),
        channel_id: Some(CHANNEL),
        owner_runtime_root: session_host::current_tmux_owner_marker(),
        host: None,
        expected_native_session_id: Some(session.into()),
        launch_mode: "fresh".into(),
        provider_root: path.parent().and_then(Path::parent).map(Path::to_path_buf),
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap();
    binding_headers(prepared.context)
}

fn binding_headers(context: BindingContext) -> axum::http::HeaderMap {
    let envelope = HookBindingEnvelope {
        context: CapturedContext::Captured(context.into()),
        observed: Default::default(),
    };
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(BINDING_HEADER, envelope.encode().unwrap().parse().unwrap());
    headers
}

#[tokio::test(start_paused = true)]
async fn hook_refresh_recovers_one_cursor_and_reposts_nothing_after_interrupt() {
    use crate::services::tui_o::shadow::capture::renumber;
    use crate::services::tui_o::store::{CURSOR_DIR, STORE_DIR_NAME, StoreError, fault};

    for step in [
        Some(fault::Step::RefreshBeforeIntent),
        Some(fault::Step::RefreshInstall),
        None,
    ] {
        let committed = step != Some(fault::Step::RefreshBeforeIntent);
        let session = uuid::Uuid::new_v4().to_string();
        let (harness, path) = launched(&session);
        let pane = ProducerPane::launch(&session, &path);
        let headers = execution_headers(&pane, &session, &path);
        pane.http(
            "SessionStart",
            Some("startup"),
            &session,
            &session,
            &path,
            1,
        );
        let old = pane.history().current.unwrap().pin.unwrap();
        let bindings = Arc::new(BindingLog);
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        append(&path, &row("old", "already posted"));
        polls(4).await;
        halt(stop, task).await;
        let before = harness.channel().cursor(&old).unwrap().clone();
        assert_eq!(harness.port.posts(), ["already posted"]);

        backdate_fixture_pin(CHANNEL, &old);
        let device = renumber::shift(&path, 1 << 40);
        let live = source_id_for(&session, &path).unwrap();
        let dir = harness
            ._runtime
            .path()
            .join(STORE_DIR_NAME)
            .join(CHANNEL.to_string());
        let cursor_dir = dir.join(CURSOR_DIR);
        let fault_dir = if committed { &cursor_dir } else { &dir };
        let failing = step
            .map(|step| fault::plant(fault_dir, step, std::io::ErrorKind::StorageFull, Some(1)));
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        let payload = serde_json::json!({"session_id": session, "transcript_path": path});
        assert!(
            !observe_binding_hook(
                "claude",
                "Stop",
                Some(&session),
                Some(&session),
                &payload,
                &headers
            )
            .refused_for_test()
        );
        polls(4).await;
        if let Some(step) = step {
            assert!(task.is_finished(), "{step:?} must interrupt publication");
            assert!(task.await.unwrap().is_some());
            fault::strike(fault_dir, step).unwrap();
        } else {
            halt(stop, task).await;
        }
        drop(failing);

        if step == Some(fault::Step::RefreshInstall) {
            assert_eq!(std::fs::read_dir(&cursor_dir).unwrap().count(), 2);
            assert!(
                matches!(harness.store.peek_cursors(CHANNEL), Err(StoreError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock)
            );
            assert!(
                matches!(harness.store.peek_rotation(CHANNEL), Err(StoreError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock)
            );
        } else if !committed {
            assert_eq!(
                harness.store.peek_cursors(CHANNEL).unwrap(),
                [before.clone()]
            );
        }
        let store = harness.channel();
        let mut cursor = before.clone();
        cursor.source = if committed { live.clone() } else { old };
        assert_eq!(store.cursors().collect::<Vec<_>>(), [&cursor]);
        drop(store);

        cursor.source = live.clone();
        for _ in 0..2 {
            let (stop, task) =
                spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
            polls(4).await;
            halt(stop, task).await;
            assert_eq!(
                harness.store.peek_cursors(CHANNEL).unwrap(),
                [cursor.clone()]
            );
            assert!(!dir.join("source_refresh").try_exists().unwrap());
            assert_eq!(harness.port.posts(), ["already posted"]);
        }
        backdate_fixture_pin(CHANNEL, &live);
        drop(device);
        let _next_device = renumber::shift(&path, 1 << 41);
        let next = source_id_for(&session, &path).unwrap();
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
        assert!(
            !observe_binding_hook(
                "claude",
                "Stop",
                Some(&session),
                Some(&session),
                &payload,
                &headers,
            )
            .refused_for_test()
        );
        polls(4).await;
        cursor.source = next;
        assert_eq!(harness.store.peek_cursors(CHANNEL).unwrap(), [cursor]);
        append(&path, &row("new", "after recovery"));
        polls(4).await;
        assert_eq!(harness.port.posts(), ["already posted", "after recovery"]);
        halt(stop, task).await;
    }
}

#[test]
fn hook_refresh_rejects_a_delayed_hook_from_the_previous_path() {
    let session = uuid::Uuid::new_v4().to_string();
    let (_harness, path) = launched(&session);
    let pane = ProducerPane::launch(&session, &path);
    let mut headers = execution_headers(&pane, &session, &path);
    pane.http(
        "SessionStart",
        Some("startup"),
        &session,
        &session,
        &path,
        1,
    );
    let project = tempfile::tempdir_in(path.parent().unwrap().parent().unwrap()).unwrap();
    let moved = project.path().join(format!("{session}.jsonl"));
    std::fs::write(&moved, session_row(&session)).unwrap();
    let mut hook = |path: &Path, seconds| {
        let time = pane.base + TimeDelta::seconds(seconds);
        headers.insert(
            RELAY_PUBLISHED_AT_HEADER,
            time.to_rfc3339().parse().unwrap(),
        );
        let payload = serde_json::json!({"session_id": session, "transcript_path": path});
        observe_binding_hook(
            "claude",
            "Stop",
            Some(&session),
            Some(&session),
            &payload,
            &headers,
        )
    };
    assert!(!hook(&moved, 3).refused_for_test());
    let pin = source_id_for(&session, &moved).unwrap();
    assert_eq!(pane.history().current.unwrap().pin, Some(pin.clone()));
    hook(&path, 2);
    assert_eq!(pane.history().current.unwrap().pin, Some(pin));
}

fn kind(event: &BindingEvent) -> String {
    match &event.record {
        BindingRecord::Bound {
            new: BindingTarget::Source(s),
            evidence,
            ..
        } => format!("source:{}:{}", s.session_id, evidence.hook_event),
        BindingRecord::Bound {
            new: BindingTarget::Pending {
                payload_session_id, ..
            },
            ..
        } => format!("pending:{payload_session_id}"),
        BindingRecord::Resolved { source, .. } => format!("resolved:{}", source.session_id),
        BindingRecord::Rejected { .. } => "rejected".into(),
    }
}

/// O applied every logged event without a Pending boundary or a wait, and a restart may adopt it.
fn passed(harness: &Harness, events: &[BindingEvent], tag: &str) {
    let last = events.last().unwrap().seq;
    let checkpoint = harness.channel().binding_checkpoint().unwrap();
    assert_eq!(checkpoint, Some(last), "{tag} checkpoint {events:#?}");
    let rotation = harness.channel().rotation().unwrap();
    let held = |link: &&crate::services::tui_o::store::rotation::SourceLink| {
        matches!(link.boundary, Boundary::Pending { .. })
    };
    assert!(
        !rotation.links.values().any(|l| held(&l)),
        "{tag} no Pending boundary"
    );
    let alarms = harness.alarms.taken();
    let waits = |alarm: &WriterAlarm| {
        matches!(
            alarm,
            WriterAlarm::BindingPending { .. } | WriterAlarm::BoundaryPending { .. }
        )
    };
    assert!(!alarms.iter().any(waits), "{tag} no wait {alarms:?}");
    let logged = crate::services::tui_o::writer::adoption::logged(events);
    assert!(logged.is_ok(), "{tag} adoptable {:?}", logged.err());
}

/// A → /clear X → /clear Y, neither written yet: Y's Pending replaces X's, so O passes X and binds
/// the resolved Y; X's transcript appearing later resolves nothing.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn o_passes_a_pending_its_successor_overwrote_and_binds_the_resolved_one() {
    let [a, x, y] = [(); 3].map(|_| uuid::Uuid::new_v4().to_string());
    let (harness, a_path) = launched(&a);
    let path = |session: &str| a_path.with_file_name(format!("{session}.jsonl"));
    let pane = ProducerPane::launch(&a, &a_path);
    let bindings = Arc::new(BindingLog);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(3).await;
    pane.http("SessionStart", Some("clear"), &a, &x, &path(&x), 10);
    pane.http("SessionStart", Some("clear"), &a, &y, &path(&y), 20);
    std::fs::write(path(&y), session_row(&y)).unwrap();
    pane.http("UserPromptSubmit", None, &a, &y, &path(&y), 21);
    append(&path(&y), &row("n1", "y out"));
    std::fs::write(path(&x), session_row(&x)).unwrap();
    retry_deferred_claude_adoptions();
    assert_eq!(
        pane.bound().as_deref(),
        Some(y.as_str()),
        "[R5:overwrite] bound"
    );
    polls(6).await;
    let events = bindings.binding_events_since(CHANNEL, 0).unwrap();
    passed(&harness, &events, "[R5:overwrite]");
    let y_source = source_id_for(&y, &path(&y)).unwrap();
    assert!(
        harness.channel().cursor(&y_source).is_some(),
        "[R5:overwrite] reader"
    );
    assert_eq!(harness.port.posts(), ["y out"], "[R5:overwrite] posts");
    let kinds: Vec<String> = events.iter().map(kind).collect();
    let x_resolved = format!("resolved:{x}");
    assert!(!kinds.contains(&x_resolved), "[R5:no_x] {kinds:?}");
    halt(stop, task).await;
}

#[tokio::test(start_paused = true)]
async fn a_herdr_resume_passes_the_unwritten_fork_and_posts_once() {
    for start in [Resume::Registration, Resume::Hook, Resume::AfterReboot] {
        resume_after_unwritten_fork(start).await;
    }
}

enum Resume {
    Registration,
    Hook,
    AfterReboot,
}

async fn resume_after_unwritten_fork(start: Resume) {
    use crate::services::tui_o::shadow::capture::renumber;
    use crate::services::tui_prompt_dedupe as dedupe;

    let [session, fork] = [(); 2].map(|_| uuid::Uuid::new_v4().to_string());
    let (harness, path) = launched(&session);
    let pane = ProducerPane::launch(&session, &path);
    pane.http(
        "SessionStart",
        Some("startup"),
        &session,
        &session,
        &path,
        1,
    );
    let bindings = Arc::new(BindingLog);
    let spawn = || spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    let (stop, task) = spawn();
    polls(3).await;
    let running = if matches!(start, Resume::AfterReboot) {
        halt(stop, task).await;
        None
    } else {
        Some((stop, task))
    };

    let candidate = path.with_file_name(format!("{fork}.jsonl"));
    std::fs::write(&candidate, b"").unwrap();
    pane.http("SessionStart", Some("fork"), &session, &fork, &candidate, 2);
    let before = bindings.binding_events_since(CHANNEL, 0).unwrap();
    assert!(crate::services::tui_o::writer::adoption::logged(&before).is_err());

    let _device = running.is_none().then(|| {
        backdate_fixture_pin(CHANNEL, &source_id_for(&session, &path).unwrap());
        renumber::shift(&path, 1 << 40)
    });
    let resume = PreparedIncarnation::prepare_at(
        "claude",
        pane.tmux,
        Some(CHANNEL),
        Some(&session),
        true,
        path.parent().and_then(Path::parent).map(Path::to_owned),
    )
    .unwrap();
    let nonce = &resume.context.execution_nonce;
    std::fs::write(
        session_host::session_temp_path(pane.tmux, "spawn_nonce"),
        nonce,
    )
    .unwrap();
    dedupe::install_herdr_execution(pane.tmux, nonce);
    if !matches!(start, Resume::Registration) {
        let payload = serde_json::json!({
            "session_id": session, "transcript_path": path, "source": "resume"
        });
        let answer = observe_binding_hook(
            "claude",
            "SessionStart",
            Some(&session),
            Some(&session),
            &payload,
            &binding_headers(resume.context.clone()),
        );
        assert!(!answer.refused_for_test(), "{answer:?}");
        let events = bindings.binding_events_since(CHANNEL, 0).unwrap();
        let adoption = crate::services::tui_o::writer::adoption::logged(&events);
        assert!(adoption.is_ok(), "resume refused: {:?}", adoption.err());
    }
    let binding = dedupe::runtime_binding_for_tmux_session(pane.tmux).unwrap();
    dedupe::register_launched_tmux_runtime_binding(pane.tmux, binding);
    dedupe::release_herdr_execution(pane.tmux, nonce);
    let (stop, task) = running.unwrap_or_else(spawn);
    append(&path, &row("m1", "after resume"));
    polls(6).await;
    let events = bindings.binding_events_since(CHANNEL, 0).unwrap();
    passed(&harness, &events, "resume after unwritten fork");
    assert_eq!(harness.port.posts(), ["after resume"]);
    halt(stop, task).await;
}

/// A later Pending of another pane on the channel does not replace the first pane's.
#[test]
fn o_keeps_waiting_on_a_pending_another_pane_did_not_overwrite() {
    let pending = |seq: u64, tmux: &str, session: &str| BindingEvent {
        seq,
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        tmux_session: tmux.into(),
        execution_nonce: "unit".into(),
        record: BindingRecord::Bound {
            old: None,
            new: BindingTarget::Pending {
                payload_session_id: session.into(),
                payload_transcript_path: PathBuf::from(format!("/t/{session}.jsonl")),
            },
            cause: crate::services::tui_o::writer::binding::BindingCause::Clear,
            parent_hint: None,
            evidence: crate::services::tui_o::writer::binding::BindingEvidence {
                hook_event: "session_start".into(),
                received_at: Utc::now(),
                reclaims: false,
            },
        },
        committed_at: Utc::now(),
    };
    let events = [pending(1, "pane-p", "x"), pending(2, "pane-q", "y")];
    let refused = crate::services::tui_o::writer::adoption::logged(&events).err();
    let refused = refused.map(|refused| refused.to_string());
    assert_eq!(
        refused.as_deref(),
        Some("bind 1 is still pending"),
        "[R5:other_pane]"
    );
}

/// Launch A, the pane clears to C, then an in-session /resume to B, never held: the pane moves to
/// B at its start, and O holds B's rows, history and new alike, until an operator resolves it.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn an_adopted_resume_holds_its_rows_until_an_operator_resolves() {
    let [a, b, c] = [(); 3].map(|_| uuid::Uuid::new_v4().to_string());
    let (harness, a_path) = launched(&a);
    let path = |session: &str| a_path.with_file_name(format!("{session}.jsonl"));
    let pane = ProducerPane::launch(&a, &a_path);
    let bindings = Arc::new(BindingLog);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(3).await;
    std::fs::write(path(&c), session_row(&c)).unwrap();
    pane.http("SessionStart", Some("clear"), &a, &c, &path(&c), 10);
    pane.http("UserPromptSubmit", None, &a, &c, &path(&c), 11);
    let past = [session_row(&b), row("p1", "past 1"), row("p2", "past 2")].concat();
    std::fs::write(path(&b), &past).unwrap();
    pane.http("SessionStart", Some("resume"), &a, &b, &path(&b), 30);
    append(&path(&b), &row("n1", "b out"));
    polls(6).await;
    let b_source = source_id_for(&b, &path(&b)).unwrap();
    let rotation = harness.channel().rotation().unwrap();
    let boundary = rotation.link(&b_source).map(|link| link.boundary.clone());
    let held = Some(Boundary::Pending {
        candidates: vec![0],
    });
    assert_eq!(boundary, held, "[R5:resume_held] bound {:?}", pane.bound());
    let pending = WriterAlarm::BoundaryPending {
        source: b_source.clone(),
    };
    let alarms = harness.alarms.taken();
    let raised = alarms.iter().filter(|alarm| **alarm == pending).count();
    assert_eq!(raised, 1, "[R5:resume_held] {alarms:?}");
    assert!(harness.port.posts().is_empty(), "[R5:resume_held] posts");
    let spooled = harness.channel().retained_segments(&b_source);
    assert!(spooled > 0, "[R5:resume_held] spool");
    halt(stop, task).await;

    let resolved = harness
        .store
        .seed_boundary_resolved(CHANNEL, &b_source, past.len() as u64);
    assert!(resolved.is_ok(), "[R5:resume_resolved] {resolved:?}");
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(6).await;
    assert_eq!(harness.port.posts(), ["b out"], "[R5:resume_resolved]");
    halt(stop, task).await;
}

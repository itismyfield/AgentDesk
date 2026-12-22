//! Compaction preserves delivery evidence after restart and retains unsettled input.
use super::*;
use crate::config::TestRuntimeRootGuard;

const NS: &str = "history-test";

fn key(id: u64, source: &Path, pre: bool) -> Value {
    json!({"identity":{"primary":id,"queued_generation":5,"sources":[{"message_id":id,"queued_generation":5}]},
        "attempt":{"nonce":format!("nonce{id}"),"provider":"codex", "target":{"host":"tmux","owner":"history-pane","root":"/tmp","execution_nonce":"spawn"},
            "source":if pre { json!({"kind":"pre_source","expected_session_id":"native","expected_transcript":source,"binding_watermark":"watermark"}) }
            else { json!({"kind":"existing","session_id":"native","transcript":source,"file":file_id(&std::fs::metadata(source).unwrap()),"offset":0}) }}})
}
fn input(key: &Value, frame: &str) -> Value {
    json!({"identity":key["identity"],"attempt":key["attempt"],"original":{"author_id":7},"payload":{"frame":frame}})
}
fn source(key: &Value, path: &Path) -> Source {
    Source {
        target: key["attempt"]["target"].clone(),
        provider: "codex".into(),
        session_id: "native".into(),
        transcript: path.into(),
        file: file_id(&std::fs::metadata(path).unwrap()),
        offset: 0,
        binding_watermark: Some("watermark".into()),
    }
}
fn projection(head: Option<&Value>, retained: &[Value], terminal: &[&Value]) -> Value {
    json!({"namespace":NS,"head_injection":head,"retained_inputs":retained.iter().map(|input|json!({"input":input})).collect::<Vec<_>>(),
        "terminal_identities":terminal.iter().map(|key|json!({"identity":key["identity"]})).collect::<Vec<_>>()})
}
fn frame(body: &str) -> String {
    super::super::super::idle("ann", "7", body)
}
fn observed(result: Result<ObservedAttempt, String>) -> String {
    match result {
        Ok(ObservedAttempt::Known(id)) => format!("known:{id}"),
        Ok(ObservedAttempt::Pending) => "pending".into(),
        Ok(ObservedAttempt::None) => "none".into(),
        Err(_) => "err".into(),
    }
}

/// Every reader's answer on one history: registration, source, receipts own and foreign, a
/// contested row in both orders, recognition, and scoped and non-scoped observation.
fn answers(history: &Registry, path: &Path, keys: &[(&Value, &str)]) -> Vec<String> {
    let mut out = Vec::new();
    for (key, frame) in keys {
        out.push(format!(
            "registered={}",
            history.registered(NS, &Key::from(*key), path, frame)
        ));
        out.push(format!(
            "source={:?}",
            history.source(NS, *key).map(|s| s.offset)
        ));
        out.push(format!("known={}", super::super::known(frame)));
    }
    let (a, fa) = keys[0];
    let (b, fb) = keys[1];
    let (c, _) = keys[2];
    out.push(format!(
        "own-row={:?}",
        history.receipt(NS, a, (path, 0, "codex", Some("row-a"), fa))
    ));
    out.push(format!(
        "other-frame={:?}",
        history.receipt(NS, b, (path, 0, "codex", Some("row-a"), fb))
    ));
    for order in [[b, c], [c, b]] {
        for key in order {
            out.push(format!(
                "contested={:?}",
                history.receipt(NS, key, (path, 0, "user", Some("user-row"), fb))
            ));
        }
    }
    with_attempt(history, NS, a, || {
        out.push(format!(
            "scoped-row={:?}",
            super::super::receipt_row(&a["attempt"]["nonce"].as_str().unwrap(), path)
        ));
        out.push(observed(Ok(super::super::observed_attempt(
            "codex",
            "history-pane",
            &[fa.to_string()],
            Some("row-a"),
        ))));
    })
    .unwrap();
    for (prompt, row) in [(fa, "row-a"), (fb, "other"), ("unrelated", "x")] {
        out.push(observed(super::super::observed_attempt_checked(
            "codex",
            "history-pane",
            &[prompt.to_string()],
            Some(row),
        )));
    }
    out
}

/// A (native row), B (enqueue), C (B's frame) and P (late PreSource) answer alike live, compacted
/// and from a fresh registry.
#[test]
fn compacted_settled_evidence_keeps_every_reader_answer_across_a_restart() {
    let _root = TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("native.jsonl");
    std::fs::write(&path, "").unwrap();
    let history = Registry::runtime().unwrap();
    let (fa, fb, fp) = (frame("alpha"), frame("beta"), frame("late bound"));
    let (a, b, c, p) = (
        key(100, &path, false),
        key(200, &path, false),
        key(300, &path, false),
        key(400, &path, true),
    );
    for (k, f) in [(&a, &fa), (&b, &fb), (&p, &fp)] {
        history.prepare(NS, &input(k, f)).unwrap();
    }
    history
        .project(&projection(None, &[input(&p, &fp)], &[]))
        .unwrap();
    history.bind(NS, &p, &source(&p, &path)).unwrap();
    assert_eq!(
        history.receipt(NS, &a, (&path, 0, "codex", Some("row-a"), &fa)),
        Some(true)
    );
    assert_eq!(
        history.receipt(NS, &b, (&path, 0, "enqueue", Some("enq-b"), &fb)),
        Some(true)
    );
    assert_eq!(
        history.receipt(NS, &p, (&path, 0, "codex", Some("row-p"), &fp)),
        Some(true)
    );
    // C comes after B's enqueue, which a second live frame alike would leave contested.
    history.prepare(NS, &input(&c, &fb)).unwrap();
    let keys = [
        (&a, fa.as_str()),
        (&b, fb.as_str()),
        (&c, fb.as_str()),
        (&p, fp.as_str()),
    ];
    let live = answers(&history, &path, &keys);
    history
        .project(&projection(None, &[], &[&a, &b, &c, &p]))
        .unwrap();
    let disk = Registry::at(history.path.clone()).json().unwrap();
    let passive = disk["passive"].as_array().unwrap();
    assert_eq!(passive.len(), 4);
    for p in passive {
        assert_eq!(p["state"], "settled", "{p}");
        let frame = &p["registration"]["frame"];
        for field in ["author", "body_hash", "header", "screen_prefix"] {
            assert_eq!(frame[field], "", "the wire keeps {field}, emptied: {p}");
            if let Some(entry) = p.get("entry").filter(|e| !e.is_null()) {
                assert_eq!(entry[field], "", "{p}");
            }
        }
    }
    assert_eq!(
        answers(&history, &path, &keys),
        live,
        "settled and compacted"
    );
    let reopened = Registry::at(history.path.clone());
    assert_eq!(
        answers(&reopened, &path, &keys),
        live,
        "a fresh registry decodes the compacted wire"
    );
    // A native row of A's frame for a new attempt D: A's settled native event still marks A's row
    // as natively seen, so D takes its own row uncontested.
    let d = key(500, &path, false);
    reopened.prepare(NS, &input(&d, &fa)).unwrap();
    assert_eq!(
        reopened.receipt(NS, &d, (&path, 0, "codex", Some("row-d"), &fa)),
        Some(true),
        "a compacted native event keeps its kind"
    );
}

/// A retained, an abandoned and a migrated V1 entry: only the abandoned registration is
/// compacted; retained screen evidence and a migrated entry keep their text.
#[test]
fn only_settled_or_abandoned_queue_registrations_are_compacted() {
    let _root = TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("native.jsonl");
    std::fs::write(&path, "").unwrap();
    let legacy = frame("legacy entry");
    super::super::register(("claude", "history-pane", "legacy", "7"), &path, 0, &legacy).unwrap();
    let history = Registry::runtime().unwrap();
    let (r, x) = (key(600, &path, false), key(700, &path, false));
    let (fr, fx) = (frame("retained"), frame("abandoned"));
    history.prepare(NS, &input(&r, &fr)).unwrap();
    history.prepare(NS, &input(&x, &fx)).unwrap();
    let mut abandoned = input(&x, &fx);
    abandoned["phase"] = json!("reserved");
    history
        .project(&json!({"namespace":NS,"head_injection":null,
            "retained_inputs":[{"input":input(&r, &fr)},{"input":abandoned,"disposition":"known_not_sent"}],
            "terminal_identities":[]}))
        .unwrap();
    let disk = Registry::at(history.path.clone()).json().unwrap();
    let by_state = |state: &str| -> Vec<Value> {
        disk["passive"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["state"] == state)
            .cloned()
            .collect()
    };
    let retained = by_state("retained");
    assert_eq!(
        retained.len(),
        2,
        "the queue's retained input and the V1 entry"
    );
    for p in &retained {
        assert_ne!(p["entry"]["header"], "", "{p}");
    }
    let [abandoned] = by_state(collision::ABANDONED).try_into().unwrap();
    assert_eq!(abandoned["registration"]["frame"]["header"], "");
}

/// Compaction returns the emptied display text's allocation, not only its length, while
/// retained text and every reader's answer stay as before, live and after a restart.
#[test]
fn compacted_frame_text_releases_capacity() {
    let _root = TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("native.jsonl");
    std::fs::write(&path, "").unwrap();
    let history = Registry::runtime().unwrap();
    let (s, x, r) = (
        key(800, &path, false),
        key(900, &path, false),
        key(950, &path, false),
    );
    let (fs, fx, fr) = (frame("settled"), frame("abandoned"), frame("retained"));
    for (k, f) in [(&s, &fs), (&x, &fx), (&r, &fr)] {
        history.prepare(NS, &input(k, f)).unwrap();
    }
    let texts = |p: &Passive| -> Vec<String> {
        let f = &p.registration.as_ref().unwrap().frame;
        let mut out = vec![&f.author, &f.body_hash, &f.header, &f.screen_prefix];
        if let Some(e) = &p.entry {
            out.extend([&e.author, &e.body_hash, &e.header, &e.screen_prefix]);
        }
        out.into_iter()
            .map(|t| format!("{}:{t}", t.capacity()))
            .collect()
    };
    let read = |history: &Registry| {
        let mut out = Vec::new();
        for (k, f) in [(&s, &fs), (&x, &fx), (&r, &fr)] {
            out.push(format!(
                "registered={} source={:?} known={}",
                history.registered(NS, &Key::from(k), &path, f),
                history.source(NS, k).map(|s| s.offset),
                super::super::known(f)
            ));
        }
        out.push(format!(
            "receipt={:?}",
            history.receipt(NS, &s, (&path, 0, "codex", Some("row-s"), &fs))
        ));
        out
    };
    assert_eq!(
        history.receipt(NS, &s, (&path, 0, "codex", Some("row-s"), &fs)),
        Some(true)
    );
    let live = read(&history);
    let held: usize = history
        .inspect(|state| {
            Ok(state
                .live
                .iter()
                .filter(|b| b.registration.key != r)
                .map(|b| {
                    let (f, e) = (&b.registration.frame, &b.entry);
                    [&f.author, &f.body_hash, &f.header, &f.screen_prefix]
                        .into_iter()
                        .chain([&e.author, &e.body_hash, &e.header, &e.screen_prefix])
                        .map(String::capacity)
                        .sum::<usize>()
                })
                .sum())
        })
        .unwrap();
    assert!(held > 0, "the fixture's frames hold display text");
    let mut abandoned = input(&x, &fx);
    abandoned["phase"] = json!("reserved");
    history
        .project(&json!({"namespace":NS,"head_injection":null,
            "retained_inputs":[{"input":input(&r, &fr)},{"input":abandoned,"disposition":"known_not_sent"}],
            "terminal_identities":[{"identity":s["identity"]}]}))
        .unwrap();
    history
        .inspect(|state| {
            let by = |k: &Value| {
                state
                    .passive
                    .iter()
                    .find(|p| p.registration.as_ref().is_some_and(|g| &g.key == k))
                    .unwrap()
            };
            for (k, status) in [(&s, "settled"), (&x, collision::ABANDONED)] {
                let p = by(k);
                assert_eq!(p.state, status);
                for text in texts(p) {
                    assert_eq!(text, "0:", "{status}: length and capacity both released");
                }
            }
            let retained = by(&r);
            assert_eq!(retained.state, "retained");
            assert!(
                texts(retained).iter().any(|t| !t.ends_with(':')),
                "retained keeps its text"
            );
            Ok(())
        })
        .unwrap();
    eprintln!("#8471 released display text bytes: {held}");
    // Abandonment, not compaction, makes X's frame unknown: it was proven never pasted.
    let mut expected = live.clone();
    expected[1] = expected[1].replace("known=true", "known=false");
    assert_eq!(read(&history), expected, "compacted");
    assert_eq!(
        read(&Registry::at(history.path.clone())),
        expected,
        "after a restart"
    );
}

#[test]
fn retired_evidence_is_pruned_and_read_transcripts_keep_theirs_across_a_restart() {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::tui_prompt_dedupe::{
        TuiRuntimeBinding, binding_events, clear_tmux_runtime_binding,
        register_tmux_runtime_binding,
    };
    use std::time::{Duration, SystemTime};

    let root = TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let transcript = |name: &str| {
        let path = dir.path().join(format!("{name}.jsonl"));
        std::fs::write(&path, "").unwrap();
        path
    };
    let (held, gone, idle, fresh, queued, active, resume) = (
        transcript("held"),
        transcript("gone"),
        transcript("idle"),
        transcript("fresh"),
        transcript("queued"),
        transcript("active"),
        transcript("resume"),
    );
    let history = Registry::at(super::super::path().unwrap());
    let frames: Vec<String> = [
        "live", "shared", "gone", "idle", "fresh", "queued", "pathless", "active", "resume",
    ]
    .iter()
    .map(|body| frame(&format!("{body} frame")))
    .collect();
    let keys = [
        key(810, &held, false),
        key(820, &held, false),
        key(830, &gone, false),
        key(840, &idle, false),
        key(850, &fresh, false),
        key(860, &queued, false),
        key(870, &held, true),
        key(875, &active, false),
        key(876, &resume, false),
    ];
    for (k, f) in keys.iter().zip(&frames) {
        history.prepare(NS, &input(k, f)).unwrap();
    }
    let [
        live,
        shared,
        gone_key,
        idle_key,
        fresh_key,
        queued_key,
        pathless,
        active_key,
        resume_key,
    ] = &keys;
    let mut snapshot = projection(
        Some(&input(live, &frames[0])),
        &[input(queued_key, &frames[5])],
        &[
            shared, gone_key, idle_key, fresh_key, pathless, active_key, resume_key,
        ],
    );
    let refused = [(877, false), (878, true)].map(|(id, pre)| {
        let rejected = input(&key(id, &gone, pre), &frame("never sent"));
        history.prepare(NS, &rejected).unwrap();
        json!({"input": rejected})
    });
    snapshot["refused_inputs"] = json!(refused);
    history.project(&snapshot).unwrap();
    std::fs::remove_file(&gone).unwrap();
    let kept = [
        (live, 0),
        (shared, 1),
        (fresh_key, 4),
        (queued_key, 5),
        (active_key, 7),
        (resume_key, 8),
    ];
    let answer = |history: &Registry| -> Vec<String> {
        let mut out: Vec<String> = kept
            .iter()
            .map(|(k, at)| {
                let path = history.source(NS, *k).unwrap().transcript;
                format!(
                    "registered={} known={}",
                    history.registered(NS, &Key::from(*k), &path, &frames[*at]),
                    super::super::known(&frames[*at])
                )
            })
            .collect();
        out.push(format!("person={}", super::super::known(&frame("typed"))));
        out
    };
    let before = answer(&history);

    Registry::prune_idle().unwrap();
    let nonces = || -> Vec<String> {
        let disk = Registry::at(history.path.clone()).json().unwrap();
        let mut nonces: Vec<String> = disk["live"]
            .as_array()
            .unwrap()
            .iter()
            .chain(disk["passive"].as_array().unwrap())
            .map(|p| p["registration"]["key"]["attempt"]["nonce"].to_string())
            .collect();
        nonces.sort();
        nonces
    };
    let expected =
        |ids: &[u64]| -> Vec<String> { ids.iter().map(|id| format!("\"nonce{id}\"")).collect() };
    assert_eq!(
        nonces(),
        expected(&[810, 820, 830, 840, 850, 860, 870, 875, 876, 877, 878])
    );

    let sweep_at = SystemTime::now() + retention::RETENTION + Duration::from_secs(1);
    std::fs::File::options()
        .write(true)
        .open(&fresh)
        .unwrap()
        .set_modified(sweep_at - Duration::from_secs(1))
        .unwrap();
    let pane = format!(
        "frame-retention-{}",
        dir.path().file_name().unwrap().to_string_lossy()
    );
    register_tmux_runtime_binding(
        &pane,
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: active.to_str().unwrap().into(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some("active-native".into()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    let previous_root = binding_events::test_root();
    binding_events::set_test_root(Some(root.path()));
    let pending = binding_events::record_pending(&binding_events::Proposal {
        channel_id: 876,
        provider: "claude",
        tmux_session: &pane,
        session_id: Some("resume-native"),
        path: resume.to_str().unwrap(),
        replaced: None,
        cause: binding_events::CauseSource::Launch,
        hook: None,
    });
    let past = SystemTime::now() - 2 * retention::RETENTION;
    for path in [&held, &idle, &queued, &active, &resume] {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(past).unwrap();
    }
    let sweep = history.transaction(|state| {
        state.prune_retired(sweep_at);
        Ok(())
    });
    binding_events::set_test_root(previous_root.as_deref());
    clear_tmux_runtime_binding(&pane);
    pending.unwrap();
    sweep.unwrap();
    assert_eq!(nonces(), expected(&[810, 820, 850, 860, 875, 876]));

    let reopened = Registry::at(history.path.clone());
    assert_eq!(
        answer(&reopened),
        before,
        "a restart judges the kept rows alike"
    );
    for at in [2, 3, 6] {
        assert!(!super::super::known(&frames[at]), "{} expired", frames[at]);
    }
}

#[test]
fn non_scoped_registration_survives_pruning_on_an_idle_transcript() {
    use std::time::{Duration, SystemTime};

    let root = TestRuntimeRootGuard::new();
    let transcript = root.path().join("idle.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let old_time = SystemTime::now() - 2 * retention::RETENTION;
    std::fs::File::options()
        .write(true)
        .open(&transcript)
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    let history = Registry::at(super::super::path().unwrap());
    let old = frame("old non-scoped input");
    let attempt = key(880, &transcript, false);
    let mut old_entry =
        Frame::new("7", &old).bind(&Key::from(&attempt), &source(&attempt, &transcript));
    old_entry.id = "keyless".into();
    history
        .transaction(|state| {
            state.passive.push(
                Passive {
                    registration: None,
                    entry: Some(old_entry),
                    state: "retained".into(),
                    retired_at: None,
                }
                .into(),
            );
            Ok(())
        })
        .unwrap();
    assert!(super::super::registered("keyless", &transcript, &old));

    let fresh = frame("new non-scoped input");
    super::super::register(("codex", "native", "keyless", "7"), &transcript, 0, &fresh).unwrap();
    assert!(!super::super::registered("keyless", &transcript, &old));

    let shared = Registry::runtime().unwrap();
    *shared.pruned.lock().unwrap() = None;
    Registry::prune_idle().unwrap();
    let reopened = Registry::at(history.path.clone());
    reopened
        .transaction(|state| {
            assert_eq!(state.passive.len(), 1);
            assert!(state.passive[0].registered_at.is_some());
            Ok(())
        })
        .unwrap();
    assert!(super::super::registered("keyless", &transcript, &fresh));
    assert!(super::super::known(&fresh));

    let after_retention = SystemTime::now() + retention::RETENTION + Duration::from_secs(1);
    reopened
        .transaction(|state| {
            assert_eq!(state.prune_retired(after_retention), 1);
            Ok(())
        })
        .unwrap();
    assert!(!super::super::registered("keyless", &transcript, &fresh));
}

#[test]
fn non_scoped_pending_append_is_held_beyond_its_registration_grace() {
    use std::time::{Duration, SystemTime};

    let root = TestRuntimeRootGuard::new();
    let transcript = root.path().join("idle-append.jsonl");
    std::fs::write(&transcript, "").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&transcript)
        .unwrap()
        .set_modified(SystemTime::now() - 2 * retention::RETENTION)
        .unwrap();
    let history = Registry::at(super::super::path().unwrap());
    let text = frame("pending append before paste");
    append::register(
        ("native", "keyless-append", "7"),
        &transcript,
        0,
        &text,
        "target",
        Some(881),
        false,
    )
    .unwrap();
    let after_retention = SystemTime::now() + retention::RETENTION + Duration::from_secs(1);
    history
        .transaction(|state| {
            assert_eq!(state.prune_retired(after_retention), 0);
            Ok(())
        })
        .unwrap();
    let pending = append::projection("codex", "native", "keyless-append").unwrap();
    assert!(!pending.bound);
    append::mark("keyless-append", &transcript, append::Admission::Admitted).unwrap();
    assert!(
        append::projection("codex", "native", "keyless-append")
            .unwrap()
            .admitted
    );
}

#[test]
fn retention_prunes_inactive_evidence_while_its_transcript_still_exists() {
    let _root = TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("inactive.jsonl");
    std::fs::write(&transcript, "historical input\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&transcript)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - 2 * retention::RETENTION)
        .unwrap();
    let history = Registry::runtime().unwrap();
    let retired = key(890, &transcript, false);
    history
        .prepare(NS, &input(&retired, &frame("historical input")))
        .unwrap();
    history
        .project(&projection(None, &[], &[&retired]))
        .unwrap();

    let modified = std::fs::metadata(&transcript).unwrap().modified().unwrap();
    let cutoff = modified + retention::RETENTION;
    history
        .transaction(|state| {
            assert!(state.live.is_empty() && state.planned.is_empty());
            assert_eq!(state.prune_retired(cutoff), 0);
            let moved = transcript.with_extension("away");
            std::fs::rename(&transcript, &moved).unwrap();
            assert_eq!(state.prune_retired(cutoff), 0);
            std::fs::rename(&moved, &transcript).unwrap();
            assert_eq!(
                state.prune_retired(cutoff + std::time::Duration::from_secs(1)),
                1,
                "expiry uses the transcript age and does not delete the transcript"
            );
            Ok(())
        })
        .unwrap();
    assert!(transcript.is_file());
}

#[test]
fn retention_keeps_missing_and_prunes_expired_transcripts_after_a_logged_clear() {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::tui_prompt_dedupe::{
        TuiRuntimeBinding, binding_events, clear_tmux_runtime_binding, register_tmux_channel,
        register_tmux_runtime_binding,
    };
    use std::time::SystemTime;

    let root = TestRuntimeRootGuard::new();
    let previous_root = binding_events::test_root();
    binding_events::set_test_root(Some(root.path()));
    let history = Registry::runtime().unwrap();
    for (channel, body, gone) in [(891, "expired", false), (892, "missing", true)] {
        let transcript = root.path().join(format!("{body}.jsonl"));
        std::fs::write(&transcript, body).unwrap();
        let attempt = key(channel, &transcript, false);
        history.prepare(NS, &input(&attempt, &frame(body))).unwrap();
        history
            .project(&projection(None, &[], &[&attempt]))
            .unwrap();
        let pane = format!(
            "frame-retention-{}-{channel}",
            root.path().file_name().unwrap().to_string_lossy()
        );
        register_tmux_channel(&pane, channel);
        register_tmux_runtime_binding(
            &pane,
            TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: transcript.to_str().unwrap().into(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(format!("session-{channel}")),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        assert!(clear_tmux_runtime_binding(&pane));
        let events = binding_events::records_strict(channel).unwrap().unwrap();
        assert!(matches!(events.as_slice(), [event]
            if matches!(&event.new, binding_events::BindingTarget::Source(source)
                if source.path == transcript)));
        assert!(super::super::known(&frame(body)));
        if gone {
            std::fs::remove_file(&transcript).unwrap();
        }
    }

    let reopened = Registry::at(history.path.clone());
    let removed = reopened.transaction(|state| {
        let now = SystemTime::now();
        assert_eq!(
            state.passive.len(),
            2,
            "missing and recent evidence are both read back"
        );
        let gone = state.prune_retired(now);
        let expired =
            state.prune_retired(now + retention::RETENTION + std::time::Duration::from_secs(1));
        Ok((gone, expired))
    });
    binding_events::set_test_root(previous_root.as_deref());
    assert_eq!(
        removed.unwrap(),
        (0, 2),
        "missing evidence expires after grace"
    );
}

#[cfg(unix)]
#[test]
fn retained_inputs_expire_only_with_an_old_verified_transcript() {
    use std::time::{Duration, SystemTime};

    let _root = TestRuntimeRootGuard::new();
    let history = Registry::runtime().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let cutoff = now - retention::RETENTION;
    let one = Duration::from_secs(1);
    let mut cases = Vec::new();
    for (name, modified) in [
        ("recent", cutoff + one),
        ("stale", cutoff - one),
        ("at_cutoff", cutoff),
        ("future", now + one),
        ("missing", cutoff - one),
        ("replacement", cutoff - one),
        ("unverified_device", cutoff - one),
        ("active", cutoff - one),
        ("queue_owned", cutoff - one),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, name).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let mut file = file_id(&std::fs::metadata(&path).unwrap());
        if name == "missing" {
            std::fs::remove_file(&path).unwrap();
        } else if name == "replacement" {
            file[1] ^= 1;
        } else if name == "unverified_device" {
            file[0] ^= 1;
        }
        cases.push((name, path, file));
    }
    cases.push(("blank", PathBuf::new(), [0, 0]));
    history
        .transaction(|state| {
            let mut sequence = 1910;
            for (name, path, file) in &cases {
                sequence += 1;
                let frame = Frame::new("7", name);
                let mut key = key(sequence, path, true);
                key["attempt"]["source"] = json!({
                    "kind":"existing","session_id":"native","transcript":path,
                    "file":file,"offset":0
                });
                let source = Source {
                    provider: "codex".into(),
                    target: key["attempt"]["target"].clone(),
                    session_id: "native".into(),
                    transcript: path.clone(),
                    file: *file,
                    offset: 0,
                    binding_watermark: None,
                };
                let key = Key::from(key);
                let mut entry = frame.bind(&key, &source);
                entry.id = (*name).into();
                let registration = Registration {
                    namespace: NS.into(),
                    key,
                    frame,
                    source: Some(source.clone()),
                    native_settlement: None,
                };
                if *name == "active" {
                    let mut reader = registration.clone();
                    let mut key = reader.key.to_value();
                    key["attempt"]["nonce"] = json!("active-reader");
                    reader.key = key.into();
                    state.live.push(Bound {
                        entry: reader.frame.bind(&reader.key, &source),
                        registration: reader,
                    });
                }
                state.passive.push(
                    Passive {
                        registration: (*name == "queue_owned").then_some(registration),
                        entry: Some(entry),
                        state: "retained".into(),
                        retired_at: None,
                    }
                    .into(),
                );
            }
            assert_eq!(state.passive.len(), cases.len());
            assert_eq!(state.prune_retired(now), 1);
            let after_grace = now + retention::RETENTION + one;
            for path in cases
                .iter()
                .filter(|(id, _, _)| matches!(*id, "recent" | "at_cutoff" | "future"))
                .map(|(_, path, _)| path)
            {
                std::fs::File::options()
                    .write(true)
                    .open(path)
                    .unwrap()
                    .set_modified(after_grace)
                    .unwrap();
            }
            assert_eq!(state.prune_retired(after_grace), 2);
            Ok(())
        })
        .unwrap();
    let snapshot = Registry::at(history.path.clone()).json().unwrap();
    let reopened: Snapshot = serde_json::from_value(snapshot).unwrap();
    let ids = reopened
        .passive
        .iter()
        .map(|p| p.entry.as_ref().unwrap().id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [
            "recent",
            "at_cutoff",
            "future",
            "replacement",
            "unverified_device",
            "active",
            "queue_owned",
        ]
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("stale")).unwrap(),
        "stale"
    );
}

#[test]
fn old_completed_items_expire_without_losing_pending_duplicate_custody() {
    let root = TestRuntimeRootGuard::new();
    let transcript = root.path().join("shared-old.jsonl");
    let fresh = root.path().join("fresh.jsonl");
    use std::time::{Duration, SystemTime};

    let now = SystemTime::now();
    for (path, age) in [
        (&transcript, Duration::from_secs(8 * 86400)),
        (&fresh, Duration::from_secs(6 * 86400)),
    ] {
        std::fs::write(path, "").unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(now - age)
            .unwrap();
    }
    let history = Registry::runtime().unwrap();
    let epoch = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let pending_key = key(1930, &transcript, false);
    let pending_frame = frame("pending duplicate");
    let recent_key = key(1933, &fresh, false);
    let recent_frame = frame("recent duplicate");
    history
        .transaction(|state| {
            for (key, path, text, status, pending) in [
                (
                    pending_key.clone(),
                    &transcript,
                    pending_frame.clone(),
                    "retained",
                    true,
                ),
                (
                    key(1931, &transcript, false),
                    &transcript,
                    frame("done retained"),
                    "retained",
                    false,
                ),
                (
                    key(1932, &transcript, false),
                    &transcript,
                    frame("done settled"),
                    "settled",
                    false,
                ),
                (
                    recent_key.clone(),
                    &fresh,
                    recent_frame.clone(),
                    "settled",
                    false,
                ),
            ] {
                let frame = Frame::new("7", &text);
                let source = source(&key, path);
                let key = Key::from(key);
                let entry = frame.bind(&key, &source);
                let registration = Registration {
                    namespace: NS.into(),
                    key: key.clone(),
                    frame,
                    source: Some(source),
                    native_settlement: Some(native::Settlement {
                        ticket: native::Ticket {
                            key,
                            channel_id: 7,
                            source: None,
                            owning_episode: None,
                            extra: Default::default(),
                        },
                        outcome: (!pending).then(|| native::Outcome {
                            disposition: native::Disposition::Executed,
                            range: Some([0, 1]),
                            extra: Default::default(),
                        }),
                        withdrawal_notice: false,
                        cleanup_complete: !pending,
                        warned: false,
                        extra: Default::default(),
                    }),
                };
                state.passive.push(
                    Passive {
                        registration: Some(registration),
                        entry: Some(entry),
                        state: status.into(),
                        retired_at: Some(epoch - 8 * 86400),
                    }
                    .into(),
                );
            }
            assert_eq!(state.prune_retired(now), 2);
            assert_eq!(state.passive.len(), 2);
            let mut pending = state.passive.item_mut(0);
            let settlement = pending
                .registration
                .as_mut()
                .unwrap()
                .native_settlement
                .as_mut()
                .unwrap();
            assert!(settlement.outcome.is_none());
            settlement.outcome = Some(native::Outcome {
                disposition: native::Disposition::Executed,
                range: Some([0, 1]),
                extra: Default::default(),
            });
            assert!(!settlement.cleanup_complete);
            drop(pending);
            assert_eq!(state.prune_retired(now), 0);
            Ok(())
        })
        .unwrap();
    let reopened = Registry::at(history.path.clone());
    assert!(reopened.registered(NS, &Key::from(&pending_key), &transcript, &pending_frame));
    assert!(reopened.registered(NS, &Key::from(&recent_key), &fresh, &recent_frame));
    assert!(super::super::known(&pending_frame));
    assert!(super::super::known(&recent_frame));
    assert!(!super::super::known(&frame("done retained")));
    assert!(!super::super::known(&frame("done settled")));
}

#[test]
fn passive_expiry_handles_missing_and_zero_identity_without_pruning_a_reader() {
    use std::time::{Duration, SystemTime};

    let root = TestRuntimeRootGuard::new();
    let now = SystemTime::now();
    let epoch = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let absent = root.path().join("missing.jsonl");
    let live = root.path().join("live.jsonl");
    let old = root.path().join("old.jsonl");
    for path in [&live, &old] {
        std::fs::write(path, "").unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(now - Duration::from_secs(8 * 86_400))
            .unwrap();
    }
    let mut state = Snapshot::default();
    let live_key = key(1940, &live, false);
    let live_source = source(&live_key, &live);
    let live_frame = Frame::new("7", "live");
    state.live.push(Bound {
        entry: live_frame.bind(&Key::from(&live_key), &live_source),
        registration: Registration {
            namespace: NS.into(),
            key: live_key.into(),
            frame: live_frame,
            source: Some(live_source),
            native_settlement: None,
        },
    });
    for (at, path) in [
        absent.as_path(),
        Path::new(""),
        old.as_path(),
        live.as_path(),
    ]
    .into_iter()
    .enumerate()
    {
        let key = key(1941 + at as u64, path, true);
        let src = Source {
            provider: "codex".into(),
            session_id: "native".into(),
            transcript: path.into(),
            file: [0, 0],
            offset: 0,
            target: key["attempt"]["target"].clone(),
            binding_watermark: None,
        };
        state.passive.push(
            Passive {
                registration: None,
                entry: Some(Frame::new("7", "passive").bind(&key.into(), &src)),
                state: "settled".into(),
                retired_at: Some(epoch - 8 * 86_400),
            }
            .into(),
        );
    }
    assert_eq!(state.prune_retired(now), if cfg!(unix) { 2 } else { 3 });
    assert_eq!(state.live.len(), 1);
    assert!(
        state
            .passive
            .iter()
            .any(|row| row.entry.as_ref().unwrap().path == live)
    );
}

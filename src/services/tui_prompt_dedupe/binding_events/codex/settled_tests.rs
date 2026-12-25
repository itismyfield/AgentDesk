use super::*;

const CHANNEL: u64 = 42;
const PANE: &str = "settled-fixture";

fn source(session: &str) -> SourceId {
    SourceId {
        session_id: session.into(),
        path: PathBuf::from(format!("/fixture/{session}.jsonl")),
        dev: 1,
        ino: 1,
    }
}

fn started(session: &str) -> BindingTarget {
    BindingTarget::Source(source(session))
}

fn pending(session: &str) -> BindingTarget {
    BindingTarget::Pending {
        payload_session_id: session.into(),
        payload_transcript_path: None,
    }
}

fn resolved(pending_seq: u64, session: &str) -> BindingTarget {
    BindingTarget::Resolved {
        pending_seq,
        source: source(session),
    }
}

fn superseded_history() -> Vec<(&'static str, BindingTarget)> {
    vec![
        ("old1", started("s1")),
        ("old2", pending("s2")),
        ("old2", pending("s2")),
        (
            "old2",
            BindingTarget::Rejected {
                payload_session_id: "s2".into(),
                payload_transcript_path: None,
                reason: "superseded_by_executed_resume".into(),
            },
        ),
        ("old2", resolved(2, "s2")),
    ]
}

fn read_current(history: Vec<(&str, BindingTarget)>) -> Option<SettledSource> {
    let root = tempfile::tempdir().unwrap();
    let saved = test_root();
    set_test_root(Some(root.path()));
    let path = log_path(CHANNEL).unwrap().unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let lines: String = history
        .into_iter()
        .zip(1..)
        .map(|((nonce, new), seq)| {
            let event = BindingEvent {
                seq,
                channel_id: CHANNEL,
                provider: "codex".into(),
                tmux_session: PANE.into(),
                execution_nonce: Some(nonce.into()),
                old: None,
                new,
                cause: BindingCause::Startup,
                parent_hint: None,
                evidence: BindingEvidence {
                    hook_event: None,
                    received_at: Utc::now(),
                },
                committed_at: Utc::now(),
            };
            serde_json::to_string(&event).unwrap() + "\n"
        })
        .collect();
    fs::write(path, lines).unwrap();
    let settled = read_herdr(CHANNEL, PANE, "current");
    set_test_root(saved.as_deref());
    settled.unwrap()
}

#[test]
fn an_ended_executions_repeated_pending_does_not_hide_the_current_source() {
    let mut history = superseded_history();
    history.push(("current", started("s3")));

    let settled = read_current(history).expect("the current execution is settled");

    assert_eq!(settled.source, source("s3"));
    assert_eq!(settled.execution_nonce.as_deref(), Some("current"));
    assert_eq!(settled.binding_seq, 6);
}

#[test]
fn an_unresolved_pending_of_the_current_execution_is_never_settled() {
    let unresolved = [
        vec![("current", started("s3")), ("current", pending("s4"))],
        vec![
            ("current", pending("s3")),
            ("current", pending("s4")),
            ("current", resolved(6, "s3")),
        ],
    ];
    for tail in unresolved {
        let mut history = superseded_history();
        history.extend(tail);
        assert!(read_current(history).is_none());
    }
}

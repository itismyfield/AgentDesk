use super::*;
use crate::services::tui_o::writer::codex_snapshot::{Pane, Target};
use crate::services::tui_prompt_dedupe::binding_context::BindingContext;
use crate::services::tui_prompt_dedupe::binding_events::{
    BindingCause, BindingEvent, BindingEvidence,
};
use chrono::{DateTime, TimeDelta, Utc};

const NONCE: &str = "11111111111111111111111111111111";
const PRIOR: &str = "22222222222222222222222222222222";
const PANE: &str = "AgentDesk-codex-observation-test";

fn created() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-24T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

/// Windows needs a drive prefix for these fixture roots to count as absolute.
fn abs(path: &str) -> String {
    if cfg!(windows) {
        format!("C:{path}")
    } else {
        path.into()
    }
}

fn source(number: u64) -> SourceId {
    SourceId {
        session_id: format!("session-{number}"),
        path: abs(&format!("/native/sessions/source-{number}.jsonl")).into(),
        dev: 1,
        ino: number,
    }
}

fn event(seq: u64, nonce: &str, old: Option<SourceId>, new: BindingTarget) -> BindingEvent {
    BindingEvent {
        seq,
        channel_id: 42,
        provider: "codex".into(),
        tmux_session: PANE.into(),
        execution_nonce: Some(nonce.into()),
        old,
        new,
        cause: BindingCause::Startup,
        parent_hint: None,
        evidence: BindingEvidence {
            hook_event: Some("session_start".into()),
            received_at: created(),
        },
        committed_at: created() + TimeDelta::seconds(seq as i64),
    }
}

fn inputs(mode: &str) -> Inputs {
    Inputs {
        target: Target {
            channel: 42,
            tmux: PANE.into(),
            nonce: NONCE.into(),
            host: "mac-book".into(),
            owner_runtime_root: abs("/owner"),
            host_path: HostPath::Legacy,
        },
        context: BindingContext {
            schema: 1,
            provider: "codex".into(),
            created_at: created(),
            execution_nonce: NONCE.into(),
            tmux_session: PANE.into(),
            channel_id: Some(42),
            owner_runtime_root: abs("/owner"),
            host: Some("mac-book".into()),
            expected_native_session_id: (mode == "resume").then(|| source(1).session_id),
            launch_mode: mode.into(),
            provider_root: Some(abs("/native").into()),
            first_prompt_digest: Some("first prompt".into()),
            source_policy: Some("shadow".into()),
            resume_start: None,
        },
        current: source(1),
        events: vec![event(1, NONCE, None, BindingTarget::Source(source(1)))],
        settled_companions: Default::default(),
        tail: 1,
        log_digest: "whole-log-1".into(),
        census_digest: "whole-census".into(),
        panes: vec![Pane {
            name: PANE.into(),
            state: PaneState::Live,
        }],
        coverage: Coverage::Ok(()),
    }
}

fn complete(input: Inputs) -> Snapshot {
    match assess(input) {
        Observation::Complete(snapshot) => *snapshot,
        other => panic!("expected Complete, got {other:?}"),
    }
}

fn unknown(input: Inputs) {
    assert!(matches!(assess(input), Observation::Unknown(_)));
}

#[test]
fn codex_observation_same_source_resume_needs_no_current_nonce_record() {
    let mut input = inputs("resume");
    input.events[0].execution_nonce = Some(PRIOR.into());
    input.events[0].committed_at = created() - TimeDelta::days(1);
    let observed = complete(input);
    assert_eq!(observed.held, vec![source(1)]);
    assert_eq!(observed.target.nonce, NONCE);
    let mut input = inputs("resume");
    input.events[0].execution_nonce = Some(PRIOR.into());
    input.context.expected_native_session_id = Some(source(8).session_id);
    unknown(input);
}

#[test]
fn codex_observation_resume_holds_the_expected_source_and_later_visits() {
    let mut input = inputs("resume");
    input.events[0].execution_nonce = Some(PRIOR.into());
    input.events.push(event(
        2,
        NONCE,
        Some(source(1)),
        BindingTarget::Source(source(2)),
    ));
    input.current = source(2);
    input.tail = 2;
    assert_eq!(complete(input).held, vec![source(1), source(2)]);
}

#[cfg(unix)]
mod companions {
    use super::*;
    use crate::services::tui_prompt_dedupe::binding_events::{self as p5, codex};
    use serde_json::Value;

    const CHANNEL: u64 = 100_000_000_000_000_001;

    fn rows() -> Vec<Value> {
        include_str!("../../../../../tests/fixtures/codex_history/resume_companions.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn codex_observation_settled_resume_companion_uses_synthetic_channel_id() {
        const SYNTHETIC_CHANNEL: u64 = 100_000_000_000_000_001;
        let rows = rows();
        assert_eq!(rows.len(), 6);

        let mut contexts = 0;
        for (index, row) in rows.iter().enumerate() {
            let line = index + 1;
            assert!(
                row["channel_id"].as_u64() == Some(SYNTHETIC_CHANNEL),
                "fixture line {line} must use the synthetic channel ID"
            );
            if let Some(ownership) = row.get("codex_ownership") {
                contexts += 1;
                assert!(
                    ownership["context"]["channel_id"].as_u64() == Some(SYNTHETIC_CHANNEL),
                    "ownership context on fixture line {line} must use the synthetic channel ID"
                );
            }
        }
        assert_eq!(contexts, 4);
        assert!(
            CHANNEL == SYNTHETIC_CHANNEL,
            "companion test must use the synthetic channel ID"
        );
    }

    struct Fixture {
        _root: crate::config::TestRuntimeRootGuard,
        path: std::path::PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = crate::config::TestRuntimeRootGuard::new();
            let runtime = crate::config::runtime_root().unwrap();
            p5::set_test_root(Some(&runtime));
            let path = runtime.join(format!("binding_events/{CHANNEL}.log"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            Self { _root: root, path }
        }

        fn write(&self, rows: &[Value]) -> Vec<u8> {
            let prefix = (1..117).map(|seq| {
                let mut row = rows[0].clone();
                row["seq"] = seq.into();
                row
            });
            let bytes = prefix
                .chain(rows.iter().cloned())
                .map(|row| format!("{}\n", serde_json::to_string(&row).unwrap()))
                .collect::<String>()
                .into_bytes();
            std::fs::write(&self.path, &bytes).unwrap();
            bytes
        }

        fn input(&self) -> Result<Inputs, String> {
            let log = codex::observe_channel(CHANNEL, 65_536)?;
            let last = log.events.last().unwrap();
            let BindingTarget::Source(current) = &last.new else {
                panic!("fixture ends in current source");
            };
            let mut input = inputs("fresh");
            input.target.channel = CHANNEL;
            input.target.tmux = last.tmux_session.clone();
            input.target.nonce = last.execution_nonce.clone().unwrap();
            input.context.channel_id = Some(CHANNEL);
            input.context.tmux_session = input.target.tmux.clone();
            input.context.execution_nonce = input.target.nonce.clone();
            input.context.created_at = last.committed_at;
            input.current = current.clone();
            input.panes[0].name = input.target.tmux.clone();
            input.events = log.events;
            input.settled_companions = log.settled_companions;
            input.tail = log.tail;
            input.log_digest = log.digest;
            Ok(input)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            p5::forget_channel_for_tests(CHANNEL);
            p5::set_test_root(None);
        }
    }

    #[test]
    fn codex_observation_settled_resume_companion_allows_history_and_retention() {
        let fixture = Fixture::new();
        let rows = rows();
        let before = fixture.write(&rows);
        let snapshot = complete(fixture.input().unwrap());
        assert_eq!(snapshot.held, [snapshot.current.clone()]);
        let old: SourceId = serde_json::from_value(rows[0]["new"]["source"].clone()).unwrap();
        let claim = crate::services::tui_o::writer::actor::codex_retention::for_hop(
            &snapshot,
            &crate::services::tui_o::store::spool::source_key(&old),
            &old,
            122,
            &snapshot.target.tmux,
        )
        .unwrap();
        assert_eq!((claim.binding_seq, claim.binder_seq), (118, 121));
        assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
    }

    #[test]
    fn codex_observation_companion_requires_same_nonce_and_full_payload() {
        let fixture = Fixture::new();
        for mismatch in ["nonce", "session", "path"] {
            let mut rows = rows();
            for index in [2, 3] {
                let row = &mut rows[index];
                let kind = if index == 2 { "pending" } else { "rejected" };
                match mismatch {
                    "nonce" => {
                        row["execution_nonce"] = "4".repeat(32).into();
                        row["codex_ownership"]["context"]["execution_nonce"] =
                            row["execution_nonce"].clone();
                    }
                    "session" => {
                        let id = "01a1392e-0000-7000-8000-000000000009";
                        row["new"][kind]["payload_session_id"] = id.into();
                        row["codex_ownership"]["claim"]["session_id"] = id.into();
                    }
                    "path" => {
                        let path = "/native/sessions/other.jsonl";
                        row["new"][kind]["payload_transcript_path"] = path.into();
                        row["codex_ownership"]["claim"]["path"] = path.into();
                    }
                    _ => unreachable!(),
                }
            }
            fixture.write(&rows);
            unknown(fixture.input().unwrap());
        }
    }
}

use std::sync::Arc;

use crate::services::discord::health::test_support::LogSink as Captured;
use crate::services::discord::health::{HealthRegistry, HealthStatus};
use crate::test_support::wait::{WAIT_CAP, join_within};

use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_o::writer::progress::{ChannelProgress, Publisher};

const T: u64 = BOUND_TRANSCRIPT_FROZEN_ALERT_SECS;

fn seen(debt: usize, unsealed: bool, still_secs: u64) -> OWitness {
    OWitness::Seen {
        debt,
        unsealed,
        still_secs,
    }
}

/// 10-23 01:56Z: Codex ended the turn with an empty answer, O posted its footer and moved no
/// further, and the mailbox kept the turn open for 30 minutes.
#[test]
fn the_drained_turn_left_open_alerts_as_an_open_mailbox() {
    let turn = OTurn {
        witness: seen(0, false, 300),
        turn_open: true,
    };
    let stall = classify_o_turn(turn, Some(306), Some(306));
    assert_eq!(stall, TranscriptBindingStall::ODrainedTurnOpen);
    assert!(stall.is_alerting());
    assert!(stall.describe().contains("mailbox still holds it open"));
}

fn capture_logs(run: impl FnOnce()) -> String {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .without_time()
        .with_writer(captured.clone())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    tracing::subscriber::with_default(subscriber, run);
    String::from_utf8_lossy(&captured.0.lock().unwrap()).into_owned()
}

fn old_transcript() -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().expect("transcript fixture");
    let old = filetime::FileTime::from_unix_time(chrono::Utc::now().timestamp() - 3_600, 0);
    filetime::set_file_mtime(file.path(), old).expect("age transcript");
    file
}

/// Every snapshot consumer of a tick and every later tick reads the same stall.
#[test]
fn a_continuing_stall_warns_once_across_consumers_and_ticks() {
    let transcript = old_transcript();
    let path = transcript.path().to_string_lossy().into_owned();
    let log = TransitionLog::default();
    let read = |turn_age_secs| {
        resolve_transcript_binding_stall(
            &log,
            "codex",
            Some("AgentDesk-codex-7333-warn-once"),
            (Some(&path), None),
            true,
            Some(true),
            TurnFacts {
                channel_id: 7_333_201,
                turn_age_secs: Some(turn_age_secs),
                inflight_present: true,
                ..Default::default()
            },
        )
    };
    let logs = capture_logs(|| {
        for _tick in 0..3 {
            for _consumer in 0..5 {
                assert_eq!(read(3_600), TranscriptBindingStall::FrozenWithLiveTurn);
            }
        }
        assert_eq!(read(10), TranscriptBindingStall::None);
        assert_eq!(read(3_600), TranscriptBindingStall::FrozenWithLiveTurn);
    });
    let warns = logs
        .lines()
        .filter(|line| line.contains("WARN") && line.contains("frozen_with_live_turn"))
        .count();
    assert_eq!(warns, 2, "one WARN per start of the stall:\n{logs}");
    assert_eq!(
        logs.matches("delivery binding stall cleared").count(),
        1,
        "{logs}"
    );
}

#[tokio::test]
async fn an_o_delivery_stall_reaches_health_and_leaves_when_o_moves() {
    let channel = 7_333_301;
    let registry = Arc::new(HealthRegistry::new());
    let isolated = HealthRegistry::new();
    let _owned = crate::services::tui_o::cutover::test_override::force_channels(&[(
        channel,
        RuntimeHandoffKind::CodexTui,
    )]);
    let actor = Publisher::new(channel);
    let at = |serial| ChannelProgress {
        debt: 2,
        unsealed: false,
        serial,
        ..ChannelProgress::default()
    };
    actor.publish(at(10));
    let read = || {
        let witness = o_witness::witness_for_tests(
            channel,
            crate::services::tui_o::writer::progress::read(channel),
            tokio::time::Instant::now(),
        );
        let turn = OTurn {
            turn_open: true,
            witness,
        };
        resolve_transcript_binding_stall(
            registry.o_stall_log(),
            "codex",
            Some("AgentDesk-codex-7333-o-health"),
            (None, None),
            false,
            Some(true),
            TurnFacts {
                channel_id: channel,
                turn_age_secs: Some(900),
                o: Some(OObservation {
                    turn,
                    idle_secs: None,
                    verdict: classify_o_turn(turn, Some(900), None),
                }),
                ..Default::default()
            },
        )
    };
    let health = |registry: &HealthRegistry| {
        let mut status = HealthStatus::Healthy;
        let mut reasons = Vec::new();
        registry.attach_o_stall_reasons(&mut status, &mut reasons);
        (status, reasons)
    };
    let peer_health = || {
        let registry = Arc::clone(&registry);
        join_within(std::thread::spawn(move || health(&registry)), WAIT_CAP)
    };
    let healthy = (HealthStatus::Healthy, Vec::new());
    let stalled = (
        HealthStatus::Degraded,
        vec![serde_json::json!(format!(
            "o_stall:o_delivery_stalled:codex:{channel}"
        ))],
    );
    assert_eq!(
        read(),
        TranscriptBindingStall::None,
        "a process that just started has not seen the ledger stand still"
    );
    assert_eq!(peer_health(), healthy);
    o_witness::backdate_for_tests(channel, 10, T + 100);
    assert_eq!(read(), TranscriptBindingStall::ODeliveryStalled);
    assert_eq!(health(&registry), stalled);
    assert_eq!(peer_health(), stalled);
    assert_eq!(health(&isolated), healthy);
    actor.publish(at(11));
    assert_eq!(read(), TranscriptBindingStall::None);
    assert_eq!(health(&registry), healthy);
    assert_eq!(peer_health(), healthy);
}

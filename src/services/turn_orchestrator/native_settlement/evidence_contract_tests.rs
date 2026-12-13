use super::*;
use crate::services::tui_input::human_frame::history::v2::{native, native_support::Fixture};
use crate::services::tui_o::{
    shadow::{self, ShadowProvider, SourceBinding},
    writer::input_facts::native::{Barrier as LegacyBarrier, Projection},
};
use serde_json::json;
use sha2::{Digest, Sha256};

const NS: &str = "native-fixture";

fn stored_interrupt() -> (native::Settlement, native::Settlement, [u64; 2]) {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().join("runtime");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(root).unwrap();
    let f = Fixture::at(dir.path().join("injected_frames.json"), 81480481, true);
    let ticket = &f.ticket;
    let source = ticket.source.as_ref().unwrap();
    let mark = "[Request interrupted by user]";
    let body = "한국어 원본 입력";
    let rows = [
        json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":body}}),
        json!({"type":"user","uuid":"stop","sessionId":"native","message":{"content":[{"type":"text","text":mark}]}}),
    ]
    .map(|row| format!("{row}\n"));
    let transcript = rows.concat();
    let (own, end) = (rows[0].len() as u64, transcript.len() as u64);
    std::fs::write(&source.transcript, &transcript).unwrap();
    let history = &f.history;
    history.note_native_any_key(NS, ticket).unwrap();
    assert_eq!(
        history.receipt(
            NS,
            &ticket.key,
            (&source.transcript, 0, "user", Some("own"), body)
        ),
        Some(true)
    );
    let registrations = history.native_classification_registrations().unwrap();
    let stamp = native::registrations_fingerprint(&registrations).unwrap();
    let barrier: LegacyBarrier = serde_json::from_value(json!({
        "namespace": NS, "ticket": ticket, "membership_range": [0, own], "membership_row": "own",
        "foreign_range": [own, end], "foreign_row": "stop", "foreign_hashes": native::frame_hashes(mark),
        "through": end, "registrations_fingerprint": stamp
    })).unwrap();
    assert!(history.record_native_barrier(&barrier).unwrap());
    let pending = history.native_settlement(NS, ticket).unwrap();
    let binding = SourceBinding {
        channel_id: ticket.channel_id,
        provider: ShadowProvider::Claude,
        source: shadow::SourceId {
            session_id: source.session_id.clone(),
            path: source.transcript.clone(),
            dev: source.file[0],
            ino: source.file[1],
        },
    };
    let hash = hex::encode(Sha256::digest(transcript.as_bytes()));
    let projection = Projection::reopen(binding, end, &hash).unwrap().1.unwrap();
    let current = history.native_classification_registrations().unwrap();
    let analysis = projection.analyze(&current).unwrap();
    let [proof] = analysis.evidence.as_slice() else {
        panic!("expected one strict interrupt, got {analysis:?}")
    };
    assert_eq!(proof.disposition, native::Disposition::Cancelled);
    assert_eq!(proof.range, (own, end));
    let outcome = native::Outcome {
        disposition: proof.disposition.clone(),
        range: Some([proof.range.0, proof.range.1]),
        extra: serde_json::Map::from_iter([("native_proof".into(), json!(proof))]),
    };
    assert!(
        history
            .record_native_outcome_at_stamp(NS, ticket, &outcome, &stamp)
            .unwrap()
    );
    assert!(history.ack_native_cleanup(NS, ticket, &outcome).unwrap());
    let saved = history.native_settlement(NS, ticket).unwrap();
    assert!(saved.cleanup_complete);
    assert_eq!(saved.barrier(NS).unwrap(), Some(barrier));
    saved.admits_native(NS, &outcome).unwrap();
    for (path, value) in [
        ("/supersedes/barrier_digest", json!("changed")),
        ("/supersedes/interrupt_row", json!("other")),
        ("/membership_row", json!("other")),
        ("/membership_range/1", json!(own - 1)),
        ("/ticket/source/offset", json!(1)),
        ("/closer_range/0", json!(own + 1)),
    ] {
        let mut forged = outcome.clone();
        *forged.extra["native_proof"].pointer_mut(path).unwrap() = value;
        assert!(saved.admits_native(NS, &forged).is_err(), "{path}");
    }
    (pending, saved, [own, end])
}

fn receipted(ticket: &native::Ticket, end: u64) -> (ChannelSettlement, AttemptId, SourceId) {
    let source = ticket.source.as_ref().unwrap();
    let id = AttemptId {
        namespace: NS.into(),
        key: ticket.key["attempt"]["nonce"].as_str().unwrap().into(),
    };
    let mut channel = ChannelSettlement::new(ticket.channel_id, 1, Budget::default());
    let plan = SettlementEvent::Plan {
        attempt: id.clone(),
        ticket: Ticket {
            input: ticket.key["identity"]["primary"].as_u64().unwrap(),
            generation: 1,
        },
        frame: Frame {
            hash: 1,
            offset: source.offset,
        },
    };
    let revision = channel.apply(1, plan).unwrap().unwrap();
    assert!(channel.commit_ack(revision));
    let file = SourceId {
        path: source.transcript.display().to_string(),
        ino: source.file[1],
    };
    for command in [
        Command::BindSource(SourceHandle {
            owner: ticket.channel_id,
            source: file.clone(),
            generation: 1,
            range: [0, end],
            ordinal: 1,
        }),
        Command::MarkKeyed,
        Command::RecordReceipt(Receipt {
            source: file.clone(),
            generation: 1,
            kind: ReceiptKind::User,
            row: 0,
        }),
    ] {
        commit(&mut channel, &id, command).unwrap();
    }
    (channel, id, file)
}

fn commit(
    channel: &mut ChannelSettlement,
    id: &AttemptId,
    command: Command,
) -> Result<(), Refusal> {
    let event = SettlementEvent::Attempt {
        attempt: id.clone(),
        command,
    };
    let revision = channel.apply(1, event)?.unwrap();
    assert!(channel.commit_ack(revision));
    Ok(())
}

#[test]
fn legacy_interrupt_supersession_preserves_barrier_and_cancelled_range() {
    let (pending, saved, [own, end]) = stored_interrupt();
    let outcome = saved.outcome.as_ref().unwrap();
    assert!(pending.outcome.is_none());
    assert!(!saved.ticket.source.as_ref().unwrap().transcript.exists());
    assert!(saved.barrier(NS).is_err());
    let (mut channel, id, file) = receipted(&saved.ticket, end);
    let barrier = Barrier {
        superseded_by: None,
    };
    commit(&mut channel, &id, Command::RecordBarrier(barrier.clone())).unwrap();
    let cancelled = Outcome {
        disposition: Disposition::Cancelled,
        range: outcome.range,
    };
    let stored = saved.admits_native(NS, outcome);
    let committed = commit(&mut channel, &id, Command::CommitOutcome(cancelled));
    assert!(
        stored.is_ok() && committed.is_ok(),
        "stored interrupt must settle without a transcript: {stored:?}, {committed:?}"
    );
    for phase in ["OutcomeCommitted", "CleanupDone"] {
        if phase == "CleanupDone" {
            commit(&mut channel, &id, Command::AckCleanup).unwrap();
        }
        let bytes = serde_json::to_vec(&channel.committed).unwrap();
        let restored: State = serde_json::from_slice(&bytes).unwrap();
        let actual = &restored.attempts[&id].phase;
        assert_eq!(actual.name(), phase);
        assert_eq!(actual.outcome(), Some(cancelled));
        assert_eq!(actual.outcome().unwrap().range, Some([own, end]));
        assert_eq!(json!(actual)[phase]["barrier"], json!(barrier));
        assert_eq!(restored.rows.len(), 1);
        assert_eq!(restored.rows[&(file.clone(), ReceiptKind::User, 0)], id);
        assert_eq!(
            channel.provenance(&file, ReceiptKind::User, own),
            Provenance::Unknown
        );
    }
}

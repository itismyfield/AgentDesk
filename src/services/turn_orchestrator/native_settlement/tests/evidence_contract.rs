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
        let mut corrupt = saved.clone();
        corrupt.outcome = Some(forged);
        assert!(Barrier::from_stored(NS, &corrupt).is_err(), "{path}");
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
    let file = SourceId {
        path: source.transcript.display().to_string(),
        ino: source.file[1],
    };
    let input = ticket.key["identity"]["primary"].as_u64().unwrap();
    record_member(&mut channel, &id, input, &file, [source.offset, end]);
    (channel, id, file)
}

fn record_member(
    channel: &mut ChannelSettlement,
    id: &AttemptId,
    input: u64,
    file: &SourceId,
    range: [u64; 2],
) -> Receipt {
    let plan = SettlementEvent::Plan {
        attempt: id.clone(),
        ticket: Ticket {
            input,
            generation: 1,
        },
        frame: Frame {
            hash: input,
            offset: range[0],
        },
    };
    let revision = channel.apply(1, plan).unwrap().unwrap();
    assert!(channel.commit_ack(revision));
    let receipt = Receipt {
        source: file.clone(),
        generation: 1,
        kind: ReceiptKind::User,
        row: range[0],
    };
    for command in [
        Command::BindSource(SourceHandle {
            owner: channel.channel,
            source: file.clone(),
            generation: 1,
            range,
            ordinal: 1,
        }),
        Command::MarkKeyed,
        Command::RecordReceipt(receipt.clone()),
    ] {
        commit(channel, id, command).unwrap();
    }
    receipt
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
    assert!(saved.admits_native(NS, outcome).is_err());
    let barrier = Barrier::from_stored(NS, &saved).unwrap().unwrap();
    let Barrier::Superseded(proof @ Supersession::ForeignInterrupt(_)) = &barrier else {
        panic!("stored interrupt must settle without a transcript")
    };
    let mut original = saved.extra["foreign_prompt_barrier"].clone();
    original["digest"] = outcome.extra["native_proof"]["supersedes"]["barrier_digest"].clone();
    assert_eq!(json!(proof)["ForeignInterrupt"], original);
    let superseded = |range| Command::CommitSuperseded {
        proof: proof.clone(),
        range,
    };
    let cancelled = Outcome {
        disposition: Disposition::Cancelled,
        range: outcome.range,
    };

    let mut corrupt = pending.clone();
    corrupt.ticket.source.as_mut().unwrap().offset = 1;
    corrupt.extra["foreign_prompt_barrier"]["ticket"] = json!(corrupt.ticket);
    assert!(Barrier::from_stored(NS, &corrupt).is_err());
    let mut unproven = saved.clone();
    unproven
        .outcome
        .as_mut()
        .unwrap()
        .extra
        .remove("native_proof");
    assert!(Barrier::from_stored(NS, &unproven).is_err());

    let prompt = Barrier::from_stored(NS, &pending).unwrap().unwrap();
    assert_eq!(json!(prompt)["ForeignPrompt"], original);
    let (mut blocked, id, _) = receipted(&pending.ticket, end);
    commit(&mut blocked, &id, Command::RecordBarrier(prompt.clone())).unwrap();
    for command in [
        superseded(outcome.range),
        Command::CommitOutcome(cancelled),
        Command::CommitControl(Control::Cancelled),
    ] {
        assert!(commit(&mut blocked, &id, command).is_err());
    }
    let phase = &blocked.attempt(&id).unwrap().phase;
    assert!(matches!(phase, AttemptPhase::Barriered { .. }));
    assert_eq!(phase.barrier(), Some(&prompt));

    let (mut channel, id, file) = receipted(&saved.ticket, end);
    commit(&mut channel, &id, Command::RecordBarrier(barrier.clone())).unwrap();
    for range in [None, Some([0, end]), Some([own, end - 1])] {
        assert_eq!(
            commit(&mut channel, &id, superseded(range)),
            Err(Refusal::InvalidOutcome)
        );
    }
    commit(&mut channel, &id, superseded(outcome.range)).unwrap();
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
        assert_eq!(actual.barrier(), Some(&barrier));
        assert_eq!(restored.rows.len(), 1);
        assert_eq!(restored.rows[&(file.clone(), ReceiptKind::User, 0)], id);
        assert_eq!(
            channel.provenance(&file, ReceiptKind::User, own),
            Provenance::Unknown
        );
    }
}

#[test]
fn owned_closer_requires_native_receipt_and_preserves_its_cancelled_range() {
    let (_, saved, range @ [own, end]) = stored_interrupt();
    let (mut channel, id, file) = receipted(&saved.ticket, end);
    let by = AttemptId {
        namespace: NS.into(),
        key: "other".into(),
    };
    let receipt = record_member(&mut channel, &by, saved.ticket.channel_id + 2, &file, range);
    let foreign = Barrier::from_stored(NS, &saved).unwrap().unwrap();
    assert_eq!(
        commit(&mut channel, &id, Command::RecordBarrier(foreign)),
        Err(Refusal::UnprovenSupersession)
    );
    let proof = Supersession::NativeReceipt {
        by: by.clone(),
        receipt,
    };
    let barrier = Barrier::Superseded(proof.clone());
    commit(&mut channel, &id, Command::RecordBarrier(barrier.clone())).unwrap();
    commit(
        &mut channel,
        &id,
        Command::CommitSuperseded {
            proof,
            range: Some(range),
        },
    )
    .unwrap();
    commit(&mut channel, &id, Command::AckCleanup).unwrap();
    let phase = &channel.attempt(&id).unwrap().phase;
    assert_eq!(phase.barrier(), Some(&barrier));
    assert_eq!(
        phase.outcome(),
        Some(Outcome {
            disposition: Disposition::Cancelled,
            range: Some(range)
        })
    );
    assert_eq!(
        channel.provenance(&file, ReceiptKind::User, own),
        Provenance::Attempt(by)
    );
}

use super::store::{Root, native as open_native, owned_root, reserve_sources};

async fn rejected_replays(root: &Root, channel: u64, store: &mut ChannelStore) {
    let mut callbacks = 0;
    let epoch = store.settlement().epoch();
    let mut results = vec![];
    for (nonce, sources) in [
        ("primary", &[42][..]),
        ("split", &[43][..]),
        ("merged", &[44, 43][..]),
    ] {
        let (mailbox, key, item) = reserve_sources(root, channel, nonce, sources).await;
        results.push(
            store
                .with_first_key(epoch, &mailbox, &key, &item, |_, _, _| callbacks += 1)
                .await,
        );
    }
    assert_eq!(
        callbacks, 0,
        "first keys for primary, split and merged sources: {results:?}"
    );
    for result in results {
        assert_eq!(result, Err(StoreError::Refused(Refusal::KeyAlreadyIssued)));
    }
}

#[tokio::test]
async fn p4_originals_share_first_key_and_delivery_ownership() {
    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    let channel = 905404;
    let (mailbox, key, item) = reserve_sources(&root, channel, "unit", &[42, 43]).await;
    let mut store = open_native(&root, channel);
    store
        .with_first_key(EPOCH, &mailbox, &key, &item, |_, _, _| ())
        .await
        .unwrap();
    drop(store);
    let mut restored = open_native(&root, channel);
    rejected_replays(&root, channel, &mut restored).await;
}

#[tokio::test]
async fn p4_uncertain_reservation_cannot_be_reissued_without_key_history() {
    use crate::services::tui_input::human_frame::history::v2::Registry;
    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    let channel = 905405;
    let (mailbox, key, item) = reserve_sources(&root, channel, "old", &[42]).await;
    let history = Registry::at(root.1.join("runtime/injected_frames.json"));
    let prepared = history.clone();
    let raw = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_ref().unwrap();
            owner.prepare_history(&prepared)?;
            owner.json()
        })
        .await
        .unwrap();
    assert_eq!(raw["head_injection"]["phase"], "reserved");
    let ticket = history.native_ticket(store::NS, &json!(key)).unwrap();
    let saved = history.native_settlement(store::NS, &ticket).unwrap();
    assert!(!saved.extra.contains_key("any_key") && !saved.not_sent());
    let mut settlement = open_native(&root, channel);
    let path = root.1.join(format!("runtime/queue-{channel}-old.json"));
    mailbox.v2_adopt(path, store::NS.into()).await.unwrap();
    let next = mailbox
        .v2_request(move |slot| {
            let mut attempt = key.attempt;
            attempt.nonce = "retry".into();
            slot.as_mut()
                .unwrap()
                .reserve_unit(attempt, |i| Some(("a".into(), i.text.clone())))
        })
        .await
        .unwrap();
    let mut callbacks = 0;
    let result = settlement
        .with_first_key(EPOCH, &mailbox, &next, &item, |_, _, _| callbacks += 1)
        .await;
    assert_eq!(
        callbacks, 0,
        "unresolved legacy Reserved was released: {result:?}"
    );
    assert_eq!(result, Err(StoreError::Refused(Refusal::KeyAlreadyIssued)));
}

#[test]
fn p4_legacy_interrupt_supersession_preserves_barrier_and_cancelled_range() {
    let (_, saved, [_, end]) = stored_interrupt();
    let (mut channel, id, _) = receipted(&saved.ticket, end);
    let barrier = Barrier::from_stored(NS, &saved).unwrap().unwrap();
    commit(&mut channel, &id, Command::RecordBarrier(barrier)).unwrap();
    let conflict = SettlementEvent::Plan {
        attempt: id,
        ticket: Ticket {
            input: saved.ticket.channel_id + 1,
            generation: 2,
        },
        frame: Frame { hash: 1, offset: 0 },
    };
    assert_eq!(durable(&mut channel, conflict), Err(Refusal::AttemptExists));
    let state = &channel.committed;
    assert_eq!(
        (
            state.attempts.len(),
            state.inputs.len(),
            state.rows.len(),
            state.revision
        ),
        (0, 0, 0, 0),
        "conflicting history published a partial candidate"
    );
}

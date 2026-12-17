use super::*;
use crate::services::tui_input::human_frame::history::v2::{
    Registry, native, native::Settlement, native_support::Fixture,
};
use crate::services::tui_o::{
    shadow::{self, ShadowProvider, SourceBinding},
    writer::input_facts::native::{Barrier as LegacyBarrier, Projection},
};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::services::turn_orchestrator::queued_head::v2_types::{AttemptRef, SnapshotV2};
use fixtures::{NS, Root, native as open_native, owned_root, reserve_sources};

pub(super) mod fixtures {
    use super::super::*;
    use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;
    use crate::services::discord::runtime_store::durable_publish::flush_probe::{
        Gate, Plan, Watch,
    };
    use adk_test_support::test_support::wait::WAIT_CAP;
    use std::sync::Arc;

    pub type Root = (OwnedRuntimeRoot, std::path::PathBuf);

    pub fn owned_root() -> (tempfile::TempDir, Root, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("runtime")).unwrap();
        let root =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(dir.path()).unwrap();
        let file = (dir.path().canonicalize().unwrap())
            .join(format!("runtime/native-settlement/codex/{CHANNEL}.json"));
        let path = dir.path().to_path_buf();
        (dir, (root, path), file)
    }

    pub fn open(root: &Root, budget: Budget) -> Result<ChannelStore, StoreError> {
        ChannelStore::open(&root.0, &root.1, "codex", CHANNEL, budget)
    }

    pub fn commit(store: &mut ChannelStore, event: SettlementEvent) -> super::CommitResult {
        store.apply(store.settlement().epoch(), event)?;
        store.wait_commit()
    }

    pub fn planned(key: &str, input: u64) -> SettlementEvent {
        plan_for(key, input, input)
    }

    pub fn drain(file: &std::path::Path) -> serde_json::Value {
        let raw = std::fs::read(file).unwrap();
        let mut snapshot: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        snapshot["state"]["migration_drain"].take()
    }

    pub fn open_planned(root: &Root) -> ChannelStore {
        let mut store = open(root, Budget::default()).unwrap();
        commit(&mut store, planned("a", 1)).unwrap();
        store
    }

    pub fn debt_budget(debt: usize) -> Budget {
        Budget {
            debt,
            ..Budget::default()
        }
    }

    pub fn assert_held(store: &mut ChannelStore, event: SettlementEvent) {
        assert_eq!(commit(store, event), Err(Refused(AdmissionHeld)));
    }

    pub fn phase(store: &ChannelStore, key: &str) -> Option<&'static str> {
        (store.settlement().attempt(&id(key))).map(|attempt| attempt.phase.name())
    }

    use crate::services::turn_orchestrator::{
        ChannelMailboxHandle, ChannelMailboxRegistry, PendingQueueItem,
        queued_head::v2_types::AttemptRef,
    };
    use poise::serenity_prelude::ChannelId;

    pub const NS: &str = "claude/p4b";

    pub fn native(root: &Root, channel: u64) -> ChannelStore {
        ChannelStore::open(&root.0, &root.1, NS, channel, Budget::default()).unwrap()
    }

    type Reserved = (ChannelMailboxHandle, AttemptRef, PendingQueueItem);

    pub async fn reserve_sources(
        root: &Root,
        channel: u64,
        nonce: &'static str,
        sources: &'static [u64],
    ) -> Reserved {
        reserve_frame(root, channel, nonce, sources, None).await
    }

    pub async fn reserve_frame(
        root: &Root,
        channel: u64,
        nonce: &'static str,
        sources: &'static [u64],
        follower: Option<u64>,
    ) -> Reserved {
        use crate::services::turn_orchestrator::queued_head::v2_types::PreparedPayload;
        use serde_json::json;
        use sha2::{Digest, Sha256};

        let mailbox = ChannelMailboxRegistry::default().handle(ChannelId::new(channel));
        let path = root.1.join(format!("runtime/queue-{channel}-{nonce}.json"));
        mailbox.v2_adopt(path, NS.into()).await.unwrap();
        let (key, original) = mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            let primary = sources[0];
            let generations: Vec<_> = sources.iter().enumerate().map(|(i, id)|
                json!({"message_id":id,"queued_generation":5+i})).collect();
            let item = serde_json::from_value(json!({
                "author_id":7,"message_id":primary,"channel_id":channel,"text":"original",
                "queued_generation":5,"source_message_ids":sources,
                "source_message_queued_generations":generations
            })).unwrap();
            assert!(owner.enqueue(&item)?);
            if let Some(id) = follower {
                let second = serde_json::from_value(json!({
                    "author_id":7,"message_id":id,"channel_id":channel,"text":"follower","queued_generation":8
                })).unwrap();
                assert!(owner.enqueue(&second)?);
            }
            let attempt = serde_json::from_value(json!({
                "nonce":nonce,"provider":"claude","source":{"kind":"pre_source"},
                "target":{"host":"herdr","owner":format!("p4b-{channel}"),"root":"/test","execution_nonce":"run"}
            })).unwrap();
            let key = if nonce == "first" || nonce == "held" {
                owner.reserve_unit(attempt, |i| Some(("a".into(), i.text.clone())))?
            } else {
                let attribution = json!({"native_intent":{"Primary":{
                    "user_message_id":primary,"turn_nonce":"turn","generation":91,"origin":{"id":17}
                }}});
                let followers = owner.snapshot.items[1..].to_vec();
                let frame=owner.snapshot.items.iter().map(|i|i.text.as_str()).collect::<Vec<_>>().join("\n\n");
                let digest=hex::encode(Sha256::digest(frame.as_bytes()));
                owner.reserve(attempt, PreparedPayload {frame,digest,attribution,followers})?
            };
            Ok((key, item))
        }).await.unwrap();
        (mailbox, key, original)
    }

    pub fn path(root: &Root, channel: u64) -> std::path::PathBuf {
        root.1.canonicalize().unwrap().join(format!(
            "runtime/native-settlement/claude~p4b/{channel}.json"
        ))
    }

    pub fn block_path(path: &std::path::Path) -> (Arc<Gate>, Watch) {
        let gate = Arc::new(Gate::default());
        let plan = Plan {
            block: Some(gate.clone()),
            ..Plan::default()
        };
        (gate, Watch::new(path, plan))
    }

    pub async fn entered(gate: Arc<Gate>) -> bool {
        tokio::task::spawn_blocking(move || gate.wait_entered(WAIT_CAP))
            .await
            .unwrap()
    }
}

fn prepared(dir: &std::path::Path, channel: u64) -> (Registry, native::Ticket) {
    let target =
        json!({"host":"herdr","owner":"fixture-pane","execution_nonce":"run","root":"/test"});
    let mut f = Fixture::at_message(dir.join("base.json"), channel, 42, true, target);
    let history = Registry::at(dir.join("injected_frames.json"));
    let identity = json!({"primary":42,"queued_generation":5,"sources":[
        {"message_id":42,"queued_generation":5},{"message_id":43,"queued_generation":6}]});
    f.input["identity"] = identity.clone();
    f.ticket.key["identity"] = identity;
    let episode = f.ticket.owning_episode.as_mut().unwrap();
    episode.generation = 91;
    episode.extra.insert("origin".into(), json!({"id":17}));
    history.prepare(NS, &f.input).unwrap();
    history.prepare_native(NS, &f.ticket).unwrap();
    (history, f.ticket)
}

fn handle_for(ticket: &native::Ticket, end: u64) -> SourceHandle {
    let file = ticket.source.as_ref().unwrap();
    let mut handle = handle(1);
    handle.owner = ticket.channel_id;
    handle.source.path = file.transcript.display().to_string();
    handle.source.ino = file.file[1];
    handle.range = [0, end];
    handle
}

fn stored_interrupt() -> (Settlement, Settlement, [u64; 2], native::Shared) {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().join("runtime");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(root).unwrap();
    let (history, ticket) = prepared(dir.path(), 81480481);
    let ticket = &ticket;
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
    history.note_native_any_key(NS, ticket).unwrap();
    let row = (source.transcript.as_path(), 0, "user", Some("own"), body);
    assert_eq!(history.receipt(NS, &ticket.key, row), Some(true));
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
    (pending, saved, [own, end], registrations[0].clone())
}

fn receipted(
    ticket: &native::Ticket,
    [own, end]: [u64; 2],
) -> (ChannelSettlement, AttemptId, SourceId) {
    let file = handle_for(ticket, end).source;
    let id = native_id(ticket.key["attempt"]["nonce"].as_str().unwrap());
    let mut channel = ChannelSettlement::new(ticket.channel_id, 1, Budget::default());
    let input = ticket.key["identity"]["primary"].as_u64().unwrap();
    record_member(&mut channel, &id, input, &file, [0, own], end, "run");
    (channel, id, file)
}

fn row(file: &SourceId, [start, end]: [u64; 2]) -> Receipt {
    Receipt {
        source: file.clone(),
        end,
        ..receipt(1, start)
    }
}

fn record_member(
    channel: &mut ChannelSettlement,
    id: &AttemptId,
    input: u64,
    file: &SourceId,
    range: [u64; 2],
    through: u64,
    execution: &str,
) -> Receipt {
    let plan = legacy_plan(id.clone(), input, 5, input, range[0]);
    let event = targeted(plan, execution);
    durable(channel, event).unwrap().unwrap();
    let receipt = row(file, range);
    for command in [
        BindSource(SourceHandle {
            owner: channel.channel,
            source: file.clone(),
            range: [range[0], through],
            ..handle(1)
        }),
        MarkKeyed,
        RecordReceipt(receipt.clone()),
    ] {
        commit(channel, id, command).unwrap();
    }
    receipt
}

fn commit(owner: &mut ChannelSettlement, id: &AttemptId, cmd: Command) -> Result<(), Refusal> {
    durable(owner, on(&id.key, cmd))?.unwrap();
    Ok(())
}

#[test]
fn legacy_interrupt_supersession_preserves_barrier_and_cancelled_range() {
    let (pending, saved, [own, end], _) = stored_interrupt();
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
    let superseded = |range| CommitSuperseded {
        proof: proof.clone(),
        range,
    };
    let cancelled = cancelled([own, end]).unwrap();

    let mut corrupt = pending.clone();
    corrupt.ticket.source.as_mut().unwrap().offset = 1;
    corrupt.extra["foreign_prompt_barrier"]["ticket"] = json!(corrupt.ticket);
    assert!(Barrier::from_stored(NS, &corrupt).is_err());
    let mut unproven = saved.clone();
    let proof = unproven.outcome.as_mut().unwrap();
    proof.extra.remove("native_proof");
    assert!(Barrier::from_stored(NS, &unproven).is_err());

    let prompt = Barrier::from_stored(NS, &pending).unwrap().unwrap();
    assert_eq!(json!(prompt)["ForeignPrompt"], original);
    let (mut blocked, id, _) = receipted(&pending.ticket, [own, end]);
    commit(&mut blocked, &id, RecordBarrier(prompt.clone())).unwrap();
    for command in [
        superseded(outcome.range),
        CommitOutcome(cancelled),
        CommitControl(Control::Cancelled { row: None }),
    ] {
        assert!(commit(&mut blocked, &id, command).is_err());
    }
    let phase = &blocked.attempt(&id).unwrap().phase;
    assert!(matches!(phase, AttemptPhase::Barriered { .. }));
    assert_eq!(phase.barrier(), Some(&prompt));

    let (mut channel, id, file) = receipted(&saved.ticket, [own, end]);
    commit(&mut channel, &id, RecordBarrier(barrier.clone())).unwrap();
    for range in [None, Some([0, end]), Some([own, end - 1])] {
        let result = commit(&mut channel, &id, superseded(range));
        assert_eq!(result, Err(InvalidOutcome));
    }
    commit(&mut channel, &id, superseded(outcome.range)).unwrap();
    for phase in ["OutcomeCommitted", "CleanupDone"] {
        if phase == "CleanupDone" {
            commit(&mut channel, &id, AckCleanup).unwrap();
        }
        let bytes = serde_json::to_vec(&channel.committed).unwrap();
        let restored: State = serde_json::from_slice(&bytes).unwrap();
        let actual = &restored.attempts[&id].phase;
        assert_eq!(actual.name(), phase);
        assert_eq!(actual.outcome(), Some(cancelled));
        assert_eq!(actual.barrier(), Some(&barrier));
        assert_eq!(restored.rows.len(), 1);
        assert_eq!(restored.rows[&(file.clone(), ReceiptKind::User, 0)], id);
        let owner = channel.provenance(&file, ReceiptKind::User, own);
        assert_eq!(owner, Provenance::Unknown);
    }
}

#[test]
fn owned_closer_requires_native_receipt_and_preserves_its_cancelled_range() {
    let (_, saved, range @ [own, end], _) = stored_interrupt();
    let by = native_id("other");
    let input = saved.ticket.channel_id + 2;
    for (execution, elsewhere) in [("run", true), ("other-run", false), ("run", false)] {
        let (mut channel, id, file) = receipted(&saved.ticket, range);
        let src = if elsewhere { source(90) } else { file.clone() };
        let receipt = record_member(&mut channel, &by, input, &src, range, end, execution);
        let proof = Supersession::NativeReceipt {
            by: by.clone(),
            receipt,
        };
        let barrier = Barrier::Superseded(proof.clone());
        let event = RecordBarrier(barrier.clone());
        if elsewhere || execution != "run" {
            let before = channel.committed.clone();
            assert_eq!(commit(&mut channel, &id, event), Err(UnprovenSupersession));
            assert_eq!(channel.committed, before);
            continue;
        }
        let foreign = Barrier::from_stored(NS, &saved).unwrap().unwrap();
        let result = commit(&mut channel, &id, RecordBarrier(foreign));
        assert_eq!(result, Err(UnprovenSupersession));
        let close = CommitSuperseded {
            proof,
            range: Some(range),
        };
        for cmd in [event, close, AckCleanup] {
            commit(&mut channel, &id, cmd).unwrap();
        }
        let phase = &channel.attempt(&id).unwrap().phase;
        assert_eq!(phase.barrier(), Some(&barrier));
        assert_eq!(phase.outcome(), cancelled(range));
        let owner = channel.provenance(&file, ReceiptKind::User, own);
        assert_eq!(owner, Provenance::Attempt(by.clone()));
    }
}

pub(super) fn on(nonce: &str, command: Command) -> SettlementEvent {
    SettlementEvent::Attempt {
        attempt: native_id(nonce),
        command,
    }
}

fn legacy_cancel(range: [u64; 2]) -> native::Outcome {
    native::Outcome {
        disposition: native::Disposition::Cancelled,
        range: Some(range),
        extra: Default::default(),
    }
}

fn cancelled(range: [u64; 2]) -> Option<Outcome> {
    Some(Outcome {
        disposition: Disposition::Cancelled,
        range: Some(range),
    })
}

pub(super) fn native_id(nonce: &str) -> AttemptId {
    AttemptId {
        namespace: NS.into(),
        key: nonce.into(),
    }
}

fn check_originals(store: &ChannelStore, id: &AttemptId, key: &AttemptRef) {
    let held = store.settlement().attempt(id).unwrap();
    assert_eq!((held.ticket.input, held.ticket.generation), (42, 5));
    let attribution = held.attribution.as_ref().unwrap();
    assert_eq!(&attribution.key, key);
    assert_eq!(key.identity.sources[1].queued_generation, 6);
    let episode = attribution.owning_episode.as_ref().unwrap();
    assert_eq!(episode.generation, 91);
    assert_eq!(episode.extra["origin"], json!({"id":17}));
    for input in [42, 43] {
        assert!(!store.settlement().input_not_sent(input));
    }
}

fn from_registration(reg: &native::EvidenceRegistration) -> HistoryRecord {
    let saved = serde_json::from_value(json!({"ticket":reg.ticket,"outcome":null})).unwrap();
    HistoryRecord::new(reg, saved)
}

type CommitResult = Result<Option<u64>, StoreError>;

fn restore(store: &mut ChannelStore, records: Vec<HistoryRecord>) -> CommitResult {
    let mut inputs = BTreeMap::new();
    let frame = "한국어 원본 입력";
    for record in &records {
        let ticket = &record.saved.ticket;
        let key = &ticket.key;
        let id = &key["identity"];
        let sources = id["sources"].as_array().unwrap();
        let ids: Vec<_> = sources.iter().map(|s| &s["message_id"]).collect();
        let unsent = record.saved.not_sent();
        let phase = if unsent { "reserved" } else { "may_have_sent" };
        inputs.insert(key["attempt"]["nonce"].as_str().unwrap(),json!({
            "input":{"identity":id,"attempt":key["attempt"],"phase":phase,
            "original":{"author_id":7,"message_id":id["primary"],"channel_id":ticket.channel_id,"text":frame,
            "queued_generation":id["queued_generation"],"source_message_ids":ids,"source_message_queued_generations":sources},
            "payload":{"frame":frame,"digest":hex::encode(Sha256::digest(frame)),"attribution":{}}},
            "reason":{"kind":"unconfirmed"},"notice":{"kind":"unconfirmed","enqueued":false}}));
    }
    let queue = serde_json::from_value(
        json!({"version":2,"namespace":NS,"items":[],"terminal_identities":[],
        "retained_inputs": inputs.into_values().collect::<Vec<_>>() }),
    )
    .unwrap();
    store.restore_history(store.settlement().epoch(), records, &queue)
}

fn blocked(store: &mut ChannelStore, records: Vec<HistoryRecord>) {
    let before = store.settlement().committed.clone();
    assert_eq!(restore(store, records), Err(Refused(ImportBlocked)));
    assert_eq!(store.settlement().committed, before);
    assert!(store.settlement().pending.is_none());
}

async fn rejected_replays(root: &Root, channel: u64, store: &mut ChannelStore, reason: Refusal) {
    let mut callbacks = 0;
    let epoch = store.settlement().epoch();
    for (nonce, sources) in [
        ("primary", &[42][..]),
        ("split", &[43][..]),
        ("merged", &[44, 43][..]),
    ] {
        let (mailbox, key, item) = reserve_sources(root, channel, nonce, sources).await;
        let result = store
            .with_first_key(epoch, &mailbox, &key, &item, |_, _, _| callbacks += 1)
            .await;
        assert_eq!(callbacks, 0, "{nonce}: {result:?}");
        assert_eq!(result, Err(Refused(reason.clone())));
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

    let plan = |nonce: &str, input| legacy_plan(native_id(nonce), input, 5, input, 0);
    for (nonce, input) in [("no-primary", 42), ("no-secondary", 43)] {
        fixtures::commit(&mut store, plan(nonce, input)).unwrap();
        fixtures::commit(&mut store, on(nonce, MarkNotSent)).unwrap();
    }
    drop(store);
    let mut restored = open_native(&root, channel);
    check_originals(&restored, &native_id("unit"), &key);
    rejected_replays(&root, channel, &mut restored, KeyAlreadyIssued).await;
    fixtures::commit(&mut restored, plan("thief", 43)).unwrap();
    let bind = |owner, ordinal| {
        BindSource(SourceHandle {
            owner,
            ..handle(ordinal)
        })
    };
    for (nonce, ordinal) in [("unit", 1), ("thief", 2)] {
        fixtures::commit(&mut restored, on(nonce, bind(channel, ordinal))).unwrap();
    }
    fixtures::commit(&mut restored, on("thief", MarkKeyed)).unwrap();
    fixtures::commit(&mut restored, on("unit", claim(1, 20))).unwrap();
    assert_eq!(
        fixtures::commit(&mut restored, on("thief", claim(2, 20))),
        Err(Refused(InputDelivered("unit".into())))
    );
    let owner = restored
        .settlement()
        .provenance(&source(2), ReceiptKind::User, 20);
    assert_eq!(owner, Provenance::Unknown);
    for (channel, sources, follower) in [
        (channel + 10, &[42, 43][..], None),
        (channel + 11, &[42][..], Some(43)),
    ] {
        let budget = Budget {
            passive: 0,
            ..Budget::default()
        };
        let open = || ChannelStore::open(&root.0, &root.1, NS, channel, budget).unwrap();
        let mut store = open();
        let (mailbox, key, item) =
            fixtures::reserve_frame(&root, channel, "held", sources, follower).await;
        let hash = store
            .with_first_key(EPOCH, &mailbox, &key, &item, |_, text, _| {
                Sha256::digest(text.as_bytes())
            })
            .await
            .unwrap();
        let held = store.settlement().attempt(&native_id("held")).unwrap();
        let expected = FrameHash::Sha256(hash.into());
        assert_eq!(held.phase.frame().unwrap().hash, expected);
        if follower.is_some() {
            let members = &held.attribution.as_ref().unwrap().followers;
            assert_eq!((members[0].primary, members[0].queued_generation), (43, 8));
            rejected_replays(&root, channel, &mut store, KeyAlreadyIssued).await;
            fixtures::commit(&mut store, plan("later", 44)).unwrap();
            fixtures::commit(&mut store, on("later", MarkNotSent)).unwrap();
            assert_eq!(store.settlement().committed.input_fence, 44);
        }
        let source = bind(channel, 1);
        for cmd in [source, claim(1, 20), executed(21), AckCleanup, Retire] {
            fixtures::commit(&mut store, on("held", cmd)).unwrap();
        }
        fixtures::commit(&mut store, SettlementEvent::CloseSource { ordinal: 1 }).unwrap();
        drop(store);
        let mut reopened = open();
        assert!(reopened.settlement().committed.attempts.is_empty());
        if follower.is_none() {
            assert_eq!(reopened.settlement().committed.input_fence, 43);
            rejected_replays(&root, channel, &mut reopened, BelowFloor).await;
        }
    }
}

#[tokio::test]
async fn p4_uncertain_reservation_cannot_be_reissued_without_key_history() {
    let (_dir, root, _) = owned_root();
    let env = crate::config::set_agentdesk_root_for_test(&root.1);
    let channel = 905405;
    let (mailbox, key, _) = fixtures::reserve_frame(&root, channel, "old", &[42], Some(43)).await;
    let history = Registry::at(root.1.join("runtime/injected_frames.json"));
    let prepared = history.clone();
    let queue = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_ref().unwrap();
            owner.prepare_history(&prepared)?;
            Ok(owner.snapshot.clone())
        })
        .await
        .unwrap();
    let ticket = history.native_ticket(NS, &json!(key)).unwrap();
    let saved = history.native_settlement(NS, &ticket).unwrap();
    assert!(!saved.extra.contains_key("any_key") && !saved.not_sent());
    let reg = &history.native_classification_registrations().unwrap()[0];
    let reserved = HistoryRecord::new(reg, saved);
    let mut store = open_native(&root, channel);
    let (independent, b, original) = reserve_sources(&root, channel, "independent", &[45]).await;
    let mut forged = queue.clone();
    let head = forged.head_injection.as_mut().unwrap();
    let payload = head.payload.as_mut().unwrap();
    payload.followers.push(original.clone());
    let result = store.restore_history(EPOCH, vec![reserved.clone()], &forged);
    store.wait_commit().unwrap();
    let mut issued = 0;
    let callback = store
        .with_first_key(EPOCH, &independent, &b, &original, |_, _, _| issued += 1)
        .await;
    assert_eq!(issued, 1, "restore={result:?}, first key={callback:?}");
    assert_eq!(result, Err(Refused(ImportBlocked)));
    callback.unwrap();
    let before = store.settlement().committed.clone();
    let mut reject = |record, queue: &SnapshotV2| {
        let result = store.restore_history(EPOCH, vec![record], queue);
        assert_eq!(result, Err(Refused(ImportBlocked)));
        assert_eq!(store.settlement().committed, before);
        assert!(store.settlement().pending.is_none());
    };
    for change in 0..5 {
        let mut other = queue.clone();
        match change {
            0 => other.head_injection = None,
            1 => other.items.reverse(),
            2 => other.items[1].queued_generation += 1,
            3 => other.items[1].channel_id = Some(channel + 1),
            _ => other.head_injection.as_mut().unwrap().attempt = Some(b.attempt.clone()),
        }
        reject(reserved.clone(), &other);
    }
    let mut bad_hash = (**reg).clone();
    bad_hash.exact_frame_hash = hex::encode(Sha256::digest(b"different"));
    let bad = HistoryRecord::new(&bad_hash, reserved.saved.clone());
    reject(bad, &queue);
    let mut wrong = reserved.clone();
    wrong.pre_key_discard = Some(b.clone());
    reject(wrong, &queue);
    let active = key.clone();
    let (armed, unknown, held) = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            drop(owner.arm(&active, 0)?);
            let armed = owner.snapshot.clone();
            owner.settle(&active, false, 0)?;
            let unknown = owner.snapshot.clone();
            owner.tick(30_000)?;
            Ok((armed, unknown, owner.snapshot.clone()))
        })
        .await
        .unwrap();
    assert!(held.head_injection.is_none());
    let mut rollback = reserved.clone();
    rollback.pre_key_discard = Some(key.clone());
    let mut unsent = reserved.clone();
    unsent.saved.extra.insert("not_sent".into(), json!(true));
    reject(unsent.clone(), &held);
    reject(rollback.clone(), &held);
    drop(env);
    for (snapshot, record, phase) in [
        (&queue, &unsent, "NotSent"),
        (&queue, &rollback, "Abandoned"),
        (&queue, &reserved, "Keyed"),
        (&armed, &reserved, "Keyed"),
        (&unknown, &reserved, "Keyed"),
        (&held, &reserved, "Keyed"),
    ] {
        let (_dir, root, _) = owned_root();
        let _env = crate::config::set_agentdesk_root_for_test(&root.1);
        let mut other = open_native(&root, channel);
        let batch = vec![record.clone()];
        other
            .restore_history(EPOCH, batch.clone(), snapshot)
            .unwrap();
        assert_eq!(other.wait_commit(), Ok(Some(1)));
        drop(other);
        let mut restored = open_native(&root, channel);
        assert_eq!(restored.restore_history(2, batch, snapshot), Ok(None));
        let state = restored.settlement();
        let saved = state.attempt(&native_id("old")).unwrap();
        assert_eq!(saved.phase.name(), phase);
        let follower = &saved.attribution.as_ref().unwrap().followers[0];
        assert_eq!((follower.primary, follower.queued_generation), (43, 8));
        assert_eq!(state.input_not_sent(43), phase == "NotSent");
        if phase == "Keyed" {
            rejected_replays(&root, channel, &mut restored, KeyAlreadyIssued).await;
        }
    }
    let (_dir, root, _) = owned_root();
    let budget = fixtures::debt_budget(0);
    let open = || ChannelStore::open(&root.0, &root.1, NS, channel, budget).unwrap();
    let mut first = open();
    let imported = first.restore_history(EPOCH, vec![reserved], &queue);
    assert_eq!(imported, Ok(Some(1)));
    assert_eq!(first.wait_commit(), imported);
    let state = &first.settlement().committed;
    let frozen = state.migration_drain.clone().unwrap();
    assert_eq!(frozen.inputs, BTreeSet::from([42, 43]));
    drop(first);
    assert_eq!(open().settlement().committed.migration_drain, Some(frozen));
}

fn check_release(root: &Root, channel: u64) {
    let (history, ticket) = prepared(&root.1.join("runtime"), channel);
    let ticket = &ticket;
    history.note_native_any_key(NS, ticket).unwrap();
    let reg = &history.native_classification_registrations().unwrap()[0];
    let file = ticket.source.as_ref().unwrap();
    let episode = ticket.owning_episode.as_ref().unwrap();
    let row = json!({"provider":"claude","channel_id":channel,"user_msg_id":episode.user_message_id,
        "born_generation":episode.generation,"turn_nonce":episode.turn_nonce,"session_id":file.session_id,
        "output_path":file.transcript,"hosted_execution_nonce":"run","started_at":"2026-12-01T00:00:00Z","turn_start_offset":3});
    let notice = Some(uuid::Uuid::new_v4());
    let release = native::Disposition::OperatorReleased;
    let row = Some(row);
    history
        .try_native_control_with_notice(NS, ticket, release, row.clone(), notice)
        .unwrap();
    let saved = history.native_settlement(NS, ticket).unwrap();
    assert!(!saved.cleanup_complete);
    let mut record = HistoryRecord::new(reg, saved);
    record.source = Some(handle_for(ticket, 13));
    let state = replay_in_new_store(channel, vec![record]);
    let id = native_id(&format!("attempt-{channel}"));
    let phase = &state.attempts[&id].phase;
    assert_eq!(phase.name(), "OutcomeCommitted");
    let expected = Control::OperatorReleased {
        row,
        hold_bound_notice: notice,
    };
    assert_eq!(phase.control(), Some(&expected));
}

fn replay_in_new_store(channel: u64, records: Vec<HistoryRecord>) -> State {
    let (_dir, root, _) = owned_root();
    let mut store = open_native(&root, channel);
    assert_eq!(restore(&mut store, records), Ok(Some(1)));
    assert_eq!(store.wait_commit(), Ok(Some(1)));
    drop(store);
    open_native(&root, channel).settlement().committed.clone()
}

#[tokio::test]
async fn p4_legacy_interrupt_supersession_preserves_barrier_and_cancelled_range() {
    let (pending, saved, [own, end], reg) = stored_interrupt();
    let ticket = &saved.ticket;
    let channel = ticket.channel_id;
    let key: AttemptRef = serde_json::from_value(ticket.key.clone()).unwrap();
    let id = native_id(&key.attempt.nonce);
    let file = ticket.source.as_ref().unwrap();
    assert!(!file.transcript.exists());
    let handle = handle_for(ticket, end + 20);
    let source = &handle.source;
    let member = |uuid: &str, range: [u64; 2]| Membership {
        uuid: uuid.into(),
        receipt: row(source, range),
    };
    let barrier = Barrier::from_stored(NS, &saved).unwrap().unwrap();
    let mut interrupt = HistoryRecord::new(&reg, saved.clone());
    interrupt.source = Some(handle.clone());
    interrupt.membership.push(member("own", [0, own]));
    let mut unresolved = interrupt.clone();
    unresolved.saved = pending;
    let mut ordinary = interrupt.clone();
    ordinary.saved.extra.remove("foreign_prompt_barrier");
    ordinary.saved.outcome.as_mut().unwrap().extra["native_proof"]
        .as_object_mut()
        .unwrap()
        .remove("supersedes");
    let ordinary_state = replay_in_new_store(channel, vec![ordinary]);
    let phase = &ordinary_state.attempts[&id].phase;
    assert_eq!(phase.barrier(), None);
    assert_eq!(phase.outcome(), cancelled([own, end]));
    let held = replay_in_new_store(channel, vec![unresolved]);
    let phase = &held.attempts[&id].phase;
    assert_eq!(phase.name(), "Barriered");
    assert!(matches!(phase.barrier(), Some(Barrier::ForeignPrompt(_))));

    let sibling = |nonce: &str, input, membership: Option<Membership>| {
        let mut registration = (*reg).clone();
        registration.ticket.key["attempt"]["nonce"] = json!(nonce);
        if input != 42 {
            registration.ticket.key["identity"] = json!({"primary":input,"queued_generation":5,
                "sources":[{"message_id":input,"queued_generation":5}]});
            registration.ticket.owning_episode = None;
        }
        registration.receipts = membership.iter().map(|m| m.uuid.clone()).collect();
        let mut record = from_registration(&registration);
        if membership.is_some() {
            record.saved.extra.insert("any_key".into(), json!(true));
        }
        record.source = Some(handle.clone());
        record.membership.extend(membership);
        record
    };
    let possible = sibling("possible", 42, None);
    let mut unsent = sibling("unsent", 42, None);
    unsent.saved.extra.insert("not_sent".into(), json!(true));
    let owner = sibling("z-owner", 47, Some(member("z", [end + 10, end + 20])));
    let mut cancelled_record = sibling("a", 46, Some(member("a", [end, end + 10])));
    cancelled_record.superseded_by =
        Some((native_id("z-owner"), owner.membership[0].receipt.clone()));
    cancelled_record.saved.outcome = Some(legacy_cancel([end + 10, end + 20]));

    for missing_end in [true, false] {
        let mut a = sibling("a", 46, Some(member("a", [20, 30])));
        let b = sibling("z-owner", 47, Some(member("z", [30, 40])));
        a.superseded_by = Some((native_id("z-owner"), b.membership[0].receipt.clone()));
        resume_v4(channel, a, b, missing_end);
    }

    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    let mut store = open_native(&root, channel);
    check_release(&root, channel + 1);
    let mut conflict = sibling(&key.attempt.nonce, 45, None);
    blocked(&mut store, vec![interrupt.clone(), conflict.clone()]);
    assert_eq!(store.settlement().committed, State::default());
    conflict = sibling("thief", 43, Some(member("thief", [end, end + 1])));
    blocked(&mut store, vec![interrupt.clone(), conflict]);
    blocked(&mut store, vec![cancelled_record.clone()]);
    for range in [None, Some([end + 10, end + 19]), Some([end + 9, end + 20])] {
        let mut bad = cancelled_record.clone();
        bad.saved.outcome.as_mut().unwrap().range = range;
        blocked(&mut store, vec![bad, owner.clone()]);
    }
    let mut other = owner.clone();
    other.source.as_mut().unwrap().generation += 1;
    other.membership[0].receipt.generation += 1;
    let mut bad = cancelled_record.clone();
    bad.superseded_by = Some((native_id("z-owner"), other.membership[0].receipt.clone()));
    blocked(&mut store, vec![bad, other]);
    for change in 0..7 {
        let mut bad = interrupt.clone();
        match change {
            0 => bad.membership[0].receipt.generation += 1,
            1 => bad.membership[0].receipt.end -= 1,
            2 => bad.membership[0].uuid.push('!'),
            3 => bad.source.as_mut().unwrap().source.ino += 1,
            4 => bad.source.as_mut().unwrap().range[1] = own - 1,
            5 => {
                bad.saved.extra.remove("any_key");
            }
            _ => {
                let outcome = bad.saved.outcome.as_mut().unwrap();
                outcome.extra.remove("native_proof");
            }
        }
        blocked(&mut store, vec![possible.clone(), bad]);
    }
    let mut cold = (*reg).clone();
    cold.receipts.clear();
    cold.ticket.source.as_mut().unwrap().binding_watermark = Some("pinned".into());
    cold.ticket.key["attempt"]["source"] = json!({"kind":"pre_source",
        "expected_session_id":file.session_id,"expected_transcript":file.transcript,
        "binding_watermark":"pinned"});
    let delayed = |registration: &native::EvidenceRegistration| {
        let mut record = from_registration(registration);
        record.source = Some(handle.clone());
        record
    };
    let bound = replay_in_new_store(channel, vec![delayed(&cold)]);
    assert_eq!(bound.attempts[&id].phase.source(), Some(&handle));
    for field in [
        "expected_session_id",
        "expected_transcript",
        "binding_watermark",
    ] {
        let mut changed = cold.clone();
        changed.ticket.key["attempt"]["source"][field] = json!("wrong");
        blocked(&mut store, vec![delayed(&changed)]);
    }
    let mut reversed = cold.clone();
    reversed.ticket.key["identity"]["sources"]
        .as_array_mut()
        .unwrap()
        .reverse();
    blocked(&mut store, vec![delayed(&cold), delayed(&reversed)]);
    let mut records = vec![cancelled_record, interrupt.clone(), owner, possible, unsent];
    let expected = replay_in_new_store(channel, records.clone());
    records.reverse();
    records.push(interrupt);
    assert_eq!(restore(&mut store, records.clone()), Ok(Some(1)));
    assert_eq!(store.settlement().committed, State::default());
    assert_eq!(store.wait_commit(), Ok(Some(1)));
    assert_eq!(store.settlement().committed, expected);
    drop(store);
    let mut restored = open_native(&root, channel);
    assert_eq!(restore(&mut restored, records), Ok(None));
    let state = restored.settlement();
    assert_eq!(state.committed, expected);
    check_originals(&restored, &id, &key);
    let phase = &state.attempt(&id).unwrap().phase;
    assert_eq!(phase.name(), "CleanupDone");
    assert_eq!(phase.barrier(), Some(&barrier));
    assert_eq!(phase.outcome(), cancelled([own, end]));
    let owner = state.provenance(source, ReceiptKind::User, 0);
    assert_eq!(owner, Provenance::Attempt(id));
    for kind in [ReceiptKind::User, ReceiptKind::Command] {
        assert_eq!(state.provenance(source, kind, own), Provenance::Unknown);
    }
    let phase = |nonce| &state.committed.attempts[&native_id(nonce)].phase;
    assert_eq!(phase("possible").name(), "Keyed");
    assert_eq!(phase("unsent").name(), "NotSent");
    assert_eq!(phase("a").outcome(), cancelled([end + 10, end + 20]));
    rejected_replays(&root, channel, &mut restored, KeyAlreadyIssued).await;
}

fn resume_v4(channel: u64, mut a: HistoryRecord, b: HistoryRecord, missing_end: bool) {
    let (_dir, root, _) = owned_root();
    let mut wire = json!(replay_in_new_store(channel, vec![a.clone(), b.clone()]));
    let attempts = wire["attempts"].as_array_mut().unwrap();
    for (pair, name) in attempts.iter_mut().zip(["Barriered", "Receipted"]) {
        pair[1].as_object_mut().unwrap().remove("attribution");
        let phase = &mut pair[1]["phase"][name];
        phase["frame"]["hash"] = json!(17);
        if missing_end {
            let row = &mut phase["receipts"]["User"];
            row.as_object_mut().unwrap().remove("end").unwrap();
            if let Some(row) = phase.pointer_mut("/barrier/Superseded/NativeReceipt/receipt") {
                row.as_object_mut().unwrap().remove("end").unwrap();
            }
        }
    }
    let path = fixtures::path(&root, channel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let old = serde_json::from_value(wire).unwrap();
    store::write_snapshot(&path, NS, channel, 1, &old);
    let mut store = open_native(&root, channel);
    a.saved.outcome = Some(legacy_cancel([30, 40]));
    blocked(&mut store, vec![a.clone()]);
    let batch = vec![a, b];
    let mut wrong = batch.clone();
    wrong[1].membership[0].receipt.end -= 1;
    blocked(&mut store, wrong.clone());
    let before = store.settlement().committed.clone();
    assert_eq!(restore(&mut store, batch.clone()), Ok(Some(2)));
    assert_eq!(store.settlement().committed, before);
    assert_eq!(store.wait_commit(), Ok(Some(2)));
    drop(store);
    let mut store = open_native(&root, channel);
    blocked(&mut store, wrong);
    assert_eq!(restore(&mut store, batch), Ok(None));
    let after = &store.settlement().committed;
    assert_eq!(after.rows, before.rows);
    assert_eq!(after.inputs, before.inputs);
    let a = &after.attempts[&native_id("a")];
    assert_eq!(a.phase.outcome(), cancelled([30, 40]));
}

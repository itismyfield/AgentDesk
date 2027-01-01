use super::*;
use crate::services::tui_input::human_frame::history::v2::{
    Registry, native,
    native_support::{self, Fixture, Settlement},
};
use crate::services::tui_o::{
    shadow::{self, ShadowProvider, SourceBinding},
    writer::input_facts::native::{Barrier as LegacyBarrier, Projection},
};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::domain::ids::ChannelId;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, ChannelMailboxRegistry, PendingQueueItem,
    queued_head::v2_types::AttemptRef,
};
use fixtures::{NS, Root, native as open_native, owned_root, reserve_sources};

pub(super) mod fixtures {
    use super::super::*;
    use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;
    use crate::services::runtime_store::durable_publish::flush_probe::{Gate, Plan, Watch};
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

    use crate::domain::ids::ChannelId;
    use crate::services::turn_orchestrator::{
        ChannelMailboxHandle, ChannelMailboxRegistry, PendingQueueItem,
        queued_head::v2_types::AttemptRef,
    };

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
        reserve_frame_at(root, channel, nonce, sources, follower, "run").await
    }

    pub async fn reserve_frame_at(
        root: &Root,
        channel: u64,
        nonce: &'static str,
        sources: &'static [u64],
        follower: Option<u64>,
        execution: &'static str,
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
                "target":{"host":"herdr_core","owner":format!("p4b-{channel}"),"root":"/test","execution_nonce":execution}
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
        json!({"host":"herdr_core","owner":"fixture-pane","execution_nonce":"run","root":"/test"});
    let mut f = Fixture::at_message(dir.join("base.json"), channel, 42, true, target);
    let history = Registry::at(dir.join("frames.json"));
    let identity = json!({"primary":42,"queued_generation":5,"sources":[
        {"message_id":42,"queued_generation":5},{"message_id":43,"queued_generation":6}]});
    f.input["identity"] = identity.clone();
    let mut key = f.ticket.key.to_value();
    key["identity"] = identity;
    f.ticket.key = key.into();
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

fn stored_interrupt() -> (Settlement, Settlement, [u64; 2], [Barrier; 2]) {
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
    let prompt = Barrier::foreign(barrier.clone()).unwrap();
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
    let outcome = native_support::Outcome {
        disposition: proof.disposition.clone(),
        range: Some([proof.range.0, proof.range.1]),
        extra: FromIterator::from_iter([("native_proof".into(), json!(proof))]),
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
        let mut proof = forged.extra.remove("native_proof").unwrap();
        *proof.pointer_mut(path).unwrap() = value;
        let evidence = serde_json::from_value(proof.clone()).unwrap();
        assert!(prompt.verified_interrupt(&evidence).is_none(), "{path}");
        forged.extra.insert("native_proof".into(), proof);
        assert!(saved.admits_native(NS, &forged).is_err(), "{path}");
    }
    let mut unproven = json!(proof);
    unproven["supersedes"].take();
    let unproven = serde_json::from_value(unproven).unwrap();
    assert!(prompt.verified_interrupt(&unproven).is_none());
    let superseded = Barrier::Superseded(prompt.verified_interrupt(proof).unwrap());
    (pending, saved, [own, end], [prompt, superseded])
}

fn receipted(
    ticket: &native::Ticket,
    [own, end]: [u64; 2],
) -> (ChannelSettlement, AttemptId, SourceId) {
    let file = handle_for(ticket, end).source;
    let id = native_id(ticket.key.nonce().unwrap());
    let mut channel = ChannelSettlement::new(ticket.channel_id, 1, Budget::default());
    let input = ticket.key.primary().unwrap();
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
    let (pending, saved, [own, end], [prompt, barrier]) = stored_interrupt();
    let outcome = saved.outcome.as_ref().unwrap();
    assert!(pending.outcome.is_none());
    assert!(!saved.ticket.source.as_ref().unwrap().transcript.exists());
    let Barrier::Superseded(proof @ Supersession::ForeignInterrupt(_)) = &barrier else {
        panic!("stored interrupt must settle without a transcript")
    };
    let mut original = saved.extra.get("foreign_prompt_barrier").unwrap();
    original["digest"] =
        outcome.extra.get("native_proof").unwrap()["supersedes"]["barrier_digest"].take();
    assert_eq!(json!(proof)["ForeignInterrupt"], original);
    let superseded = |range| CommitSuperseded {
        proof: proof.clone(),
        range,
    };
    let cancelled = cancelled([own, end]).unwrap();

    assert_eq!(json!(prompt)["ForeignPrompt"], original);
    let (mut blocked, id, _) = receipted(&pending.ticket, [own, end]);
    commit(&mut blocked, &id, RecordBarrier(prompt.clone())).unwrap();
    for command in [
        CommitOutcome(cancelled),
        CommitControl(Control::Cancelled { row: None }),
    ] {
        assert!(commit(&mut blocked, &id, command).is_err());
    }
    let phase = &blocked.attempt(&id).unwrap().phase;
    assert!(matches!(phase, AttemptPhase::Barriered { .. }));
    assert_eq!(phase.barrier(), Some(&prompt));
    commit(&mut blocked, &id, superseded(outcome.range)).unwrap();
    let verified = &blocked.attempt(&id).unwrap().phase;
    assert_eq!(verified.outcome(), Some(cancelled));
    assert!(matches!(verified.barrier(), Some(Barrier::Superseded(_))));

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
    let (_, saved, range @ [own, end], [_, foreign]) = stored_interrupt();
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
        let result = commit(&mut channel, &id, RecordBarrier(foreign.clone()));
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
    assert_eq!(episode.extra.get("origin"), Some(json!({"id":17})));
    assert!(!matches!(held.phase, AttemptPhase::NotSent { .. }));
}

type CommitResult = Result<Option<u64>, StoreError>;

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
            for cmd in [MarkKeyed, release(), AckCleanup, Retire] {
                fixtures::commit(&mut store, on("later", cmd)).unwrap();
            }
            let again = fixtures::commit(&mut store, plan("again", 44));
            assert_eq!(again, Err(Refused(BelowFloor)));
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

const PERSON: u64 = 1_000_000_000_000_000_042;
const AUTOMATIC: u64 = crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE + 900;

fn compacting(root: &Root, channel: u64) -> ChannelStore {
    let budget = Budget {
        passive: 0,
        ..Budget::default()
    };
    ChannelStore::open(&root.0, &root.1, NS, channel, budget).unwrap()
}

async fn press(
    root: &Root,
    store: &mut ChannelStore,
    nonce: &'static str,
    sources: &'static [u64],
) -> (usize, Result<(), StoreError>) {
    let (channel, epoch) = (store.settlement().channel(), store.settlement().epoch());
    let (mailbox, key, item) = reserve_sources(root, channel, nonce, sources).await;
    let mut keys = 0;
    let result = store
        .with_first_key(epoch, &mailbox, &key, &item, |_, _, _| keys += 1)
        .await;
    (keys, result)
}

fn settle_and_compact(store: &mut ChannelStore, nonce: &str, ordinal: u64) {
    let bind = BindSource(SourceHandle {
        owner: store.settlement().channel(),
        ..handle(ordinal)
    });
    for cmd in [bind, claim(ordinal, 20), executed(21), AckCleanup, Retire] {
        fixtures::commit(store, on(nonce, cmd)).unwrap();
    }
    fixtures::commit(store, close(ordinal)).unwrap();
    assert!(store.settlement().attempt(&native_id(nonce)).is_none());
}

#[tokio::test]
async fn a_compacted_automatic_input_never_blocks_a_smaller_id() {
    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    let mut store = compacting(&root, 905421);
    for (ordinal, nonce, sources) in [
        (1, "automatic", &[AUTOMATIC][..]),
        (2, "person", &[PERSON][..]),
        (3, "smaller-automatic", &[AUTOMATIC - 1][..]),
    ] {
        let sent = press(&root, &mut store, nonce, sources).await;
        assert_eq!(sent, (1, Ok(())), "{nonce}");
        settle_and_compact(&mut store, nonce, ordinal);
    }
}

#[tokio::test]
async fn a_compacted_input_is_never_delivered_twice() {
    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    let mut store = compacting(&root, 905422);
    let inputs = [
        (1, "automatic", &[AUTOMATIC][..]),
        (2, "person", &[PERSON][..]),
    ];
    for (ordinal, nonce, sources) in inputs {
        let sent = press(&root, &mut store, nonce, sources).await;
        assert_eq!(sent, (1, Ok(())), "{nonce}");
        settle_and_compact(&mut store, nonce, ordinal);
    }
    for replays in [
        ["automatic-again", "person-again"],
        ["automatic-restarted", "person-restarted"],
    ] {
        for (nonce, (_, _, sources)) in replays.into_iter().zip(inputs) {
            let again = press(&root, &mut store, nonce, sources).await;
            assert_eq!(again, (0, Err(Refused(BelowFloor))), "{nonce}");
        }
        drop(store);
        store = compacting(&root, 905422);
    }
}

#[tokio::test]
async fn a_proven_unsent_input_is_delivered_once_after_compaction() {
    use crate::services::claude_tui::owner_input;
    use std::sync::Arc;
    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    for (channel, sources) in [(905423, &[PERSON][..]), (905424, &[AUTOMATIC][..])] {
        let mut store = compacting(&root, channel);
        let (mailbox, key, item) = reserve_sources(&root, channel, "modal", sources).await;
        let (id, permit) = store
            .prepare_first_key(&mailbox, &key, &item, 0)
            .await
            .unwrap();
        let mut target = serde_json::to_value(&key.attempt.target).unwrap();
        target["_attempt"] = serde_json::to_value(&key).unwrap();
        let (_, proof) = owner_input::capture_scope(
            "claude".into(),
            target,
            channel,
            Arc::new(|_| Ok(())),
            Arc::new(|_, _| Ok(())),
            Arc::new(|_| Ok(())),
            || owner_input::vetoed("Modal"),
        );
        drop(permit);
        let proof = proof.unwrap();
        store
            .confirm_no_first_key(&id, &proof, false)
            .await
            .unwrap();
        store.ack_no_first_key(&id).await.unwrap();
        assert!(store.settlement().attempt(&id).is_none());

        let later = press(&root, &mut store, "later", &[PERSON + 1]).await;
        assert_eq!(later, (1, Ok(())), "{channel}");
        settle_and_compact(&mut store, "later", 1);
        drop(store);

        let mut store = compacting(&root, channel);
        let retried = press(&root, &mut store, "retry", sources).await;
        assert_eq!(retried, (1, Ok(())), "{channel}");
        settle_and_compact(&mut store, "retry", 2);
        let again = press(&root, &mut store, "again", sources).await;
        assert_eq!(again, (0, Err(Refused(BelowFloor))), "{channel}");
    }
}

async fn queue(root: &Root, channel: u64, items: serde_json::Value) -> ChannelMailboxHandle {
    let mailbox = ChannelMailboxRegistry::default().handle(ChannelId::new(channel));
    let path = root.1.join(format!("runtime/queue-{channel}.json"));
    mailbox.v2_adopt(path, NS.into()).await.unwrap();
    queue_more(&mailbox, items).await;
    mailbox
}

async fn queue_more(mailbox: &ChannelMailboxHandle, items: serde_json::Value) {
    let items: Vec<PendingQueueItem> = serde_json::from_value(items).unwrap();
    let queued = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().unwrap();
        for item in &items {
            assert!(owner.enqueue(item)?, "{} was refused", item.message_id);
        }
        Ok(())
    });
    queued.await.unwrap();
}

fn queued(channel: u64, sources: &[u64], uploads: &[&str]) -> serde_json::Value {
    let text = |id: &u64| format!("input {id}");
    let segments: Vec<_> = (sources.iter())
        .map(|id| json!({"message_id":id,"text":text(id)}))
        .collect();
    let generations: Vec<_> = (sources.iter())
        .map(|id| json!({"message_id":id,"queued_generation":5}))
        .collect();
    let text = sources.iter().map(text).collect::<Vec<_>>().join("\n");
    json!({"author_id":7,"message_id":sources[0],"channel_id":channel,"text":text,
        "queued_generation":5,"source_message_ids":sources,"source_text_segments":segments,
        "source_message_queued_generations":generations,"pending_uploads":uploads})
}

async fn reserve_queued(
    mailbox: &ChannelMailboxHandle,
    nonce: &'static str,
) -> (AttemptRef, PendingQueueItem) {
    let reserved = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().unwrap();
        let items = owner.snapshot.items.clone();
        let frame = (items.iter().map(|i| i.text.as_str())).collect::<Vec<_>>();
        let frame = frame.join("\n\n");
        let attempt = json!({"nonce":nonce,"provider":"claude","source":{"kind":"pre_source"},
            "target":{"host":"herdr_core","owner":format!("answered-{:?}", items[0].channel_id),"root":"/test","execution_nonce":"run"}});
        let attribution = json!({"native_intent":{"Primary":{
            "user_message_id":items[0].message_id,"turn_nonce":"turn","generation":91}}});
        let payload = json!({"frame":frame,"digest":hex::encode(Sha256::digest(frame.as_bytes())),
            "attribution":attribution,"followers":items[1..].to_vec()});
        let key = owner.reserve(
            serde_json::from_value(attempt).unwrap(),
            serde_json::from_value(payload).unwrap(),
        )?;
        Ok((key, items[0].clone()))
    });
    reserved.await.unwrap()
}

async fn on_queue(mailbox: &ChannelMailboxHandle) -> serde_json::Value {
    let read = mailbox.v2_request(|slot| slot.as_ref().unwrap().json());
    read.await.unwrap()
}

#[tokio::test]
async fn an_answered_original_leaves_the_front_and_the_rest_is_delivered_once() {
    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    type Case = (
        u64,
        &'static [u64],
        &'static [&'static str],
        u64,
        &'static [u64],
    );
    let cases: [Case; 3] = [
        (905431, &[42], &[], 43, &[42]),
        (905432, &[43], &[], 42, &[43]),
        (905433, &[42], &["upload"], 44, &[42, 43]),
    ];
    for (channel, answered, uploads, front, ended) in cases {
        let mut store = open_native(&root, channel);
        let sent = press(&root, &mut store, "old", answered).await;
        assert_eq!(sent, (1, Ok(())));
        let items = json!([
            queued(channel, &[42, 43], uploads),
            queued(channel, &[44], &[])
        ]);
        let mailbox = queue(&root, channel, items).await;
        let (key, item) = reserve_queued(&mailbox, "merged").await;
        let refused = store.prepare_first_key(&mailbox, &key, &item, 10).await;
        assert_eq!(refused.err(), Some(Refused(KeyAlreadyIssued)), "{channel}");

        let left = on_queue(&mailbox).await;
        assert!(left["head_injection"].is_null(), "{channel}: {left}");
        assert_eq!(left["items"][0]["message_id"], front, "{channel}");
        let [notice] = left["retained_inputs"].as_array().unwrap().as_slice() else {
            panic!("{channel}: one notice for the answered original: {left}")
        };
        assert_eq!(
            notice["input"]["original"]["source_message_ids"],
            json!(ended)
        );
        assert_eq!(notice["notice"]["enqueued"], false);

        let (key, item) = reserve_queued(&mailbox, "rest").await;
        let (id, permit) = (store.prepare_first_key(&mailbox, &key, &item, 11).await).unwrap();
        drop(permit);
        let attempt = store.settlement().attempt(&id).unwrap();
        let sent: Vec<_> = (attempt.attribution.as_ref().unwrap().members())
            .map(|member| member.primary)
            .collect();
        let rest = if front == 44 {
            vec![44]
        } else {
            vec![front, 44]
        };
        assert_eq!(sent, rest, "{channel}");
    }
}

const DAY: u64 = 86_400_000;

async fn deliver(
    store: &mut ChannelStore,
    mailbox: &ChannelMailboxHandle,
    (nonce, ordinal, now): (&'static str, u64, u64),
    id: u64,
) {
    let tick = mailbox.v2_request(move |slot| slot.as_mut().unwrap().tick(now));
    tick.await.unwrap();
    let items = json!([queued(store.settlement().channel(), &[id], &[])]);
    queue_more(mailbox, items).await;
    let (key, item) = reserve_queued(mailbox, nonce).await;
    let prepared = store.prepare_first_key(mailbox, &key, &item, now).await;
    let (attempt, permit) = prepared.unwrap_or_else(|error| panic!("{nonce}: {error:?}"));
    drop(permit);
    store.authorize_first_key(&attempt).await.unwrap();
    let settled = mailbox.v2_request(move |slot| slot.as_mut().unwrap().settle(&key, true, now));
    settled.await.unwrap();
    settle_and_compact(store, nonce, ordinal);
}

#[tokio::test]
async fn an_automatic_input_is_admitted_again_only_after_its_day_closed() {
    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    let mut store = compacting(&root, 905434);
    let mailbox = queue(&root, 905434, json!([])).await;
    deliver(&mut store, &mailbox, ("first", 1, 0), AUTOMATIC).await;
    deliver(&mut store, &mailbox, ("person", 2, DAY - 1), PERSON).await;
    queue_more(&mailbox, json!([queued(905434, &[AUTOMATIC], &[])])).await;
    let (key, item) = reserve_queued(&mailbox, "replay").await;
    let replayed = store
        .prepare_first_key(&mailbox, &key, &item, DAY - 1)
        .await;
    assert_eq!(replayed.err(), Some(Refused(BelowFloor)));
    let told = key.identity.clone();
    let told =
        mailbox.v2_request(move |slot| slot.as_mut().unwrap().attemptless_notice_enqueued(told));
    told.await.unwrap();
    deliver(&mut store, &mailbox, ("later", 3, DAY), PERSON + 1).await;
    deliver(&mut store, &mailbox, ("again", 4, DAY), AUTOMATIC).await;
}

static OLD: [u64; 400] = {
    let mut ids = [AUTOMATIC; 400];
    let mut at = 0;
    while at < ids.len() {
        ids[at] += at as u64;
        at += 1;
    }
    ids
};

#[tokio::test]
async fn a_boot_over_budget_forgets_old_automatic_inputs_and_admits_a_person() {
    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    for (channel, held) in [(905435, false), (905436, true)] {
        let mut store = compacting(&root, channel);
        let sent = press(&root, &mut store, "old", &OLD).await;
        assert_eq!(sent, (1, Ok(())));
        settle_and_compact(&mut store, "old", 1);
        drop(store);
        let file = fixtures::path(&root, channel);
        let stored = || -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap()
        };
        let old = || {
            let state = stored();
            let ids = state.pointer("/state/controls/exact_queued_cancel");
            ids.and_then(|ids| ids.as_array()).map_or(0, Vec::len)
        };
        assert_eq!(old(), OLD.len());

        let budget = Budget {
            debt_bytes: 6 << 10,
            ..Budget::default()
        };
        let mut store = ChannelStore::open(&root.0, &root.1, NS, channel, budget).unwrap();
        assert!(!fixtures::drain(&file).is_null());
        let kept = if held { &OLD[..] } else { &OLD[..0] };
        let items = match held {
            true => json!([queued(channel, kept, &[])]),
            false => json!([]),
        };
        let mailbox = queue(&root, channel, items).await;
        store.recover_no_first_keys(&mailbox).await.unwrap();
        assert_eq!(old(), kept.len(), "{channel}");
        assert_eq!(fixtures::drain(&file).is_null(), !held, "{channel}");
        if held {
            let refused = press(&root, &mut store, "person", &[PERSON]).await;
            assert_eq!(refused, (0, Err(Refused(AdmissionHeld))));
        } else {
            queue_more(&mailbox, json!([queued(channel, &[PERSON], &[])])).await;
            let (key, item) = reserve_queued(&mailbox, "person").await;
            let admitted = store.prepare_first_key(&mailbox, &key, &item, 1).await;
            assert_eq!(admitted.err(), None);
        }
    }
}

#[tokio::test]
async fn p4_uncertain_reservation_cannot_be_reissued_without_key_history() {
    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    let channel = 905405;
    let (mailbox, key, original) =
        fixtures::reserve_frame(&root, channel, "old", &[42], Some(43)).await;
    let mut store = open_native(&root, channel);
    let (id, _) = store
        .prepare_first_key(&mailbox, &key, &original, 0)
        .await
        .unwrap();
    store.authorize_first_key(&id).await.unwrap();
    let before = store.settlement().attempt(&id).unwrap().clone();
    drop(store);
    let mut store = open_native(&root, channel);
    assert_eq!(store.settlement().attempt(&id), Some(&before));
    let attribution = before.attribution.unwrap();
    assert!(attribution.planned_epoch < store.settlement().epoch());
    assert_eq!(attribution.followers[0].primary, 43);
    rejected_replays(&root, channel, &mut store, KeyAlreadyIssued).await;
}

#[tokio::test]
async fn keyed_followers_settle_or_return_to_the_queue_after_restart() {
    use crate::domain::human_input::native_source::Source;
    use std::os::unix::fs::MetadataExt;

    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    let cases: [(&str, u64, &'static [u64]); 12] = [
        ("received", 905470, &[940_000_000_905_470]),
        (
            "synthetic_received",
            905474,
            &[crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE + 1],
        ),
        ("settled", 905471, &[940_000_000_905_471]),
        ("ended", 905472, &[940_000_000_905_472]),
        ("resumed", 905481, &[940_000_000_905_481]),
        ("restart", 905473, &[940_000_000_905_473]),
        ("clear_joined", 905475, &[940_000_000_905_475]),
        ("clear_exact", 905476, &[940_000_000_905_476]),
        ("clear_next", 905477, &[940_000_000_905_477]),
        ("clear_unended", 905478, &[940_000_000_905_478]),
        ("clear_superseded", 905479, &[940_000_000_905_479]),
        ("clear_transferred", 905480, &[940_000_000_905_480]),
    ];
    for (case, channel, messages) in cases {
        let message = messages[0];
        let mut store = open_native(&root, channel);
        let epoch = store.settlement().epoch();
        let parent = if case.starts_with("clear_") {
            let (mailbox, key, item) =
                reserve_sources(&root, channel, "clear-parent", &[940_000_000_905_469]).await;
            store
                .with_first_key(epoch, &mailbox, &key, &item, |_, _, _| ())
                .await
                .unwrap();
            let attempt = native_id("clear-parent");
            let attr = store
                .settlement()
                .attempt(&attempt)
                .unwrap()
                .attribution
                .as_ref()
                .unwrap();
            Some(ClearEpisode {
                attempt,
                episode: attr.owning_episode.clone().unwrap(),
                target: attr.key.attempt.target.clone(),
            })
        } else {
            None
        };
        let execution = if case == "clear_next" {
            "run-next"
        } else {
            "run"
        };
        let (mailbox, key, item) =
            fixtures::reserve_frame_at(&root, channel, "held", messages, None, execution).await;
        if case != "clear_next" {
            store
                .with_first_key(epoch, &mailbox, &key, &item, |_, _, _| ())
                .await
                .unwrap();
        }
        if let Some(parent) = parent {
            let exact_host = matches!(case, "clear_exact" | "clear_superseded");
            let host = exact_host.then(|| {
                use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedState};
                let mut execution = HostedExecution::pending(
                    serde_json::from_value(json!({
                        "provider":"claude", "discord_token_hash":"p4b", "channel_id":channel.to_string(),
                        "logical_key":parent.target.owner, "owner_node":"test", "runtime_root":"/test"
                    })).unwrap(),
                    parent.target.execution_nonce.clone(),
                    serde_json::from_value(json!({
                        "runtime_root":"/test", "channel":channel.to_string(), "provider":"claude",
                        "logical_key":parent.target.owner, "execution_nonce":parent.target.execution_nonce,
                        "initial_source":null, "baseline_event_seq":null
                    })).unwrap(),
                );
                execution.state = HostedState::Retired;
                execution.location = Some(serde_json::from_value(json!({
                    "host":"herdr_core", "execution_node":"test", "endpoint_config_key":"test",
                    "socket_addr":parent.target.root, "named_session":"test", "pane_id":"test"
                })).unwrap());
                assert!(execution.is_consistent());
                ClearHostTarget { locator: "test".into(), row: 1, execution }
            });
            let selector = host
                .as_ref()
                .map_or(SelectorExpectation::VerifiedAbsent, |host| {
                    SelectorExpectation::Captured(json!({
                        "session_row_id":host.row, "provider":"claude", "discord_token_hash":"p4b",
                        "channel_id":channel.to_string(), "clear_generation":0,
                        "row":{"selector":null,"raw_selector":null,"recorded_at":null,
                            "hosted_execution":host.execution,"resume_fence":null}
                    }))
                });
            let fence = ClearFence {
                request: uuid::Uuid::new_v4(),
                epoch,
                revision: store.settlement().revision(),
                episode: Some(parent.clone()),
                targets: ClearTargets::default(),
                selector,
                queue: None,
                host: host.clone(),
            };
            store
                .commit_clear(ClearEvent::Fence(Box::new(fence)))
                .await
                .unwrap();
            store
                .publish_effect(
                    parent.attempt.clone(),
                    CommitControl(Control::Cancelled { row: None }),
                    EffectCapture {
                        joined: Vec::new(),
                        origins: Vec::new(),
                        row: None,
                        proof: None,
                        confirmed_at: chrono::Utc::now(),
                        reason: EffectReason::Outcome,
                    },
                )
                .await
                .unwrap();
            let permit = store.settlement().clear_permit().unwrap();
            let selector = if case == "clear_superseded" {
                SelectorResult::Superseded
            } else if exact_host {
                SelectorResult::Reset
            } else {
                SelectorResult::VerifiedAbsent
            };
            for ack in [
                ClearAck::Cancelled,
                ClearAck::Removed(ClearTargets::default()),
                ClearAck::Selector(selector),
            ] {
                store
                    .commit_clear(ClearEvent::Ack(permit, ack))
                    .await
                    .unwrap();
            }
            if case != "clear_unended" {
                let result = if case == "clear_superseded" {
                    ClearHostResult::Superseded
                } else if let Some(host) = host {
                    ClearHostResult::ExactEnd(Box::new(host))
                } else {
                    ClearHostResult::Ended(Box::new(parent))
                };
                store
                    .commit_clear(ClearEvent::Ack(permit, ClearAck::Host(result)))
                    .await
                    .unwrap();
                assert!(store.settlement().clear_fence().unwrap().confirmed());
                drop(store);
                store = open_native(&root, channel);
            }
            let clear = store.settlement().clear_fence().unwrap();
            assert_eq!(clear.confirmed(), case != "clear_unended");
            assert_eq!(
                clear
                    .fence()
                    .episode
                    .as_ref()
                    .unwrap()
                    .target
                    .execution_nonce,
                "run"
            );
            assert_eq!(
                clear.fence().episode.as_ref().unwrap().target == key.attempt.target,
                case != "clear_next"
            );
        }
        if case == "clear_next" {
            let epoch = store.settlement().epoch();
            store
                .with_first_key(epoch, &mailbox, &key, &item, |_, _, _| ())
                .await
                .unwrap();
        }
        let attempt = native_id("held");
        assert!(
            store
                .settlement()
                .attempt(&attempt)
                .unwrap()
                .attribution
                .as_ref()
                .unwrap()
                .owning_episode
                .is_none()
        );
        assert!(matches!(
            store.settlement().attempt(&attempt).unwrap().phase,
            AttemptPhase::Keyed { .. }
        ));

        let file = tempfile::NamedTempFile::new_in(&root.1).unwrap();
        std::fs::write(file.path(), b"original\nanswer").unwrap();
        let metadata = file.as_file().metadata().unwrap();
        let source = Source {
            origin: Source::origin(
                json!(key.attempt.target),
                "claude".into(),
                "session".into(),
                file.path().canonicalize().unwrap(),
            ),
            file: [metadata.dev(), metadata.ino()],
            offset: 0,
            binding_watermark: None,
        };
        store
            .bind_exact_source(&attempt, source, 1, metadata.len(), None)
            .await
            .unwrap();
        let ticket = store.native_ticket(&attempt).unwrap();
        assert_eq!(ticket.key.primary(), Some(message));
        if matches!(case, "restart" | "resumed") {
            store
                .retain_native_custody(&mailbox, &attempt)
                .await
                .unwrap();
            assert!(store.restart_group(&attempt, "run").is_some());
            if case == "resumed" {
                use crate::services::turn_orchestrator::queued_head::v2::Fault;
                let fault = async |next| {
                    mailbox
                        .v2_request(move |slot| {
                            slot.as_mut().unwrap().fault = next;
                            Ok(())
                        })
                        .await
                        .unwrap();
                };
                fault(Fault::Before).await;
                assert!(
                    store
                        .return_ended(&mailbox, attempt.clone(), Some(message - 1))
                        .await
                        .is_err()
                );
                drop(store);
                fault(Fault::None).await;
                let mut recovered = open_native(&root, channel);
                recovered.recover_no_first_keys(&mailbox).await.unwrap();
                recovered.recover_no_first_keys(&mailbox).await.unwrap();
                assert_eq!(
                    on_queue(&mailbox).await["items"][0]["resumed_from"],
                    message - 1
                );
            } else {
                store
                    .return_ended(&mailbox, attempt.clone(), None)
                    .await
                    .unwrap();
            }
        } else {
            if matches!(case, "received" | "synthetic_received") {
                let input = store.settlement().attempt(&attempt).unwrap();
                let handle = input.phase.source().unwrap();
                let receipt = Receipt {
                    source: handle.source.clone(),
                    generation: handle.generation,
                    kind: ReceiptKind::User,
                    row: 0,
                    end: 9,
                };
                let hash = input.attribution.as_ref().unwrap().exact_frame_hash.clone();
                assert!(
                    store
                        .record_exact_receipt(
                            &attempt,
                            &ticket,
                            receipt,
                            "own",
                            &hash,
                            metadata.len()
                        )
                        .await
                        .unwrap()
                );
                assert!(matches!(
                    store.settlement().attempt(&attempt).unwrap().phase,
                    AttemptPhase::Receipted { .. }
                ));
            }
            let capture = EffectCapture {
                joined: Vec::new(),
                origins: Vec::new(),
                row: None,
                proof: None,
                confirmed_at: chrono::Utc::now(),
                reason: EffectReason::Outcome,
            };
            let command = match case {
                "received" | "synthetic_received" => executed(9),
                "settled" | "clear_transferred" => CommitOutcome(Outcome {
                    disposition: Disposition::Transferred,
                    range: Some([9, metadata.len()]),
                }),
                "ended" | "clear_joined" | "clear_exact" | "clear_next" | "clear_unended"
                | "clear_superseded" => CommitControl(Control::Cancelled { row: None }),
                _ => unreachable!(),
            };
            if matches!(&command, CommitControl(Control::Cancelled { .. })) {
                store
                    .publish_effect(attempt.clone(), command, capture)
                    .await
                    .unwrap();
            } else {
                store
                    .publish_run(attempt.clone(), command, capture, Vec::new())
                    .await
                    .unwrap();
            }
            assert!(matches!(
                store.settlement().attempt(&attempt).unwrap().phase,
                AttemptPhase::OutcomeCommitted { .. }
            ));
            let claim = store.claim_effect(&attempt).await.unwrap().unwrap();
            let (original, followers) = store
                .settlement()
                .attempt(&attempt)
                .unwrap()
                .attribution
                .as_ref()
                .unwrap()
                .original_group();
            let (key, members) = (original.clone(), followers.clone());
            mailbox
                .v2_request(move |slot| slot.as_mut().unwrap().settle_native(&key, &members, 1))
                .await
                .unwrap();
            store
                .ack_effect(claim, EffectConfirmation::Done)
                .await
                .unwrap();
            mailbox
                .v2_request(move |slot| {
                    slot.as_mut()
                        .unwrap()
                        .ack_native_terminal(&original, &followers)
                })
                .await
                .unwrap();
            store.retire_effect(&attempt).await.unwrap();
            if case == "received" {
                let source = store
                    .settlement()
                    .user_receipt(&attempt)
                    .unwrap()
                    .1
                    .source
                    .clone();
                drop(store);
                let mut store = compacting(&root, channel);
                fixtures::commit(&mut store, close(1)).unwrap();
                drop(store);
                let store = open_native(&root, channel);
                assert_eq!(
                    store.settlement().provenance(&source, ReceiptKind::User, 0),
                    Provenance::BelowFloor
                );
                use crate::services::tui_o::writer::input_notices::NoticeOrigin;
                let origin = NoticeOrigin {
                    record: shadow::SourceRange {
                        source: shadow::SourceId {
                            session_id: "session".into(),
                            path: source.path.into(),
                            dev: metadata.dev(),
                            ino: source.ino,
                        },
                        start: 0,
                        end: 9,
                    },
                    logical_session: ticket.key.owner().unwrap().into(),
                    execution_nonce: ticket.key.execution_nonce().unwrap().into(),
                    binding_seq: 1,
                };
                assert!(
                    store
                        .settlement()
                        .closed_notice(&origin, "own", None)
                        .unwrap()
                );
                assert!(
                    !store
                        .settlement()
                        .closed_notice(&origin, "new", None)
                        .unwrap()
                );
            }
        }
        let queue = on_queue(&mailbox).await;
        if matches!(case, "restart" | "resumed") {
            assert_eq!(queue["items"].as_array().unwrap().len(), 1, "{case}");
            assert_eq!(queue["items"][0]["message_id"], message, "{case}");
        } else {
            assert_eq!(queue["items"], json!([]), "{case}");
        }
        assert_eq!(queue["retained_inputs"], json!([]), "{case}");
    }
}

#[tokio::test]
async fn cancelled_no_key_uses_the_existing_refusal_format_and_recovers_once() {
    use super::super::phase::NoKeyQueueDebt;
    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    let channel = 905419;
    let (mailbox, key, item) = reserve_sources(&root, channel, "stopped", &[42]).await;
    let mut store = open_native(&root, channel);
    let epoch = store.settlement().epoch();
    store
        .with_first_key(epoch, &mailbox, &key, &item, |_, _, _| ())
        .await
        .unwrap();
    let attempt = native_id("stopped");
    fixtures::commit(
        &mut store,
        SettlementEvent::ConfirmNativeRefusal(NativeRefusal {
            attempt: attempt.clone(),
            debt: NoKeyQueueDebt::cancelled(),
        }),
    )
    .unwrap();
    let attr = store
        .settlement()
        .attempt(&attempt)
        .unwrap()
        .attribution
        .as_ref()
        .unwrap();
    assert!(serde_json::to_value(attr).unwrap()["live"]["queue_refusal"]["Refused"].is_string());
    drop(store);
    let mut store = open_native(&root, channel);
    store.recover_no_first_keys(&mailbox).await.unwrap();
    store.recover_no_first_keys(&mailbox).await.unwrap();
    assert!(!store.settlement().native_retry_pending());
    let queue = on_queue(&mailbox).await;
    assert_eq!(queue["items"], json!([]));
    assert_eq!(queue["retained_inputs"], json!([]));
}

#[tokio::test]
async fn native_retry_protects_a_refused_queue_entry_until_acknowledgment() {
    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    let channel = 905412;
    let (mailbox, key, item) = reserve_sources(&root, channel, "refused", &[42]).await;
    let mut store = open_native(&root, channel);
    let epoch = store.settlement().epoch();
    store
        .with_first_key(epoch, &mailbox, &key, &item, |_, _, _| ())
        .await
        .unwrap();
    let attempt = native_id("refused");
    fixtures::commit(
        &mut store,
        SettlementEvent::ConfirmNativeRefusal(NativeRefusal {
            attempt: attempt.clone(),
            debt: super::super::phase::NoKeyQueueDebt::Refused("no first key".into()),
        }),
    )
    .unwrap();
    assert!(matches!(
        store.settlement().attempt(&attempt).unwrap().phase,
        AttemptPhase::NotSent { .. }
    ));
    assert!(store.settlement().native_retry_pending());
    fixtures::commit(&mut store, SettlementEvent::AckNativeRefusal(attempt)).unwrap();
    assert!(!store.settlement().native_retry_pending());
}

#[tokio::test]
async fn abandoned_native_retry_waits_for_queue_recovery() {
    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    let channel = 905413;
    let (mailbox, key, item) = reserve_sources(&root, channel, "interrupted", &[42]).await;
    let mut store = open_native(&root, channel);
    let (attempt, permit) = store
        .prepare_first_key(&mailbox, &key, &item, 0)
        .await
        .unwrap();
    drop(permit.consume(&key).unwrap());
    fixtures::commit(
        &mut store,
        SettlementEvent::AbandonNativeUnkeyed(NativeUnissued {
            attempt,
            restored: false,
        }),
    )
    .unwrap();
    assert!(store.settlement().native_retry_pending());
    store.recover_no_first_keys(&mailbox).await.unwrap();
    assert!(!store.settlement().native_retry_pending());
}

#[tokio::test]
async fn keyed_native_refusal_cannot_cross_a_committed_clear_fence() {
    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    let channel = 905411;
    let (mailbox, key, item) = reserve_sources(&root, channel, "covered", &[42]).await;
    let mut store = open_native(&root, channel);
    let epoch = store.settlement().epoch();
    store
        .with_first_key(epoch, &mailbox, &key, &item, |_, _, _| ())
        .await
        .unwrap();
    let attempt = native_id("covered");
    let owner = store.settlement().attempt(&attempt).unwrap();
    let attribution = owner.attribution.as_ref().unwrap();
    let episode = ClearEpisode {
        attempt: attempt.clone(),
        episode: attribution.owning_episode.clone().unwrap(),
        target: attribution.key.attempt.target.clone(),
    };
    let fence = ClearFence {
        request: uuid::Uuid::new_v4(),
        epoch,
        revision: store.settlement().revision(),
        episode: Some(episode),
        targets: ClearTargets::default(),
        selector: SelectorExpectation::VerifiedAbsent,
        queue: None,
        host: None,
    };
    fixtures::commit(
        &mut store,
        SettlementEvent::Clear(ClearEvent::Fence(Box::new(fence))),
    )
    .unwrap();
    assert_eq!(
        fixtures::commit(
            &mut store,
            SettlementEvent::ConfirmNativeRefusal(NativeRefusal {
                attempt: attempt.clone(),
                debt: super::super::phase::NoKeyQueueDebt::Refused("no first key".into()),
            })
        ),
        Err(Refused(ControlMismatch)),
    );
    assert!(matches!(
        store.settlement().attempt(&attempt).unwrap().phase,
        AttemptPhase::Keyed { .. }
    ));
}

#[test]
fn inode_address_reuse_preserves_old_identity_and_refuses_live_alias() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let lease = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
    let active =
        super::super::boot::ActivationRoot::activate(&lease, &base, "claude/token").unwrap();
    let old = base.join("old.jsonl");
    let new = base.join("new.jsonl");
    std::fs::write(&old, "").unwrap();
    std::fs::hard_link(&old, &new).unwrap();
    let meta = new.metadata().unwrap();
    let source = |path: &std::path::Path| super::super::SourceId {
        path: path.to_str().unwrap().to_owned(),
        ino: meta.ino(),
    };
    let binding = |session: &str, channel| super::super::SourceBinding {
        namespace: "claude/token".into(),
        channel,
        logical: session.into(),
        nonce: session.into(),
        ordinal: channel,
        session: session.into(),
        file: [meta.dev(), meta.ino()],
        start: 0,
    };
    active
        .pin_source_address(&source(&old), meta.dev(), &binding("old", 1), 1)
        .unwrap();
    assert!(
        active
            .pin_source_address(&source(&new), meta.dev(), &binding("new", 2), 1)
            .is_err()
    );
    std::fs::remove_file(&old).unwrap();
    active
        .pin_source_address(&source(&new), meta.dev(), &binding("new", 2), 1)
        .unwrap();
    assert!(
        active
            .source_route(&source(&new), meta.dev(), "new")
            .unwrap()
            .is_none()
    );
    assert!(
        active
            .source_route(&source(&old), meta.dev(), "old")
            .is_err()
    );
}

#[tokio::test]
async fn only_confirmed_originals_retry_after_receipt_and_restart() {
    use DeliveryEvent::{Ack, Import, Receipt as Committed};
    let (_dir, root, _) = owned_root();
    let mut store = fixtures::open(&root, Budget::default()).unwrap();
    let run = Delivery {
        channel: CHANNEL,
        primary: 101,
        execution: "current".into(),
        evidence: "confirmed".into(),
        messages: [101, 102].into(),
        stopped: false,
    };
    assert!(store.delivery_event(Committed(run.clone())).await.is_err());
    store.delivery_event(Import(run.clone())).await.unwrap();
    assert!(store.pending_reactions().is_empty());
    assert!(store.delivery_event(Ack(run.clone(), 101)).await.is_err());
    store.delivery_event(Committed(run.clone())).await.unwrap();
    store.delivery_event(Ack(run.clone(), 101)).await.unwrap();
    drop(store);
    let mut restored = fixtures::open(&root, Budget::default()).unwrap();
    restored.delivery_event(Import(run.clone())).await.unwrap();
    assert_eq!(restored.pending_reactions(), [(run.clone(), 102)]);
    let mut changed = run.clone();
    changed.messages.insert(103);
    assert!(
        restored
            .delivery_event(Committed(changed.clone()))
            .await
            .is_err()
    );
    fixtures::commit(&mut restored, fixtures::planned("next", 104)).unwrap();
    restored.delivery_event(Import(run.clone())).await.unwrap();
    restored
        .delivery_event(Ack(run.clone(), 102))
        .await
        .unwrap();
    assert!(restored.delivery_event(Committed(changed)).await.is_err());
    assert!(restored.pending_reactions().is_empty());
}

#[tokio::test]
async fn an_open_clear_keeps_the_reservation_it_captured_until_it_is_confirmed() {
    use crate::domain::provider::ProviderKind;
    use crate::services::turn_orchestrator::QueuePersistenceContext;
    let (_dir, root, _) = owned_root();
    let _env = crate::config::set_agentdesk_root_for_test(&root.1);
    let channel = 905437;
    let mut store = open_native(&root, channel);
    let mailbox = queue(&root, channel, json!([queued(channel, &[42], &[])])).await;
    let (key, item) = reserve_queued(&mailbox, "captured").await;
    let persistence = || QueuePersistenceContext::new(&ProviderKind::Claude, "p4b", None);
    let captured = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().unwrap();
        owner.capture_native_clear(&persistence(), ChannelId::new(channel), |_| false)
    });
    let (fence, settled) = captured.await.unwrap();
    let targets = ClearTargets {
        originals: fence.originals(),
        ..Default::default()
    };
    let request = uuid::Uuid::new_v4();
    let clear = ClearFence {
        request,
        epoch: store.settlement().epoch(),
        revision: store.settlement().revision(),
        episode: None,
        targets: targets.clone(),
        selector: SelectorExpectation::VerifiedAbsent,
        queue: Some(fence.clone()),
        host: None,
    };
    let clear = SettlementEvent::Clear(ClearEvent::Fence(Box::new(clear)));
    fixtures::commit(&mut store, clear).unwrap();

    let prepared = store.prepare_first_key(&mailbox, &key, &item, 1).await;
    assert_eq!(prepared.err(), Some(Refused(AdmissionHeld)));
    for selected in [None, Some(42)] {
        let revoked = store.revoke_waiting_reservation(&mailbox, selected).await;
        assert_eq!(revoked, Err(Refused(AdmissionHeld)));
    }
    store.release_unissued(&mailbox, &key).await.unwrap();
    assert!(!on_queue(&mailbox).await["head_injection"].is_null());

    let removed = mailbox.v2_request(move |slot| {
        let (owner, channel) = (slot.as_mut().unwrap(), ChannelId::new(channel));
        owner.remove_native_clear(&persistence(), channel, request, &fence, &settled)
    });
    removed.await.unwrap();
    let permit = store.settlement().clear_permit().unwrap();
    for ack in [
        ClearAck::Removed(targets),
        ClearAck::Selector(SelectorResult::VerifiedAbsent),
        ClearAck::Host(ClearHostResult::VerifiedAbsent),
        ClearAck::MemoryApplied,
    ] {
        let ack = SettlementEvent::Clear(ClearEvent::Ack(permit, ack));
        fixtures::commit(&mut store, ack).unwrap();
    }
    assert!(store.settlement().clear_fence().unwrap().confirmed());
    assert_eq!(on_queue(&mailbox).await["items"], json!([]));
}

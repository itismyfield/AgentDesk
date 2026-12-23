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

use crate::services::turn_orchestrator::queued_head::v2_types::AttemptRef;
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
        forged.extra.insert("native_proof".into(), proof);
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
    let mut original = saved.extra.get("foreign_prompt_barrier").unwrap();
    original["digest"] =
        outcome.extra.get("native_proof").unwrap()["supersedes"]["barrier_digest"].take();
    assert_eq!(json!(proof)["ForeignInterrupt"], original);
    let superseded = |range| CommitSuperseded {
        proof: proof.clone(),
        range,
    };
    let cancelled = cancelled([own, end]).unwrap();

    let mut corrupt = pending.clone();
    corrupt.ticket.source.as_mut().unwrap().offset = 1;
    let mut forged = original.clone();
    forged["ticket"] = json!(corrupt.ticket);
    corrupt
        .extra
        .insert("foreign_prompt_barrier".into(), forged);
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
    for input in [42, 43] {
        assert!(!store.settlement().input_not_sent(input));
    }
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
        store.confirm_no_first_key(&id, &proof).await.unwrap();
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
    assert!(store.has_pending_recovery());
    assert_eq!(before.attribution.unwrap().followers[0].primary, 43);
    rejected_replays(&root, channel, &mut store, KeyAlreadyIssued).await;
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
                reason: "no first key".into(),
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
        super::super::boot::ActivationRoot::activate(&lease, &base, "claude/token", || Ok(()))
            .unwrap();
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
    };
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
    assert!(restored.delivery_event(Committed(changed)).await.is_err());
    fixtures::commit(&mut restored, fixtures::planned("next", 104)).unwrap();
    restored.delivery_event(Ack(run, 102)).await.unwrap();
    assert!(restored.pending_reactions().is_empty());
}

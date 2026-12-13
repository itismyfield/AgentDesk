use super::*;
use crate::services::tui_input::human_frame::history::v2::{
    Registry, native, native_support::Fixture,
};
use crate::services::tui_o::{
    shadow::{self, ShadowProvider, SourceBinding},
    writer::input_facts::native::{Barrier as LegacyBarrier, Projection},
};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::services::turn_orchestrator::queued_head::{HeadPhase, v2_types::AttemptRef};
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

    pub fn commit(
        store: &mut ChannelStore,
        event: SettlementEvent,
    ) -> Result<Option<u64>, StoreError> {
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
            let key = if nonce == "first" || follower.is_some() {
                owner.reserve_unit(attempt, |i| Some(("a".into(), i.text.clone())))?
            } else {
                let attribution = json!({"native_intent":{"Primary":{
                    "user_message_id":primary,"turn_nonce":"turn","generation":91,"origin":{"id":17}
                }}});
                owner.reserve(attempt, PreparedPayload {
                    frame: item.text.clone(), digest: hex::encode(Sha256::digest(item.text.as_bytes())),
                    attribution, followers: vec![]
                })?
            };
            Ok((key, item))
        }).await.unwrap();
        (mailbox, key, original)
    }

    pub fn block(root: &Root, channel: u64) -> (Arc<Gate>, Watch) {
        let base = root.1.canonicalize().unwrap();
        let dir = base.join("runtime/native-settlement/claude~p4b");
        let path = dir.join(format!("{channel}.json"));
        block_path(&path)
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

fn stored_interrupt() -> (
    native::Settlement,
    native::Settlement,
    [u64; 2],
    native::Shared,
) {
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
    durable(channel, targeted(plan, execution))
        .unwrap()
        .unwrap();
    let receipt = Receipt {
        source: file.clone(),
        end: range[1],
        ..receipt(1, range[0])
    };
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

fn commit(
    channel: &mut ChannelSettlement,
    id: &AttemptId,
    command: Command,
) -> Result<(), Refusal> {
    durable(channel, on(&id.key, command))?.unwrap();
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
        assert_eq!(
            commit(&mut channel, &id, superseded(range)),
            Err(InvalidOutcome)
        );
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
        assert_eq!(
            channel.provenance(&file, ReceiptKind::User, own),
            Provenance::Unknown
        );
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

fn blocked(store: &mut ChannelStore, records: Vec<HistoryRecord>) {
    let before = store.settlement().committed.clone();
    assert_eq!(
        store.restore_history(store.settlement().epoch(), records),
        Err(Refused(ImportBlocked))
    );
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
    let bind = |channel, ordinal| {
        BindSource(SourceHandle {
            owner: channel,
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
    let state = restored.settlement();
    assert_eq!(
        state.provenance(&source(2), ReceiptKind::User, 20),
        Provenance::Unknown
    );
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
        for cmd in [
            bind(channel, 1),
            claim(1, 20),
            executed(21),
            AckCleanup,
            Retire,
        ] {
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
    let ticket = history.native_ticket(NS, &json!(key)).unwrap();
    let saved = history.native_settlement(NS, &ticket).unwrap();
    assert!(!saved.extra.contains_key("any_key") && !saved.not_sent());
    let mut settlement = open_native(&root, channel);
    let reg = &history.native_classification_registrations().unwrap()[0];
    let mut reserved = HistoryRecord::new(reg, saved);
    reserved.queue = Some((key.clone(), HeadPhase::Reserved));
    let (independent, b, original) = reserve_sources(&root, channel, "independent", &[45]).await;
    let mut forged = reserved.clone();
    forged.followers.push(b.identity.clone());
    let result = settlement.restore_history(EPOCH, vec![forged]);
    settlement.wait_commit().unwrap();
    let mut issued = 0;
    let callback = settlement
        .with_first_key(EPOCH, &independent, &b, &original, |_, _, _| issued += 1)
        .await;
    assert_eq!(issued, 1, "restore={result:?}, first key={callback:?}");
    assert_eq!(result, Err(Refused(ImportBlocked)));
    callback.unwrap();
    let mut records = Vec::new();
    let expected = [
        ("old", HeadPhase::Reserved, "Keyed"),
        ("unknown", HeadPhase::Unknown, "Keyed"),
        ("possible", HeadPhase::MayHaveSent, "Keyed"),
        ("unsent", HeadPhase::Reserved, "NotSent"),
        ("rollback", HeadPhase::Reserved, "Abandoned"),
    ];
    for (nonce, phase, state) in expected {
        let mut registration = (**reg).clone();
        registration.ticket.key["attempt"]["nonce"] = json!(nonce);
        let mut record = from_registration(&registration);
        let attempt: AttemptRef = serde_json::from_value(record.saved.ticket.key.clone()).unwrap();
        record.queue = Some((attempt.clone(), phase));
        if state == "NotSent" {
            record.saved.extra.insert("not_sent".into(), json!(true));
        }
        if state == "Abandoned" {
            record.pre_key_discard = Some(attempt);
        }
        records.push(record);
    }
    for path in [
        "/attempt/nonce",
        "/attempt/target/owner",
        "/identity/queued_generation",
    ] {
        let mut altered = (**reg).clone();
        *altered.ticket.key.pointer_mut(path).unwrap() = match path {
            "/attempt/nonce" => json!(""),
            "/identity/queued_generation" => json!(6),
            _ => json!("different"),
        };
        let other = from_registration(&altered);
        blocked(&mut settlement, vec![reserved.clone(), other]);
    }
    let mut conflict = reserved.clone();
    conflict.queue = Some((key.clone(), HeadPhase::Unknown));
    blocked(&mut settlement, vec![reserved.clone(), conflict]);
    let mut other = key.clone();
    other.attempt.target.owner.push('!');
    let mut wrong = reserved.clone();
    wrong.queue = Some((other.clone(), HeadPhase::Reserved));
    blocked(&mut settlement, vec![wrong]);
    let mut wrong = reserved.clone();
    wrong.pre_key_discard = Some(other);
    blocked(&mut settlement, vec![wrong]);
    for mut invalid in [records[3].clone(), records[4].clone()] {
        invalid.queue.as_mut().unwrap().1 = HeadPhase::MayHaveSent;
        blocked(&mut settlement, vec![invalid]);
    }
    let mut bad_hash = (**reg).clone();
    bad_hash.exact_frame_hash = hex::encode(Sha256::digest(b"different"));
    let changed = HistoryRecord::new(&bad_hash, reserved.saved.clone());
    blocked(&mut settlement, vec![reserved.clone(), changed]);
    bad_hash.exact_frame_hash.pop();
    let changed = HistoryRecord::new(&bad_hash, reserved.saved.clone());
    blocked(&mut settlement, vec![changed]);
    assert_eq!(settlement.restore_history(EPOCH, records), Ok(Some(3)));
    assert_eq!(settlement.wait_commit(), Ok(Some(3)));
    let state = settlement.settlement();
    for (nonce, _, name) in expected {
        let held = &state.committed.attempts[&native_id(nonce)];
        assert_eq!(held.phase.name(), name);
    }
    let held = &state.committed.attempts[&native_id("old")];
    let exact = FrameHash::Sha256(Sha256::digest(item.text.as_bytes()).into());
    assert_eq!(held.phase.frame().unwrap().hash, exact);
    assert!(state.committed.rows.is_empty());
    assert!(!state.input_not_sent(42));
    let path = root.1.join(format!("runtime/queue-{channel}-old.json"));
    mailbox.v2_adopt(path, NS.into()).await.unwrap();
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
    assert_eq!(callbacks, 0, "{result:?}");
    assert_eq!(result, Err(Refused(KeyAlreadyIssued)));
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
    assert_eq!(store.restore_history(EPOCH, records), Ok(Some(1)));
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
        receipt: Receipt {
            end: range[1],
            source: source.clone(),
            ..receipt(1, range[0])
        },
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
    let mut possible = sibling("possible", 42, None);
    let possible_key = serde_json::from_value(possible.saved.ticket.key.clone()).unwrap();
    possible.queue = Some((possible_key, HeadPhase::MayHaveSent));
    let mut unsent = sibling("unsent", 42, None);
    unsent.saved.extra.insert("not_sent".into(), json!(true));
    let owner = sibling("z-owner", 47, Some(member("z", [end + 10, end + 20])));
    let mut cancelled_record = sibling("a", 46, Some(member("a", [end, end + 10])));
    cancelled_record.superseded_by =
        Some((native_id("z-owner"), owner.membership[0].receipt.clone()));
    cancelled_record.saved.outcome = Some(legacy_cancel([end + 10, end + 20]));

    let mut a = sibling("a", 46, Some(member("a", [20, 30])));
    let b = sibling("z-owner", 47, Some(member("z", [30, 40])));
    a.superseded_by = Some((native_id("z-owner"), b.membership[0].receipt.clone()));
    resume_v4(channel, a, b);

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
    assert_eq!(store.restore_history(EPOCH, records.clone()), Ok(Some(1)));
    assert_eq!(store.settlement().committed, State::default());
    assert_eq!(store.wait_commit(), Ok(Some(1)));
    assert_eq!(store.settlement().committed, expected);
    drop(store);
    let mut restored = open_native(&root, channel);
    assert_eq!(restored.restore_history(EPOCH + 1, records), Ok(None));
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

fn resume_v4(channel: u64, mut a: HistoryRecord, b: HistoryRecord) {
    let (_dir, root, _) = owned_root();
    let mut wire = json!(replay_in_new_store(channel, vec![a.clone(), b.clone()]));
    let attempts = wire["attempts"].as_array_mut().unwrap();
    for (pair, name) in attempts.iter_mut().zip(["Barriered", "Receipted"]) {
        pair[1].as_object_mut().unwrap().remove("attribution");
        let phase = &mut pair[1]["phase"][name];
        phase["frame"]["hash"] = json!(17);
        let row = &mut phase["receipts"]["User"];
        row.as_object_mut().unwrap().remove("end").unwrap();
        if let Some(row) = phase.pointer_mut("/barrier/Superseded/NativeReceipt/receipt") {
            row.as_object_mut().unwrap().remove("end").unwrap();
        }
    }
    let dir = root.1.join("runtime/native-settlement/claude~p4b");
    std::fs::create_dir_all(&dir).unwrap();
    let old = serde_json::from_value(wire).unwrap();
    store::write_snapshot(&dir.join(format!("{channel}.json")), NS, channel, 1, &old);
    let mut store = open_native(&root, channel);
    a.saved.outcome = Some(legacy_cancel([30, 40]));
    blocked(&mut store, vec![a.clone()]);
    let mut conflict = b.clone();
    conflict.membership[0].receipt.end -= 1;
    blocked(&mut store, vec![a.clone(), conflict]);
    let batch = vec![a, b];
    let before = store.settlement().committed.clone();
    assert_eq!(store.restore_history(2, batch.clone()), Ok(Some(2)));
    assert_eq!(store.settlement().committed, before);
    assert_eq!(store.wait_commit(), Ok(Some(2)));
    drop(store);
    let mut store = open_native(&root, channel);
    let mut wrong = batch.clone();
    wrong[1].membership[0].receipt.end -= 1;
    blocked(&mut store, wrong);
    assert_eq!(store.restore_history(3, batch), Ok(None));
    let after = &store.settlement().committed;
    assert_eq!(after.rows, before.rows);
    assert_eq!(after.inputs, before.inputs);
    let a = &after.attempts[&native_id("a")];
    assert_eq!(a.phase.outcome(), cancelled([30, 40]));
}

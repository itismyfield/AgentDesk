use crate::config::TestRuntimeRootGuard;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::finish::TurnKey;
use crate::services::chat::finish::active_supply::port;
use crate::services::chat::finish::execution_context::ExecutionContext;
use crate::services::chat::marks::TurnViewTarget;
use crate::services::provider::CancelToken;
use crate::services::session_host::registry::session_core_rig_tests::FakeCore;
use crate::services::session_host::session_fixture_tests::SessionFixture;
use crate::services::tui_input::human_frame::history::v2::Registry;
use crate::services::tui_input::human_frame::history::v2::native::Disposition;
use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::writer::actor::native_input::{
    EvidencePort, NativePort, ReceiptReply, Snapshot, Terminal,
};
use crate::services::tui_o::writer::input_facts::native::terminal::Tail;
use crate::services::tui_o::writer::input_facts::native::{
    Barrier, Evidence, Idle, Observation, Registration,
};
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use crate::services::tui_prompt_dedupe::binding_events;
use crate::services::turn_orchestrator::native_settlement as settlement;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, Disposition as ResultKind,
};
use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::fs;
use std::fs::File;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

pub fn b2b_shared(pool: Option<sqlx::PgPool>) -> Arc<SharedData> {
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(pool);
    let data = Arc::get_mut(&mut shared).unwrap();
    data.restart.current_generation = 1;
    data.owner_wake = |_, channel| {
        crate::services::chat::queue::cancel_backstop_test_support::record_owner_wake(channel);
    };
    shared
}

pub fn b2b_context(channel: u64, message: u64) -> ExecutionContext {
    let mut turn = ExecutionContext::new(
        ProviderKind::Claude,
        channel,
        7,
        message,
        "한국어 원본 입력".into(),
    );
    turn.tmux_session_name = Some("fixture-pane".into());
    turn
}

pub async fn b2b_active(f: &Fixture, shared: &Arc<SharedData>) -> (TurnKey, Arc<CancelToken>) {
    let episode = f.ticket.owning_episode.as_ref().unwrap();
    let key = TurnKey::new(
        ChannelId::new(f.ticket.channel_id),
        episode.user_message_id,
        episode.generation,
    )
    .with_episode_nonce(Some(&episode.turn_nonce));
    let actor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        episode.turn_nonce.clone(),
    )));
    shared
        .mailbox(key.channel_id)
        .restore_active_turn(
            actor.clone(),
            crate::domain::ids::UserId::new(7),
            crate::domain::ids::MessageId::new(key.user_msg_id),
        )
        .await;
    shared
        .restart
        .global_active
        .store(1, std::sync::atomic::Ordering::SeqCst);
    (key, actor)
}

pub struct SupplyBindings {
    pub events: std::sync::Mutex<Vec<crate::services::tui_o::writer::binding::BindingEvent>>,
    pub notice: tokio::sync::watch::Sender<u64>,
}

impl crate::services::tui_o::writer::binding::BindingEvents for SupplyBindings {
    fn binding_events_since(
        &self,
        channel: u64,
        after: u64,
    ) -> Result<Vec<crate::services::tui_o::writer::binding::BindingEvent>, String> {
        Ok(self
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.channel_id == channel && e.seq > after)
            .cloned()
            .collect())
    }
    fn subscribe(&self, _: u64) -> tokio::sync::watch::Receiver<u64> {
        self.notice.subscribe()
    }
}

pub type SupplyWriter<P = crate::services::tui_o::writer::host::test_io::Posts> =
    crate::services::tui_o::writer::deliver::ChannelWriter<
        P,
        crate::services::tui_o::writer::host::test_io::AnyLease,
        crate::services::tui_o::writer::host::test_io::Alarms,
    >;

pub struct SupplyCapture {
    pub writer: SupplyWriter,
    pub sources: crate::services::tui_o::writer::rotation::Sources<SupplyBindings>,
    pub deriver: crate::services::tui_o::writer::pieces::UnitDeriver,
    pub owed: std::collections::VecDeque<crate::services::tui_o::writer::pieces::Derived>,
    pub bindings: Arc<SupplyBindings>,
    pub posts: Arc<crate::services::tui_o::writer::host::test_io::Posts>,
    pub _store: crate::services::tui_o::store::OStore,
}

impl SupplyCapture {
    pub fn new(f: &Fixture, root: &std::path::Path, enabled: bool) -> Self {
        use sha2::Digest;
        Self::resume_at(f, root, enabled, 0, hex::encode(sha2::Sha256::digest(b"")))
    }
    pub fn resume_at(
        f: &Fixture,
        root: &std::path::Path,
        enabled: bool,
        through: u64,
        prefix_hash: String,
    ) -> Self {
        let dev = f.ticket.source.as_ref().unwrap().file[0];
        Self::resume_at_dev(f, root, enabled, (through, prefix_hash), dev)
    }
    pub fn resume_at_dev(
        f: &Fixture,
        root: &std::path::Path,
        enabled: bool,
        (through, prefix_hash): (u64, String),
        dev: u64,
    ) -> Self {
        let target = &f.ticket.source.as_ref().unwrap().target;
        Self::resume_at_scope(
            &f.ticket,
            root,
            enabled,
            (through, prefix_hash),
            dev,
            (
                target["owner"].as_str().unwrap(),
                target["execution_nonce"].as_str().unwrap(),
            ),
            |event| vec![event],
        )
    }
    pub fn resume_at_scope(
        ticket: &crate::domain::human_input::native_source::Ticket,
        root: &std::path::Path,
        enabled: bool,
        (through, prefix_hash): (u64, String),
        dev: u64,
        (logical, execution): (&str, &str),
        events: impl FnOnce(
            crate::services::tui_o::writer::binding::BindingEvent,
        ) -> Vec<crate::services::tui_o::writer::binding::BindingEvent>,
    ) -> Self {
        use crate::services::tui_o::{
            store::{InitSource, Initialized, OStore, StoreConfig},
            writer::{
                binding::{
                    BindingCause, BindingEvent, BindingEvidence, BindingRecord, BindingTarget,
                },
                host::test_io::{Alarms, AnyLease, Posts},
            },
        };
        let s = ticket.source.as_ref().unwrap();
        let provider = match s.provider.as_str() {
            "claude" => ShadowProvider::Claude,
            "codex" => ShadowProvider::Codex,
            other => panic!("unsupported native provider {other}"),
        };
        let source = SourceId {
            session_id: s.session_id.clone(),
            path: s.transcript.clone(),
            dev,
            ino: s.file[1],
        };
        let channel = ticket.channel_id;
        let event = BindingEvent {
            seq: 1,
            channel_id: channel,
            provider,
            tmux_session: logical.into(),
            execution_nonce: execution.into(),
            committed_at: chrono::Utc::now(),
            record: BindingRecord::Bound {
                old: None,
                new: BindingTarget::Source(source.clone()),
                cause: BindingCause::Startup,
                parent_hint: None,
                evidence: BindingEvidence {
                    hook_event: "SessionStart".into(),
                    received_at: chrono::Utc::now(),
                    reclaims: false,
                },
            },
        };
        let events = events(event);
        let seq = events.last().map_or(0, |event| event.seq);
        let bindings = Arc::new(SupplyBindings {
            events: std::sync::Mutex::new(events),
            notice: tokio::sync::watch::channel(seq).0,
        });
        std::fs::create_dir_all(root).unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root)
            .unwrap()
            .unwrap();
        let era = store
            .begin_fixture_era(&[channel], chrono::Utc::now(), |channel| {
                Ok(Initialized {
                    initial_binding_seq: None,
                    channel,
                    sources: vec![InitSource {
                        source_id: source.clone(),
                        delivery_start: through,
                        prefix_hash: prefix_hash.clone(),
                    }],
                    initial_anchor: 100,
                    build_digest: "native-supply".into(),
                    at: chrono::Utc::now(),
                    policy_parent: None,
                })
            })
            .unwrap();
        let gate = Arc::new(crate::services::tui_o::ownership::OwnershipGate::default());
        gate.acquired();
        let posts = Arc::new(Posts::default());
        let writer = SupplyWriter::new(
            store.open_channel(&era, channel).unwrap().unwrap(),
            gate,
            posts.clone(),
            AnyLease,
            Alarms::default(),
        );
        let mut rig = Self {
            writer,
            sources: crate::services::tui_o::writer::rotation::Sources::new(
                channel,
                provider,
                bindings.clone(),
            )
            .with_native_inputs(enabled),
            deriver: crate::services::tui_o::writer::pieces::UnitDeriver::new(channel, provider),
            owed: Default::default(),
            bindings,
            posts,
            _store: store,
        };
        rig.sources
            .resume(&mut rig.writer, &mut rig.deriver, &mut rig.owed)
            .unwrap();
        rig.sources.follow(&mut rig.writer).unwrap();
        rig.sources
            .capture(&mut rig.writer, &mut rig.deriver, &mut rig.owed)
            .unwrap();
        rig
    }
    pub async fn poll(&mut self, shared: &Arc<SharedData>) {
        self.sources.follow(&mut self.writer).unwrap();
        self.sources
            .capture(&mut self.writer, &mut self.deriver, &mut self.owed)
            .unwrap();
        self.sources.tend(&mut self.writer).unwrap();
        let port = crate::services::chat::finish::active_supply::port(
            self.writer.channel(),
            shared.clone(),
            self.bindings.clone(),
        );
        self.sources.offer_native(&port).await;
    }
}

pub const CLOSE: &str = r#"{"type":"system","subtype":"turn_duration"}"#;
pub const FRAME: &str = "한국어 원본 입력";

pub fn file_id(path: &Path) -> [u64; 2] {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).unwrap();
    [meta.dev(), meta.ino()]
}

pub async fn bound_fixture(
    shared: &Arc<SharedData>,
    dir: &Path,
    channel: u64,
) -> (Fixture, R3Attempt, R3Key, TurnKey) {
    bound_fixture_at(shared, dir, channel, 1).await
}

pub async fn bound_fixture_at(
    shared: &Arc<SharedData>,
    dir: &Path,
    channel: u64,
    binding_seq: u64,
) -> (Fixture, R3Attempt, R3Key, TurnKey) {
    let transcript = dir.join(format!("correlated-{channel}.jsonl"));
    let rows = [
        json!({"type":"user", "uuid":"own", "sessionId":"native", "message":{"content":FRAME}}),
        json!({"type":"assistant", "uuid":"answer", "sessionId":"native", "apiBlockIndex":0,
            "message":{"id":"answer", "role":"assistant", "stop_reason":"end_turn",
                "content":[{"type":"text", "text":"fixture reply"}]}}),
        json!({"type":"system", "subtype":"turn_duration"}),
    ];
    std::fs::write(
        &transcript,
        rows.iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let source = R3Source {
        file: file_id(&transcript),
        origin: R3Source::origin(
            json!({"host":"herdr_core","root":dir,"owner":"fixture-pane","execution_nonce":"incarnation-1"}),
            "claude".into(),
            "native".into(),
            transcript,
        ),
        offset: 0,
        binding_watermark: None,
    };
    bound_session_name(shared, channel, &source.target.value()).await;
    let (id, key) = r3_reserve(shared, channel, "independent-native", &source, true, true).await;
    r3_owners(shared)
        .bind_source(channel, &id, source, binding_seq)
        .await
        .unwrap();
    let ticket = r3_channel(shared, channel)
        .await
        .lock()
        .await
        .native_ticket(&id)
        .unwrap();
    let fixture = Fixture {
        history: Registry::at(dir.join("frames.json")),
        ticket,
        input: Value::Null,
    };
    let (turn, _) = b2b_active(&fixture, shared).await;
    (fixture, id, key, turn)
}

pub async fn publish(capture: &mut SupplyCapture) -> Result<(), String> {
    use crate::services::tui_o::{
        shadow::UnitKind, store::ledger::PieceOutcome, writer::deliver::Step,
    };
    while let Some(piece) = capture.owed.pop_front() {
        if capture.writer.deliver(&piece).await != Step::Done {
            return Err("native output did not complete".into());
        }
    }
    let ledger = capture.writer.store().ledger();
    let posted = (0..ledger.next_serial())
        .filter_map(|serial| ledger.piece(serial))
        .filter(|piece| {
            piece.unit_key.kind == UnitKind::Body
                && matches!(piece.outcome, Some(PieceOutcome::Posted(_)))
        })
        .count();
    if posted != 1 {
        return Err(format!("native output posted {posted} times"));
    }
    Ok(())
}

pub async fn completed(pool: &sqlx::PgPool, turn: &TurnKey) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM turns WHERE turn_id=$1 AND terminal_outcome='completed')",
    )
    .bind(crate::db::turns::discord_turn_id(
        turn.channel_id.get(),
        turn.user_msg_id,
    ))
    .fetch_one(pool)
    .await
    .unwrap()
}

pub type R3Source = crate::domain::human_input::native_source::Source;
pub type R3Attempt = crate::services::turn_orchestrator::native_settlement::AttemptId;
pub type R3Key = crate::services::turn_orchestrator::queued_head::v2_types::AttemptRef;

pub fn r3_boot(
    runtime: &Path,
    singleton: &crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
    pool: &sqlx::PgPool,
    generation: u64,
) -> Arc<SharedData> {
    r3_shared(runtime, singleton, Some(pool.clone()), generation)
}

pub fn r3_shared(
    runtime: &Path,
    singleton: &crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
    pool: Option<sqlx::PgPool>,
    generation: u64,
) -> Arc<SharedData> {
    use crate::services::chat::shared_state::ChannelOwners;
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
    let mut shared = b2b_shared(pool);
    let data = Arc::get_mut(&mut shared).unwrap();
    let namespace = format!("claude/{}", data.token_hash);
    let root = ActivationRoot::activate(singleton, runtime, &namespace).unwrap();
    data.restart.current_generation = generation;
    assert!(
        data.restart
            .native_channel_owners
            .set(ChannelOwners::new(root).unwrap())
            .is_ok()
    );
    shared
}

pub fn r3_owners(shared: &SharedData) -> &crate::services::chat::shared_state::ChannelOwners {
    shared.restart.native_channel_owners.get().unwrap()
}

pub async fn r3_channel(
    shared: &SharedData,
    channel: u64,
) -> Arc<crate::services::chat::native_owners::ChannelOwner> {
    r3_owners(shared).channel(channel).await.unwrap()
}

pub async fn r3_reserve(
    shared: &Arc<SharedData>,
    channel: u64,
    nonce: &str,
    source: &R3Source,
    primary: bool,
    enqueue: bool,
) -> (R3Attempt, R3Key) {
    r3_reserve_at(
        shared,
        channel,
        (
            channel + 1,
            FRAME,
            r3_context(channel, channel + 1, FRAME, source),
        ),
        nonce,
        source,
        primary,
        enqueue,
    )
    .await
}

pub fn r3_context(
    channel: u64,
    message: u64,
    text: &str,
    source: &R3Source,
) -> Option<serde_json::Value> {
    let mut turn = b2b_context(channel, message);
    turn.user_text = text.into();
    turn.tmux_session_name = source.target["owner"].as_str().map(str::to_owned);
    Some(turn.stored())
}

pub async fn r3_reserve_at(
    shared: &Arc<SharedData>,
    channel: u64,
    (message, text, context): (u64, &str, Option<serde_json::Value>),
    nonce: &str,
    source: &R3Source,
    primary: bool,
    enqueue: bool,
) -> (R3Attempt, R3Key) {
    let input = (&[message][..], text, context);
    r3_reserve_merged(shared, channel, input, nonce, source, primary, enqueue).await
}

pub async fn r3_reserve_merged(
    shared: &Arc<SharedData>,
    channel: u64,
    (originals, text, context): (&[u64], &str, Option<serde_json::Value>),
    nonce: &str,
    source: &R3Source,
    primary: bool,
    enqueue: bool,
) -> (R3Attempt, R3Key) {
    let message = originals[0];
    use crate::services::tui_input::human_frame::history::v2::native::{Episode, Intent};
    use crate::services::turn_orchestrator::{
        PendingQueueItem, queued_head::v2_types::PreparedPayload,
    };
    use sha2::{Digest, Sha256};
    let item: PendingQueueItem = serde_json::from_value(json!({
        "author_id": 7, "message_id": message, "channel_id": channel,
        "source_message_ids": originals, "text": text, "queued_generation": 1
    }))
    .unwrap();
    let attempt = serde_json::from_value(json!({
        "nonce": nonce, "provider": source.provider, "target": source.target,
        "source": {"kind": "existing", "session_id": source.session_id,
            "transcript": source.transcript, "file": source.file, "offset": source.offset}
    }))
    .unwrap();
    let intent = if primary {
        Intent::Primary(Episode {
            user_message_id: message,
            generation: shared.restart.current_generation,
            turn_nonce: format!("episode-{channel}"),
            extra: context
                .into_iter()
                .map(|context| ("execution".to_owned(), context))
                .collect(),
        })
    } else {
        Intent::Follower
    };
    let mailbox = shared.mailbox(ChannelId::new(channel));
    let persistence = crate::services::chat::queue_dispatch::persistence_context(
        shared,
        &shared.provider,
        ChannelId::new(channel),
    );
    mailbox
        .v2_ensure_channel(&persistence, ChannelId::new(channel))
        .await
        .unwrap();
    let original = if enqueue {
        item.clone()
    } else {
        let queued = mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items[0].clone()))
            .await
            .unwrap();
        assert_eq!(queued.message_id, message);
        assert_eq!(queued.text, text);
        queued
    };
    let frame = text.to_owned();
    let key = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            if enqueue {
                assert!(owner.enqueue(&item)?);
            }
            owner.reserve(
                attempt,
                PreparedPayload {
                    digest: hex::encode(Sha256::digest(frame.as_bytes())),
                    frame,
                    attribution: intent.attribution(&[]),
                    followers: Vec::new(),
                },
            )
        })
        .await
        .unwrap();
    let owner = r3_channel(shared, channel).await;
    let (id, permit) = owner
        .lock()
        .await
        .prepare_first_key(&mailbox, &key, &original, 10_000)
        .await
        .unwrap();
    drop(permit.consume(&key).unwrap());
    (id, key)
}

pub async fn r3_authorized(shared: &Arc<SharedData>, channel: u64, id: &R3Attempt, key: &R3Key) {
    let mailbox = shared.mailbox(ChannelId::new(channel));
    let key = key.clone();
    mailbox
        .v2_request(move |slot| {
            slot.as_mut()
                .unwrap()
                .approve_native_first_key(&key, &|| 10_000)
        })
        .await
        .unwrap();
    let owner = r3_channel(shared, channel).await;
    let mut state = owner.lock().await;
    state.authorize_first_key(id).await.unwrap();
}

pub async fn r3_keyed(shared: &Arc<SharedData>, channel: u64, id: &R3Attempt, key: &R3Key) {
    r3_authorized(shared, channel, id, key).await;
    let mailbox = shared.mailbox(ChannelId::new(channel));
    let owner = r3_channel(shared, channel).await;
    let state = owner.lock().await;
    state.retain_native_custody(&mailbox, id).await.unwrap();
}

pub async fn stop_shared(shared: Arc<SharedData>) {
    let running = Arc::downgrade(&shared);
    drop(shared);
    let ended = async {
        while running.strong_count() > 0 {
            tokio::task::yield_now().await;
        }
    };
    await_within(ended, WAIT_CAP).await;
}

pub async fn queued_view(
    shared: &Arc<SharedData>,
    channel: u64,
    message: u64,
    generation: u64,
) -> TurnViewTarget {
    let target =
        TurnViewTarget::intake_user_message(ChannelId::new(channel), MessageId::new(message));
    assert!(
        crate::services::chat::marks::note_intake_queue_marker_added(
            shared,
            target.channel_id,
            target.message_id,
            generation,
            '📬',
            "fixture",
        )
        .await
    );
    assert!(
        shared
            .turn_view_reconciler
            .ops()
            .iter()
            .any(|op| { op.target == target && op.emoji == '📬' && op.add })
    );
    target
}

pub struct CompletionFixture {
    pub _runtime: TestRuntimeRootGuard,
    pub db: TestPostgresDb,
    pub pool: PgPool,
    pub root: PathBuf,
    pub singleton: crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
}

impl CompletionFixture {
    pub async fn new() -> Self {
        let runtime = TestRuntimeRootGuard::new();
        Self::in_runtime(runtime).await
    }

    pub async fn in_runtime(runtime: TestRuntimeRootGuard) -> Self {
        let root = runtime.path().canonicalize().unwrap();
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let root = root.join("runtime");
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        Self {
            _runtime: runtime,
            db,
            pool,
            root,
            singleton,
        }
    }

    pub fn shared(&self, generation: u64) -> Arc<SharedData> {
        r3_boot(
            self.root.parent().unwrap(),
            &self.singleton,
            &self.pool,
            generation,
        )
    }

    pub async fn primary(
        &self,
        shared: &Arc<SharedData>,
        channel: u64,
        fill: impl FnOnce(&mut ExecutionContext),
    ) -> (
        Fixture,
        crate::services::turn_orchestrator::native_settlement::AttemptId,
        EffectOwner,
        ExecutionContext,
    ) {
        let target = json!({"host":"herdr_core","owner":"fixture-pane","root":self.root,"execution_nonce":"incarnation-1"});
        let mut run = b2b_context(channel, channel + 1);
        fill(&mut run);
        let (fixture, id, owner) = effect_fixture_with_context(
            shared,
            &self.root.join(format!("completion-{channel}.json")),
            channel,
            run.user_msg_id,
            true,
            target,
            Some(run.stored()),
        )
        .await;
        b2b_active(&fixture, shared).await;
        (fixture, id, owner, run)
    }

    pub async fn commit(
        &self,
        owner: &EffectOwner,
        id: &crate::services::turn_orchestrator::native_settlement::AttemptId,
        input: &Fixture,
        body: Option<&str>,
    ) {
        commit_fixture_effect(&self.pool, owner, id, input, body, Disposition::Executed).await;
    }

    pub async fn close(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

pub fn proof_in(
    f: &Fixture,
    namespace: &str,
    body: Option<&str>,
    disposition: Disposition,
) -> Evidence {
    let assistant = |id: &str, text: &str| {
        format!(
            "{}\n",
            json!({"type":"assistant","uuid":id,"sessionId":"native",
            "message":{"id":id,"role":"assistant","content":[{"type":"text","text":text}]}})
        )
    };
    let opening = format!(
        "{}\n",
        json!({"type":"user","uuid":"own","sessionId":"native",
        "message":{"content":"한국어 원본 입력"}})
    );
    let opening_end = opening.len() as u64;
    let earlier = body.map_or(String::new(), |_| assistant("earlier", "earlier answer"));
    let start = opening_end + earlier.len() as u64;
    let mut text = opening + &earlier;
    if let Some(body) = body {
        text += &assistant("answer", body);
        text += &format!(
            "{}\n",
            json!({"type":"user","uuid":"follower","sessionId":"native",
            "message":{"content":"follower prompt"}})
        );
        text += &assistant("continuation", "continued answer");
    }
    let closer_start = text.len() as u64;
    text += &format!(
        "{}\n",
        json!({"type":"system","subtype":"turn_duration","sessionId":"native"})
    );
    let end = text.len() as u64;
    std::fs::write(&f.ticket.source.as_ref().unwrap().transcript, text).unwrap();
    Evidence::completed_for_test(
        namespace.into(),
        f.ticket.clone(),
        start,
        (opening_end, closer_start, end),
        "own".into(),
        disposition,
    )
}

pub fn turn(run: &ExecutionContext) -> String {
    format!("discord:{}:{}", run.channel_id, run.user_msg_id)
}

pub async fn transcript(pool: &PgPool, turn_id: &str) -> Option<(String, bool)> {
    sqlx::query_as(
        "SELECT assistant_message, channel_context FROM session_transcripts WHERE turn_id = $1",
    )
    .bind(turn_id)
    .fetch_optional(pool)
    .await
    .unwrap()
}

pub fn answer(id: &str, text: &str) -> Value {
    json!({
        "type":"assistant", "uuid":id, "sessionId":"native", "apiBlockIndex":0,
        "message":{"id":id, "role":"assistant", "stop_reason":"end_turn",
                   "content":[{"type":"text", "text":text}]}
    })
}

pub fn user(id: &str, text: &str) -> Value {
    json!({"type":"user", "uuid":id, "sessionId":"native", "message":{"content":text}})
}

pub fn refusal(target: &str) -> Value {
    json!({"type":"system", "subtype":"model_refusal_no_fallback", "uuid":format!("{target}-stop"),
        "sessionId":"native", "isSidechain":false, "content":"", "refusedUserMessageUuid":target})
}

pub fn command(text: &str) -> Value {
    json!({"type":"attachment", "uuid":"own-command", "sessionId":"native", "attachment":{
        "type":"queued_command", "prompt":text, "commandMode":"prompt", "origin":{"kind":"human"}
    }})
}

pub fn slot_rows(transcript: &mut File) {
    for row in [
        json!({"type":"queue-operation", "operation":"enqueue", "sessionId":"native"}),
        json!({"type":"queue-operation", "operation":"dequeue", "sessionId":"native"}),
        user("slot-turn", "slot turn"),
    ] {
        writeln!(transcript, "{row}").unwrap();
    }
}

pub fn absorption_before_close(transcript: &mut File, text: &str) {
    absorbed_command(transcript, text);
    writeln!(
        transcript,
        "{}",
        answer("own-answer", "the absorbed answer")
    )
    .unwrap();
}

pub fn absorbed_command(transcript: &mut File, text: &str) {
    for row in [
        json!({"type":"queue-operation", "operation":"enqueue", "sessionId":"native", "content":text}),
        json!({"type":"queue-operation", "operation":"remove", "sessionId":"native", "content":text,
            "reason":"absorbed_mid_turn"}),
        command(text),
    ] {
        writeln!(transcript, "{row}").unwrap();
    }
}

pub fn absorption_rows(transcript: &mut File, text: &str) {
    absorption_before_close(transcript, text);
    writeln!(transcript, "{CLOSE}").unwrap();
}

pub fn pasted_frame() -> String {
    format!("<pasted_content id=\"abcd\">\n{FRAME}\n</pasted_content id=\"abcd\">")
}

pub async fn native_poll(capture: &mut SupplyCapture, shared: &Arc<SharedData>) {
    let port = port(
        capture.writer.channel(),
        shared.clone(),
        capture.bindings.clone(),
    );
    capture.sources.follow(&mut capture.writer).unwrap();
    capture
        .sources
        .capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed)
        .unwrap();
    capture.sources.tend(&mut capture.writer).unwrap();
    capture.sources.offer_native(&port).await;
}

pub async fn active_owner(shared: &SharedData, channel: u64) -> EffectOwner {
    shared
        .restart
        .native_channel_owners
        .get()
        .unwrap()
        .existing(channel)
        .await
        .unwrap()
        .unwrap()
}

pub async fn retired(owner: &EffectOwner, id: &AttemptId, expected: ResultKind) {
    let store = owner.lock().await;
    assert!(matches!(
        store.settlement().attempt(id).unwrap().phase,
        AttemptPhase::Retired { disposition, .. } if disposition == expected
    ));
    assert_eq!(
        store
            .settlement()
            .pending_effects()
            .filter(|(key, _)| *key == id)
            .count(),
        0
    );
}

pub async fn owned_receipts(owner: &EffectOwner, id: &AttemptId) -> Vec<String> {
    owner
        .lock()
        .await
        .native_evidence_registrations()
        .iter()
        .find(|registration| {
            registration.namespace == id.namespace
                && registration.ticket.key.nonce() == Some(id.key.as_str())
        })
        .unwrap()
        .receipts
        .clone()
}

pub async fn receipt_target(shared: &SharedData, root: &Path, channel: u64) -> Value {
    let target = target(root, "fixture-pane", "incarnation-1");
    bound_session_name(shared, channel, &target).await;
    target
}

pub fn target(root: &Path, logical: &str, execution: &str) -> Value {
    json!({"host":"herdr_core", "root":root, "owner":logical, "execution_nonce":execution})
}

pub fn primary_rows(f: &Fixture, close: bool) -> File {
    let mut transcript = File::create(&f.ticket.source.as_ref().unwrap().transcript).unwrap();
    let mut reply = answer("answer", "the native answer");
    reply["message"]["usage"] = json!({"input_tokens":7, "cache_creation_input_tokens":11,
        "cache_read_input_tokens":13, "output_tokens":42});
    writeln!(transcript, "{}\n{reply}", user("own", FRAME)).unwrap();
    if close {
        writeln!(transcript, "{CLOSE}").unwrap();
    }
    transcript
}

pub async fn receipts(pool: &sqlx::PgPool, turn: TurnKey) -> Vec<(Vec<String>, Option<String>)> {
    sqlx::query_as("SELECT consumed_origin_ids, terminal_outcome FROM turns WHERE turn_id = $1")
        .bind(crate::db::turns::discord_turn_id(
            turn.channel_id.get(),
            turn.user_msg_id,
        ))
        .fetch_all(pool)
        .await
        .unwrap()
}

pub async fn registered_primary(
    shared: &Arc<SharedData>,
    root: &Path,
    channel: u64,
    origin: &str,
) -> (Fixture, AttemptId, EffectOwner) {
    let message = channel + 1;
    let mut run = b2b_context(channel, message);
    run.input_origin_ids = vec![origin.into()];
    effect_fixture_with_context(
        shared,
        &root.join(format!("runtime/registered-{channel}.json")),
        channel,
        message,
        true,
        receipt_target(shared, root, channel).await,
        Some(run.stored()),
    )
    .await
}

pub async fn reserve_receipt(
    shared: &Arc<SharedData>,
    channel: u64,
    message: u64,
    source: &crate::domain::human_input::native_source::Source,
    frame: &str,
    primary: bool,
) -> (
    AttemptId,
    crate::services::turn_orchestrator::queued_head::v2_types::AttemptRef,
) {
    let (id, key) = r3_reserve_at(
        shared,
        channel,
        (message, frame, r3_context(channel, message, frame, source)),
        &format!("receipt-attempt-{message}"),
        source,
        primary,
        true,
    )
    .await;
    let owners = shared.restart.native_channel_owners.get().unwrap();
    owners
        .bind_source(channel, &id, source.clone(), 1)
        .await
        .unwrap();
    (id, key)
}

pub async fn receipt_fixture(owner: &EffectOwner, id: &AttemptId, path: &Path) -> Fixture {
    Fixture {
        history: crate::services::tui_input::human_frame::history::v2::Registry::at(
            path.to_path_buf(),
        ),
        ticket: owner.lock().await.native_ticket(id).unwrap(),
        input: Value::Null,
    }
}

pub async fn receipt_boot(
    pool: &sqlx::PgPool,
    root: &Path,
    provider: ProviderKind,
    generation: u64,
    channel: u64,
) -> Arc<SharedData> {
    let mut shared = b2b_shared(Some(pool.clone()));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = provider.clone();
    data.restart.current_generation = generation;
    shared.settings.write().await.provider = provider.clone();
    crate::services::chat::finish::native_prepare::fixtures::activate(&shared, root);
    crate::services::chat::host_defer_gate::tests::map_channel(
        &shared,
        ChannelId::new(channel),
        provider.as_str(),
    )
    .await;
    shared
}

pub fn codex_prompt(file: &mut File, session: &str, started: i64) -> u64 {
    for row in [
        json!({"type":"session_meta","payload":{"id":session}}),
        json!({"type":"event_msg","timestamp":chrono::DateTime::from_timestamp_millis(started).unwrap(),
            "payload":{"type":"task_started","turn_id":"one"}}),
        json!({"type":"turn_context","payload":{"turn_id":"one","model":"gpt-native"}}),
    ] {
        writeln!(file, "{row}").unwrap();
    }
    let start = file.metadata().unwrap().len();
    let prompt = json!({"type":"response_item","payload":{"type":"message","role":"user",
        "internal_chat_message_metadata_passthrough":{"turn_id":"one"},
        "content":[{"type":"input_text","text":FRAME}]}});
    writeln!(file, "{prompt}").unwrap();
    start
}

pub fn codex_event(kind: &str, turn: &str) -> Value {
    json!({"type":"event_msg","payload":{"type":kind,"turn_id":turn}})
}

pub fn start_codex_turn(file: &mut File, session: &str, turn: &str) {
    if file.metadata().unwrap().len() == 0 {
        let meta = json!({"type":"session_meta","payload":{"id":session}});
        writeln!(file, "{meta}").unwrap();
    }
    writeln!(file, "{}", codex_event("task_started", turn)).unwrap();
}

pub fn codex_input(turn: &str, text: &str) -> [Value; 2] {
    [
        json!({"type":"response_item","payload":{"type":"message","role":"user",
            "content":[{"type":"input_text","text":text}],
            "internal_chat_message_metadata_passthrough":{"turn_id":turn}}}),
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":turn,
            "item":{"type":"UserMessage","id":format!("item-{turn}"),"client_id":"client",
                "content":[{"type":"text","text":text}]}}}),
    ]
}

pub fn codex_reply(turn: &str, text: &str, phase: &str) -> [Value; 2] {
    let id = format!("msg-{text}");
    [
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":turn,
            "item":{"type":"AgentMessage","id":id,"phase":phase,
                "content":[{"type":"Text","text":text}]}}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","id":id,
            "phase":phase,"content":[{"type":"output_text","text":text}],
            "internal_chat_message_metadata_passthrough":{"turn_id":turn}}}),
    ]
}

pub async fn stop_before_receipt(
    shared: &Arc<SharedData>,
    first: &Fixture,
    owner: &EffectOwner,
    id: &AttemptId,
    stop: crate::services::turn_orchestrator::native_settlement::NativeControlResult,
) -> TurnKey {
    use crate::services::turn_orchestrator::native_settlement::NativeControlKind::Stop;
    let (old, _) = b2b_active(first, shared).await;
    let snapshot = shared.mailbox(old.channel_id).snapshot().await;
    assert!(snapshot.holds_input() && owned_receipts(owner, id).await.is_empty());
    {
        let mut store = owner.lock().await;
        let fence = store.settlement().control_fence(id).unwrap();
        let request = store
            .settlement()
            .request_native_control(fence.clone(), &snapshot, Stop)
            .unwrap();
        store.commit_native_control(request).await.unwrap();
        let permit = store.claim_native_control(&fence, &snapshot).await.unwrap();
        permit
            .authorize(store.settlement(), &fence, &snapshot)
            .unwrap();
        let sent = permit.confirm(stop);
        store.commit_native_control(sent).await.unwrap();
    }
    old
}

pub fn busy_rows(file: &mut File, codex: bool, n: u64, body: &str) {
    if codex {
        let row = json!({"type":"response_item","payload":{"type":"message","role":"user",
            "internal_chat_message_metadata_passthrough":{"turn_id":"one"},
            "content":[{"type":"input_text","text":body}]}});
        writeln!(file, "{row}").unwrap();
        if n == 2 {
            let row = json!({"type":"response_item","payload":{"type":"reasoning","summary":[]}});
            writeln!(file, "{row}").unwrap();
        }
    } else if n == 2 {
        absorption_before_close(file, body);
    } else if n == 3 {
        let row = json!({"type":"queue-operation","operation":"enqueue","sessionId":"native",
            "content":body});
        writeln!(file, "{row}").unwrap();
        writeln!(file, "{}", answer("original-turn", "still working")).unwrap();
    }
}

pub fn bound_in_log(channel: u64, source: &crate::domain::human_input::native_source::Source) {
    let logical = source.target["owner"].as_str().unwrap();
    let marker = crate::services::session_host::session_temp_path(logical, "spawn_nonce");
    std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, source.target["execution_nonce"].as_str().unwrap()).unwrap();
    binding_events::record_verified(
        &binding_events::Proposal {
            channel_id: channel,
            provider: &source.provider,
            tmux_session: logical,
            session_id: Some(&source.session_id),
            path: source.transcript.to_str().unwrap(),
            replaced: None,
            cause: binding_events::CauseSource::Hook(binding_events::BindingCause::Startup),
            hook: None,
        },
        &SourceId {
            session_id: source.session_id.clone(),
            path: source.transcript.clone(),
            dev: source.file[0],
            ino: source.file[1],
        },
    )
    .unwrap();
}

pub const NONCE: &str = "incarnation-1";

pub async fn bound_session_name(shared: &SharedData, channel: u64, target: &serde_json::Value) {
    use crate::db::dispatched_sessions::hosted_execution::test_support;

    if let Some(pool) = shared.pg_pool.as_ref() {
        let provider = shared.provider.as_str();
        test_support::insert_hosted_target(pool, provider, &shared.token_hash, channel, target)
            .await;
    }
}

pub async fn running_fixture(
    pool: &sqlx::PgPool,
    shared: &SharedData,
    rig: &SessionFixture,
    channel: u64,
    nonce: &str,
    core: Option<&FakeCore>,
) -> (
    serde_json::Value,
    Option<crate::config::session_hosts::ForcedSessionHosts>,
) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLocation, HostedState, test_support,
    };
    use crate::services::session_host::session_fixture_tests::{KEY, NODE, PANE, SESSION};

    let channel = channel.to_string();
    let mut owner = test_support::owner(&channel);
    owner.discord_token_hash.clone_from(&shared.token_hash);
    owner.logical_key = "fixture-pane".into();
    owner.owner_node = NODE.into();
    owner.provider = shared.provider.as_str().into();
    let mut hosted = test_support::record(&owner, nonce, HostedState::Bound);
    hosted.location = Some(HostedLocation {
        host: "herdr_core".into(),
        execution_node: NODE.into(),
        endpoint_config_key: KEY.into(),
        socket_addr: rig.socket().display().to_string(),
        named_session: SESSION.into(),
        pane_id: PANE.into(),
    });
    let mut expected = rig.expected(nonce);
    expected.binding_provider.clone_from(&owner.provider);
    hosted.expected = Some(expected);
    let hosts = core.map(|core| core.take_over(&mut hosted, &[]));
    test_support::insert_session(pool, &hosted).await;
    rig.core.world().sessions[0].live = true;
    let at = hosted.location.unwrap();
    let target = serde_json::json!({
        "host": at.host, "owner": owner.logical_key,
        "root": at.socket_addr, "execution_nonce": nonce,
    });
    (target, hosts)
}

pub fn serve_writer<P: crate::services::tui_o::writer::DiscordPort>(
    channel: u64,
    shared: &Arc<SharedData>,
    provider: ShadowProvider,
    writer: SupplyWriter<P>,
    bindings: Arc<SupplyBindings>,
) -> impl AsyncFnOnce() + use<P> {
    use crate::services::tui_o::{
        turn_mode::TestConfirmation,
        writer::{
            WriterConfig,
            actor::{Owing, native_input::spawn_native},
            host::{OwedView, process_readiness},
        },
    };
    use tokio::sync::watch;
    let turns = TestConfirmation::new(channel);
    let readiness = process_readiness();
    let claim = readiness.claim_for_test(channel);
    let owing = Owing::default();
    readiness.track_owed_for_test(
        channel,
        OwedView {
            published: owing.published.subscribe(),
            demand: owing.demand.clone(),
        },
    );
    let (stop, stopped) = watch::channel(false);
    let port = crate::services::chat::finish::active_supply::port(
        channel,
        shared.clone(),
        bindings.clone(),
    );
    let actor = spawn_native(
        &WriterConfig {
            enabled: true,
            ..Default::default()
        },
        None,
        writer,
        provider,
        bindings,
        (stopped, watch::channel(false).0, owing),
        Some(port),
    )
    .unwrap();
    async move || {
        stop.send_replace(true);
        actor.await.unwrap();
        drop((claim, turns));
    }
}

pub fn assert_interrupted(claude: bool, footer: &str, card: &str) {
    let model = if claude { "Sonnet 4.6" } else { "gpt-6.2-sol" };
    assert!(footer.contains("초 ("), "{footer}");
    assert!(footer.contains(model), "{footer}");
    assert_eq!(footer.contains(" · 사용량 "), claude, "{footer}");
    assert!(card.ends_with('?'), "{card}");
}

pub async fn exit_notices(pool: &sqlx::PgPool, channel: u64) -> Vec<String> {
    sqlx::query_scalar("SELECT content FROM message_outbox WHERE target=$1 ORDER BY id")
        .bind(format!("channel:{channel}"))
        .fetch_all(pool)
        .await
        .unwrap()
}

pub fn exit_provider(
    provider: &str,
    nonce: &str,
    cwd: &Path,
    rig: &SessionFixture,
    core: Option<&FakeCore>,
) {
    let context =
        crate::services::tui_prompt_dedupe::binding_context::context_path(provider, nonce).unwrap();
    fs::create_dir_all(context.parent().unwrap()).unwrap();
    let launch = crate::services::hosted_launch::HostedLaunchCommand {
        cwd: cwd.to_path_buf(),
        command: "bash -c 'exit 37'".into(),
    }
    .with_exit_status(&context);
    let status = std::process::Command::new("bash")
        .arg("-c")
        .arg(launch.command)
        .current_dir(launch.cwd)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(37));
    match core {
        Some(core) => core.world().sessions[0].end(status.code()),
        None => rig.end(),
    }
}

pub struct BindingLogRoot(Option<PathBuf>);

impl BindingLogRoot {
    pub fn enter(root: &Path) -> Self {
        use crate::services::tui_prompt_dedupe::binding_events;
        let previous = Self(binding_events::test_root());
        binding_events::set_test_root(Some(root));
        previous
    }
}

impl Drop for BindingLogRoot {
    fn drop(&mut self) {
        crate::services::tui_prompt_dedupe::binding_events::set_test_root(self.0.as_deref());
    }
}

pub type PortReply<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Default)]
pub struct PollCalls {
    pub terminals: Vec<Terminal>,
    pub offers: Vec<Result<bool, String>>,
    pub proofs: Vec<Evidence>,
    pub receipts: Vec<Result<ReceiptReply, String>>,
}

pub struct PollProbe {
    pub port: Arc<dyn EvidencePort>,
    pub append_after_proof: Mutex<Option<PathBuf>>,
    pub change_interrupt: bool,
    pub calls: Arc<Mutex<PollCalls>>,
}

impl EvidencePort for PollProbe {
    fn snapshot(&self, origin: NoticeOrigin) -> PortReply<'_, Result<Snapshot, String>> {
        self.port.snapshot(origin)
    }

    fn snapshot_since<'a>(
        &'a self,
        origin: NoticeOrigin,
        _known: Option<&'a [u64]>,
    ) -> PortReply<'a, Result<Option<Snapshot>, String>> {
        self.port.snapshot_since(origin, None)
    }

    fn offer(
        &self,
        mut observed: Observation,
        mut current: Observation,
        index: usize,
        origin: NoticeOrigin,
    ) -> PortReply<'_, Result<bool, String>> {
        Box::pin(async move {
            if self.change_interrupt {
                let mut bad = serde_json::to_value(&observed.evidence[index]).unwrap();
                bad["supersedes"]["interrupt_row"] = "other".into();
                let bad: Evidence = serde_json::from_value(bad).unwrap();
                observed.evidence[index] = bad.clone();
                current.evidence[index] = bad;
            }
            let proof = observed.evidence[index].clone();
            let result = self.port.offer(observed, current, index, origin).await;
            let mut calls = self.calls.lock().unwrap();
            calls.offers.push(result.clone());
            calls.proofs.push(proof);
            result
        })
    }

    fn terminal(
        &self,
        observed: Observation,
        ticket: Registration,
        tail: Tail,
        origin: NoticeOrigin,
    ) -> PortReply<'_, Terminal> {
        Box::pin(async move {
            let result = self.port.terminal(observed, ticket, tail, origin).await;
            if result.is_ok()
                && let Some(path) = self.append_after_proof.lock().unwrap().take()
            {
                fs::OpenOptions::new()
                    .append(true)
                    .open(path)
                    .unwrap()
                    .write_all(b" ")
                    .unwrap();
            }
            self.calls.lock().unwrap().terminals.push(result.clone());
            result
        })
    }

    fn receipt(
        &self,
        observed: Observation,
        current: Observation,
        origin: NoticeOrigin,
    ) -> PortReply<'_, Result<ReceiptReply, String>> {
        Box::pin(async move {
            let result = self.port.receipt(observed, current, origin).await;
            self.calls.lock().unwrap().receipts.push(result.clone());
            result
        })
    }

    fn abstain(
        &self,
        observed: Observation,
        current: Observation,
        proofs: (Vec<Barrier>, Vec<Barrier>),
        idle: Option<Idle>,
        origin: NoticeOrigin,
    ) -> PortReply<'_, Result<(), String>> {
        self.port.abstain(observed, current, proofs, idle, origin)
    }

    fn retry(&self) -> PortReply<'_, ()> {
        self.port.retry()
    }
}

pub fn recording_port(
    f: &Fixture,
    shared: &Arc<SharedData>,
    capture: &SupplyCapture,
    append_after_proof: Option<PathBuf>,
    change_interrupt: bool,
) -> (NativePort, Arc<Mutex<PollCalls>>) {
    let port = crate::services::chat::finish::active_supply::port(
        f.ticket.channel_id,
        shared.clone(),
        capture.bindings.clone(),
    );
    let calls = Arc::new(Mutex::new(PollCalls::default()));
    let inner = Arc::new(PollProbe {
        port: port.inner,
        append_after_proof: Mutex::new(append_after_proof),
        change_interrupt,
        calls: calls.clone(),
    });
    (NativePort { inner }, calls)
}

pub type EffectOwner = Arc<crate::services::chat::native_owners::ChannelOwner>;

pub async fn effect_fixture(
    shared: &Arc<SharedData>,
    path: &Path,
    channel: u64,
    primary: bool,
    target: serde_json::Value,
) -> (Fixture, settlement::AttemptId, EffectOwner) {
    effect_fixture_at(shared, path, channel, channel + 1, primary, target).await
}

pub async fn effect_fixture_at(
    shared: &Arc<SharedData>,
    path: &Path,
    channel: u64,
    message: u64,
    primary: bool,
    target: serde_json::Value,
) -> (Fixture, settlement::AttemptId, EffectOwner) {
    effect_fixture_with_context(shared, path, channel, message, primary, target, None).await
}

pub async fn effect_fixture_with_context(
    shared: &Arc<SharedData>,
    path: &Path,
    channel: u64,
    message: u64,
    primary: bool,
    target: serde_json::Value,
    context: Option<serde_json::Value>,
) -> (Fixture, settlement::AttemptId, EffectOwner) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path.with_extension("jsonl"), "").unwrap();
    effect_fixture_on_transcript(shared, path, channel, message, primary, target, context).await
}

pub async fn effect_fixture_on_transcript(
    shared: &Arc<SharedData>,
    path: &Path,
    channel: u64,
    message: u64,
    primary: bool,
    target: serde_json::Value,
    context: Option<serde_json::Value>,
) -> (Fixture, settlement::AttemptId, EffectOwner) {
    let transcript = path.with_extension("jsonl");
    let metadata = transcript.metadata().unwrap();
    let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(&metadata);
    let source = crate::domain::human_input::native_source::Source {
        origin: crate::domain::human_input::native_source::Source::origin(
            target,
            shared.provider.as_str().into(),
            "native".into(),
            transcript,
        ),
        file: [dev, ino],
        offset: metadata.len(),
        binding_watermark: None,
    };
    let (id, key) = r3_reserve_at(
        shared,
        channel,
        (
            message,
            "한국어 원본 입력",
            context.or_else(|| r3_context(channel, message, "한국어 원본 입력", &source)),
        ),
        &format!("effect-{channel}"),
        &source,
        primary,
        true,
    )
    .await;
    let owners = shared.restart.native_channel_owners.get().unwrap();
    owners.bind_source(channel, &id, source, 1).await.unwrap();
    r3_keyed(shared, channel, &id, &key).await;
    let owner = owners.channel(channel).await.unwrap();
    let ticket = owner.lock().await.native_ticket(&id).unwrap();
    let fixture = Fixture {
        history: crate::services::tui_input::human_frame::history::v2::Registry::at(
            path.to_path_buf(),
        ),
        ticket,
        input: serde_json::Value::Null,
    };
    (fixture, id, owner)
}

pub async fn exact_member(
    owner: &EffectOwner,
    attempt: &settlement::AttemptId,
    input: &Fixture,
    end: u64,
    through: u64,
) {
    use sha2::{Digest, Sha256};
    let mut store = owner.lock().await;
    let bound = store
        .settlement()
        .attempt(attempt)
        .unwrap()
        .phase
        .source()
        .unwrap();
    let receipt = settlement::Receipt {
        source: bound.source.clone(),
        generation: bound.generation,
        kind: settlement::ReceiptKind::User,
        row: 0,
        end,
    };
    let frame = hex::encode(Sha256::digest("한국어 원본 입력".as_bytes()));
    assert!(
        store
            .record_exact_receipt(attempt, &input.ticket, receipt, "own", &frame, through)
            .await
            .unwrap()
    );
}

pub async fn effect_owner(shared: &SharedData, channel: u64) -> EffectOwner {
    shared
        .restart
        .native_channel_owners
        .get()
        .unwrap()
        .channel(channel)
        .await
        .unwrap()
}

pub async fn assert_retired(
    owner: &EffectOwner,
    id: &settlement::AttemptId,
    disposition: settlement::Disposition,
) {
    let store = owner.lock().await;
    assert!(matches!(store.settlement().attempt(id).unwrap().phase,
        settlement::AttemptPhase::Retired { disposition: actual, .. } if actual == disposition));
    assert_eq!(store.settlement().pending_effects().count(), 0);
}

pub fn effect_target(root: &Path) -> serde_json::Value {
    serde_json::json!({"host":"herdr_core","owner":"fixture-pane","root":root,"execution_nonce":NONCE})
}

pub async fn commit_fixture_effect(
    pool: &sqlx::PgPool,
    owner: &EffectOwner,
    id: &settlement::AttemptId,
    fixture: &Fixture,
    body: Option<&str>,
    disposition: Disposition,
) {
    use crate::services::chat::finish::native_effects::capture_evidence;
    let evidence = proof_in(fixture, &id.namespace, body, disposition.clone());
    exact_member(
        owner,
        id,
        fixture,
        evidence.membership_range.unwrap().1,
        evidence.range.1,
    )
    .await;
    let revision = if disposition == Disposition::Executed {
        let channel = fixture.ticket.channel_id;
        let message = fixture.ticket.key.primary().unwrap();
        Some(
            crate::db::session_transcripts::capture_native_transcript_revision(
                pool,
                &crate::db::turns::discord_turn_id(channel, message),
                &channel.to_string(),
            )
            .await
            .unwrap(),
        )
    } else {
        None
    };
    let mut state = owner.lock().await;
    let (command, capture) = capture_evidence(
        state.settlement().attempt(id).unwrap(),
        id,
        &evidence,
        revision,
        true,
    )
    .unwrap();
    if body.is_some_and(|body| body.len() > 1024 * 1024) {
        assert!(serde_json::to_vec(&capture).unwrap().len() < 16 * 1024);
    }
    state
        .publish_effect(id.clone(), command, capture)
        .await
        .unwrap();
}

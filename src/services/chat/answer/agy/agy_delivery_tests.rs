use std::cell::{Cell, RefCell};
use std::io;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::plan::{Seal, Terminal};
use super::replay::{Progress, Replay, clear_post_alarm};
use super::*;
use crate::db::session_transcripts::SessionTranscriptEvent;
use crate::domain::message_split::DISCORD_MSG_LIMIT;
use crate::domain::provider_error::FailureCause;
use crate::services::tui_o::alarm::UnconfirmedPost;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::repost::probe::evidence::SECOND_PASS_AFTER;
use crate::services::tui_o::store::agy_delivery::TurnKey;
use crate::services::tui_o::store::agy_delivery::{Attempt, Journal, Stage, State};
use crate::services::tui_o::store::{ChannelStore, StoreError};
use crate::services::tui_o::store::{Initialized, OEra, OStore, StoreConfig, fault};
use crate::services::tui_o::writer::DeliveryLease;
use crate::services::tui_o::writer::confirm::{HISTORY_PAGE, MAX_PAGES};
use crate::test_support::wait::{WAIT_CAP, await_within};
use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};
use uuid::Uuid;

const fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn turn_lease(destination: u64, message: u64) -> TurnLease {
    TurnLease {
        key: TurnKey {
            destination: id(destination),
            id: id(message),
            nonce: Uuid::new_v4(),
        },
        revision: id(1),
    }
}

struct Fixture {
    root: tempfile::TempDir,
    store: OStore,
    era: OEra,
    key: TurnKey,
    lease: TurnLease,
    gate: OwnershipGate,
}

impl Fixture {
    fn new() -> Self {
        Self::for_turn(turn_lease(7, 100))
    }

    fn for_turn(lease: TurnLease) -> Self {
        let key = lease.key;
        let root = tempfile::tempdir().unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root.path())
            .unwrap()
            .unwrap();
        let now = chrono::Utc::now();
        let era = store
            .begin_fixture_era(&[key.destination.get()], now, |channel| {
                Ok(Initialized {
                    initial_binding_seq: None,
                    channel,
                    at: now,
                    sources: vec![],
                    initial_anchor: 0,
                    build_digest: "test".into(),
                    policy_parent: None,
                })
            })
            .unwrap();
        let gate = OwnershipGate::default();
        gate.acquired();
        Self {
            root,
            store,
            era,
            key,
            lease,
            gate,
        }
    }

    fn epoch(&self) -> u64 {
        self.gate.current().epoch().unwrap()
    }

    fn open_store(&self) -> ChannelStore {
        self.store
            .open_channel(&self.era, self.key.destination.get())
            .unwrap()
            .unwrap()
    }

    fn replay<'a>(&'a self, store: &'a mut ChannelStore, plan: &'a Plan) -> Replay<'a> {
        Replay::open(store, &self.gate, self.epoch(), self.lease, plan).unwrap()
    }

    fn plan(&self, body: &str) -> Plan {
        Plan::derive(
            Seal {
                steered: Vec::new(),
                key: self.key,
                last_seq: 8,
                terminal: Terminal::Done {
                    conversation: self.key.nonce,
                    body: body.into(),
                    sha256: hash(body),
                    split_version: 1,
                    posted: 0,
                },
            },
            None,
        )
        .unwrap()
    }

    fn pane_dir(&self) -> PathBuf {
        self.root.path().join("o_store/7/agy-delivery")
    }

    fn recorded_dir(&self) -> PathBuf {
        self.pane_dir().join("antigravity")
    }
}

#[derive(Default)]
pub(crate) struct Wire {
    store: Option<(sqlx::PgPool, &'static str)>,
    answers: Mutex<Vec<(i64, Option<i64>, Option<String>)>>,
    carded: Option<&'static str>,
    titles: Arc<Mutex<Vec<Option<&'static str>>>>,
    attachments: Mutex<Vec<Vec<u8>>>,
    replies: Arc<Mutex<Vec<(String, u64)>>>,
    alarms: Option<crate::services::tui_o::alarm::AlarmRouter>,
    other_bot: AtomicBool,
    pub(super) messages: Arc<Mutex<Vec<Evidence>>>,
    calls: AtomicUsize,
    edits: AtomicUsize,
    history_access_denied: AtomicBool,
    history_failed: AtomicBool,
    pub(crate) fail_next_history: Arc<AtomicBool>,
    history_requests: Mutex<Vec<(u64, Option<NonZeroU64>)>>,
    unavailable: Mutex<Option<(NonZeroU64, bool)>>,
    next: Mutex<Option<Post>>,
    lose_ack_for: Mutex<Option<String>>,
    minted: Mutex<Option<NonZeroU64>>,
    last_issued: AtomicU64,
    after_created: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    blocked: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

impl Wire {
    pub(super) fn for_channel(pool: &sqlx::PgPool, provider: &'static str) -> Self {
        Self {
            store: Some((pool.clone(), provider)),
            ..Self::default()
        }
    }

    fn append_unrelated(&self, channel: u64, count: usize) {
        let mut messages = self.messages.lock().unwrap();
        let start = 1000 + messages.len() as u64;
        messages.extend((start..start + count as u64).map(|message| Evidence {
            id: id(message),
            channel,
            bot: 8,
            content: "unrelated Discord message".into(),
        }));
    }

    fn lose_next(&self) {
        *self.next.lock().unwrap() = Some(Post::Unknown("503".into()));
    }

    fn drop_last(&self) {
        self.messages.lock().unwrap().pop().unwrap();
    }

    fn own(&self, message: u64, content: &str) {
        self.messages.lock().unwrap().push(Evidence {
            id: id(message),
            channel: 7,
            bot: 9,
            content: content.into(),
        });
    }

    pub(crate) fn posts(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

pub(crate) fn contents(wire: &Wire) -> Vec<String> {
    let messages = wire.messages.lock().unwrap();
    messages
        .iter()
        .map(|message| message.content.clone())
        .collect()
}

impl Transport for Wire {
    async fn answer_display(&self, _: u64, turn: Option<(i64, i64)>, text: &str) -> Option<String> {
        turn.zip(self.carded)
            .map(|(_, card)| text.replace(card, ""))
    }

    fn channel_store(&self) -> Option<(&sqlx::PgPool, &str)> {
        self.store
            .as_ref()
            .map(|(pool, provider)| (pool, *provider))
    }

    fn recorded_answer(
        &self,
        _: u64,
        start: i64,
        posted: Option<crate::services::tui_o::writer::PostedAnswer>,
    ) {
        if let Some(posted) = posted {
            self.answers
                .lock()
                .unwrap()
                .push((start, posted.through_ms, posted.after_turn_id));
        }
    }

    fn alarm_router(&self) -> Option<crate::services::tui_o::alarm::AlarmRouter> {
        self.alarms.clone()
    }

    fn bot(&self) -> Option<NonZeroU64> {
        Some(id(9 + u64::from(self.other_bot.load(Ordering::Relaxed))))
    }

    async fn post(&self, channel: u64, piece: &Piece) -> Post {
        self.titles.lock().unwrap().push(piece.title);
        self.calls.fetch_add(1, Ordering::Relaxed);
        if let Some((_, bytes)) = &piece.attachment {
            self.attachments.lock().unwrap().push(bytes.clone());
        }
        if let Some(message) = piece.reply_to {
            let reply = (piece.payload.clone(), message);
            self.replies.lock().unwrap().push(reply);
        }
        let outcome = self.next.lock().unwrap().take();
        if let Some(Post::NotSent(_)) = outcome {
            return outcome.unwrap();
        }
        let message = {
            let mut wire = self.messages.lock().unwrap();
            let message = self.minted.lock().unwrap().take().unwrap_or_else(|| {
                let after_deleted = self.last_issued.load(Ordering::Relaxed) + 1;
                let unused = wire.iter().map(|sent| sent.id.get() + 1);
                id(unused.fold(after_deleted.max(1000 + wire.len() as u64), u64::max))
            });
            self.last_issued.fetch_max(message.get(), Ordering::Relaxed);
            wire.push(Evidence {
                id: message,
                channel,
                bot: 9,
                content: piece.payload.clone(),
            });
            message
        };
        if let Some(notice) = self.after_created.lock().unwrap().take() {
            notice.send(()).unwrap();
        }
        let block = self.blocked.lock().unwrap().take();
        if let Some(block) = block {
            let _ = block.await;
        }
        if self
            .lose_ack_for
            .lock()
            .unwrap()
            .take_if(|text| text == &piece.payload)
            .is_some()
        {
            return Post::Unknown("ack missing".into());
        }
        outcome.unwrap_or(Post::Created(message))
    }

    async fn history_before(
        &self,
        channel: u64,
        before: Option<NonZeroU64>,
    ) -> Result<Vec<Evidence>, String> {
        self.history_requests
            .lock()
            .unwrap()
            .push((channel, before));
        if self.fail_next_history.swap(false, Ordering::SeqCst)
            || self.history_failed.load(Ordering::Relaxed)
        {
            return Err("history read failed".into());
        }
        let messages = self.messages.lock().unwrap();
        let mut newest_first: Vec<&Evidence> = messages.iter().collect();
        newest_first.sort_by_key(|item| std::cmp::Reverse(item.id));
        Ok(newest_first
            .into_iter()
            .filter(|item| item.channel == channel && before.is_none_or(|id| item.id < id))
            .take(HISTORY_PAGE)
            .map(|item| Evidence {
                id: item.id,
                channel: item.channel,
                bot: item.bot,
                content: item.content.trim().to_owned(),
            })
            .collect())
    }

    async fn check_history_access(&self, _channel: u64) -> Result<(), String> {
        if self.history_access_denied.load(Ordering::Relaxed) {
            Err("Discord history access denied".into())
        } else {
            Ok(())
        }
    }
}

impl LiveTransport for Wire {
    async fn activity(&self, channel: u64, id: NonZeroU64) -> Result<Option<Evidence>, String> {
        let unavailable = *self.unavailable.lock().unwrap();
        match unavailable {
            Some((message, true)) if message == id => return std::future::pending().await,
            Some((message, false)) if message == id => return Err("read failed".into()),
            _ => {}
        }
        Ok(self
            .messages
            .lock()
            .unwrap()
            .iter()
            .find(|item| item.channel == channel && item.id == id)
            .map(|item| Evidence {
                id: item.id,
                channel: item.channel,
                bot: item.bot,
                content: item.content.trim().to_owned(),
            }))
    }

    async fn edit_activity(
        &self,
        channel: u64,
        id: NonZeroU64,
        before: &Piece,
        next: &Piece,
    ) -> Post {
        self.edits.fetch_add(1, Ordering::Relaxed);
        let block = self.blocked.lock().unwrap().take();
        if let Some(block) = block {
            let _ = block.await;
        }
        let mut messages = self.messages.lock().unwrap();
        let Some(message) = messages.iter_mut().find(|item| {
            item.channel == channel
                && item.id == id
                && item.bot == 9
                && item.content == before.payload
        }) else {
            return Post::NotSent("mismatch".into());
        };
        let outcome = self
            .next
            .lock()
            .unwrap()
            .take()
            .unwrap_or(Post::Created(id));
        if !matches!(outcome, Post::NotSent(_)) {
            message.content = next.payload.clone();
        }
        outcome
    }
}

pub(crate) struct Delivery;

impl DeliveryLease for Delivery {
    type Held = ();
    fn try_acquire(&self, _channel: u64, _serial: u64) -> Option<()> {
        Some(())
    }
}

pub(crate) struct Settled;

impl Projection for Settled {
    async fn apply(&self, _: TurnLease, _: Effect) -> Result<(), String> {
        Ok(())
    }

    async fn wake_queue(&self, _: TurnLease) -> Result<QueueEvidence, String> {
        Ok(QueueEvidence::CheckedEmpty)
    }
}

#[derive(Default)]
pub(super) struct Effects {
    usage_pool: Option<sqlx::PgPool>,
    delivered_usage: Cell<Option<crate::db::turns::TurnTokenUsage>>,
    delivered_events: RefCell<Vec<crate::db::session_transcripts::SessionTranscriptEvent>>,
    transcript: RefCell<Option<String>>,
    session: Cell<Option<TurnLease>>,
    session_tokens: Cell<Option<u64>>,
    active: Cell<Option<TurnLease>>,
    queued: Cell<bool>,
    defer_queue: Cell<bool>,
    wake_requests: Cell<usize>,
    releases: Cell<usize>,
    claims: Cell<usize>,
    calls: RefCell<Vec<Effect>>,
}

impl Effects {
    fn dispatch_head(&self) {
        if self.active.get().is_none() && self.queued.replace(false) {
            self.claims.set(self.claims.get() + 1);
        }
    }
}

impl Projection for Effects {
    fn usage_pool(&self) -> Option<&sqlx::PgPool> {
        self.usage_pool.as_ref()
    }

    fn confirm_delivery(
        &self,
        _: TurnLease,
        (_, _, source): (Uuid, &[String], Option<&TranscriptSource>),
        outcome: crate::db::turns::TerminalOutcome,
        body: Option<&str>,
        _: (&[u64], [u8; 32]),
        (usage, metadata): (
            Option<crate::db::turns::TurnTokenUsage>,
            super::TranscriptMetadata<'_>,
        ),
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.delivered_usage.set(usage);
        *self.delivered_events.borrow_mut() = source
            .and_then(|_| metadata.events("antigravity", outcome, body))
            .unwrap_or_default();
        *self.transcript.borrow_mut() = body.map(str::to_owned);
        std::future::ready(Ok(()))
    }

    fn apply(
        &self,
        lease: TurnLease,
        effect: Effect,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.calls.borrow_mut().push(effect);
        match effect {
            Effect::SettleSession(_, usage) if self.session.get() == Some(lease) => {
                self.session.set(None);
                self.session_tokens
                    .set(usage.and_then(|usage| usage.context_tokens()));
            }
            Effect::ReleaseLease if self.active.get() == Some(lease) => {
                self.active.set(None);
                self.releases.set(self.releases.get() + 1);
            }
            _ => {}
        }
        std::future::ready(Ok(()))
    }

    fn wake_queue(
        &self,
        _lease: TurnLease,
    ) -> impl Future<Output = Result<QueueEvidence, String>> + Send {
        self.wake_requests.set(self.wake_requests.get() + 1);
        if !self.defer_queue.get() {
            self.dispatch_head();
        }
        std::future::ready(if self.queued.get() {
            Err("queue wake scheduled".into())
        } else if self.claims.get() > 0 {
            Ok(QueueEvidence::DurableHandoff)
        } else {
            Ok(QueueEvidence::CheckedEmpty)
        })
    }
}

#[tokio::test]
async fn empty_recorded_reply_runs_owner_settlement_once_pg() {
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    use crate::services::chat::{
        increment_global_active, input::start::provider_dispatch::OwnerTurn,
        mailbox_try_start_turn, make_shared_data_for_tests_with_storage,
        queue::cancel_backstop_test_support::owner_wakes,
    };
    use crate::services::provider::CancelToken;
    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let channel = ChannelId::new(940_487_400_013_091);
    let message = channel.get() + 1;
    shared
        .mailbox(channel)
        .v2_ensure_channel(&shared.queue_persistence_context(&shared.provider), channel)
        .await
        .unwrap();
    let token = Arc::new(CancelToken::new());
    assert!(
        mailbox_try_start_turn(
            &shared,
            channel,
            token.clone(),
            UserId::new(7),
            MessageId::new(message)
        )
        .await
    );
    increment_global_active(&shared, "empty recorded reply");
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let settlements = || {
        OwnerTurn::drive_results(channel.get())
            .iter()
            .filter(|s| *s == "loop-settled")
            .count()
    };
    let before = settlements();
    let wakes = owner_wakes(channel);
    finish_switch_reply(
        shared.clone(),
        gate,
        message,
        channel.get(),
        token.turn_nonce().unwrap(),
    )
    .await;
    crate::test_support::wait::poll_within(
        async || {
            (settlements() > before)
                .then_some(())
                .ok_or_else(|| "no owner settlement".into())
        },
        std::time::Duration::from_secs(3),
        "empty agy_done",
    )
    .await
    .unwrap();
    assert_eq!(settlements(), before + 1);
    assert_eq!(owner_wakes(channel), wakes + 1);
    pool.close().await;
    db.drop().await;
}

pub(crate) async fn finish_switch_reply(
    shared: Arc<crate::services::chat::SharedData>,
    gate: Arc<OwnershipGate>,
    message: u64,
    channel: u64,
    nonce: &str,
) {
    let mut lease = turn_lease(channel, message);
    lease.key.nonce = nonce.parse().unwrap();
    let fixture = Fixture::for_turn(lease);
    let plan = fixture.plan("completed reply");
    let wire = Wire::default();
    let effects = super::projection::AgyProjection(shared);
    let mut store = fixture.open_store();
    let epoch = gate.current().epoch().unwrap();
    let mut replay = Replay::open(&mut store, &gate, epoch, lease, &plan).unwrap();
    while replay.journal.state().ended != Some(Stage::Queue) {
        assert_eq!(
            replay.advance(&wire, &Delivery, &effects).await.unwrap(),
            Progress::More
        );
    }
    drop(replay);
    drop(store);
    let mut store = fixture.open_store();
    let mut replay = Replay::recover(&mut store, &gate, epoch, &plan).unwrap();
    let reader = gate.clone();
    let ((), observed) = tokio::join!(biased;
        finish(&mut replay, &wire, &effects),
        async { tokio::task::spawn_blocking(move || reader.current().epoch()).await.unwrap() }
    );
    assert_eq!(observed, Some(epoch));
    let posts = wire.posts();
    finish(&mut replay, &wire, &effects).await;
    assert_eq!(wire.posts(), posts);
}

async fn finish(replay: &mut Replay<'_>, wire: &Wire, effects: &impl Projection) {
    for _ in 0..30 {
        match replay.advance(wire, &Delivery, effects).await.unwrap() {
            Progress::More => {}
            Progress::Complete => return,
            other => panic!("unexpected {other:?}"),
        }
    }
    panic!("delivery did not finish");
}

async fn reject_first_receipt(
    fixture: &Fixture,
    replay: &mut Replay<'_>,
    wire: &Wire,
    effects: &Effects,
) {
    let (created, made) = tokio::sync::oneshot::channel();
    let (resume, blocked) = tokio::sync::oneshot::channel();
    *wire.after_created.lock().unwrap() = Some(created);
    *wire.blocked.lock().unwrap() = Some(blocked);
    let (result, _fault) = await_within(
        async {
            tokio::join!(replay.advance(wire, &Delivery, effects), async {
                made.await.unwrap();
                let fault = fault::plant(
                    &fixture.pane_dir(),
                    fault::Step::Write,
                    io::ErrorKind::StorageFull,
                    Some(1),
                );
                resume.send(()).unwrap();
                fault
            })
        },
        WAIT_CAP,
    )
    .await;
    assert!(matches!(result, Err(Error::Store(_))));
    assert_eq!(replay.confirmed_bytes(), 0);
}

#[tokio::test]
async fn journal_reopens_only_the_recorded_delivery_plan() {
    use serde_json::{Value, json};
    use std::fs;

    let fixture = Fixture::new();
    let gate = &fixture.gate;
    let epoch = fixture.epoch();
    let key = TurnKey {
        nonce: "14ba134f-3da8-4e80-81e6-e294c4908d19".parse().unwrap(),
        ..fixture.key
    };
    let lease = TurnLease {
        key,
        ..fixture.lease
    };
    let origin = serde_json::from_value(json!({
        "delivery": 42, "provider": "antigravity", "channel": "7", "executor": "executor",
        "generation": 3, "receipt": 41, "nonce": "episode", "incarnation": "original",
        "binding": {"native": "original"}
    }))
    .unwrap();
    let body = "short answer";
    let plan = Plan::derive(
        Seal {
            steered: Vec::new(),
            key,
            last_seq: 8,
            terminal: Terminal::Done {
                conversation: "41ba1a3e-af8b-4bf8-9046-5d6cce583862".parse().unwrap(),
                body: body.into(),
                sha256: hash(body),
                split_version: 1,
                posted: 0,
            },
        },
        Some(&origin),
    )
    .unwrap();
    let path = fixture.pane_dir().join("100.json");
    let read = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    let restore =
        || Plan::restore(&serde_json::from_slice::<State>(&fs::read(&path).unwrap()).unwrap());
    let wire = Wire::default();
    let effects = Effects::default();
    let mut store = fixture.open_store();
    let mut replay = Replay::open(&mut store, gate, epoch, lease, &plan).unwrap();
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More
    );
    let prepared = read();
    assert_eq!(
        prepared["recorded"]["terminal"]["Done"]["body"], body,
        "missing terminal source before POST"
    );
    assert_eq!(prepared["recorded"]["output_origin"], json!(origin));
    assert_eq!(prepared["version"], 3);
    *wire.next.lock().unwrap() = Some(Post::Unknown("missing ACK".into()));
    assert!(matches!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::UnconfirmedPost(_)
    ));
    drop(replay);
    drop(store);
    let handed = read();
    assert_eq!(handed["version"], 3);
    let restored = restore().unwrap();
    assert_eq!(restored, plan);
    let mut store = fixture.open_store();
    let mut replay = Replay::recover(&mut store, gate, epoch, &restored).unwrap();
    finish(&mut replay, &wire, &effects).await;
    assert_eq!(wire.calls.load(Ordering::Relaxed), 2);
    drop(replay);
    let complete = read();
    assert_eq!(complete["ended"], "Complete");
    assert_eq!(restore().unwrap(), plan);
    let stale = TurnLease {
        revision: id(2),
        ..lease
    };
    assert!(matches!(
        Replay::open(&mut store, gate, epoch, stale, &plan),
        Err(Error::Store(StoreError::Halt(_)))
    ));
    for (snapshot, pointer, replacement) in [
        (&handed, "/attempt", json!("HandedOff")),
        (&handed, "/ended", json!("Footer")),
        (&complete, "/version", json!(2)),
        (&complete, "/recorded", Value::Null),
        (&complete, "/key/nonce", json!(Uuid::new_v4())),
        (&complete, "/key/id", json!(101)),
        (&complete, "/key/destination", json!(8)),
        (&complete, "/recorded/output_origin/generation", json!(4)),
        (
            &complete,
            "/recorded/terminal/Done/body",
            json!("another reply"),
        ),
        (
            &complete,
            "/recorded/terminal/Done/sha256",
            json!(hash("another reply")),
        ),
        (&complete, "/last_seq", json!(9)),
        (&complete, "/recorded/terminal/Done/split_version", json!(2)),
        (&complete, "/fingerprint", json!(hash("other plan"))),
        (&complete, "/receipts", json!([])),
        (&complete, "/footer", Value::Null),
        (&complete, "/attempt", json!("Prepared")),
        (&complete, "/ended", json!("Footer")),
    ] {
        let mut damaged = snapshot.clone();
        *damaged.pointer_mut(pointer).unwrap() = replacement;
        fs::write(&path, serde_json::to_vec(&damaged).unwrap()).unwrap();
        assert!(matches!(restore(), Err(StoreError::Halt(_))), "{pointer}");
        assert!(
            matches!(
                Replay::recover(&mut store, gate, epoch, &plan),
                Err(Error::Store(StoreError::Halt(_)))
            ),
            "{pointer}"
        );
    }
    assert_eq!(plan.body[0].nonce, "agy:d1b1bc77844b20fbd5014");
    assert_eq!(plan.footer.nonce, "agy:263db32850725de60bbcb");
    let wire = Wire::default();
    let effects = Effects::default();
    for (version, mut legacy) in [(2, handed), (1, complete)] {
        legacy.as_object_mut().unwrap().remove("recorded");
        legacy["version"] = json!(version);
        legacy["fingerprint"] = json!([
            238, 195, 187, 242, 162, 62, 219, 228, 168, 98, 1, 233, 138, 123, 95, 24, 211, 224,
            146, 45, 105, 159, 146, 30, 118, 92, 196, 122, 241, 193, 34, 120
        ]);
        let bytes = serde_json::to_vec_pretty(&legacy).unwrap();
        fs::write(&path, &bytes).unwrap();
        assert!(restore().is_err());
        let mut replay = Replay::recover(&mut store, gate, epoch, &plan).unwrap();
        if version == 1 {
            assert_eq!(
                replay.advance(&wire, &Delivery, &effects).await.unwrap(),
                Progress::Complete
            );
        } else {
            assert!(matches!(
                replay.journal.state().attempt,
                Some(Attempt::HandedOffWithHistory { .. })
            ));
        }
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    assert_eq!(wire.calls.load(Ordering::Relaxed), 0);
    assert!(effects.calls.borrow().is_empty());
    assert_eq!(effects.wake_requests.get(), 0);
}

#[tokio::test]
async fn agy_repeated_image_reads_post_once_across_delivery_restart() {
    use crate::services::agy_acp::relay::normalization_tests::repeated_image_reads;
    let _config = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    crate::config_live_reload::install(crate::config::Config::default());
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let gate = &fixture.gate;
    let epoch = fixture.epoch();
    let lease = fixture.lease;
    let execution = Uuid::new_v4();
    let wire = Wire::default();
    let png = b"\x89PNG\r\n\x1a\noriginal";
    let output = repeated_image_reads(png);
    let mut live =
        LiveReplay::reserve_recorded(root, gate, epoch, lease, (execution, &[], None), None)
            .unwrap();
    live.capture(root, &output, None).unwrap();
    drop(live);
    let reopen = || LiveReplay::open_recorded(root, gate, epoch, lease, execution, None).unwrap();
    let mut live = reopen();
    live.drain_all(&wire, &Delivery).await.unwrap();
    drop(live);
    let mut live = reopen();
    live.capture(root, &output, None).unwrap();
    live.drain_all(&wire, &Delivery).await.unwrap();
    let posted = contents(&wire);
    assert_eq!(posted.len(), 2);
    assert!(posted[0].contains("Read ×2") && posted[0].contains('✓'));
    assert!(posted[1].starts_with("-# 🖼️ ") && posted[1].ends_with("/read.png"));
    assert_eq!(*wire.attachments.lock().unwrap(), [png.to_vec()]);
}

#[test]
fn answer_display_restores_both_pieces_and_keeps_the_original_journal_readable() {
    use crate::services::tui_o::store::agy_delivery::survey;
    let fixture = Fixture::new();
    let (root, lease) = (fixture.root.path(), fixture.lease);
    let middle = "A line of regular text.\n".repeat(95);
    let raw = format!("| 항목 | 값 |\n|---|---|\n| 가 | 1 |\n\n{middle}\n- [x] 끝");
    let shown = format!("-# 항목 · 값\n**가**\n1\n\n{middle}\n✅ 끝");
    let seal = || Seal {
        steered: Vec::new(),
        key: lease.key,
        last_seq: 51,
        terminal: Terminal::Done {
            conversation: lease.key.nonce,
            body: raw.clone(),
            sha256: hash(&raw),
            split_version: 1,
            posted: 0,
        },
    };
    let original = Plan::record(seal(), None, Some(DONE_FOOTER.into()), None).unwrap();
    let plan = Plan::record_with_display(seal(), None, Some(DONE_FOOTER.into()), None, Some(shown))
        .unwrap();
    assert_eq!(plan.body.len(), 2);
    for (new, old) in plan.body.iter().zip(&original.body) {
        assert_eq!(new.nonce, old.nonce);
        assert_eq!(new.source, old.source);
        assert_ne!(new.payload, old.payload);
    }
    Journal::live_for(
        root,
        lease,
        (Uuid::new_v4(), &[], None),
        None,
        Some("antigravity"),
    )
    .unwrap()
    .seal(plan.stamp())
    .unwrap();
    let bytes = std::fs::read(fixture.recorded_dir().join("100.json")).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(value["recorded"].get("display").is_none());
    let state: State = serde_json::from_slice(&bytes).unwrap();
    assert!(Plan::restore(&state).unwrap() == original);
    assert!(Plan::restore(&survey(root, 7).unwrap()[0]).unwrap() == plan);
}

#[test]
fn grouped_tool_journal_names_a_version_older_readers_refuse() {
    use crate::services::agy_acp::relay::normalization_tests::repeated_image_reads;
    use crate::services::tui_o::store::agy_delivery::{Journal, survey};
    let _config = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    crate::config_live_reload::install(crate::config::Config::default());
    let fixture = Fixture::new();
    let (root, lease) = (fixture.root.path(), fixture.lease);
    let turn = (Uuid::new_v4(), &[][..], None);
    let mut live =
        LiveReplay::reserve_recorded(root, &fixture.gate, fixture.epoch(), lease, turn, None)
            .unwrap();
    let output = repeated_image_reads(b"\x89PNG\r\n\x1a\ngroup");
    live.capture(root, &output, None).unwrap();
    drop(live);
    let version = || {
        let saved = std::fs::read(fixture.recorded_dir().join("100.json")).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&saved).unwrap();
        assert_eq!(saved["live"]["cards"][0]["tool_end"], 2);
        saved["version"].as_u64().unwrap()
    };
    assert!(version() > 9);
    let terminal = Terminal::Done {
        conversation: lease.key.nonce,
        body: "answer".into(),
        sha256: hash("answer"),
        split_version: 1,
        posted: 0,
    };
    let seal = Seal {
        steered: Vec::new(),
        key: lease.key,
        last_seq: 51,
        terminal,
    };
    let plan = Plan::record(seal, None, Some(DONE_FOOTER.into()), None).unwrap();
    Journal::live_for(root, lease, turn, None, None)
        .unwrap()
        .seal(plan.stamp())
        .unwrap();
    assert!(version() > 9);
    assert!(Plan::restore(&survey(root, 7).unwrap()[0]).unwrap() == plan);
}

#[tokio::test]
async fn lost_group_message_ends_alone_and_later_tools_are_posted_once() {
    use crate::services::agy_acp::relay::output::{Activity, Tool, TurnOutput};
    let _config = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    crate::config_live_reload::install(crate::config::Config::default());
    for deleted in [true, false] {
        let fixture = Fixture::new();
        let (root, gate, lease) = (fixture.root.path(), &fixture.gate, fixture.lease);
        let (epoch, execution) = (fixture.epoch(), Uuid::new_v4());
        let wire = Wire::default();
        let mut output = TurnOutput::default();
        let mut run = |live: &mut LiveReplay<'_>, command: &str| {
            let tool = {
                let mut tool = Tool::default();
                tool.kind = Some("execute".into());
                tool.command = Some(command.into());
                tool.status = Some("completed".into());
                tool
            };
            output.tools.insert(command.into(), tool);
            output.activity.push((0, Activity::Tool(command.into())));
            live.capture(root, &output, None).unwrap();
        };
        let turn = (execution, &[][..], None);
        let mut live = LiveReplay::reserve_recorded(root, gate, epoch, lease, turn, None).unwrap();
        run(&mut live, "pwd");
        live.drain_all(&wire, &Delivery).await.unwrap();
        run(&mut live, "git status");
        if deleted {
            wire.drop_last();
        } else {
            *wire.next.lock().unwrap() = Some(Post::NotSent("403".into()));
        }
        let progress = live.drain_all(&wire, &Delivery).await.unwrap();
        assert_eq!(progress, Progress::Complete, "deleted={deleted}");
        drop(live);
        let mut live =
            LiveReplay::open_recorded(root, gate, epoch, lease, execution, None).unwrap();
        for _ in 0..2 {
            run(&mut live, "cargo test");
            let progress = live.drain_all(&wire, &Delivery).await.unwrap();
            assert_eq!(progress, Progress::Complete, "deleted={deleted}");
        }
        let sent = contents(&wire);
        let later = sent.last().unwrap();
        assert!(later.contains("cargo test") && !later.contains("pwd"));
        assert_eq!(wire.posts(), 2);
    }
}

#[tokio::test]
async fn agy_image_finished_behind_hidden_cards_is_still_attached() {
    use crate::services::agy_acp::relay::normalization_tests::repeated_image_reads;
    use crate::services::tui_o::store::tool_card_switch::{Level, ToolCardSwitch};
    let _config = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    crate::config_live_reload::install(crate::config::Config::default());
    let png = b"\x89PNG\r\n\x1a\nhidden";
    let finished = repeated_image_reads(png);
    let mut running = repeated_image_reads(png);
    for tool in running.tools.values_mut() {
        tool.images.clear();
    }
    let mut projections = Vec::new();
    for mode in [Level::Detail, Level::Minimal, Level::Off] {
        let fixture = Fixture::new();
        let root = fixture.root.path();
        let turn = (Uuid::new_v4(), &[][..], None);
        let epoch = fixture.epoch();
        let mut live =
            LiveReplay::reserve_recorded(root, &fixture.gate, epoch, fixture.lease, turn, None)
                .unwrap();
        ToolCardSwitch::Tool.set(root, 7, mode, 456).unwrap();
        let wire = Wire::default();
        for output in [&running, &finished] {
            live.capture(root, output, None).unwrap();
            live.drain_all(&wire, &Delivery).await.unwrap();
        }
        assert_eq!(*wire.attachments.lock().unwrap(), [png.to_vec()]);
        projections.push(contents(&wire));
    }
    assert_eq!(projections[0], projections[1]);
    assert_eq!(projections[2].len(), 1);
    assert!(projections[0].len() > projections[2].len());
}

#[tokio::test(start_paused = true)]
async fn agy_unconfirmed_image_does_not_hold_the_rest_of_the_turn() {
    use crate::services::agy_acp::relay::normalization_tests::repeated_image_reads;
    use crate::services::tui_o::store::agy_delivery::Journal;
    use crate::services::tui_o::store::tool_card_switch::ToolCardSwitch;
    let _config = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    crate::config_live_reload::install(crate::config::Config::default());
    let output = repeated_image_reads(b"\x89PNG\r\n\x1a\nunconfirmed");
    let mut ends = Vec::new();
    for case in ["refused", "lost", "interrupted", "history"] {
        let fixture = Fixture::new();
        let (root, gate, lease) = (fixture.root.path(), &fixture.gate, fixture.lease);
        let epoch = fixture.epoch();
        let turn = (Uuid::new_v4(), &[][..], None);
        let wire = Wire::default();
        let mut live = LiveReplay::reserve_recorded(root, gate, epoch, lease, turn, None).unwrap();
        if case == "lost" {
            ToolCardSwitch::Tool.set(root, 7, false, 456).unwrap();
        }
        live.capture(root, &output, None).unwrap();
        if case == "lost" {
            wire.lose_next();
        }
        live.advance(0, &wire, &Delivery).await.unwrap();
        if case == "refused" {
            *wire.next.lock().unwrap() = Some(Post::NotSent("403".into()));
        } else if case == "interrupted" {
            let (_open, blocked) = tokio::sync::oneshot::channel();
            *wire.blocked.lock().unwrap() = Some(blocked);
            let post = live.advance(1, &wire, &Delivery);
            let cut = tokio::time::timeout(std::time::Duration::from_millis(1), post).await;
            assert!(cut.is_err());
        }
        if case == "history" {
            wire.fail_next_history.store(true, Ordering::SeqCst);
        } else if case != "refused" {
            wire.drop_last();
        }
        drop(live);
        let seal = Seal {
            steered: Vec::new(),
            key: lease.key,
            last_seq: 51,
            terminal: Terminal::Done {
                conversation: lease.key.nonce,
                body: "answer".into(),
                sha256: hash("answer"),
                split_version: 1,
                posted: 0,
            },
        };
        let plan = Plan::record(seal, None, Some(DONE_FOOTER.into()), None).unwrap();
        Journal::live_for(root, lease, turn, None, None)
            .unwrap()
            .seal(plan.stamp())
            .unwrap();
        let effects = Effects::default();
        effects.active.set(Some(lease));
        effects.session.set(Some(lease));
        let mut done = false;
        for _ in 0..4 {
            let finish = finish_recorded(root, gate, epoch, &plan, &wire, &Delivery, &effects);
            done = done || finish.await.unwrap();
            tokio::time::advance(SECOND_PASS_AFTER).await;
        }
        let posted = contents(&wire);
        let cards = posted.iter().filter(|text| text.contains('✓')).count();
        let answers = posted.iter().filter(|text| *text == "answer").count();
        let images = wire.attachments.lock().unwrap().len();
        ends.push((case, done, cards, answers, images, effects.releases.get()));
    }
    assert_eq!(
        ends,
        [
            ("refused", true, 1, 1, 1, 1),
            ("lost", true, 0, 1, 1, 1),
            ("interrupted", true, 1, 1, 1, 1),
            ("history", true, 1, 1, 0, 1),
        ]
    );
}

#[tokio::test]
async fn deferred_tool_precedes_later_cards_across_a_hidden_thought() {
    use crate::services::agy_acp::relay::output::{
        Activity, RecordedTerminal, StopReason, Tool, TurnOutput,
    };
    use crate::services::tui_o::store::tool_card_switch::ToolCardSwitch;

    let _config = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    crate::config_live_reload::install(crate::config::Config::default());
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let lease = turn_lease(7, 101);
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let wire = Wire::default();
    let mut live =
        LiveReplay::reserve_recorded(root, &gate, epoch, lease, (Uuid::new_v4(), &[], None), None)
            .unwrap();
    ToolCardSwitch::Thinking.set(root, 7, false, 456).unwrap();
    ToolCardSwitch::Tool.set(root, 7, true, 456).unwrap();

    let mut output = TurnOutput::default();
    output.tools.insert("late".into(), {
        let mut tool = Tool::default();
        tool.kind = Some("other".into());
        tool.status = Some("pending".into());
        tool
    });
    output.tools.insert("edit".into(), {
        let mut tool = Tool::default();
        tool.name = Some("edit_file".into());
        tool.path = Some("next.rs".into());
        tool
    });
    output.activity.extend([
        (0, Activity::Tool("late".into())),
        (0, Activity::Thought("step".into())),
        (0, Activity::Tool("edit".into())),
    ]);
    output.body.push_str("ok");
    live.capture(root, &output, None).unwrap();
    live.drain_all(&wire, &Delivery).await.unwrap();

    let late = output.tools.get_mut("late").unwrap();
    late.name = Some("call_mcp_tool".into());
    late.mcp_server = Some("docs".into());
    late.mcp_tool = Some("list_files".into());
    late.status = Some("completed".into());
    let end = (10, RecordedTerminal::Stop(StopReason::EndTurn));
    live.capture(root, &output, Some(&end)).unwrap();
    live.drain_all(&wire, &Delivery).await.unwrap();

    let posted = wire.messages.lock().unwrap();
    assert_eq!(
        posted
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>(),
        [r"-# ▸ MCP  docs · list\_files  ✓", "-# ▸ Edit  next.rs  ?"]
    );
}

#[tokio::test]
async fn acp_display_switches_survive_replay_and_post_only_finished_thoughts() {
    use crate::services::agy_acp::relay::output::{
        Activity, RecordedTerminal, StopReason, Tool, TurnOutput,
    };
    use crate::services::tui_o::store::tool_card_switch::ToolCardSwitch;

    let config = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    crate::config_live_reload::install(
        serde_json::from_value(serde_json::json!({
            "server": {},
            "tui_o": {"tool_cards": {"default_level": "off", "default_thinking": false}}
        }))
        .unwrap(),
    );
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let lease = turn_lease(7, 100);
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let execution = Uuid::new_v4();
    let wire = Wire::default();
    let observe = || {
        wire.messages
            .lock()
            .unwrap()
            .iter()
            .map(|item| (item.id, item.content.clone()))
            .collect::<Vec<_>>()
    };
    let mut live =
        LiveReplay::reserve_recorded(root, &gate, epoch, lease, (execution, &[], None), None)
            .unwrap();
    let mut output = TurnOutput::default();
    let tool = || {
        let mut tool = Tool::default();
        tool.kind = Some("execute".into());
        tool.command = Some("pwd".into());
        tool
    };
    output.activity.extend([
        (0, Activity::Thought("hidden".into())),
        (0, Activity::Tool("initial".into())),
    ]);
    output.tools.insert("initial".into(), tool());
    live.capture(root, &output, None).unwrap();
    live.drain_all(&wire, &Delivery).await.unwrap();
    assert!(observe().is_empty());
    ToolCardSwitch::Tool.set(root, 7, true, 456).unwrap();
    output.activity.push((0, Activity::Tool("visible".into())));
    output.tools.insert("visible".into(), tool());
    live.capture(root, &output, None).unwrap();
    live.drain_all(&wire, &Delivery).await.unwrap();
    let pending = observe();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].1.ends_with('?'));
    output.tools.insert("second".into(), tool());
    output.activity.push((0, Activity::Tool("second".into())));
    live.capture(root, &output, None).unwrap();
    live.drain_all(&wire, &Delivery).await.unwrap();
    let grouped = observe();
    assert_eq!(grouped.len(), 1);
    assert_eq!(grouped[0].0, pending[0].0);
    assert_eq!(grouped[0].1.matches('?').count(), 2);
    drop(live);

    ToolCardSwitch::Thinking.set(root, 7, true, 456).unwrap();
    ToolCardSwitch::Tool.set(root, 7, false, 456).unwrap();
    let mut live = LiveReplay::open_recorded(root, &gate, epoch, lease, execution, None).unwrap();
    output.tools.get_mut("second").unwrap().status = Some("completed".into());
    output.tools.insert("hidden".into(), tool());
    output.activity.extend([
        (0, Activity::Tool("hidden".into())),
        (0, Activity::Thought("display ".into())),
    ]);
    live.capture(root, &output, None).unwrap();
    live.drain_all(&wire, &Delivery).await.unwrap();
    let completed = observe();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].0, pending[0].0);
    assert_eq!(completed[0].1.lines().count(), 2);
    assert!(completed[0].1.ends_with('✓'));

    ToolCardSwitch::Tool.set(root, 7, true, 456).unwrap();
    output
        .activity
        .push((0, Activity::Thought("summary".into())));
    live.capture(root, &output, None).unwrap();
    live.drain_all(&wire, &Delivery).await.unwrap();
    assert_eq!(observe(), completed);
    let end = Some((51, RecordedTerminal::Stop(StopReason::EndTurn)));
    for _ in 0..2 {
        live.capture(root, &output, end.as_ref()).unwrap();
        live.drain_all(&wire, &Delivery).await.unwrap();
    }
    let published = observe();
    assert_eq!(published.len(), 2);
    assert_eq!(published[0], completed[0]);
    assert_eq!(published[1].1, "-# 💭 생각\ndisplay summary");
    assert_eq!(wire.edits.load(Ordering::Relaxed), 2);
    drop(config);
}

#[tokio::test]
async fn unconfirmed_activity_does_not_block_the_reply_or_reopen_after_restart() {
    use crate::services::agy_acp::relay::{Header, output};
    use serde_json::json;

    let _config = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    crate::config_live_reload::install(crate::config::Config::default());
    for case in [
        "restart",
        "speech",
        "refusal",
        "outage",
        "lost speech",
        "identical",
    ] {
        let f = Fixture::new();
        let root = f.root.path();
        let header = Header::new(7, Uuid::new_v4(), "fixture".into());
        let source = (header.execution_nonce, &[][..], None);
        let wire = Wire::default();
        let effects = Effects::default();
        effects.session.set(Some(f.lease));
        effects.active.set(Some(f.lease));
        effects.queued.set(true);
        let mut live =
            LiveReplay::reserve_recorded(root, &f.gate, f.epoch(), f.lease, source, None).unwrap();
        let tool = |id, cmd| {
            json!({"sessionUpdate":"tool_call","toolCallId":id,"kind":"execute",
            "status":"completed","rawInput":{"CommandLine":cmd}})
        };
        let speech = json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"before"}});
        let updates = [tool("a", "git status"), speech, tool("b", "pwd")].map(|u| (u, None));
        recorded_fixture_log(
            root,
            &header,
            f.key,
            None,
            &updates,
            (None, json!({"stopReason":"end_turn"})),
        );
        let prompt = output::recorded_prompt(&root.join("relay"), &header, f.key)
            .unwrap()
            .unwrap();
        if matches!(case, "identical" | "restart") {
            let text = if case == "identical" {
                "answer"
            } else {
                "-# ▸ Bash  git status  ?"
            };
            live.queue(
                output::RenderedActivity {
                    notice: false,
                    ordinal: 0,
                    piece: 0,
                    body_offset: 0,
                    tool_end: None,
                    payload: text.into(),
                },
                true,
                None,
            )
            .unwrap();
        }
        if case == "restart" {
            let (_send, block) = tokio::sync::oneshot::channel();
            *wire.blocked.lock().unwrap() = Some(block);
            assert!(futures::poll!(Box::pin(live.advance(0, &wire, &Delivery))).is_pending());
            wire.drop_last();
            drop(live);
            live = LiveReplay::open_recorded(
                root,
                &f.gate,
                f.epoch(),
                f.lease,
                header.execution_nonce,
                None,
            )
            .unwrap();
        }
        live.capture(root, &prompt.output, None).unwrap();
        let mut late = None;
        match case {
            "refusal" => *wire.next.lock().unwrap() = Some(Post::NotSent("403".into())),
            "outage" => wire.history_failed.store(true, Ordering::Relaxed),
            "restart" => {}
            _ => {
                wire.lose_next();
                live.advance(0, &wire, &Delivery).await.unwrap();
                late = wire.messages.lock().unwrap().pop();
            }
        }
        if case == "speech" {
            live.drain_all(&wire, &Delivery).await.unwrap();
            assert_eq!(contents(&wire)[0], "before");
            live.capture(root, &prompt.output, prompt.terminal.as_ref())
                .unwrap();
        }
        let plan = live.seal(&prompt, None, Default::default(), None).unwrap();
        drop(live);
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        let finish = || finish_recorded(root, &gate, epoch, &plan, &wire, &Delivery, &effects);
        if case == "outage" {
            assert!(!finish().await.unwrap());
            assert_eq!(wire.posts(), 0);
            wire.history_failed.store(false, Ordering::Relaxed);
        }
        if matches!(case, "lost speech" | "identical") {
            let lost = if case == "identical" {
                "answer"
            } else {
                "before"
            };
            *wire.lose_ack_for.lock().unwrap() = Some(lost.into());
            assert!(!finish().await.unwrap());
            let original = wire.messages.lock().unwrap().pop().unwrap();
            if case == "identical" {
                wire.messages.lock().unwrap().push(late.take().unwrap());
            }
            assert!(!finish().await.unwrap());
            assert_eq!(effects.releases.get(), 0);
            assert_eq!(effects.claims.get(), 0);
            if case == "identical" {
                assert_eq!(wire.posts(), 4);
                continue;
            }
            assert!(contents(&wire).is_empty());
            wire.messages.lock().unwrap().push(original);
        }
        if case == "speech" {
            wire.messages.lock().unwrap().push(late.take().unwrap());
        }
        for _ in 0..2 {
            assert!(finish().await.unwrap(), "{case}");
        }
        let mut posted = contents(&wire);
        let cards = posted.iter().filter(|p| p.contains("git status")).count();
        assert_eq!(
            cards,
            usize::from(matches!(case, "outage" | "speech")),
            "{case}"
        );
        posted.retain(|p| !p.contains("git status"));
        assert_eq!(posted.len(), 4, "{case} {posted:?}");
        assert_eq!(posted[0], "before");
        assert!(posted[1].contains("pwd"));
        assert_eq!(posted[2], "answer");
        assert_eq!(wire.posts(), 5);
        assert_eq!(effects.releases.get(), 1);
        assert_eq!(effects.claims.get(), 1);
    }
}

#[tokio::test]
async fn agy_restart_settles_tool_edits_and_delivers_the_remaining_reply_once() {
    use crate::services::agy_acp::relay::{Header, output};
    use serde_json::json;

    let _config = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    crate::config_live_reload::install(crate::config::Config::default());
    let tool = |id, command| {
        json!({"sessionUpdate":"tool_call","toolCallId":id,"kind":"execute",
            "status":"completed","rawInput":{"CommandLine":command}})
    };
    let speech =
        json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"다음 글"}});
    let updates = [tool("one", "git status"), speech, tool("two", "pwd")].map(|u| (u, None));
    for (case, status) in [
        ("interrupted", '✓'),
        ("refused", '?'),
        ("unreadable", '?'),
        ("lost ack", '✓'),
    ] {
        let f = Fixture::new();
        let root = f.root.path();
        let dir = root.join("relay");
        let header = Header::new(7, Uuid::new_v4(), "fixture".into());
        let turn = (header.execution_nonce, &[][..], None);
        let wire = Wire::default();
        let effects = Effects::default();
        effects.session.set(Some(f.lease));
        effects.active.set(Some(f.lease));
        let mut live =
            LiveReplay::reserve_recorded(root, &f.gate, f.epoch(), f.lease, turn, None).unwrap();
        let running = output::RenderedActivity {
            notice: false,
            ordinal: 0,
            piece: 0,
            tool_end: None,
            body_offset: 0,
            payload: "-# ▸ Bash  git status  ?".into(),
        };
        live.queue(running, true, None).unwrap();
        live.drain_all(&wire, &Delivery).await.unwrap();
        let original = wire.messages.lock().unwrap()[0].id;
        recorded_fixture_log(
            root,
            &header,
            f.key,
            None,
            &updates,
            (None, json!({"stopReason":"end_turn"})),
        );
        let prompt = output::recorded_prompt(&dir, &header, f.key)
            .unwrap()
            .unwrap();
        live.capture(root, &prompt.output, prompt.terminal.as_ref())
            .unwrap();
        if case == "interrupted" {
            let (_send, block) = tokio::sync::oneshot::channel();
            *wire.blocked.lock().unwrap() = Some(block);
            assert!(futures::poll!(Box::pin(live.advance(0, &wire, &Delivery))).is_pending());
        } else {
            live.seal(&prompt, None, Default::default(), None).unwrap();
        }
        drop(live);
        let gate = OwnershipGate::default();
        gate.acquired();
        record_custody_scan(root, [7]);
        let relay = (dir.as_path(), &header, None, None);
        for _ in 0..2 {
            match case {
                "refused" => *wire.next.lock().unwrap() = Some(Post::NotSent("403".into())),
                "unreadable" => *wire.unavailable.lock().unwrap() = Some((original, false)),
                "lost ack" => wire.lose_next(),
                _ => {}
            }
            let recovered = recover_custody(root, 7, relay, &gate, &wire, &Delivery, &effects);
            assert!(recovered.await.unwrap(), "{case}");
        }
        let posted = contents(&wire);
        assert_eq!(wire.messages.lock().unwrap()[0].id, original);
        assert_eq!(posted.len(), 5, "{case}: {posted:?}");
        assert!(posted[0].ends_with(status), "{case}: {posted:?}");
        assert_eq!(posted[1], "다음 글");
        assert!(posted[2].contains("pwd"));
        assert_eq!(posted[3], "answer");
        assert!(effects.session.get().is_none());
        assert_eq!(effects.releases.get(), 1);
        assert!(idle_clear(root, 7, header.execution_nonce));
    }
}

#[test]
fn concurrent_boot_migrates_the_pending_journal_once() {
    use crate::services::tui_o::store::agy_delivery::{Journal, holds_recorded, journal_channels};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let lease = turn_lease(7, 100);
    let execution = Uuid::new_v4();
    drop(
        Journal::live_for(
            root,
            lease,
            (execution, &[], None),
            None,
            Some("antigravity"),
        )
        .unwrap(),
    );
    let old = root.join("o_store/7/agy-delivery");
    std::fs::rename(old.join("antigravity/100.json"), old.join("100.json")).unwrap();
    let barrier = std::sync::Barrier::new(3);
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                barrier.wait();
                assert_eq!(journal_channels(root).unwrap(), [7]);
                assert!(holds_recorded(root, lease.key, execution).unwrap());
            });
        }
    });
    assert!(!old.join("100.json").exists());
}

#[tokio::test]
async fn recovered_question_and_identical_reply_keep_their_own_titles() {
    use crate::services::agy_acp::relay::output::RenderedActivity;
    use crate::services::tui_o::store::agy_delivery::SPEECH_PIECE;

    let root = tempfile::tempdir().unwrap();
    let lease = turn_lease(7, 100);
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let execution = Uuid::new_v4();
    let port = Wire::default();
    let mut live = LiveReplay::reserve_recorded(
        root.path(),
        &gate,
        epoch,
        lease,
        (execution, &[], None),
        None,
    )
    .unwrap();
    let text = crate::services::session_host::model::agy_question(None);
    for (ordinal, notice) in [false, true].into_iter().enumerate() {
        live.queue(
            RenderedActivity {
                notice,
                ordinal,
                piece: SPEECH_PIECE,
                tool_end: None,
                body_offset: (ordinal + 1) * text.len(),
                payload: text.clone(),
            },
            true,
            None,
        )
        .unwrap();
    }
    drop(live);
    let mut live =
        LiveReplay::open_recorded(root.path(), &gate, epoch, lease, execution, None).unwrap();
    live.drain_all(&port, &Delivery).await.unwrap();
    assert_eq!(*port.titles.lock().unwrap(), [None, Some("답변 대기")]);
}

#[tokio::test]
async fn recorded_activity_keeps_prepared_post_then_edits_its_single_message() {
    use crate::services::agy_acp::relay::output::RenderedActivity;
    use crate::services::tui_o::store::agy_delivery::{Journal, holds_recorded};

    let root_dir = tempfile::tempdir().unwrap();
    let root = root_dir.path();
    let lease = turn_lease(7, 100);
    let key = lease.key;
    let gate = OwnershipGate::default();
    let port = Wire::default();
    let effects = Effects::default();
    let revision = |text: &str| RenderedActivity {
        notice: false,
        tool_end: None,
        ordinal: 0,
        piece: 0,
        body_offset: 0,
        payload: text.to_owned(),
    };
    let execution = Uuid::new_v4();
    assert!(matches!(
        LiveReplay::reserve_recorded(root, &gate, 1, lease, (execution, &[], None), None),
        Err(Error::Authority)
    ));
    assert!(!root.join("o_store").exists());
    assert!(!holds_recorded(root, key, execution).unwrap());

    let epoch = gate.acquired();
    assert!(LiveReplay::open_recorded(root, &gate, epoch, lease, execution, None).is_err());
    let mut live =
        LiveReplay::reserve_recorded(root, &gate, epoch, lease, (execution, &[], None), None)
            .unwrap();
    assert!(holds_recorded(root, key, execution).unwrap());
    assert!(!holds_recorded(root, key, Uuid::new_v4()).unwrap());
    assert!(
        !holds_recorded(
            root,
            TurnKey {
                nonce: Uuid::new_v4(),
                ..key
            },
            execution
        )
        .unwrap()
    );
    assert!(!root.join("o_store/o_era").exists());
    assert!(!root.join("o_store/7/init").exists());
    assert_eq!(
        live.queue(revision("thinking"), true, None).unwrap(),
        Progress::More
    );
    *port.next.lock().unwrap() = Some(Post::Unknown("missing ACK".into()));
    assert!(matches!(
        live.advance(0, &port, &Delivery).await.unwrap(),
        Progress::UnconfirmedPost(UnconfirmedPost { serial, is_card: true, .. }) if serial == 1 << 62
    ));
    let states =
        crate::services::tui_o::store::agy_delivery::survey(root, lease.key.destination.get())
            .unwrap();
    let held = states.iter().find(|state| state.lease() == lease).unwrap();
    assert_eq!(
        held.live.as_ref().unwrap().cards[0]
            .pending
            .as_ref()
            .unwrap()
            .payload,
        "thinking"
    );
    assert_eq!(
        live.queue(revision("final card\n"), true, None).unwrap(),
        Progress::More
    );
    drop(live);
    assert!(
        LiveReplay::reserve_recorded(root, &gate, epoch, lease, (execution, &[], None), None)
            .is_err()
    );
    assert!(LiveReplay::open_recorded(root, &gate, epoch, lease, Uuid::new_v4(), None).is_err());
    let mut live = LiveReplay::open_recorded(root, &gate, epoch, lease, execution, None).unwrap();
    assert_eq!(
        live.advance(0, &port, &Delivery).await.unwrap(),
        Progress::More
    );
    *port.next.lock().unwrap() = Some(Post::Unknown("missing ACK".into()));
    live.advance(0, &port, &Delivery).await.unwrap();
    assert_eq!(contents(&port), ["final card\n"]);
    assert_eq!(
        live.queue(revision("latest card"), true, None).unwrap(),
        Progress::More
    );
    drop(live);
    assert_eq!(port.calls.load(Ordering::Relaxed), 1);
    assert_eq!(port.edits.load(Ordering::Relaxed), 1);
    assert!(!idle_clear(root, 7, execution));

    let plan = Plan::record(
        Seal {
            steered: Vec::new(),
            key,
            last_seq: 51,
            terminal: Terminal::Done {
                conversation: key.nonce,
                body: "final reply".into(),
                sha256: hash("final reply"),
                split_version: 1,
                posted: 0,
            },
        },
        None,
        Some("-# 완료".into()),
        None,
    )
    .unwrap();
    Journal::live_for(root, lease, (execution, &[], None), None, None)
        .unwrap()
        .seal(plan.stamp())
        .unwrap();
    let path = root.join("o_store/7/agy-delivery/antigravity/100.json");
    let sealed = std::fs::read(&path).unwrap();
    let mut replay = Replay::recover_recorded(root, &gate, epoch, &plan).unwrap();
    assert!(matches!(
        replay.advance(&port, &Delivery, &effects).await.unwrap(),
        Progress::Held(_)
    ));
    drop(replay);
    assert_eq!(std::fs::read(&path).unwrap(), sealed);
    assert_eq!(port.calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        crate::services::tui_o::store::agy_delivery::journal_channels(root).unwrap(),
        [7]
    );
    assert_eq!(
        recovery::sealed_plans(root, 7, "antigravity")
            .unwrap()
            .as_slice(),
        std::slice::from_ref(&plan)
    );

    let pane = Fixture::new();
    LiveReplay::reserve_recorded(
        pane.root.path(),
        &gate,
        epoch,
        lease,
        (execution, &[], None),
        None,
    )
    .unwrap();
    assert!(holds_recorded(pane.root.path(), key, execution).unwrap());
    drop(pane.open_store());

    record_custody_scan(root, [7]);
    assert!(!idle_clear(root, 7, execution));
    assert!(
        finish_recorded(root, &gate, epoch, &plan, &port, &Delivery, &effects)
            .await
            .unwrap()
    );
    assert!(idle_clear(root, 7, execution));
    assert!(!idle_clear(root, 7, Uuid::new_v4()));
    let messages = port.messages.lock().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].content, "latest card");
    assert_eq!(messages[1].content, "final reply");
    assert_eq!(messages[2].content, "-# 완료");
    assert_eq!(port.edits.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn clear_discards_only_unposted_changes_of_the_retired_execution() {
    use crate::services::agy_acp::relay::output::RenderedActivity;
    use crate::services::tui_o::store::agy_delivery::{holds_recorded, survey};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let wire = Wire::default();
    let old = turn_lease(7, 101);
    let next = turn_lease(7, 102);
    let execution = Uuid::new_v4();
    let successor = Uuid::new_v4();
    let card = |ordinal, text: &str| RenderedActivity {
        notice: false,
        tool_end: None,
        ordinal,
        piece: 0,
        body_offset: 0,
        payload: text.into(),
    };
    let mut live =
        LiveReplay::reserve_recorded(root, &gate, epoch, old, (execution, &[], None), None)
            .unwrap();
    live.queue(card(0, "published"), true, None).unwrap();
    assert_eq!(
        live.drain_all(&wire, &Delivery).await.unwrap(),
        Progress::Complete
    );
    live.queue(card(0, "unpublished edit"), true, None).unwrap();
    live.queue(card(0, "latest edit"), true, None).unwrap();
    live.queue(card(1, "never sent"), true, None).unwrap();
    drop(live);
    let receipt = wire.messages.lock().unwrap()[0].id;
    drop(
        LiveReplay::reserve_recorded(root, &gate, epoch, next, (successor, &[], None), None)
            .unwrap(),
    );
    assert!(
        close_for_clear(root, &gate, epoch + 1, 7, execution)
            .await
            .is_err()
    );
    assert_eq!(unfinished(root, 7).unwrap().len(), 2);
    close_for_clear(root, &gate, epoch, 7, execution)
        .await
        .unwrap();
    close_for_clear(root, &gate, epoch, 7, execution)
        .await
        .unwrap();
    let pending = unfinished(root, 7).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!((pending[0].execution, pending[0].lease), (successor, next));
    assert!(!holds_recorded(root, old.key, execution).unwrap());
    assert!(holds_recorded(root, next.key, successor).unwrap());
    assert!(LiveReplay::open_recorded(root, &gate, epoch, old, execution, None).is_err());
    let state = survey(root, 7)
        .unwrap()
        .into_iter()
        .find(|state| state.lease() == old)
        .unwrap();
    assert!(state.cleared() && state.attempt.is_none());
    let saved = state.live.unwrap();
    assert_eq!(saved.execution_nonce, execution);
    assert_eq!(saved.cards.len(), 1);
    assert_eq!(saved.cards[0].receipt.as_ref().unwrap().message, receipt);
    assert_eq!(saved.cards[0].payload, "published");
    assert!(saved.cards[0].pending.is_none() && saved.cards[0].desired.is_none());
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
    assert_eq!(wire.edits.load(Ordering::Relaxed), 0);
}

#[tokio::test(start_paused = true)]
async fn clear_hands_back_the_exact_posted_turn_without_clearing_its_successor() {
    struct Finishing(tokio::sync::Semaphore);
    impl Projection for Finishing {
        async fn apply(&self, _: TurnLease, effect: Effect) -> Result<(), String> {
            if matches!(effect, Effect::SettleSession(..)) {
                self.0.acquire().await.unwrap().forget();
            }
            Ok(())
        }

        async fn wake_queue(&self, _: TurnLease) -> Result<QueueEvidence, String> {
            Ok(QueueEvidence::CheckedEmpty)
        }
    }

    let channel = 8_120_550_001;
    for outcome in ["release", "timeout", "cancel"] {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        let record = |id_num, body: &str| {
            let execution = Uuid::new_v4();
            let lease = turn_lease(channel, id_num);
            let plan = Plan::sealed_answer_for_test(root, lease, execution, body);
            (execution, plan)
        };
        let (execution, plan) = record(101, "old answer");
        let wire = Wire::default();
        let projection = Finishing(tokio::sync::Semaphore::new(0));
        let mut finish = Box::pin(finish_recorded(
            root,
            &gate,
            epoch,
            &plan,
            &wire,
            &Delivery,
            &projection,
        ));
        assert!(futures::poll!(finish.as_mut()).is_pending());
        assert_eq!(
            wire.messages.lock().unwrap().last().unwrap().content,
            DONE_FOOTER
        );
        let clear_guard = crate::services::hosted_launch::clear_epoch::begin_clear(
            "antigravity",
            "fixture",
            channel,
        );
        let deadline =
            tokio::time::Instant::now() + adk_runtime::services::discord_http::REQUEST_LIMIT;
        let mut clear = Box::pin(wait_for_channel_writers(
            root.to_owned(),
            "antigravity",
            channel,
            deadline,
        ));
        assert!(futures::poll!(clear.as_mut()).is_pending());
        assert!(
            close_for_clear(root, &gate, epoch, channel, execution)
                .await
                .unwrap_err()
                .would_block()
        );
        if outcome == "timeout" {
            assert!(
                matches!(clear.await, Err(StoreError::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut)
            );
            drop(clear_guard);
            drop(finish);
            assert!(
                finish_recorded(root, &gate, epoch, &plan, &wire, &Delivery, &Settled)
                    .await
                    .unwrap()
            );
            continue;
        }
        if outcome == "cancel" {
            drop(finish);
        } else {
            projection.0.add_permits(1);
            assert!(finish.await.unwrap());
        }
        clear.await.unwrap();
        assert!(
            !finish_recorded(root, &gate, epoch, &plan, &wire, &Delivery, &Settled)
                .await
                .unwrap()
        );
        close_for_clear(root, &gate, epoch, channel, execution)
            .await
            .unwrap();
        drop(clear_guard);
        let (_, next) = record(102, "new answer");
        for _ in 0..2 {
            close_for_clear(root, &gate, epoch, channel, execution)
                .await
                .unwrap();
            assert!(
                finish_recorded(root, &gate, epoch, &next, &wire, &Delivery, &Settled)
                    .await
                    .unwrap()
            );
        }
        let messages = wire.messages.lock().unwrap();
        assert_eq!(
            messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>(),
            ["old answer", DONE_FOOTER, "new answer", DONE_FOOTER]
        );
    }
}

#[derive(Default)]
struct Probe(Mutex<std::collections::BTreeMap<u64, (Option<Uuid>, bool)>>);

impl Projection for Probe {
    async fn apply(&self, lease: TurnLease, effect: Effect) -> Result<(), String> {
        let mut sessions = self.0.lock().unwrap();
        let session = sessions.entry(lease.key.id.get()).or_default();
        match effect {
            Effect::SettleSession(execution, _) => session.0 = execution,
            Effect::ReleaseLease => session.1 = true,
        }
        Ok(())
    }

    async fn wake_queue(&self, _: TurnLease) -> Result<QueueEvidence, String> {
        Ok(QueueEvidence::CheckedEmpty)
    }
}

#[tokio::test]
async fn boot_recovers_a_sealed_nonzero_journal_after_its_session_disappears_pg() {
    use crate::domain::provider::ProviderKind;
    use crate::services::tui_o::{channel_policy::BootChannels, cutover, ownership};
    use std::collections::BTreeMap;

    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let provider = ProviderKind::Antigravity;
    let gate = ownership::gate(provider.as_str());
    let epoch = gate.acquired();
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "agents": [{"id":"fixture","name":"Fixture","channels":{"antigravity":{"id":"7","runtime":"tui"}}}],
        "tui_o":{"writer":{"channels":[7],"all_tui":false}}
    })).unwrap();
    let _home = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
    let seal = |destination, message| {
        let lease = turn_lease(destination, message);
        let key = lease.key;
        let execution = Uuid::new_v4();
        let plan = Plan::record(
            Seal {
                steered: Vec::new(),
                key,
                last_seq: 42,
                terminal: Terminal::Failed,
            },
            None,
            Some(super::plan::FAILED_FOOTER.into()),
            None,
        )
        .unwrap();
        drop(
            LiveReplay::reserve_recorded(
                root.path(),
                &gate,
                epoch,
                lease,
                (execution, &[], None),
                None,
            )
            .unwrap(),
        );
        Journal::live_for(root.path(), lease, (execution, &[], None), None, None)
            .unwrap()
            .seal(plan.stamp())
            .unwrap();
        execution
    };
    let execution = seal(7, 100);
    let orphan = Uuid::new_v4();
    let abandoned = turn_lease(7, 102);
    {
        let mut live = LiveReplay::reserve_recorded(
            root.path(),
            &gate,
            epoch,
            abandoned,
            (orphan, &[], None),
            None,
        )
        .unwrap();
        live.queue(
            crate::services::agy_acp::relay::output::RenderedActivity {
                notice: false,
                tool_end: None,
                ordinal: 0,
                piece: 0,
                body_offset: 0,
                payload: "stranded".into(),
            },
            true,
            None,
        )
        .unwrap();
    }
    let another_orphan = Uuid::new_v4();
    let another = turn_lease(7, 103);
    {
        let mut live = LiveReplay::reserve_recorded(
            root.path(),
            &gate,
            epoch,
            another,
            (another_orphan, &[], None),
            None,
        )
        .unwrap();
        live.queue(
            crate::services::agy_acp::relay::output::RenderedActivity {
                notice: false,
                tool_end: None,
                ordinal: 0,
                piece: 0,
                body_offset: 0,
                payload: "another stranded card".into(),
            },
            true,
            None,
        )
        .unwrap();
    }
    boot_recovery::scan_journal_custody(&provider).unwrap();
    assert!(idle_scan_complete(root.path()));
    let messages = Arc::new(Mutex::new(Vec::<Evidence>::new()));
    let posted = || {
        messages
            .lock()
            .unwrap()
            .iter()
            .map(|message| {
                assert_eq!(message.content, super::plan::FAILED_FOOTER);
                message.channel
            })
            .collect::<Vec<_>>()
    };
    let effects = Probe::default();
    let parent_settled = BTreeMap::from([(100, (Some(execution), true))]);
    let mailbox_active = AtomicBool::new(false);
    let recover = || {
        boot_recovery::recover_pending(
            boot_recovery::RecoveryScope {
                root: root.path(),
                pool: &pool,
                provider: &provider,
                token_hash: "fixture",
            },
            None,
            std::future::ready(Some(Wire {
                messages: messages.clone(),
                ..Wire::default()
            })),
            &Delivery,
            &effects,
            (
                |channel| {
                    std::future::ready(
                        if unfinished(root.path(), channel)
                            .unwrap()
                            .into_iter()
                            .filter(|turn| !turn.sealed)
                            .count()
                            > 1
                        {
                            Err("agy recorded custody names more than one unsealed turn".into())
                        } else {
                            Ok(None)
                        },
                    )
                },
                |_| std::future::ready(Ok(mailbox_active.load(Ordering::Relaxed))),
            ),
            |_| Ok(None),
        )
    };
    sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id)
        VALUES ('fixture-foreign','antigravity','idle','discord_channel','other-bot','7')")
        .execute(&pool).await.unwrap();
    recover().await;
    assert!(posted().is_empty());
    assert_eq!(unfinished(root.path(), 7).unwrap().len(), 3);
    sqlx::query("DELETE FROM sessions WHERE session_key='fixture-foreign'")
        .execute(&pool)
        .await
        .unwrap();
    mailbox_active.store(true, Ordering::Relaxed);
    recover().await;
    assert_eq!(unfinished(root.path(), 7).unwrap().len(), 3);
    mailbox_active.store(false, Ordering::Relaxed);
    recover().await;
    recover().await;
    assert_eq!(posted(), [7]);
    assert_eq!(*effects.0.lock().unwrap(), parent_settled);
    assert!(idle_clear(root.path(), 7, execution));
    assert!(idle_clear(root.path(), 7, orphan));
    assert!(idle_clear(root.path(), 7, another_orphan));
    assert!(unfinished(root.path(), 7).unwrap().is_empty());
    assert!(LiveReplay::open_recorded(root.path(), &gate, epoch, abandoned, orphan, None).is_err());

    {
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedExecution, HostedOwner, HostedState, SourceRef,
        };

        let _host = crate::config::session_hosts::force_for_test(Some("agy-boot-fixture"), &[]);
        let retired = |execution: Uuid| {
            let owner = HostedOwner {
                provider: provider.as_str().to_owned(),
                channel_id: "7".into(),
                discord_token_hash: "fixture".into(),
                logical_key: "agy-boot-fixture-session".into(),
                owner_node: "agy-boot-fixture".into(),
                runtime_root: root.path().display().to_string(),
            };
            let nonce = execution.simple().to_string();
            let source_ref = SourceRef {
                channel: owner.channel_id.clone(),
                provider: owner.provider.clone(),
                logical_key: owner.logical_key.clone(),
                runtime_root: owner.runtime_root.clone(),
                execution_nonce: nonce.clone(),
                initial_source: None,
                baseline_event_seq: None,
            };
            let mut record = HostedExecution::pending(owner, nonce, source_ref);
            record.state = HostedState::Retired;
            serde_json::to_value(record).unwrap()
        };
        let write = |raw, nonce| {
            sqlx::query(
            "INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,instance_id,hosted_execution,active_turn_nonce)
             VALUES ('agy-boot-fixture-session','antigravity','turn_active','discord_channel','fixture','7','agy-boot-fixture',$1,$2)
             ON CONFLICT (session_key) DO UPDATE SET status='turn_active',hosted_execution=EXCLUDED.hosted_execution,active_turn_nonce=EXCLUDED.active_turn_nonce",
        ).bind(raw).bind(nonce).execute(&pool)
        };
        let read = || {
            sqlx::query_as::<_, (String, Option<String>)>("SELECT status,active_turn_nonce FROM sessions WHERE session_key='agy-boot-fixture-session'").fetch_one(&pool)
        };
        let read_active = || async { read().await.unwrap() };

        let mismatched = Uuid::new_v4().to_string();
        write(retired(orphan), mismatched.clone()).await.unwrap();
        recover().await;
        assert_eq!(
            read_active().await,
            ("turn_active".into(), Some(mismatched))
        );

        let old_nonce = abandoned.key.nonce.to_string();
        write(retired(Uuid::new_v4()), old_nonce.clone())
            .await
            .unwrap();
        recover().await;
        assert_eq!(
            read_active().await,
            ("turn_active".into(), Some(old_nonce.clone()))
        );

        write(retired(orphan), old_nonce).await.unwrap();
        recover().await;
        assert_eq!(read_active().await, ("disconnected".into(), None));
        assert_eq!(posted(), [7]);
        assert_eq!(*effects.0.lock().unwrap(), parent_settled);
        sqlx::query("DELETE FROM sessions WHERE session_key='agy-boot-fixture-session'")
            .execute(&pool)
            .await
            .unwrap();
    }

    let child = seal(55, 101);
    let boot = |node: &str| {
        let config = serde_json::from_value(serde_json::json!({
            "server": {},
            "cluster": {"enabled":true,"instance_id":node,"gateway_preferred_instance_id":"gateway"},
            "agents": [
                {"id":"local","name":"Local","channels":{"antigravity":{"id":"50","runtime":"tui"}}}
            ],
            "tui_o":{"writer":{"channels":[50],"all_tui":false}}
        })).unwrap();
        cutover::test_override::force_boot(BootChannels::validate(&config).unwrap())
    };
    let lookups = cutover::test_override::force_channel_lookups();
    let worker = boot("worker");
    recover().await;
    assert_eq!(posted(), [7]);
    cutover::install_channel_lookup(
        provider.as_str(),
        Arc::new(|channel| {
            Box::pin(async move {
                Ok((channel == 55)
                    .then(|| crate::domain::channel::ChannelInfo::thread_for_test(55, 50)))
            })
        }),
    );
    recover().await;
    assert_eq!(posted(), [7]);
    assert_eq!(*effects.0.lock().unwrap(), parent_settled);
    assert!(!idle_clear(root.path(), 55, child));
    drop(worker);
    let gateway = boot("gateway");
    recover().await;
    recover().await;
    assert_eq!(posted(), [7, 55]);
    assert_eq!(
        *effects.0.lock().unwrap(),
        BTreeMap::from([(100, (Some(execution), true)), (101, (Some(child), true))])
    );
    assert!(idle_clear(root.path(), 55, child));
    drop(gateway);
    drop(lookups);
    gate.close();
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn one_boot_pass_closes_an_orphan_before_the_pool_takes_back_its_connections_pg() {
    use crate::domain::provider::ProviderKind;
    use crate::services::tui_o::{channel_policy::BootChannels, cutover, ownership};
    use tokio::sync::Semaphore;

    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let setup = db.connect_and_migrate().await;
    let returns = Arc::new(Semaphore::new(0));
    let held = returns.clone();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(32)
        .after_release(move |_, _| {
            let held = held.clone();
            Box::pin(async move { Ok(held.acquire().await.is_ok()) })
        })
        .connect(&db.database_url)
        .await
        .unwrap();
    let provider = ProviderKind::Antigravity;
    let gate = ownership::gate(provider.as_str());
    let epoch = gate.acquired();
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "agents": [{"id":"fixture","name":"Fixture","channels":{"antigravity":{"id":"7","runtime":"tui"}}}],
        "tui_o":{"writer":{"channels":[7],"all_tui":false}}
    }))
    .unwrap();
    let _home = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
    let _host = crate::config::session_hosts::force_for_test(Some("agy-boot-fixture"), &[]);
    sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,instance_id)
        VALUES ('agy-boot-fixture-session','antigravity','idle','discord_channel','fixture','7','agy-boot-fixture')")
        .execute(&setup).await.unwrap();
    let execution = Uuid::new_v4();
    let relay = format!("ar/{}/relay", execution.simple());
    std::fs::create_dir_all(root.path().join(relay)).unwrap();
    let lease = turn_lease(7, 100);
    LiveReplay::reserve_recorded(
        root.path(),
        &gate,
        epoch,
        lease,
        (execution, &[], None),
        None,
    )
    .unwrap()
    .queue(
        crate::services::agy_acp::relay::output::RenderedActivity {
            notice: false,
            tool_end: None,
            ordinal: 0,
            piece: 0,
            body_offset: 0,
            payload: "stranded".into(),
        },
        true,
        None,
    )
    .unwrap();
    boot_recovery::scan_journal_custody(&provider).unwrap();
    boot_recovery::recover_pending(
        boot_recovery::RecoveryScope {
            root: root.path(),
            pool: &pool,
            provider: &provider,
            token_hash: "fixture",
        },
        None,
        std::future::ready(Some(Wire::default())),
        &Delivery,
        &Probe::default(),
        (
            |_| {
                std::future::ready(Ok(Some(boot_recovery::RecoveryTurn {
                    lease,
                    execution,
                    cancel: None,
                    restarted: true,
                    waiting: false,
                })))
            },
            |_| std::future::ready(Ok(false)),
        ),
        |_| Ok(None),
    )
    .await;
    assert!(unfinished(root.path(), 7).unwrap().is_empty());
    returns.close();
    gate.close();
    pool.close().await;
    setup.close().await;
    db.drop().await;
}

#[tokio::test]
async fn recorded_unsent_custody_releases_only_the_old_turn_and_wakes_its_next_input() {
    let root = tempfile::tempdir().unwrap();
    let lease = turn_lease(7, 100);
    let execution = Uuid::new_v4();
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let effects = Effects::default();
    effects.session.set(Some(lease));
    effects.active.set(Some(lease));
    effects.queued.set(true);
    let wire = Wire::default();
    let plan = LiveReplay::reserve_recorded(
        root.path(),
        &gate,
        epoch,
        lease,
        (execution, &[], None),
        None,
    )
    .unwrap()
    .seal_unsent(FailureCause::Other)
    .unwrap();
    assert!(plan.body.is_empty());
    let plans = recovery::sealed_plans(root.path(), 7, "antigravity").unwrap();
    assert_eq!(plans, [plan]);
    assert!(
        finish_recorded(
            root.path(),
            &gate,
            epoch,
            &plans[0],
            &wire,
            &Delivery,
            &effects
        )
        .await
        .unwrap()
    );
    assert!(
        recovery::sealed_plans(root.path(), 7, "antigravity")
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        wire.messages.lock().unwrap()[0].content,
        "-# 답변 실행 실패\n답을 끝까지 받지 못했어요. 잠시 뒤 다시 보내 주세요."
    );
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
    assert!(effects.session.get().is_none());
    assert!(effects.active.get().is_none());
    assert_eq!(effects.releases.get(), 1);
    assert_eq!(effects.wake_requests.get(), 1);
    assert_eq!(effects.claims.get(), 1);
}

#[tokio::test]
async fn vacant_bound_relay_recovers_an_unsent_reservation_after_epoch_loss() {
    use crate::services::agy_acp::relay::{Controller, Header, Relay, output};
    use crate::services::session_host::HostRecovery;
    use std::process::Stdio;

    await_within(
        async {
            let root = tempfile::tempdir_in("/tmp").unwrap();
            let dir = root.path().join("relay");
            let execution = Uuid::new_v4();
            let header = Header::new(7, execution, "fixture".into());
            let relay = Relay::create(&dir, header.clone()).unwrap();
            let child = tokio::process::Command::new("/bin/sh")
                .args(["-c", "IFS= read -r frame"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let task = tokio::spawn(relay.run(child));
            let old = turn_lease(7, 100);
            let gate = OwnershipGate::default();
            let epoch = gate.acquired();
            let mut reservation = LiveReplay::reserve_recorded(
                root.path(),
                &gate,
                epoch,
                old,
                (execution, &[], None),
                None,
            )
            .unwrap();
            let controller = Controller::attach(&dir, &header).await.unwrap();
            gate.lost();
            assert!(matches!(
                reservation.seal_unsent(FailureCause::Other),
                Err(Error::Authority)
            ));
            drop(reservation);
            let epoch = gate.acquired();
            record_custody_scan(root.path(), [7]);
            let port = Wire::default();
            let effects = Effects::default();
            effects.session.set(Some(old));
            effects.active.set(Some(old));
            effects.queued.set(true);
            let recover = || {
                recover_custody(
                    root.path(),
                    7,
                    (&dir, &header, Some(HostRecovery::SameExecution), None),
                    &gate,
                    &port,
                    &Delivery,
                    &effects,
                )
            };
            assert!(!recover().await.unwrap());
            assert_eq!(effects.session.get(), Some(old));
            assert_eq!(port.calls.load(Ordering::Relaxed), 0);
            drop(controller);
            while !recover().await.unwrap() {
                tokio::task::yield_now().await;
            }
            assert!(recover().await.unwrap());
            assert_eq!(port.calls.load(Ordering::Relaxed), 1);
            assert_eq!(
                port.messages.lock().unwrap()[0].content,
                "-# 답변 실행 실패\n답을 끝까지 받지 못했어요. 잠시 뒤 다시 보내 주세요."
            );
            assert!(effects.session.get().is_none());
            assert_eq!(effects.releases.get(), 1);
            assert_eq!(effects.wake_requests.get(), 1);
            assert_eq!(effects.claims.get(), 1);
            assert!(idle_clear(root.path(), 7, execution));

            let next = TurnLease {
                key: TurnKey {
                    id: id(101),
                    nonce: Uuid::new_v4(),
                    ..old.key
                },
                ..old
            };
            drop(
                LiveReplay::reserve_recorded(
                    root.path(),
                    &gate,
                    epoch,
                    next,
                    (execution, &[], None),
                    None,
                )
                .unwrap(),
            );
            effects.session.set(Some(next));
            let mut controller = Controller::attach(&dir, &header).await.unwrap();
            controller
                .intent(output::prompt_intent(next.key))
                .await
                .unwrap();
            drop(controller);
            while !recover().await.unwrap() {
                tokio::task::yield_now().await;
            }
            assert!(effects.session.get().is_none());
            assert_eq!(port.calls.load(Ordering::Relaxed), 2);
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        },
        WAIT_CAP,
    )
    .await;
}

#[tokio::test]
async fn recorded_seal_without_prompt_response_replays_failed_once_and_releases() {
    use crate::services::agy_acp::relay::{Action, Controller, Direction, Header, Relay, output};
    use std::process::Stdio;

    await_within(
        async {
            let root = tempfile::tempdir_in("/tmp").unwrap();
            let relay_dir = root.path().join("relay");
            let execution = Uuid::new_v4();
            let header = Header::new(7, execution, "fixture".into());
            let relay = Relay::create(&relay_dir, header.clone()).unwrap();
            let child = tokio::process::Command::new("/bin/sh")
                .args(["-c", "IFS= read -r prompt && IFS= read -r seal"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let running = tokio::spawn(relay.run(child));
            let lease = turn_lease(7, 100);
            let gate = OwnershipGate::default();
            let epoch = gate.acquired();
            drop(
                LiveReplay::reserve_recorded(
                    root.path(),
                    &gate,
                    epoch,
                    lease,
                    (execution, &[], None),
                    None,
                )
                .unwrap(),
            );
            let mut controller = Controller::attach(&relay_dir, &header).await.unwrap();
            let cause = controller
                .intent(output::prompt_intent(lease.key))
                .await
                .unwrap()
                .start;
            let frame = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "session/prompt",
                "params": {
                    "sessionId": execution.to_string(),
                    "prompt": [{ "type": "text", "text": "original" }]
                },
            });
            let mut raw = serde_json::to_vec(&frame).unwrap();
            raw.push(b'\n');
            controller
                .accept(Action {
                    key: output::prompt_action(lease.key),
                    cause,
                    members: Vec::new(),
                    direction: Direction::Request,
                    rpc_id: Some(1.into()),
                    raw,
                })
                .await
                .unwrap();
            let cause = controller
                .intent(serde_json::json!({ "kind": "complete_fixture" }))
                .await
                .unwrap()
                .start;
            let release_child = controller
                .accept(Action {
                    key: "complete-fixture".into(),
                    cause,
                    members: Vec::new(),
                    direction: Direction::Notification,
                    rpc_id: None,
                    raw: b"{\"jsonrpc\":\"2.0\",\"method\":\"fixture/complete\"}\n".to_vec(),
                })
                .await;
            if let Err(error) = release_child {
                assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
            }
            running.await.unwrap().unwrap();
            let prompt = output::recorded_prompt(&relay_dir, &header, lease.key)
                .unwrap()
                .unwrap();
            assert!(matches!(
                prompt.terminal,
                Some((_, output::RecordedTerminal::Exited))
            ));

            let port = Wire::default();
            let effects = Effects::default();
            effects.session.set(Some(lease));
            effects.active.set(Some(lease));
            effects.queued.set(true);
            record_custody_scan(root.path(), [7]);
            for _ in 0..2 {
                assert!(
                    recover_custody(
                        root.path(),
                        7,
                        (&relay_dir, &header, None, None),
                        &gate,
                        &port,
                        &Delivery,
                        &effects,
                    )
                    .await
                    .unwrap()
                );
            }
            assert_eq!(port.calls.load(Ordering::Relaxed), 1);
            assert_eq!(
                port.messages.lock().unwrap()[0].content,
                "-# 답변 실행 실패\n답을 끝까지 받지 못했어요. 잠시 뒤 다시 보내 주세요."
            );
            assert!(matches!(
                effects.calls.borrow().as_slice(),
                [Effect::SettleSession(Some(_), _), Effect::ReleaseLease]
            ));
            assert_eq!(effects.claims.get(), 1);
        },
        WAIT_CAP,
    )
    .await;
}

#[tokio::test]
async fn recorded_recovery_waits_for_the_live_controller_and_replies_to_its_pending_permission() {
    let (footer, _) = recover_permission_turn(None, &Effects::default()).await;
    assert!(footer.ends_with(" · Gemini (high) · 📦 37%"), "{footer}");
}

#[tokio::test]
async fn recorded_recovery_keeps_both_footer_times_when_controller_restarts_mid_turn() {
    use crate::services::turn_summary_line::{Footer, Model, Outcome, render};
    use chrono::{Duration, Utc};

    let sent = Utc::now() - Duration::minutes(8);
    let source = TranscriptSource {
        resumed: Vec::new(),
        typing_bot: Some("fixture".into()),
        session_key: "fixture".into(),
        logical_channel: 7,
        channel_name: None,
        dispatch_id: None,
        user_text: "original".into(),
        started_at: sent.to_rfc3339(),
        prompt_context: None,
        channel_context: true,
        default_usage_profile: false,
        usage_profile_id: None,
    };
    let (footer, (started, ended)) =
        recover_permission_turn(Some(source), &Effects::default()).await;
    assert_eq!(
        footer,
        render(
            Outcome::Completed,
            Footer {
                elapsed_ms: Some((ended - started).num_milliseconds().try_into().unwrap()),
                started: Some(started),
                ended: Some(ended),
                model: Model {
                    name: Some("Gemini"),
                    effort: Some("high"),
                    ..Model::default()
                },
                context_pct: Some(37),
                quota: None,
                cancelled_notice: None,
            }
        )
    );
}

#[tokio::test]
async fn recovered_agy_footer_keeps_elapsed_model_effort_context_and_enabled_quota_pg() {
    use crate::services::chat::runtime_store::usage_footer;
    use crate::services::turn_summary_line::assert_completed_footer;
    use chrono::{Duration, Local, Utc};

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let effects = Effects {
        usage_pool: Some(db.connect_and_migrate().await),
        ..Default::default()
    };
    let pool = effects.usage_pool.as_ref().unwrap();
    for (default_usage_profile, enabled, profile, age, expected) in [
        (true, true, "named", 1, false),
        (true, true, "default", 1, true),
        (true, false, "default", 1, false),
        (false, true, "default", 1, false),
        (true, true, "default", 16, false),
        (true, true, "default", -5, false),
    ] {
        let now = Utc::now();
        let reset = (now + Duration::hours(2)).timestamp();
        let data = serde_json::json!({"buckets":[
            {"name":"5h Gemini","limit":100,"used":31,"reset":reset},
            {"name":"7d Gemini","limit":100,"used":42,"reset":reset},
            {"name":"5h Claude·GPT","limit":100,"used":93,"reset":reset}
        ]});
        sqlx::query(
            "INSERT INTO rate_limit_cache(provider, profile_id, data, fetched_at)
                     VALUES ('antigravity', $1, $2, $3) ON CONFLICT (provider,profile_id)
                     DO UPDATE SET data=EXCLUDED.data, fetched_at=EXCLUDED.fetched_at",
        )
        .bind(profile)
        .bind(data.to_string())
        .bind((now - Duration::minutes(age)).timestamp())
        .execute(pool)
        .await
        .unwrap();
        usage_footer::update(Some(pool), 7, Some(enabled))
            .await
            .unwrap();
        let started = now - Duration::minutes(8);
        let source = TranscriptSource {
            resumed: Vec::new(),
            typing_bot: Some("fixture".into()),
            session_key: "fixture".into(),
            logical_channel: 7,
            channel_name: None,
            dispatch_id: None,
            user_text: "original".into(),
            started_at: if enabled {
                started
                    .with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            } else {
                started.to_rfc3339()
            },
            prompt_context: None,
            channel_context: true,
            default_usage_profile,
            usage_profile_id: None,
        };
        let (footer, _) = recover_permission_turn(Some(source), &effects).await;
        assert_completed_footer(&footer);
        assert!(footer.starts_with("-# ⏱️ 0초"), "{footer}");
        assert!(footer.contains(" · Gemini (high) · 📦 37%"), "{footer}");
        assert_eq!(
            footer.lines().count(),
            if expected { 2 } else { 1 },
            "{footer}"
        );
        if expected {
            assert!(footer.contains("\n-# 5h 31% · 7d 42% ("), "{footer}");
        }
    }
    db.drop().await;
}

#[tokio::test]
async fn recovering_historical_terminal_uses_recorded_eight_seconds_not_restart_clock() {
    let end: chrono::DateTime<chrono::Utc> = "2024-01-01T15:00:04Z".parse().unwrap();
    let started = end - chrono::Duration::seconds(8);
    let footer = recover_recorded_turn(started, Some(end), None, &Effects::default()).await;
    assert_eq!(footer, "-# ⏱️ 8초 (01/02 00:00)");
}

#[tokio::test]
async fn recovered_agy_footer_shows_usage_collected_after_the_turn_ended_pg() {
    use crate::services::chat::runtime_store::usage_footer;
    use chrono::{Duration, Utc};

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let effects = Effects {
        usage_pool: Some(db.connect_and_migrate().await),
        ..Default::default()
    };
    let pool = effects.usage_pool.as_ref().unwrap();
    usage_footer::update(Some(pool), 7, Some(true))
        .await
        .unwrap();
    let now = Utc::now();
    let data = serde_json::json!({"buckets":[{"name":"5h Gemini","limit":100,"used":31,
        "reset":(now + Duration::hours(2)).timestamp()}]});
    sqlx::query(
        "INSERT INTO rate_limit_cache(provider, profile_id, data, fetched_at)
         VALUES ('antigravity', 'default', $1, $2)",
    )
    .bind(data.to_string())
    .bind((now - Duration::seconds(5)).timestamp())
    .execute(pool)
    .await
    .unwrap();
    let end = now - Duration::seconds(30);
    for (started, terminal_at, elapsed) in [
        (end - Duration::seconds(8), Some(end), "-# ⏱️ 8초"),
        (now - Duration::minutes(8), None, "-# ⏱️ 8분"),
    ] {
        let footer =
            recover_recorded_turn(started, terminal_at, Some("gemini-demo-high"), &effects).await;
        assert!(footer.starts_with(elapsed), "{footer}");
        assert!(footer.contains("\n-# 5h 31% ("), "{footer}");
    }
    db.drop().await;
}

#[tokio::test]
async fn imessage_agy_screen_opener_preserves_the_settled_answer_pg() {
    use crate::db::imsg_reply::{channel, read_obligation};
    use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
    use crate::services::agents::input_result::imessage_answer;
    use crate::services::agy_acp::relay::{Header, output::recorded_prompt};
    use serde_json::json;
    let env = crate::config::TestRuntimeRootGuard::with_env_lock();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let start = chrono::Utc::now();
    let source = TranscriptSource {
        resumed: Vec::new(),
        typing_bot: Some("fixture".into()),
        session_key: "fixture".into(),
        logical_channel: 7,
        channel_name: None,
        dispatch_id: None,
        user_text: "original".into(),
        channel_context: true,
        started_at: start.to_rfc3339(),
        default_usage_profile: false,
        usage_profile_id: None,
        prompt_context: None,
    };
    let header = Header::new(7, Uuid::new_v4(), "fixture".into());
    let lease = turn_lease(7, 100);
    recorded_fixture_log(
        root,
        &header,
        lease.key,
        None,
        &[],
        (
            Some(start + chrono::Duration::seconds(8)),
            json!({"stopReason":"end_turn"}),
        ),
    );
    let mut prompt = recorded_prompt(&root.join("relay"), &header, lease.key)
        .unwrap()
        .unwrap();
    prompt.output.screen_inputs.push(0);
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let mut live = LiveReplay::reserve_recorded(
        root,
        &gate,
        epoch,
        lease,
        (header.execution_nonce, &[], Some(&source)),
        None,
    )
    .unwrap();
    live.capture(root, &prompt.output, prompt.terminal.as_ref())
        .unwrap();
    let plan = live.seal(&prompt, None, Default::default(), None).unwrap();
    drop(live);
    let effects = Effects::default();
    {
        let _role = env.set_value("ADK_IMESSAGE_CHANNEL", "owner");
        assert!(
            finish_recorded(
                root,
                &gate,
                epoch,
                &plan,
                &Wire::default(),
                &Delivery,
                &effects
            )
            .await
            .unwrap()
        );
    }
    let turn = "discord:7:100";
    let origin = "opening";
    let events = serde_json::to_value(effects.delivered_events.borrow().as_slice()).unwrap();
    sqlx::query("INSERT INTO session_transcripts(turn_id,channel_id,provider,events_json) VALUES ($1,'7','antigravity',$2)")
        .bind(turn).bind(events).execute(&pool).await.unwrap();
    let receipt = TurnReceipt {
        turn_id: turn,
        channel_id: "7",
        agent_id: None,
        provider: "antigravity",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &[origin.to_owned()],
        outcome: TerminalOutcome::Completed,
        confirmed_at: chrono::Utc::now(),
    };
    record_turn_receipt(&pool, &receipt).await.unwrap();
    channel::confirm(
        &pool,
        &json!({"channel":true,"person":7,"origin":origin,"agent":"fixture",
        "channel_id":"7","hash":"test","turn":turn,"target":{"provider":"antigravity"}}),
    )
    .await
    .unwrap();
    let row = read_obligation(&pool, origin).await.unwrap().unwrap();
    assert_eq!(
        imessage_answer(&pool, &row).await.as_deref(),
        Some("answer")
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn recorded_agy_tool_spans_match_live_settlement_and_journal_recovery_pg() {
    use crate::db::session_transcripts::{
        NativeTranscriptWrite, PersistSessionTranscript, SessionTranscriptEvent,
        SessionTranscriptEventKind::{Result, ToolResult, ToolUse},
        capture_native_transcript_revision, persist_native_completion_cas_db,
    };
    use crate::db::turns::{TerminalOutcome, TurnReceipt, discord_turn_id};
    use crate::services::agy_acp::relay::Header;
    use serde_json::json;

    let start = chrono::DateTime::from_timestamp_millis(1_700_000_000_000).unwrap();
    let at = |offset| start.timestamp_millis() + offset;
    let header = Header::new(7, Uuid::new_v4(), "fixture".into());
    let lease = turn_lease(7, 100);
    let source = TranscriptSource {
        resumed: Vec::new(),
        typing_bot: Some("fixture".into()),
        session_key: "fixture".into(),
        logical_channel: 7,
        channel_name: None,
        dispatch_id: None,
        user_text: "original".into(),
        channel_context: true,
        started_at: start.to_rfc3339(),
        default_usage_profile: false,
        usage_profile_id: None,
        prompt_context: None,
    };
    let usage = crate::db::turns::TurnTokenUsage {
        input_tokens: 15,
        cache_read_tokens: 3,
        cache_create_tokens: 2,
        output_tokens: 7,
    };
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let agent = "span-fixture";
    sqlx::query("INSERT INTO agents (id, name) VALUES ($1, $1)")
        .bind(agent)
        .execute(&pool)
        .await
        .unwrap();
    let mut normal = None;
    for recover in [false, true] {
        let lease = TurnLease {
            key: TurnKey {
                id: id(100 + u64::from(recover)),
                ..lease.key
            },
            ..lease
        };
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let open = |call_id| {
            json!({"sessionUpdate":"tool_call","toolCallId":call_id,
            "name":if call_id == "c" { " functions.Update_Steps " } else { "read_file" },"title":"read file","kind":"read","status":"in_progress",
            "rawInput":{"api_key":"fixture-credential-secret"}})
        };
        let completed = json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed",
            "rawOutput":{"text":"private output"}});
        recorded_fixture_log(
            root,
            &header,
            lease.key,
            Some("gemini-test"),
            &[
                (open("a"), Some(at(1000))),
                (open("b"), None),
                (open("a"), Some(at(2000))),
                (
                    json!({"sessionUpdate":"tool_call_update","toolCallId":"b","status":"failed",
                "rawOutput":{"text":"private output"}}),
                    Some(at(3000)),
                ),
                (open("c"), Some(at(3500))),
                (completed.clone(), Some(at(4000))),
                (completed.clone(), Some(at(5000))),
                (
                    json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"in_progress"}),
                    Some(at(6000)),
                ),
                (completed, Some(at(7000))),
            ],
            (
                Some(start + chrono::Duration::seconds(8)),
                json!({"stopReason":"end_turn","usage":{
            "inputTokens":20,"outputTokens":7,"totalTokens":27,"cachedReadTokens":3,"cachedWriteTokens":2}}),
            ),
        );
        let effects = Effects::default();
        settle_recorded_fixture(root, &header, lease, &source, recover, &effects).await;
        let states = crate::services::tui_o::store::agy_delivery::survey(root, 7).unwrap();
        let [state] = states.as_slice() else {
            panic!("expected one persisted turn")
        };
        let plan = Plan::restore(&state).unwrap();
        assert_eq!(state.ended, Some(Stage::Complete));
        let recorded = plan.stamp().recorded;
        assert_eq!(recorded.usage, Some(usage));
        assert_eq!(recorded.model.as_deref(), Some("gemini-test"));
        assert_eq!(effects.delivered_usage.get(), Some(usage));
        assert_eq!(recorded.tool_spans.len(), 3);
        let mut unplaced = (*recorded).clone();
        for span in &mut unplaced.tool_spans {
            span.ordinal = None;
            span.summary = None;
            span.ended = None;
            span.exit_code = None;
        }
        let unplaced = TranscriptMetadata::recorded(&unplaced).events;
        assert_eq!(
            unplaced
                .iter()
                .map(|event| (event.kind, event.span_id.as_deref(), event.is_error))
                .collect::<Vec<_>>(),
            [
                (ToolUse, Some("a"), false),
                (ToolResult, Some("a"), false),
                (ToolUse, Some("b"), false),
                (ToolResult, Some("b"), true),
                (ToolUse, Some("c"), false),
            ]
        );
        let corrupted = serde_json::to_value(state).unwrap();
        assert!(corrupted["version"].as_u64().unwrap() >= 9);
        let spans_json = corrupted["recorded"]["tool_spans"].to_string();
        assert!(
            !spans_json.contains("private output")
                && !spans_json.contains("fixture-credential-secret")
        );
        for field in ["offset_ms", "exec_ms", "ordinal"] {
            let mut corrupted = corrupted.clone();
            corrupted["recorded"]["tool_spans"][0][field] = 99.into();
            assert!(Plan::restore(&serde_json::from_value::<State>(corrupted).unwrap()).is_err());
        }
        let body = effects.transcript.borrow().clone().unwrap();
        let events = effects.delivered_events.borrow().clone();
        assert_eq!(events.len(), 6);
        let turn_id = discord_turn_id(lease.key.destination.get(), lease.key.id.get());
        let entry = PersistSessionTranscript {
            turn_id: &turn_id,
            session_key: Some(&source.session_key),
            channel_id: Some("7"),
            agent_id: Some(agent),
            provider: Some("antigravity"),
            user_message: &source.user_text,
            assistant_message: &body,
            events: &events,
            duration_ms: Some(8000),
            turn_started_at_millis: Some(at(0)),
        };
        for _ in 0..2 {
            let expected = capture_native_transcript_revision(&pool, &turn_id, "7")
                .await
                .unwrap();
            assert_eq!(
                persist_native_completion_cas_db(Some(&pool), entry.clone(), &[], true, &expected)
                    .await
                    .unwrap(),
                NativeTranscriptWrite::Committed
            );
        }
        let mut tx = pool.begin().await.unwrap();
        crate::services::agy_acp::steering::delivered(
            &mut tx,
            lease.key,
            header.execution_nonce,
            &TurnReceipt {
                turn_id: &turn_id,
                channel_id: "7",
                agent_id: None,
                provider: "antigravity",
                session_key: Some(&source.session_key),
                started_at: Some(&source.started_at),
                consumed_origin_ids: &[],
                outcome: TerminalOutcome::Completed,
                confirmed_at: start + chrono::Duration::seconds(8),
            },
            effects.delivered_usage.get(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let (stored_body, stored_events): (String, serde_json::Value) = sqlx::query_as(
            "SELECT assistant_message, events_json FROM session_transcripts WHERE turn_id = $1",
        )
        .bind(&turn_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored_body, "answer");
        let events: Vec<SessionTranscriptEvent> = serde_json::from_value(stored_events).unwrap();
        let tokens: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT input_tokens, cache_read_tokens, cache_create_tokens, output_tokens FROM turns WHERE turn_id = $1",
        ).bind(&turn_id).fetch_one(&pool).await.unwrap();
        assert_eq!(tokens, (15, 3, 2, 7));
        let detail =
            adk_runtime::services::transcript_view::get_transcript_pg(&pool, agent, &turn_id)
                .await
                .unwrap()
                .unwrap();
        let listed = adk_runtime::services::transcript_view::list_transcripts_page_pg(
            &pool,
            agent,
            adk_runtime::services::transcript_view::TranscriptListOptions::full(10, None),
        )
        .await
        .unwrap()
        .transcripts
        .into_iter()
        .find(|view| view.turn_id == turn_id)
        .unwrap();
        assert_eq!(detail.events, listed.events);
        let uses: Vec<_> = detail
            .events
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["kind"] == "tool_use")
            .collect();
        assert_eq!(uses[0]["span_id"], "a");
        assert_eq!(uses[0]["offset_ms"], 1000);
        assert_eq!(uses[1]["span_id"], "b");
        assert_eq!(uses[0]["exec_ms"], 3000);
        assert!(uses[1].get("exec_ms").is_none());
        assert!(uses[0].get("parent_span_id").is_none());
        assert_eq!(detail.model, listed.model);
        assert_eq!(detail.model.as_deref(), Some("gemini-test"));
        assert_eq!(
            (detail.input_tokens, listed.output_tokens),
            (Some(15), Some(7))
        );
        let offsets: Vec<_> = events.iter().filter_map(|event| event.offset_ms).collect();
        assert_eq!(offsets, [1000, 3500, 4000]);
        let [a, b, b_result, c, a_result, result] = events.as_slice() else {
            unreachable!()
        };
        assert_eq!(
            [a, b, b_result, c, a_result, result].map(|event| event.kind),
            [ToolUse, ToolUse, ToolResult, ToolUse, ToolResult, Result]
        );
        assert_eq!(a_result.span_id.as_deref(), Some("a"));
        assert_eq!(a_result.status.as_deref(), Some("completed"));
        assert_eq!(b_result.span_id.as_deref(), Some("b"));
        assert!(b_result.is_error);
        assert_eq!(a.span_id.as_deref(), Some("a"));
        assert_eq!(b.span_id.as_deref(), Some("b"));
        assert_eq!(c.span_id.as_deref(), Some("c"));
        assert_eq!(a.tool_name.as_deref(), Some("Read"));
        assert_eq!(b.tool_name.as_deref(), Some("Read"));
        assert_eq!(c.tool_name.as_deref(), Some("Update_Steps"));
        assert_eq!(a.offset_ms, Some(1000));
        assert_eq!(b.offset_ms, None);
        assert_eq!((a.exec_ms, b.exec_ms, c.exec_ms), (Some(3000), None, None));
        assert!(!a.is_error);
        assert_eq!(
            events
                .iter()
                .filter(|event| event.span_id == b.span_id && event.is_error)
                .count(),
            1
        );
        assert_eq!(a.status.as_deref(), Some("completed"));
        assert_eq!(b.status.as_deref(), Some("failed"));
        assert_eq!(result.content, "answer");
        assert_eq!(result.model.as_deref(), Some("gemini-test"));
        let events_json = serde_json::to_string(&events).unwrap();
        assert!(
            !events_json.contains("private output")
                && !events_json.contains("fixture-credential-secret")
        );
        if let Some(normal) = normal.as_ref() {
            assert_eq!(&events, normal);
        } else {
            normal = Some(events);
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn agy_transcript_keeps_public_activity_on_failure_without_raw_output_pg() {
    use crate::db::session_transcripts::SessionTranscriptEventKind::{
        Result, Thinking, ToolResult, ToolUse,
    };
    use crate::db::session_transcripts::{
        NativeTranscriptWrite, PersistSessionTranscript, capture_native_transcript_revision,
        persist_native_completion_cas_db,
    };
    use crate::services::agy_acp::relay::Header;
    use crate::services::tui_o::store::tool_card_switch::ToolCardSwitch;
    use serde_json::json;

    let config = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    crate::config_live_reload::install(crate::config::Config::default());
    let mut failed_events = None;
    for (stop, recover, visible) in [
        ("end_turn", false, true),
        ("end_turn", false, false),
        ("refusal", true, true),
        ("refusal", false, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let lease = turn_lease(7, 100);
        let key = lease.key;
        ToolCardSwitch::Thinking.set(root, 7, visible, 456).unwrap();
        ToolCardSwitch::Tool.set(root, 7, visible, 456).unwrap();
        let header = Header::new(7, Uuid::new_v4(), "fixture".into());
        let source = TranscriptSource {
            resumed: Vec::new(),
            typing_bot: Some("fixture".into()),
            session_key: "fixture".into(),
            logical_channel: 7,
            channel_name: None,
            dispatch_id: None,
            user_text: "read a fixture".into(),
            channel_context: true,
            started_at: "2024-01-01T00:00:00Z".into(),
            prompt_context: None,
            default_usage_profile: false,
            usage_profile_id: None,
        };
        recorded_fixture_log(
            root,
            &header,
            key,
            None,
            &[
                (
                    json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"생각 회귀 표본"}}),
                    None,
                ),
                (
                    json!({"sessionUpdate":"tool_call","toolCallId":"read","kind":"read","status":"in_progress",
              "rawInput":{"path":"user_guide.md","ignored":"private argument"}}),
                    None,
                ),
                (
                    json!({"sessionUpdate":"tool_call_update","toolCallId":"read","title":"private update title","status":"completed",
              "rawOutput":{"text":"private file content"},
              "content":[{"type":"content","content":{"type":"text","text":"private output item"}}]}),
                    None,
                ),
                (
                    json!({"sessionUpdate":"tool_call","toolCallId":"run","kind":"execute","status":"in_progress",
              "rawInput":{"CommandLine":"pwd"}}),
                    None,
                ),
                (
                    json!({"sessionUpdate":"tool_call_update","toolCallId":"run","status":"completed",
              "rawOutput":{"exitCode":7,"combined_output":"private command output"}}),
                    None,
                ),
                (
                    json!({"sessionUpdate":"tool_call_update","toolCallId":"run","status":"in_progress",
              "rawOutput":{"exitCode":0}}),
                    None,
                ),
                (
                    json!({"sessionUpdate":"tool_call","toolCallId":"unnamed","status":"pending"}),
                    None,
                ),
                (
                    json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"생각 회귀"}}),
                    None,
                ),
                (
                    json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":" 표본"}}),
                    None,
                ),
            ],
            (None, json!({"stopReason":stop})),
        );
        let effects = Effects::default();
        settle_recorded_fixture(root, &header, lease, &source, recover, &effects).await;
        let events = effects.delivered_events.borrow();
        let kinds: Vec<_> = events.iter().map(|event| event.kind).collect();
        let mut expected = vec![
            Thinking, ToolUse, ToolResult, ToolUse, ToolResult, ToolUse, Thinking,
        ];
        if stop == "end_turn" {
            expected.push(Result);
        }
        assert_eq!(kinds, expected);
        assert_eq!(events[0], SessionTranscriptEvent::redacted_thinking());
        assert_eq!(events[1].span_id.as_deref(), Some("read"));
        assert_eq!(events[1].summary.as_deref(), Some("user_guide.md"));
        assert_eq!(events[2].span_id, events[1].span_id);
        assert_eq!(events[2].status.as_deref(), Some("completed"));
        assert!(!events[2].is_error);
        assert_eq!(events[4].span_id.as_deref(), Some("run"));
        assert_eq!(events[4].status.as_deref(), Some("failed"));
        assert_eq!(events[4].content, "exit code 7");
        assert!(events[4].is_error);
        assert_eq!(events.iter().filter(|event| event.is_error).count(), 1);
        let stored = serde_json::to_string(&*events).unwrap();
        assert!(!stored.contains("private") && !stored.contains("생각 회귀"));
        if stop == "refusal" {
            failed_events = Some(events.to_vec());
        }
    }
    drop(config);
    let events = failed_events.unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let agent = "agy-failed-fixture";
    let turn = crate::db::turns::discord_turn_id(7, 100);
    sqlx::query("INSERT INTO agents (id, name) VALUES ($1, $1)")
        .bind(agent)
        .execute(&pool)
        .await
        .unwrap();
    let expected = capture_native_transcript_revision(&pool, &turn, "7")
        .await
        .unwrap();
    assert_eq!(
        persist_native_completion_cas_db(
            Some(&pool),
            PersistSessionTranscript {
                turn_id: &turn,
                session_key: Some("fixture"),
                channel_id: Some("7"),
                agent_id: Some(agent),
                provider: Some("antigravity"),
                user_message: "read a fixture",
                assistant_message: "",
                events: &events,
                duration_ms: None,
                turn_started_at_millis: Some(1_704_067_200_000),
            },
            &[],
            true,
            &expected
        )
        .await
        .unwrap(),
        NativeTranscriptWrite::Committed
    );
    let detail = adk_runtime::services::transcript_view::get_transcript_pg(&pool, agent, &turn)
        .await
        .unwrap()
        .unwrap();
    let list = adk_runtime::services::transcript_view::list_transcripts_page_pg(
        &pool,
        agent,
        adk_runtime::services::transcript_view::TranscriptListOptions::full(1, None),
    )
    .await
    .unwrap()
    .transcripts;
    assert_eq!(list[0].events, detail.events);
    assert_eq!(serde_json::to_value(&events).unwrap(), detail.events);
    assert!(
        adk_runtime::services::transcript_view::get_transcript_pg(&pool, "other-agent", &turn)
            .await
            .unwrap()
            .is_none()
    );
    pool.close().await;
    db.drop().await;
}

#[test]
fn answer_time_starts_at_its_own_first_request_after_failed_setup_and_media_retry() {
    use crate::services::agy_acp::relay::{
        Action, Direction, Header, Record, output, steering_tests::fixture_log_observed,
    };
    use serde_json::json;
    let second = chrono::Utc::now().timestamp() - 600;
    let at = |offset: i64| chrono::DateTime::from_timestamp(second + offset, 0).unwrap();
    let transcript = TranscriptSource {
        resumed: Vec::new(),
        typing_bot: None,
        session_key: "fixture".into(),
        logical_channel: 7,
        channel_name: None,
        dispatch_id: None,
        user_text: "original".into(),
        started_at: at(0).to_rfc3339(),
        prompt_context: None,
        channel_context: true,
        default_usage_profile: true,
        usage_profile_id: None,
    };
    let status = json!({"kind":"recorded_setup","method":"session/status"});
    let prompt = "session/prompt";
    for retried in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("relay");
        let header = Header::new(7, Uuid::new_v4(), "fixture".into());
        let key = turn_lease(7, 200).key;
        let action_key = output::prompt_action(key);
        let sessions = [Uuid::new_v4(), Uuid::new_v4()].map(|id| id.to_string());
        fixture_log_observed(&dir, &header, |append| {
            let raw = |value| format!("{value}\n").into_bytes();
            let mut send = |(epoch, id, offset): (u64, u64, i64),
                            (action_key, body): (String, serde_json::Value),
                            (method, session): (&str, &str),
                            reply: serde_json::Value| {
                let cause = append(Record::Intent { epoch, body }, None).start;
                let action = Action {
                    key: action_key,
                    cause,
                    members: Vec::new(),
                    direction: Direction::Request,
                    rpc_id: Some(id.into()),
                    raw: raw(json!({"jsonrpc":"2.0","id":id,"method":method,"params":{
                        "sessionId":session,"prompt":[{"type":"text","text":"original"}]}})),
                };
                let observed = at(offset).timestamp_millis();
                let sent = append(Record::Accepted { epoch, action }, Some(observed));
                append(
                    Record::WriteResult {
                        accepted_start: sent.start,
                        complete: true,
                        unsent: false,
                    },
                    None,
                );
                let mut frame = json!({"jsonrpc":"2.0","id":id});
                let field = if reply["code"].is_null() {
                    "result"
                } else {
                    "error"
                };
                frame[field] = reply;
                append(
                    Record::Inbound {
                        tool_images: Default::default(),
                        terminal_at: Some(at(100)),
                        raw: raw(frame),
                    },
                    None,
                );
            };
            let [first, second] = [&sessions[0], &sessions[1]];
            let setup = |id: u64| (format!("setup:{id}"), status.clone());
            let open = || json!({"status":"open"});
            let done = || json!({"stopReason":"end_turn"});
            send((1, 1, 5), setup(1), ("session/status", first), open());
            send((2, 2, 60), setup(2), ("session/status", first), open());
            let asked = (action_key.clone(), output::prompt_intent(key));
            if retried {
                let refused =
                    json!({"code":-32000,"message":"request inline media budget exceeded"});
                send((2, 3, 62), asked, (prompt, first), refused);
                send((2, 4, 80), setup(4), ("session/status", second), open());
                let mut body = output::prompt_intent(key);
                body["kind"] = json!("inline_media_recovery");
                let again = (format!("{action_key}:media"), body);
                send((2, 5, 90), again, (prompt, second), done());
            } else {
                send((2, 3, 62), asked, (prompt, first), done());
            }
            append(Record::Seal, None);
        });
        let mut answer = output::recorded_prompt(&dir, &header, key)
            .unwrap()
            .unwrap();
        let accepted = if retried { 90 } else { 62 };
        assert_eq!(answer.accepted_ms, Some(at(accepted).timestamp_millis()));
        let closing = |answer: &output::RecordedPrompt, own| {
            let (times, dated, _) = answer.closing(root.path(), own).unwrap();
            (times, dated)
        };
        let span = Some((at(60), at(100)));
        let own = || Some(transcript.clone());
        assert_eq!(closing(&answer, own()), (span, true), "retried={retried}");
        assert_eq!(closing(&answer, None), (span, false));
        answer.terminal_at = Some(at(59));
        assert_eq!(closing(&answer, own()), (None, true));
    }
}

fn recorded_fixture_log(
    root: &Path,
    header: &crate::services::agy_acp::relay::Header,
    key: TurnKey,
    model: Option<&str>,
    updates: &[(serde_json::Value, Option<i64>)],
    (terminal_at, result): (Option<chrono::DateTime<chrono::Utc>>, serde_json::Value),
) {
    use crate::services::agy_acp::relay::{
        Action, Direction, Record, output, steering_tests::fixture_log_observed,
    };
    use serde_json::json;
    let conversation = Uuid::new_v4().to_string();
    let raw = |value| format!("{value}\n").into_bytes();
    fixture_log_observed(&root.join("relay"), header, |append| {
        let cause = append(
            Record::Intent {
                epoch: 1,
                body: output::prompt_intent(key),
            },
            None,
        );
        let prompt = append(
            Record::Accepted {
                epoch: 1,
                action: Action {
                    key: output::prompt_action(key),
                    cause: cause.start,
                    members: Vec::new(),
                    direction: Direction::Request,
                    rpc_id: Some(1.into()),
                    raw: raw(
                        json!({"jsonrpc":"2.0","id":1,"method":"session/prompt","params":{
                    "sessionId":conversation,"prompt":[{"type":"text","text":"original"}]}}),
                    ),
                },
            },
            None,
        );
        append(
            Record::WriteResult {
                accepted_start: prompt.start,
                complete: true,
                unsent: false,
            },
            None,
        );
        let mut update = |update, observed_ms| {
            append(
                Record::Inbound {
                    tool_images: Default::default(),
                    terminal_at: None,
                    raw: raw(json!({"jsonrpc":"2.0","method":"session/update",
                    "params":{"sessionId":conversation,"update":update}})),
                },
                observed_ms,
            );
        };
        if let Some(model) = model {
            update(
                json!({"sessionUpdate":"config_option_update","configOptions":[
                {"id":"model","type":"select","currentValue":model,
                "options":[{"value":model,"name":"Gemini"}]}]}),
                None,
            );
        }
        for (value, observed_ms) in updates {
            update(value.clone(), *observed_ms);
        }
        if result["stopReason"] == "end_turn" {
            update(
                json!({"sessionUpdate":"agent_message_chunk",
                "content":{"type":"text","text":"answer"}}),
                None,
            );
        }
        append(
            Record::Inbound {
                tool_images: Default::default(),
                terminal_at,
                raw: raw(json!({"jsonrpc":"2.0","id":1,"result":result})),
            },
            None,
        );
        append(Record::Seal, None);
    });
}

#[tokio::test]
async fn recorded_start_in_the_same_second_keeps_buttons() {
    use crate::services::agy_acp::relay::{Header, output::recorded_prompt};
    use crate::services::tui_o::store::agy_delivery::survey;
    let second = 1_767_225_600_000i64;
    let snowflake = |ms: i64| ((second + ms - 1_420_070_400_000) as u64) << 22;
    let started = chrono::DateTime::from_timestamp_millis(second + 700).unwrap();
    let transcript = TranscriptSource {
        resumed: Vec::new(),
        typing_bot: Some("fixture".into()),
        session_key: "fixture".into(),
        logical_channel: 7,
        channel_name: None,
        dispatch_id: None,
        user_text: "original".into(),
        started_at: started
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
        prompt_context: None,
        channel_context: true,
        default_usage_profile: false,
        usage_profile_id: None,
    };
    for (recover, accepted) in [(false, Some(750)), (true, Some(750)), (true, None)] {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let header = Header::new(7, Uuid::new_v4(), "fixture".into());
        let lease = turn_lease(7, snowflake(200));
        recorded_fixture_log(
            root,
            &header,
            lease.key,
            None,
            &[],
            (None, serde_json::json!({"stopReason":"end_turn"})),
        );
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        let mut live = LiveReplay::reserve_recorded(
            root,
            &gate,
            epoch,
            lease,
            (header.execution_nonce, &[], Some(&transcript)),
            None,
        )
        .unwrap();
        let mut prompt = recorded_prompt(&root.join("relay"), &header, lease.key)
            .unwrap()
            .unwrap();
        prompt.accepted_ms = accepted.map(|ms| second + ms);
        live.capture(root, &prompt.output, prompt.terminal.as_ref())
            .unwrap();
        let mut steering = SteeredInputs::default();
        if recover {
            steering.joined.insert(snowflake(850));
        }
        let plan = live.seal(&prompt, None, steering, None).unwrap();
        drop(live);
        let plan = if recover {
            let state = &survey(root, 7).unwrap()[0];
            assert!(
                serde_json::to_value(state).unwrap()["recorded"]
                    .get("accepted_ms")
                    .is_none()
            );
            Plan::restore(state).unwrap()
        } else {
            plan
        };
        let wire = Wire::default();
        assert!(
            finish_recorded(
                root,
                &gate,
                epoch,
                &plan,
                &wire,
                &Delivery,
                &Effects::default()
            )
            .await
            .unwrap()
        );
        assert_eq!(
            wire.answers.lock().unwrap().as_slice(),
            &[(
                second + accepted.unwrap_or(200),
                recover.then_some(second + 850),
                Some(crate::db::turns::discord_turn_id(7, lease.key.id.get()))
            )]
        );
    }
}

async fn settle_recorded_fixture(
    root: &Path,
    header: &crate::services::agy_acp::relay::Header,
    lease: TurnLease,
    transcript: &TranscriptSource,
    recover: bool,
    effects: &Effects,
) -> Wire {
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let dir = root.join("relay");
    let mut live = LiveReplay::reserve_recorded(
        root,
        &gate,
        epoch,
        lease,
        (header.execution_nonce, &[], Some(transcript)),
        None,
    )
    .unwrap();
    let wire = Wire::default();
    if recover {
        drop(live);
        record_custody_scan(root, [7]);
        for _ in 0..2 {
            assert!(
                recover_custody(
                    root,
                    7,
                    (&dir, header, None, None),
                    &gate,
                    &wire,
                    &Delivery,
                    effects
                )
                .await
                .unwrap()
            );
        }
    } else {
        let prompt =
            crate::services::agy_acp::relay::output::recorded_prompt(&dir, header, lease.key)
                .unwrap()
                .unwrap();
        live.capture(root, &prompt.output, prompt.terminal.as_ref())
            .unwrap();
        let times = transcript.started_at.parse().ok().zip(prompt.terminal_at);
        let plan = live.seal(&prompt, times, Default::default(), None).unwrap();
        drop(live);
        assert!(
            finish_recorded(root, &gate, epoch, &plan, &wire, &Delivery, effects)
                .await
                .unwrap()
        );
    }
    wire
}

async fn recover_recorded_turn(
    started: chrono::DateTime<chrono::Utc>,
    terminal_at: Option<chrono::DateTime<chrono::Utc>>,
    usage_model: Option<&str>,
    effects: &Effects,
) -> String {
    use crate::services::agy_acp::relay::Header;

    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let lease = turn_lease(7, 100);
    let header = Header::new(7, Uuid::new_v4(), "fixture".into());
    recorded_fixture_log(
        root,
        &header,
        lease.key,
        usage_model,
        &[],
        (terminal_at, serde_json::json!({"stopReason":"end_turn"})),
    );
    let transcript = TranscriptSource {
        resumed: Vec::new(),
        typing_bot: Some("fixture".into()),
        session_key: "fixture".into(),
        logical_channel: 7,
        channel_name: None,
        dispatch_id: None,
        user_text: "original".into(),
        channel_context: true,
        started_at: started.to_rfc3339(),
        default_usage_profile: usage_model.is_some(),
        usage_profile_id: None,
        prompt_context: None,
    };
    let port = settle_recorded_fixture(root, &header, lease, &transcript, true, effects).await;
    let messages = port.messages.lock().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].content, "answer");
    messages[1].content.clone()
}

async fn recover_permission_turn(
    source: Option<TranscriptSource>,
    effects: &Effects,
) -> (String, crate::services::agy_acp::relay::output::AnswerTimes) {
    use crate::services::agy_acp::relay::{Action, Controller, Direction, Header, Relay, output};
    use crate::services::session_host::HostRecovery;
    use std::process::Stdio;

    await_within(async {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let relay_dir = root.path().join("relay");
        let execution = Uuid::new_v4();
        let header = Header::new(7, execution, "fixture".into());
        let relay = Relay::create(&relay_dir, header.clone()).unwrap();
        let child = tokio::process::Command::new("/bin/sh")
            .args(["-c", r#"IFS= read -r prompt || exit 1
printf '%s\n' '{"jsonrpc":"2.0","id":"permission","method":"session/request_permission","params":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7","toolCall":{"kind":"switch_mode","toolCallId":"exit"},"options":[{"kind":"allow_always","optionId":"exit-plan-bypass"},{"kind":"allow_once","optionId":"exit-plan-default"}]}}'
IFS= read -r reply || exit 2
case "$reply" in
  *'"id":"permission"'*'"optionId":"exit-plan-bypass"'*)
    printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7","update":{"sessionUpdate":"config_option_update","configOptions":[{"id":"model","type":"select","currentValue":"gemini-demo-high","options":[{"value":"gemini-demo-high","name":"Gemini"}]}]}}}'
    printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7","update":{"sessionUpdate":"usage_update","used":37,"size":100}}}'
    printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"recovered answer"}}}}'
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn"}}'
    ;;
  *) exit 3 ;;
esac"#])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let running = tokio::spawn(relay.run(child));
        let lease = turn_lease(7, 100);
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        drop(LiveReplay::reserve_recorded(
            root.path(), &gate, epoch, lease, (execution, &[], source.as_ref()), None,
        ).unwrap());
        let mut controller = Controller::attach(&relay_dir, &header).await.unwrap();
        let cause = controller.intent(output::prompt_intent(lease.key)).await.unwrap().start;
        controller.accept(Action {
            key: output::prompt_action(lease.key),
            cause,
            members: Vec::new(),
            direction: Direction::Request,
            rpc_id: Some(1.into()),
            raw: b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"7c9e6679-7425-40de-944b-e07fc1f90ae7\",\"prompt\":[{\"type\":\"text\",\"text\":\"original\"}]}}\n".to_vec(),
        }).await.unwrap();
        let mut end = controller.frontier().await.unwrap();
        let mut prefix = crate::services::agy_acp::relay::Prefix::open(&relay_dir, &header).unwrap();
        'permission: loop {
            while let Some(entry) = prefix.next_until(end).unwrap() {
                if let crate::services::agy_acp::relay::Record::Inbound { raw, .. } = entry.record
                    && serde_json::from_slice::<serde_json::Value>(&raw).unwrap()["method"]
                        == "session/request_permission"
                {
                    break 'permission;
                }
            }
            end = controller.after(end).await.unwrap();
        }

        let port = Wire::default();
        let releases = effects.releases.get();
        let calls = effects.calls.borrow().len();
        effects.session.set(Some(lease));
        effects.active.set(Some(lease));
        record_custody_scan(root.path(), [7]);
        let recover = || recover_custody(
            root.path(), 7, (&relay_dir, &header, Some(HostRecovery::SameExecution), None),
            &gate, &port, &Delivery, effects,
        );
        assert!(!recover().await.unwrap(), "live controller was stolen");
        assert_eq!(effects.calls.borrow().len(), calls);
        drop(controller);
        loop {
            if recover().await.unwrap() {
                break;
            }
            tokio::task::yield_now().await;
        }
        running.await.unwrap().unwrap();
        let prompt = output::recorded_prompt(&relay_dir, &header, lease.key).unwrap().unwrap();
        let accepted = prompt.accepted_ms.and_then(chrono::DateTime::from_timestamp_millis);
        let times = accepted.zip(prompt.terminal_at).expect("recorded prompt times");
        let messages = port.messages.lock().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].content, "recovered answer");
        assert_eq!(effects.releases.get(), releases + 1);
        (messages[1].content.clone(), times)
    }, WAIT_CAP).await
}

const RECORDED_USAGE: crate::db::turns::TurnTokenUsage = crate::db::turns::TurnTokenUsage {
    input_tokens: 120,
    cache_create_tokens: 0,
    cache_read_tokens: 32,
    output_tokens: 9000,
};

fn recorded_twenty_chunk_turn() -> (tempfile::TempDir, TurnLease, String, Plan) {
    use crate::services::tui_o::store::agy_delivery::Journal;

    let root = tempfile::tempdir().unwrap();
    let lease = turn_lease(7, 100);
    let execution = Uuid::new_v4();
    let body: String = ('A'..='T')
        .flat_map(|marker| std::iter::repeat_n(marker, 1_950))
        .collect();
    let plan = Plan::record(
        Seal {
            steered: Vec::new(),
            key: lease.key,
            last_seq: 80,
            terminal: Terminal::Done {
                conversation: execution,
                sha256: hash(&body),
                body: body.clone(),
                split_version: 1,
                posted: 0,
            },
        },
        None,
        Some(DONE_FOOTER.into()),
        Some(RECORDED_USAGE),
    )
    .unwrap();
    assert_eq!(plan.body.len(), 20);
    Journal::live_for(
        root.path(),
        lease,
        (execution, &[], None),
        None,
        Some("antigravity"),
    )
    .unwrap()
    .seal(plan.stamp())
    .unwrap();
    (root, lease, body, plan)
}

#[tokio::test]
async fn only_the_first_agy_text_replies_to_the_original_discord_message() {
    use crate::services::agy_acp::relay::output::{Activity, Tool, TurnOutput};
    use crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE;
    use crate::services::tui_o::store::agy_delivery::Journal;

    let rest: String = ["가", "나"].map(|text| text.repeat(1_950)).concat();
    for (message, spoken) in [
        (100, ""),
        (100, "먼저 확인합니다."),
        (SYNTHETIC_KEY_BASE + 2, ""),
        (SYNTHETIC_KEY_BASE + 2, "먼저 확인합니다."),
    ] {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let lease = turn_lease(7, message);
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        let execution = Uuid::new_v4();
        let recorded = (execution, [].as_slice(), None);
        let wire = Wire::default();
        let mut live =
            LiveReplay::reserve_recorded(root, &gate, epoch, lease, recorded, None).unwrap();
        let mut output = TurnOutput::default();
        output.body.push_str(spoken);
        output
            .activity
            .push((spoken.len(), Activity::Tool("one".into())));
        let tool = {
            let mut tool = Tool::default();
            tool.kind = Some("execute".into());
            tool.command = Some("pwd".into());
            tool
        };
        output.tools.insert("one".into(), tool);
        live.capture(root, &output, None).unwrap();
        live.drain_all(&wire, &Delivery).await.unwrap();
        drop(live);

        let body = format!("{spoken}{rest}");
        let seal = Seal {
            steered: Vec::new(),
            key: lease.key,
            last_seq: 8,
            terminal: Terminal::Done {
                conversation: execution,
                sha256: hash(&body),
                body,
                split_version: super::plan::DONE_SPLIT_VERSION,
                posted: spoken.len(),
            },
        };
        let plan = Plan::record(seal, None, Some(DONE_FOOTER.into()), None).unwrap();
        assert!(plan.body.len() > 1);
        Journal::live_for(root, lease, recorded, None, None)
            .unwrap()
            .seal(plan.stamp())
            .unwrap();
        let effects = Effects::default();
        assert!(
            finish_recorded(root, &gate, epoch, &plan, &wire, &Delivery, &effects)
                .await
                .unwrap()
        );
        let first = if spoken.is_empty() {
            plan.body[0].payload.as_str()
        } else {
            spoken
        };
        let posts = contents(&wire);
        assert_eq!(posts.iter().filter(|text| *text == first).count(), 1);
        let expected = (message == 100).then(|| (first.to_owned(), message));
        assert_eq!(*wire.replies.lock().unwrap(), Vec::from_iter(expected));
    }
}

#[tokio::test]
async fn contended_journals_stay_pending_while_unlocked_turns_settle_once() {
    use crate::services::agy_acp::relay::Header;

    let (temp, lease, _, plan) = recorded_twenty_chunk_turn();
    let root = temp.path();
    let execution = unfinished(root, 7).unwrap()[0].execution;
    let header = Header::new(7, execution, "fixture".into());
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let port = Wire::default();
    let effects = Effects::default();
    effects.active.set(Some(lease));
    let sibling = TurnLease {
        key: TurnKey {
            id: id(101),
            nonce: Uuid::new_v4(),
            ..lease.key
        },
        ..lease
    };
    let mut active =
        LiveReplay::reserve_recorded(root, &gate, epoch, sibling, (execution, &[], None), None)
            .unwrap();
    let replay = Replay::recover_recorded(root, &gate, epoch, &plan).unwrap();
    record_custody_scan(root, [7]);
    let relay = (root, &header, None, None);
    let recover = || recover_custody(root, 7, relay, &gate, &port, &Delivery, &effects);
    let finish = || finish_recorded(root, &gate, epoch, &plan, &port, &Delivery, &effects);
    let counts = || (port.posts(), effects.releases.get());
    assert!(!recover().await.unwrap());
    assert!(!finish().await.unwrap());
    assert_eq!(counts(), (0, 0));
    assert!(effects.calls.borrow().is_empty());
    assert!(
        unfinished(root, 7)
            .unwrap()
            .iter()
            .any(|t| t.lease == sibling && !t.sealed)
    );
    active.seal_unsent(FailureCause::Other).unwrap();
    drop(active);
    assert!(!recover().await.unwrap());
    assert_eq!(counts(), (1, 0));
    let pending = unfinished(root, 7).unwrap();
    assert!(matches!(pending.as_slice(), [turn] if turn.lease == lease && turn.sealed));
    drop(replay);
    let lock = root.join("o_store/7/agy-delivery/antigravity/100.lock");
    std::fs::remove_file(&lock).unwrap();
    std::fs::create_dir(&lock).unwrap();
    for (result, step) in [
        (recover().await, "agy activity custody held:"),
        (finish().await, "agy replay custody held:"),
    ] {
        assert!(matches!(result, Err(StoreError::Rejected(message)) if message.starts_with(step)));
    }
    assert_eq!(counts(), (1, 0));
    std::fs::remove_dir(&lock).unwrap();
    assert!(recover().await.unwrap());
    let completed = (plan.body.len() + 2, 1);
    assert_eq!(counts(), completed);
    let calls = effects.calls.borrow().len();
    assert!(recover().await.unwrap());
    assert_eq!(counts(), completed);
    assert_eq!(effects.calls.borrow().len(), calls);
    assert!(unfinished(root, 7).unwrap().is_empty());
}

#[tokio::test]
async fn recorded_post_alarm_stays_until_exact_evidence_without_any_repost() {
    use crate::services::tui_o::alarm::{AlarmHealth, AlarmRouter};
    let (root, lease, body, plan) = recorded_twenty_chunk_turn();
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let health = Arc::new(AlarmHealth::default());
    let wire = Wire {
        alarms: Some(AlarmRouter::new(None, None, health.clone())),
        ..Wire::default()
    };
    let effects = Effects::default();
    effects.session.set(Some(lease));
    effects.active.set(Some(lease));
    effects.queued.set(true);
    *wire.next.lock().unwrap() = Some(Post::Unknown("missing ACK".into()));
    assert!(
        !finish_recorded(root.path(), &gate, epoch, &plan, &wire, &Delivery, &effects)
            .await
            .unwrap()
    );
    drop(plan);
    let saved = wire.messages.lock().unwrap().pop().unwrap();
    let state = crate::services::tui_o::store::agy_delivery::survey(
        root.path(),
        lease.key.destination.get(),
    )
    .unwrap()
    .into_iter()
    .find(|state| state.lease() == lease)
    .unwrap();
    assert!(
        matches!(state.recorded_source().unwrap().0.terminal, Terminal::Done { body: kept, .. } if kept == body)
    );
    let plan = Plan::restore(&state).unwrap();
    let reopened = Replay::recover_recorded(root.path(), &gate, epoch, &plan).unwrap();
    assert!(reopened.journal.retained_post_source(None));
    drop(reopened);
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
    let finish = || finish_recorded(root.path(), &gate, epoch, &plan, &wire, &Delivery, &effects);
    assert!(!finish().await.unwrap());
    assert!(!finish().await.unwrap());
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        health.current_at(std::time::Instant::now()),
        ["tui_o:agy_delivery_unconfirmed_post:7"]
    );
    assert_eq!(effects.active.get(), Some(lease));
    wire.messages.lock().unwrap().push(saved);
    assert!(finish().await.unwrap());
    assert_eq!(wire.calls.load(Ordering::Relaxed), 21);
    let messages = wire.messages.lock().unwrap();
    assert_eq!(messages.len(), 21);
    assert_eq!(
        messages[..20]
            .iter()
            .map(|message| message.content.as_str())
            .collect::<String>(),
        body
    );
    assert_eq!(messages[20].content, DONE_FOOTER);
    assert!(health.current_at(std::time::Instant::now()).is_empty());
    assert_eq!(effects.releases.get(), 1);
}

#[tokio::test]
async fn recorded_finish_reports_held_then_delivers_all_twenty_chunks_once() {
    let (root, lease, body, plan) = recorded_twenty_chunk_turn();
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let health = Arc::<crate::services::tui_o::alarm::AlarmHealth>::default();
    let port = Wire {
        alarms: Some(crate::services::tui_o::alarm::AlarmRouter::new(
            None,
            None,
            health.clone(),
        )),
        ..Wire::default()
    };
    let raised = || health.current_at(std::time::Instant::now());
    let effects = Effects::default();
    effects.session.set(Some(lease));
    effects.active.set(Some(lease));
    effects.queued.set(true);
    *port.next.lock().unwrap() = Some(Post::NotSent("fixture refusal".into()));
    assert!(
        !finish_recorded(root.path(), &gate, epoch, &plan, &port, &Delivery, &effects)
            .await
            .unwrap()
    );
    assert!(effects.calls.borrow().is_empty());
    assert_eq!(effects.active.get(), Some(lease));
    assert!(port.messages.lock().unwrap().is_empty());
    assert!(raised().is_empty());
    let mut replay = Replay::recover_recorded(root.path(), &gate, epoch, &plan).unwrap();
    replay.advance(&port, &Delivery, &effects).await.unwrap();
    drop(replay);
    port.other_bot.store(true, Ordering::Relaxed);
    assert!(
        !finish_recorded(root.path(), &gate, epoch, &plan, &port, &Delivery, &effects)
            .await
            .unwrap()
    );
    assert_eq!(raised(), ["tui_o:agy_delivery_unconfirmed_post:7"]);
    port.other_bot.store(false, Ordering::Relaxed);
    assert!(
        finish_recorded(root.path(), &gate, epoch, &plan, &port, &Delivery, &effects)
            .await
            .unwrap()
    );
    assert!(raised().is_empty());
    let messages = port.messages.lock().unwrap();
    assert_eq!(messages.len(), 21);
    assert_eq!(
        messages[..20]
            .iter()
            .map(|message| message.content.as_str())
            .collect::<String>(),
        body
    );
    assert_eq!(messages[20].content, DONE_FOOTER);
    assert_eq!(effects.releases.get(), 1);
    assert_eq!(effects.claims.get(), 1);
}

#[tokio::test]
async fn restart_after_long_send_debt_clear_before_terminal_mirror_does_not_repost() {
    let (root, lease, body, plan) = recorded_twenty_chunk_turn();
    let wire = Wire::default();
    let effects = Effects {
        session: Cell::new(Some(lease)),
        active: Cell::new(Some(lease)),
        queued: Cell::new(true),
        ..Effects::default()
    };
    {
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        let mut replay = Replay::recover_recorded(root.path(), &gate, epoch, &plan).unwrap();
        for _ in 0..(plan.body.len() * 2 + 8) {
            if replay.journal.state().receipts.len() == plan.body.len() {
                break;
            }
            assert_eq!(
                replay.advance(&wire, &Delivery, &effects).await.unwrap(),
                Progress::More
            );
        }
    }
    drop(plan);

    let states = crate::services::tui_o::store::agy_delivery::survey(
        root.path(),
        lease.key.destination.get(),
    )
    .unwrap();
    let [cut] = states.as_slice() else {
        panic!("expected one persisted turn")
    };
    assert_eq!(cut.receipts.len(), 20);
    assert!(cut.attempt.is_none() && cut.ended.is_none() && cut.footer.is_none());
    assert!(effects.calls.borrow().is_empty());
    assert_eq!(effects.wake_requests.get(), 0);
    assert_eq!(wire.calls.load(Ordering::Relaxed), 20);
    {
        let posts = wire.messages.lock().unwrap();
        assert!(
            cut.receipts
                .iter()
                .map(|r| r.message)
                .eq(posts.iter().map(|p| p.id))
        );
        assert!(posts.iter().all(|p| p.content != DONE_FOOTER));
    }

    let restored = Plan::restore(&cut).unwrap();
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let mut replay = Replay::recover_recorded(root.path(), &gate, epoch, &restored).unwrap();
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More
    );
    assert_eq!(replay.journal.state().ended, Some(Stage::Footer));
    finish(&mut replay, &wire, &effects).await;
    assert_eq!(replay.journal.state().ended, Some(Stage::Complete));
    let posts = wire.messages.lock().unwrap();
    assert_eq!(wire.calls.load(Ordering::Relaxed), 21);
    assert_eq!(posts.len(), 21);
    assert_eq!(
        posts[..20]
            .iter()
            .map(|p| p.content.as_str())
            .collect::<String>(),
        body
    );
    assert_eq!(posts[20].content, DONE_FOOTER);
    assert_eq!(effects.delivered_usage.get(), Some(RECORDED_USAGE));
    assert_eq!(effects.session_tokens.get(), Some(152));
    assert_eq!(effects.session.get(), None);
    assert_eq!(effects.releases.get(), 1);
    assert_eq!(effects.claims.get(), 1);
}

#[tokio::test]
async fn exact_replay_keeps_v4_footer_bytes_after_custody_is_reopened() {
    for (footer, title) in [
        ("-# 완료 · Gemini · 5h 27%", None),
        (
            "-# 답변 실행 실패\n작업 창이 닫혀 답을 끝까지 받지 못했어요. 같은 대화를 이어가려면 다시 보내 주세요.",
            Some("답변 중단"),
        ),
        (
            "-# 완료\n-# 전달됐는지 확인하지 못했어요.",
            Some("전달 확인"),
        ),
        (
            "-# 완료\n-# 최근 대화 3개를 불러왔어요. 따로 하실 일은 없어요.",
            Some("새 대화"),
        ),
    ] {
        replay_footer(footer, title).await;
    }
}

async fn replay_footer(footer: &str, title: Option<&str>) {
    let fixture = Fixture::new();
    let output = "one recorded Antigravity answer";
    let plan = Plan::record(
        Seal {
            steered: vec![101],
            key: fixture.key,
            last_seq: 80,
            terminal: Terminal::Done {
                conversation: fixture.key.nonce,
                body: output.into(),
                sha256: hash(output),
                split_version: 1,
                posted: 0,
            },
        },
        None,
        Some(footer.into()),
        None,
    )
    .unwrap();
    let mut store = fixture.open_store();
    let wire = Wire::default();
    let effects = Effects::default();
    let mut replay = fixture.replay(&mut store, &plan);
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More,
    );
    drop(replay);
    let path = fixture.pane_dir().join("100.json");
    let first: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(first["version"], 5);
    assert_eq!(first["recorded"]["footer"], footer);
    let state = serde_json::from_value::<State>(first.clone()).unwrap();
    let restored = Plan::restore(&state).unwrap();
    assert_eq!(restored.footer.payload.as_bytes(), footer.as_bytes());
    assert_eq!(restored.fingerprint, plan.fingerprint);
    assert_eq!(restored.stamp().recorded.steered, [101]);
    let mut changed = first.clone();
    changed["recorded"]["steered"] = serde_json::json!([102]);
    assert!(Plan::restore(&serde_json::from_value::<State>(changed).unwrap()).is_err());
    let mut altered = first;
    altered["recorded"]["footer"] = "-# 완료 · Gemini · 5h 99%".into();
    assert!(Plan::restore(&serde_json::from_value::<State>(altered).unwrap()).is_err());
    let mut replay =
        Replay::recover(&mut store, &fixture.gate, fixture.epoch(), &restored).unwrap();
    finish(&mut replay, &wire, &effects).await;
    let messages = wire.messages.lock().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].content, output);
    assert_eq!(messages[1].content, footer);
    assert_eq!(*wire.titles.lock().unwrap(), [None, title]);
}

#[tokio::test]
async fn no_reply_only_turn_posts_only_its_footer() {
    use crate::services::agy_acp::relay::{Action, Controller, Direction, Header, Relay, output};
    use std::process::Stdio;

    let session = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
    for (chunks, rendered) in [
        (
            "[System Message]: task\n> app@1.0.0 build\n> tsc\n[End System Message]\nCurrent local time: 09:30\nNO_REPLY",
            None,
        ),
        (
            "[System Message]: task\n```\nlog\n[End System Message]\n[System Message]: next\n[End System Message]\n상태 `정상`",
            Some("상태 `정상`"),
        ),
        (
            "[System Message]: 경로 `log\n[End System Message]\n상태 `정상`",
            Some("상태 `정상`"),
        ),
        (
            "[System Message]: a\n[End System Message]\nCurrent local time: 09:30[System Message]: b\nlog\n[End System Message]\nCurrent local time: 09:31NO_REPLY",
            None,
        ),
        ("NO_REPLY", None),
        (" no_reply\nNO_REPLY\n", None),
        ("NO_REPLY 이유", Some("NO_REPLY 이유")),
        (
            "[System Message]: event [End System Message]\nCurrent local time: 09:30\n\n실제 본문",
            Some("실제 본문"),
        ),
        (
            "[System Message]:\r\ninternal\r\n[End System Message]\r\nCurrent local time: 09:30\r\nNO_REPLY",
            None,
        ),
        (
            "[System Message]: event [End System Message]\nCurrent local time: 09:30",
            None,
        ),
        (
            "[System Message]: 줄은 [End System Message]로 끝납니다.",
            Some("[System Message]: 줄은 [End System Message]로 끝납니다."),
        ),
        (
            "이전\n[System Message]: a [End System Message]\n[System Message]: b [End System Message]\n다음",
            Some("이전\n다음"),
        ),
        (
            "[System Message]: a [End System Message]\n\nCurrent local time: 예시",
            Some("Current local time: 예시"),
        ),
        (
            "[System Message]: 끝 표지 없음\n보존",
            Some("[System Message]: 끝 표지 없음\n보존"),
        ),
        (
            "예시 [System Message]: a [End System Message]",
            Some("예시 [System Message]: a [End System Message]"),
        ),
        (
            "~~~text\n[System Message]: a [End System Message]\nCurrent local time: 예시\n~~~",
            Some(
                "~~~text\n[System Message]: a [End System Message]\nCurrent local time: 예시\n~~~",
            ),
        ),
        (
            "[설계](file:///tmp/design.md), [코드](file:///tmp/a(b).rs#L8) · [범위](file:///tmp/r.rs#L9-L12) · [웹](https://example.org/#L8) · [HTTP](http://example.org) · `[예시](file:///tmp/x)`",
            Some(
                "`설계`, `코드:8` · `범위:9` · [웹](https://example.org/#L8) · [HTTP](http://example.org) · `[예시](file:///tmp/x)`",
            ),
        ),
        (
            "[a.rs:190](file:///tmp/a.rs#L190) · ![화면](file:///tmp/s.png) · [![x](file:///tmp/x) ![y](file:///tmp/y)](file:///tmp/z)",
            Some("`a.rs:190` · `화면` · `x y`"),
        ),
    ].into_iter().map(|(text, expected)| (vec![(None, text)], expected)).chain([(
        vec![(Some("step-10"), "QUEUE_10196_A_OK"), (Some("step-12"), "QUEUE_10196_B_OK")],
        Some("QUEUE_10196_A_OK\nQUEUE_10196_B_OK"),
    )]) {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let relay_dir = root.path().join("relay");
        let execution = Uuid::new_v4();
        let header = Header::new(7, execution, "fixture".into());
        let relay = Relay::create(&relay_dir, header.clone()).unwrap();
        let frames = chunks.iter().map(|(message, text)| serde_json::json!({
            "jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": session,
                "update": {
                    "sessionUpdate": "agent_message_chunk", "messageId": message,
                    "content": { "type": "text", "text": text }
                }
            }
        }).to_string()).collect::<Vec<_>>().join("\n");
        let end = r#"{"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn"}}"#;
        let child = tokio::process::Command::new("/bin/sh")
            .args([
                "-c",
                r#"IFS= read -r prompt; printf '%s\n' "$1" "$2"; IFS= read -r hold"#,
                "agy",
            ])
            .args([frames.as_str(), end])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let running = tokio::spawn(relay.run(child));
        let lease = turn_lease(7, 100);
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        let mut live = LiveReplay::reserve_recorded(
            root.path(),
            &gate,
            epoch,
            lease,
            (execution, &[], None),
            None,
        )
        .unwrap();
        let mut controller = Controller::attach(&relay_dir, &header).await.unwrap();
        let cause = controller
            .intent(output::prompt_intent(lease.key))
            .await
            .unwrap()
            .start;
        let request = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "session/prompt", "params": {
                "sessionId": session,
                "prompt": [{ "type": "text", "text": "original" }]
            }
        });
        controller
            .accept(Action {
                key: output::prompt_action(lease.key),
                cause,
                members: Vec::new(),
                direction: Direction::Request,
                rpc_id: Some(1.into()),
                raw: format!("{request}\n").into_bytes(),
            })
            .await
            .unwrap();
        let prompt = await_within(
            async {
                let mut end = controller.frontier().await.unwrap();
                loop {
                    let prompt = output::recorded_prompt(&relay_dir, &header, lease.key).unwrap();
                    if let Some(prompt) = prompt.filter(|prompt| prompt.terminal.is_some()) {
                        break prompt;
                    }
                    end = controller.after(end).await.unwrap();
                }
            },
            WAIT_CAP,
        )
        .await;
        let plan = live.seal(&prompt, None, Default::default(), None).unwrap();
        let sealed = plan.done_body().unwrap();
        if let Some(rendered) = rendered {
            assert_eq!(sealed, rendered);
        } else {
            assert!(crate::utils::format::is_no_reply_only(sealed));
        }
        drop(live);
        let wire = Wire::default();
        assert!(
            finish_recorded(
                root.path(),
                &gate,
                epoch,
                &plan,
                &wire,
                &Delivery,
                &Effects::default(),
            )
            .await
            .unwrap()
        );
        let messages = wire.messages.lock().unwrap();
        let posts: Vec<_> = messages.iter().map(|m| m.content.as_str()).collect();
        let footer = plan.footer.payload.as_str();
        let expected: Vec<_> = rendered.into_iter().chain([footer]).collect();
        assert_eq!(posts, expected, "{chunks:?}");
        running.abort();
    }
}

#[test]
fn posted_v1_no_reply_journal_does_not_block_the_next_turn() {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let nonce = "14ba134f-3da8-4e80-81e6-e294c4908d19";
    let execution = Uuid::new_v4();
    let saved = serde_json::json!({
        "version": 5,
        "key": { "destination": 7, "id": 100, "nonce": nonce },
        "revision": 1,
        "fingerprint": [
            108, 57, 167, 108, 113, 212, 193, 179, 84, 186, 65, 238, 22, 239, 97, 35, 0, 118,
            176, 172, 184, 140, 108, 102, 58, 67, 205, 22, 229, 207, 202, 138
        ],
        "last_seq": 8,
        "recorded": {
            "terminal": { "Done": {
                "conversation": nonce,
                "body": "NO_REPLY",
                "sha256": hash("NO_REPLY"),
                "split_version": 1
            } },
            "output_origin": null,
            "footer": "-# 완료 · Gemini · 12초"
        },
        "receipts": [{ "message": 201, "bot": 99 }],
        "footer": { "message": 202, "bot": 99 },
        "attempt": null,
        "ended": "Complete",
        "live": { "execution_nonce": execution, "origin": null, "cards": [] }
    });
    std::fs::create_dir_all(fixture.recorded_dir()).unwrap();
    std::fs::write(
        fixture.recorded_dir().join("100.json"),
        serde_json::to_vec(&saved).unwrap(),
    )
    .unwrap();
    record_custody_scan(root, [7]);
    assert!(recovery::idle_scan_complete(root));
    assert!(idle_clear(root, 7, execution));
}

#[tokio::test]
async fn receipt_write_rejection_recovers_the_exact_post() {
    let fixture = Fixture::new();
    let plan = fixture.plan("short answer");
    let wire = Wire::default();
    let effects = Effects::default();
    let mut store = fixture.open_store();
    let mut replay = fixture.replay(&mut store, &plan);
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More
    );
    wire.history_access_denied.store(true, Ordering::Relaxed);
    assert!(matches!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::Held(_)
    ));
    assert_eq!(wire.calls.load(Ordering::Relaxed), 0);
    wire.history_access_denied.store(false, Ordering::Relaxed);
    reject_first_receipt(&fixture, &mut replay, &wire, &effects).await;
    wire.append_unrelated(fixture.key.destination.get(), HISTORY_PAGE - 1);
    drop(replay);
    let mut store = fixture.open_store();
    let mut replay = fixture.replay(&mut store, &plan);
    wire.history_access_denied.store(true, Ordering::Relaxed);
    assert!(matches!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::UnconfirmedPost(UnconfirmedPost {
            reason: "history_unavailable",
            ..
        })
    ));
    assert_eq!(replay.confirmed_bytes(), 0);
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
    wire.history_access_denied.store(false, Ordering::Relaxed);
    finish(&mut replay, &wire, &effects).await;
    assert_eq!(wire.calls.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn restart_confirms_first_synthetic_turn_piece_in_busy_discord_history() {
    let mut fixture = Fixture::new();
    fixture.key.id = id(1 << 63);
    fixture.lease.key = fixture.key;
    let plan = fixture.plan(&"long answer\n".repeat(400));
    assert!(plan.body.len() > 1);
    let wire = Wire::default();
    let prior = HISTORY_PAGE * MAX_PAGES + 1;
    wire.append_unrelated(fixture.key.destination.get(), prior);
    let effects = Effects::default();
    let mut store = fixture.open_store();
    let mut replay = fixture.replay(&mut store, &plan);
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More
    );
    reject_first_receipt(&fixture, &mut replay, &wire, &effects).await;
    drop(replay);
    drop(store);
    let mut store = fixture.open_store();
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let mut replay = Replay::recover(&mut store, &gate, epoch, &plan).unwrap();
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More,
        "the first POST must be recovered from Discord history"
    );
    let receipts = &replay.journal.state().receipts;
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].message, id(1000 + prior as u64));
    assert_eq!(receipts[0].bot, id(9));
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
    finish(&mut replay, &wire, &effects).await;
    assert_eq!(wire.calls.load(Ordering::Relaxed), plan.body.len() + 1);
}

#[tokio::test]
async fn confirm_accepts_discord_trimmed_trailing_newline_piece() {
    let fixture = Fixture::new();
    let plan = fixture.plan(&format!(
        "{}\n  {}\n{}",
        "a".repeat(1939),
        "b".repeat(1804),
        "c".repeat(975)
    ));
    assert_eq!(plan.body.len(), 3);
    assert!(plan.body[1].payload.starts_with("  b"));
    let piece = &plan.body[0];
    assert!(piece.payload.ends_with('\n'));
    assert_eq!(piece.payload_hash, hash(&piece.payload));
    let wire = Wire::default();
    let echo = |number| Evidence {
        id: id(number),
        channel: 7,
        bot: 9,
        content: piece.payload.trim_end().into(),
    };
    wire.messages.lock().unwrap().push(echo(999));
    let effects = Effects::default();
    effects.active.set(Some(fixture.lease));
    let mut store = fixture.open_store();
    let mut replay = fixture.replay(&mut store, &plan);
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More
    );
    *wire.next.lock().unwrap() = Some(Post::Unknown("missing ACK".into()));
    assert!(matches!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::UnconfirmedPost(UnconfirmedPost {
            reason: "post_acknowledgment_missing",
            ..
        })
    ));
    assert!(matches!(
        replay.journal.state().attempt,
        Some(Attempt::HandedOffWithHistory { .. })
    ));
    assert_eq!(Plan::restore(replay.journal.state()).unwrap(), plan);
    drop(replay);
    let mut replay = Replay::recover(&mut store, &fixture.gate, fixture.epoch(), &plan).unwrap();
    wire.messages.lock().unwrap()[1].content.insert(1, ' ');
    assert!(matches!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::UnconfirmedPost(UnconfirmedPost {
            reason: "matching_message_missing",
            ambiguous: false,
            ..
        })
    ));
    assert!(replay.journal.state().receipts.is_empty());
    wire.messages.lock().unwrap()[1].content = piece.payload.trim_end().to_owned();
    wire.messages.lock().unwrap().push(echo(1002));
    assert!(matches!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::UnconfirmedPost(UnconfirmedPost {
            reason: "multiple_matching_messages",
            ambiguous: true,
            ..
        })
    ));
    assert!(replay.journal.state().receipts.is_empty());
    wire.messages.lock().unwrap().pop();
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More
    );
    assert_eq!(replay.journal.state().receipts[0].message, id(1001));
    assert_eq!(replay.confirmed_bytes(), 1940);
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
    while replay.journal.state().ended != Some(Stage::Footer) {
        assert_eq!(
            replay.advance(&wire, &Delivery, &effects).await.unwrap(),
            Progress::More
        );
    }
    *wire.next.lock().unwrap() = Some(Post::Unknown("missing ACK".into()));
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More
    );
    assert!(matches!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::UnconfirmedPost(UnconfirmedPost {
            serial: 3,
            is_card: false,
            reason: "post_acknowledgment_missing",
            ..
        })
    ));
    drop(replay);
    let mut replay = Replay::recover(&mut store, &fixture.gate, fixture.epoch(), &plan).unwrap();
    finish(&mut replay, &wire, &effects).await;
    assert_eq!(replay.journal.state().ended, Some(Stage::Complete));
    assert_eq!(effects.active.get(), None);
    let messages = wire.messages.lock().unwrap();
    assert_eq!(messages.len(), 5);
    assert_eq!(messages[3].content, plan.body[2].payload);
    assert_eq!(messages[4].content, DONE_FOOTER);
}

#[tokio::test(start_paused = true)]
async fn lost_activity_card_is_posted_again_once_after_history_proves_it_absent() {
    use crate::services::agy_acp::relay::output::RenderedActivity;

    let root = tempfile::tempdir().unwrap();
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let lease = turn_lease(7, 100);
    let key = lease.key;
    let execution = Uuid::new_v4();
    let source = (execution, &[][..], None);
    let wire = Wire::default();
    wire.own(900, "earlier answer");
    let mut live =
        LiveReplay::reserve_recorded(root.path(), &gate, epoch, lease, source, None).unwrap();
    let card = |ordinal, payload: &str| RenderedActivity {
        notice: false,
        tool_end: None,
        ordinal,
        piece: 0,
        body_offset: 0,
        payload: payload.into(),
    };
    live.queue(card(0, "thinking"), true, None).unwrap();
    live.queue(card(1, "tool ✓"), true, None).unwrap();
    wire.lose_next();
    live.drain_all(&wire, &Delivery).await.unwrap();
    wire.drop_last();
    wire.history_failed.store(true, Ordering::Relaxed);
    for _ in 0..4 {
        tokio::time::advance(SECOND_PASS_AFTER).await;
        let held = live.drain_all(&wire, &Delivery).await.unwrap();
        assert!(matches!(held, Progress::UnconfirmedPost(_)));
    }
    assert_eq!(wire.posts(), 1);
    wire.history_failed.store(false, Ordering::Relaxed);
    let mut progress = live.drain_all(&wire, &Delivery).await.unwrap();
    assert_eq!(wire.posts(), 1, "one empty look is no proof");
    for _ in 0..2 {
        tokio::time::advance(SECOND_PASS_AFTER).await;
        progress = live.drain_all(&wire, &Delivery).await.unwrap();
    }
    assert_eq!(progress, Progress::Complete);
    let content = |message: &Evidence| message.content.clone();
    let sent: Vec<_> = wire.messages.lock().unwrap().iter().map(content).collect();
    assert_eq!(sent, ["earlier answer", "thinking", "tool ✓"]);
    assert_eq!(wire.posts(), 3);

    live.queue(card(2, "later"), true, None).unwrap();
    wire.lose_next();
    live.drain_all(&wire, &Delivery).await.unwrap();
    wire.drop_last();
    wire.lose_next();
    for _ in 0..3 {
        tokio::time::advance(SECOND_PASS_AFTER).await;
        live.drain_all(&wire, &Delivery).await.unwrap();
    }
    wire.drop_last();
    assert_eq!(wire.posts(), 5);
    drop(live);
    clear_post_alarm(&wire, key, None);
    let mut live =
        LiveReplay::open_recorded(root.path(), &gate, epoch, lease, execution, None).unwrap();
    for _ in 0..4 {
        tokio::time::advance(SECOND_PASS_AFTER).await;
        live.drain_all(&wire, &Delivery).await.unwrap();
    }
    assert_eq!(wire.posts(), 5, "a restart grants no second repost");
}

#[tokio::test(start_paused = true)]
async fn lost_body_piece_is_posted_again_once_unless_history_is_ambiguous() {
    let fixture = Fixture::new();
    let plan = fixture.plan(&"long answer\n".repeat(300));
    assert_eq!(plan.body.len(), 2);
    let (wire, effects) = (Wire::default(), Effects::default());
    let mut store = fixture.open_store();
    let (gate, epoch) = (&fixture.gate, fixture.epoch());
    let mut replay = Replay::open(&mut store, gate, epoch, fixture.lease, &plan).unwrap();
    for _ in 0..3 {
        replay.advance(&wire, &Delivery, &effects).await.unwrap();
    }
    wire.lose_next();
    replay.advance(&wire, &Delivery, &effects).await.unwrap();
    wire.drop_last();
    let look = async |replay: &mut Replay<'_>| {
        tokio::time::advance(SECOND_PASS_AFTER).await;
        let start = wire.history_requests.lock().unwrap().len();
        let progress = replay.advance(&wire, &Delivery, &effects).await.unwrap();
        let requests = wire.history_requests.lock().unwrap();
        let heads = requests[start..]
            .iter()
            .filter(|(_, before)| before.is_none());
        assert_eq!(heads.copied().collect::<Vec<_>>(), [(7, None)]);
        progress
    };
    wire.own(1500, &plan.body[1].payload);
    wire.own(1501, &plan.body[1].payload);
    for _ in 0..4 {
        assert!(matches!(
            look(&mut replay).await,
            Progress::UnconfirmedPost(UnconfirmedPost {
                ambiguous: true,
                ..
            })
        ));
    }
    wire.drop_last();
    wire.drop_last();
    for _ in 0..2 {
        look(&mut replay).await;
    }
    let full = io::ErrorKind::StorageFull;
    let fault = fault::plant(&fixture.pane_dir(), fault::Step::Write, full, Some(1));
    tokio::time::advance(SECOND_PASS_AFTER).await;
    let failed = replay.advance(&wire, &Delivery, &effects).await;
    assert!(matches!(failed, Err(Error::Store(_))));
    drop((fault, replay));
    let mut store = fixture.open_store();
    let mut replay = Replay::recover(&mut store, gate, epoch, &plan).unwrap();
    for _ in 0..2 {
        look(&mut replay).await;
    }
    assert_eq!(wire.posts(), 2);
    assert_eq!(look(&mut replay).await, Progress::More);
    wire.lose_next();
    replay.advance(&wire, &Delivery, &effects).await.unwrap();
    assert_eq!(wire.posts(), 3);
    let landed = wire.messages.lock().unwrap().pop().unwrap();
    for _ in 0..4 {
        look(&mut replay).await;
    }
    drop(replay);
    clear_post_alarm(&wire, fixture.key, None);
    let mut store = fixture.open_store();
    let mut replay = Replay::recover(&mut store, gate, epoch, &plan).unwrap();
    for _ in 0..4 {
        look(&mut replay).await;
    }
    assert_eq!(wire.posts(), 3, "a piece is posted again only once");
    let landed_id = landed.id;
    wire.messages.lock().unwrap().push(landed);
    finish(&mut replay, &wire, &effects).await;
    assert_eq!(replay.journal.state().receipts[1].message, landed_id);
    assert_eq!(wire.messages.lock().unwrap().len(), plan.body.len() + 1);
}

#[tokio::test]
async fn exact_receipt_survives_more_than_1000_later_messages() {
    let mut fixture = Fixture::new();
    fixture.key.id = id(1 << 63);
    fixture.lease.key = fixture.key;
    let plan = fixture.plan("short answer");
    let wire = Wire::default();
    wire.append_unrelated(fixture.key.destination.get(), 1);
    let effects = Effects::default();
    let mut store = fixture.open_store();
    let mut replay = fixture.replay(&mut store, &plan);
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More
    );
    *wire.next.lock().unwrap() = Some(Post::Unknown("missing ACK".into()));
    assert!(matches!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::UnconfirmedPost(_)
    ));
    drop(replay);

    let posted = wire.messages.lock().unwrap().last().unwrap().id;
    wire.append_unrelated(fixture.key.destination.get(), 1001);
    drop(store);
    let mut store = fixture.open_store();
    let mut replay = Replay::recover(&mut store, &fixture.gate, fixture.epoch(), &plan).unwrap();
    finish(&mut replay, &wire, &effects).await;
    assert_eq!(replay.journal.state().receipts[0].message, posted);
    assert_eq!(wire.calls.load(Ordering::Relaxed), plan.body.len() + 1);
}

#[tokio::test]
async fn restart_confirms_first_post_minted_below_floor_in_same_millisecond() {
    let mut fixture = Fixture::new();
    fixture.key.id = id(1 << 63);
    fixture.lease.key = fixture.key;
    let plan = fixture.plan("short answer");
    let wire = Wire::default();
    let millisecond = 1_700_000_000_000_u64 << 22;
    wire.messages.lock().unwrap().push(Evidence {
        id: id(millisecond | 5),
        channel: fixture.key.destination.get(),
        bot: 8,
        content: "latest message before the first POST".into(),
    });
    let posted = id(millisecond | 3);
    *wire.minted.lock().unwrap() = Some(posted);
    let effects = Effects::default();
    let mut store = fixture.open_store();
    let mut replay = fixture.replay(&mut store, &plan);
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More
    );
    reject_first_receipt(&fixture, &mut replay, &wire, &effects).await;
    drop(replay);
    drop(store);
    let mut store = fixture.open_store();
    let mut replay = Replay::recover(&mut store, &fixture.gate, fixture.epoch(), &plan).unwrap();
    let same_body = |message, channel, bot| Evidence {
        id: id(message),
        channel,
        bot,
        content: plan.body[0].payload.clone(),
    };
    wire.messages.lock().unwrap().extend([
        same_body(millisecond | 7, 8, 9),
        same_body(millisecond | 6, 7, 8),
        same_body(millisecond - 1, 7, 9),
    ]);
    let start = wire.history_requests.lock().unwrap().len();
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More
    );
    assert_eq!(
        &wire.history_requests.lock().unwrap()[start..],
        &[(7, None)]
    );
    let receipts = &replay.journal.state().receipts;
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].message, posted);
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn agy_queue_completion_requires_durable_evidence() {
    let fixture = Fixture::new();
    let plan = fixture.plan("short answer");
    let wire = Wire::default();
    let effects = Effects {
        active: Cell::new(Some(fixture.lease)),
        queued: Cell::new(true),
        defer_queue: Cell::new(true),
        ..Effects::default()
    };
    let mut store = fixture.open_store();
    let mut replay = fixture.replay(&mut store, &plan);
    for _ in 0..(plan.body.len() * 2 + 5) {
        assert_eq!(
            replay.advance(&wire, &Delivery, &effects).await.unwrap(),
            Progress::More
        );
    }
    assert_eq!(replay.journal.state().ended, Some(Stage::Queue));
    let _ = replay.advance(&wire, &Delivery, &effects).await.unwrap();
    assert_eq!(effects.wake_requests.get(), 1);
    assert!(effects.queued.get());
    assert_eq!(effects.claims.get(), 0);
    drop(replay);
    drop(store);

    let mut store = fixture.open_store();
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let mut replay = Replay::recover(&mut store, &gate, epoch, &plan).unwrap();
    assert_eq!(replay.journal.state().ended, Some(Stage::Queue));
    assert!(matches!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::Held(_)
    ));
    effects.dispatch_head();
    finish(&mut replay, &wire, &effects).await;
    assert_eq!(replay.journal.state().ended, Some(Stage::Complete));
    assert_eq!(effects.wake_requests.get(), 3);
    assert_eq!(effects.claims.get(), 1);
    assert_eq!(effects.releases.get(), 1);
    assert_eq!(wire.calls.load(Ordering::Relaxed), plan.body.len() + 1);
}

#[tokio::test]
async fn restart_confirms_later_piece_minted_below_prior_receipt_in_same_millisecond() {
    let fixture = Fixture::new();
    let plan = fixture.plan(&"long answer\n".repeat(400));
    assert!(plan.body.len() > 1);
    let wire = Wire::default();
    let millisecond = 1_700_000_000_000_u64 << 22;
    let effects = Effects::default();
    let mut store = fixture.open_store();
    let mut replay = fixture.replay(&mut store, &plan);
    *wire.minted.lock().unwrap() = Some(id(millisecond | 5));
    for _ in 0..3 {
        assert_eq!(
            replay.advance(&wire, &Delivery, &effects).await.unwrap(),
            Progress::More
        );
    }
    assert_eq!(replay.journal.state().receipts.len(), 1);
    let posted = id(millisecond | 3);
    *wire.minted.lock().unwrap() = Some(posted);
    *wire.next.lock().unwrap() = Some(Post::Unknown("missing ACK".into()));
    assert!(matches!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::UnconfirmedPost(_)
    ));
    drop(replay);
    drop(store);
    let mut store = fixture.open_store();
    let mut replay = Replay::recover(&mut store, &fixture.gate, fixture.epoch(), &plan).unwrap();
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More
    );
    let receipts = &replay.journal.state().receipts;
    assert_eq!(receipts.len(), 2);
    assert_eq!(receipts[1].message, posted);
    assert_eq!(wire.calls.load(Ordering::Relaxed), 2);
    finish(&mut replay, &wire, &effects).await;
    assert_eq!(wire.calls.load(Ordering::Relaxed), plan.body.len() + 1);
}

fn derive(body: &str) -> Plan {
    let nonce = Uuid::from_u128(1);
    let id = NonZeroU64::new(7).unwrap();
    Plan::derive(
        Seal {
            steered: Vec::new(),
            key: TurnKey {
                destination: id,
                id,
                nonce,
            },
            last_seq: 1,
            terminal: Terminal::Done {
                conversation: nonce,
                body: body.into(),
                sha256: hash(body),
                split_version: 1,
                posted: 0,
            },
        },
        None,
    )
    .unwrap()
}

#[tokio::test]
async fn posted_offset_is_sealed_with_the_body_and_left_out_of_its_pieces() {
    let fixture = Fixture::new();
    let spoken = "먼저 확인합니다. ";
    let body = format!("{spoken}{}", "가나🙂\n".repeat(900));
    let plan = |posted| {
        let terminal = Terminal::Done {
            conversation: fixture.key.nonce,
            body: body.clone(),
            sha256: hash(&body),
            split_version: super::plan::DONE_SPLIT_VERSION,
            posted,
        };
        let seal = Seal {
            steered: Vec::new(),
            key: fixture.key,
            last_seq: 8,
            terminal,
        };
        Plan::derive(seal, None)
    };
    for outside in [1, body.len() + 1] {
        assert!(plan(outside).is_err());
    }
    let whole = serde_json::to_value(plan(0).unwrap().stamp().recorded).unwrap();
    assert_eq!(whole["terminal"]["Done"].get("posted"), None);
    assert_eq!(whole.get("tool_spans"), None);
    assert!(
        serde_json::from_value::<plan::Recorded>(whole)
            .unwrap()
            .tool_spans
            .is_empty()
    );

    let split = plan(spoken.len()).unwrap();
    assert!(split.body.len() > 1);
    let mut end = spoken.len();
    for piece in &split.body {
        assert_eq!(piece.source.start, end);
        assert_eq!(piece.payload, body[piece.source.clone()]);
        end = piece.source.end;
    }
    assert_eq!(end, body.len());
    assert_eq!(split.done_body(), Some(body.as_str()));

    let mut store = fixture.open_store();
    let (gate, epoch) = (&fixture.gate, fixture.epoch());
    let mut replay = Replay::open(&mut store, gate, epoch, fixture.lease, &split).unwrap();
    let (wire, effects) = (Wire::default(), Effects::default());
    let step = replay.advance(&wire, &Delivery, &effects).await;
    assert_eq!(step.unwrap(), Progress::More);
    drop(replay);
    let saved = std::fs::read(fixture.pane_dir().join("100.json")).unwrap();
    let mut journal: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    let restore = |journal: &serde_json::Value| {
        Plan::restore(&serde_json::from_value::<State>(journal.clone()).unwrap())
    };
    assert_eq!(restore(&journal).unwrap(), split);
    for moved in [0, spoken.len() - 1, body.len()] {
        journal["recorded"]["terminal"]["Done"]["posted"] = moved.into();
        assert!(restore(&journal).is_err(), "{moved}");
    }
}

fn without_display_fences<'a>(payload: &'a str, source: &str) -> Option<&'a str> {
    [Some(payload), payload.strip_suffix("\n```")]
        .into_iter()
        .flatten()
        .find_map(|candidate| {
            let offset = candidate.len().checked_sub(source.len())?;
            let (prefix, original) = candidate.split_at_checked(offset)?;
            let reopen = prefix
                .strip_prefix("```")
                .and_then(|value| value.strip_suffix('\n'))
                .is_some_and(|language| {
                    !language.contains('\n')
                        && language.encode_utf16().count() <= DISCORD_MSG_LIMIT / 4
                });
            (original == source && (prefix.is_empty() || reopen)).then_some(original)
        })
}

#[test]
fn o_writer_chunks_keep_utf8_ranges_and_every_original_byte() {
    let scalar = prop_oneof![
        any::<char>(),
        Just('한'),
        Just('🙂'),
        Just('\n'),
        Just('\r'),
        Just('\t'),
        Just('\0'),
        Just('`'),
        Just('。'),
    ];
    let cases = (
        proptest::collection::vec(scalar, 0..=22),
        1976usize..=2024,
        1usize..=64,
        prop_oneof![Just(None), (0usize..=525).prop_map(Some)],
    );
    TestRunner::new(ProptestConfig {
        cases: 128,
        rng_seed: RngSeed::Fixed(8803),
        failure_persistence: None,
        max_shrink_iters: 128,
        ..Default::default()
    })
    .run(&cases, |(scalars, width, repeats, language)| {
        let line = format!("{}\u{301}한글🙂\n", scalars.into_iter().collect::<String>());
        let long = format!("{}한🙂", "가".repeat(width));
        let middle = format!("{long}\n{}", line.repeat(repeats));
        let body = match language {
            Some(length) => format!("\n```rust{}\n{middle}\n```\n끝🙂\n ", "λ".repeat(length)),
            None => format!("\n{middle}\n끝🙂\n "),
        };
        let plan = derive(&body);
        prop_assert!(plan.body.len() >= 2);
        prop_assert_eq!(&plan, &derive(&body));
        let mut end = 0;
        let mut restored = String::new();
        for piece in &plan.body {
            prop_assert_eq!(piece.source.start, end);
            prop_assert!(piece.source.end > end);
            prop_assert!(piece.payload.encode_utf16().count() <= DISCORD_MSG_LIMIT);
            let source = body
                .get(piece.source.clone())
                .ok_or_else(|| TestCaseError::fail("source range crosses a UTF-8 boundary"))?;
            let original = without_display_fences(&piece.payload, source).ok_or_else(|| {
                TestCaseError::fail("delivery changed bytes outside display fence repair")
            })?;
            restored.push_str(original);
            end = piece.source.end;
        }
        prop_assert_eq!(end, body.len());
        prop_assert_eq!(restored, body);
        Ok(())
    })
    .unwrap_or_else(|error| panic!("seed=8803 {error}"));
}

mod pending {
    use super::super::producer::{available, launch_bound, lookup};
    use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedLookup, HostedOwner, HostedRecord, HostedState,
        load_hosted_execution_pg, test_support,
    };
    use crate::domain::ids::ChannelId;
    use crate::domain::provider::ProviderKind;
    use crate::services::agy_acp::{self, plan::RecordedStdio, relay::launch::RelayLaunch};
    use crate::services::chat::session_transition::{
        SessionTransitionHost, SessionTransitionLocks, UnplacedLease,
    };
    use crate::services::hosted_launch::{
        HostedLaunchEndpoint,
        unplaced::{QUIET, launch_in_flight},
    };
    use crate::services::session_host::{
        HostKind,
        registry::session_core_rig_tests::FakeCore,
        thread_host::{RecordedSeat, recorded_seat},
    };
    use crate::services::tui_o::ownership::OwnershipGate;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;
    use uuid::Uuid;

    struct Transition {
        locks: SessionTransitionLocks,
        token: String,
    }

    impl SessionTransitionHost for Transition {
        fn transition_locks(&self) -> &SessionTransitionLocks {
            &self.locks
        }

        fn transition_token_hash(&self) -> &str {
            &self.token
        }
    }

    struct SessionSettled<'a>(&'a sqlx::PgPool, &'a str);

    impl super::Projection for SessionSettled<'_> {
        async fn apply(
            &self,
            lease: super::TurnLease,
            effect: super::Effect,
        ) -> Result<(), String> {
            let super::Effect::SettleSession(execution, usage) = effect else {
                return Ok(());
            };
            let Self(pool, token) = self;
            lease.settle_session(pool, token, execution, usage).await
        }

        async fn wake_queue(&self, _: super::TurnLease) -> Result<super::QueueEvidence, String> {
            Ok(super::QueueEvidence::CheckedEmpty)
        }
    }

    async fn recover_channel(
        (root, pool, owner): (&Path, &sqlx::PgPool, &HostedOwner),
        transition: &Transition,
        wire: &super::Wire,
    ) {
        use super::*;
        let dialect = agy_acp::dialect::Dialect::named(&owner.provider).unwrap();
        boot_recovery::recover_pending(
            boot_recovery::RecoveryScope {
                root,
                pool,
                provider: &dialect.provider(),
                token_hash: &owner.discord_token_hash,
            },
            None,
            std::future::ready(Some(recovery_tests::share(wire))),
            &Delivery,
            &SessionSettled(pool, &owner.discord_token_hash),
            (
                |channel| {
                    let open = unfinished(root, channel).unwrap().into_iter();
                    let turn = open.filter(|turn| !turn.sealed).last();
                    std::future::ready(Ok(turn.map(|turn| boot_recovery::RecoveryTurn {
                        lease: turn.lease,
                        execution: turn.execution,
                        cancel: None,
                        restarted: true,
                        waiting: false,
                    })))
                },
                |_| std::future::ready(Ok(false)),
            ),
            |channel| {
                UnplacedLease::try_acquire(transition, ChannelId::new(channel))
                    .map(Some)
                    .map_err(|busy| format!("{busy:?}"))
            },
        )
        .await;
    }

    async fn stored(pool: &sqlx::PgPool, owner: &HostedOwner) -> HostedExecution {
        match load_hosted_execution_pg(pool, lookup(owner, SessionIdentityKind::DiscordChannel))
            .await
        {
            HostedLookup::Found(row) => match row.record {
                HostedRecord::Known(record) => *record,
                other => panic!("missing execution: {other:?}"),
            },
            other => panic!("missing channel row: {other:?}"),
        }
    }

    #[test]
    fn recorded_failed_bind_holds_until_absence_then_allows_one_successor_pg() {
        pending_recovery_case(0);
    }

    #[test]
    fn recorded_launch_survives_lost_projection_pg() {
        pending_recovery_case(1);
    }

    #[test]
    fn restart_bound_record_without_live_relay_process_preserves_and_recovers_input_pg() {
        pending_recovery_case(5);
    }

    #[test]
    fn input_interrupted_by_restart_runs_once_and_the_next_input_follows_pg() {
        pending_recovery_case(10);
    }

    #[test]
    fn rejected_login_reaches_the_channel_instead_of_a_generic_failure_pg() {
        pending_recovery_case(11);
    }

    #[test]
    fn session_mismatch_retires_quiet_stale_relay_and_delivers_preserved_input_pg() {
        pending_recovery_case(6);
    }

    #[test]
    fn unsettled_stage_two_live_bound_retries_first_input_pg() {
        pending_recovery_case(7);
    }

    #[test]
    fn unsettled_stage_two_unsealed_crash_retries_first_input_pg() {
        pending_recovery_case(8);
    }

    #[test]
    fn recorded_turn_past_setup_budget_streams_in_order_keeps_session_active_and_elapsed_footer_pg()
    {
        pending_recovery_case(9);
    }

    async fn successor_input(
        pool: &sqlx::PgPool,
        root: &Path,
        owner: &HostedOwner,
        endpoint: &HostedLaunchEndpoint,
        core: &FakeCore,
        case: u64,
    ) {
        use super::*;
        let mismatch = case == 6;
        use crate::services::agy_acp::ToolPolicy;
        use crate::services::agy_acp::relay::{Prefix, launch::serve, retire_quiet};
        let channel = owner.channel_id.parse::<u64>().unwrap();
        let gate = match case {
            1 => crate::services::tui_o::ownership::gate("antigravity"),
            _ => Arc::new(OwnershipGate::default()),
        };
        let epoch = gate.acquired();
        let identity = SessionIdentityKind::DiscordChannel;
        let wire = Wire::default();
        let pause = (case == 9).then(|| tempfile::tempdir_in("/tmp").unwrap());
        let signal_path = pause.as_ref().map(|dir| dir.path().join("release"));
        let sequence = signal_path.as_ref().map(|path| {
            let server = tokio::net::UnixListener::bind(path).unwrap();
            let script = r#"
import json, socket, sys
gate = socket.socket(socket.AF_UNIX)
gate.connect(sys.argv[1])
session = "7c9e6679-7425-40de-944b-e07fc1f90ae7"
def reply(frame, **result):
    print(json.dumps(dict(jsonrpc="2.0", id=frame["id"], result=result)), flush=True)
def update(event, **fields):
    print(json.dumps(dict(jsonrpc="2.0", method="session/update",
        params=dict(sessionId=session, update=dict(sessionUpdate=event, **fields)))), flush=True)
reply(json.loads(input()), protocolVersion=1, agentCapabilities={})
reply(json.loads(input()), sessionId=session)
prompt = json.loads(input())
update("tool_call", toolCallId="long", title="long-tool", kind="execute", status="in_progress")
gate.sendall(b"1")
gate.recv(1)
update("tool_call_update", toolCallId="long", status="completed", rawOutput=dict(combinedOutput="fixture-tool-result", exitCode=0))
update("agent_message_chunk", content=dict(type="text", text="after-budget-answer"))
reply(prompt, stopReason="end_turn")
sys.stdin.read()
"#;
            (server, script)
        });
        let mut provider=agy_acp::Launch {
            program:"/bin/sh".into(),resolution:None,cwd:root.to_owned(),env:vec![],unset_env:vec![],
            args:vec!["-c".into(),r#"
IFS= read -r init || exit 1
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"resume":{}}}}}'
IFS= read -r request || exit 2
case "$request" in
  *session/resume*) sid=$(printf '%s' "$request" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p') ;;
  *) sid=7c9e6679-7425-40de-944b-e07fc1f90ae7 ;;
esac
printf '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"%s"}}\n' "$sid"
IFS= read -r prompt || exit 3
case "$prompt" in *followup*) body=delivered ;; *) body=initial ;; esac
printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"%s"}}}}\n' "$sid" "$body"
printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
IFS= read -r stop
"#.into()]
        };
        if case == 11 {
            provider.args[1] = r#"
IFS= read -r init || exit 1
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}'
IFS= read -r request || exit 2
printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"Authentication required"}}'
IFS= read -r stop
"#
            .into();
        }
        if let Some((_, script)) = &sequence {
            provider.args = vec![
                "-c".into(),
                format!("exec python3 -u -c '{}'", script),
                "fixture".into(),
                signal_path.as_ref().unwrap().display().to_string(),
            ];
            provider.args[1].push_str(r#" "$1""#);
        }
        let prepare = || {
            let plan = RecordedStdio {
                logical_channel: channel,
                core: Some(crate::services::agy_acp::plan::RelayCore {
                    endpoint: endpoint.clone(),
                    witness: Some(core.host().server_witness().unwrap()),
                }),
                owner: owner.clone(),
                identity,
                execution_nonce: Uuid::new_v4(),
            };
            let launch = Arc::new(
                RelayLaunch::prepare(
                    &root.join("ar"),
                    plan,
                    &provider,
                    "cfg".into(),
                    Path::new("/bin/false"),
                )
                .unwrap(),
            );
            launch
        };
        let start = |launch: Arc<RelayLaunch>| {
            let spec = launch.dir().parent().unwrap().join("spec.json");
            (
                launch,
                tokio::spawn(async move { serve(&spec, |_, _| {}).await }),
            )
        };
        let end = async |launch: &RelayLaunch| {
            let mut prefix = Prefix::open(launch.dir(), launch.header()).unwrap();
            retire_quiet(
                launch.dir(),
                launch.header().clone(),
                prefix.durable_end().unwrap(),
            )
            .await
            .unwrap();
        };
        let deliver = async |launch: Arc<RelayLaunch>,
                             lease: TurnLease,
                             selector: Option<String>,
                             reattach: bool,
                             budget: Duration| {
            let request = for_discord_turn(
                (ProviderKind::Antigravity, Some(channel)),
                if selector.is_some() {
                    "followup"
                } else {
                    "initial"
                }
                .into(),
                None,
                ToolPolicy::default(),
                Default::default(),
                root.into(),
                budget,
            )
            .unwrap();
            let transcript = TranscriptSource {
                resumed: Vec::new(),
                typing_bot: Some("fixture".into()),
                session_key: format!(
                    "antigravity/{}/{}:{}",
                    owner.discord_token_hash, owner.owner_node, owner.logical_key
                ),
                logical_channel: channel,
                channel_name: None,
                dispatch_id: None,
                user_text: request.prompt.clone(),
                default_usage_profile: request.auth_overlay.is_default(),
                usage_profile_id: None,
                started_at: chrono::Utc::now().to_rfc3339(),
                channel_context: true,
                prompt_context: None,
            };
            let placement = Placement {
                execution: agy_acp::plan::ExecutionPlan::select(
                    true,
                    true,
                    Some(launch.plan().clone()),
                ),
                launch,
                selector,
                reattach,
                folder: None,
                numbers: false,
                numbered: false,
            };
            Box::pin(produce_recorded(
                ApprovedTurn {
                    cancel: None,
                    heartbeat_interval: if case == 9 {
                        Duration::from_millis(150)
                    } else {
                        Duration::from_secs(30)
                    },
                    handoff: None,
                    placement,
                    request: &request,
                    pool,
                    root,
                    gate: &gate,
                    epoch: id(epoch),
                    lease,
                    origin: None,
                    inputs: &[],
                    transcript: &transcript,
                },
                &wire,
                &Delivery,
                &Settled,
            ))
            .await
            .map(|(plan, live)| {
                drop(live);
                plan
            })
        };
        let key = |message| turn_lease(channel, message);
        let first = key(channel + 10);
        let next = key(channel + 11);
        if case == 10 {
            let plan = LiveReplay::reserve_recorded(
                root,
                &gate,
                epoch,
                key(channel + 10),
                (Uuid::new_v4(), &[], None),
                None,
            )
            .unwrap()
            .seal_unsent(FailureCause::Other)
            .unwrap();
            let effects = Effects::default();
            assert!(
                finish_recorded(root, &gate, epoch, &plan, &wire, &Delivery, &effects)
                    .await
                    .unwrap()
            );
        }
        if let Some((server, _)) = sequence {
            let (launch, running) = start(prepare());
            let budget = Duration::from_secs(2);
            record_custody_scan(root, [channel]);
            let (mut tool, _) = await_within(server.accept(), WAIT_CAP).await.unwrap();
            let progress = async {
                tokio::io::AsyncReadExt::read_u8(&mut tool).await.unwrap();
                let status = || async {
                    sqlx::query_as::<_, (String, chrono::DateTime<chrono::Utc>)>(
                        "SELECT status, last_heartbeat FROM sessions WHERE channel_id=$1",
                    )
                    .bind(&owner.channel_id)
                    .fetch_one(pool)
                    .await
                    .unwrap()
                };
                let (state, initial) = status().await;
                assert_eq!(state, "turn_active");
                tokio::time::sleep(budget).await;
                let (state, fresh) = status().await;
                assert_eq!(state, "turn_active");
                assert!(
                    fresh > initial,
                    "open tool must advance heartbeat without output"
                );
                assert!(
                    chrono::Utc::now().signed_duration_since(fresh) < chrono::Duration::minutes(15)
                );
                let card_id = {
                    let messages = wire.messages.lock().unwrap();
                    assert_eq!(messages.len(), 1);
                    assert!(
                        messages[0].content.contains("Bash") && messages[0].content.ends_with('?')
                    );
                    messages[0].id
                };
                drop(tool);
                Ok::<_, ProduceFailure>(card_id)
            };
            let (plan, card_id) = await_within(
                async {
                    tokio::try_join!(
                        deliver(launch.clone(), first, None, false, budget),
                        progress
                    )
                },
                WAIT_CAP,
            )
            .await
            .unwrap();
            assert_eq!(plan.done_body(), Some("after-budget-answer"));
            assert!(
                finish_recorded(
                    root,
                    &gate,
                    epoch,
                    &plan,
                    &wire,
                    &Delivery,
                    &Effects::default()
                )
                .await
                .unwrap()
            );
            {
                let messages = wire.messages.lock().unwrap();
                let [card, answer, footer] = messages.as_slice() else {
                    panic!(
                        "expected a tool card, answer and footer, got {} messages",
                        messages.len()
                    );
                };
                assert_eq!(card.id, card_id);
                assert!(card.content.contains("Bash") && card.content.contains('✓'));
                assert_eq!(answer.content, "after-budget-answer");
                assert!(footer.content.contains("⏱️") && footer.content.contains("초"));
            }
            end(&launch).await;
            await_within(running, WAIT_CAP).await.unwrap().unwrap();
            return;
        }
        if case == 11 {
            let (launch, running) = start(prepare());
            record_custody_scan(root, [channel]);
            let plan = deliver(launch, first, None, false, WAIT_CAP).await.unwrap();
            let effects = Effects::default();
            assert!(
                finish_recorded(root, &gate, epoch, &plan, &wire, &Delivery, &effects)
                    .await
                    .unwrap()
            );
            {
                let messages = wire.messages.lock().unwrap();
                let [notice] = messages.as_slice() else {
                    panic!("expected one notice, got {} messages", messages.len());
                };
                assert!(
                    notice.content.contains("계정에 다시 로그인한 뒤"),
                    "{}",
                    notice.content
                );
            }
            await_within(running, WAIT_CAP).await.unwrap().unwrap();
            return;
        }
        if case == 1 {
            use crate::services::tui_o::{channel_policy::BootChannels, cutover};
            let config = serde_json::from_value(serde_json::json!({
                "server": {},
                "agents": [{"id": "fixture", "name": "Fixture", "channels": {
                    "antigravity": {"id": owner.channel_id, "runtime": "tui"}
                }}],
                "tui_o": {"writer": {"channels": [channel], "all_tui": false}}
            }))
            .unwrap();
            let _home =
                cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
            record_custody_scan(root, [channel]);
            let (old, running) = start(prepare());
            drop(old.attach(WAIT_CAP).await.unwrap());
            let (created, reached) = tokio::sync::oneshot::channel();
            let (stopped, resume) = std::sync::mpsc::channel();
            let mut created = Some(created);
            core.world().crash = true;
            core.world().on_create = Some(Box::new(move |_| {
                let _ = created.take().unwrap().send(());
                let _ = resume.recv_timeout(WAIT_CAP);
            }));
            tokio::select! {
                biased;
                at = reached => at.unwrap(),
                early = deliver(old.clone(), first, None, false, WAIT_CAP) => {
                    panic!("the launch outlived its server: {}", early.is_ok())
                }
            }
            stopped.send(()).unwrap();
            let transition = Transition {
                locks: SessionTransitionLocks::default(),
                token: owner.discord_token_hash.clone(),
            };
            let recover = || recover_channel((root, pool, owner), &transition, &wire);
            while launch_in_flight(&old.plan().nonce()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(core.world().down);
            recover().await;
            assert_eq!(stored(pool, owner).await.state, HostedState::Pending);
            assert_eq!(unfinished(root, channel).unwrap().len(), 1);
            core.world().down = false;
            let recovered = async {
                while !unfinished(root, channel).unwrap().is_empty() {
                    recover().await;
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            await_within(recovered, WAIT_CAP).await;
            let bound = stored(pool, owner).await;
            assert_eq!(bound.state, HostedState::Bound);
            assert_eq!(bound.execution_nonce, old.plan().nonce());
            let source = old.cancel_source().unwrap();
            let ar = root.join("ar");
            let (reopen, changed) =
                RelayLaunch::resident(&ar, old.plan().clone(), &source, &provider).unwrap();
            assert!(!changed);
            let retry = key(first.key.id.get());
            let plan = deliver(Arc::new(reopen), retry, None, true, WAIT_CAP)
                .await
                .unwrap();
            assert_eq!(plan.done_body(), Some("initial"));
            let effects = Effects::default();
            assert!(
                finish_recorded(root, &gate, epoch, &plan, &wire, &Delivery, &effects)
                    .await
                    .unwrap()
            );
            assert_eq!(core.world().sessions.len(), 1);
            assert_eq!(
                contents(&wire)
                    .iter()
                    .filter(|text| *text == "initial")
                    .count(),
                1
            );
            end(&old).await;
            await_within(running, WAIT_CAP).await.unwrap().unwrap();
            return;
        }
        if matches!(case, 7 | 8) {
            let old = prepare();
            let nonce = old.header().execution_nonce;
            record_custody_scan(root, [channel]);
            assert!(matches!(
                deliver(old.clone(), first, None, false, Duration::from_millis(20)).await,
                Err(ProduceFailure::Unsent(_))
            ));
            first
                .settle_session(pool, &owner.discord_token_hash, Some(nonce), None)
                .await
                .unwrap();
            assert!(
                !crate::services::tui_o::store::agy_delivery::holds_recorded(
                    root, first.key, nonce
                )
                .unwrap()
            );
            let bound = stored(pool, owner).await;
            assert_eq!(bound.state, HostedState::Bound);
            let live = if case == 7 {
                let (_, running) = start(old.clone());
                drop(old.attach(WAIT_CAP).await.unwrap());
                Some(running)
            } else {
                drop(agy_acp::relay::Relay::create(old.dir(), old.header().clone()).unwrap());
                core.world().sessions[0].end(Some(0));
                None
            };
            assert!(can_reattach(root, channel, nonce, true, &bound));
            let (reopen, changed) = RelayLaunch::resident(
                &root.join("ar"),
                old.plan().clone(),
                &old.cancel_source().unwrap(),
                &provider,
            )
            .unwrap();
            assert!(!changed);
            let reopen = Arc::new(reopen);
            let HostedLookup::Found(row) =
                load_hosted_execution_pg(pool, lookup(owner, identity)).await
            else {
                panic!("missing bound session")
            };
            let retired = producer::inspect_bound(pool, &row, &reopen, None)
                .await
                .unwrap();
            let (launch, running) = if let Some(running) = live {
                assert!(retired.is_none());
                (reopen, running)
            } else {
                assert!(retired.is_some());
                start(prepare())
            };
            let retry = key(first.key.id.get());
            let plan = deliver(launch.clone(), retry, None, case == 7, WAIT_CAP)
                .await
                .unwrap();
            assert_eq!(plan.done_body(), Some("initial"));
            assert!(
                finish_recorded(
                    root,
                    &gate,
                    epoch,
                    &plan,
                    &wire,
                    &Delivery,
                    &Effects::default()
                )
                .await
                .unwrap()
            );
            end(&launch).await;
            await_within(running, WAIT_CAP).await.unwrap().unwrap();
            return;
        }
        let (old, running) = start(prepare());
        let plan = deliver(old.clone(), first, None, false, WAIT_CAP)
            .await
            .unwrap();
        let nonce = old.header().execution_nonce;
        first
            .settle_session(pool, &owner.discord_token_hash, Some(nonce), None)
            .await
            .unwrap();
        finish_recorded(
            root,
            &gate,
            epoch,
            &plan,
            &wire,
            &Delivery,
            &Effects::default(),
        )
        .await
        .unwrap();
        record_custody_scan(root, [channel]);
        if mismatch {
            sqlx::query("UPDATE sessions SET raw_provider_session_id=$1 WHERE channel_id=$2")
                .bind("01234567-1234-4123-8123-0123456789ab")
                .bind(&owner.channel_id)
                .execute(pool)
                .await
                .unwrap();
        } else {
            end(&old).await;
        }
        let HostedLookup::Found(row) =
            load_hosted_execution_pg(pool, lookup(owner, identity)).await
        else {
            panic!("missing bound session")
        };
        let selector = row
            .provider_session_ids(pool)
            .await
            .unwrap()
            .unwrap()
            .raw_provider_session_id
            .unwrap();
        let (reopen, changed) = RelayLaunch::resident(
            &root.join("ar"),
            old.plan().clone(),
            &old.cancel_source().unwrap(),
            &provider,
        )
        .unwrap();
        assert!(!changed);
        let reopen = Arc::new(reopen);
        if mismatch {
            assert!(matches!(
                deliver(reopen.clone(), next, Some(selector.clone()), true, WAIT_CAP).await,
                Err(ProduceFailure::Unsent(_))
            ));
            assert!(
                matches!(producer::inspect_bound(pool,&row,&reopen,Some(&selector)).await,Err(ProduceFailure::Unsent(reason)) if reason=="session_mismatch")
            );
        }
        await_within(running, WAIT_CAP).await.unwrap().unwrap();
        assert!(
            !crate::services::tui_o::store::agy_delivery::holds_recorded(root, next.key, nonce)
                .unwrap()
        );
        core.world().sessions[0].end(Some(0));
        assert!(
            producer::inspect_bound(pool, &row, &reopen, Some(&selector))
                .await
                .unwrap()
                .is_some()
        );
        let (new, running) = start(prepare());
        let plan = deliver(new.clone(), next, Some(selector), false, WAIT_CAP)
            .await
            .unwrap();
        assert_eq!(plan.done_body(), Some("delivered"));
        assert!(
            finish_recorded(
                root,
                &gate,
                epoch,
                &plan,
                &wire,
                &Delivery,
                &Effects::default()
            )
            .await
            .unwrap()
        );
        let bound = stored(pool, owner).await;
        assert_eq!(bound.state, HostedState::Bound);
        assert_eq!(bound.execution_nonce, new.plan().nonce());
        assert_ne!(new.header().execution_nonce, nonce);
        if case == 10 {
            assert!(
                LiveReplay::reserve_recorded(
                    root,
                    &gate,
                    epoch,
                    key(channel + 10),
                    (Uuid::new_v4(), &[], None),
                    None,
                )
                .is_err()
            );
            let messages = wire.messages.lock().unwrap();
            let answers: Vec<_> = messages
                .iter()
                .map(|message| message.content.as_str())
                .filter(|content| !content.starts_with("-#"))
                .collect();
            assert_eq!(answers, ["initial", "delivered"]);
        }
        end(&new).await;
        await_within(running, WAIT_CAP).await.unwrap().unwrap();
    }

    fn agy_core() -> FakeCore {
        let core = FakeCore::start(HostKind::HerdrCore);
        core.world().pid = Some(std::process::id());
        core
    }

    #[test]
    fn acknowledged_pending_close_waits_for_shell_absence_pg() {
        pending_recovery_case(4);
    }

    #[test]
    fn recorded_unbound_launch_requires_proven_end_pg() {
        pending_recovery_case(3);
    }

    #[test]
    fn a_relay_plan_never_probes_another_executions_pending_pane_pg() {
        pending_recovery_case(12);
    }

    fn pending_recovery_case(index: u64) {
        let runtime_root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let root = runtime_root.path().to_owned();
        let logical = "AgentDesk-antigravity-hosted";
        let channel = 1_479_671_299_170_000_000 + index;
        let core = agy_core();
        let at = ("test-node", channel.to_string(), ProviderKind::Antigravity);
        let config = crate::services::session_host::registry::session_core_rig_tests::boot_config(
            (at.0, &at.1, &at.2),
            core.kind(),
            &[&core],
        );
        let _hosts = crate::config::session_hosts::force_config_for_test(&config);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .on_thread_start(core.thread_installer((at.0, &at.1, &at.2), &[]))
            .build()
            .unwrap();
        runtime.block_on(async {
            let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let Some(RecordedSeat::Core(target)) = recorded_seat(channel, channel, "antigravity")
            else {
                panic!("missing core seat");
            };
            let endpoint = crate::services::turn_host::launch_endpoint(target.clone());
            let mut owner = test_support::owner(&channel.to_string());
            owner.provider = "antigravity".into();
            owner.logical_key = format!("{logical}-{index}");
            owner.runtime_root = root.display().to_string();
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                         discord_token_hash, channel_id, instance_id)
                     VALUES ($1, 'antigravity', 'idle', 'discord_channel', $2, $3, $4)",
            )
            .bind(format!(
                "antigravity/{}/{}:{}",
                owner.discord_token_hash, owner.owner_node, owner.logical_key
            ))
            .bind(&owner.discord_token_hash)
            .bind(&owner.channel_id)
            .bind(&owner.owner_node)
            .execute(&pool)
            .await
            .unwrap();
            if !matches!(index, 0 | 3 | 4 | 12) {
                Box::pin(successor_input(
                    &pool, &root, &owner, &endpoint, &core, index,
                ))
                .await;
                return;
            }
            let gate = Arc::new(OwnershipGate::default());
            let epoch = gate.acquired();
            let identity = SessionIdentityKind::DiscordChannel;
            let launch = async |execution_nonce, epoch| {
                let plan = RecordedStdio {
                    logical_channel: channel,
                    core: Some(crate::services::agy_acp::plan::RelayCore {
                        endpoint: endpoint.clone(),
                        witness: Some(core.host().server_witness().unwrap()),
                    }),
                    owner: owner.clone(),
                    identity,
                    execution_nonce,
                };
                let provider = agy_acp::lifecycle_tests::fake_launch(&root, "pending");
                let relay = Arc::new(
                    RelayLaunch::prepare(
                        &root.join("ar"),
                        plan,
                        &provider,
                        "cfg".into(),
                        Path::new("/bin/false"),
                    )
                    .unwrap(),
                );
                launch_bound(&pool, channel, &relay, &gate, epoch).await
            };
            let transition_host = Transition {
                locks: SessionTransitionLocks::default(),
                token: owner.discord_token_hash.clone(),
            };
            let channel_id = ChannelId::new(channel);
            let prepare = async |epoch| {
                let transition = UnplacedLease::try_acquire(&transition_host, channel_id).unwrap();
                let seat = RecordedSeat::Core(target.clone());
                let admission = (&transition, (&gate, epoch));
                available(&pool, &owner, Some(&seat), admission, None).await
            };
            if index == 12 {
                let first = Uuid::new_v4();
                core.world().crash = true;
                assert!(launch(first, epoch).await.is_err());
                core.world().down = false;
                let previous = stored(&pool, &owner).await;
                assert_eq!(previous.state, HostedState::Pending);
                assert_eq!(previous.execution_nonce, first.simple().to_string());
                let calls = core.world().calls.clone();
                let refused = launch(Uuid::new_v4(), epoch).await.unwrap_err();
                assert!(refused.contains("Occupied"), "{refused}");
                assert_eq!(stored(&pool, &owner).await, previous);
                assert_eq!(core.world().calls, calls);
                return;
            }
            core.world().crash = true;
            assert!(launch(Uuid::new_v4(), epoch).await.is_err());
            let prior = QUIET.replace(Some(Duration::ZERO));
            assert!(prepare(epoch).await.is_err());
            assert_eq!(core.world().sessions.len(), 1);
            core.world().down = false;
            let next_epoch = gate.acquired();
            assert!(prepare(epoch).await.is_err());
            assert!(core.world().sessions[0].live);
            let pending = stored(&pool, &owner).await;
            assert_eq!(pending.state, HostedState::Pending);
            assert!(pending.location.is_none());
            if index == 3 {
                core.world().refuse_destroy = true;
                assert!(prepare(next_epoch).await.is_err());
                assert_eq!(stored(&pool, &owner).await, pending);
                assert!(core.world().sessions[0].live);
                assert!(
                    launch(Uuid::new_v4(), next_epoch)
                        .await
                        .unwrap_err()
                        .contains("Occupied")
                );
                core.world().refuse_destroy = false;
                core.world().sessions[0].end(Some(0));
            }
            if index == 4 {
                let world = core.shared_world();
                core.world().before_kill = Some(Box::new(move || {
                    let after = world.clone();
                    world.lock().unwrap().before_read =
                        Some(Box::new(move || after.lock().unwrap().down = true));
                }));
                assert!(prepare(next_epoch).await.is_err());
                assert_eq!(stored(&pool, &owner).await, pending);
                assert!(!core.world().sessions[0].live);
                core.world().down = false;
            }
            prepare(next_epoch).await.unwrap();
            QUIET.set(prior);
            let retired = stored(&pool, &owner).await;
            assert_eq!(retired.state, HostedState::Retired);
            assert_eq!(retired.execution_nonce, pending.execution_nonce);
            assert_eq!(
                core.world()
                    .calls
                    .iter()
                    .filter(|m| *m == "terminal.kill")
                    .count(),
                1
            );
            assert!(!core.world().sessions[0].live);
            let next = Uuid::new_v4();
            launch(next, next_epoch).await.unwrap();
            let current = stored(&pool, &owner).await;
            assert_eq!(current.state, HostedState::Bound);
            assert_eq!(current.execution_nonce, next.simple().to_string());
            assert_eq!(core.world().sessions.iter().filter(|s| s.live).count(), 1);
        });
    }

    mod prepared_tests;
}

mod thinking_translation;

#[tokio::test]
async fn parked_timer_reservation_retries_the_claimed_nonce_without_taking_new_input_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        ExpectedExecution, HostedExecution, HostedLocation, HostedOwner, HostedRecord, HostedState,
        ProcessStamp, SourceRef,
    };
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = tempfile::tempdir().unwrap();
    let execution = Uuid::new_v4();
    let owner = HostedOwner {
        provider: "antigravity".into(),
        channel_id: "7".into(),
        discord_token_hash: "fixture".into(),
        logical_key: "timer-boot".into(),
        owner_node: "fixture-node".into(),
        runtime_root: root.path().display().to_string(),
    };
    let source = SourceRef {
        channel: owner.channel_id.clone(),
        provider: owner.provider.clone(),
        logical_key: owner.logical_key.clone(),
        runtime_root: owner.runtime_root.clone(),
        execution_nonce: execution.simple().to_string(),
        initial_source: Some(format!(
            "{}:{}",
            Uuid::new_v4(),
            root.path().join("relay").display()
        )),
        baseline_event_seq: None,
    };
    let mut record = HostedExecution::pending(owner, source.execution_nonce.clone(), source);
    record.state = HostedState::Bound;
    record.location = Some(HostedLocation {
        host: "herdr_core".into(),
        execution_node: "fixture-node".into(),
        endpoint_config_key: "fixture".into(),
        socket_addr: root.path().join("sock").display().to_string(),
        named_session: "timer-boot".into(),
        pane_id: "fixture-pane".into(),
    });
    let process = ProcessStamp {
        pid: 11,
        start: "fixture-start".into(),
    };
    record.expected = Some(ExpectedExecution {
        binding_provider: record.owner.provider.clone(),
        binding_nonce: record.execution_nonce.clone(),
        root: process.clone(),
        provider_process: process,
        provenance: "fixture".into(),
    });
    assert!(matches!(
        HostedRecord::decode(Some(&serde_json::to_value(&record).unwrap())),
        HostedRecord::Known(_)
    ));
    let next = Uuid::new_v4();
    let timer = turn_lease(
        7,
        crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE + 7,
    );
    sqlx::query("INSERT INTO sessions(session_key,provider,status,identity_kind,channel_id,discord_token_hash,instance_id,hosted_execution,active_turn_nonce)
                 VALUES ('timer-boot','antigravity','turn_active','discord_channel','7','fixture','fixture-node',$1,$2)")
        .bind(sqlx::types::Json(&record)).bind(next.to_string()).execute(&pool).await.unwrap();
    let raw = serde_json::to_value(&record).unwrap();
    let claim = || boot_recovery::check_owner(&pool, &record, &raw, Some(timer));
    let read = || {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT active_turn_nonce FROM sessions WHERE session_key='timer-boot'",
        )
        .fetch_one(&pool)
    };
    assert!(!claim().await.unwrap());
    assert_eq!(read().await.unwrap(), Some(next.to_string()));
    sqlx::query(
        "UPDATE sessions SET active_turn_nonce=NULL,status='idle' WHERE session_key='timer-boot'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(claim().await.unwrap());
    assert_eq!(read().await.unwrap(), Some(timer.key.nonce.to_string()));
    assert!(unfinished(root.path(), 7).unwrap().is_empty());
    assert!(claim().await.unwrap());
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    drop(
        LiveReplay::reserve_recorded(
            root.path(),
            &gate,
            epoch,
            timer,
            (execution, &[], None),
            None,
        )
        .unwrap(),
    );
    let restored = unfinished(root.path(), 7).unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].lease, timer);
}

pub(crate) async fn restarted_footer(
    root: &std::path::Path,
    launch: &crate::services::agy_acp::relay::launch::RelayLaunch,
    request: crate::services::agy_acp::relay::launch::RecordedRequest<'_>,
    observer: &mut impl crate::services::agy_acp::relay::launch::RecordedObserver,
) -> String {
    let (gate, key) = (OwnershipGate::default(), request.key);
    let (epoch, channel) = (gate.acquired(), key.destination.get());
    let lease = TurnLease {
        key,
        revision: NonZeroU64::MIN,
    };
    let source = (launch.header().execution_nonce, &[][..], None);
    drop(LiveReplay::reserve_recorded(root, &gate, epoch, lease, source, None).unwrap());
    crate::services::agy_acp::relay::launch::prompt_recorded(
        launch,
        request,
        (&gate, epoch),
        observer,
    )
    .await
    .unwrap();
    gate.acquired();
    record_custody_scan(root, [channel]);
    let (relay, wire) = ((launch.dir(), launch.header(), None, None), Wire::default());
    let recovered = recover_custody(root, channel, relay, &gate, &wire, &Delivery, &Settled);
    assert!(recovered.await.unwrap());
    let messages = wire.messages.lock().unwrap();
    messages.last().unwrap().content.clone()
}

pub(crate) async fn check_timer_settlement(
    root: &std::path::Path,
    prompt: &crate::services::agy_acp::relay::output::RecordedPrompt,
    expected_body: &str,
) {
    let (key, execution) = prompt.ownership();
    let lease = TurnLease {
        key,
        revision: id(1),
    };
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let mut live =
        LiveReplay::reserve_recorded(root, &gate, epoch, lease, (execution, &[], None), None)
            .unwrap();
    let plan = live.seal(prompt, None, Default::default(), None).unwrap();
    assert_eq!(plan.done_body(), Some(expected_body));
    let footer = plan.footer.payload.clone();
    assert_eq!(footer.is_empty(), expected_body.is_empty());
    assert!(!footer.contains("최근 대화"));
    drop(live);
    let wire = Wire::default();
    let effects = Effects::default();
    effects.active.set(Some(lease));
    effects.session.set(Some(lease));
    effects.queued.set(true);
    for _ in 0..16 {
        let states =
            crate::services::tui_o::store::agy_delivery::survey(root, key.destination.get())
                .unwrap();
        let plan =
            Plan::restore(&states.into_iter().find(|s| s.lease() == lease).unwrap()).unwrap();
        let mut replay = Replay::recover_recorded(root, &gate, epoch, &plan).unwrap();
        if replay.advance(&wire, &Delivery, &effects).await.unwrap() == Progress::Complete {
            break;
        }
    }
    assert!(unfinished(root, key.destination.get()).unwrap().is_empty());
    let expected = if expected_body.is_empty() {
        vec![]
    } else {
        vec![expected_body, footer.as_str()]
    };
    let posts = wire.messages.lock().unwrap();
    assert_eq!(
        posts
            .iter()
            .map(|msg| msg.content.as_str())
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!((effects.releases.get(), effects.claims.get()), (1, 1));
}

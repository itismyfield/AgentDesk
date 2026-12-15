use std::cell::{Cell, RefCell};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::plan::{Seal, Terminal};
use super::*;
use crate::domain::message_split::DISCORD_MSG_LIMIT;
use crate::services::tui_o::store::agy_delivery::TurnKey;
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
        let root = tempfile::tempdir().unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root.path())
            .unwrap()
            .unwrap();
        let now = chrono::Utc::now();
        let era = store
            .begin_fixture_era(&[7], now, |channel| {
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
        let key = TurnKey {
            destination: id(7),
            id: id(100),
            nonce: Uuid::new_v4(),
        };
        let lease = TurnLease {
            key,
            revision: id(1),
        };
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
        self.store.open_channel(&self.era, 7).unwrap().unwrap()
    }

    fn plan(&self, body: &str) -> Plan {
        Plan::derive(
            Seal {
                key: self.key,
                last_seq: 8,
                terminal: Terminal::Done {
                    conversation: self.key.nonce,
                    body: body.into(),
                    sha256: hash(body),
                    split_version: 1,
                },
            },
            None,
        )
        .unwrap()
    }

    fn dir(&self) -> PathBuf {
        self.root.path().join("o_store/7/agy-delivery")
    }
}

#[derive(Default)]
struct Wire {
    messages: Mutex<Vec<Evidence>>,
    calls: Arc<AtomicUsize>,
    edits: AtomicUsize,
    history_access_denied: AtomicBool,
    next: Mutex<Option<Post>>,
    minted: Mutex<Option<NonZeroU64>>,
    after_created: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    blocked: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

impl Wire {
    fn append_unrelated(&self, channel: u64, count: usize) {
        let mut messages = self.messages.lock().unwrap();
        let start = 1000 + messages.len() as u64;
        messages.extend((start..start + count as u64).map(|message| Evidence {
            id: id(message),
            channel,
            bot: 8,
            content: "unrelated Discord message".into(),
            correlation: None,
        }));
    }
}

impl Transport for Wire {
    fn bot(&self) -> Option<NonZeroU64> {
        Some(id(9))
    }

    async fn post(&self, channel: u64, piece: &Piece) -> Post {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let outcome = self.next.lock().unwrap().take();
        if let Some(Post::NotSent(_)) = outcome {
            return outcome.unwrap();
        }
        let message = {
            let mut wire = self.messages.lock().unwrap();
            let message = self
                .minted
                .lock()
                .unwrap()
                .take()
                .unwrap_or(id(1000 + wire.len() as u64));
            wire.push(Evidence {
                id: message,
                channel,
                bot: 9,
                content: piece.payload.clone(),
                correlation: Some(piece.correlation.clone()),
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
        outcome.unwrap_or(Post::Created(message))
    }

    async fn history_before(
        &self,
        _channel: u64,
        before: Option<NonZeroU64>,
    ) -> Result<Vec<Evidence>, String> {
        let messages = self.messages.lock().unwrap();
        let mut newest_first: Vec<&Evidence> = messages.iter().collect();
        newest_first.sort_by_key(|item| std::cmp::Reverse(item.id));
        Ok(newest_first
            .into_iter()
            .filter(|item| before.is_none_or(|id| item.id < id))
            .take(HISTORY_PAGE)
            .map(|item| Evidence {
                id: item.id,
                channel: item.channel,
                bot: item.bot,
                content: item.content.clone(),
                correlation: item.correlation.clone(),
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
                content: item.content.clone(),
                correlation: item.correlation.clone(),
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
        let mut messages = self.messages.lock().unwrap();
        let Some(message) = messages.iter_mut().find(|item| {
            item.channel == channel
                && item.id == id
                && item.bot == 9
                && item.correlation.as_deref() == Some(before.correlation.as_str())
                && item.content == before.payload
        }) else {
            return Post::NotSent("mismatch".into());
        };
        message.content = next.payload.clone();
        self.next
            .lock()
            .unwrap()
            .take()
            .unwrap_or(Post::Created(id))
    }
}

struct Delivery;

impl DeliveryLease for Delivery {
    type Held = ();
    fn try_acquire(&self, _channel: u64, _serial: u64) -> Option<()> {
        Some(())
    }
}

#[derive(Default)]
struct Effects {
    inflight: Cell<Option<TurnLease>>,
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
    fn apply(
        &self,
        lease: TurnLease,
        effect: Effect,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.calls.borrow_mut().push(effect);
        match effect {
            Effect::ClearInflight if self.inflight.get() == Some(lease) => self.inflight.set(None),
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

async fn finish(replay: &mut Replay<'_>, wire: &Wire, effects: &Effects) {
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
                    &fixture.dir(),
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
            key,
            last_seq: 8,
            terminal: Terminal::Done {
                conversation: "41ba1a3e-af8b-4bf8-9046-5d6cce583862".parse().unwrap(),
                body: body.into(),
                sha256: hash(body),
                split_version: 1,
            },
        },
        Some(&origin),
    )
    .unwrap();
    let path = fixture.dir().join("100.json");
    let read = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    let restore = || {
        serde_json::from_slice::<State>(&fs::read(&path).unwrap())
            .unwrap()
            .restore_plan()
    };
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
    *wire.next.lock().unwrap() = Some(Post::Unknown);
    assert!(matches!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::Held(_)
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
    assert_eq!(
        plan.body[0].correlation,
        "agy:d1b1bc77844b20fbd5014fdad725cd98"
    );
    assert_eq!(
        plan.footer.correlation,
        "agy:263db32850725de60bbcb098ddb2ad1c"
    );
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
async fn recorded_activity_keeps_prepared_post_then_edits_its_single_message() {
    use crate::services::agy_acp::relay::output::RenderedActivity;
    use crate::services::tui_o::store::agy_delivery::{Journal, holds_recorded};

    let root_dir = tempfile::tempdir().unwrap();
    let root = root_dir.path();
    let key = TurnKey {
        destination: id(7),
        id: id(100),
        nonce: Uuid::new_v4(),
    };
    let lease = TurnLease {
        key,
        revision: id(1),
    };
    let gate = OwnershipGate::default();
    let port = Wire::default();
    let effects = Effects::default();
    let revision = |text: &str| RenderedActivity {
        ordinal: 0,
        piece: 0,
        body_offset: 0,
        payload: text.to_owned(),
    };
    let execution = Uuid::new_v4();
    assert!(matches!(
        LiveReplay::reserve_recorded(root, &gate, 1, lease, execution, None),
        Err(Error::Authority)
    ));
    assert!(!root.join("o_store").exists());
    assert!(!holds_recorded(root, key, execution).unwrap());

    let epoch = gate.acquired();
    assert!(LiveReplay::open_recorded(root, &gate, epoch, lease, execution, None).is_err());
    let mut live =
        LiveReplay::reserve_recorded(root, &gate, epoch, lease, execution, None).unwrap();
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
    assert_eq!(live.queue(revision("thinking")).unwrap(), Progress::More);
    *port.next.lock().unwrap() = Some(Post::Unknown);
    assert!(matches!(
        live.advance(0, &port, &Delivery).await.unwrap(),
        Progress::Held(_)
    ));
    assert_eq!(live.queue(revision("final card")).unwrap(), Progress::More);
    drop(live);
    assert!(LiveReplay::reserve_recorded(root, &gate, epoch, lease, execution, None).is_err());
    assert!(LiveReplay::open_recorded(root, &gate, epoch, lease, Uuid::new_v4(), None).is_err());
    let mut live = LiveReplay::open_recorded(root, &gate, epoch, lease, execution, None).unwrap();
    assert_eq!(
        live.advance(0, &port, &Delivery).await.unwrap(),
        Progress::More
    );
    *port.next.lock().unwrap() = Some(Post::Unknown);
    assert!(matches!(
        live.advance(0, &port, &Delivery).await.unwrap(),
        Progress::Held(_)
    ));
    assert_eq!(live.queue(revision("latest card")).unwrap(), Progress::More);
    drop(live);
    assert_eq!(port.calls.load(Ordering::Relaxed), 1);
    assert_eq!(port.edits.load(Ordering::Relaxed), 1);
    assert!(!idle_clear(root, 7, execution));

    let plan = Plan::record(
        Seal {
            key,
            last_seq: 51,
            terminal: Terminal::Done {
                conversation: key.nonce,
                body: "final reply".into(),
                sha256: hash("final reply"),
                split_version: 1,
            },
        },
        None,
        Some("-# 완료".into()),
    )
    .unwrap();
    Journal::live_recorded(root, lease, execution, None, false)
        .unwrap()
        .seal(plan.stamp())
        .unwrap();
    let path = root.join("o_store/7/agy-delivery/100.json");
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
        recovery::sealed_plans(root, 7).unwrap().as_slice(),
        std::slice::from_ref(&plan)
    );

    let pane = Fixture::new();
    assert!(
        LiveReplay::reserve_recorded(pane.root.path(), &gate, epoch, lease, execution, None)
            .is_err()
    );
    assert!(!pane.dir().exists());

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
async fn boot_recovers_a_sealed_nonzero_journal_after_its_session_disappears_pg() {
    use crate::services::provider::ProviderKind;
    use crate::services::tui_o::{channel_policy::BootChannels, cutover, ownership};

    struct Probe(AtomicUsize);

    impl Projection for Probe {
        async fn apply(&self, _: TurnLease, _: Effect) -> Result<(), String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        async fn wake_queue(&self, _: TurnLease) -> Result<QueueEvidence, String> {
            Ok(QueueEvidence::CheckedEmpty)
        }
    }

    let root = crate::config::TestRuntimeRootGuard::new();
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
    let key = TurnKey {
        destination: id(7),
        id: id(100),
        nonce: Uuid::new_v4(),
    };
    let lease = TurnLease {
        key,
        revision: id(1),
    };
    let execution = Uuid::new_v4();
    let plan = Plan::record(
        Seal {
            key,
            last_seq: 42,
            terminal: Terminal::Failed,
        },
        None,
        Some(super::plan::FAILED_FOOTER.into()),
    )
    .unwrap();
    drop(LiveReplay::reserve_recorded(root.path(), &gate, epoch, lease, execution, None).unwrap());
    Journal::live_recorded(root.path(), lease, execution, None, false)
        .unwrap()
        .seal(plan.stamp())
        .unwrap();
    let inflight = root.path().join("inflight-fixture");
    boot_recovery::discover_before_reap(inflight.clone(), Some(&pool), &provider)
        .await
        .unwrap();
    assert!(idle_scan_complete(root.path()));
    let posts = Arc::new(AtomicUsize::new(0));
    let effects = Probe(AtomicUsize::new(0));
    let recover = || {
        boot_recovery::recover_pending(
            boot_recovery::RecoveryScope {
                inflight_root: &inflight,
                root: root.path(),
                pool: &pool,
                provider: &provider,
                token_hash: "fixture",
            },
            std::future::ready(Some(Wire {
                calls: posts.clone(),
                ..Wire::default()
            })),
            &Delivery,
            &effects,
            |_| std::future::ready(Ok(None)),
        )
    };
    sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id)
        VALUES ('fixture-foreign','antigravity','idle','discord_channel','other-bot','7')")
        .execute(&pool).await.unwrap();
    recover().await;
    assert_eq!(posts.load(Ordering::Relaxed), 0);
    sqlx::query("DELETE FROM sessions WHERE session_key='fixture-foreign'")
        .execute(&pool)
        .await
        .unwrap();
    recover().await;
    recover().await;
    assert_eq!(posts.load(Ordering::Relaxed), 1);
    assert_eq!(effects.0.load(Ordering::Relaxed), 2);
    assert!(idle_clear(root.path(), 7, execution));
    gate.close();
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn recorded_unsent_custody_releases_only_the_old_turn_and_wakes_its_next_input() {
    for reserved in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let lease = TurnLease {
            revision: id(1),
            key: TurnKey {
                destination: id(7),
                id: id(100),
                nonce: Uuid::new_v4(),
            },
        };
        let execution = Uuid::new_v4();
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        let effects = Effects::default();
        effects.inflight.set(Some(lease));
        effects.active.set(Some(lease));
        effects.queued.set(true);
        let wire = Wire::default();
        if reserved {
            let plan =
                LiveReplay::reserve_recorded(root.path(), &gate, epoch, lease, execution, None)
                    .unwrap()
                    .seal_unsent()
                    .unwrap();
            assert!(plan.body.is_empty());
            let plans = recovery::sealed_plans(root.path(), 7).unwrap();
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
            assert!(recovery::sealed_plans(root.path(), 7).unwrap().is_empty());
            assert_eq!(
                wire.messages.lock().unwrap()[0].content,
                "-# Antigravity 실행 실패"
            );
        } else {
            finish_unreserved(&gate, epoch, lease, &effects)
                .await
                .unwrap();
            assert!(recovery::sealed_plans(root.path(), 7).unwrap().is_empty());
        }
        assert_eq!(wire.calls.load(Ordering::Relaxed), usize::from(reserved));
        assert!(effects.inflight.get().is_none());
        assert!(effects.active.get().is_none());
        assert_eq!(effects.releases.get(), 1);
        assert_eq!(effects.wake_requests.get(), 1);
        assert_eq!(effects.claims.get(), 1);
    }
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
            let old = TurnLease {
                key: TurnKey {
                    destination: id(7),
                    id: id(100),
                    nonce: Uuid::new_v4(),
                },
                revision: id(1),
            };
            let gate = OwnershipGate::default();
            let epoch = gate.acquired();
            let mut reservation =
                LiveReplay::reserve_recorded(root.path(), &gate, epoch, old, execution, None)
                    .unwrap();
            let controller = Controller::attach(&dir, &header).await.unwrap();
            gate.lost();
            assert!(matches!(reservation.seal_unsent(), Err(Error::Authority)));
            drop(reservation);
            let epoch = gate.acquired();
            record_custody_scan(root.path(), [7]);
            let port = Wire::default();
            let effects = Effects::default();
            effects.inflight.set(Some(old));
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
            assert_eq!(effects.inflight.get(), Some(old));
            assert_eq!(port.calls.load(Ordering::Relaxed), 0);
            drop(controller);
            while !recover().await.unwrap() {
                tokio::task::yield_now().await;
            }
            assert!(recover().await.unwrap());
            assert_eq!(port.calls.load(Ordering::Relaxed), 1);
            assert_eq!(
                port.messages.lock().unwrap()[0].content,
                "-# Antigravity 실행 실패"
            );
            assert!(effects.inflight.get().is_none());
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
                LiveReplay::reserve_recorded(root.path(), &gate, epoch, next, execution, None)
                    .unwrap(),
            );
            effects.inflight.set(Some(next));
            let mut controller = Controller::attach(&dir, &header).await.unwrap();
            controller
                .intent(output::prompt_intent(next.key))
                .await
                .unwrap();
            drop(controller);
            while !recover().await.unwrap() {
                tokio::task::yield_now().await;
            }
            assert!(effects.inflight.get().is_none());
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
            let lease = TurnLease {
                revision: id(1),
                key: TurnKey {
                    destination: id(7),
                    id: id(100),
                    nonce: Uuid::new_v4(),
                },
            };
            let gate = OwnershipGate::default();
            let epoch = gate.acquired();
            drop(
                LiveReplay::reserve_recorded(root.path(), &gate, epoch, lease, execution, None)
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
            effects.inflight.set(Some(lease));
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
                "-# Antigravity 실행 실패"
            );
            assert_eq!(
                *effects.calls.borrow(),
                [Effect::ClearInflight, Effect::ReleaseLease]
            );
            assert_eq!(effects.claims.get(), 1);
        },
        WAIT_CAP,
    )
    .await;
}

#[tokio::test]
async fn recorded_recovery_waits_for_the_live_controller_and_replies_to_its_pending_permission() {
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
printf '%s\n' '{"jsonrpc":"2.0","id":"permission","method":"session/request_permission","params":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7","options":[{"kind":"allow_always","optionId":"persistent"},{"kind":"allow_once","optionId":"once"}]}}'
IFS= read -r reply || exit 2
case "$reply" in
  *'"id":"permission"'*'"optionId":"once"'*)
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
        let lease = TurnLease {
            revision: id(1),
            key: TurnKey {
                destination: id(7),
                id: id(100),
                nonce: Uuid::new_v4(),
            },
        };
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        drop(LiveReplay::reserve_recorded(
            root.path(), &gate, epoch, lease, execution, None,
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
                if let crate::services::agy_acp::relay::Record::Inbound { raw } = entry.record
                    && serde_json::from_slice::<serde_json::Value>(&raw).unwrap()["method"]
                        == "session/request_permission"
                {
                    break 'permission;
                }
            }
            end = controller.after(end).await.unwrap();
        }

        let port = Wire::default();
        let effects = Effects::default();
        effects.inflight.set(Some(lease));
        effects.active.set(Some(lease));
        record_custody_scan(root.path(), [7]);
        let recover = || recover_custody(
            root.path(), 7, (&relay_dir, &header, Some(HostRecovery::SameExecution), None),
            &gate, &port, &Delivery, &effects,
        );
        assert!(!recover().await.unwrap(), "live controller was stolen");
        assert!(effects.calls.borrow().is_empty());
        drop(controller);
        loop {
            if recover().await.unwrap() {
                break;
            }
            tokio::task::yield_now().await;
        }
        running.await.unwrap().unwrap();
        let messages = port.messages.lock().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].content, "recovered answer");
        assert_eq!(effects.releases.get(), 1);
    }, WAIT_CAP).await;
}

#[tokio::test]
async fn recorded_finish_reports_held_then_delivers_all_twenty_chunks_once() {
    use crate::services::tui_o::store::agy_delivery::Journal;

    let root = tempfile::tempdir().unwrap();
    let lease = TurnLease {
        revision: id(1),
        key: TurnKey {
            destination: id(7),
            id: id(100),
            nonce: Uuid::new_v4(),
        },
    };
    let execution = Uuid::new_v4();
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let body = "x".repeat(39_000);
    let plan = Plan::record(
        Seal {
            key: lease.key,
            last_seq: 80,
            terminal: Terminal::Done {
                conversation: execution,
                sha256: hash(&body),
                body: body.clone(),
                split_version: 1,
            },
        },
        None,
        Some(DONE_FOOTER.into()),
    )
    .unwrap();
    assert_eq!(plan.body.len(), 20);
    Journal::live_recorded(root.path(), lease, execution, None, true)
        .unwrap()
        .seal(plan.stamp())
        .unwrap();
    let port = Wire::default();
    let effects = Effects::default();
    effects.inflight.set(Some(lease));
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
    assert!(
        finish_recorded(root.path(), &gate, epoch, &plan, &port, &Delivery, &effects)
            .await
            .unwrap()
    );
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
async fn exact_replay_keeps_v4_footer_bytes_after_custody_is_reopened() {
    let fixture = Fixture::new();
    let output = "one recorded Antigravity answer";
    let footer = "-# 완료 · Gemini · 5h 27%";
    let plan = Plan::record(
        Seal {
            key: fixture.key,
            last_seq: 80,
            terminal: Terminal::Done {
                conversation: fixture.key.nonce,
                body: output.into(),
                sha256: hash(output),
                split_version: 1,
            },
        },
        None,
        Some(footer.into()),
    )
    .unwrap();
    let mut store = fixture.open_store();
    let wire = Wire::default();
    let effects = Effects::default();
    let mut replay = Replay::open(
        &mut store,
        &fixture.gate,
        fixture.epoch(),
        fixture.lease,
        &plan,
    )
    .unwrap();
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More,
    );
    drop(replay);
    let path = fixture.dir().join("100.json");
    let first: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(first["version"], 4);
    assert_eq!(first["recorded"]["footer"], footer);
    let state = serde_json::from_value::<State>(first.clone()).unwrap();
    let restored = state.restore_plan().unwrap();
    assert_eq!(restored.footer.payload.as_bytes(), footer.as_bytes());
    assert_eq!(restored.fingerprint, plan.fingerprint);
    let mut altered = first;
    altered["recorded"]["footer"] = "-# 완료 · Gemini · 5h 99%".into();
    assert!(
        serde_json::from_value::<State>(altered)
            .unwrap()
            .restore_plan()
            .is_err()
    );
    let mut replay =
        Replay::recover(&mut store, &fixture.gate, fixture.epoch(), &restored).unwrap();
    finish(&mut replay, &wire, &effects).await;
    let messages = wire.messages.lock().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].content, output);
    assert_eq!(messages[1].content, footer);
}

#[tokio::test]
async fn receipt_write_rejection_recovers_the_exact_post() {
    let fixture = Fixture::new();
    let plan = fixture.plan("short answer");
    let wire = Wire::default();
    let effects = Effects::default();
    let mut store = fixture.open_store();
    let mut replay = Replay::open(
        &mut store,
        &fixture.gate,
        fixture.epoch(),
        fixture.lease,
        &plan,
    )
    .unwrap();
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
    let mut replay = Replay::open(
        &mut store,
        &fixture.gate,
        fixture.epoch(),
        fixture.lease,
        &plan,
    )
    .unwrap();
    wire.history_access_denied.store(true, Ordering::Relaxed);
    assert!(matches!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::Held(_)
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
    let mut replay = Replay::open(
        &mut store,
        &fixture.gate,
        fixture.epoch(),
        fixture.lease,
        &plan,
    )
    .unwrap();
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
async fn exact_receipt_survives_more_than_1000_later_messages() {
    let mut fixture = Fixture::new();
    fixture.key.id = id(1 << 63);
    fixture.lease.key = fixture.key;
    let plan = fixture.plan("short answer");
    let wire = Wire::default();
    wire.append_unrelated(fixture.key.destination.get(), 1);
    let effects = Effects::default();
    let mut store = fixture.open_store();
    let mut replay = Replay::open(
        &mut store,
        &fixture.gate,
        fixture.epoch(),
        fixture.lease,
        &plan,
    )
    .unwrap();
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More
    );
    *wire.next.lock().unwrap() = Some(Post::Unknown);
    assert!(matches!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::Held(_)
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
        correlation: None,
    });
    let posted = id(millisecond | 3);
    *wire.minted.lock().unwrap() = Some(posted);
    let effects = Effects::default();
    let mut store = fixture.open_store();
    let mut replay = Replay::open(
        &mut store,
        &fixture.gate,
        fixture.epoch(),
        fixture.lease,
        &plan,
    )
    .unwrap();
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More
    );
    reject_first_receipt(&fixture, &mut replay, &wire, &effects).await;
    drop(replay);
    drop(store);
    let mut store = fixture.open_store();
    let mut replay = Replay::recover(&mut store, &fixture.gate, fixture.epoch(), &plan).unwrap();
    assert_eq!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::More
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
    let mut replay = Replay::open(
        &mut store,
        &fixture.gate,
        fixture.epoch(),
        fixture.lease,
        &plan,
    )
    .unwrap();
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
    let mut replay = Replay::open(
        &mut store,
        &fixture.gate,
        fixture.epoch(),
        fixture.lease,
        &plan,
    )
    .unwrap();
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
    *wire.next.lock().unwrap() = Some(Post::Unknown);
    assert!(matches!(
        replay.advance(&wire, &Delivery, &effects).await.unwrap(),
        Progress::Held(_)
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
            },
        },
        None,
    )
    .unwrap()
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
    use crate::db::dispatched_sessions::hosted_execution::{ExpectedExecution, test_support};
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedLookup, HostedRecord, HostedState, load_hosted_execution_pg,
    };
    use crate::services::agy_acp::{self, plan::RecordedStdio, relay::launch::RelayLaunch};
    use crate::services::herdr_launch::{EvidenceProbe, HerdrCreateOutcome, HerdrCreateRequest};
    use crate::services::herdr_launch::{HerdrLaunchEndpoint, HerdrLaunchHost};
    use crate::services::session_host::{EvidenceGap, RestoreResume, ServerWitness};
    use crate::services::session_host::{PaneProvider, PaneReading};
    use crate::services::tui_o::ownership::OwnershipGate;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use uuid::Uuid;

    struct Host(AtomicUsize);

    impl HerdrLaunchHost for Host {
        fn mode(&self, _: &HerdrLaunchEndpoint) -> crate::config::session_hosts::EndpointMode {
            crate::config::session_hosts::EndpointMode::LegacyDedicated
        }

        fn restore_resume(&self, _: &HerdrLaunchEndpoint) -> RestoreResume {
            RestoreResume::Off {
                witness: ServerWitness::for_test(1),
            }
        }

        fn create(&self, _: &HerdrCreateRequest) -> HerdrCreateOutcome {
            self.0.fetch_add(1, Ordering::SeqCst);
            HerdrCreateOutcome::Created {
                pane_id: "w1:p1".into(),
            }
        }

        fn launch_evidence(&self, probe: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
            if self.0.load(Ordering::SeqCst) == 1 {
                return Err(EvidenceGap::NoneYet);
            }
            let mut evidence = test_support::expected(&probe.execution_nonce, 100);
            evidence.binding_provider = probe.provider.clone();
            Ok(evidence)
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn recorded_failed_bind_holds_until_absence_then_allows_one_successor_pg() {
        let _guard = crate::config::TestRuntimeRootGuard::new();
        let root = crate::config::runtime_root().unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut owner = test_support::owner("1479671301387059300");
        owner.provider = "antigravity".into();
        owner.logical_key = "AgentDesk-antigravity-hosted".into();
        owner.runtime_root = root.display().to_string();
        let channel = owner.channel_id.parse().unwrap();
        sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, instance_id) VALUES ($1, 'antigravity', 'idle', 'discord_channel', $2, $3, $4)")
        .bind(format!("antigravity/{}/{}:{}",owner.discord_token_hash,owner.owner_node,owner.logical_key))
        .bind(&owner.discord_token_hash).bind(&owner.channel_id).bind(&owner.owner_node)
        .execute(&pool).await.unwrap();
        let endpoint = HerdrLaunchEndpoint {
            execution_node: owner.owner_node.clone(),
            config_key: "herdr.default".into(),
            socket_addr: "/adk/herdr.sock".into(),
            herdr_session: "agentdesk".into(),
        };
        let host = Arc::new(Host(AtomicUsize::new(0)));
        let identity = SessionIdentityKind::DiscordChannel;
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        let launch = async |execution_nonce| {
            let plan = RecordedStdio {
                logical_channel: channel,
                endpoint: endpoint.clone(),
                owner: owner.clone(),
                identity,
                execution_nonce,
                witness: ServerWitness::for_test(1),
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
            launch_bound(&pool, channel, &relay, host.clone(), &gate, epoch).await
        };
        let first = Uuid::new_v4();
        assert_eq!(
            launch(first).await.unwrap_err(),
            "agy launch is not bound to its approved execution"
        );
        let live = |record: &HostedExecution, _: &HerdrLaunchEndpoint| {
            let seen = test_support::expected(&record.execution_nonce, 100);
            Some(PaneReading::Present {
                root: seen.root,
                provider: PaneProvider::Execution(seen.provider_process),
            })
        };
        let shell = |record: &HostedExecution, _: &HerdrLaunchEndpoint| {
            Some(PaneReading::Present {
                root: test_support::expected(&record.execution_nonce, 100).root,
                provider: PaneProvider::Exited,
            })
        };
        let prepare = |read: fn(&HostedExecution, &HerdrLaunchEndpoint) -> Option<PaneReading>| {
            available(&pool, &owner, &endpoint, None, read)
        };
        assert!(
            available(&pool, &owner, &endpoint, Some("another"), shell)
                .await
                .is_err()
        );
        for read in [
            live as fn(&HostedExecution, &HerdrLaunchEndpoint) -> Option<PaneReading>,
            |_, _| Some(PaneReading::Unreadable("offline".into())),
        ] {
            assert!(prepare(read).await.is_err());
            assert!(
                matches!(load_hosted_execution_pg(&pool, lookup(&owner, identity)).await,
            HostedLookup::Found(row) if matches!(&row.record, HostedRecord::Known(r)
                if r.state == HostedState::Pending && r.execution_nonce == first.simple().to_string()))
            );
        }
        assert_eq!(host.0.load(Ordering::SeqCst), 1);
        let row = prepare(shell).await.unwrap();
        assert!(
            matches!(row.record, HostedRecord::Known(r) if r.state == HostedState::Retired && r.execution_nonce == first.simple().to_string())
        );
        let next = Uuid::new_v4();
        launch(next).await.unwrap();
        assert!(
            matches!(load_hosted_execution_pg(&pool, lookup(&owner, identity)).await,
        HostedLookup::Found(row) if matches!(&row.record, HostedRecord::Known(r)
            if r.state == HostedState::Bound && r.execution_nonce == next.simple().to_string()))
        );
        assert_eq!(host.0.load(Ordering::SeqCst), 2);
    }
}

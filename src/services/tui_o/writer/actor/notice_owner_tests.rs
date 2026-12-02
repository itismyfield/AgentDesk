use super::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const OWNER_NONCE: &str = "73320000000000000000000000000092";
const NAMESPACE: &str = "notice-owner-tests";

#[path = "notice_cache_tests.rs"]
mod cache_tests;
#[path = "notice_resume_tests.rs"]
mod resume_tests;

struct Case {
    path: PathBuf,
    source: crate::services::tui_o::shadow::SourceId,
    logical: String,
    o: OStore,
    port: Arc<Port>,
    _binding: crate::services::discord::krx_tui_o_test_host::admission::BindingRoot,
    _runtime: tempfile::TempDir,
    _guard: crate::config::TestRuntimeRootGuard,
}

fn registration(path: &Path, logical: &str, nonce: &str, id: u64, pre: bool) -> Value {
    let (dev, ino) =
        crate::services::tui_o::shadow::capture::file_identity(&std::fs::metadata(path).unwrap());
    json!({"identity":{"primary":id,"queued_generation":5,"sources":[{"message_id":id,"queued_generation":5}]},
        "attempt":{"nonce":format!("notice-attempt-{id}"),"provider":"claude",
            "target":{"host":"tmux","owner":logical,"root":"/tmp","execution_nonce":nonce},
            "source":if pre { json!({"kind":"pre_source","expected_session_id":"native","expected_transcript":path}) }
                else { json!({"kind":"existing","session_id":"native","transcript":path,"file":[dev,ino],"offset":0}) }}})
}

fn registered_input(key: &Value, frame: &str) -> Value {
    json!({"identity":key["identity"],"attempt":key["attempt"],"original":{"author_id":1},"payload":{"frame":frame}})
}

pub(super) fn ambiguous_registration(
    path: &Path,
    logical: &str,
    nonce: &str,
    frame: &str,
) -> (history::v2::Registry, [Value; 2]) {
    let registry = history::v2::Registry::runtime().unwrap();
    let keys = [8817, 8818].map(|id| registration(path, logical, nonce, id, false));
    for key in &keys {
        registry
            .prepare(NAMESPACE, &registered_input(key, frame))
            .unwrap();
    }
    (registry, keys)
}

pub(super) fn ambiguous_receipt(
    registry: &history::v2::Registry,
    key: &Value,
    path: &Path,
    uuid: &str,
    frame: &str,
) {
    assert_eq!(
        registry.receipt(NAMESPACE, key, (path, 0, "user", Some(uuid), frame)),
        Some(true)
    );
}

pub(super) fn abandon_rival(registry: &history::v2::Registry, keys: &[Value; 2], frame: &str) {
    let mut rival = registered_input(&keys[1], frame);
    rival["phase"] = "reserved".into();
    registry
        .project(&json!({
            "namespace": NAMESPACE,
            "head_injection": registered_input(&keys[0], frame),
            "retained_inputs": [{"input": rival, "disposition": "known_not_sent"}],
            "terminal_identities": []
        }))
        .unwrap();
}

pub(super) fn ambiguous_withdraw(registry: &history::v2::Registry, keys: &[Value; 2], frame: &str) {
    let retained: Vec<_> = keys
        .iter()
        .map(|key| {
            let mut input = registered_input(key, frame);
            input["phase"] = "reserved".into();
            json!({"input":input,"disposition":"known_not_sent"})
        })
        .collect();
    registry
        .project(
            &json!({"namespace":NAMESPACE,"retained_inputs":retained,"terminal_identities":[]}),
        )
        .unwrap();
}

impl Case {
    fn new(label: &str) -> Self {
        let guard = crate::config::TestRuntimeRootGuard::new();
        let runtime = tempfile::tempdir().unwrap();
        let path = runtime.path().join("native.jsonl");
        std::fs::write(&path, b"").unwrap();
        let source =
            crate::services::tui_o::shadow::binding_reader::source_id_for("native", &path).unwrap();
        let logical = format!("notice-owner-{label}");
        let binding = bind(runtime.path(), CHANNEL, &source, &logical, OWNER_NONCE);
        let o = OStore::open_if_enabled(&StoreConfig { enabled: true }, runtime.path())
            .unwrap()
            .unwrap();
        era(&o, &source);
        Self {
            path,
            source,
            logical,
            o,
            port: Arc::new(Port::default()),
            _binding: binding,
            _runtime: runtime,
            _guard: guard,
        }
    }

    fn frame(&self) -> String {
        format!(
            "[User: imessage (ID: 1)]\n[아이메시지 요청 · 시험]\n{}",
            self.logical
        )
    }

    fn register(&self, frame: &str) {
        history::register(
            ("claude", &self.logical, "notice-attempt", "1"),
            &self.path,
            0,
            frame,
        )
        .unwrap();
    }

    fn v2(&self, frame: &str, id: u64, pre: bool) -> (history::v2::Registry, Value) {
        let registry = history::v2::Registry::runtime().unwrap();
        let key = registration(&self.path, &self.logical, OWNER_NONCE, id, pre);
        registry
            .prepare(NAMESPACE, &registered_input(&key, frame))
            .unwrap();
        (registry, key)
    }

    fn input(&self, id: &str, text: &str) {
        append(&self.path, &row(id, text));
        append(
            &self.path,
            &body(&format!("body-{id}"), &format!("answer-{id}")),
        );
    }

    fn open(&self) -> Host {
        let mut actor = host(&self.o, self.port.clone(), Alarms::default(), u64::MAX);
        if actor
            .writer_mut_for_test()
            .store()
            .ledger()
            .input_notices()
            .migration
            .is_none()
        {
            start_migration(&mut actor);
        }
        resume(&mut actor);
        actor
    }

    async fn run(&self, actor: &mut Host) {
        actor
            .refresh_for_test(ShadowProvider::Claude)
            .await
            .unwrap();
        let fresh = actor.read_sources_for_test();
        actor.prepare_notices_for_test(&fresh).await;
        actor
            .deliver_owed_for_test(&crate::services::tui_o::writer::progress::Publisher::new(
                CHANNEL,
            ))
            .await;
    }

    fn notices(&self) -> usize {
        self.port
            .posts
            .lock()
            .unwrap()
            .iter()
            .filter(|text| text.starts_with("-# ⌨️"))
            .count()
    }

    fn excluded(&self, actor: &mut Host, id: &str) {
        assert_eq!(
            actor
                .writer_mut_for_test()
                .store()
                .ledger()
                .excluded(&input_key(id)),
            Some("input_notice_source")
        );
        assert_eq!(self.notices(), 0);
        assert_eq!(actor.notice_debt_extra_for_test(), 0);
    }

    fn collector_ends(&self, frame: &str, enqueue: bool) {
        if enqueue {
            let mut bytes =
                serde_json::to_vec(&json!({"type":"queue-operation","operation":"enqueue",
                "uuid":"enqueue-only","content":frame}))
                .unwrap();
            bytes.push(b'\n');
            append(&self.path, &bytes);
        }
        let (path, frame) = (self.path.clone(), frame.to_owned());
        let reader = std::thread::spawn(move || {
            crate::services::claude_tui::busy_inject::await_receipt(
                (&path, 0, "notice-attempt", &frame),
                std::time::Instant::now()
                    + std::time::Duration::from_millis(if enqueue { 2000 } else { 20 }),
                std::time::Duration::from_millis(2),
            )
        });
        let result = reader.join().unwrap();
        assert_eq!(
            result.is_ok(),
            enqueue,
            "the real collector ended before the user row: {result:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn direct_twin_of_registered_frame_posts_once() {
    let c = Case::new("body-twin");
    let text = "same body";
    let frame = format!("[User: imessage (ID: 1)]\n{text}");
    c.register(&frame);
    c.input("injected", &frame);
    c.input("direct", text);
    let mut actor = c.open();
    c.run(&mut actor).await;
    assert_eq!(c.notices(), 1);
    assert!(
        actor
            .writer_mut_for_test()
            .store()
            .ledger()
            .excluded(&input_key("direct"))
            .is_none()
    );
    assert!(
        matches!(actor.writer_mut_for_test().store().ledger().latest_piece(&input_key("direct"), 0),
        Some((_, record)) if matches!(record.outcome, Some(crate::services::tui_o::store::ledger::PieceOutcome::Posted(_))))
    );
}

#[tokio::test(start_paused = true)]
async fn direct_full_frame_twin_after_registered_owner_posts_once() {
    let c = Case::new("full-frame-twin");
    let frame = c.frame();
    c.register(&frame);
    c.input("injected", &frame);
    let mut actor = c.open();
    c.run(&mut actor).await;
    c.excluded(&mut actor, "injected");
    c.input("direct", &frame);
    c.run(&mut actor).await;
    assert_eq!(c.notices(), 1);
    assert!(
        actor
            .writer_mut_for_test()
            .store()
            .ledger()
            .excluded(&input_key("direct"))
            .is_none()
    );
    assert_eq!(actor.notice_debt_extra_for_test(), 0);
}

#[tokio::test(start_paused = true)]
async fn notice_owner_migrated_v1_registration_keeps_its_historical_scope() {
    let c = Case::new("migrated-v1");
    let frame = c.frame();
    c.register(&frame);
    c.v2(
        "[User: routine (ID: 1)] another registered input",
        8821,
        false,
    );
    c.input("migrated", &frame);
    let mut actor = c.open();
    c.run(&mut actor).await;
    assert_eq!(notice_evidence(&mut actor, &input_key("migrated")), 1);
    c.excluded(&mut actor, "migrated");
}

async fn repeated_nonce_case(separate_namespace: bool) {
    let c = Case::new(if separate_namespace {
        "nonce-namespace"
    } else {
        "nonce-identity"
    });
    let frame = c.frame();
    let (registry, first) = c.v2(&frame, 8823, false);
    c.input("full-key-first", &frame);
    assert_eq!(
        registry.receipt(
            NAMESPACE,
            &first,
            (&c.path, 0, "user", Some("full-key-first"), &frame)
        ),
        Some(true)
    );
    let (second_namespace, mut second) = if separate_namespace {
        ("notice-owner-other", first.clone())
    } else {
        (
            NAMESPACE,
            registration(&c.path, &c.logical, OWNER_NONCE, 8824, false),
        )
    };
    if !separate_namespace {
        second["attempt"]["nonce"] = first["attempt"]["nonce"].clone();
        second["attempt"]["source"]["offset"] = std::fs::metadata(&c.path).unwrap().len().into();
    }
    assert_eq!(first["attempt"]["nonce"], second["attempt"]["nonce"]);
    assert_ne!((NAMESPACE, &first), (second_namespace, &second));
    registry
        .prepare(second_namespace, &registered_input(&second, &frame))
        .unwrap();
    assert!(registry.registered(second_namespace, &second, &c.path, &frame));
    c.input("full-key-second", &frame);
    let mut actor = c.open();
    c.run(&mut actor).await;
    assert_eq!(
        c.notices(),
        0,
        "a receipt must occupy only its full namespace/key"
    );
    c.excluded(&mut actor, "full-key-second");
    assert_eq!(
        *c.port.posts.lock().unwrap(),
        ["answer-full-key-first", "answer-full-key-second"]
    );
}

#[path = "notice_settlement_tests.rs"]
mod settlement_regression;

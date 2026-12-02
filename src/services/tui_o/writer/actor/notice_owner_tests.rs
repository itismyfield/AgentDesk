use super::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const OWNER_NONCE: &str = "73320000000000000000000000000092";
const NAMESPACE: &str = "notice-owner-tests";
struct Case {
    path: PathBuf,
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
async fn registered_imessage_row_never_posted_by_writer() {
    for variant in ["exact", "census", "planned", "unregistered"] {
        let c = Case::new(variant);
        let frame = c.frame();
        let registered =
            (variant != "unregistered").then(|| c.v2(&frame, 8814, variant == "planned"));
        c.input("duplicate", &frame);
        if variant == "exact" {
            let (registry, key) = registered.as_ref().unwrap();
            assert_eq!(
                registry.receipt(
                    NAMESPACE,
                    key,
                    (&c.path, 0, "user", Some("duplicate"), &frame)
                ),
                Some(true)
            );
        }
        let mut actor = c.open();
        c.run(&mut actor).await;
        assert_eq!(c.notices(), 0, "{variant}");
        assert_eq!(
            *c.port.posts.lock().unwrap(),
            ["answer-duplicate"],
            "{variant}"
        );
    }
}

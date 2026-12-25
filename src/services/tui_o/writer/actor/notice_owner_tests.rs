use super::*;
use crate::services::tui_input::human_frame::plain_inject;
use crate::services::tui_o::writer::actor::native_input::NoticeOwner;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

const OWNER_NONCE: &str = "73320000000000000000000000000092";

struct Case {
    path: PathBuf,
    source: crate::services::tui_o::shadow::SourceId,
    logical: String,
    o: OStore,
    port: Arc<Port>,
    record: Arc<Mutex<HashMap<&'static str, NoticeOwner>>>,
    _binding: crate::services::discord::krx_tui_o_test_host::admission::BindingRoot,
    _runtime: tempfile::TempDir,
    _guard: crate::config::TestRuntimeRootGuard,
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
            record: Arc::default(),
            _binding: binding,
            _runtime: runtime,
            _guard: guard,
        }
    }

    fn frame(&self) -> String {
        let body = format!("[아이메시지 요청 · 시험]\n{}", self.logical);
        plain_inject("d", "1", "imessage", "abcdef12", &body)
    }

    fn owned(&self, id: &'static str, owner: NoticeOwner) {
        self.record.lock().unwrap().insert(id, owner);
    }

    fn follow_record(&self, actor: &mut Host) {
        let record = Arc::clone(&self.record);
        actor.answer_notices_for_test(move |id| {
            (record.lock().unwrap().get(id).copied()).unwrap_or(NoticeOwner::Unowned)
        });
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
        self.follow_record(&mut actor);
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
        actor.read_sources_for_test();
        actor.prepare_notices_for_test().await;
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
async fn direct_twin_of_registered_frame_posts_once() {
    let c = Case::new("body-twin");
    let text = "same body";
    let frame = plain_inject("d", "1", "imessage", "abcdef12", text);
    c.owned("injected", NoticeOwner::Injected);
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
    c.owned("injected", NoticeOwner::Injected);
    c.input("injected", &frame);
    let mut actor = c.open();
    c.run(&mut actor).await;
    assert_eq!(c.notices(), 0);
    assert_eq!(actor.notice_debt_extra_for_test(), 0);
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

#[path = "notice_settlement_tests.rs"]
mod settlement_regression;

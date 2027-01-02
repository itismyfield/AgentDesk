use super::*;
use crate::services::tui_o::shadow::{CODEX_ASYNC_MESSAGE_VERSION, CODEX_ASYNC_QUESTION_VERSION};
use crate::services::tui_o::writer::{ReaderConfig, rotation::Sources};

fn codex_body(id: &str, text: &str) -> Vec<u8> {
    let value = serde_json::json!({"type":"response_item", "payload":{
        "type":"message", "role":"assistant", "id":id, "phase":"final_answer",
        "content":[{"type":"output_text", "text":text}]}});
    format!("{value}\n").into_bytes()
}

fn question() -> Vec<u8> {
    let value = serde_json::json!({"type":"event_msg", "payload":{
        "type":"item_completed", "item":{"type":"AgentMessage", "id":"call_question",
        "phase":"final_answer", "delivery":"async", "questions":[{"title":"Which scope?"}]}}});
    format!("{value}\n").into_bytes()
}

fn rendered_question(text: &str) -> Vec<u8> {
    let value = serde_json::json!({"type":"event_msg", "payload":{
        "type":"item_completed", "item":{"type":"AgentMessage", "id":"call_question",
        "phase":"final_answer", "delivery":"async",
        "questions":[{"title":"Which scope?", "options":["Local", "All"]}],
        "content":[{"type":"Text", "text":text}]}}});
    format!("{value}\n").into_bytes()
}

fn modeled_bytes(length: usize, phantom: bool) -> Vec<u8> {
    let mut bytes = if phantom { question() } else { Vec::new() };
    bytes.extend(codex_body("answer", "already completed"));
    let prefix = b"{\"type\":\"progress\",\"padding\":\"";
    let suffix = b"\"}\n";
    while bytes.len() < length {
        let remaining = length - bytes.len();
        let chunk = if remaining > 65536 + prefix.len() + suffix.len() {
            65536
        } else {
            remaining
        };
        assert!(chunk >= prefix.len() + suffix.len());
        bytes.extend(prefix);
        bytes.resize(bytes.len() + chunk - prefix.len() - suffix.len(), b'x');
        bytes.extend(suffix);
    }
    assert_eq!(bytes.len(), length);
    bytes
}

fn fixture(bytes: &[u8]) -> (Harness, PathBuf, SourceId, Arc<FakeBindings>) {
    let (h, path, source) = switched_over(b"");
    h.gate.acquired();
    std::fs::write(&path, bytes).unwrap();
    let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
    let mut store = h.channel();
    while capture.captured_through() < bytes.len() as u64 {
        let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
            panic!("synthetic transcript must capture")
        };
        store.append_spool(&batch, &capture.prefix_hash()).unwrap();
    }
    store.set_binding_checkpoint(1).unwrap();
    let bindings = Arc::new(FakeBindings::new());
    let mut event = bound(
        1,
        None,
        BindingTarget::Source(source.clone()),
        BindingCause::Startup,
        None,
    );
    event.provider = ShadowProvider::Codex;
    bindings.commit(event);
    (h, path, source, bindings)
}

fn compress_missing(path: &Path, bytes: &[u8]) -> PathBuf {
    let archive = path.with_extension("jsonl.zst");
    std::fs::write(&archive, zstd::stream::encode_all(bytes, 1).unwrap()).unwrap();
    std::fs::remove_file(path).unwrap();
    archive
}

fn sources(bindings: Arc<FakeBindings>, readers: bool, absent: bool) -> Sources<FakeBindings> {
    let sources =
        Sources::new(CHANNEL, ShadowProvider::Codex, bindings).with_producer_absent(absent);
    if readers {
        sources.with_readers(ReaderConfig { dormant: true })
    } else {
        sources
    }
}

async fn observed_shape(length: usize, phantom: bool) {
    let bytes = modeled_bytes(length, phantom);
    for readers in [false, true] {
        for absent in [false, true] {
            let (h, path, source, bindings) = fixture(&bytes);
            if phantom {
                for segment in recovery_tests::segments(&h) {
                    recovery_tests::header_version(
                        &segment,
                        Some(CODEX_ASYNC_QUESTION_VERSION - 1),
                    );
                }
            }
            compress_missing(&path, &bytes);
            let before = h.channel().cursor(&source).unwrap().clone();
            let mut writer = h.writer();
            let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
            let mut owed = VecDeque::new();
            let mut reader = sources(bindings.clone(), readers, absent);
            reader.resume(&mut writer, &mut deriver, &mut owed).unwrap();
            assert!(writer.store().cursor(&source).unwrap().retired);
            assert_eq!(
                writer.store().cursor(&source).unwrap().captured_through,
                before.captured_through
            );
            assert_eq!(
                writer.store().cursor(&source).unwrap().prefix_hash,
                before.prefix_hash
            );
            assert!(!deriver.has_unsealed());
            while let Some(work) = owed.pop_front() {
                writer.deliver(&work).await;
            }
            assert_eq!(h.port.posts(), ["already completed"]);
            let serial = writer.store().ledger().next_serial();
            drop((writer, reader));
            std::fs::write(
                path.with_extension("jsonl.zst"),
                b"no proof after retirement",
            )
            .unwrap();
            let mut writer = h.writer();
            let mut reader = sources(bindings, readers, absent);
            let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
            reader.resume(&mut writer, &mut deriver, &mut owed).unwrap();
            assert!(owed.is_empty(), "Posted replay must not queue a duplicate");
            assert_eq!(writer.store().ledger().next_serial(), serial);
            assert_eq!(h.port.posts(), ["already completed"]);
        }
    }
}

#[tokio::test]
async fn archive_boot_observed_small_eof_retires_and_replays_posted_once() {
    observed_shape(175451, false).await;
}

#[tokio::test]
async fn archive_boot_observed_large_phantom_retires_and_replays_posted_once() {
    observed_shape(43609627, true).await;
}

#[tokio::test]
async fn archive_boot_retires_posted_source_after_replaying_a_retired_rendered_question() {
    for readers in [false, true] {
        let previous_bytes = rendered_question("Which scope?\n- Local\n- All");
        let (h, previous_path, previous, bindings) = fixture(&previous_bytes);
        for segment in recovery_tests::segments(&h) {
            recovery_tests::header_version(&segment, Some(CODEX_ASYNC_QUESTION_VERSION - 1));
        }
        let mut writer = h.writer();
        writer.store().set_retired(&previous, true).unwrap();
        compress_missing(&previous_path, &previous_bytes);

        let (path, old) = transcript(&previous_path, "old.jsonl", "old", b"");
        let mut event = bound(
            2,
            Some(&previous),
            BindingTarget::Source(old.clone()),
            BindingCause::Startup,
            None,
        );
        event.provider = ShadowProvider::Codex;
        bindings.commit(event);
        let mut reader = sources(bindings.clone(), readers, false);
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
        let mut owed = VecDeque::new();
        reader.resume(&mut writer, &mut deriver, &mut owed).unwrap();
        reader.follow(&mut writer).unwrap();

        let mut bytes = b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"old-turn\"}}\n".to_vec();
        bytes.extend(codex_body("old-answer", "already posted"));
        bytes.extend(b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"old-turn\"}}\n");
        append(&path, &bytes);
        reader
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        while let Some(work) = owed.pop_front() {
            writer.deliver(&work).await;
        }
        assert_eq!(h.port.posts(), ["already posted"]);
        let mut expected = writer.store().cursor(&old).unwrap().clone();
        assert_eq!(expected.captured_through, bytes.len() as u64);
        assert!(!expected.retired);
        drop((reader, writer, deriver));
        compress_missing(&path, &bytes);

        let mut writer = h.writer();
        let mut reader = sources(bindings.clone(), readers, false);
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
        reader.resume(&mut writer, &mut deriver, &mut owed).unwrap();
        expected.retired = true;
        assert_eq!(writer.store().cursor(&old), Some(&expected));
        assert!(!deriver.has_unsealed());
        assert!(owed.is_empty(), "the old reply was already durably posted");

        let (fresh_path, fresh) = transcript(&path, "fresh.jsonl", "fresh", b"");
        let mut event = bound(
            3,
            Some(&old),
            BindingTarget::Source(fresh),
            BindingCause::Startup,
            None,
        );
        event.provider = ShadowProvider::Codex;
        bindings.commit(event);
        reader.follow(&mut writer).unwrap();
        append(
            &fresh_path,
            &codex_body("fresh-answer", "first fresh reply"),
        );
        reader
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        while let Some(work) = owed.pop_front() {
            writer.deliver(&work).await;
        }
        assert_eq!(h.port.posts(), ["already posted", "first fresh reply"]);
        assert!(h.alarms.taken().is_empty());
    }
}

fn async_message(id: &str, text: &str, delivery: Option<&str>) -> Vec<u8> {
    let mut item = serde_json::json!({"type":"AgentMessage", "id":id, "phase":"final_answer",
        "content":[{"type":"Text", "text":text}]});
    if let Some(delivery) = delivery {
        item["delivery"] = delivery.into();
    }
    [
        serde_json::json!({"type":"response_item", "payload":{"type":"function_call",
            "id":format!("fc_{id}"), "name":"send_message_to_user_async", "call_id":id,
            "arguments":serde_json::json!({"message":text}).to_string()}}),
        serde_json::json!({"type":"event_msg", "payload":{"type":"item_completed",
            "turn_id":"t1", "item":item}}),
        serde_json::json!({"type":"response_item", "payload":{"type":"function_call_output",
            "id":format!("fco_{id}"), "call_id":id, "output":"{\"accepted\":true}"}}),
    ]
    .into_iter()
    .flat_map(codex_line)
    .collect()
}

fn message_posts(h: &Harness) -> Vec<String> {
    let mut posts = h.port.posts();
    posts.retain(|post| !post.starts_with("-# ▸ "));
    posts
}

struct IdleLog {
    file: tempfile::NamedTempFile,
    _subscriber: tracing::subscriber::DefaultGuard,
}

impl IdleLog {
    fn start() -> Self {
        let file = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(file.reopen().unwrap())
            .finish();
        Self {
            file,
            _subscriber: tracing::subscriber::set_default(subscriber),
        }
    }

    fn lines(&self) -> Vec<String> {
        std::fs::read_to_string(self.file.path())
            .unwrap()
            .lines()
            .filter(|line| line.contains("writer idle observations"))
            .map(str::to_owned)
            .collect()
    }

    async fn after_settling(&self) -> Vec<String> {
        polls(61).await;
        let settled = self.lines().len();
        polls(122).await;
        self.lines().split_off(settled)
    }
}

#[tokio::test(start_paused = true)]
async fn an_async_message_posts_once_in_order_and_the_writer_rests() {
    let (h, path, _, bindings) = fixture(&codex_body("first", "before"));
    let (stop, task) = spawn_with(h.writer(), ShadowProvider::Codex, bindings.clone());
    polls(2).await;
    append(
        &path,
        &[
            async_message("call_example", "sent through the tool", Some("async")),
            codex_body("last", "after"),
        ]
        .concat(),
    );
    polls(3).await;
    let expected = ["before", "sent through the tool", "after"];
    assert_eq!(message_posts(&h), expected);
    halt(stop, task).await;

    let log = IdleLog::start();
    let (stop, task) = spawn_with(h.writer(), ShadowProvider::Codex, bindings);
    assert_eq!(log.after_settling().await, Vec::<String>::new());
    assert_eq!(message_posts(&h), expected);
    halt(stop, task).await;
    assert!(h.alarms.taken().is_empty());
}

#[tokio::test(start_paused = true)]
async fn async_questions_post_public_text_once_and_rest_after_restart() {
    let public = serde_json::json!({"type":"event_msg","payload":{"type":"item_completed","item":{
        "type":"AgentMessage","id":"call_meal","content":[{"type":"Text","text":"점심 메뉴\n- 국수\n- 김밥"}],
        "phase":"final_answer","delivery":"async","questions":[{"title":"점심 메뉴","options":["국수","김밥"]}]
    }}});
    let fallback = serde_json::json!({"type":"event_msg","payload":{"type":"item_completed","item":{
        "type":"AgentMessage","id":"call_more","phase":"final_answer","delivery":"async",
        "questions":[{"title":"Drink?","options":["Water","Tea"]},{"title":"Size?","options":["Small","Large"]}]
    }}});
    let arguments =
        serde_json::json!({"questions":public["payload"]["item"]["questions"]}).to_string();
    let tool = serde_json::json!({"type":"response_item","payload":{"type":"function_call",
        "id":"fc_meal","call_id":"call_meal","name":"request_user_input_async","arguments":arguments}});
    let result = serde_json::json!({"type":"response_item","payload":{"type":"function_call_output",
        "id":"fco_meal","call_id":"call_meal","output":"{\"accepted\":true}"}});
    let card = super::render_activity_tool("request_user_input_async", &arguments, None, '✓');
    assert!(card.contains(r"request\_user\_input\_async"));
    assert!(!card.contains("점심 메뉴") && !card.contains("국수") && !card.contains("김밥"));
    let (h, path, _, bindings) = fixture(&codex_body("before", "before"));
    let (stop, task) = spawn_with(h.writer(), ShadowProvider::Codex, bindings.clone());
    polls(2).await;
    let bytes: Vec<_> = [
        tool,
        public.clone(),
        result,
        fallback.clone(),
        public,
        fallback,
    ]
    .into_iter()
    .flat_map(codex_line)
    .collect();
    append(&path, &bytes);
    polls(3).await;
    let expected = [
        "before",
        "점심 메뉴\n- 국수\n- 김밥",
        "Drink?\n- Water\n- Tea\n\nSize?\n- Small\n- Large",
    ];
    assert_eq!(message_posts(&h), expected);
    halt(stop, task).await;

    let log = IdleLog::start();
    let (stop, task) = spawn_with(h.writer(), ShadowProvider::Codex, bindings);
    assert_eq!(log.after_settling().await, Vec::<String>::new());
    assert_eq!(message_posts(&h), expected);
    halt(stop, task).await;
    assert!(h.alarms.taken().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_async_message_captured_before_the_upgrade_settles_without_a_late_post() {
    let old = async_message("call_old", "old message", Some("async"));
    let (h, path, _, bindings) = fixture(&old);
    for segment in recovery_tests::segments(&h) {
        recovery_tests::header_version(&segment, Some(CODEX_ASYNC_MESSAGE_VERSION - 1));
    }
    for _ in 0..2 {
        let log = IdleLog::start();
        let (stop, task) = spawn_with(h.writer(), ShadowProvider::Codex, bindings.clone());
        assert_eq!(log.after_settling().await, Vec::<String>::new());
        append(&path, &old);
        polls(3).await;
        assert_eq!(h.alarms.taken(), []);
        halt(stop, task).await;
        assert_eq!(message_posts(&h), Vec::<String>::new());
    }
    let key = UnitKey {
        channel_id: CHANNEL,
        provider: ShadowProvider::Codex,
        native_key: "call_old".into(),
        kind: UnitKind::Body,
    };
    assert_eq!(
        h.channel().ledger().excluded(&key),
        Some("pre_v14_codex_async_message")
    );

    let (stop, task) = spawn_with(h.writer(), ShadowProvider::Codex, bindings);
    polls(2).await;
    append(
        &path,
        &[old, async_message("call_new", "new message", Some("async"))].concat(),
    );
    polls(3).await;
    assert_eq!(message_posts(&h), ["new message"]);
    halt(stop, task).await;
    assert!(h.alarms.taken().is_empty());
}

#[tokio::test(start_paused = true)]
async fn changed_regular_call_body_must_block() {
    let (h, path, _, bindings) = fixture(&codex_body("call_regular", "first text"));
    let (_stop, task) = spawn_with(h.writer(), ShadowProvider::Codex, bindings);
    polls(2).await;
    append(&path, &codex_body("call_regular", "changed text"));
    polls(3).await;
    assert!(matches!(
        h.alarms.taken()[..],
        [WriterAlarm::SchemaBlocked { .. }]
    ));
    assert!(task.await.unwrap().is_some());
    assert_eq!(message_posts(&h), ["first text"]);
}

#[tokio::test]
async fn restored_retired_sources_wait_for_a_proven_growing_prefix_in_both_reader_policies() {
    let initial = codex_body("before", "already captured");
    let tail = codex_body("after", "captured after regrowth");
    for (readers, missing) in [(false, false), (false, true), (true, false), (true, true)] {
        let (h, path, source, bindings) = fixture(&initial);
        let mut writer = h.writer();
        writer.store().set_retired(&source, true).unwrap();
        let aside = path.with_extension("aside");
        if missing {
            std::fs::rename(&path, &aside).unwrap();
        } else {
            std::fs::write(&path, vec![b'x'; initial.len() + tail.len()]).unwrap();
        }
        let mut reader = sources(bindings, readers, false);
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
        let mut owed = VecDeque::new();
        reader.resume(&mut writer, &mut deriver, &mut owed).unwrap();
        assert!(writer.store().cursor(&source).unwrap().retired);
        if missing {
            std::fs::rename(&aside, &path).unwrap();
        } else {
            assert!(reader.tend(&mut writer).is_err());
            assert!(writer.store().cursor(&source).unwrap().retired);
            std::fs::write(&path, &initial).unwrap();
        }
        append(&path, &tail);
        reader.tend(&mut writer).unwrap();
        assert!(!writer.store().cursor(&source).unwrap().retired);
        reader
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        assert_eq!(
            writer.store().cursor(&source).unwrap().captured_through,
            (initial.len() + tail.len()) as u64
        );
        assert_eq!(
            h.alarms.taken().iter().filter(|alarm| {
                matches!(alarm, WriterAlarm::RetiredSourceGrew { source: resumed, .. } if resumed == &source)
            }).count(),
            1
        );
    }
}

#[cfg(unix)]
mod retired_native {
    use super::super::super::native_memo::Unregistered;
    use super::*;
    use crate::services::tui_input::human_frame::history::v2::{Registry, native::Disposition};
    use crate::services::tui_o::writer::actor::native_input::{EvidencePort, NativePort, Snapshot};
    use crate::services::tui_o::writer::input_facts::native::{
        Observation, Registration,
        tests::{
            Fixture, close,
            terminal_tests::{MARK, owned, stop, stored},
        },
    };
    use crate::services::tui_o::writer::input_notices::NoticeOrigin;
    use serde_json::json;

    type Reply<'a, T> = std::pin::Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

    struct Debt(Registry);

    impl EvidencePort for Debt {
        fn snapshot(&self, origin: NoticeOrigin) -> Reply<'_, Snapshot> {
            Box::pin(async move {
                let mut snapshot = Unregistered::default().snapshot(origin).await?;
                let registrations = self.0.native_classification_registrations()?;
                snapshot.has_open_barrier = registrations.iter().any(|r| r.barrier.is_some());
                snapshot.registrations = registrations.into();
                snapshot.registry_revisions = vec![1];
                Ok(snapshot)
            })
        }

        fn offer(
            &self,
            observed: Observation,
            current: Observation,
            index: usize,
            origin: NoticeOrigin,
        ) -> Reply<'_, bool> {
            Box::pin(async move {
                assert_eq!(observed, current);
                assert_eq!(origin.record.source, current.binding.source);
                let proof = &current.evidence[index];
                let outcome = serde_json::from_value(json!({
                    "disposition":proof.disposition, "range":proof.range, "native_proof":proof
                }))
                .unwrap();
                self.0.record_native_outcome_at_stamp(
                    &proof.namespace,
                    &proof.ticket,
                    &outcome,
                    &current.registrations_fingerprint,
                )
            })
        }

        fn retry(&self) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async {})
        }
    }

    #[tokio::test]
    async fn a_late_snapshot_settles_only_authenticated_retired_membership_and_barriers() {
        for barrier in [false, true] {
            let f = Fixture::new();
            let closer = if barrier { stop(json!(MARK)) } else { close() };
            let ticket = owned(&f, closer);
            if barrier {
                stored(&f, &ticket, |_| {});
            }
            let channel = f.binding.channel_id;
            let source = &f.binding.source;
            let bytes = std::fs::read(&source.path).unwrap();
            let h = Harness::build_channel(channel, |_| Vec::new());
            let mut store = h.channel();
            store.attach_source(source).unwrap();
            let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
            let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
                panic!("expected native prefix")
            };
            store.append_spool(&batch, &capture.prefix_hash()).unwrap();
            store.set_retired(source, true).unwrap();
            store.set_binding_checkpoint(1).unwrap();
            drop((capture, store));
            let bindings = Arc::new(FakeBindings::new());
            let mut event = bound(
                1,
                None,
                BindingTarget::Source(source.clone()),
                BindingCause::Startup,
                None,
            );
            event.channel_id = channel;
            event.tmux_session = "fixture".into();
            event.execution_nonce = "birth-1".into();
            bindings.commit(event);
            let mut sources =
                Sources::new(channel, ShadowProvider::Claude, bindings).with_native_inputs(true);
            let mut writer = h.writer();
            let mut deriver = UnitDeriver::new(channel, ShadowProvider::Claude);
            sources
                .resume(&mut writer, &mut deriver, &mut VecDeque::new())
                .unwrap();
            sources
                .offer_native(&NativePort {
                    inner: Arc::new(Unregistered::default()),
                })
                .await;
            let port = NativePort {
                inner: Arc::new(Debt(f.history.clone())),
            };
            let outcome = || {
                f.history
                    .native_settlement("native-b1", &ticket)
                    .unwrap()
                    .outcome
                    .map(|o| o.disposition)
            };
            std::fs::write(&source.path, vec![b'x'; bytes.len()]).unwrap();
            sources.offer_native(&port).await;
            assert_eq!(outcome(), None);
            std::fs::write(&source.path, bytes).unwrap();
            sources.offer_native(&port).await;
            assert_eq!(
                outcome(),
                Some(if barrier {
                    Disposition::Cancelled
                } else {
                    Disposition::Executed
                })
            );
            assert!(writer.store().cursor(source).unwrap().retired);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn native_fork_drains_after_quiet_or_restart_with_a_partial_parent_spool() {
        use crate::services::tui_o::writer::rotation::RETIRE_QUIET;

        for (gc, restart) in [(false, false), (false, true), (true, false), (true, true)] {
            let prefix = row("parent", "inherited");
            let (h, path, parent, bindings) = started(if gc { &[] } else { &prefix });
            let resume = || {
                let mut writer = h.writer();
                let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone())
                    .with_native_inputs(true);
                let mut units = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
                let mut owed = VecDeque::new();
                sources.resume(&mut writer, &mut units, &mut owed).unwrap();
                sources.follow(&mut writer).unwrap();
                (writer, sources, units, owed)
            };
            let (mut writer, mut sources, mut units, mut owed) = resume();
            if gc {
                append(&path, &prefix);
                sources.capture(&mut writer, &mut units, &mut owed).unwrap();
                while let Some(work) = owed.pop_front() {
                    writer.deliver(&work).await;
                }
                writer.store().gc_oldest_segment(&parent).unwrap();
            }
            let (fork, child) = transcript(&path, "fork.jsonl", "s2", &prefix);
            append(&fork, &row("first", "first child answer"));
            bindings.commit(rotate(2, &parent, &child, BindingCause::Fork));
            sources.follow(&mut writer).unwrap();
            sources.capture(&mut writer, &mut units, &mut owed).unwrap();
            if restart {
                writer.store().set_retired(&parent, true).unwrap();
                drop((writer, sources, units, owed));
                (writer, sources, units, owed) = resume();
            } else {
                sources.tend(&mut writer).unwrap();
                tokio::time::advance(RETIRE_QUIET).await;
                sources.tend(&mut writer).unwrap();
            }
            assert_eq!(writer.store().cursor(&parent).unwrap().retired, restart);
            let through = writer.store().cursor(&child).unwrap().captured_through;
            append(&fork, &row("second", "next child answer"));
            if restart {
                std::fs::write(&path, vec![b'x'; prefix.len()]).unwrap();
                sources.capture(&mut writer, &mut units, &mut owed).unwrap();
                assert_eq!(
                    writer.store().cursor(&child).unwrap().captured_through,
                    through
                );
                assert!(owed.is_empty());
                std::fs::write(&path, prefix).unwrap();
            }
            sources.capture(&mut writer, &mut units, &mut owed).unwrap();
            while let Some(work) = owed.pop_front() {
                writer.deliver(&work).await;
            }
            let mut expected = vec!["first child answer", "next child answer"];
            if gc {
                expected.insert(0, "inherited");
            }
            assert_eq!(h.port.posts(), expected);
        }
    }

    #[derive(Default)]
    struct Unsaved {
        undelivered: std::sync::Mutex<Vec<Registration>>,
        offered: std::sync::Mutex<Vec<(u64, u64)>>,
        saved: std::sync::atomic::AtomicBool,
    }

    impl EvidencePort for Unsaved {
        fn snapshot(&self, origin: NoticeOrigin) -> Reply<'_, Snapshot> {
            Box::pin(async move {
                let mut snapshot = Unregistered::default().snapshot(origin).await?;
                snapshot.registrations = self.undelivered.lock().unwrap().clone().into();
                Ok(snapshot)
            })
        }

        fn offer(
            &self,
            _: Observation,
            _: Observation,
            _: usize,
            _: NoticeOrigin,
        ) -> Reply<'_, bool> {
            Box::pin(async { Ok(false) })
        }

        fn save_ticketless(
            &self,
            origin: &NoticeOrigin,
            runs: Vec<crate::domain::human_input::native_source::TranscriptRange>,
            _: &Arc<tokio::sync::Mutex<u64>>,
        ) -> bool {
            if origin.record.source.session_id == "s1" {
                self.offered
                    .lock()
                    .unwrap()
                    .extend(runs.into_iter().map(|run| (run.start, run.end)));
            }
            self.saved.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn retry(&self) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async {})
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_replaced_source_stays_open_until_its_ticketless_run_is_saved() {
        use crate::services::tui_o::writer::rotation::RETIRE_QUIET;
        let run = |id: &str| {
            let notice = json!({"type":"user", "uuid":id, "turnOrigin":"task_notification",
                "promptSource":"system", "origin":{"kind":"task-notification"}, "message":{
                "content":"<task-notification><task-id>bg</task-id></task-notification>"}});
            let mut bytes = format!("{notice}\n").into_bytes();
            bytes.extend(row(&format!("{id}-answer"), "notice reply"));
            bytes.extend(format!("{}\n", close()).into_bytes());
            bytes
        };
        let mut body = run("old");
        let cut = body.len() as u64;
        body.extend(run("new"));
        let whole = [(0, cut), (cut, body.len() as u64)];
        let (h, path, parent, bindings) = started(&body);
        let (_, child) = transcript(&path, "next.jsonl", "s2", &row("next", "next reply"));
        bindings.commit(rotate(2, &parent, &child, BindingCause::Clear));

        let f = Fixture::new();
        f.register("own", "own prompt");
        let mut undelivered = f.history.native_evidence_registrations().unwrap().remove(0);
        let own = Arc::make_mut(&mut undelivered);
        (own.ticket.source, own.candidate) = (None, true);
        let port = Arc::new(Unsaved::default());
        let native = NativePort {
            inner: port.clone(),
        };
        for (waiting, saved) in [(true, true), (false, false), (false, false), (false, true)] {
            let offered = if waiting { &[][..] } else { &whole[..] };
            *port.undelivered.lock().unwrap() = vec![undelivered.clone(); usize::from(waiting)];
            port.offered.lock().unwrap().clear();
            port.saved.store(saved, std::sync::atomic::Ordering::SeqCst);
            let mut writer = h.writer();
            let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone())
                .with_native_inputs(true);
            let mut units = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
            let mut owed = VecDeque::new();
            sources.resume(&mut writer, &mut units, &mut owed).unwrap();
            sources.follow(&mut writer).unwrap();
            sources.capture(&mut writer, &mut units, &mut owed).unwrap();
            sources.offer_native(&native).await;
            let case = format!("waiting={waiting} saved={saved}");
            assert_eq!(*port.offered.lock().unwrap(), offered, "{case}");
            sources.tend(&mut writer).unwrap();
            tokio::time::advance(RETIRE_QUIET).await;
            sources.tend(&mut writer).unwrap();
            let retired = writer.store().cursor(&parent).unwrap().retired;
            assert_eq!(retired, saved && !waiting, "{case}");
        }
    }

    async fn retired_fork(gc: bool, case: &str) {
        use crate::services::tui_o::{
            store::{rotation::Boundary, spool::source_key},
            writer::{actor::Actor, boot, progress::Publisher, rotation::RETIRE_QUIET},
        };
        use crate::services::tui_prompt_dedupe::binding_events as p5;
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, SystemTime};

        let pending = case == "pending";
        let legacy = matches!(case, "upgrade" | "missing" | "hole");
        let metadata = b"{\"type\":\"progress\"}\n";
        let (h, path, parent, bindings) = started(if gc { &[] } else { metadata });
        let resume = |expected| {
            boot::capture();
            let mut writer = h.writer();
            let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone())
                .with_native_inputs(true);
            let mut units = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
            units.track_owed_coords();
            let mut owed = VecDeque::new();
            sources.resume(&mut writer, &mut units, &mut owed).unwrap();
            let cost = boot::events()
                .into_iter()
                .find_map(|e| e.details.resume_replay)
                .unwrap();
            assert_eq!(cost.source_opens, expected);
            sources.follow(&mut writer).unwrap();
            (writer, sources, units, owed)
        };
        let (mut writer, mut sources, mut units, mut owed) = resume(1);
        let anchor = row_at("anchor", "parent", Utc::now() - chrono::TimeDelta::days(8));
        append(&path, &anchor);
        sources.capture(&mut writer, &mut units, &mut owed).unwrap();
        while let Some(work) = owed.pop_front() {
            writer.deliver(&work).await;
        }
        if gc {
            writer.store().gc_oldest_segment(&parent).unwrap();
            assert!(writer.store().ledger().gc_through(&parent).unwrap() > 0);
        }
        let mut inherited: serde_json::Value = serde_json::from_slice(&anchor).unwrap();
        inherited["sessionId"] = json!("s2");
        let inherited = format!("{inherited}\n");
        let (fork, child) = transcript(&path, "fork.jsonl", "s2", inherited.as_bytes());
        let cursor = h._runtime.path().join(format!(
            "o_store/{CHANNEL}/cursor/{}.json",
            source_key(&child)
        ));
        let proof = || {
            let doc: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&cursor).unwrap()).unwrap();
            doc["settled_replay"].clone()
        };
        if pending {
            let mut change = bound(
                2,
                Some(&parent),
                BindingTarget::Source(child.clone()),
                BindingCause::Unknown,
                None,
            );
            change.execution_nonce = "replacement".into();
            bindings.commit(change);
            p5::set_test_root(Some(h._runtime.path()));
            let log = p5::log_path(CHANNEL).unwrap();
            std::fs::create_dir_all(log.parent().unwrap()).unwrap();
            let event = |seq, source| {
                json!({
                    "channel_id":CHANNEL, "provider":"claude", "tmux_session":"tmux",
                    "seq":seq, "new":p5::BindingTarget::Source(source),
                    "execution_nonce":if seq==1 {"nonce"} else {"replacement"},
                    "old":(seq==2).then_some(&parent),
                    "cause":if seq==1 {"startup"} else {"unknown"},
                    "evidence":{"received_at":Utc::now()}, "committed_at":Utc::now()
                })
            };
            std::fs::write(
                log,
                format!(
                    "{}\n{}\n",
                    event(1, parent.clone()),
                    event(2, child.clone())
                ),
            )
            .unwrap();
            drop(p5::subscribe_binding_events(CHANNEL).unwrap());
            sources.follow(&mut writer).unwrap();
            sources.capture(&mut writer, &mut units, &mut owed).unwrap();
            let rotation = writer.store().rotation().unwrap();
            let link = rotation.link(&child).unwrap();
            assert!(matches!(link.boundary, Boundary::Pending { .. }));
            assert_eq!(
                link.hot_candidate.as_ref().map(|hot| &hot.parent),
                Some(&parent)
            );
            if gc {
                writer.store().set_retired(&parent, true).unwrap();
                drop((writer, sources, units, owed));
                (writer, sources, units, owed) = resume(1);
            } else {
                let wall = SystemTime::now() + Duration::from_secs(2 * 86400);
                sources.tend_at(&mut writer, wall).unwrap();
                tokio::time::advance(RETIRE_QUIET).await;
                sources.tend_at(&mut writer, wall).unwrap();
                assert!(!writer.store().cursor(&parent).unwrap().retired);
            }
        } else {
            bindings.commit(rotate(2, &parent, &child, BindingCause::Fork));
            sources.follow(&mut writer).unwrap();
        }
        append(&fork, &row("first", "child answer"));
        sources.capture(&mut writer, &mut units, &mut owed).unwrap();
        assert!(
            matches!(writer.store().rotation().unwrap().link(&child).unwrap().boundary, Boundary::Owed { from } if from == inherited.len() as u64)
        );
        if legacy {
            if case != "hole" {
                while let Some(work) = owed.pop_front() {
                    writer.deliver(&work).await;
                }
            }
            writer.store().set_retired(&child, true).unwrap();
            assert!(proof().is_null());
            if case == "hole" {
                drop((writer, sources, units, owed));
                (writer, sources, units, owed) = resume(1);
                assert!(!proof()["open_holes"].as_array().unwrap().is_empty());
            }
            writer.store().set_retired(&parent, true).unwrap();
            drop((writer, sources, units, owed));
        } else {
            let mut actor = Actor::new_for_test(writer, units, sources, bindings.clone());
            *actor.owed_mut_for_test() = owed;
            let publisher = Publisher::new(CHANNEL);
            actor.deliver_owed_for_test(&publisher).await;
            assert_eq!(h.port.posts(), ["parent", "child answer"]);
            if case == "suffix" {
                append(&fork, metadata);
            }
            let (_, next) = transcript(&path, "next.jsonl", "s3", &row("new", "new answer"));
            bindings.commit(rotate(3, &child, &next, BindingCause::Clear));
            actor
                .refresh_for_test(ShadowProvider::Claude)
                .await
                .unwrap();
            actor.read_sources_for_test();
            actor.deliver_owed_for_test(&publisher).await;
            tokio::time::advance(RETIRE_QUIET).await;
            actor.read_sources_for_test();
            assert!(
                actor
                    .writer_mut_for_test()
                    .store()
                    .cursor(&child)
                    .unwrap()
                    .retired
            );
            actor.read_sources_for_test();
            assert_eq!(
                actor
                    .writer_mut_for_test()
                    .store()
                    .cursor(&parent)
                    .unwrap()
                    .retired,
                case != "suffix"
            );
            actor.collect_settled_for_test();
            let store = actor.writer_mut_for_test().store();
            assert_eq!(store.retained_segments(&parent), usize::from(!gc));
            assert_eq!(
                store.retained_segments(&child),
                0,
                "settled fork retained after {case}, parent GC={gc}"
            );
        }
        if case == "missing" {
            std::fs::remove_file(&path).unwrap();
        }
        if legacy || case == "suffix" {
            let (mut writer, mut sources, mut units, mut owed) = resume(if legacy { 0 } else { 2 });
            let result = sources.capture(&mut writer, &mut units, &mut owed);
            if case == "missing" {
                assert!(
                    matches!(result, Err(WriterAlarm::HaltedMissingSource {source,..}) if source == parent)
                );
                assert!(proof().is_null());
                return;
            }
            result.unwrap();
            if case == "hole" {
                assert!(!proof()["open_holes"].as_array().unwrap().is_empty());
                while let Some(work) = owed.pop_front() {
                    writer.deliver(&work).await;
                }
                assert_eq!(h.port.posts(), ["parent", "child answer"]);
                return;
            }
            assert!(owed.is_empty());
            if !legacy {
                sources.tend(&mut writer).unwrap();
                tokio::time::advance(RETIRE_QUIET).await;
                sources.tend(&mut writer).unwrap();
                assert!(writer.store().cursor(&parent).unwrap().retired);
            }
        }
        let saved = proof();
        assert_eq!(
            saved["captured_through"],
            std::fs::metadata(&fork).unwrap().len()
        );
        assert_eq!(saved["open_holes"], json!([]));
        drop(h.alarms.taken());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o0)).unwrap();
        let delivered = h.port.posts();
        for removed in [false, true] {
            if removed {
                std::fs::remove_file(&path).unwrap();
            }
            let (mut writer, mut sources, mut units, mut owed) = resume(u64::from(!legacy));
            assert!(sources.quiescent_for_rescope());
            sources.capture(&mut writer, &mut units, &mut owed).unwrap();
            assert!(sources.quiescent_for_stamp() && owed.is_empty());
            assert_eq!(h.port.posts(), delivered);
            let mut actor = Actor::new_for_test(writer, units, sources, bindings.clone());
            assert_eq!(actor.undelivered_for_test(1).unwrap().binding_pending, 0);
            assert!(
                !h.alarms
                    .taken()
                    .iter()
                    .any(|a| matches!(a, WriterAlarm::BoundaryPending { .. }))
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn partial_parent_retirement_requires_a_resolved_and_fully_settled_fork() {
        use crate::services::tui_prompt_dedupe::binding_events as p5;
        let mut failures = Vec::new();
        for (gc, case) in [
            (false, "pending"),
            (true, "pending"),
            (false, "fork"),
            (true, "fork"),
            (false, "upgrade"),
            (true, "missing"),
            (false, "hole"),
            (true, "suffix"),
        ] {
            let local = tokio::task::LocalSet::new();
            let trial = local.spawn_local(retired_fork(gc, case));
            if local.run_until(trial).await.is_err() {
                failures.push((gc, case));
            }
            p5::forget_channel_for_tests(CHANNEL);
            p5::set_test_root(None);
        }
        assert!(failures.is_empty(), "{failures:?}");
    }

    #[tokio::test]
    async fn native_retired_growth_rejects_a_changed_prefix_and_posts_a_verified_tail_once() {
        for observed in [false, true] {
            let prefix = row("old", "already present");
            let (h, path, source) = switched_over(&prefix);
            h.gate.acquired();
            let mut writer = h.writer();
            writer.store().set_retired(&source, true).unwrap();
            writer.store().set_binding_checkpoint(1).unwrap();
            let bindings = startup_log(&mut writer);
            let mut sources =
                Sources::new(CHANNEL, ShadowProvider::Claude, bindings).with_native_inputs(true);
            if observed {
                sources = sources.with_readers(ReaderConfig { dormant: true });
            }
            let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
            let mut owed = VecDeque::new();
            sources
                .resume(&mut writer, &mut deriver, &mut owed)
                .unwrap();
            std::fs::write(&path, vec![b'x'; prefix.len() + 1]).unwrap();
            assert!(matches!(
                sources.tend(&mut writer),
                Err(WriterAlarm::Halted { .. })
            ));
            assert!(writer.store().cursor(&source).unwrap().retired);
            std::fs::write(&path, prefix).unwrap();
            append(&path, &row("new", "one new tail"));
            for _ in 0..2 {
                sources.tend(&mut writer).unwrap();
                sources
                    .capture(&mut writer, &mut deriver, &mut owed)
                    .unwrap();
                while let Some(work) = owed.pop_front() {
                    writer.deliver(&work).await;
                }
            }
            let cursor = writer.store().cursor(&source).unwrap();
            assert!(!cursor.retired);
            assert_eq!(h.port.posts(), ["one new tail"]);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_running_codex_writer_retires_only_an_archived_missing_source() {
    let bytes = codex_body("answer", "already completed");
    for (readers, replaced, archived) in [
        (false, false, false),
        (false, false, true),
        (false, true, false),
        (false, true, true),
        (true, false, false),
        (true, false, true),
        (true, true, false),
        (true, true, true),
    ] {
        let (h, path, source, bindings) = fixture(&bytes);
        let mut writer = h.writer();
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
        let mut owed = VecDeque::new();
        let mut reader = sources(bindings.clone(), readers, false);
        reader.resume(&mut writer, &mut deriver, &mut owed).unwrap();
        if replaced {
            let (_, next) = transcript(&path, "next.jsonl", "next", b"");
            let mut event = bound(
                2,
                Some(&source),
                BindingTarget::Source(next),
                BindingCause::Clear,
                None,
            );
            event.provider = ShadowProvider::Codex;
            bindings.commit(event);
            reader.follow(&mut writer).unwrap();
        }
        reader
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        if archived {
            compress_missing(&path, &bytes);
        } else {
            std::fs::remove_file(&path).unwrap();
        }
        let result = reader.capture(&mut writer, &mut deriver, &mut owed);
        if archived {
            result.unwrap();
        } else {
            assert!(matches!(
                result,
                Err(WriterAlarm::HaltedMissingSource { .. })
            ));
        }
        assert_eq!(writer.store().cursor(&source).unwrap().retired, archived);
        assert!(!reader.is_parked(&source));
    }
}

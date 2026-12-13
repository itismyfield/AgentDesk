use std::io::Write;
use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::tests::BindingRoot;
use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::store::restart_end::{self, RestartEnd};

pub(super) const LABEL: &str = "fixture-effort-restart";
pub(super) const NONCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

pub(super) struct Fixture {
    _binding_root: BindingRoot,
    pub(super) root: tempfile::TempDir,
    pub(super) binding: SourceBinding,
    pub(super) key: Key,
}

impl Fixture {
    pub(super) fn new(channel: u64, records: &[Value]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let guard = BindingRoot::enter(root.path());
        let path = root.path().join("parent.jsonl");
        std::fs::write(&path, "").unwrap();
        append(&path, records);
        let binding = SourceBinding {
            channel_id: channel,
            provider: ShadowProvider::Claude,
            source: source_id_for("parent", &path).unwrap(),
        };
        super::tests::log_turn_source(&ProviderKind::Claude, channel, LABEL, NONCE, &path);
        let key = Key {
            channel,
            provider: ShadowProvider::Claude,
            session: LABEL.into(),
            seq: 1,
        };
        Self {
            _binding_root: guard,
            root,
            binding,
            key,
        }
    }

    pub(super) fn end(&self, id: &str, open_after: u64, cutoff: u64) -> RestartEnd {
        let bytes = std::fs::read(&self.binding.source.path).unwrap();
        let prefix = &bytes[..cutoff as usize];
        let tail = prefix.rsplit(|byte| *byte == b'\n').next().unwrap();
        RestartEnd {
            end_id: format!("{}-end", self.key.channel),
            channel: self.key.channel,
            provider: self.key.provider,
            tmux_session: LABEL.into(),
            execution_nonce: NONCE.into(),
            binding_seq: 1,
            source: self.binding.source.clone(),
            cutoff,
            tail_start: (!tail.is_empty()).then(|| cutoff - tail.len() as u64),
            prefix_hash: hex::encode(Sha256::digest(prefix)),
            open_after,
            native_turn_id: Some(id.into()),
        }
    }

    pub(super) fn store_end(&self, end: &RestartEnd) {
        assert_eq!(
            restart_end::append(self.root.path(), end).unwrap(),
            restart_end::Appended::Durable
        );
    }

    pub(super) fn live(&self) -> LivePorts {
        LivePorts {
            root: Some(self.root.path().to_path_buf()),
        }
    }

    pub(super) fn boot(&self) -> Arc<Mutex<Watch>> {
        let (outcome, grown) = locate(&self.live(), self.key.channel, &self.key);
        let (through, _) = grown.unwrap_or((0, Instant::now()));
        Arc::new(Mutex::new(Watch {
            key: Some(self.key.clone()),
            outcome,
            through,
            grew_at: Instant::now() - STALE_OPEN_AFTER - Duration::from_secs(1),
            ..Watch::default()
        }))
    }

    pub(super) fn ask(&self, watch: &Arc<Mutex<Watch>>) -> Answer {
        let ports: Arc<dyn Ports> = Arc::new(NoEffects(self.key.seq));
        judge(
            watch,
            &ports,
            self.key.provider,
            self.key.channel,
            Target::Bound(LABEL.into()),
        )
    }
}

pub(super) struct NoEffects(pub(super) u64);
impl Ports for NoEffects {
    fn binding_seq(&self, _: u64) -> Result<u64, String> {
        Ok(self.0)
    }
    fn binding_events(&self, _: u64, _: ShadowProvider) -> Result<Vec<BindingEvent>, String> {
        Err("unexpected effect-point binding fold".into())
    }
    fn session_present(&self, _: &str) -> bool {
        true
    }
    fn final_ready(&self, _: &str) -> bool {
        false
    }
    fn claude_busy(&self, _: &str) -> claude_activity::Busy {
        false.into()
    }
    fn liveness(&self, _: ShadowProvider, _: u64, _: &str) -> SessionLiveness {
        SessionLiveness::Alive
    }
    fn spawn(&self, _: Job) -> bool {
        panic!("unexpected effect-point worker")
    }
}

pub(super) fn prompt(id: &str) -> Value {
    json!({"type":"user","uuid":id,"message":{"content":"work"}})
}

pub(super) fn native_end() -> Value {
    json!({"type":"system","subtype":"turn_duration"})
}

pub(super) fn append(path: &Path, records: &[Value]) -> u64 {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    for record in records {
        writeln!(file, "{record}").unwrap();
    }
    file.metadata().unwrap().len()
}

#[tokio::test(start_paused = true)]
async fn same_source_open_without_closer_progresses_after_exact_end() {
    use crate::services::tui_o::store::InitSource;
    use crate::services::tui_o::writer::{
        actor::Actor,
        input_facts::Ordered,
        pieces::UnitDeriver,
        progress::Publisher,
        rotation::Sources,
        test_support::{FakeBindings, Harness, row},
    };
    {
        let fixture = Fixture::new(8_109_220_001, &[prompt("old")]);
        let cutoff = std::fs::metadata(&fixture.binding.source.path)
            .unwrap()
            .len();
        fixture.store_end(&fixture.end("old", cutoff, cutoff));
        let watch = fixture.boot();
        let (answer, stamp) = fixture.ask(&watch);
        assert_eq!(answer, observed(Activity::Idle, "effort_restart_ended"));
        assert_eq!(
            stamp.unwrap().closed.unwrap_err().reason,
            "effort_restart_ended"
        );
    }
    {
        let fixture = Fixture::new(8_109_220_002, &[prompt("old"), native_end()]);
        let watch = fixture.boot();
        let (answer, stamp) = fixture.ask(&watch);
        assert_eq!(answer, observed(Activity::Idle, "closed"));
        let closed = stamp.unwrap().closed.unwrap();
        assert_eq!(closed.source, fixture.binding.source.path);
        assert!(!closed.aborted);
    }
    let body = row("physical-body", "last complete assistant output");
    let opener = prompt("old").to_string();
    for (index, (starts_open, tail, expected)) in [
        (
            true,
            &body[..body.len() - 1],
            &["last complete assistant output"][..],
        ),
        (true, &b"{\"type\":\"assistant\""[..], &[][..]),
        (false, opener.as_bytes(), &[][..]),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 8_109_220_003 + index as u64;
        let initial = if starts_open {
            vec![prompt("old")]
        } else {
            Vec::new()
        };
        let fixture = Fixture::new(channel, &initial);
        let path = &fixture.binding.source.path;
        let start = std::fs::metadata(path).unwrap().len();
        let write = |bytes: &[u8]| {
            std::fs::OpenOptions::new()
                .append(true)
                .open(path)
                .unwrap()
                .write_all(bytes)
                .unwrap();
        };
        write(tail);
        let eof = start + tail.len() as u64;
        let witness = fixture.end("old", if starts_open { start } else { eof }, eof);
        let mut producer = InputFacts::open(fixture.binding.clone()).unwrap();
        let stamp =
            crate::services::tui_o::shadow::capture::Fingerprint::path(&fixture.binding.source)
                .unwrap();
        let captured = producer.poll_physical_eof(u64::MAX, &stamp).unwrap();
        assert_eq!((captured.through, captured.tail_start), (eof, Some(start)));
        assert_eq!(captured.tail_start, witness.tail_start);
        assert_eq!(
            producer.physical_prefix_hash().as_ref(),
            Some(&witness.prefix_hash)
        );
        assert_eq!(
            witness.prefix_hash,
            hex::encode(Sha256::digest(std::fs::read(path).unwrap()))
        );

        let mut readers = [
            InputFacts::open(fixture.binding.clone()).unwrap(),
            InputFacts::open_observation_at(fixture.binding.clone(), 0).unwrap(),
        ];
        for (index, facts) in readers.iter_mut().enumerate() {
            if index == 0 {
                facts.poll(u64::MAX).unwrap();
            } else {
                facts.poll_observation_until(eof, eof, eof).unwrap();
            }
            assert!(!facts.caught_up().unwrap());
        }
        fixture.store_end(&witness);
        let history = fixture
            .live()
            .binding_events(channel, ShadowProvider::Claude)
            .unwrap();
        let install = |facts: &mut InputFacts| {
            let ends = restart_end::read_durable(fixture.root.path(), channel).unwrap();
            facts.set_restart_ends(
                crate::services::tui_o::writer::restart_end::validated(
                    ends,
                    &history,
                    &fixture.binding,
                )
                .unwrap(),
            );
        };
        for (index, facts) in readers.iter_mut().enumerate() {
            install(facts);
            let outcome = if index == 0 {
                facts.poll(u64::MAX)
            } else {
                facts.poll_observation_until(eof, eof, eof)
            }
            .unwrap();
            assert_eq!((outcome.through, outcome.state), (eof, TurnState::Idle));
            assert!(facts.caught_up().unwrap() && facts.restart_ended());
            assert!(
                !facts
                    .events()
                    .iter()
                    .any(|event| matches!(event, Ordered::Closed { .. }))
            );
            assert_eq!(facts.last_closed_range(), None);
        }

        let harness = Harness::build_channel(channel, |_| {
            vec![InitSource {
                source_id: fixture.binding.source.clone(),
                delivery_start: 0,
                prefix_hash: hex::encode(Sha256::digest(b"")),
            }]
        });
        harness.gate.acquired();
        restart_end::append(harness._runtime.path(), &witness).unwrap();
        let bindings = Arc::new(FakeBindings::new());
        for event in history.iter().cloned() {
            bindings.commit(event);
        }
        let actor = || {
            Actor::new_for_test(
                harness.writer(),
                UnitDeriver::new(channel, ShadowProvider::Claude),
                Sources::new(channel, ShadowProvider::Claude, bindings.clone()),
                bindings.clone(),
            )
        };
        let progress = Publisher::new(channel);
        let mut writer = actor();
        writer
            .refresh_for_test(ShadowProvider::Claude)
            .await
            .unwrap();
        writer.resume_sources_for_test().unwrap();
        writer.read_sources_for_test();
        writer.deliver_owed_for_test(&progress).await;
        assert_eq!(harness.port.posts(), expected);
        write(b"\n");
        append(path, &[prompt("new")]);
        for facts in &mut readers {
            install(facts);
            assert_eq!(
                facts.poll(u64::MAX).unwrap().state,
                TurnState::Open {
                    native_turn_id: Some("new".into())
                }
            );
            assert!(facts.caught_up().unwrap());
        }
        let mut rebuilt = InputFacts::open(fixture.binding.clone()).unwrap();
        install(&mut rebuilt);
        rebuilt.poll(u64::MAX).unwrap();
        assert_eq!(
            rebuilt.poll(u64::MAX).unwrap().state,
            TurnState::Open {
                native_turn_id: Some("new".into())
            }
        );
        writer.read_sources_for_test();
        writer.deliver_owed_for_test(&progress).await;
        drop(writer);
        let mut writer = actor();
        writer
            .refresh_for_test(ShadowProvider::Claude)
            .await
            .unwrap();
        writer.resume_sources_for_test().unwrap();
        writer.read_sources_for_test();
        writer.deliver_owed_for_test(&progress).await;
        assert_eq!(harness.port.posts(), expected);
    }
}

#[tokio::test(start_paused = true)]
async fn physical_tail_respects_source_boundary_and_notice_ownership() {
    use crate::services::tui_o::store::rotation::Boundary;
    use crate::services::tui_o::writer::{
        actor::Actor,
        binding::{BindingCause, BindingRecord},
        input_notices::Projection,
        pieces::{Derived, UnitDeriver},
        progress::Publisher,
        reply_anchor::ReplyRef,
        rotation::Sources,
        test_support::{FakeBindings, Harness, append, row},
    };

    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let provider = ShadowProvider::Claude;
    let mut body = row("old", "held historical body");
    assert_eq!(body.pop(), Some(b'\n'));
    let input = json!({"type":"user","uuid":"u","promptId":"hook-u","message":{"role":"user","content":"tail input"}}).to_string();
    let notice = crate::services::discord::input_notice_content("tail input").unwrap();
    let mut observed = Vec::new();
    let mut expected = Vec::new();
    for (channel, cause, tail, id, posts) in [
        (
            8_109_220_011,
            BindingCause::Unknown,
            body.as_slice(),
            "u-old",
            vec![],
        ),
        (
            8_109_220_012,
            BindingCause::Startup,
            input.as_bytes(),
            "u",
            vec![notice],
        ),
        (
            8_109_220_013,
            BindingCause::Startup,
            body.as_slice(),
            "u-old",
            vec!["held historical body".into()],
        ),
    ] {
        let fixture = Fixture::new(channel, &[]);
        let source = &fixture.binding.source;
        let harness = Harness::build_channel(channel, |_| vec![]);
        harness.gate.acquired();
        let bindings = Arc::new(FakeBindings::new());
        let mut event = fixture
            .live()
            .binding_events(channel, provider)
            .unwrap()
            .remove(0);
        let BindingRecord::Bound { cause: bound, .. } = &mut event.record else {
            panic!()
        };
        *bound = cause;
        bindings.commit(event);
        let actor = || {
            Actor::new_for_test(
                harness.writer(),
                UnitDeriver::new(channel, provider)
                    .with_input_notices_for_test(Projection::for_tests()),
                Sources::new(channel, provider, bindings.clone()),
                bindings.clone(),
            )
        };
        let progress = Publisher::new(channel);
        let mut writer = actor();
        writer.refresh_for_test(provider).await.unwrap();
        assert!(writer.start_notice_migration_for_test());
        writer.resume_sources_for_test().unwrap();
        append(&source.path, tail);
        let eof = tail.len() as u64;
        let mut scoped = false;
        for phase in ["before", "eof", "lf", "replay"] {
            match phase {
                "eof" => {
                    restart_end::append(harness._runtime.path(), &fixture.end(id, eof, eof))
                        .unwrap();
                    writer.refresh_for_test(provider).await.unwrap();
                }
                "lf" => append(&source.path, b"\n"),
                "replay" => {
                    drop(writer);
                    writer = actor();
                    writer.refresh_for_test(provider).await.unwrap();
                    writer.resume_sources_for_test().unwrap();
                }
                _ => {}
            }
            let fresh = writer.read_sources_for_test();
            writer.prepare_notices_for_test(&fresh).await;
            if phase == "eof" {
                scoped = writer.owed_for_test().iter().any(|item| {
                    matches!(item, Derived::Piece(piece) if matches!(&piece.reply,
                        Some(ReplyRef::At(at)) if at.source == *source && at.range == (0..eof)))
                });
            }
            writer.deliver_owed_for_test(&progress).await;
            assert!(!writer.writer_for_test().is_stopped(), "{channel} {phase}");
            let store = writer.writer_mut_for_test().store();
            if cause == BindingCause::Unknown {
                let rotation = store.rotation().unwrap();
                assert!(matches!(
                    rotation.link(source).unwrap().boundary,
                    Boundary::Pending { .. }
                ));
            }
            let evidence = &store.ledger().input_notices().evidence;
            let has_notice =
                evidence.len() == 1 && evidence.contains_key(&(source.clone(), 0, eof));
            let ended = phase != "before";
            observed.push((channel, phase, harness.port.posts(), has_notice, scoped));
            expected.push((
                channel,
                phase,
                if ended { posts.clone() } else { vec![] },
                ended && id == "u",
                ended && id == "u-old" && !posts.is_empty(),
            ));
        }
    }
    assert_eq!(observed, expected);
}

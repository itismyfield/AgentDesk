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
        RestartEnd {
            end_id: format!("{}-end", self.key.channel),
            channel: self.key.channel,
            provider: self.key.provider,
            tmux_session: LABEL.into(),
            execution_nonce: NONCE.into(),
            binding_seq: 1,
            source: self.binding.source.clone(),
            cutoff,
            prefix_hash: hex::encode(Sha256::digest(&bytes[..cutoff as usize])),
            open_after,
            native_turn_id: Some(id.into()),
            failure: None,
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

use crate::services::tui_o::writer::{
    input_facts::Ordered,
    physical_end as witness,
    restart_end::validated_durable as validated,
    test_support::{append as write_bytes, row},
};
use crate::services::tui_prompt_dedupe::binding_events as p5;

fn record_for_test(
    root: &std::path::Path,
    channel: u64,
    session: &str,
    operation: &str,
) -> Result<bool, String> {
    let bound = witness::bound(
        &crate::domain::provider::ProviderKind::Claude,
        channel,
        session,
    )?
    .ok_or("missing fixture binding")?;
    assert_eq!(bound.nonce().len(), 32);
    witness::record(root, bound, operation)
}

impl Fixture {
    fn history(&self) -> Vec<BindingEvent> {
        self.live()
            .binding_events(self.key.channel, self.key.provider)
            .unwrap()
    }

    fn bind(
        &self,
        source: &crate::services::tui_o::shadow::SourceId,
        cause: p5::BindingCause,
        nonce: &str,
    ) {
        let log = self
            .root
            .path()
            .join(p5::BINDING_EVENTS_DIR)
            .join(format!("{}.log", self.key.channel));
        let mut event: p5::BindingEvent = serde_json::from_str(
            std::fs::read_to_string(&log)
                .unwrap()
                .lines()
                .last()
                .unwrap(),
        )
        .unwrap();
        event.seq += 1;
        let p5::BindingTarget::Source(old) = event.new else {
            panic!()
        };
        event.parent_hint = (cause == p5::BindingCause::Fork).then(|| old.clone());
        event.old = Some(old);
        event.new = p5::BindingTarget::Source(source.clone());
        event.cause = cause;
        event.execution_nonce = Some(nonce.into());
        write_bytes(
            &log,
            format!("{}\n", serde_json::to_string(&event).unwrap()).as_bytes(),
        );
    }
}

#[tokio::test(start_paused = true)]
async fn same_source_open_without_closer_progresses_after_exact_end() {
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
        let stamp = stamp.unwrap();
        assert_eq!(
            stamp.source.as_deref(),
            fixture.binding.source.path.to_str()
        );
        let closed = stamp.closed.unwrap();
        assert!(!closed.aborted);
    }
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let mut failures = Vec::new();
    for (index, (case, suffix)) in [
        ("torn", r#"{"type":"assistant""#.to_owned()),
        ("native", native_end().to_string()),
        ("native_lf", format!("{}\n", native_end())),
        (
            "body",
            String::from_utf8(row("first", "parent"))
                .unwrap()
                .trim_end()
                .to_owned(),
        ),
        ("opener", prompt("old").to_string()),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 8_109_220_003 + index as u64;
        let initial = if case == "opener" {
            vec![]
        } else {
            vec![prompt("old")]
        };
        let fixture = Fixture::new(channel, &initial);
        let source = &fixture.binding.source;
        let start = std::fs::metadata(&source.path).unwrap().len();
        write_bytes(&source.path, suffix.as_bytes());
        let eof = start + suffix.len() as u64;
        let root = fixture.root.path();
        let mut live = InputFacts::open(fixture.binding.clone()).unwrap();
        let mut observer = InputFacts::open_observation_at(fixture.binding.clone(), 0).unwrap();
        if case != "native_lf" {
            assert_eq!(live.poll(eof).unwrap().through, start);
            assert_eq!(
                observer
                    .poll_observation_until(eof, eof, eof)
                    .unwrap()
                    .through,
                start
            );
        }
        if let Err(error) = record_for_test(root, channel, LABEL, "first") {
            failures.push((case, error));
            continue;
        }
        let ends = restart_end::read_durable(root, channel).unwrap();
        let native = case.starts_with("native");
        assert_eq!(ends.len(), usize::from(case != "native_lf"), "{case}");
        if let Some(end) = ends.first() {
            let mut expected = fixture.end("old", if start == 0 { eof } else { start }, eof);
            expected.end_id = "effort-first".into();
            assert_eq!(end, &expected);
            for change in ["nonce", "hash", "cutoff"] {
                let mut invalid = end.clone();
                match change {
                    "nonce" => invalid.execution_nonce = "c".repeat(32),
                    "hash" => invalid.prefix_hash = "0".repeat(64),
                    _ => invalid.cutoff -= 1,
                }
                assert!(
                    validated(vec![invalid], &fixture.history(), &fixture.binding)
                        .unwrap()
                        .is_empty()
                );
            }
        }
        let verified = validated(ends, &fixture.history(), &fixture.binding).unwrap();
        live.set_restart_ends(verified.clone());
        observer.set_restart_ends(verified.clone());
        if case == "torn" {
            write_bytes(&source.path, b"\n");
            let next = append(&source.path, &[prompt("next")]);
            for reader in [&mut live, &mut observer] {
                assert!(reader.poll(next).unwrap().through <= eof);
                assert!(reader.restart_needs_reload());
                assert!(reader.events().is_empty());
            }
            let fresh = validated(
                restart_end::read_durable(root, channel).unwrap(),
                &fixture.history(),
                &fixture.binding,
            )
            .unwrap();
            let mut boot = InputFacts::open(fixture.binding.clone()).unwrap();
            for reader in [&mut live, &mut observer, &mut boot] {
                reader.set_restart_ends(fresh.clone());
                let mut events = Vec::new();
                for _ in 0..4 {
                    let fact = reader.poll(next).unwrap();
                    events.extend_from_slice(reader.events());
                    if fact.through == next {
                        break;
                    }
                }
                assert!(reader.caught_up().unwrap());
                assert_eq!(reader.open_window(), Some((next, Some("next".into()))));
                if events.len() == 2 {
                    assert_eq!(
                        events.remove(0),
                        Ordered::Opened {
                            range: (0, start),
                            native_turn_id: Some("old".into())
                        }
                    );
                }
                assert_eq!(
                    events,
                    [Ordered::Opened {
                        range: (eof + 1, next),
                        native_turn_id: Some("next".into())
                    }]
                );
            }
            let mut unproven = InputFacts::open(fixture.binding.clone()).unwrap();
            assert!(unproven.poll(next).is_err());
            continue;
        }
        let mut boot = InputFacts::open(fixture.binding.clone()).unwrap();
        boot.set_restart_ends(verified);
        for reader in [&mut live, &mut observer, &mut boot] {
            let fact = reader.poll(eof).unwrap();
            assert_eq!((fact.through, fact.state), (eof, TurnState::Idle), "{case}");
            assert_eq!(reader.restart_ended(), !native);
            let closes: Vec<_> = reader
                .events()
                .iter()
                .filter_map(|event| match event {
                    Ordered::Closed { range, .. } => Some(*range),
                    _ => None,
                })
                .collect();
            assert_eq!(closes, if native { vec![(start, eof)] } else { vec![] });
            assert_eq!(
                reader.last_closed_range(),
                native.then_some(((0, start), eof))
            );
            reader.poll(eof).unwrap();
            assert!(reader.events().is_empty());
        }
        if case == "body" {
            let mut bytes = std::fs::read(&source.path).unwrap();
            bytes[start as usize] ^= 1;
            std::fs::write(&source.path, &bytes).unwrap();
            let invalid = || {
                validated(
                    restart_end::read_durable(root, channel).unwrap(),
                    &fixture.history(),
                    &fixture.binding,
                )
                .unwrap()
                .is_empty()
            };
            assert!(invalid());
            std::fs::rename(&source.path, root.join("original")).unwrap();
            bytes[start as usize] ^= 1;
            std::fs::write(&source.path, bytes).unwrap();
            assert!(invalid());
        }
        if case == "opener" {
            let nonce = "b".repeat(32);
            fixture.bind(source, p5::BindingCause::Resume, &nonce);
            write_bytes(&source.path, prompt("second").to_string().as_bytes());
            let second = std::fs::metadata(&source.path).unwrap().len();
            record_for_test(root, channel, LABEL, "second").unwrap();
            let ends = restart_end::read_durable(root, channel).unwrap();
            assert_eq!(ends.len(), 2);
            assert_eq!(
                (
                    ends[0].binding_seq,
                    ends[0].cutoff,
                    ends[0].execution_nonce.as_str()
                ),
                (1, eof, NONCE)
            );
            assert_eq!(
                (
                    ends[1].binding_seq,
                    ends[1].cutoff,
                    ends[1].execution_nonce.as_str()
                ),
                (2, second, nonce.as_str())
            );
            assert_eq!(ends[1].open_after, second);
            assert_eq!(ends[1].native_turn_id.as_deref(), Some("second"));
            let verified = validated(ends, &fixture.history(), &fixture.binding).unwrap();
            let mut rebuilt = InputFacts::open(fixture.binding.clone()).unwrap();
            for (reader, expected) in [
                (&mut boot, vec![(eof, second)]),
                (&mut rebuilt, vec![(0, eof), (eof, second)]),
            ] {
                reader.set_restart_ends(verified.clone());
                let mut opens = Vec::new();
                for _ in 0..3 {
                    let fact = reader.poll(second).unwrap();
                    for event in reader.events() {
                        let Ordered::Opened { range, .. } = event else {
                            panic!("{event:?}")
                        };
                        opens.push(*range);
                    }
                    if fact.through == second {
                        break;
                    }
                }
                assert_eq!(opens, expected);
                assert!(reader.caught_up().unwrap() && reader.restart_ended());
            }
        }
    }
    for (i, case) in [
        "live",
        "boot",
        "refined",
        "floor",
        "hidden",
        "torn_chain",
        "pending",
        "inherited",
        "masked",
        "notice_chain",
        "archived",
        "automatic",
        "automatic_boot",
        #[cfg(unix)]
        "stale",
        "archived_floor",
        "archived_floor_inside",
        "missing_active",
        "automatic_late",
    ]
    .into_iter()
    .enumerate()
    {
        if let Err(error) = physical_delivery(8_109_220_020 + i as u64, case).await {
            failures.push((case, error));
        }
    }
    assert!(failures.is_empty(), "physical EOF rejected: {failures:?}");
}

async fn physical_delivery(channel: u64, case: &str) -> Result<(), String> {
    use crate::services::tui_o::store::{InitSource, rotation::Boundary, spool::SpoolFrame};
    use crate::services::tui_o::writer::{
        ReaderConfig, WriterAlarm,
        actor::Actor,
        input_notices::Projection,
        pieces::{Derived, UnitDeriver},
        progress::Publisher,
        reply_anchor::ReplyRef,
        rotation::Sources,
        test_support::{FakeBindings, Harness},
    };
    let provider = ShadowProvider::Claude;
    let ordered = matches!(case, "live" | "boot" | "refined" | "hidden" | "torn_chain");
    let input = json!({"type":"user","uuid":"u","promptId":"hook-u","message":{"role":"user","content":"tail input"}});
    let initial = match case {
        "floor" | "archived_floor" | "archived_floor_inside" => vec![native_end()],
        "hidden" => vec![prompt("unseen")],
        "inherited" | "masked" => vec![input.clone(), native_end()],
        _ => vec![],
    };
    let fixture = Fixture::new(channel, &initial);
    let parent = &fixture.binding.source;
    let bytes = std::fs::read(&parent.path).unwrap();
    let harness = Harness::build_channel(channel, |_| {
        vec![InitSource {
            source_id: parent.clone(),
            delivery_start: bytes.len() as u64,
            prefix_hash: hex::encode(Sha256::digest(&bytes)),
        }]
    });
    harness.gate.acquired();
    let bindings = Arc::new(FakeBindings::new());
    let commit = || bindings.commit(fixture.history().pop().unwrap());
    commit();
    let actor = || {
        let sources = Sources::new(channel, provider, bindings.clone());
        Actor::new_for_test(
            harness.writer(),
            UnitDeriver::new(channel, provider)
                .with_input_notices_for_test(Projection::for_tests()),
            if case == "missing_active" {
                sources.with_readers(ReaderConfig { dormant: true })
            } else {
                sources
            },
            bindings.clone(),
        )
    };
    let progress = Publisher::new(channel);
    let mut writer = actor();
    writer.refresh_for_test(provider).await.unwrap();
    assert!(writer.start_notice_migration_for_test());
    writer.resume_sources_for_test().unwrap();
    writer.read_sources_for_test();
    let relayed = |id: &str| {
        let mut row = prompt(id);
        row["message"]["content"] = format!("[User: Alice (ID: 42)] {id}").into();
        row
    };
    let archived = case.starts_with("archived");
    let automatic = case.starts_with("automatic");
    let inside = case == "archived_floor_inside";
    if archived || automatic || matches!(case, "missing_active" | "stale") {
        let root = harness._runtime.path();
        if case.starts_with("archived_floor") {
            assert!(!bytes.is_empty());
            append(&parent.path, &[native_end()]);
        }
        let mut anchor: Value = serde_json::from_slice(&row("first", "parent")).unwrap();
        anchor["sessionId"] = "parent".into();
        let raw = anchor.to_string();
        write_bytes(&parent.path, raw.as_bytes());
        if archived && !inside {
            write_bytes(&parent.path, b"\n");
        }
        assert!(record_for_test(root, channel, LABEL, "parent")?);
        let cutoff = restart_end::read_durable(root, channel)?[0].cutoff;
        assert_eq!(cutoff, std::fs::metadata(&parent.path).unwrap().len());
        if case == "missing_active" {
            let cursor = writer.writer_mut_for_test().store().cursor(parent).unwrap();
            assert!(!cursor.retired && cursor.captured_through < cutoff);
            drop(writer);
            std::fs::remove_file(&parent.path).unwrap();
            let mut resumed = actor();
            resumed.refresh_for_test(provider).await.unwrap();
            let alarm = resumed.resume_sources_for_test().unwrap_err();
            assert!(
                matches!(&alarm, WriterAlarm::HaltedMissingSource { source, detail }
                if source == parent && detail.contains("no fresh drained cleanup evidence")),
                "{alarm:?}"
            );
            resumed.writer_mut_for_test().stop(alarm);
            assert!(resumed.writer_for_test().is_stopped());
            let store = resumed.writer_mut_for_test().store();
            assert!(!store.cursor(parent).unwrap().retired);
            assert!(harness.port.posts().is_empty());
            return Ok(());
        }
        if archived {
            if inside {
                write_bytes(&parent.path, b"\n");
            }
            append(&parent.path, &[native_end()]);
        }
        let path = fixture.root.path().join("child.jsonl");
        std::fs::write(&path, "").unwrap();
        let child = source_id_for("child", &path).unwrap();
        let cause = if automatic {
            anchor["sessionId"] = "child".into();
            append(&path, &[anchor, native_end(), relayed("new")]);
            p5::BindingCause::Unknown
        } else {
            p5::BindingCause::Clear
        };
        write_bytes(&path, &row("second", "successor"));
        fixture.bind(&child, cause, NONCE);
        commit();
        let child_end = matches!(case, "automatic" | "automatic_boot");
        if automatic {
            let _subscription = p5::subscribe_binding_events(channel).unwrap();
            if child_end {
                write_bytes(&path, br#"{"type":"assistant""#);
                assert!(record_for_test(root, channel, LABEL, "child")?);
            }
        }
        writer.refresh_for_test(provider).await.unwrap();
        #[cfg(unix)]
        if case == "stale" {
            let path = parent.path.clone();
            Sources::<FakeBindings>::with_boundary_pause(
                "capture",
                move || {
                    std::fs::write(path, raw.replace("parent", "changed-parent")).unwrap();
                },
                || {
                    writer.read_sources_for_test();
                },
            );
            assert!(writer.owed_for_test().is_empty());
            writer.refresh_for_test(provider).await.unwrap();
            writer.read_sources_for_test();
            assert!(!writer.writer_for_test().is_stopped());
            assert!(writer.owed_for_test().is_empty());
            assert_eq!(writer.applied_restart_ends_for_test(), 0);
            assert_eq!(
                writer
                    .writer_mut_for_test()
                    .store()
                    .cursor(&child)
                    .unwrap()
                    .captured_through,
                0
            );
            return Ok(());
        }
        writer.read_sources_for_test();
        if archived {
            let store = writer.writer_mut_for_test().store();
            let mut through = bytes.len() as u64;
            let mut exact_lf = false;
            store
                .for_each_frame(parent, |frame, _| {
                    assert_eq!(frame.start(), through);
                    through = frame.end();
                    exact_lf |= through == cutoff && matches!(frame, SpoolFrame::Record(_));
                })
                .unwrap();
            assert_eq!(exact_lf, !inside);
            assert_eq!(store.cursor(parent).unwrap().captured_through, through);
            assert!(through > cutoff);
            assert_eq!(writer.applied_restart_ends_for_test(), 1);
            std::fs::rename(&parent.path, fixture.root.path().join("archived")).unwrap();
        } else {
            writer.deliver_owed_for_test(&progress).await;
            assert_eq!(harness.port.posts(), ["parent"], "{case}");
        }
        if archived || case == "automatic_boot" {
            drop(writer);
            writer = actor();
            writer.refresh_for_test(provider).await.unwrap();
            writer.resume_sources_for_test().unwrap();
            if inside {
                assert_eq!(writer.applied_restart_ends_for_test(), 0);
                assert!(writer.owed_for_test().is_empty());
                assert!(harness.port.posts().is_empty());
                std::fs::rename(fixture.root.path().join("archived"), &parent.path).unwrap();
                writer.refresh_for_test(provider).await.unwrap();
                writer.read_sources_for_test();
            }
        } else {
            writer.read_sources_for_test();
        }
        writer.deliver_owed_for_test(&progress).await;
        assert!(
            !writer.writer_for_test().is_stopped(),
            "{case} {:?}",
            harness.alarms.taken()
        );
        assert_eq!(harness.port.posts(), ["parent", "successor"], "{case}");
        assert_eq!(
            writer.applied_restart_ends_for_test(),
            1 + usize::from(child_end),
            "{case}"
        );
        if automatic {
            let store = writer.writer_mut_for_test().store();
            let evidence = store.ledger().boundary_evidence_for_test(&child).unwrap();
            assert_eq!(evidence.parent_through, raw.len() as u64);
            assert_eq!(
                evidence.parent_hash,
                hex::encode(Sha256::digest(raw.as_bytes()))
            );
            assert_eq!(store.cursor(parent).unwrap().captured_through, 0);
            if case == "automatic_late" {
                let rotation = store.rotation().unwrap();
                let link = rotation.link(&child).unwrap();
                assert!(
                    link.hot_candidate.is_some() && matches!(link.boundary, Boundary::Owed { .. })
                );
                let before = store.cursor(&child).unwrap().captured_through;
                let old = parent.path.clone();
                Sources::<FakeBindings>::with_boundary_pause(
                    "capture",
                    move || {
                        write_bytes(&old, b"\n");
                        write_bytes(&path, &row("third", "child-late"));
                    },
                    || writer.read_sources_for_test(),
                );
                let after = std::fs::metadata(&child.path).unwrap().len();
                assert!(after > before);
                writer.deliver_owed_for_test(&progress).await;
                assert!(
                    !writer.writer_for_test().is_stopped(),
                    "{:?}",
                    harness.alarms.taken()
                );
                let store = writer.writer_mut_for_test().store();
                assert_eq!(store.cursor(&child).unwrap().captured_through, before);
                assert_eq!(harness.port.posts(), ["parent", "successor"]);
                writer.refresh_for_test(provider).await.unwrap();
                writer.read_sources_for_test();
                writer.deliver_owed_for_test(&progress).await;
                assert!(
                    !writer.writer_for_test().is_stopped(),
                    "{:?}",
                    harness.alarms.taken()
                );
                let store = writer.writer_mut_for_test().store();
                assert_eq!(store.cursor(parent).unwrap().captured_through, cutoff + 1);
                assert_eq!(store.cursor(&child).unwrap().captured_through, after);
                assert_eq!(harness.port.posts(), ["parent", "successor", "child-late"]);
                assert_eq!(writer.applied_restart_ends_for_test(), 1);
            }
        }
        return Ok(());
    }
    let source = if matches!(
        case,
        "live" | "boot" | "floor" | "hidden" | "torn_chain" | "notice_chain"
    ) {
        parent.clone()
    } else {
        let path = fixture.root.path().join("middle.jsonl");
        std::fs::write(&path, "").unwrap();
        let source = source_id_for("middle", &path).unwrap();
        let cause = if matches!(case, "refined" | "pending") {
            p5::BindingCause::Unknown
        } else {
            p5::BindingCause::Fork
        };
        fixture.bind(&source, cause, NONCE);
        commit();
        if case == "masked" {
            let mut fresh = native_end();
            fresh["uuid"] = "child".into();
            append(&path, &[input.clone(), fresh]);
        }
        source
    };
    if case == "notice_chain" {
        write_bytes(&source.path, relayed("old").to_string().as_bytes());
        assert!(record_for_test(
            harness._runtime.path(),
            channel,
            LABEL,
            "old"
        )?);
        writer.refresh_for_test(provider).await.unwrap();
        writer.read_sources_for_test();
        assert_eq!(writer.applied_restart_ends_for_test(), 1);
        fixture.bind(&source, p5::BindingCause::Resume, &"b".repeat(32));
        commit();
    }
    if case == "torn_chain" {
        append(&source.path, &[relayed("before")]);
        write_bytes(&source.path, br#"{"type":"assistant""#);
        record_for_test(harness._runtime.path(), channel, LABEL, "torn")?;
        writer.refresh_for_test(provider).await.unwrap();
        write_bytes(&source.path, b"\n");
        append(&source.path, &[relayed("after")]);
        writer.read_sources_for_test();
        assert!(writer.owed_for_test().is_empty());
        assert!(!writer.writer_for_test().is_stopped());
        fixture.bind(&source, p5::BindingCause::Resume, &"b".repeat(32));
        commit();
    }
    let start = std::fs::metadata(&source.path).unwrap().len();
    let tail = if ordered {
        let mut bytes = row("first", "parent");
        assert_eq!(bytes.pop(), Some(b'\n'));
        bytes
    } else {
        input.to_string().into_bytes()
    };
    write_bytes(&source.path, &tail);
    let eof = start + tail.len() as u64;
    record_for_test(harness._runtime.path(), channel, LABEL, "delivery")?;
    if case == "refined" {
        writer.refresh_for_test(provider).await.unwrap();
        writer.read_sources_for_test();
        assert!(writer.owed_for_test().is_empty());
        let rotation = writer.writer_mut_for_test().store().rotation().unwrap();
        assert!(matches!(
            rotation.link(&source).unwrap().boundary,
            Boundary::Pending { .. }
        ));
        fixture.bind(&source, p5::BindingCause::Clear, NONCE);
        commit();
    }
    let successor = if ordered {
        let path = fixture.root.path().join("successor.jsonl");
        std::fs::write(&path, row("second", "successor")).unwrap();
        let next = source_id_for("successor", &path).unwrap();
        fixture.bind(&next, p5::BindingCause::Clear, NONCE);
        commit();
        Some(next)
    } else {
        None
    };
    writer.refresh_for_test(provider).await.unwrap();
    writer.read_sources_for_test();
    writer.prepare_notices_for_test().await;
    assert!(
        !writer.writer_for_test().is_stopped(),
        "{case} {:?}",
        harness.alarms.taken()
    );
    if let Some(next) = &successor {
        let cursor = writer.writer_mut_for_test().store().cursor(next).unwrap();
        assert_eq!(
            cursor.captured_through,
            std::fs::metadata(&next.path).unwrap().len(),
            "{case}"
        );
    }
    if case == "boot" {
        drop(writer);
        writer = actor();
        writer.refresh_for_test(provider).await.unwrap();
        writer.resume_sources_for_test().unwrap();
    }
    if ordered {
        let coords = writer
            .owed_for_test()
            .iter()
            .filter_map(|item| match item {
                Derived::Piece(piece) => match &piece.reply {
                    Some(ReplyRef::At(at)) => Some((&at.source, at.range.clone())),
                    _ => None,
                },
                _ => None,
            })
            .collect::<Vec<_>>();
        let next = successor.as_ref().unwrap();
        assert_eq!(
            coords,
            [
                (&source, start..eof),
                (next, 0..std::fs::metadata(&next.path).unwrap().len())
            ],
            "{case}"
        );
    }
    let expected = if ordered {
        vec!["parent".to_owned(), "successor".to_owned()]
    } else if matches!(case, "floor" | "notice_chain") {
        vec![crate::services::chat::input_notice_content("tail input").unwrap()]
    } else {
        vec![]
    };
    for phase in ["first", "late_lf", "restart"] {
        if phase == "late_lf" {
            write_bytes(&source.path, b"\n");
        }
        if phase == "restart" {
            drop(writer);
            writer = actor();
            writer.refresh_for_test(provider).await.unwrap();
            writer.resume_sources_for_test().unwrap();
        }
        if phase != "first" {
            writer.refresh_for_test(provider).await.unwrap();
            writer.read_sources_for_test();
            writer.prepare_notices_for_test().await;
        }
        writer.deliver_owed_for_test(&progress).await;
        assert!(
            !writer.writer_for_test().is_stopped(),
            "{case} {phase} {:?}",
            harness.alarms.taken()
        );
        assert_eq!(harness.port.posts(), expected, "{case} {phase}");
        let synthetic = match case {
            "torn_chain" | "notice_chain" => 2,
            "floor" | "live" | "boot" | "refined" => 1,
            _ => 0,
        };
        assert_eq!(
            writer.applied_restart_ends_for_test(),
            synthetic,
            "{case} {phase}"
        );
        let store = writer.writer_mut_for_test().store();
        let cursor = store.cursor(&source).unwrap();
        let through = if phase != "first" {
            eof + 1
        } else if case == "notice_chain" {
            0
        } else {
            start
        };
        assert_eq!(cursor.captured_through, through, "{case} {phase}");
        let raw = std::fs::read(&source.path).unwrap();
        assert_eq!(
            cursor.prefix_hash,
            hex::encode(Sha256::digest(&raw[..through as usize]))
        );
        let evidence = &store.ledger().input_notices().evidence;
        if matches!(case, "floor" | "notice_chain") {
            assert_eq!(evidence.len(), 1);
            let id = (source.clone(), start, eof);
            let origin = evidence[&id].origin_at(&id).unwrap();
            assert_eq!(
                (
                    origin.binding_seq,
                    origin.execution_nonce.as_str(),
                    origin.logical_session.as_str()
                ),
                if case == "notice_chain" {
                    (2, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", LABEL)
                } else {
                    (1, NONCE, LABEL)
                }
            );
            assert_eq!(
                (
                    &origin.record.source,
                    origin.record.start,
                    origin.record.end
                ),
                (&source, start, eof)
            );
        } else {
            assert!(evidence.is_empty(), "{case} {phase}");
        }
        if case == "masked" {
            let rotation = store.rotation().unwrap();
            assert!(
                matches!(rotation.link(&source).unwrap().boundary,Boundary::Owed{from} if from > 0 && from < start)
            );
        }
        if case == "pending" {
            let rotation = store.rotation().unwrap();
            assert!(matches!(
                rotation.link(&source).unwrap().boundary,
                Boundary::Pending { .. }
            ));
        }
    }
    Ok(())
}

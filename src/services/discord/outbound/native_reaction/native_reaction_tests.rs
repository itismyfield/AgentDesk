use super::{owner, recover, settle, store};
use crate::services::discord::{
    inflight::InflightTurnState,
    make_shared_data_for_tests,
    outbound::{
        o_delivery_evidence::tests::{Alarms, Lease},
        o_delivery_manifest::{self as manifest, Manifest, Proof, Query, RawCloser},
    },
    serenity::{ChannelId, Http, MessageId},
    turn_view_reconciler::{self as reactions, TurnViewTarget, TurnViewTerminalMark as Mark},
};
use crate::services::provider::ProviderKind;
use crate::services::tui_input::human_frame::history::v2::{
    Registry,
    native::{Disposition, Intent, Outcome},
};
use crate::services::tui_o::{
    ownership::OwnershipGate,
    shadow::{
        CaptureOutcome, CaptureSource, ShadowProvider, SourceId, UnitKind,
        binding_reader::source_id_for,
        capture::{Fingerprint, SourceCapture},
    },
    store::{InitSource, Initialized, OStore, StoreConfig, delivery_evidence},
    writer::{
        DiscordPort, PostOutcome, SeenMessage,
        deliver::{ChannelWriter, Step},
        input_facts::native::{
            Evidence,
            terminal::{RawWitness, Tail},
        },
        pieces::{Derived, UnitDeriver},
    },
};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;

const CHANNEL: u64 = 851002;
const NOW: u64 = 1_800_000_000_000;
const SESSION: &str = "native-fixture";
const NONCE: &str = "fixture-turn";
const EXECUTION: &str = "fixture-execution";
const EPOCH: u64 = 1_420_070_400_000;
const DAY: u64 = store::DAY_MS;

fn snowflake(ms: u64) -> u64 {
    (ms - EPOCH) << 22
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

fn prompt(text: &str) -> Value {
    json!({"type":"user","uuid":text,"message":{"content":text}})
}

fn body(id: &str, text: &str) -> Value {
    json!({"type":"assistant","uuid":id,"apiBlockIndex":0,
        "message":{"id":id,"content":[{"type":"text","text":text}]}})
}

fn tool_result(id: &str, text: String) -> Value {
    json!({"type":"user","uuid":id,"message":{"content":[
        {"type":"tool_result","tool_use_id":id,"content":text}
    ]}})
}

fn result() -> Value {
    json!({"type":"result","subtype":"success"})
}

fn system(subtype: &str) -> Value {
    json!({"type":"system","subtype":subtype})
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    Captured,
    Behind,
    Raw,
}

#[derive(Default)]
struct Port(Mutex<Vec<SeenMessage>>);

impl DiscordPort for Port {
    fn bot_id(&self) -> u64 {
        42
    }
    fn post(&self, _: u64, content: String) -> impl Future<Output = PostOutcome> + Send + 'static {
        let mut messages = self.0.lock().unwrap();
        let message = SeenMessage {
            id: snowflake(NOW) + messages.len() as u64 + 1,
            author_id: self.bot_id(),
            content,
        };
        messages.push(message.clone());
        async move { PostOutcome::Created(message) }
    }
    async fn history_after(&self, _: u64, _: u64) -> Result<Vec<SeenMessage>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
    async fn message(&self, _: u64, id: u64) -> Result<Option<SeenMessage>, String> {
        Ok(self.0.lock().unwrap().iter().find(|m| m.id == id).cloned())
    }
}

struct Fixture {
    root: PathBuf,
    source: SourceId,
    captured_through: u64,
    evidence: Evidence,
    port: Arc<Port>,
    writer: ChannelWriter<Port, Lease, Alarms>,
    left: Option<Derived>,
}

impl Fixture {
    async fn new(root: &Path, mut rows: Vec<Value>, end: End, hold_last: bool) -> Self {
        fs::create_dir_all(root).unwrap();
        let path = root.join("transcript.jsonl");
        let closer = rows.pop().unwrap().to_string();
        let mut bytes = Vec::new();
        for row in rows {
            writeln!(&mut bytes, "{row}").unwrap();
        }
        let closer_start = bytes.len() as u64;
        if end == End::Captured {
            writeln!(&mut bytes, "{closer}").unwrap();
        }
        fs::write(&path, &bytes).unwrap();
        let source = source_id_for(SESSION, &path).unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root)
            .unwrap()
            .unwrap();
        let init = Initialized {
            policy_parent: None,
            channel: CHANNEL,
            sources: vec![InitSource {
                source_id: source.clone(),
                delivery_start: 0,
                prefix_hash: manifest::hash(b""),
            }],
            initial_anchor: snowflake(NOW - DAY),
            build_digest: "fixture".into(),
            at: chrono::Utc::now(),
        };
        store.init_fixture_channel(&init).unwrap();
        store
            .begin_fixture_era(&[CHANNEL], chrono::Utc::now(), |_| Ok(init.clone()))
            .unwrap();
        let era = store.read_era().unwrap().unwrap();
        let mut channel_store = store.open_channel(&era, CHANNEL).unwrap().unwrap();
        let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
        let mut pieces = Vec::new();
        while capture.captured_through() < bytes.len() as u64 {
            let CaptureOutcome::Batch(batch) = capture.poll(16 * 1024 * 1024) else {
                panic!("fixture capture made no progress");
            };
            channel_store
                .append_spool(&batch, &capture.prefix_hash())
                .unwrap();
            pieces.extend(batch.records.iter().flat_map(|row| deriver.derive(row)));
        }
        let captured_through = capture.captured_through();
        if end != End::Captured {
            bytes.extend_from_slice(closer.as_bytes());
            if end == End::Behind {
                bytes.push(b'\n');
            }
            fs::write(&path, &bytes).unwrap();
        }
        let through = bytes.len() as u64;
        let raw = (end == End::Raw).then(|| RawWitness {
            version: 1,
            tail: Tail {
                through: captured_through,
                prefix_hash: capture.prefix_hash(),
                fingerprint: Fingerprint::of(&fs::metadata(&path).unwrap()).unwrap(),
                digest: blake3::hash(closer.as_bytes()).to_hex().to_string(),
            },
            aborted: false,
            execution_nonce: EXECUTION.into(),
            registrations_fingerprint: "fixture".into(),
        });
        // The ticket envelope follows the registry's persisted proof schema.
        let target = json!({"host":"herdr","owner":"fixture","execution_nonce":EXECUTION});
        let evidence = serde_json::from_value::<Evidence>(json!({
            "namespace": SESSION,
            "ticket": {
                "key":{"identity":{"primary":snowflake(NOW),"sources":[{"message_id":snowflake(NOW)}]},
                    "attempt":{"nonce":"capture","provider":"claude","target":target,"source":{
                        "kind":"existing","session_id":SESSION,"transcript":path,
                        "file":[source.dev,source.ino],"offset":0}}},
                "channel_id":CHANNEL,
                "source":{"provider":"claude","target":target,"session_id":SESSION,
                    "transcript":path,"file":[source.dev,source.ino],"offset":0},
                "owning_episode":{"user_message_id":snowflake(NOW),"turn_nonce":NONCE,"generation":7}
            },
            "run":{"start":0,"native_id":null},
            "range":[0,through],
            "membership_range":[0,1],
            "membership_row":"member",
            "closer_range":[closer_start,through],
            "disposition":"executed",
            "raw":raw
        })).unwrap();
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        let port = Arc::new(Port::default());
        let mut writer = ChannelWriter::new(channel_store, gate, port.clone(), Lease, Alarms);
        pieces.retain(
            |piece| matches!(piece, Derived::Piece(p) if p.unit_key.kind == UnitKind::Body),
        );
        let left = if hold_last {
            Some(pieces.pop().unwrap())
        } else {
            None
        };
        for piece in pieces {
            assert_eq!(Box::pin(writer.deliver(&piece)).await, Step::Done);
        }
        Self {
            root: root.to_path_buf(),
            source,
            captured_through,
            evidence,
            port,
            writer,
            left,
        }
    }

    fn query(&self) -> Query<'_> {
        Query {
            provider: &ProviderKind::Claude,
            channel: CHANNEL,
            path: &self.source.path,
            file: (self.source.dev, self.source.ino),
            range: self.evidence.range,
        }
    }

    fn native(&self) -> Option<Manifest> {
        let raw = self.evidence.raw.as_ref().map(|witness| RawCloser {
            range: self.evidence.closer_range,
            witness,
            execution_nonce: EXECUTION,
        });
        manifest::build_terminal(&self.root, self.query(), deadline(), Proof::Native(raw))
    }

    fn create(&self, now: u64) -> PathBuf {
        let work =
            store::Work::from_evidence(&self.evidence, now, None, true).expect("native work");
        assert!(store::create(&self.root, &work).unwrap());
        store::path(&self.root, work.channel, work.primary, &work.nonce)
    }

    async fn pending(&self, shared: &Arc<crate::services::discord::SharedData>) {
        assert!(
            reactions::note_intake_turn_started(
                shared,
                &Arc::new(Http::new("native-reaction-fixture")),
                ChannelId::new(CHANNEL),
                MessageId::new(snowflake(NOW)),
                7,
                "test",
            )
            .await
        );
    }

    async fn advance(
        &self,
        path: &Path,
        shared: &Arc<crate::services::discord::SharedData>,
        now: u64,
    ) {
        settle::advance(
            &self.root,
            path,
            shared,
            self.port.as_ref(),
            now,
            deadline(),
            false,
        )
        .await
        .unwrap();
    }
}

fn state(path: &Path) -> store::State {
    store::load(path).unwrap().expect("work file").state
}

fn marks(shared: &crate::services::discord::SharedData, mark: char) -> usize {
    let target = TurnViewTarget::intake_user_message(
        ChannelId::new(CHANNEL),
        MessageId::new(snowflake(NOW)),
    );
    shared
        .turn_view_reconciler
        .ops()
        .iter()
        .filter(|op| op.target == target && op.add && op.emoji == mark)
        .count()
}

#[tokio::test]
async fn native_reaction_accepts_one_and_two_joined_prompts() {
    for followers in 1..=2 {
        let dir = tempfile::tempdir().unwrap();
        let mut rows = vec![prompt("primary"), body("a", "First body.")];
        rows.extend((0..followers).map(|idx| prompt(&format!("follower {idx}"))));
        rows.extend([body("b", "Second body."), result()]);
        let fixture = Fixture::new(dir.path(), rows, End::Captured, false).await;
        let plan = fixture.native().expect("whole native manifest");
        assert!(plan.completed && plan.input_by_ticket && !plan.failed);
        assert_eq!(plan.pieces.len(), 2);
        assert!(
            manifest::build_terminal(dir.path(), fixture.query(), deadline(), Proof::Tail)
                .is_none()
        );
    }
}

#[tokio::test]
async fn native_reaction_completes_tool_only_and_empty_responses() {
    for row in [tool_result("tool", "output".into()), body("empty", "")] {
        let guard = crate::config::TestRuntimeRootGuard::new();
        let shared = make_shared_data_for_tests();
        let fixture = Fixture::new(guard.path(), vec![row, result()], End::Captured, false).await;
        let plan = fixture.native().expect("empty native manifest");
        assert!(plan.completed && plan.input_by_ticket && !plan.failed);
        assert!(plan.body.is_empty() && plan.pieces.is_empty());
        fixture.pending(&shared).await;
        fixture.advance(&fixture.create(NOW), &shared, NOW).await;
        assert_eq!(marks(&shared, '✅'), 1);
    }
}

#[tokio::test]
async fn native_reaction_posts_failed_mark_for_is_error() {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let shared = make_shared_data_for_tests();
    let fixture = Fixture::new(
        guard.path(),
        vec![
            prompt("primary"),
            body("error", "Provider failed."),
            json!({"type":"result","subtype":"error_during_execution","is_error":true}),
        ],
        End::Captured,
        false,
    )
    .await;
    assert!(fixture.native().unwrap().failed);
    fixture.pending(&shared).await;
    fixture.advance(&fixture.create(NOW), &shared, NOW).await;
    assert_eq!(marks(&shared, '⚠'), 1);
    assert_eq!(marks(&shared, '✅'), 0);
}

#[tokio::test]
async fn native_reaction_requires_every_body_piece_posted() {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let shared = make_shared_data_for_tests();
    let mut fixture = Fixture::new(
        guard.path(),
        vec![
            body("a", "First body."),
            body("b", "Second body."),
            result(),
        ],
        End::Captured,
        true,
    )
    .await;
    fixture.pending(&shared).await;
    let path = fixture.create(NOW);
    fixture.advance(&path, &shared, NOW).await;
    assert_eq!(state(&path), store::State::Owed);
    assert_eq!(marks(&shared, '✅'), 0);
    assert_eq!(
        Box::pin(fixture.writer.deliver(&fixture.left.take().unwrap())).await,
        Step::Done
    );
    fixture.advance(&path, &shared, NOW + 60_000).await;
    assert_eq!(marks(&shared, '✅'), 1);
}

#[tokio::test]
async fn native_reaction_claude_duration_with_trailing_stop_hook_completes_once() {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let shared = make_shared_data_for_tests();
    let fixture = Fixture::new(
        guard.path(),
        vec![body("answer", "Claude answer."), system("turn_duration")],
        End::Captured,
        false,
    )
    .await;
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(&fixture.source.path)
            .unwrap(),
        "{}",
        system("stop_hook_summary")
    )
    .unwrap();
    assert!(fixture.native().is_some_and(|plan| plan.completed));
    fixture.pending(&shared).await;
    fixture.advance(&fixture.create(NOW), &shared, NOW).await;
    assert_eq!(marks(&shared, '✅'), 1);
}

#[tokio::test]
async fn native_reaction_excludes_body_beyond_the_settled_stop_hook() {
    let dir = tempfile::tempdir().unwrap();
    let mut fixture = Fixture::new(
        dir.path(),
        vec![
            prompt("primary"),
            body("in", "In range."),
            system("stop_hook_summary"),
            body("out", "After the closer."),
            result(),
        ],
        End::Captured,
        false,
    )
    .await;
    let full = fixture.evidence.range;
    let source = fs::read_to_string(&fixture.source.path).unwrap();
    let stop = source
        .lines()
        .take(3)
        .map(|line| line.len() as u64 + 1)
        .sum();
    fixture.evidence.closer_range = Some((
        stop - system("stop_hook_summary").to_string().len() as u64 - 1,
        stop,
    ));
    fixture.evidence.range.1 = stop;
    let plan = fixture.native().unwrap();
    assert_eq!(plan.body, "In range.");
    let tail = manifest::build_terminal(
        dir.path(),
        Query {
            range: full,
            ..fixture.query()
        },
        deadline(),
        Proof::Tail,
    )
    .unwrap();
    assert!(tail.body.contains("After the closer."));
}

#[tokio::test]
async fn native_reaction_accepts_a_run_larger_than_two_mib() {
    let dir = tempfile::tempdir().unwrap();
    let rows = vec![
        prompt("primary"),
        tool_result("tool-1", "x".repeat(1_200_000)),
        tool_result("tool-2", "y".repeat(1_200_000)),
        body("answer", "Small reply."),
        result(),
    ];
    let fixture = Fixture::new(dir.path(), rows, End::Captured, false).await;
    assert!(fixture.evidence.range.1 > 2 * 1024 * 1024);
    assert_eq!(fixture.native().unwrap().body, "Small reply.");
    assert!(manifest::build(dir.path(), fixture.query(), deadline()).is_none());
}

#[tokio::test]
async fn native_reaction_raw_closer_with_cursor_at_start_survives_two_restarts() {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let fixture = Fixture::new(
        guard.path(),
        vec![body("answer", "Raw closer."), system("stop_hook_summary")],
        End::Raw,
        false,
    )
    .await;
    let closer = fixture.evidence.closer_range.unwrap();
    assert_eq!(fixture.captured_through, closer.0);
    assert!(fixture.captured_through < closer.1);
    let shared = make_shared_data_for_tests();
    fixture.pending(&shared).await;
    let captured = reactions::capture_intake_pending(
        &shared,
        ChannelId::new(CHANNEL),
        MessageId::new(snowflake(NOW)),
        "test",
    )
    .await
    .expect("pending owner");
    let work = store::Work::from_evidence(&fixture.evidence, NOW, Some(captured), false)
        .expect("captured work");
    assert!(store::create(&fixture.root, &work).unwrap());
    let path = store::path(&fixture.root, work.channel, work.primary, &work.nonce);
    let saved = store::load(&path).unwrap().unwrap();
    assert_eq!(saved.captured, Some(captured));
    assert_eq!(saved.raw, fixture.evidence.raw);
    assert_eq!(saved.closer_range, Some(closer));

    // The pending view and work are both reloaded from disk after the producer stops.
    drop(shared);
    let first = make_shared_data_for_tests();
    fixture.advance(&path, &first, NOW).await;
    assert_eq!(marks(&first, '✅'), 1);
    drop(first);
    let second = make_shared_data_for_tests();
    fixture.advance(&path, &second, NOW + DAY).await;
    assert!(second.turn_view_reconciler.ops().is_empty());
    drop(second);
    let third = make_shared_data_for_tests();
    fixture.advance(&path, &third, NOW + 2 * DAY).await;
    assert!(third.turn_view_reconciler.ops().is_empty());
    assert_eq!(
        delivery_evidence::source(
            &fixture.root,
            CHANNEL,
            &fixture.source.path,
            (fixture.source.dev, fixture.source.ino)
        )
        .unwrap()
        .captured_through,
        closer.0
    );
}

#[tokio::test]
async fn native_reaction_rejects_short_cursor_and_tampered_raw_closer() {
    let dir = tempfile::tempdir().unwrap();
    let rows = vec![body("answer", "Answer."), result()];
    let behind = Fixture::new(&dir.path().join("behind"), rows.clone(), End::Behind, false).await;
    assert!(behind.native().is_none());
    let mut raw = Fixture::new(&dir.path().join("raw"), rows, End::Raw, false).await;
    assert!(raw.native().is_some());
    raw.evidence.raw.as_mut().unwrap().tail.digest = "0".repeat(64);
    assert!(raw.native().is_none());
}

#[tokio::test]
async fn native_reaction_oversized_record_expires_owed_at_48_hours() {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let shared = make_shared_data_for_tests();
    let fixture = Fixture::new(
        guard.path(),
        vec![
            tool_result("large", "x".repeat(2 * 1024 * 1024)),
            body("answer", "Small reply."),
            result(),
        ],
        End::Captured,
        false,
    )
    .await;
    assert!(fixture.native().is_none());
    let path = fixture.create(NOW);
    fixture.advance(&path, &shared, NOW + 2 * DAY - 1).await;
    assert_eq!(state(&path), store::State::Owed);
    fixture.advance(&path, &shared, NOW + 2 * DAY).await;
    assert!(matches!(
        state(&path),
        store::State::Expired {
            reason: store::Expiry::Unposted,
            ..
        }
    ));
    assert_eq!(marks(&shared, '✅'), 0);
}

#[tokio::test]
async fn native_reaction_preserves_tail_and_legacy_manifest_format() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(
        dir.path(),
        vec![prompt("primary"), body("answer", "Answer."), result()],
        End::Captured,
        false,
    )
    .await;
    let tail =
        manifest::build_terminal(dir.path(), fixture.query(), deadline(), Proof::Tail).unwrap();
    let catch_up = manifest::build(dir.path(), fixture.query(), deadline()).unwrap();
    assert!(fixture.native().unwrap().input_by_ticket);
    assert!(tail.completed && catch_up.completed);
    assert_eq!(tail.input.as_deref(), Some("primary"));
    assert_eq!(tail.pieces, catch_up.pieces);
    for plan in [tail, catch_up] {
        let value = serde_json::to_value(&plan).unwrap();
        assert!(value.get("input_by_ticket").is_none() && value.get("failed").is_none());
        assert_eq!(serde_json::from_value::<Manifest>(value).unwrap(), plan);
    }
}

fn registered(
    registry: &Registry,
    evidence: &Evidence,
    primary: u64,
    nonce: &str,
    disposition: Disposition,
) -> Evidence {
    let mut evidence = evidence.clone();
    let ticket = &mut evidence.ticket;
    ticket.key["identity"] = json!({"primary":primary,"sources":[{"message_id":primary}]});
    ticket.key["attempt"]["nonce"] = json!(nonce);
    let episode = ticket.owning_episode.as_mut().unwrap();
    episode.user_message_id = primary;
    episode.turn_nonce = nonce.into();
    let input = json!({
        "identity": ticket.key["identity"], "attempt": ticket.key["attempt"],
        "original":{"author_id":7}, "payload":{"frame":"Fixture prompt"}
    });
    registry.prepare(SESSION, &input).unwrap();
    registry
        .prepare_native_intent(
            SESSION,
            &ticket.key,
            ticket.channel_id,
            &Intent::Primary(episode.clone()),
        )
        .unwrap();
    evidence.disposition = disposition.clone();
    let mut outcome = Outcome {
        disposition,
        range: Some([evidence.range.0, evidence.range.1]),
        extra: Default::default(),
    };
    outcome.extra.insert(
        "native_proof".into(),
        serde_json::to_value(&evidence).unwrap(),
    );
    assert!(
        registry
            .record_native_outcome(SESSION, &evidence.ticket, &outcome)
            .unwrap()
    );
    evidence
}

#[tokio::test]
async fn native_reaction_recovers_only_missing_executed_work_within_72_hours() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path();
    let fixture = Fixture::new(
        root,
        vec![body("answer", "Answer."), result()],
        End::Captured,
        false,
    )
    .await;
    let registry_path = root.join("runtime/injected_frames.json");
    let registry = Registry::at(registry_path.clone());
    for (age, nonce, disposition) in [
        (3 * DAY, "boundary", Disposition::Executed),
        (3 * DAY + 1, "too-old", Disposition::Executed),
        (0, "cancelled", Disposition::Cancelled),
        (1, "existing", Disposition::Executed),
        (2, "unreadable", Disposition::Executed),
    ] {
        let proof = registered(
            &registry,
            &fixture.evidence,
            snowflake(NOW - age),
            nonce,
            disposition,
        );
        registry.project(&json!({"namespace": SESSION, "head_injection":null,
            "retained_inputs":[], "terminal_identities":[{"identity":proof.ticket.key["identity"]}]})).unwrap();
        if nonce == "existing" {
            let work = store::Work::from_evidence(&proof, NOW - 20, None, true).unwrap();
            assert!(store::create(root, &work).unwrap());
        }
        if nonce == "unreadable" {
            let unreadable = store::path(root, CHANNEL, snowflake(NOW - age), nonce);
            fs::create_dir_all(unreadable.parent().unwrap()).unwrap();
            fs::write(&unreadable, b"unreadable record").unwrap();
        }
    }
    let before = fs::read(&registry_path).unwrap();
    assert_eq!(recover::scan(root, &registry, NOW).unwrap(), 1);
    assert_eq!(recover::scan(root, &registry, NOW).unwrap(), 0);
    let boundary = store::path(root, CHANNEL, snowflake(NOW - 3 * DAY), "boundary");
    let work = store::load(&boundary).unwrap().unwrap();
    assert!(work.recovered && work.captured.is_none());
    let existing = store::path(root, CHANNEL, snowflake(NOW - 1), "existing");
    assert_eq!(
        store::load(&existing).unwrap().unwrap().captured_ms,
        NOW - 20
    );
    let unreadable = store::path(root, CHANNEL, snowflake(NOW - 2), "unreadable");
    assert!(store::load(&unreadable).is_err());
    assert_eq!(fs::read(unreadable).unwrap(), b"unreadable record");
    assert_eq!(fs::read(registry_path).unwrap(), before);
}

#[tokio::test]
async fn native_reaction_uses_all_three_custody_handoffs() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path();
    let fixture = Fixture::new(
        root,
        vec![body("answer", "Answer."), result()],
        End::Captured,
        false,
    )
    .await;
    let registry = Registry::at(root.join("runtime/injected_frames.json"));
    let primary = snowflake(NOW);
    let mut row = InflightTurnState::new(
        ProviderKind::Claude,
        CHANNEL,
        None,
        7,
        primary,
        primary,
        "input".into(),
        Some(SESSION.into()),
        None,
        None,
        None,
        0,
    );
    row.turn_nonce = Some(NONCE.into());
    let owns = |held| owner::owns_row(root, &registry, &row, std::future::ready(held));
    assert!(!owns(false).await.unwrap());
    assert!(owns(true).await.unwrap(), "active finalizer custody");
    let path = fixture.create(NOW);
    assert!(
        owns(false).await.unwrap(),
        "work file after custody acknowledgement"
    );
    fs::remove_file(&path).unwrap();
    assert!(!owns(false).await.unwrap());
    registered(
        &registry,
        &fixture.evidence,
        primary,
        NONCE,
        Disposition::Cancelled,
    );
    assert!(
        owns(false).await.unwrap(),
        "registry-only custody after capture failure"
    );
    let mut other = row.clone();
    other.turn_nonce = Some("other-turn".into());
    assert!(
        !owner::owns_row(root, &registry, &other, std::future::ready(false))
            .await
            .unwrap()
    );
    other.provider = "codex".into();
    assert!(
        !owner::owns_row(root, &registry, &other, std::future::ready(true))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn native_reaction_persists_proof_retries_and_collects_only_old_tombstones() {
    use crate::services::discord::turn_view_reconciler::{TurnViewDelivery, TurnViewReconciler};
    let guard = crate::config::TestRuntimeRootGuard::new();
    let fixture = Fixture::new(
        guard.path(),
        vec![body("answer", "Answer."), result()],
        End::Captured,
        false,
    )
    .await;
    let initial = make_shared_data_for_tests();
    fixture.pending(&initial).await;
    let mut shared = make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().turn_view_reconciler =
        TurnViewReconciler::with_test_deliveries(vec![
            TurnViewDelivery::Delivered,
            TurnViewDelivery::Failed,
            TurnViewDelivery::Delivered,
            TurnViewDelivery::Delivered,
            TurnViewDelivery::Failed,
        ]);
    let path = fixture.create(NOW);
    fixture.advance(&path, &shared, NOW).await;
    let work = store::load(&path).unwrap().unwrap();
    assert!(matches!(
        work.state,
        store::State::Proved {
            mark: Mark::Completed,
            ..
        }
    ));
    assert_eq!(work.attempts, 1);
    assert!(work.next_retry_ms > NOW);
    let calls = shared.turn_view_reconciler.ops().len();
    fixture
        .advance(&path, &shared, work.next_retry_ms - 1)
        .await;
    assert_eq!(shared.turn_view_reconciler.ops().len(), calls);

    // Proof remains usable across restart even if the transcript has since been removed.
    fs::remove_file(&fixture.source.path).unwrap();
    let restarted = make_shared_data_for_tests();
    let now = NOW + 2 * DAY;
    fixture.advance(&path, &restarted, now).await;
    assert_eq!(marks(&restarted, '✅'), 1);
    assert!(matches!(state(&path), store::State::Done { .. }));
    assert!(
        store::maintain(guard.path(), now + 8 * DAY - 1)
            .unwrap()
            .is_empty()
    );
    assert!(path.exists());
    assert!(
        store::maintain(guard.path(), now + 8 * DAY)
            .unwrap()
            .is_empty()
    );
    assert!(!path.exists());
}

#[tokio::test]
async fn native_reaction_fails_reaction_after_eight_days_and_preserves_live_capacity() {
    use crate::services::discord::turn_view_reconciler::{TurnViewDelivery, TurnViewReconciler};
    let guard = crate::config::TestRuntimeRootGuard::new();
    let mut fixture = Fixture::new(
        guard.path(),
        vec![body("answer", "Answer."), result()],
        End::Captured,
        false,
    )
    .await;
    let initial = make_shared_data_for_tests();
    fixture.pending(&initial).await;
    let mut failing = make_shared_data_for_tests();
    Arc::get_mut(&mut failing).unwrap().turn_view_reconciler =
        TurnViewReconciler::with_test_deliveries(vec![TurnViewDelivery::Failed; 12]);
    let path = fixture.create(NOW);
    fixture.advance(&path, &failing, NOW).await;
    assert!(matches!(state(&path), store::State::Proved { .. }));
    fixture.advance(&path, &failing, NOW + 8 * DAY - 1).await;
    assert!(matches!(state(&path), store::State::Proved { .. }));
    fixture.advance(&path, &failing, NOW + 8 * DAY).await;
    assert!(matches!(
        state(&path),
        store::State::Expired {
            reason: store::Expiry::Reaction,
            ..
        }
    ));

    // Populate the capacity fixture directly, avoiding 4097 unrelated fsyncs.
    let episode = fixture.evidence.ticket.owning_episode.as_mut().unwrap();
    episode.turn_nonce = "live".into();
    let mut live = store::Work::from_evidence(&fixture.evidence, NOW, None, true).unwrap();
    for i in 0..4097 {
        live.nonce = format!("live-{i}");
        let path = store::path(guard.path(), live.channel, live.primary, &live.nonce);
        fs::write(path, serde_json::to_vec(&live).unwrap()).unwrap();
    }
    let ready = store::maintain(guard.path(), NOW + 16 * DAY).unwrap();
    assert_eq!(ready.len(), 4097);
    assert!(
        !path.exists(),
        "old tombstone collected before checking capacity"
    );
    assert!(ready.iter().all(|path| path.exists()));
}

#[tokio::test]
async fn native_reaction_leaves_legacy_ledger_capacity_and_bytes_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(
        dir.path(),
        vec![body("answer", "Answer."), result()],
        End::Captured,
        false,
    )
    .await;
    let legacy = dir
        .path()
        .join("runtime/discord_pending_o_deliveries/claude")
        .join(format!("{CHANNEL}.json"));
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    let work = store::Work::from_evidence(&fixture.evidence, NOW, None, true).unwrap();
    for count in [499, 500] {
        let mut records: Vec<_> = (0..count).map(|id| json!({
            "version":1,"id":id,"nonce":format!("legacy-{id}"),"session":null,
            "path":null,"file":null,"start":null,"input":"","body":"","captured_ms":NOW,"manifest":null
        })).collect();
        let fill = 8 * 1024 * 1024 - serde_json::to_vec(&records).unwrap().len() - 1;
        records[0]["body"] = json!("x".repeat(fill));
        let before = serde_json::to_vec(&records).unwrap();
        assert_eq!(before.len(), 8 * 1024 * 1024 - 1);
        fs::write(&legacy, &before).unwrap();
        let mut work = work.clone();
        work.nonce = format!("native-{count}");
        assert!(store::create(dir.path(), &work).unwrap());
        assert_eq!(store::maintain(dir.path(), NOW).unwrap().len(), count - 498);
        assert_eq!(fs::read(&legacy).unwrap(), before);
    }
}

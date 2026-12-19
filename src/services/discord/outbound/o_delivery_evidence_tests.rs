use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::tui_o::{
    ownership::OwnershipGate,
    shadow::{
        CaptureOutcome, CaptureSource, SourceId, binding_reader::source_id_for,
        capture::SourceCapture,
    },
    store::{InitSource, Initialized, OStore, StoreConfig},
    writer::{
        AlarmSink, DeliveryLease, PostOutcome, SeenMessage, WriterAlarm, deliver::ChannelWriter,
        pieces::UnitDeriver,
    },
};
use serde_json::json;
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

tokio::task_local! {
    pub static TERMINAL_READBACK_CHECKED: tokio::sync::mpsc::UnboundedSender<Instant>;
}

pub(super) fn notify_terminal_readback_checked(deadline: Instant) {
    let _ = TERMINAL_READBACK_CHECKED.try_with(|checked| checked.send(deadline));
}

pub struct Port {
    pub messages: Mutex<Vec<SeenMessage>>,
    pub reads: AtomicUsize,
    first: u64,
    pub uncertain: AtomicUsize,
    pub on_get: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub get_once: AtomicUsize,
    evidence: PostEvidence,
    settlement_look_delays: OnceLock<(Duration, Duration)>,
}

impl Port {
    pub fn use_fast_settlement(&self) {
        self.settlement_look_delays
            .set((Duration::from_millis(10), Duration::from_millis(30)))
            .unwrap();
    }
}

impl DiscordPort for Port {
    fn bot_id(&self) -> u64 {
        42
    }

    fn settlement_look_delays(&self) -> (Duration, Duration) {
        use crate::services::tui_o::writer::confirm::{FIRST_LOOK, LAST_LOOK};
        self.settlement_look_delays
            .get()
            .copied()
            .unwrap_or((FIRST_LOOK, LAST_LOOK))
    }

    fn post(
        &self,
        _: u64,
        content: String,
    ) -> impl std::future::Future<Output = PostOutcome> + Send + 'static {
        let mut messages = self.messages.lock().unwrap();
        let message = SeenMessage {
            id: self.first + ((messages.len() as u64) << 22) + messages.len() as u64,
            author_id: 42,
            content: match self.evidence {
                #[cfg(test)]
                PostEvidence::Trimmed => content.trim().to_owned(),
                PostEvidence::Transformed => format!("transformed: {content}"),
                _ => content,
            },
        };
        messages.push(message.clone());
        let uncertain = self.uncertain.load(Ordering::SeqCst);
        async move {
            if uncertain == 1 || (uncertain == 2 && message.id % 2 == 1) {
                PostOutcome::Uncertain("timeout".into())
            } else {
                PostOutcome::Created(message)
            }
        }
    }
    async fn history_after(&self, _: u64, _: u64) -> Result<Vec<SeenMessage>, String> {
        if self.uncertain.load(Ordering::SeqCst) != 0 {
            Err("initial history unavailable".into())
        } else {
            Ok(self.messages.lock().unwrap().clone())
        }
    }
    async fn message(&self, _: u64, id: u64) -> Result<Option<SeenMessage>, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .messages
            .lock()
            .unwrap()
            .iter()
            .find(|m| m.id == id)
            .cloned())
    }
}
pub struct Lease;
impl DeliveryLease for Lease {
    type Held = ();
    fn try_acquire(&self, _: u64, _: u64) -> Option<()> {
        Some(())
    }
}
pub struct Alarms;
/// Channels of every `ContentTransform` raised by fixture writers, so tests can count per channel.
static CONTENT_TRANSFORMS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
#[cfg(test)]
fn content_transforms(channel: u64) -> usize {
    CONTENT_TRANSFORMS
        .lock()
        .unwrap()
        .iter()
        .filter(|&&seen| seen == channel)
        .count()
}
impl AlarmSink for Alarms {
    fn raise(&self, channel: u64, alarm: WriterAlarm) {
        if matches!(alarm, WriterAlarm::ContentTransform { .. }) {
            CONTENT_TRANSFORMS.lock().unwrap().push(channel);
        }
        if !matches!(
            alarm,
            WriterAlarm::Unresolved { .. } | WriterAlarm::ContentTransform { .. }
        ) {
            panic!("writer alarm: {alarm:?}");
        }
    }
}

pub struct Fixture {
    pub root: std::path::PathBuf,
    pub source: SourceId,
    pub row: InflightTurnState,
    pub body: String,
    pub port: Arc<Port>,
    pub writer: ChannelWriter<Port, Lease, Alarms>,
    pub get_calls: Arc<AtomicUsize>,
    pub sends: Arc<AtomicUsize>,
}

pub(in crate::services::discord) fn snowflake(age_secs: i64) -> u64 {
    ((chrono::Utc::now().timestamp_millis() - age_secs * 1000 - 1_420_070_400_000) as u64) << 22
}

/// The i7441 tests hold the process-wide env and PG test locks for their whole body, so an
/// unbounded await parks every test waiting on them; a bound fails by name and unwinds both locks.
const SEAM_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

pub async fn bounded<T>(seam: &str, future: impl std::future::Future<Output = T>) -> T {
    bounded_with(SEAM_LIMIT, seam, future).await
}

pub(in crate::services::discord) async fn bounded_with<T>(
    limit: std::time::Duration,
    seam: &str,
    future: impl std::future::Future<Output = T>,
) -> T {
    tokio::time::timeout(limit, future)
        .await
        .unwrap_or_else(|_| panic!("{seam} did not finish within {limit:?}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PostEvidence {
    Legacy,
    Exact,
    #[cfg(test)]
    Trimmed,
    Transformed,
}

impl Fixture {
    pub async fn new(channel: u64, provider: ProviderKind, bodies: &[&str]) -> Self {
        Self::new_mode(channel, provider, bodies, false).await
    }
    pub async fn new_mode(
        channel: u64,
        provider: ProviderKind,
        bodies: &[&str],
        uncertain: bool,
    ) -> Self {
        Self::new_with_mode(channel, provider, bodies, u8::from(uncertain)).await
    }
    pub async fn new_with_mode(
        channel: u64,
        provider: ProviderKind,
        bodies: &[&str],
        uncertain: u8,
    ) -> Self {
        Self::new_with_terminal(channel, provider, bodies, uncertain, None).await
    }
    pub(in crate::services::discord::outbound) async fn new_with_terminal(
        channel: u64,
        provider: ProviderKind,
        bodies: &[&str],
        uncertain: u8,
        ending: Option<serde_json::Value>,
    ) -> Self {
        Self::new_scoped(
            channel,
            provider,
            bodies,
            uncertain,
            ending,
            None,
            (0, false, false, PostEvidence::Legacy),
        )
        .await
    }

    pub async fn injected_with_prefix(channel: u64, bodies: &[&str], prefix: usize) -> Self {
        Self::new_scoped(
            channel,
            ProviderKind::Claude,
            bodies,
            0,
            None,
            Some((prefix, true)),
            (0, false, false, PostEvidence::Legacy),
        )
        .await
    }

    pub async fn continued_frame(channel: u64, large: bool, duration: bool) -> Self {
        Self::new_scoped(
            channel,
            ProviderKind::Claude,
            &["background task finished. ", "monitor followup"],
            0,
            None,
            Some((4096, true)),
            (
                if large { 2_426_345 } else { 0 },
                true,
                duration,
                PostEvidence::Legacy,
            ),
        )
        .await
    }

    pub async fn confirmed_with_prefix(
        channel: u64,
        bodies: &[&str],
        prefix: usize,
        transform: bool,
    ) -> Self {
        Self::new_scoped(
            channel,
            ProviderKind::Claude,
            bodies,
            0,
            None,
            Some((prefix, true)),
            (
                0,
                false,
                false,
                if transform {
                    PostEvidence::Transformed
                } else {
                    PostEvidence::Exact
                },
            ),
        )
        .await
    }

    async fn new_scoped(
        channel: u64,
        provider: ProviderKind,
        bodies: &[&str],
        uncertain: u8,
        ending: Option<serde_json::Value>,
        prefix: Option<(usize, bool)>,
        (padding, early_stop, duration, evidence): (usize, bool, bool, PostEvidence),
    ) -> Self {
        let root = crate::config::runtime_root().unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(format!("native-{channel}.jsonl"));
        let mut values = Vec::new();
        match provider {
            ProviderKind::Claude => values.push(if prefix.is_some_and(|(_, meta)| meta) {
                json!({"type":"user","uuid":"input","sessionId":"native-session","isMeta":true,"message":{"content":"<task-notification>background task completed</task-notification>"}})
            } else {
                json!({"type":"user","uuid":"input","sessionId":"native-session","message":{"content":"input"}})
            }),
            ProviderKind::Codex => { values.push(json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"}}));
                values.push(json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"input"}]}})); },
            _ => panic!("native fixture provider"),
        }
        for offset in (0..padding).step_by(128 * 1024) {
            values.push(json!({"type":"system","subtype":"metadata","padding":"x".repeat((padding - offset).min(128 * 1024))}));
        }
        let mut body = String::new();
        for (index, text) in bodies.iter().enumerate() {
            if early_stop && index == 1 {
                values.push(json!({"type":"system","subtype":"stop_hook_summary"}));
                if duration {
                    values
                        .push(json!({"type":"system","subtype":"turn_duration","durationMs":1200}));
                }
                values.push(json!({"type":"user","uuid":"background-input","isMeta":true,"message":{"content":"<task-notification>background task completed</task-notification>"}}));
            }
            if !body.is_empty()
                && crate::domain::message_split::semantic_boundaries::semantic_chunk_separator_needed(
                    &body, text,
                )
            {
                body.push_str("\n\n");
            }
            body.push_str(text);
            values.push(match provider {
                ProviderKind::Claude => json!({"type":"assistant","uuid":format!("a-{index}"),"apiBlockIndex":0,"message":{"id":format!("body-{index}"),"content":[{"type":"text","text":text}]}}),
                _=>json!({"type":"response_item","payload":{"type":"message","role":"assistant","id":format!("body-{index}"),"content":[{"type":"output_text","text":text}]}}),
            });
        }
        let ending = ending.unwrap_or_else(|| match provider {
            ProviderKind::Claude => json!({"type":"system","subtype":"stop_hook_summary"}),
            _ => json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"}}),
        });
        match ending {
            serde_json::Value::Array(ending) => values.extend(ending),
            record => values.push(record),
        }
        let mut raw = vec![b' '; prefix.map_or(0, |(bytes, _)| bytes)];
        if let Some(last) = raw.last_mut() {
            *last = b'\n';
        }
        let delivery_start = raw.len() as u64;
        let initial_hash = manifest::hash(&raw);
        raw.extend(values.iter().flat_map(|v| format!("{v}\n").into_bytes()));
        std::fs::write(&path, &raw).unwrap();
        let source = source_id_for("native-session", &path).unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, &root)
            .unwrap()
            .unwrap();
        store
            .init_fixture_channel(&Initialized {
                initial_binding_seq: None,
                policy_parent: None,
                channel,
                sources: vec![InitSource {
                    source_id: source.clone(),
                    delivery_start,
                    prefix_hash: initial_hash.clone(),
                }],
                initial_anchor: snowflake(500),
                build_digest: "fixture".into(),
                at: chrono::Utc::now(),
            })
            .unwrap();
        store
            .begin_fixture_era(&[channel], chrono::Utc::now(), |channel| {
                Ok(Initialized {
                    initial_binding_seq: None,
                    policy_parent: None,
                    channel,
                    sources: vec![InitSource {
                        source_id: source.clone(),
                        delivery_start,
                        prefix_hash: initial_hash.clone(),
                    }],
                    initial_anchor: snowflake(500),
                    build_digest: "fixture".into(),
                    at: chrono::Utc::now(),
                })
            })
            .unwrap();
        let era = store.read_era().unwrap().unwrap();
        let mut channel_store = store.open_channel(&era, channel).unwrap().unwrap();
        let mut capture = SourceCapture::open(source.clone(), delivery_start).unwrap();
        let mut deriver = UnitDeriver::new(channel, manifest::provider(&provider).unwrap());
        let mut work = Vec::new();
        while capture.captured_through() < raw.len() as u64 {
            let CaptureOutcome::Batch(batch) = capture.poll(1024 * 1024) else {
                panic!("capture")
            };
            channel_store
                .append_spool(&batch, &capture.prefix_hash())
                .unwrap();
            work.extend(
                batch
                    .records
                    .iter()
                    .flat_map(|record| deriver.derive(record)),
            );
        }
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        let port = Arc::new(Port {
            messages: Mutex::new(Vec::new()),
            reads: AtomicUsize::new(0),
            first: snowflake(390),
            uncertain: AtomicUsize::new(usize::from(uncertain)),
            on_get: Mutex::new(None),
            get_once: AtomicUsize::new(0),
            evidence,
            settlement_look_delays: OnceLock::new(),
        });
        let mut writer = ChannelWriter::new(channel_store, gate, port.clone(), Lease, Alarms);
        for piece in work {
            assert_eq!(
                bounded("fixture writer delivery", writer.deliver(&piece)).await,
                crate::services::tui_o::writer::deliver::Step::Done
            );
        }
        if evidence == PostEvidence::Legacy {
            // Existing readback fixtures exercise receipts written before POST confirmations existed.
            let ledger = root
                .join("o_store")
                .join(channel.to_string())
                .join("ledger.jsonl");
            let raw = std::fs::read_to_string(&ledger).unwrap();
            let legacy: String = raw
                .lines()
                .map(|line| {
                    let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
                    value["entry"]
                        .as_object_mut()
                        .unwrap()
                        .remove("confirmation");
                    format!("{value}\n")
                })
                .collect();
            std::fs::write(ledger, legacy).unwrap();
        }
        let kind = if provider == ProviderKind::Claude {
            RuntimeHandoffKind::ClaudeTui
        } else {
            RuntimeHandoffKind::CodexTui
        };
        let mut row = InflightTurnState::new(
            provider.clone(),
            channel,
            None,
            7,
            snowflake(400),
            snowflake(395),
            "input".into(),
            Some("native-session".into()),
            Some(format!("test-{channel}")),
            Some(path.display().to_string()),
            None,
            0,
        );
        row.runtime_kind = Some(kind);
        row.turn_start_offset = Some(delivery_start);
        row.last_offset = raw.len() as u64;
        row.full_response = body.clone();
        row.turn_nonce = Some(format!("nonce-{channel}"));
        row.tui_terminal_source_file_identity = Some((source.dev, source.ino));
        Self {
            root,
            source,
            row,
            body,
            port,
            writer,
            get_calls: Arc::new(AtomicUsize::new(0)),
            sends: Arc::new(AtomicUsize::new(0)),
        }
    }
    pub fn reopen_after_post_crash(&mut self) {
        let path = self
            .root
            .join("o_store")
            .join(self.row.channel_id.to_string())
            .join("ledger.jsonl");
        let bytes = std::fs::read(&path).unwrap();
        let cut = bytes[..bytes.len() - 1]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .unwrap()
            + 1;
        std::fs::write(&path, &bytes[..cut]).unwrap();
        let store = OStore::existing(&self.root).unwrap();
        let channel = store
            .open_channel(&store.read_era().unwrap().unwrap(), self.row.channel_id)
            .unwrap()
            .unwrap();
        assert!(channel.ledger().unresolved().is_some());
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        self.writer = ChannelWriter::new(channel, gate, self.port.clone(), Lease, Alarms);
    }
    pub fn plan(&self) -> Manifest {
        manifest::build(
            &self.root,
            manifest::Query {
                provider: &self.row.provider_kind().unwrap(),
                channel: self.row.channel_id,
                path: &self.source.path,
                file: (self.source.dev, self.source.ino),
                range: (0, self.row.last_offset),
            },
            Instant::now() + std::time::Duration::from_secs(10),
        )
        .unwrap()
    }
    pub async fn http(
        &self,
    ) -> (
        Arc<serenity::Http>,
        crate::services::discord::shared_state::test_rest::Guard,
    ) {
        use axum::{
            Json, Router,
            http::{Method, StatusCode, Uri},
            response::IntoResponse,
        };
        let port = self.port.clone();
        let channel = self.row.channel_id;
        let calls = self.get_calls.clone();
        let sends = self.sends.clone();
        let seen = Arc::new(Mutex::new(std::collections::HashSet::new()));
        let app=Router::new().fallback(move|method:Method,uri:Uri|{
            let port=port.clone();let calls=calls.clone();let sends=sends.clone();let seen=seen.clone();async move {
                if method==Method::POST||method==Method::PATCH{sends.fetch_add(1,Ordering::SeqCst);}
                if uri.path().ends_with("/users/@me") { return Json(json!({"id":"42","username":"bot","discriminator":"0001","avatar":null,"bot":true})).into_response(); }
                if method==Method::DELETE{return StatusCode::NO_CONTENT.into_response();}
                if !uri.path().contains("/messages") {return Json(json!({"id":channel.to_string(),"type":0,"guild_id":"1","name":"adk-cc","position":0,"permission_overwrites":[],"nsfw":false,"parent_id":null})).into_response();}
                let id=uri.path().rsplit('/').next().unwrap().parse::<u64>().unwrap_or(snowflake(10));
                if method==Method::GET {
                    let repeated = !seen.lock().unwrap().insert(id);
                    let policy = port.get_once.load(Ordering::SeqCst);
                    if policy == 2 || (repeated && policy == 1) {
                        std::future::pending::<()>().await;
                    }
                }
                let msg=port.messages.lock().unwrap().iter().find(|m|m.id==id).cloned();
                if method==Method::GET{if let Some(hook)=port.on_get.lock().unwrap().take(){hook();} calls.fetch_add(1,Ordering::SeqCst);if msg.is_none(){return StatusCode::NOT_FOUND.into_response();}}
                let content=msg.map(|m|m.content).unwrap_or_default();
                Json(json!({"id":id.to_string(),"channel_id":channel.to_string(),"content":content,"author":{"id":"42","username":"bot","discriminator":"0001","avatar":null,"bot":true},"timestamp":"2026-10-27T00:00:00Z","edited_timestamp":null,"tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],"attachments":[],"embeds":[],"pinned":false,"type":0})).into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = Arc::new(
            serenity::HttpBuilder::new("fixture-token")
                .proxy(format!("http://{}", listener.local_addr().unwrap()))
                .ratelimiter_disabled(true)
                .build(),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let guard = crate::services::discord::shared_state::test_rest::install(http.clone());
        (http, guard)
    }
}

#[cfg(test)]
#[tokio::test]
async fn compact_summary_preserves_the_manifests_real_input_and_body() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    for (index, marker) in ["isCompactSummary", "is_compact_summary"]
        .into_iter()
        .enumerate()
    {
        let mut summary =
            json!({"type":"user", "uuid":"summary", "message":{"content":"compacted context"}});
        summary[marker] = true.into();
        let fixture = Fixture::new_with_terminal(
            748810 + index as u64,
            ProviderKind::Claude,
            &["before compaction", "after compaction"],
            0,
            Some(summary),
        )
        .await;
        let plan = fixture.plan();
        assert_eq!(plan.input.as_deref(), Some("input"));
        assert_eq!(plan.body, fixture.body);
        assert!(!plan.body.contains("compacted context"));
    }
}

#[cfg(test)]
#[tokio::test]
async fn i7441b_local_native_receipts_require_whole_episode_and_exact_payload() {
    for (index, provider) in [ProviderKind::Claude, ProviderKind::Codex]
        .into_iter()
        .enumerate()
    {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let f = Fixture::new(744101 + index as u64, provider, &["prefix. ", "tail"]).await;
        let plan = f.plan();
        assert!(
            episode(
                &f.root,
                None,
                &*f.port,
                &plan,
                Instant::now() + std::time::Duration::from_secs(10)
            )
            .await
            .is_some()
        );
        let proof = episode(
            &f.root,
            None,
            &*f.port,
            &plan,
            Instant::now() + std::time::Duration::from_secs(1),
        )
        .await
        .unwrap();
        let latest = f
            .port
            .messages
            .lock()
            .unwrap()
            .iter()
            .map(|m| MessageId::new(m.id).created_at().timestamp_millis() as u64)
            .max()
            .unwrap();
        assert_eq!(
            proof.posted_ms, latest,
            "the last covered piece sets the delivery time"
        );
        f.port.messages.lock().unwrap()[0].content = "transformed".into();
        assert!(
            episode(
                &f.root,
                None,
                &*f.port,
                &plan,
                Instant::now() + std::time::Duration::from_secs(10)
            )
            .await
            .is_none()
        );
        assert!(
            verify(
                None,
                &*f.port,
                &plan,
                plan.body.len() - 4,
                Instant::now() + std::time::Duration::from_secs(10),
                fixture_local(&f).as_ref(),
                &mut Verification::default(),
            )
            .await
            .is_some()
        );
    }
}

#[cfg(test)]
#[tokio::test]
async fn i7441b_multichunk_tail_proof_does_not_require_consumed_prefix() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let body = format!("```rust\n{}\n```", "let 한글 = 1;\n".repeat(500));
    let f = Fixture::new(744107, ProviderKind::Claude, &[&body]).await;
    let plan = f.plan();
    assert!(plan.pieces.len() > 2);
    let sent = plan.pieces[0].body_end;
    f.port.messages.lock().unwrap()[0].content = "unproven prefix".into();
    assert!(
        episode(
            &f.root,
            None,
            &*f.port,
            &plan,
            Instant::now() + std::time::Duration::from_secs(10)
        )
        .await
        .is_none()
    );
    assert!(
        verify(
            None,
            &*f.port,
            &plan,
            sent,
            Instant::now() + std::time::Duration::from_secs(10),
            fixture_local(&f).as_ref(),
            &mut Verification::default(),
        )
        .await
        .is_some()
    );
}

#[cfg(test)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn i7441b_mixed_local_and_pg_receipts_cover_all_pieces_pg() {
    use crate::services::discord::krx_tui_o_test_host::repost_probe::{Fake, run};
    use crate::services::tui_o::repost::{
        identity::IDENTITY_VERSION,
        io::probe::matcher::ObservedMessage,
        o_piece_delivery::{self as db, NewDelivery},
        runner::Runner,
    };
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    tokio::time::resume();
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "i7441b_mixed",
        "mixed O receipts",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    tokio::time::pause();
    let f = Fixture::new_with_mode(
        744109,
        ProviderKind::Claude,
        &["local prefix. ", "PG tail"],
        2,
    )
    .await;
    tokio::time::resume();
    let plan = f.plan();
    let piece = &plan.pieces[1];
    let key = PieceKey::new(piece.key.clone(), piece.index).unwrap();
    assert!(matches!(
        fixture_local(&f)
            .unwrap()
            .latest_piece(&piece.key, piece.index)
            .unwrap()
            .1
            .outcome,
        Some(PieceOutcome::Unresolved(_))
    ));
    db::admit(
        &pool,
        &NewDelivery::uncertain_for_test(
            key,
            piece.payload.clone(),
            IDENTITY_VERSION,
            snowflake(500),
            42,
            1,
            "fixture".into(),
        ),
    )
    .await
    .unwrap();
    let proof = snowflake(380);
    let observed = |id, content: String| ObservedMessage {
        id,
        channel_id: f.row.channel_id,
        author_id: 42,
        content,
        rich_embeds: 0,
        footers: Vec::new(),
        nonce: None,
    };
    let message = f.port.messages.lock().unwrap()[1].clone();
    let reader = Fake::with([
        observed(proof, "proof".into()),
        observed(message.id, message.content),
    ]);
    let mut runner = Runner::new(pool.clone(), 42, run("mixed"));
    runner
        .tick_for_test(
            f.row.channel_id,
            &reader,
            &[proof],
            Instant::now() - std::time::Duration::from_secs(60),
        )
        .await
        .unwrap();
    assert!(
        episode(
            &f.root,
            Some(&pool),
            &*f.port,
            &plan,
            Instant::now() + std::time::Duration::from_secs(10)
        )
        .await
        .is_some()
    );
    crate::services::discord::tmux::tmux_watcher::o_evidence_tests::assert_receipted_fixture_suppressed(&f,&pool).await;
    sqlx::query("DELETE FROM o_piece_receipts")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        episode(
            &f.root,
            Some(&pool),
            &*f.port,
            &plan,
            Instant::now() + std::time::Duration::from_secs(10)
        )
        .await
        .is_none()
    );
    pool.close().await;
    db.drop().await;
}

#[cfg(test)]
mod closed_episode {
    use super::*;

    fn closed_ending() -> serde_json::Value {
        let mut rows = Vec::new();
        {
            for input in ["F1", "F2", "F3"] {
                rows.push(json!({"type":"user","uuid":input,"sessionId":"native-session","message":{"content":input}}));
            }
        }
        rows.push(json!({"type":"assistant","uuid":"closing","apiBlockIndex":0,"message":{"id":"closed-reply","content":[{"type":"text","text":""}],"stop_reason":"end_turn"}}));
        rows.push(json!({"type":"system","subtype":"turn_duration","durationMs":1200}));
        serde_json::Value::Array(rows)
    }

    fn closed_plan(f: &Fixture) -> Option<Manifest> {
        manifest::build_closed_episode(
            &f.root,
            manifest::Query {
                provider: &ProviderKind::Claude,
                channel: f.row.channel_id,
                path: &f.source.path,
                file: (f.source.dev, f.source.ino),
                range: (f.row.turn_start_offset.unwrap(), f.row.last_offset),
            },
            Instant::now() + std::time::Duration::from_secs(10),
        )
    }

    #[tokio::test]
    async fn closed_manifest_accepts_merged_inputs_and_empty_body_without_discord() {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        for (channel, bodies) in [(928410, &["reply"][..]), (928411, &[][..])] {
            let f = Fixture::new_scoped(
                channel,
                ProviderKind::Claude,
                bodies,
                0,
                Some(closed_ending()),
                None,
                (0, false, false, PostEvidence::Exact),
            )
            .await;
            let plan = closed_plan(&f).expect("one completed merged episode");
            assert!(plan.completed);
            assert_eq!(plan.pieces.is_empty(), bodies.is_empty());
            assert_eq!(
                range_receipts(
                    &f.root,
                    channel,
                    None,
                    42,
                    &plan,
                    Instant::now() + std::time::Duration::from_secs(10),
                )
                .await,
                Some(true)
            );
            assert_eq!(f.port.reads.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn closed_manifest_waits_for_writer_drain_when_tool_image_is_present() {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        for (channel, image) in [(928413, false), (928414, true)] {
            let mut ending = closed_ending();
            let result = if image {
                json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0KGgo="}})
            } else {
                json!({"type":"text","text":"tool result"})
            };
            let rows = ending.as_array_mut().unwrap();
            rows.insert(3, json!({"type":"assistant","uuid":"tool","apiBlockIndex":0,
                "message":{"id":"tool","stop_reason":"tool_use","content":[{"type":"tool_use","id":"call","name":"snapshot","input":{}}]}}));
            rows.insert(
                4,
                json!({"type":"user","uuid":"tool-result","sessionId":"native-session",
                    "message":{"content":[{"type":"tool_result","tool_use_id":"call","content":[result]}]}}),
            );
            let f = Fixture::new_scoped(
                channel,
                ProviderKind::Claude,
                &[],
                0,
                Some(ending),
                None,
                (0, false, false, PostEvidence::Exact),
            )
            .await;
            assert_eq!(closed_plan(&f).is_none(), image);
            assert_eq!(f.port.reads.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn closed_merged_range_needs_all_local_and_pg_receipts_without_http_pg() {
        use crate::services::discord::krx_tui_o_test_host::repost_probe::{Fake, run};
        use crate::services::tui_o::repost::{
            identity::IDENTITY_VERSION,
            io::probe::matcher::ObservedMessage,
            o_piece_delivery::{self as db, NewDelivery},
            runner::Runner,
        };
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        tokio::time::resume();
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "closed_mixed",
            "mixed O receipts",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        tokio::time::pause();
        let f = Fixture::new_scoped(
            928412,
            ProviderKind::Claude,
            &["local prefix.", "PG tail"],
            2,
            Some(closed_ending()),
            None,
            (0, false, false, PostEvidence::Exact),
        )
        .await;
        tokio::time::resume();
        let plan = closed_plan(&f).expect("closed range");
        let piece = &plan.pieces[1];
        let key = PieceKey::new(piece.key.clone(), piece.index).unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        assert!(matches!(
            delivery_evidence::local(&f.root, f.row.channel_id, &local_keys(&plan), deadline)
                .unwrap()
                .latest_piece(&piece.key, piece.index)
                .unwrap()
                .1
                .outcome,
            Some(PieceOutcome::Unresolved(_))
        ));
        let reads = f.port.reads.load(Ordering::SeqCst);
        assert_eq!(
            range_receipts(&f.root, f.row.channel_id, Some(&pool), 42, &plan, deadline).await,
            Some(false)
        );
        assert_eq!(f.port.reads.load(Ordering::SeqCst), reads);
        db::admit(
            &pool,
            &NewDelivery::uncertain_for_test(
                key,
                piece.payload.clone(),
                IDENTITY_VERSION,
                snowflake(500),
                42,
                1,
                "fixture".into(),
            ),
        )
        .await
        .unwrap();
        let proof = snowflake(380);
        let observed = |id, content: String| ObservedMessage {
            id,
            channel_id: f.row.channel_id,
            author_id: 42,
            content,
            rich_embeds: 0,
            footers: Vec::new(),
            nonce: None,
        };
        let message = f.port.messages.lock().unwrap()[1].clone();
        let reader = Fake::with([
            observed(proof, "proof".into()),
            observed(message.id, message.content),
        ]);
        let mut runner = Runner::new(pool.clone(), 42, run("mixed"));
        runner
            .tick_for_test(
                f.row.channel_id,
                &reader,
                &[proof],
                Instant::now() - std::time::Duration::from_secs(60),
            )
            .await
            .unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        assert_eq!(
            range_receipts(&f.root, f.row.channel_id, Some(&pool), 42, &plan, deadline).await,
            Some(true)
        );
        assert_eq!(f.port.reads.load(Ordering::SeqCst), reads);
        pool.close().await;
        db.drop().await;
    }
}

#[cfg(test)]
#[tokio::test]
async fn i7441b_aborted_or_changed_native_episode_cannot_complete_an_input() {
    for (index, kind) in ["turn_aborted", "task_started"].into_iter().enumerate() {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let f = Fixture::new_with_terminal(
            744191 + index as u64,
            ProviderKind::Codex,
            &["partial"],
            0,
            Some(json!({"type":"event_msg","payload":{"type":kind,"turn_id":"successor"}})),
        )
        .await;
        assert!(
            manifest::build(
                &f.root,
                manifest::Query {
                    provider: &ProviderKind::Codex,
                    channel: f.row.channel_id,
                    path: &f.source.path,
                    file: (f.source.dev, f.source.ino),
                    range: (0, f.row.last_offset)
                },
                Instant::now() + std::time::Duration::from_secs(1)
            )
            .is_none()
        );
    }
}

#[cfg(test)]
fn fixture_local(f: &Fixture) -> Option<delivery_evidence::LocalEvidence> {
    let plan = f.plan();
    delivery_evidence::local(
        &f.root,
        f.row.channel_id,
        &plan
            .pieces
            .iter()
            .map(|p| (p.key.clone(), p.index))
            .collect::<Vec<_>>(),
        Instant::now() + std::time::Duration::from_secs(10),
    )
}

#[cfg(test)]
#[tokio::test]
async fn i9743_readback_accepts_trimmed_split_without_post_confirmation() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let body = format!("{}\n\n  - {}", "a".repeat(1980), "b".repeat(30));
    let f = Fixture::new(974301, ProviderKind::Claude, &[&body]).await;
    let plan = f.plan();
    assert_eq!(plan.pieces.len(), 2);
    for message in f.port.messages.lock().unwrap().iter_mut() {
        message.content = message.content.trim().to_owned();
    }
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    assert!(
        episode(&f.root, None, &*f.port, &plan, deadline)
            .await
            .is_some()
    );
}

#[cfg(test)]
#[tokio::test]
async fn i9743_silent_turn_does_not_publish_no_reply_after_six_newlines() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let mut leaked = Vec::new();
    for (channel, provider) in [
        (974303, ProviderKind::Claude),
        (974304, ProviderKind::Codex),
    ] {
        let f = Fixture::new_scoped(
            channel,
            provider,
            &["\n\n\n\n\n\nNO_REPLY"],
            0,
            None,
            None,
            (0, false, false, PostEvidence::Trimmed),
        )
        .await;
        if f.port
            .messages
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.content == "NO_REPLY")
        {
            leaked.push(channel);
        }
    }
    assert!(leaked.is_empty(), "{leaked:?}");
}

#[cfg(test)]
#[tokio::test]
async fn i8529_trimmed_post_response_confirms_split_pieces() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let body = format!("{}\n\n  - {}", "a".repeat(1980), "b".repeat(30));
    let f = Fixture::new_scoped(
        852900,
        ProviderKind::Claude,
        &[&body],
        0,
        None,
        None,
        (0, false, false, PostEvidence::Trimmed),
    )
    .await;
    let plan = f.plan();
    let [first, second] = plan.pieces.as_slice() else {
        panic!("expected two split pieces");
    };
    assert!(first.payload.ends_with('\n'));
    assert!(second.payload.starts_with("  - "));
    let local = fixture_local(&f).unwrap();
    {
        let posted = f.port.messages.lock().unwrap();
        assert_eq!(posted.len(), plan.pieces.len());
        for (piece, stored) in plan.pieces.iter().zip(posted.iter()) {
            assert_ne!(stored.content, piece.payload);
            assert_eq!(stored.content, piece.payload.trim());
            assert_eq!(
                local.confirmed_post(&piece.key, piece.index, 42),
                Some(stored.id)
            );
        }
    }
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    assert!(
        episode(&f.root, None, &*f.port, &plan, deadline)
            .await
            .is_some()
    );
    let (http, _http) = f.http().await;
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    assert!(
        tail(
            &http,
            &shared,
            Frame {
                provider: &ProviderKind::Claude,
                channel: ChannelId::new(f.row.channel_id),
                path: &f.source.path,
                file: (f.source.dev, f.source.ino),
                range: (0, f.row.last_offset),
                body: &f.body,
                sent: first.body_end,
            },
            deadline,
        )
        .await
        .is_some()
    );
    assert_eq!(f.port.reads.load(Ordering::SeqCst), 0);
    assert_eq!(f.get_calls.load(Ordering::SeqCst), 0);
    assert_eq!(content_transforms(f.row.channel_id), 0);

    let changed = Fixture::confirmed_with_prefix(852901, &["original body"], 0, true).await;
    let plan = changed.plan();
    let [piece] = plan.pieces.as_slice() else {
        panic!("expected one transformed piece");
    };
    let id = {
        let posted = changed.port.messages.lock().unwrap();
        let [stored] = posted.as_slice() else {
            panic!("expected one transformed POST");
        };
        assert_ne!(stored.content.trim(), piece.payload.trim());
        stored.id
    };
    let local = fixture_local(&changed).unwrap();
    assert_eq!(
        local
            .latest_piece(&piece.key, piece.index)
            .unwrap()
            .1
            .outcome,
        Some(PieceOutcome::Posted(id))
    );
    assert_eq!(local.confirmed_post(&piece.key, piece.index, 42), None);
    assert_eq!(content_transforms(changed.row.channel_id), 1);
}

#[cfg(test)]
#[tokio::test]
async fn i7441c3_streaming_reader_legacy_limits_and_latest_attempt() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let f = Fixture::new(744390, ProviderKind::Claude, &["legacy receipt"]).await;
    let plan = f.plan();
    let key = &plan.pieces[0];
    let path = f
        .root
        .join("o_store")
        .join(f.row.channel_id.to_string())
        .join("ledger.jsonl");
    let original = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<serde_json::Value> = original
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    for line in &mut lines {
        line["entry"].as_object_mut().unwrap().remove("local_retry");
    }
    let legacy = lines.iter().map(|l| format!("{l}\n")).collect::<String>();
    std::fs::write(&path, &legacy).unwrap();
    let local = fixture_local(&f).unwrap();
    assert_eq!(
        local.retained_payload_bytes,
        plan.pieces.iter().map(|p| p.payload.len()).sum::<usize>()
    );
    assert!(local.max_line_bytes < 1024 * 1024);
    assert!(matches!(
        local.latest_piece(&key.key, key.index).unwrap().1.outcome,
        Some(PieceOutcome::Posted(_))
    ));
    let query = vec![(key.key.clone(), key.index)];
    let expired = Instant::now();
    assert!(delivery_evidence::local(&f.root, f.row.channel_id, &query, expired).is_none());
    assert!(
        delivery_evidence::local(
            &f.root,
            f.row.channel_id,
            &vec![query[0].clone(); 257],
            expired + std::time::Duration::from_secs(5)
        )
        .is_none()
    );
    for tail in [
        b"{torn".as_slice(),
        b"{invalid}\n",
        &vec![b'x'; 1024 * 1024 + 1],
    ] {
        std::fs::write(&path, &legacy).unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(tail)
            .unwrap();
        let before = std::fs::metadata(&path).unwrap();
        assert!(fixture_local(&f).is_none());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), before.len());
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            before.modified().unwrap()
        );
    }
    std::fs::write(&path, &legacy).unwrap();
    let serial = lines
        .iter()
        .filter_map(|l| l["entry"]["serial"].as_u64())
        .max()
        .unwrap()
        + 1;
    let mut budget_keys = Vec::new();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    for index in 0..3 {
        budget_keys.push((key.key.clone(), index + 100));
        let entry = serde_json::json!({"at":"2026-10-28T00:00:00Z", "entry":{
            "type":"prepared", "serial":serial + u64::from(index), "unit_key":key.key,
            "piece_index":index + 100, "payload":"x".repeat(800_000), "anchor_id":0, "epoch":1
        }});
        writeln!(file, "{entry}").unwrap();
    }
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    let subset =
        delivery_evidence::local(&f.root, f.row.channel_id, &budget_keys[..2], deadline).unwrap();
    assert_eq!(subset.retained_payload_bytes, 1_600_000);
    assert!(subset.max_line_bytes < 1024 * 1024);
    assert!(delivery_evidence::local(&f.root, f.row.channel_id, &budget_keys, deadline).is_none());
    let mut large_key = key.key.clone();
    large_key.native_key = "x".repeat(64 * 1024 + 1);
    assert!(
        delivery_evidence::local(&f.root, f.row.channel_id, &[(large_key, 0)], deadline).is_none()
    );
    drop(file);
    std::fs::write(&path, &legacy).unwrap();

    let retry = serde_json::json!({"at":"2026-10-28T00:00:00Z", "entry":{
        "type":"prepared", "serial":serial, "unit_key":key.key, "piece_index":key.index,
        "payload":key.payload, "anchor_id":lines.iter().filter_map(|l| l["entry"]["msg_id"].as_u64()).max().unwrap(), "epoch":1
    }});
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
        "{retry}"
    )
    .unwrap();
    let local = fixture_local(&f).unwrap();
    assert_eq!(local.latest_piece(&key.key, key.index).unwrap().0, serial);
    assert!(
        local
            .latest_piece(&key.key, key.index)
            .unwrap()
            .1
            .outcome
            .is_none()
    );
    assert!(
        verify(
            None,
            &*f.port,
            &plan,
            0,
            Instant::now() + std::time::Duration::from_secs(1),
            Some(&local),
            &mut Verification::default(),
        )
        .await
        .is_none()
    );
}

#[cfg(test)]
#[tokio::test]
async fn i7441c3_streaming_reader_append_snapshot_and_replacement() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let f = Fixture::new(744391, ProviderKind::Claude, &["stable posted receipt"]).await;
    let path = f
        .root
        .join("o_store")
        .join(f.row.channel_id.to_string())
        .join("ledger.jsonl");
    let original = std::fs::read(&path).unwrap();
    let write_path = path.clone();
    delivery_evidence::AFTER_SNAPSHOT.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            std::fs::OpenOptions::new()
                .append(true)
                .open(write_path)
                .unwrap()
                .write_all(b"{partial")
                .unwrap();
        }))
    });
    assert!(
        fixture_local(&f).is_some(),
        "only the initial complete snapshot is read"
    );
    assert!(
        fixture_local(&f).is_none(),
        "the next snapshot refuses an incomplete append"
    );
    std::fs::write(&path, &original).unwrap();
    let write_path = path.clone();
    delivery_evidence::AFTER_SNAPSHOT.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            let replacement = write_path.with_extension("replacement");
            std::fs::write(&replacement, b"").unwrap();
            std::fs::rename(replacement, write_path).unwrap();
        }))
    });
    assert!(
        fixture_local(&f).is_none(),
        "path replacement must not keep old file candidates"
    );
}

#[cfg(test)]
#[tokio::test(flavor = "current_thread")]
async fn i7441r_oversized_or_malformed_source_records_fail_closed() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    for (index, extra) in [
        format!(
            "{}\n",
            json!({"type":"system","subtype":"metadata","padding":"x".repeat(2 * 1024 * 1024)})
        ),
        "{broken json}\n".into(),
    ]
    .into_iter()
    .enumerate()
    {
        let f = Fixture::continued_frame(744520 + index as u64, true, false).await;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&f.source.path)
            .unwrap()
            .write_all(extra.as_bytes())
            .unwrap();
        let plan = manifest::build_terminal(
            &f.root,
            manifest::Query {
                provider: &ProviderKind::Claude,
                channel: f.row.channel_id,
                path: &f.source.path,
                file: (f.source.dev, f.source.ino),
                range: (
                    f.row.turn_start_offset.unwrap(),
                    f.row.last_offset + extra.len() as u64,
                ),
            },
            Instant::now() + std::time::Duration::from_secs(1),
        );
        assert!(
            plan.is_none(),
            "invalid source record cannot prove delivery"
        );
    }
}

/// A body re-read proves only the bytes and file it began with: a truncate or a path swap mid-read
/// leaves no proof even when the records read so far composed the body.
#[cfg(test)]
#[test]
fn body_reread_rejects_a_file_changed_mid_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("turn.jsonl");
    let written = chrono::Utc::now().to_rfc3339();
    let answer = json!({"type":"assistant","uuid":"a","apiBlockIndex":0,"timestamp":written,
        "message":{"id":"a","role":"assistant","content":[{"type":"text","text":"[E2E:E1:OK]"}]}});
    let ended = json!({"type":"system","subtype":"turn_duration","timestamp":written});
    let records = format!("{answer}\n{ended}\n");
    let first = answer.to_string().len() as u64 + 1;
    for change in ["none", "truncate", "replace"] {
        for producer in [
            manifest::BodyProducer::Watcher,
            manifest::BodyProducer::Bridge,
        ] {
            std::fs::write(&path, &records).unwrap();
            let file = crate::services::tui_o::shadow::capture::file_identity(
                &std::fs::metadata(&path).unwrap(),
            );
            let (hook_path, replacement) = (path.clone(), records.clone());
            manifest::AFTER_BODY_RECORD.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || match change {
                    "truncate" => std::fs::File::options()
                        .write(true)
                        .open(&hook_path)
                        .unwrap()
                        .set_len(first)
                        .unwrap(),
                    "replace" => {
                        let other = hook_path.with_extension("swap");
                        std::fs::write(&other, &replacement).unwrap();
                        std::fs::rename(&other, &hook_path).unwrap();
                    }
                    _ => {}
                }));
            });
            let read = manifest::body_written(
                manifest::Query {
                    provider: &ProviderKind::Claude,
                    channel: 1,
                    path: &path,
                    file,
                    range: (0, records.len() as u64),
                },
                "[E2E:E1:OK]",
                producer,
                Instant::now() + std::time::Duration::from_secs(1),
            );
            manifest::AFTER_BODY_RECORD.with(|hook| hook.borrow_mut().take());
            assert_eq!(read.is_some(), change == "none", "{change} {producer:?}");
        }
    }
}

/// A reboot renumbers the transcript volume's dev while the writer keeps the source it stored, so
/// the terminal manifest finds that source by path and inode; a file replaced at the path is not it.
#[cfg(unix)]
#[cfg(test)]
#[tokio::test(flavor = "current_thread")]
async fn renumbered_source_keeps_its_terminal_manifest_but_a_replacement_does_not() {
    use crate::services::tui_o::shadow::capture::{file_identity, renumber};
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let f = Fixture::new(744_800, ProviderKind::Claude, &["renumbered answer"]).await;
    let live = || file_identity(&std::fs::metadata(&f.source.path).unwrap());
    let query = |file| manifest::Query {
        provider: &ProviderKind::Claude,
        channel: f.row.channel_id,
        path: &f.source.path,
        file,
        range: (f.row.turn_start_offset.unwrap(), f.row.last_offset),
    };
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    let _reboot = renumber::shift(&f.source.path, 1 << 40);
    let renumbered = live();
    assert_eq!(renumbered, (f.source.dev ^ (1 << 40), f.source.ino));
    let cursor =
        delivery_evidence::source(&f.root, f.row.channel_id, &f.source.path, renumbered).unwrap();
    assert_eq!(cursor.source, f.source);
    let plan = manifest::build_terminal(&f.root, query(renumbered), deadline).unwrap();
    assert_eq!((plan.source, plan.body), (f.source.clone(), f.body.clone()));

    let _old_inode = std::fs::File::open(&f.source.path).unwrap();
    let staged = f.source.path.with_extension("replacement");
    std::fs::copy(&f.source.path, &staged).unwrap();
    std::fs::rename(&staged, &f.source.path).unwrap();
    let replaced = live();
    assert_ne!(replaced.1, f.source.ino);
    assert!(
        delivery_evidence::source(&f.root, f.row.channel_id, &f.source.path, replaced).is_none()
    );
    assert!(manifest::build_terminal(&f.root, query(replaced), deadline).is_none());
}

/// Like the writer, the observer never guesses between two stored variants of one file, even when
/// the live stat matches one of them exactly; the same stored source listed twice is still found.
#[cfg(unix)]
#[cfg(test)]
#[tokio::test(flavor = "current_thread")]
async fn stored_variants_of_one_file_find_no_source_but_a_repeated_source_does() {
    use crate::services::tui_o::shadow::capture::{file_identity, renumber};
    use crate::services::tui_o::store::rotation::{Boundary, Rotation, SourceLink};
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    for (channel, linked_dev) in [(744_801, Some(1 << 41)), (744_802, None)] {
        let f = Fixture::new(channel, ProviderKind::Claude, &["linked answer"]).await;
        let linked = SourceId {
            dev: linked_dev.map_or(f.source.dev, |shift| f.source.dev ^ shift),
            ..f.source.clone()
        };
        let boundary = f
            .root
            .join("o_store")
            .join(channel.to_string())
            .join("boundary");
        assert!(!boundary.exists());
        let link = SourceLink {
            source: linked.clone(),
            seq: 1,
            parent: None,
            committed_at: chrono::Utc::now(),
            boundary: Boundary::Owed { from: 0 },
            hot_candidate: None,
        };
        let mut rotation = Rotation::default();
        rotation.links.insert(
            crate::services::tui_o::store::spool::source_key(&linked),
            link,
        );
        std::fs::write(&boundary, serde_json::to_vec(&rotation).unwrap()).unwrap();
        let source = |file| delivery_evidence::source(&f.root, channel, &f.source.path, file);
        let exact = file_identity(&std::fs::metadata(&f.source.path).unwrap());
        assert_eq!(exact, (f.source.dev, f.source.ino));
        let _reboot = renumber::shift(&f.source.path, 1 << 40);
        let renumbered = file_identity(&std::fs::metadata(&f.source.path).unwrap());
        assert_eq!(renumbered, (f.source.dev ^ (1 << 40), f.source.ino));
        for live in [exact, renumbered] {
            let found = source(live).map(|cursor| cursor.source);
            if linked_dev.is_some() {
                assert_eq!(found, None, "two stored variants, live {live:?}");
            } else {
                assert_eq!(
                    found,
                    Some(f.source.clone()),
                    "repeated source, live {live:?}"
                );
            }
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn i7441d5_durable_post_confirmation_rejects_foreign_or_changed_identity() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    for (case, field) in [
        "exact",
        "legacy",
        "version",
        "serial",
        "unit_key",
        "piece_index",
        "msg_id",
        "bot_id",
        "payload_sha256",
    ]
    .into_iter()
    .enumerate()
    {
        let f =
            Fixture::confirmed_with_prefix(744500 + case as u64, &["exact body"], 0, false).await;
        let plan = f.plan();
        let piece = &plan.pieces[0];
        let ledger = f
            .root
            .join("o_store")
            .join(f.row.channel_id.to_string())
            .join("ledger.jsonl");
        let raw = std::fs::read_to_string(&ledger).unwrap();
        let changed: String = raw
            .lines()
            .map(|line| {
                let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
                let entry = &mut value["entry"];
                if entry["type"] == "posted" {
                    assert!(
                        entry["confirmation"].is_object(),
                        "actual writer must record its exact response"
                    );
                    match field {
                        "exact" => {}
                        "legacy" => {
                            entry.as_object_mut().unwrap().remove("confirmation");
                        }
                        "unit_key" => {
                            entry["confirmation"]["unit_key"]["native_key"] =
                                json!("different-turn")
                        }
                        "payload_sha256" => entry["confirmation"][field] = json!("0".repeat(64)),
                        "version" => entry["confirmation"][field] = json!(2),
                        _ => entry["confirmation"][field] = json!(999),
                    }
                }
                format!("{value}\n")
            })
            .collect();
        std::fs::write(&ledger, changed).unwrap();
        let observed = delivery_evidence::local(
            &f.root,
            f.row.channel_id,
            &[(piece.key.clone(), piece.index)],
            Instant::now() + std::time::Duration::from_secs(1),
        )
        .unwrap_or_else(|| panic!("snapshot for confirmation field {field}"));
        let id = observed.confirmed_post(&piece.key, piece.index, 42);
        assert_eq!(id.is_some(), field == "exact", "confirmation field {field}");
        let mut other_turn = piece.key.clone();
        other_turn.native_key.push_str("-other-turn");
        assert!(
            observed
                .confirmed_post(&other_turn, piece.index, 42)
                .is_none()
        );
    }
}

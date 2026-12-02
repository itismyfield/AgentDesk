use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::Ordering;

use poise::serenity_prelude as serenity;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Duration;

pub(crate) use crate::services::discord::krx_tui_o_test_host::repost_probe_support::{
    CHANNEL, Fake, absent_evidence, known, message,
};
use crate::services::discord::outbound::o_writer_io::GatewayPort;
use crate::services::tui_o::repost::identity::{marker, payload_sha256};
use crate::services::tui_o::repost::io::RepostHttp;
use crate::services::tui_o::repost::io::probe::evidence::{EvidenceScope, RunScope};
use crate::services::tui_o::repost::io::probe::matcher::{
    Attribution, AttributionSnapshot, ObservedMessage, RecoveryKind, match_observations,
};
use crate::services::tui_o::repost::io::probe::*;
use crate::services::tui_o::repost::o_piece_attempts::{AttemptKind, AttemptResult, AttemptRow};
use crate::services::tui_o::repost::o_piece_delivery::{
    AdmittedBy, DeliveryRow, PieceKey, ReceiptMethod,
};
use crate::services::tui_o::repost::send::{RepostEnvelope, RepostIds};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};
use crate::services::tui_o::writer::{DiscordPort, PostOutcome, SeenMessage, confirm};
use std::future::Future;
use tokio::time::Instant;

pub(crate) const BOT: u64 = 42;
const OTHER: u64 = 77;
const ANCHOR: u64 = 100;
const PAYLOAD: &str = "조각 본문 ```code```";

pub(crate) fn key(native_key: &str) -> PieceKey {
    let unit = UnitKey {
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        native_key: native_key.into(),
        kind: UnitKind::Body,
    };
    PieceKey::new(unit, 0).unwrap()
}

fn row(revision: i64) -> DeliveryRow {
    DeliveryRow {
        key: key("f4"),
        payload: PAYLOAD.into(),
        payload_sha256: payload_sha256(PAYLOAD),
        identity_version: 1,
        split_version: 1,
        original_anchor: ANCHOR,
        sender_id: BOT,
        admitted_by: AdmittedBy::Uncertain,
        origin_serial: 3,
        origin_node: "node-a".into(),
        failure: None,
        conflict_sha256: None,
        revision,
    }
}

fn spent(slots: &[(u8, Option<AttemptResult>)]) -> Vec<AttemptRow> {
    let kind = |slot| match slot {
        0 => AttemptKind::Original,
        _ => AttemptKind::AutoReconfirm,
    };
    let rows = slots.iter().map(|(slot, result)| AttemptRow {
        slot: *slot,
        kind: kind(*slot),
        result: *result,
    });
    rows.collect()
}

pub(crate) fn run(name: &str) -> RunScope {
    RunScope {
        holder: "node-a".into(),
        run: name.into(),
        credentials: "creds".into(),
        evidence_generation: 1,
    }
}

pub(crate) fn scope(slots: &[u8]) -> EvidenceScope {
    let settled: Vec<_> = slots
        .iter()
        .map(|slot| (*slot, Some(AttemptResult::Uncertain)))
        .collect();
    EvidenceScope::of(&row(3), &spent(&settled), &run("run-1")).unwrap()
}

/// `count` messages of another author above the anchor, ids from `first` up.
fn filler(first: u64, count: u64) -> Vec<ObservedMessage> {
    (first..first + count)
        .map(|id| message(id, OTHER, "chatter"))
        .collect()
}

/// A mock Discord serving one channel's messages to GETs; records method and path.
struct Discord {
    base: String,
    seen: Arc<StdMutex<Vec<(String, String)>>>,
}

impl Discord {
    async fn start(messages: Vec<Value>, stall: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen: Arc<StdMutex<Vec<(String, String)>>> = Arc::default();
        let log = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let Some((method, path)) = read_head(&mut socket).await else {
                    continue;
                };
                log.lock().unwrap().push((method, path.clone()));
                if stall {
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        drop(socket);
                    });
                    continue;
                }
                let (status, body) = answer(&messages, &path);
                let raw = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(raw.as_bytes()).await;
            }
        });
        Self { base, seen }
    }

    fn port(&self) -> RepostHttp {
        let http = Arc::new(serenity::Http::new("test-token"));
        RepostHttp::at(http, self.base.clone()).unwrap()
    }

    /// Asserts every probe request was a GET and returns how many there were. Only this
    /// channel's routes count: a reused loopback port also receives other tests' requests.
    fn gets(&self) -> usize {
        let route = format!("/channels/{CHANNEL}/");
        let seen = self.seen.lock().unwrap();
        let probe: Vec<_> = seen
            .iter()
            .filter(|(_, path)| path.contains(&route))
            .collect();
        let posts = probe.iter().filter(|(method, _)| method != "GET").count();
        assert_eq!(posts, 0, "a probe never POSTs: {seen:?}");
        probe.len()
    }
}

async fn read_head(socket: &mut TcpStream) -> Option<(String, String)> {
    let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = socket.read(&mut chunk).await.ok().filter(|n| *n > 0)?;
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buf).into_owned();
    let mut words = head.split_whitespace();
    Some((words.next()?.to_owned(), words.next()?.to_owned()))
}

fn answer(messages: &[Value], path: &str) -> (&'static str, String) {
    let id = |m: &Value| m["id"].as_str().unwrap().parse::<u64>().unwrap();
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    if let Some(single) = route.rsplit_once("/messages/").map(|(_, id)| id) {
        let found = messages.iter().find(|m| m["id"] == json!(single));
        return found.map_or(("404 Not Found", "{}".into()), |m| {
            ("200 OK", m.to_string())
        });
    }
    let param = |name: &str| {
        let prefix = format!("{name}=");
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(prefix.as_str())?.parse::<u64>().ok())
    };
    let mut page: Vec<&Value> = messages
        .iter()
        .filter(|m| param("before").is_none_or(|before| id(m) < before))
        .collect();
    page.sort_by_key(|m| std::cmp::Reverse(id(m)));
    page.truncate(param("limit").unwrap_or(50) as usize);
    ("200 OK", json!(page).to_string())
}

fn wire(id: u64, author: u64, content: &str, footer: Option<&str>, nonce: Option<&str>) -> Value {
    let embeds = footer.map_or_else(|| json!([]), |text| json!([{"footer": {"text": text}}]));
    json!({
        "id": id.to_string(), "channel_id": CHANNEL.to_string(), "author": {"id": author.to_string()},
        "content": content, "embeds": embeds, "nonce": nonce,
    })
}

/// One first pass through the real adapter, the previous send settled long ago.
async fn first_pass(discord: &Discord, mut scope: EvidenceScope) -> (Progress, Attribution) {
    let port = discord.port();
    scope.run.credentials = port.credentials();
    let run = scope.run.clone();
    let settled = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
    let mut session = ProbeSession::new(scope, vec![900], settled);
    let progress = session.advance(&port, &run, &known()).await;
    (progress, session.attribution().clone())
}

/// Answers like the legacy writer's gateway: empty history, a read by id through the adapter.
struct Legacy(GatewayPort);

impl DiscordPort for Legacy {
    fn bot_id(&self) -> u64 {
        BOT
    }

    fn post(&self, _: u64, _: String) -> impl Future<Output = PostOutcome> + Send + 'static {
        std::future::pending()
    }

    async fn history_after(&self, _: u64, _: u64) -> Result<Vec<SeenMessage>, String> {
        Ok(Vec::new())
    }

    fn message(
        &self,
        channel: u64,
        id: u64,
    ) -> impl Future<Output = Result<Option<SeenMessage>, String>> + Send {
        self.0.message(channel, id)
    }
}

#[tokio::test(start_paused = true)]
async fn legacy_confirmation_without_a_known_post_remains_unresolved() {
    let gateway = GatewayPort::new(Arc::new(serenity::Http::new("test-token")), BOT);
    let legacy = Legacy(gateway);
    // Without a known post to read back, an empty history proves nothing.
    let verdict = confirm::settle(&legacy, CHANNEL, ANCHOR, PAYLOAD, false, &[]).await;
    assert!(
        matches!(verdict, confirm::Verdict::Unresolved(_)),
        "{verdict:?}"
    );
}

fn receipts(of: &[(u64, PieceKey)]) -> AttributionSnapshot {
    AttributionSnapshot::Known {
        receipts: of.iter().cloned().collect(),
        same_payload: Vec::new(),
    }
}

/// Advances `session` with `snapshot` every 30 s, `times` times; returns every result.
async fn drive(
    session: &mut ProbeSession,
    reader: &Fake,
    snapshot: &AttributionSnapshot,
    times: usize,
) -> Vec<Progress> {
    let mut outcomes = Vec::new();
    for _ in 0..times {
        tokio::time::advance(Duration::from_secs(30)).await;
        outcomes.push(session.advance(reader, &run("run-1"), snapshot).await);
    }
    outcomes
}

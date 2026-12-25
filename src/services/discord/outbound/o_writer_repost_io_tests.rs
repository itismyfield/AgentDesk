use std::sync::Mutex as StdMutex;
use std::time::Instant;

use serde_json::{Value, json};

pub(crate) use super::repost_io_support::{CHANNEL, Mock, Reply, reply};
use crate::services::tui_o::repost::io::*;
use crate::services::tui_o::repost::send::{DispatchReport, RepostIds, send_within};
use crate::services::tui_o::repost::send::{RepostEnvelope, WireOutcome};
use poise::serenity_prelude as serenity;
use serenity::ChannelId;
use serenity::http::Route;
use std::sync::Arc;
use std::time::Duration;

const MARKER: &str = "o:63250101:claude:msg_01:body:0";

/// Outcome kind, wire, counted and throttled.
type Summary = (&'static str, u32, u32, u32);

fn created_with(footer: Option<&str>, headers: &[(&str, &str)]) -> Reply {
    let embeds = footer.map_or_else(|| json!([]), |text| json!([{"footer": {"text": text}}]));
    let body = json!({"id": "9001", "author": {"id": "42"}, "content": "x", "embeds": embeds});
    reply("200 OK", headers, &body.to_string())
}

fn created(footer: Option<&str>) -> Reply {
    created_with(footer, &[])
}

pub(crate) fn route_429(retry_after: &str) -> Reply {
    reply(
        "429 Too Many Requests",
        &[
            ("retry-after", retry_after),
            ("x-ratelimit-limit", "5"),
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset-after", retry_after),
        ],
        r#"{"message":"You are being rate limited.","retry_after":0.01,"global":false}"#,
    )
}

fn envelope() -> RepostEnvelope {
    let ids = RepostIds::for_piece(MARKER).unwrap();
    RepostEnvelope::additional_for_test(CHANNEL, "본문 ```code```".into(), ids)
}

pub(crate) fn always() -> Arc<dyn Fn() -> bool + Send + Sync> {
    Arc::new(|| true)
}

pub(crate) async fn dispatch(
    port: &RepostHttp,
    live: Arc<dyn Fn() -> bool + Send + Sync>,
) -> DispatchReport {
    send_within(port, &envelope(), live, Duration::from_secs(10)).await
}

/// A replying re-post sends the reference on the same request, keeping its nonce, and a deleted
/// anchor does not fail the post.
#[tokio::test]
async fn repost_reply_travels_as_the_message_reference() {
    let mock = Mock::start(vec![created(Some(MARKER))]).await;
    let mut envelope = envelope();
    envelope.set_reply_to_for_test(Some(4242));
    let report = send_within(&mock.port(), &envelope, always(), Duration::from_secs(5)).await;
    assert_eq!((report.wire, report.counted), (1, 1));
    let requests = mock.requests();
    let body: Value = serde_json::from_slice(&requests[0].1).unwrap();
    assert_eq!(body["message_reference"]["message_id"], json!("4242"));
    assert_eq!(
        body["message_reference"]["fail_if_not_exists"],
        json!(false)
    );
    let ids = RepostIds::for_piece(MARKER).unwrap();
    assert_eq!(body["nonce"], json!(ids.nonce()));
}

fn summary(report: &DispatchReport) -> Summary {
    let kind = match &report.outcome {
        WireOutcome::Created(_) => "created",
        WireOutcome::Refused(_) => "refused",
        WireOutcome::Throttled(_) => "throttled",
        WireOutcome::Uncertain(_) => "uncertain",
        WireOutcome::Withheld(_) => "withheld",
        WireOutcome::Unsent(_) => "unsent",
        WireOutcome::TimedOut => "timed_out",
    };
    (kind, report.wire, report.counted, report.throttled)
}

#[tokio::test]
async fn bounded_create_counts_one_post_and_sends_again_only_after_a_confirmed_429() {
    let messages = format!("/api/v10/channels/{CHANNEL}/messages");
    let moved = [("location", "/api/v10/channels/63250101/moved")];
    let global_429 = reply(
        "429 Too Many Requests",
        &[("x-ratelimit-global", "true"), ("retry-after", "0.01")],
        r#"{"global":true}"#,
    );
    let bad_header = [("x-ratelimit-limit", "not-a-number")];
    let global_header = [("x-ratelimit-global", "true"), ("retry-after", "0.01")];
    let cases: Vec<(&str, Vec<Reply>, Summary)> = vec![
        (
            "route 429 twice then 200",
            vec![route_429("0.01"), route_429("0.01"), created(None)],
            ("created", 3, 1, 2),
        ),
        (
            "global 429 then 200",
            vec![global_429, created(None)],
            ("created", 2, 1, 1),
        ),
        (
            "200 with a malformed rate header",
            vec![created_with(None, &bad_header)],
            ("created", 1, 1, 0),
        ),
        (
            "403 with a malformed rate header",
            vec![reply("403 Forbidden", &bad_header, "{}")],
            ("refused", 1, 1, 0),
        ),
        (
            "500 with a malformed rate header",
            vec![reply("500 Internal Server Error", &bad_header, "{}")],
            ("uncertain", 1, 1, 0),
        ),
        (
            "200 carrying the global header",
            vec![created_with(None, &global_header)],
            ("created", 1, 1, 0),
        ),
        (
            "307 redirect",
            vec![reply("307 Temporary Redirect", &moved, ""), created(None)],
            ("uncertain", 1, 1, 0),
        ),
        (
            "308 redirect",
            vec![reply("308 Permanent Redirect", &moved, ""), created(None)],
            ("uncertain", 1, 1, 0),
        ),
        (
            "connection dropped",
            vec![Reply::Drop],
            ("uncertain", 1, 1, 0),
        ),
        (
            "200 with a negative reset-after",
            vec![created_with(None, &[("x-ratelimit-reset-after", "-1")])],
            ("created", 1, 1, 0),
        ),
        (
            "429 with a negative retry time",
            vec![reply(
                "429 Too Many Requests",
                &[("retry-after", "-1")],
                "{}",
            )],
            ("throttled", 1, 0, 1),
        ),
        (
            "429 without a retry time",
            vec![reply("429 Too Many Requests", &[], "{}")],
            ("throttled", 1, 0, 1),
        ),
    ];
    for (name, replies, expected) in cases {
        let mock = Mock::start(replies).await;
        let report = dispatch(&mock.port(), always()).await;
        assert_eq!(summary(&report), expected, "{name}: {report:?}");
        let requests = mock.requests();
        assert_eq!(requests.len() as u32, report.wire, "{name}: wire count");
        assert!(requests.iter().all(|(path, _)| *path == messages), "{name}");
        assert!(report.counted <= 1, "{name}");
    }
}

#[tokio::test]
async fn bounded_create_shares_the_gateway_route_bucket_and_refuses_a_lone_limiter() {
    let headers = [
        ("x-ratelimit-limit", "5"),
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset-after", "30"),
    ];
    let body = json!({"id": "9001", "author": {"id": "42"}, "content": "x"});
    let mock = Mock::start(vec![reply("200 OK", &headers, &body.to_string())]).await;
    let http = Arc::new(serenity::Http::new("test-token"));
    let port = RepostHttp::at(Arc::clone(&http), mock.base.clone()).unwrap();
    assert_eq!(
        summary(&dispatch(&port, always()).await),
        ("created", 1, 1, 0)
    );

    let routes = http.ratelimiter.as_ref().unwrap().routes();
    let channel_id = ChannelId::new(CHANNEL);
    let bucket = Route::ChannelMessages { channel_id }.ratelimiting_bucket();
    let bucket = Arc::clone(routes.read().await.get(&bucket).expect("the shared bucket"));
    let bucket = bucket.lock().await;
    assert_eq!((bucket.limit(), bucket.remaining()), (5, 0));
    assert!(
        bucket.reset().is_some(),
        "Legacy now pre-waits on this route"
    );

    let lone = serenity::HttpBuilder::new("test-token")
        .ratelimiter_disabled(true)
        .build();
    assert_eq!(
        RepostHttp::new(Arc::new(lone)).err(),
        Some(Unsupported::NoRatelimiter)
    );
    let proxied = serenity::HttpBuilder::new("test-token")
        .proxy("http://127.0.0.1:9")
        .build();
    assert_eq!(
        RepostHttp::new(Arc::new(proxied)).err(),
        Some(Unsupported::Proxy)
    );
    assert!(RepostHttp::new(Arc::new(serenity::Http::new("test-token"))).is_ok());
}

#[tokio::test]
async fn repost_body_respects_agent_preview_policy_and_card_does_not() {
    use crate::services::discord::outbound::o_writer_io::GatewayPort;
    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let channel = 91427103;
    let mut config = crate::config::Config::default();
    config.agents.push(
        serde_yaml::from_str(&format!(
            "id: previews\nname: Previews\nlink_previews: true\nchannels:\n  claude: '{channel}'"
        ))
        .unwrap(),
    );
    crate::config_live_reload::install(config);

    let mock = Mock::start(vec![created(Some(MARKER)), created(Some(MARKER))]).await;
    let port = GatewayPort::new(Arc::new(serenity::Http::new("fixture-token")), 42)
        .with_repost_base(mock.base.clone())
        .repost_http()
        .unwrap();
    let ids = RepostIds::for_piece(MARKER).unwrap();
    let mut envelope =
        RepostEnvelope::additional_for_test(channel, "https://example.org/".into(), ids);
    for body in [true, false] {
        envelope.set_body_for_test(body);
        let report = send_within(&port, &envelope, always(), Duration::from_secs(5)).await;
        assert!(matches!(report.outcome, WireOutcome::Created(_)));
    }
    let flags: Vec<_> = mock
        .requests()
        .iter()
        .map(|(_, payload)| {
            let body: Value = serde_json::from_slice(payload).unwrap();
            body["flags"].as_u64().unwrap()
        })
        .collect();
    assert_eq!(flags, [0, 4]);
}

#[tokio::test]
async fn repost_sends_keep_one_nonce_and_marker_outside_the_content() {
    let ids = RepostIds::for_piece(MARKER).unwrap();
    assert_eq!(ids.nonce().len(), 25);
    assert_eq!(RepostIds::for_piece(MARKER), Some(ids.clone()));
    for unusable in [String::new(), " ".into(), "x".repeat(2048)] {
        assert_eq!(
            RepostIds::for_piece(&unusable),
            None,
            "no marker, no re-post"
        );
    }

    let content = "https://example.org/ 첫 줄 😀\n```rust\nfn main() {}\n```".to_owned();
    let footer = format!("재확인 후 추가 전달 {MARKER}");
    let built =
        serde_json::to_value(envelope().message(serenity::MessageFlags::SUPPRESS_EMBEDS)).unwrap();
    let seen = json!({"id":"9001", "channel_id": CHANNEL.to_string(), "author":{"id":"42"},
        "content":content, "components":built["components"]});
    let mock = Mock::start(vec![
        reply("200 OK", &[], &seen.to_string()),
        created(Some(&footer)),
        created(None),
        created(None),
    ])
    .await;
    let port = mock.port();
    let additional = RepostEnvelope::additional_for_test(CHANNEL, content.clone(), ids.clone());
    let original = RepostEnvelope::original_for_test(CHANNEL, content.clone(), ids.clone());
    let mut created_messages = Vec::new();
    for envelope in [&additional, &additional, &original] {
        let report = send_within(&port, envelope, always(), Duration::from_secs(10)).await;
        let WireOutcome::Created(message) = report.outcome else {
            panic!("{report:?}");
        };
        created_messages.push(message);
    }
    let legacy = serenity::HttpBuilder::new("test-token")
        .proxy(mock.base.clone())
        .ratelimiter_disabled(true)
        .build();
    let legacy_message = crate::services::discord::http::text_message(None)
        .content(content.clone())
        .allowed_mentions(crate::services::message_outbox::mentions::relay_allowed_mentions());
    // The mock's reply is not a full Message, so only the request it recorded matters here.
    let _ = ChannelId::new(CHANNEL)
        .send_message(&legacy, legacy_message)
        .await;

    let bodies: Vec<Vec<u8>> = mock.requests().into_iter().map(|(_, body)| body).collect();
    assert_eq!(bodies.len(), 4);
    assert_eq!(
        bodies[0], bodies[1],
        "both re-post slots send the same bytes"
    );
    let repost: Value = serde_json::from_slice(&bodies[0]).unwrap();
    assert_eq!(
        repost["content"],
        json!(content),
        "content travels unchanged"
    );
    assert_eq!(repost["nonce"], json!(ids.nonce()));
    assert_eq!(repost["enforce_nonce"], json!(true));
    assert_eq!(repost["flags"], 4);
    assert_eq!(repost["embeds"], json!([]));
    assert_eq!(repost["components"][0]["components"][0]["disabled"], true);
    assert!(additional.carries_marker_for_test(&created_messages[1]));

    // The first post is Legacy's body plus the nonce, nothing else.
    let mut expected: Value = serde_json::from_slice(&bodies[3]).unwrap();
    expected["nonce"] = json!(ids.nonce());
    expected["enforce_nonce"] = json!(true);
    assert_eq!(
        serde_json::from_slice::<Value>(&bodies[2]).unwrap(),
        expected
    );

    assert!(additional.carries_marker_for_test(&created_messages[0]));
    assert!(!additional.carries_marker_for_test(&created_messages[2]));
    assert!(original.carries_marker_for_test(&created_messages[2]));
}

#[tokio::test]
async fn repost_history_trusts_only_an_intact_piece_button() {
    use crate::services::tui_o::repost::identity::{
        IDENTITY_VERSION, SPLIT_VERSION, marker, payload_sha256,
    };
    use crate::services::tui_o::repost::io::probe::{
        ProbeRead,
        evidence::{EvidenceScope, RunScope},
        matcher::{Attribution, AttributionSnapshot, RecoveryKind, match_observations},
    };
    use crate::services::tui_o::repost::o_piece_delivery::{AdmittedBy, DeliveryRow, PieceKey};
    use crate::services::tui_o::repost::send::REPOST_NOTE;
    use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};

    let piece = |native_key: String| {
        PieceKey::new(
            UnitKey {
                channel_id: CHANNEL,
                provider: ShadowProvider::Claude,
                kind: UnitKind::Body,
                native_key,
            },
            0,
        )
        .unwrap()
    };
    let budget = 2048 - REPOST_NOTE.chars().count() - marker(&piece("x".into())).chars().count();
    let key = piece("🦦".repeat(budget));
    let marker = marker(&key);
    let ids = RepostIds::for_piece(&marker).unwrap();
    assert!(RepostIds::for_piece(&format!("{marker}x")).is_none());
    let content = "https://example.org/article";
    let message = RepostEnvelope::additional_for_test(CHANNEL, content.into(), ids.clone())
        .message(serenity::MessageFlags::SUPPRESS_EMBEDS);
    let wire = serde_json::to_value(message).unwrap();
    let rows = &wire["components"];
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["components"][0]["type"], 2);
    let other = RepostIds::for_piece("another piece").unwrap();
    let own_id = rows[0]["components"][0]["custom_id"].as_str().unwrap();
    let other_id = own_id.replace(ids.nonce(), other.nonce());
    let mut page = Vec::new();
    for (content, custom_id, nonce) in [
        (content, own_id, Some(ids.nonce())),
        (content, own_id, None),
        (content, &own_id[..own_id.len() - 1], Some(ids.nonce())),
        (content, "", Some(ids.nonce())),
        (content, other_id.as_str(), Some(ids.nonce())),
        (content, own_id, Some("wrong-returned-nonce")),
        ("another answer", other_id.as_str(), None),
    ] {
        let mut rows = rows.clone();
        rows[0]["components"][0]["custom_id"] = json!(custom_id);
        page.push(
            json!({"id":(9001 + page.len()).to_string(),"channel_id":CHANNEL.to_string(),
            "author":{"id":"42"},"content":content,"nonce":nonce,"components":rows}),
        );
    }
    let mock = Mock::start(vec![reply("200 OK", &[], &json!(page).to_string())]).await;
    let seen = ProbeRead::history(&mock.port(), CHANNEL, None, 10)
        .await
        .unwrap();
    let run = RunScope {
        holder: "holder".into(),
        run: "run".into(),
        credentials: "cred".into(),
        evidence_generation: 1,
    };
    let row = DeliveryRow {
        key,
        payload: content.into(),
        payload_sha256: payload_sha256(content),
        identity_version: IDENTITY_VERSION,
        split_version: SPLIT_VERSION,
        original_anchor: 9,
        sender_id: 42,
        admitted_by: AdmittedBy::Uncertain,
        origin_serial: 3,
        origin_node: run.holder.clone(),
        failure: None,
        conflict_sha256: None,
        revision: 3,
    };
    let scope = EvidenceScope::of(&row, &[], &run).unwrap();
    let known = AttributionSnapshot::Known {
        receipts: Default::default(),
        same_payload: vec![],
    };
    let mut result = Attribution::default();
    match_observations(&scope, &known, &seen, &mut result);
    assert_eq!(
        result.found.keys().copied().collect::<Vec<_>>(),
        [9001, 9002]
    );
    for receipt in result.found.values() {
        assert_eq!(receipt.recovery, RecoveryKind::Reposted);
        assert_eq!(receipt.observed_marker.as_deref(), Some(marker.as_str()));
    }
    assert_eq!(
        result.damaged.into_iter().collect::<Vec<_>>(),
        (9003..=9006).collect::<Vec<_>>()
    );
    assert!(result.unreadable.is_empty());
}

/// A success whose rate header is finite but far too large for the bucket's clock stays a
/// success with one POST: it never reaches the hook, is never reclassified and never sent again.
#[tokio::test]
async fn f6_hookable_overflow_on_success_never_reclassifies_or_reposts() {
    for huge in ["1e19", "18446744073709551615", "9e15"] {
        let headers = [
            ("x-ratelimit-limit", "5"),
            ("x-ratelimit-remaining", "4"),
            ("x-ratelimit-reset-after", huge),
            ("retry-after", huge),
        ];
        let mock = Mock::start(vec![created_with(Some(MARKER), &headers)]).await;
        let report = dispatch(&mock.port(), always()).await;
        assert_eq!(summary(&report), ("created", 1, 1, 0), "{huge}");
        assert_eq!(mock.requests().len(), 1, "{huge}");
    }
}

/// The writer settling a POST whose reply was lost, through Serenity's client to loopback.
#[cfg(unix)]
mod settle_over_http {
    use chrono::Utc;

    use super::*;
    use crate::services::discord::outbound::o_writer_io::GatewayPort;
    use crate::services::tui_o::ownership::OwnershipGate;
    use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};
    use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome};
    use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};
    use crate::services::tui_o::writer::confirm::{LAST_LOOK, READ_TIMEOUT};
    use crate::services::tui_o::writer::deliver::{ChannelWriter, Step};
    use crate::services::tui_o::writer::pieces::{Derived, PieceWork};
    use crate::services::tui_o::writer::{
        AlarmSink, DeliveryLease, DiscordPort, PostOutcome, SeenMessage, WriterAlarm,
    };
    use tokio::sync::Notify;

    pub(super) const BOT: u64 = 42;
    pub(super) const OTHER: u64 = 77;
    pub(super) const PAYLOAD: &str = "transcript unit";

    pub(super) struct Lease;

    impl DeliveryLease for Lease {
        type Held = ();

        fn try_acquire(&self, _: u64, _: u64) -> Option<()> {
            Some(())
        }
    }

    #[derive(Clone, Default)]
    pub(super) struct Alarms(Arc<StdMutex<Vec<WriterAlarm>>>);

    impl AlarmSink for Alarms {
        fn raise(&self, _: u64, alarm: WriterAlarm) {
            self.0.lock().unwrap().push(alarm);
        }
    }

    /// A message as Discord returns it, complete enough for Serenity to decode.
    pub(super) fn message(channel: u64, id: u64, author: u64, content: &str) -> Value {
        json!({
            "id": id.to_string(), "channel_id": channel.to_string(), "content": content,
            "author": {"id": author.to_string(), "username": "bot", "discriminator": "0",
                "global_name": null, "avatar": null, "bot": true},
            "timestamp": "2026-10-15T00:00:00.000000+00:00", "edited_timestamp": null,
            "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
            "attachments": [], "embeds": [], "pinned": false, "type": 0, "flags": 0
        })
    }

    pub(super) fn ok(body: Value) -> Reply {
        reply("200 OK", &[], &body.to_string())
    }

    pub(super) fn status(line: &str) -> Reply {
        reply(line, &[], r#"{"message":"refused","code":0}"#)
    }

    pub(super) fn unit(channel: u64, native: u64) -> UnitKey {
        UnitKey {
            channel_id: channel,
            provider: ShadowProvider::Claude,
            native_key: format!("msg_{native}"),
            kind: UnitKind::Body,
        }
    }

    #[derive(Debug, PartialEq)]
    enum Expect {
        NotFound,
        Unresolved(&'static str),
    }

    struct Row {
        name: &'static str,
        /// Ids the ledger already records as this bot's posts, oldest first.
        posted: Vec<u64>,
        /// Replies after the lost POST's, in request order.
        replies: Vec<Reply>,
        expect: Expect,
        /// History pages and reads by id the settlement made.
        lists: usize,
        proofs: Vec<u64>,
    }

    struct Settled {
        outcome: Option<PieceOutcome>,
        alarms: Vec<WriterAlarm>,
        requests: Vec<(String, Vec<u8>)>,
        elapsed: Duration,
    }

    /// Keep Tokio from jumping to a read deadline while loopback HTTP is making progress.
    struct RunningClock(bool);

    impl RunningClock {
        fn resume() -> Self {
            tokio::time::resume();
            Self(true)
        }

        fn pause(&mut self) {
            if std::mem::take(&mut self.0) {
                tokio::time::pause();
            }
        }
    }

    impl Drop for RunningClock {
        fn drop(&mut self) {
            self.pause();
        }
    }

    struct SettlementPort {
        gateway: GatewayPort,
        stalled: Arc<Notify>,
    }

    impl DiscordPort for SettlementPort {
        fn bot_id(&self) -> u64 {
            self.gateway.bot_id()
        }

        fn post(
            &self,
            channel: u64,
            content: String,
        ) -> impl Future<Output = PostOutcome> + Send + 'static {
            let request = self.gateway.post(channel, content);
            async move {
                let _clock = RunningClock::resume();
                request.await
            }
        }

        async fn history_after(
            &self,
            channel: u64,
            after: u64,
        ) -> Result<Vec<SeenMessage>, String> {
            let mut clock = RunningClock::resume();
            let request = self.gateway.history_after(channel, after);
            tokio::pin!(request);
            tokio::select! {
                reply = &mut request => reply,
                () = self.stalled.notified() => {
                    // The server has consumed the request and will never answer it.
                    clock.pause();
                    request.await
                }
            }
        }

        async fn message(&self, channel: u64, id: u64) -> Result<Option<SeenMessage>, String> {
            let _clock = RunningClock::resume();
            self.gateway.message(channel, id).await
        }
    }

    /// Delivers one piece whose POST connection drops, on a channel whose replayed ledger already
    /// holds `posted`.
    async fn settle_lost_post(channel: u64, posted: &[u64], replies: Vec<Reply>) -> Settled {
        let stalled = Arc::new(Notify::new());
        let replies = std::iter::once(Reply::Drop).chain(replies).collect();
        let mock = Mock::start_with_stall_notice(replies, Some(stalled.clone())).await;
        let runtime = tempfile::tempdir().unwrap();
        let config = StoreConfig { enabled: true };
        let store = OStore::open_if_enabled(&config, runtime.path())
            .unwrap()
            .unwrap();
        let init = |channel| {
            let (sources, build_digest, at) = (Vec::new(), "b".to_owned(), Utc::now());
            let initial_anchor = 100;
            Ok(Initialized {
                initial_binding_seq: None,
                policy_parent: None,
                channel,
                sources,
                initial_anchor,
                build_digest,
                at,
            })
        };
        let era = store
            .begin_fixture_era(&[channel], Utc::now(), init)
            .unwrap();
        let mut recorded = store.open_channel(&era, channel).unwrap().unwrap();
        for (serial, &msg_id) in (0u64..).zip(posted) {
            let anchor_id = recorded.ledger().anchor();
            let (unit_key, payload) = (unit(channel, serial), format!("earlier {serial}"));
            let prepared = LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                reply_to: None,
                notice_origin: None,
                nonce: None,
                local_retry: None,
                serial,
                unit_key,
                piece_index: 0,
                payload,
                anchor_id,
                epoch: 1,
            };
            recorded.append_ledger(prepared).unwrap();
            recorded
                .append_ledger(LedgerEntry::Posted {
                    serial,
                    msg_id,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                    settled_coord: None,
                })
                .unwrap();
        }
        drop(recorded);
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        let http = serenity::HttpBuilder::new("test-token")
            .proxy(mock.base.clone())
            .ratelimiter_disabled(true)
            .build();
        let port = Arc::new(SettlementPort {
            gateway: GatewayPort::new(Arc::new(http), BOT),
            stalled,
        });
        let alarms = Alarms::default();
        let replayed = store.open_channel(&era, channel).unwrap().unwrap();
        let mut writer = ChannelWriter::new(replayed, gate, port, Lease, alarms.clone());
        let unit_key = unit(channel, 99);
        let payload = PAYLOAD.to_owned();
        let piece = Derived::Piece(PieceWork {
            tool_card_members: Vec::new(),
            output_origin: None,
            unit_key: unit_key.clone(),
            index: 0,
            payload,
            notice_origin: None,
            reply: None,
        });
        let started = Instant::now();
        tokio::time::pause();
        assert_eq!(writer.deliver(&piece).await, Step::Done);
        tokio::time::resume();
        let elapsed = started.elapsed();
        let ledger = writer.store().ledger();
        let outcome = ledger
            .latest_piece(&unit_key, 0)
            .and_then(|(_, piece)| piece.outcome.clone());
        let alarms = alarms.0.lock().unwrap().clone();
        let requests = mock.requests();
        Settled {
            outcome,
            alarms,
            requests,
            elapsed,
        }
    }

    /// Every way `settled` departs from `row`, empty when it matches.
    fn mismatches(row: &Row, channel: u64, settled: &Settled) -> Vec<String> {
        let serial = row.posted.len() as u64;
        let mut wrong = Vec::new();
        match (&row.expect, &settled.outcome, settled.alarms.as_slice()) {
            (
                Expect::NotFound,
                Some(PieceOutcome::NotFound),
                [WriterAlarm::NotFound { serial: s }],
            ) if *s == serial => {}
            (
                Expect::Unresolved(why),
                Some(PieceOutcome::Unresolved(reason)),
                [WriterAlarm::Unresolved { serial: s, .. }],
            ) if *s == serial && reason.contains(why) => {}
            (expect, outcome, alarms) => {
                wrong.push(format!(
                    "expected {expect:?}, got {outcome:?} with {alarms:?}"
                ));
            }
        }
        let messages = format!("/api/v10/channels/{channel}/messages");
        let posts = (settled.requests.iter())
            .filter(|(path, body)| path == &messages && !body.is_empty())
            .count();
        let lists = (settled.requests.iter())
            .filter(|(path, _)| path.starts_with(&format!("{messages}?")))
            .count();
        let proofs: Vec<u64> = (settled.requests.iter())
            .filter_map(|(path, _)| path.strip_prefix(&format!("{messages}/"))?.parse().ok())
            .collect();
        let requests = settled.requests.len();
        let expected = 1 + row.lists + row.proofs.len();
        if (posts, lists, &proofs, requests) != (1, row.lists, &row.proofs, expected) {
            wrong.push(format!(
                "POSTs {posts}, pages {lists}, reads by id {proofs:?}, requests {requests}"
            ));
        }
        // Two looks of one stalled read each stay well inside the settlement.
        let bound = LAST_LOOK + READ_TIMEOUT * 2 + Duration::from_secs(3);
        if settled.elapsed >= bound {
            wrong.push(format!("took {:?}", settled.elapsed));
        }
        wrong
    }

    /// Absence needs a history read Discord could not have answered without permission: a
    /// non-empty page, or an empty one with a known own message read back by id.
    #[tokio::test]
    async fn a_lost_post_is_absent_only_when_a_real_read_proves_history_readable() {
        let proof = |channel| ok(message(channel, 5000, BOT, "earlier 0"));
        let other = |channel| ok(json!([message(channel, 6000, OTHER, "chatter")]));
        let altered = |channel| ok(json!([message(channel, 6000, BOT, "Discord가 바꾼 본문")]));
        let empty = || ok(json!([]));
        let base = 63_250_200;
        let rows = |channel: u64| -> Vec<Row> {
            vec![
                Row {
                    name: "empty pages, proof read refused",
                    posted: vec![5000],
                    replies: vec![empty(), empty(), status("403 Forbidden")],
                    expect: Expect::Unresolved("permission proof read failed"),
                    lists: 2,
                    proofs: vec![5000],
                },
                Row {
                    name: "empty pages, proof read back",
                    posted: vec![5000],
                    replies: vec![empty(), empty(), proof(channel)],
                    expect: Expect::NotFound,
                    lists: 2,
                    proofs: vec![5000],
                },
                Row {
                    name: "empty pages, no own post to prove with",
                    posted: vec![],
                    replies: vec![empty(), empty()],
                    expect: Expect::Unresolved("without read permission proof"),
                    lists: 2,
                    proofs: vec![],
                },
                Row {
                    name: "first page 500, last empty with proof",
                    posted: vec![5000],
                    replies: vec![status("500 Internal Server Error"), empty(), proof(channel)],
                    expect: Expect::NotFound,
                    lists: 2,
                    proofs: vec![5000],
                },
                Row {
                    name: "only another author listed",
                    posted: vec![],
                    replies: vec![other(channel), other(channel)],
                    expect: Expect::NotFound,
                    lists: 2,
                    proofs: vec![],
                },
                Row {
                    name: "newest proof id 404, the next proves",
                    posted: vec![5000, 5001],
                    replies: vec![empty(), empty(), status("404 Not Found"), proof(channel)],
                    expect: Expect::NotFound,
                    lists: 2,
                    proofs: vec![5001, 5000],
                },
                Row {
                    name: "history reads stall",
                    posted: vec![5000],
                    replies: vec![Reply::Stall, Reply::Stall],
                    expect: Expect::Unresolved("history read failed"),
                    lists: 2,
                    proofs: vec![],
                },
                Row {
                    name: "this bot's message with other content",
                    posted: vec![],
                    replies: vec![altered(channel), altered(channel)],
                    expect: Expect::Unresolved("same-author non-exact message observed"),
                    lists: 2,
                    proofs: vec![],
                },
            ]
        };
        let mut wrong = Vec::new();
        for index in 0..rows(base).len() as u64 {
            let channel = base + index;
            let mut row = rows(channel).swap_remove(index as usize);
            let replies = std::mem::take(&mut row.replies);
            let settled = settle_lost_post(channel, &row.posted, replies).await;
            wrong.extend(
                mismatches(&row, channel, &settled)
                    .into_iter()
                    .map(|wrong| format!("{}: {wrong}", row.name)),
            );
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}

#[cfg(unix)]
#[path = "local_retry_io_tests.rs"]
mod local_retry_io_tests;

#[path = "o_writer_repost_io_tests/owner_tests.rs"]
mod owner_tests;

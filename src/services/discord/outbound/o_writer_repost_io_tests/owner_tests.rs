use super::*;
use crate::services::cluster::intake_router_hook::owner_record::output;
use crate::services::tui_o::repost::dispatch::RepostWriter;
use crate::services::tui_o::repost::identity::PieceKey;
use crate::services::tui_o::shadow::{UnitKey, UnitKind};
use crate::services::tui_o::writer::{
    AlarmSink, DeliveryLease, WriterAlarm, deliver::ChannelWriter,
};
use crate::services::tui_o::{
    ownership::OwnershipGate,
    shadow::ShadowProvider,
    store::ledger::{LedgerEntry, PieceOutcome},
    store::{Initialized, OStore, StoreConfig},
};

#[derive(Clone, Default)]
struct Alarms(Arc<StdMutex<Vec<WriterAlarm>>>);
impl AlarmSink for Alarms {
    fn raise(&self, _: u64, a: WriterAlarm) {
        self.0.lock().unwrap().push(a);
    }
}
struct Lease;
impl DeliveryLease for Lease {
    type Held = ();
    fn try_acquire(&self, _: u64, _: u64) -> Option<()> {
        Some(())
    }
}

#[tokio::test]
async fn agy_post_checks_current_db_owner_pg() {
    use crate::services::discord::outbound::o_writer_io::GatewayPort;
    use crate::services::provider::ProviderKind;
    use crate::services::tui_o::writer::agy_delivery::{Piece, Post, Transport, hash};

    let provider = ProviderKind::Antigravity.as_str();
    let (_db, pool, origin) =
        output::tests::fixture_for_provider(&CHANNEL.to_string(), provider).await;
    let payload = "answer";
    let nonce = "agy:0123456789abcdef01234";
    let created_ms = chrono::DateTime::parse_from_rfc3339("2026-11-02T00:00:00+00:00")
        .unwrap()
        .timestamp_millis();
    let mut piece = Piece {
        source: 0..payload.len(),
        payload: payload.into(),
        nonce: nonce.into(),
        payload_hash: hash(payload),
        output_origin: Some(origin.seal(payload)),
    };
    const DIRECT_CHANNEL: u64 = CHANNEL + 1;
    let response = |channel: u64, id: u64| {
        let body = json!({
            "id": id.to_string(), "channel_id": channel.to_string(), "content": payload,
            "author": {"id": "42", "username": "bot", "discriminator": "0001", "avatar": null},
            "timestamp": "2026-11-02T00:00:00+00:00", "edited_timestamp": null,
            "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
            "attachments": [], "embeds": [],
            "pinned": false, "type": 0
        });
        reply("200 OK", &[], &body.to_string())
    };
    let mock = Mock::start(vec![
        response(CHANNEL, 9001),
        response(DIRECT_CHANNEL, 9002),
        response(DIRECT_CHANNEL, 9003),
        response(DIRECT_CHANNEL, 9004),
    ])
    .await;
    let unscoped = GatewayPort::new(
        Arc::new(
            serenity::HttpBuilder::new("test-token")
                .proxy(mock.base.clone())
                .ratelimiter_disabled(true)
                .build(),
        ),
        42,
    );
    let port = unscoped.clone().with_owner_scope(output::Scope {
        pool: pool.clone(),
        provider: provider.into(),
    });
    assert!(
        matches!(port.post(CHANNEL, &piece, created_ms).await, Post::Created(id) if id.get() == 9001)
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].0,
        format!("/api/v10/channels/{CHANNEL}/messages")
    );
    let sent: Value = serde_json::from_slice(&requests[0].1).unwrap();
    assert_eq!(sent["content"], payload);
    assert!(sent.get("embeds").is_none_or(|embeds| *embeds == json!([])));
    assert_eq!(sent["nonce"], nonce);
    assert_eq!(sent["enforce_nonce"], true);

    output::tests::revoke(&pool, &origin).await;
    let denied = port.post(CHANNEL, &piece, created_ms).await;
    assert_eq!(
        mock.requests().len(),
        1,
        "revoked agy owner reached Discord"
    );
    assert!(
        matches!(denied, Post::NotSent(reason) if reason.contains("owner or original source revoked"))
    );

    assert!(matches!(
        unscoped.post(CHANNEL, &piece, created_ms).await,
        Post::NotSent(_)
    ));
    piece.output_origin = None;
    assert!(
        matches!(port.post(CHANNEL, &piece, created_ms).await, Post::NotSent(reason) if reason.contains("managed output has no origin stamp"))
    );
    piece.output_origin = Some(origin.seal("other payload"));
    assert!(
        matches!(port.post(CHANNEL, &piece, created_ms).await, Post::NotSent(reason) if reason.contains("scope or payload changed"))
    );
    assert_eq!(mock.requests().len(), 1);
    piece.output_origin = None;
    assert!(
        matches!(port.post(DIRECT_CHANNEL, &piece, created_ms).await, Post::Created(id) if id.get() == 9002),
        "unmanaged direct agy output was withheld"
    );
    assert!(
        matches!(unscoped.post(DIRECT_CHANNEL, &piece, created_ms).await, Post::Created(id) if id.get() == 9003),
        "direct agy output without PG was withheld"
    );
    assert!(matches!(
        unscoped.post(DIRECT_CHANNEL, &piece, created_ms + 1).await,
        Post::Unknown(_)
    ));
    assert_eq!(mock.requests().len(), 4);
    pool.close().await;
}

#[tokio::test]
async fn owner_repost_real_http_revocation_preserves_unresolved_and_stops_pg() {
    let (_db, pool, origin) = output::tests::fixture("73369490").await;
    let mock = Mock::start(vec![created(Some(MARKER))]).await;
    let scope = output::Scope {
        pool: pool.clone(),
        provider: "claude".into(),
    };
    let port = mock.port().with_owner_scope(Some(scope.clone()));
    let mut envelope = RepostEnvelope::additional_for_test(
        73369490,
        "x".into(),
        RepostIds::for_piece(MARKER).unwrap(),
    );
    envelope.output_origin = Some(origin.seal("x"));
    let good = send_within(&port, &envelope, always(), Duration::from_secs(5)).await;
    assert!(matches!(good.outcome, WireOutcome::Created(_)));
    assert_eq!(good.counted, 1);
    output::tests::revoke(&pool, &origin).await;
    let denied = send_within(&port, &envelope, always(), Duration::from_secs(5)).await;
    assert_eq!(denied.wire, 0);
    assert_eq!(mock.seen.lock().unwrap().len(), 1);
    let runtime = tempfile::tempdir().unwrap();
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, runtime.path())
        .unwrap()
        .unwrap();
    let init = Initialized {
        initial_binding_seq: None,
        policy_parent: None,
        channel: 73369490,
        sources: Vec::new(),
        initial_anchor: 0,
        build_digest: "fixture".into(),
        at: chrono::Utc::now(),
    };
    store
        .begin_fixture_era_as(&init, crate::services::tui_o::store::InitOrigin::Fresh)
        .unwrap();
    let era = store.read_era().unwrap().unwrap();
    let mut opened = store.open_channel(&era, 73369490).unwrap().unwrap();
    opened
        .append_ledger(LedgerEntry::OutputOrigin {
            serial: 0,
            artifact: origin.seal("x"),
        })
        .unwrap();
    opened
        .append_ledger(LedgerEntry::ReplyTo {
            serial: 0,
            anchor: 4242,
        })
        .unwrap();
    opened
        .append_ledger(LedgerEntry::Prepared {
            tool_card_members: Vec::new(),
            reply_to: None,
            notice_origin: None,
            serial: 0,
            unit_key: UnitKey {
                channel_id: 73369490,
                provider: ShadowProvider::Claude,
                native_key: "msg_original".into(),
                kind: UnitKind::Body,
            },
            piece_index: 0,
            payload: "x".into(),
            anchor_id: 0,
            epoch: 1,
            local_retry: None,
        })
        .unwrap();
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let alarms = Alarms::default();
    let http = Arc::new(serenity::Http::new("test-token"));
    let gateway = Arc::new(
        crate::services::discord::outbound::o_writer_io::GatewayPort::new(http, 42)
            .with_owner_scope(scope),
    );
    let mut writer = ChannelWriter::new(opened, gate, gateway, Lease, alarms.clone());
    // A re-post reads the original's origin and reply through the trait it is generic over.
    let ledger = writer.store().ledger();
    let key = PieceKey::new(ledger.piece(0).unwrap().unit_key.clone(), 0).unwrap();
    let stored = ledger.output_origin_for_test(0).cloned();
    assert!(stored.is_some());
    assert_eq!(RepostWriter::output_origin(&writer, &key), stored);
    assert_eq!(RepostWriter::reply_to(&writer, &key), Some(4242));
    RepostWriter::record(&mut writer, &denied).await;
    assert!(
        matches!(denied.outcome, WireOutcome::Withheld(_)),
        "origin refusal must not be an ordinary Unsent"
    );

    assert!(matches!(
        writer.store().ledger().piece(0).unwrap().outcome,
        Some(PieceOutcome::Unresolved(_))
    ));
    assert!(matches!(
        alarms.0.lock().unwrap().as_slice(),
        [WriterAlarm::Unresolved { .. }]
    ));
    assert!(writer.is_stopped());
    pool.close().await;
}

#[tokio::test]
async fn owner_repost_wire_mentions_override_unsafe_client_defaults() {
    let mock = Mock::start(vec![created(Some(MARKER))]).await;
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .default_allowed_mentions(
                serenity::CreateAllowedMentions::new()
                    .everyone(true)
                    .all_roles(true),
            )
            .build(),
    );
    let port = RepostHttp::at(http, mock.base.clone()).unwrap();
    let report = send_within(&port, &envelope(), always(), Duration::from_secs(5)).await;
    assert!(matches!(report.outcome, WireOutcome::Created(_)));
    assert_eq!(report.counted, 1);
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].1).unwrap();
    assert_eq!(body["allowed_mentions"]["parse"], json!(["users"]));
}

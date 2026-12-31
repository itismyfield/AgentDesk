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
    store::{ChannelStore, InitOrigin, Initialized, OStore, StoreConfig},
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

fn channel_store(runtime: &std::path::Path, channel: u64) -> ChannelStore {
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, runtime)
        .unwrap()
        .unwrap();
    if store.read_era().unwrap().is_none() {
        let init = Initialized {
            initial_binding_seq: None,
            policy_parent: None,
            channel,
            sources: Vec::new(),
            initial_anchor: 0,
            build_digest: "fixture".into(),
            at: chrono::Utc::now(),
        };
        store
            .begin_fixture_era_as(&init, InitOrigin::Fresh)
            .unwrap();
    }
    let era = store.read_era().unwrap().unwrap();
    store.open_channel(&era, channel).unwrap().unwrap()
}

#[cfg(unix)]
fn output_piece(
    channel: u64,
    kind: UnitKind,
    native_key: &str,
    payload: &str,
) -> crate::services::tui_o::writer::pieces::Derived {
    use crate::services::tui_o::writer::pieces::{Derived, PieceWork};
    Derived::Piece(PieceWork {
        tool_card_members: Vec::new(),
        unit_key: UnitKey {
            channel_id: channel,
            provider: ShadowProvider::Claude,
            native_key: native_key.into(),
            kind,
        },
        index: 0,
        payload: payload.into(),
        summary: None,
        notice_origin: None,
        reply: None,
    })
}

#[tokio::test]
async fn agy_post_checks_current_db_owner_pg() {
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::agy_delivery::{Piece, Post, Transport, hash};
    use crate::services::chat::outbound::answer_port::GatewayPort;

    let provider = ProviderKind::Antigravity.as_str();
    let (_db, pool, origin) =
        output::tests::fixture_for_provider(&CHANNEL.to_string(), provider).await;
    let payload = "answer";
    let nonce = "agy:0123456789abcdef01234";
    let mut piece = Piece {
        title: None,
        attachment: None,
        source: 0..payload.len(),
        payload: payload.into(),
        nonce: nonce.into(),
        payload_hash: hash(payload),
        output_origin: Some(origin.seal(payload)),
        reply_to: None,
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
        execution: None,
    });
    use crate::services::tui_o::{alarm::UnconfirmedPost, store::agy_delivery::TurnKey};
    for (provider, expected) in [
        ("claude", Some("claude")),
        ("codex", Some("codex")),
        ("antigravity", Some("antigravity")),
        ("unknown", None),
    ] {
        let router = unscoped
            .clone()
            .with_owner_scope(output::Scope {
                pool: pool.clone(),
                provider: provider.into(),
                execution: None,
            })
            .alarm_router()
            .unwrap();
        let nonce = uuid::Uuid::new_v4();
        let key = TurnKey::autonomous(std::num::NonZeroU64::new(CHANNEL).unwrap(), nonce, 0);
        let incident = format!(
            "agy:{}:0",
            crate::db::turns::discord_turn_id(CHANNEL, key.id.get())
        );
        router.agy_post(
            key,
            &UnconfirmedPost {
                serial: 0,
                is_card: false,
                ambiguous: false,
                reason: "post_acknowledgment_missing",
            },
        );
        let event = crate::services::observability::events::recent(512)
            .into_iter()
            .find(|event| {
                event.payload["correlation_id"] == incident
                    && event.payload["quality_event_type"] == "agy_delivery_unconfirmed_post"
            })
            .unwrap();
        assert_eq!(event.channel_id, Some(CHANNEL));
        assert_eq!(event.provider.as_deref(), expected);
        router.clear_agy_post(key, None);
    }
    assert!(mock.requests().is_empty());
    assert!(matches!(port.post(CHANNEL, &piece).await, Post::Created(id) if id.get() == 9001));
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
    let denied = port.post(CHANNEL, &piece).await;
    assert_eq!(
        mock.requests().len(),
        1,
        "revoked agy owner reached Discord"
    );
    assert!(
        matches!(denied, Post::Withheld(reason) if reason.contains("owner or original source revoked"))
    );

    assert!(matches!(
        unscoped.post(CHANNEL, &piece).await,
        Post::Withheld(_)
    ));
    piece.output_origin = None;
    assert!(
        matches!(port.post(CHANNEL, &piece).await, Post::Withheld(reason) if reason.contains("managed output has no origin stamp"))
    );
    piece.output_origin = Some(origin.seal("other payload"));
    assert!(
        matches!(port.post(CHANNEL, &piece).await, Post::Withheld(reason) if reason.contains("scope or payload changed"))
    );
    assert_eq!(mock.requests().len(), 1);
    piece.output_origin = None;
    let id = 940_000_000_037_584_u64;
    let mut source =
        output::tests::payload(&DIRECT_CHANNEL.to_string(), &id.to_string(), "gateway");
    source.provider = provider.into();
    source.verified_human = Some(true);
    crate::db::intake_outbox::insert_pending(&pool, &source, 1, None)
        .await
        .unwrap();
    piece.title = Some("답변 확인");
    piece.reply_to = Some(id);
    assert!(
        matches!(port.post(DIRECT_CHANNEL, &piece).await, Post::Created(id) if id.get() == 9002),
        "unmanaged direct agy output was withheld"
    );
    assert!(
        matches!(unscoped.post(DIRECT_CHANNEL, &piece).await, Post::Created(id) if id.get() == 9003),
        "direct agy output without PG was withheld"
    );
    assert_eq!(mock.requests().len(), 3);
    for (request, verified) in mock.requests()[1..].iter().zip([true, false]) {
        let sent: Value = serde_json::from_slice(&request.1).unwrap();
        assert_eq!(sent["message_reference"]["message_id"], id.to_string());
        assert_eq!(
            sent["components"][0]["components"][0]["label"] == "다시 보내기",
            verified
        );
    }
    pool.close().await;
}

#[tokio::test]
async fn owner_repost_real_http_revocation_preserves_unresolved_and_stops_pg() {
    let (_db, pool, origin) = output::tests::fixture("73369490").await;
    let mock = Mock::start(vec![created(Some(MARKER))]).await;
    let scope = output::Scope {
        pool: pool.clone(),
        provider: "claude".into(),
        execution: None,
    };
    let port = mock.port().with_owner_scope(Some(scope.clone()));
    let mut envelope = RepostEnvelope::additional_for_test(
        73369490,
        "x".into(),
        RepostIds::for_piece(MARKER).unwrap(),
    );
    envelope.set_output_origin_for_test(Some(origin.seal("x")));
    let good = send_within(&port, &envelope, always(), Duration::from_secs(5)).await;
    assert!(matches!(good.outcome_for_test(), WireOutcome::Created(_)));
    assert_eq!(good.counted_for_test(), 1);
    output::tests::revoke(&pool, &origin).await;
    let denied = send_within(&port, &envelope, always(), Duration::from_secs(5)).await;
    assert_eq!(denied.wire_for_test(), 0);
    assert_eq!(mock.seen.lock().unwrap().len(), 1);
    let runtime = tempfile::tempdir().unwrap();
    let mut opened = channel_store(runtime.path(), 73369490);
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
            summary: None,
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
            nonce: None,
            local_retry: None,
        })
        .unwrap();
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let alarms = Alarms::default();
    let http = Arc::new(serenity::Http::new("test-token"));
    let gateway = Arc::new(
        crate::services::chat::outbound::answer_port::GatewayPort::new(http, 42)
            .with_owner_scope(scope),
    );
    let mut writer = ChannelWriter::new(opened, gate, gateway, Lease, alarms.clone());
    let ledger = writer.store().ledger();
    let key = PieceKey::new(ledger.piece(0).unwrap().unit_key.clone(), 0).unwrap();
    let stored = ledger.output_origin(0).cloned();
    assert!(stored.is_some());
    envelope.output_origin = None;
    RepostWriter::restore_metadata(&writer, &key, &mut envelope);
    assert_eq!(envelope.output_origin, stored);
    assert_eq!(envelope.reply_to, Some(4242));
    RepostWriter::record(&mut writer, &denied).await;
    assert!(
        matches!(denied.outcome_for_test(), WireOutcome::Withheld(_)),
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
    assert!(matches!(report.outcome_for_test(), WireOutcome::Created(_)));
    assert_eq!(report.counted_for_test(), 1);
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].1).unwrap();
    assert_eq!(body["allowed_mentions"]["parse"], json!(["users"]));
}

#[cfg(unix)]
#[tokio::test]
async fn postgres_outage_keeps_the_writer_and_posts_the_card_once_pg() {
    use super::settle_over_http::{BOT, message, ok};
    use crate::services::chat::outbound::answer_port::GatewayPort;
    use crate::services::tui_o::writer::{deliver::Step, local_retry};

    const OUTAGE_CHANNEL: u64 = 73_369_491;
    let (_db, pool, origin) = output::tests::fixture(&OUTAGE_CHANNEL.to_string()).await;
    let starved = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(200))
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let held = starved.acquire().await.unwrap();
    let card = "-# ▸ Bash  ?";
    let mock = Mock::start(vec![ok(message(OUTAGE_CHANNEL, 9001, BOT, card))]).await;
    let runtime = tempfile::tempdir().unwrap();
    let http = serenity::HttpBuilder::new("test-token")
        .proxy(mock.base.clone())
        .ratelimiter_disabled(true)
        .build();
    let port = GatewayPort::new(Arc::new(http), BOT).with_owner_scope(output::Scope {
        pool: starved.clone(),
        provider: "claude".into(),
        execution: Some(("executor".into(), 0)),
    });
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let alarms = Alarms::default();
    let mut writer = ChannelWriter::new(
        channel_store(runtime.path(), OUTAGE_CHANNEL),
        gate,
        Arc::new(port),
        Lease,
        alarms.clone(),
    );
    let item = |key: &str| {
        let native_key = format!("{key}:0#card");
        output_piece(OUTAGE_CHANNEL, UnitKind::Tool, &native_key, card)
    };

    writer.deliver(&item("outage")).await;
    assert!(!writer.is_stopped(), "{:?}", writer.stop_cause());
    assert!(alarms.0.lock().unwrap().is_empty());
    assert!(mock.requests().is_empty());

    drop(held);
    let due = local_retry::pending(writer.store().ledger())
        .expect("the unsent card stays owed")
        .due;
    assert_eq!(
        writer.retry_local_with_boot_hold(due, false).await,
        Step::Done
    );
    assert_eq!(writer.deliver(&item("outage")).await, Step::Done);
    let ledger = writer.store().ledger();
    let latest = ledger.next_serial() - 1;
    assert_eq!(
        ledger.piece(latest).unwrap().outcome,
        Some(PieceOutcome::Posted(9001))
    );
    assert_eq!(mock.requests().len(), 1);

    output::tests::revoke(&pool, &origin).await;
    assert_eq!(writer.deliver(&item("revoked")).await, Step::Stopped);
    assert!(writer.is_stopped());
    assert_eq!(mock.requests().len(), 1);
    starved.close().await;
    pool.close().await;
}

#[tokio::test]
async fn transferred_owner_cannot_repost_an_unstamped_previous_answer_pg() {
    let (_db, pool, origin) = output::tests::fixture(&CHANNEL.to_string()).await;
    output::tests::revoke(&pool, &origin).await;
    let mock = Mock::start(vec![created(Some(MARKER))]).await;
    let port = mock.port().with_owner_scope(Some(output::Scope {
        pool: pool.clone(),
        provider: "claude".into(),
        execution: Some(("returned-home".into(), 1)),
    }));
    let envelope = RepostEnvelope::additional_for_test(
        CHANNEL,
        "x".into(),
        RepostIds::for_piece(MARKER).unwrap(),
    );
    let report = send_within(&port, &envelope, always(), Duration::from_secs(5)).await;
    assert_eq!(report.wire_for_test(), 0);
    assert!(matches!(
        report.outcome_for_test(),
        WireOutcome::Withheld(_)
    ));
    assert!(mock.requests().is_empty());
    pool.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn moved_channel_never_posts_what_an_earlier_execution_left_undelivered_pg() {
    use super::settle_over_http::{BOT, message};
    use crate::services::chat::outbound::answer_port::GatewayPort;
    use crate::services::chat::test_fixtures::discord_http::serve_recording_rest;
    use crate::services::cluster::intake_router_hook::owner_record as owner;
    use crate::services::tui_o::repost::o_piece_delivery::active_channels;
    use crate::services::tui_o::repost::probe::ProbeRead;
    use crate::services::tui_o::repost::probe::evidence::{
        FIRST_PASS_AFTER, RunScope, SECOND_PASS_AFTER,
    };
    use crate::services::tui_o::repost::runner::{ChannelTurn, Runner};
    use crate::services::tui_o::writer::deliver::Step;
    use axum::Json;
    use axum::http::{Method, StatusCode, Uri};

    const MOVED: u64 = 73_369_492;
    let (_db, pool, origin) = output::tests::fixture(&MOVED.to_string()).await;
    let posts = Arc::new(StdMutex::new(Vec::<(u16, Value)>::new()));
    let seen = posts.clone();
    let discord = axum::Router::new().fallback(axum::routing::any(
        move |method: Method, uri: Uri, body: axum::body::Bytes| {
            let mut posts = seen.lock().unwrap();
            let (status, answer) = if method == Method::POST {
                let sent: Value = serde_json::from_slice(&body).unwrap();
                let status = *[200, 502, 429, 200, 502].get(posts.len()).unwrap_or(&200);
                let id = 9_000 + posts.len() as u64;
                let mut made = message(MOVED, id, BOT, sent["content"].as_str().unwrap());
                made["components"] = sent.get("components").cloned().unwrap_or(json!([]));
                posts.push((status, made.clone()));
                (status, made)
            } else {
                let shown = posts.iter().rev().filter(|(status, _)| *status == 200);
                let shown: Vec<_> = shown.map(|(_, made)| made.clone()).collect();
                let id = uri.path().rsplit('/').next();
                let one = shown.iter().find(|made| made["id"].as_str() == id);
                (200, one.cloned().unwrap_or_else(|| Value::from(shown)))
            };
            let status = StatusCode::from_u16(status).unwrap();
            std::future::ready((status, [("retry-after", "3600")], Json(answer)))
        },
    ));
    let (base, _server) = serve_recording_rest(discord).await;
    let open = |runtime: &tempfile::TempDir, node: &str, generation: i64| {
        let scope = output::Scope {
            pool: pool.clone(),
            provider: "claude".into(),
            execution: Some((node.into(), generation)),
        };
        let http = serenity::HttpBuilder::new("test-token")
            .proxy(base.clone())
            .ratelimiter_disabled(true)
            .build();
        let port = GatewayPort::new(Arc::new(http), BOT)
            .with_owner_scope(scope.clone())
            .with_settlement_look_delays(Duration::ZERO, Duration::ZERO);
        let limited = Arc::new(serenity::Http::new("test-token"));
        let wire = RepostHttp::at(limited, base.clone()).unwrap();
        let wire = Arc::new(wire.with_owner_scope(Some(scope)));
        let run = RunScope {
            holder: node.into(),
            run: format!("{node}-{generation}"),
            credentials: wire.credentials(),
            evidence_generation: 1,
        };
        let turn = ChannelTurn::new(
            Runner::new(pool.clone(), BOT, run),
            Box::new(move || Some(wire.clone())),
            MOVED,
            runtime.path().join("repost.jsonl"),
        );
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        let store = channel_store(runtime.path(), MOVED);
        ChannelWriter::new(store, gate, Arc::new(port), Lease, Alarms::default())
            .with_repost(Some(Box::new(turn)))
    };
    let confirm = async |writer: &mut ChannelWriter<GatewayPort, Lease, Alarms>| {
        for wait in [Duration::ZERO, FIRST_PASS_AFTER, SECOND_PASS_AFTER] {
            tokio::time::pause();
            tokio::time::advance(wait).await;
            tokio::time::resume();
            writer.repost_turn_for_test().await;
        }
    };
    let answer = |key: &str| output_piece(MOVED, UnitKind::Body, key, key);
    let [home, away] = [(); 2].map(|()| tempfile::tempdir().unwrap());

    let mut old = open(&home, "executor", 0);
    assert_eq!(old.deliver(&answer("kept")).await, Step::Done);
    assert_eq!(old.deliver(&answer("lost")).await, Step::Done);
    let card = output_piece(MOVED, UnitKind::Tool, "unsent:0#card", "unsent");
    assert_eq!(old.deliver(&card).await, Step::Done);
    old.repost_turn_for_test().await;
    assert!(active_channels(&pool).await.unwrap().contains(&MOVED));
    output::tests::revoke(&pool, &origin).await;
    RepostWriter::gate(&old).uncertain_for_test();

    let mut next = open(&away, "returned-home", 1);
    assert_eq!(next.deliver(&answer("moved")).await, Step::Done);
    assert_eq!(next.deliver(&answer("own-lost")).await, Step::Done);
    drop(next);
    let mut next = open(&away, "returned-home", 1);
    next.repost_turn_for_test().await;
    confirm(&mut old).await;
    drop(old);
    confirm(&mut next).await;
    assert_eq!(next.deliver(&answer("moved-again")).await, Step::Done);
    drop(next);
    let mut tx = pool.begin().await.unwrap();
    let id = owner::OwnerIdentity::new("claude", &MOVED.to_string());
    owner::custody::lock(&mut tx, &id).await.unwrap();
    owner::transfer_owner_in_tx(&mut tx, &id, "returned-home", 1, "executor")
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut crashed = channel_store(home.path(), MOVED);
    let ledger = crashed.ledger();
    let (serial, artifact) = (ledger.next_serial(), ledger.output_origin(0).cloned());
    let artifact = artifact.unwrap();
    crashed
        .append_ledger(LedgerEntry::OutputOrigin { serial, artifact })
        .unwrap();
    drop(crashed);
    let mut back = open(&home, "executor", 2);
    let later = chrono::Utc::now() + chrono::Duration::hours(2);
    assert_eq!(
        back.retry_local_with_boot_hold(later, false).await,
        Step::Done
    );
    assert_eq!(back.deliver(&answer("returned")).await, Step::Done);
    confirm(&mut back).await;
    let sent: Vec<_> = (posts.lock().unwrap().iter())
        .map(|(_, made)| made["content"].as_str().unwrap().to_owned())
        .collect();
    let before = ["kept", "lost", "unsent", "moved"];
    let after = ["own-lost", "own-lost", "moved-again", "returned"];
    assert_eq!(sent, [before, after].concat());
    assert!(!active_channels(&pool).await.unwrap().contains(&MOVED));
    pool.close().await;
}

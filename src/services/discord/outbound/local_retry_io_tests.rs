use super::settle_over_http::*;
use super::*;
use crate::services::chat::outbound::answer_port::GatewayPort;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::store::ledger::LocalRetryMark;
use crate::services::tui_o::store::ledger::PieceOutcome;
use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};
use crate::services::tui_o::writer::deliver::{ChannelWriter, Step};
use crate::services::tui_o::writer::local_retry;
use crate::services::tui_o::writer::pieces::{Derived, PieceWork};
use chrono::Utc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[tokio::test]
async fn local_retry_http_uses_the_ledger_payload_and_spends_only_one_additional_post() {
    futures::future::join_all((0..7).map(|case| async move {
        let channel = 63_254_000 + case;
        let chatter = || ok(json!([message(channel, 6000, OTHER, "readable")]));
        let mut replies = vec![Reply::Drop];
        replies.push(if case == 1 {
            status("500 Server Error")
        } else {
            chatter()
        });
        replies.push(if case == 6 {
            status("403 Forbidden")
        } else {
            chatter()
        });
        if case != 6 {
            replies.extend(match case {
                0 | 1 => vec![ok(message(channel, 7000, BOT, PAYLOAD))],
                2 => vec![Reply::Drop, chatter(), chatter()],
                3 => vec![
                    Reply::Drop,
                    status("500 Server Error"),
                    status("403 Forbidden"),
                ],
                4 => vec![
                    Reply::Drop,
                    ok(json!([message(channel, 7000, BOT, PAYLOAD)])),
                    ok(json!([message(channel, 7000, BOT, PAYLOAD)])),
                ],
                _ => vec![status("403 Forbidden")],
            });
        }
        let mock = Mock::start(replies).await;
        let mut probe = TcpStream::connect(mock.base.strip_prefix("http://").unwrap())
            .await
            .unwrap();
        probe
            .write_all(b"GET / HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        probe.read_to_end(&mut response).await.unwrap();
        assert!(
            response.starts_with(b"HTTP/1.1 404"),
            "root probes must not consume Discord replies: {response:?}"
        );
        assert!(mock.probes.load(Ordering::SeqCst) >= 1);
        let runtime = tempfile::tempdir().unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, runtime.path())
            .unwrap()
            .unwrap();
        let era = store
            .begin_fixture_era(&[channel], Utc::now(), |channel| {
                Ok(Initialized {
                    initial_binding_seq: None,
                    policy_parent: None,
                    channel,
                    sources: vec![],
                    initial_anchor: 100,
                    build_digest: "test".into(),
                    at: Utc::now(),
                })
            })
            .unwrap();
        let http = serenity::HttpBuilder::new("test-token")
            .proxy(mock.base.clone())
            .ratelimiter_disabled(true)
            .build();
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        let port = Arc::new(
            GatewayPort::new(Arc::new(http), BOT)
                .with_settlement_look_delays(Duration::from_millis(10), Duration::from_millis(30)),
        );
        let open = || {
            ChannelWriter::new(
                store.open_channel(&era, channel).unwrap().unwrap(),
                gate.clone(),
                port.clone(),
                Lease,
                Alarms::default(),
            )
        };
        let mut writer = open();
        let item = Derived::Piece(PieceWork {
            tool_card_members: Vec::new(),
            unit_key: unit(channel, 99),
            index: 0,
            payload: PAYLOAD.into(),
            summary: None,
            notice_origin: None,
            reply: None,
        });
        assert_eq!(writer.deliver(&item).await, Step::Done, "row {case}");
        let root = writer.store().ledger().piece(0).unwrap();
        assert_eq!(root.local_retry, Some(LocalRetryMark::Budget));
        if case == 6 {
            assert!(matches!(root.outcome, Some(PieceOutcome::Unresolved(_))));
        } else {
            assert_eq!(
                root.outcome,
                Some(PieceOutcome::NotFound),
                "row {case}: {:?}",
                mock.requests()
            );
        }
        drop(writer);
        let mut writer = open();
        let when = local_retry::pending(writer.store().ledger())
            .map(|root| root.due)
            .unwrap_or_else(Utc::now);
        let step = writer.retry_local_with_boot_hold(when, false).await;
        assert_eq!(
            step,
            if case == 5 { Step::Stopped } else { Step::Done },
            "row {case}"
        );
        if case != 6 {
            let child = writer.store().ledger().piece(1).unwrap();
            assert_eq!(
                child.local_retry,
                Some(LocalRetryMark::Attempt { root_serial: 0 })
            );
            match case {
                0 | 1 => assert_eq!(child.outcome, Some(PieceOutcome::Posted(7000))),
                2 => assert_eq!(child.outcome, Some(PieceOutcome::NotFound)),
                3 => assert!(matches!(child.outcome, Some(PieceOutcome::Unresolved(_)))),
                4 => assert_eq!(
                    child.outcome,
                    Some(PieceOutcome::Ambiguous(vec![7000].into()))
                ),
                _ => assert_eq!(child.outcome, Some(PieceOutcome::Rejected(403))),
            }
        }
        for _ in 0..3 {
            drop(writer);
            writer = open();
            writer
                .retry_local_with_boot_hold(when + chrono::Duration::days(1), false)
                .await;
            assert!(!writer.has_local_retry_for_test());
        }
        let messages = format!("/api/v10/channels/{channel}/messages");
        let bodies: Vec<_> = mock
            .requests()
            .into_iter()
            .filter(|(path, body)| path == &messages && !body.is_empty())
            .map(|(_, body)| serde_json::from_slice::<Value>(&body).unwrap()["content"].clone())
            .collect();
        assert_eq!(
            bodies,
            vec![Value::from(PAYLOAD); if case == 6 { 1 } else { 2 }],
            "row {case}"
        );
    }))
    .await;
}

#[tokio::test]
async fn a_card_blocked_by_429_is_posted_once_after_the_block_ends() {
    use crate::services::tui_o::shadow::UnitKind;

    let blocked = || {
        reply(
            "429 Too Many Requests",
            &[("retry-after", "120")],
            r#"{"message":"You are being blocked from accessing our API temporarily."}"#,
        )
    };
    for (channel, limited) in [(63_254_100, false), (63_254_101, true)] {
        let mock = Mock::start(vec![
            blocked(),
            blocked(),
            ok(message(channel, 7000, BOT, PAYLOAD)),
        ])
        .await;
        let http = if limited {
            let offline = reqwest::Client::builder()
                .no_proxy()
                .resolve("discord.com", "127.0.0.1:1".parse().unwrap())
                .connect_timeout(Duration::from_secs(1))
                .build()
                .unwrap();
            serenity::HttpBuilder::new("test-token")
                .client(offline)
                .build()
        } else {
            serenity::HttpBuilder::new("test-token")
                .proxy(mock.base.clone())
                .ratelimiter_disabled(true)
                .build()
        };
        let runtime = tempfile::tempdir().unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, runtime.path())
            .unwrap()
            .unwrap();
        let era = store
            .begin_fixture_era(&[channel], Utc::now(), |channel| {
                Ok(Initialized {
                    initial_binding_seq: None,
                    policy_parent: None,
                    channel,
                    sources: vec![],
                    initial_anchor: 100,
                    build_digest: "test".into(),
                    at: Utc::now(),
                })
            })
            .unwrap();
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        let port = Arc::new(
            GatewayPort::new(Arc::new(http), BOT)
                .with_repost_base(mock.base.clone())
                .with_settlement_look_delays(Duration::from_millis(10), Duration::from_millis(30)),
        );
        let open = || {
            ChannelWriter::new(
                store.open_channel(&era, channel).unwrap().unwrap(),
                gate.clone(),
                port.clone(),
                Lease,
                Alarms::default(),
            )
        };
        let mut key = unit(channel, 99);
        key.kind = UnitKind::Tool;
        key.native_key = "call:0#card".into();
        let item = Derived::Piece(PieceWork {
            tool_card_members: Vec::new(),
            unit_key: key.clone(),
            index: 0,
            payload: PAYLOAD.into(),
            summary: None,
            notice_origin: None,
            reply: None,
        });
        let mut writer = open();
        let mut answered = Utc::now();
        assert_eq!(writer.deliver(&item).await, Step::Done);
        for retry in 0..2 {
            let (_, piece) = writer.store().ledger().latest_piece(&key, 0).unwrap();
            assert_eq!(
                piece.outcome,
                Some(PieceOutcome::NotSent),
                "limited {limited} retry {retry}"
            );
            drop(writer);
            writer = open();
            let blocked = answered + chrono::Duration::seconds(119);
            assert_eq!(
                writer.retry_local_with_boot_hold(blocked, false).await,
                Step::LeaseBusy
            );
            let due = local_retry::pending(writer.store().ledger()).unwrap().due;
            answered = Utc::now();
            assert_eq!(
                writer.retry_local_with_boot_hold(due, false).await,
                Step::Done
            );
        }
        for _ in 0..2 {
            let (_, piece) = writer.store().ledger().latest_piece(&key, 0).unwrap();
            assert_eq!(piece.outcome, Some(PieceOutcome::Posted(7000)));
            assert_eq!(writer.deliver(&item).await, Step::Done);
            assert!(!writer.has_local_retry_for_test());
            drop(writer);
            writer = open();
        }
        let requests = mock.requests();
        assert_eq!(requests.len(), 3, "limited {limited}");
        for (path, body) in requests {
            assert_eq!(path, format!("/api/v10/channels/{channel}/messages"));
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["content"], PAYLOAD);
        }
    }
}

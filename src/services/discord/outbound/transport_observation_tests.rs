use crate::services::cluster::intake_router_hook::owner_record::output;
use crate::services::discord::krx_tui_o_test_host::repost_io::route_429;
use crate::services::discord::outbound::raw_output::test_support::Reply;
pub(in crate::services::discord) use crate::services::discord::outbound::raw_output::test_support::{
    CHANNEL, Mock, client, flushed, isolated, journal, message, reply,
};
use crate::services::legacy_body_census as census;
use crate::services::legacy_body_census::request_context;
use poise::serenity_prelude::{self as serenity, ChannelId};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

fn events(path: &Path, case: &str) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["kind"] == "target" && row["census"]["case"] == case)
        .collect()
}

fn phases(path: &Path, case: &str) -> Vec<(String, Option<String>)> {
    events(path, case)
        .iter()
        .map(|row| {
            (
                row["phase"].as_str().unwrap().to_owned(),
                row["outcome"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

#[tokio::test]
async fn common_http_client_preserves_errors_retries_and_unknown_destinations() {
    if isolated(
        concat!(
            module_path!(),
            "::common_http_client_preserves_errors_retries_and_unknown_destinations"
        )
        .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
    ) {
        return;
    }
    use crate::domain::outbound::port::DispatchMessagePostErrorKind;
    use crate::services::discord::outbound::{DiscordOutboundClient, HttpOutboundClient};
    let log = journal().await;
    for (case, replies, wire, expected, status) in [
        (
            "http-rejected",
            vec![reply("403 Forbidden", &[], "{}")],
            1,
            "rejected",
            Some(403),
        ),
        (
            "http-too-long",
            vec![reply(
                "400 Bad Request",
                &[],
                r#"{"code":50035,"message":"BASE_TYPE_MAX_LENGTH"}"#,
            )],
            1,
            "rejected",
            Some(400),
        ),
        (
            "http-uncertain",
            vec![reply("500 Internal Server Error", &[], "{}")],
            1,
            "uncertain",
            Some(500),
        ),
        (
            "http-unreadable",
            vec![reply("200 OK", &[], "{")],
            1,
            "uncertain",
            None,
        ),
        (
            "http-retry",
            vec![route_429("0"), message(9501)],
            2,
            "confirmed",
            None,
        ),
    ] {
        let mock = Mock::start(replies).await;
        let client = HttpOutboundClient::new(reqwest::Client::new(), "test-token", &mock.base);
        let result = request_context::census_scope(
            Some(json!({"case":case,"output_class":"LegacyBody","binding_mode":"TUI"})),
            client.post_message(&CHANNEL.to_string(), "body"),
        )
        .await;
        assert_eq!(result.is_ok(), expected == "confirmed");
        if let Err(error) = result {
            assert_eq!(error.http_status().map(|s| s.as_u16()), status);
            assert_eq!(
                error.kind(),
                if case == "http-too-long" {
                    DispatchMessagePostErrorKind::MessageTooLong
                } else {
                    DispatchMessagePostErrorKind::Other
                }
            );
        }
        assert_eq!(mock.requests().len(), wire);
        flushed().await;
        assert_eq!(
            phases(&log, case),
            vec![
                ("begin".into(), None),
                ("result".into(), Some(expected.into()))
            ]
        );
    }
    let mock = Mock::start(vec![message(9502)]).await;
    let client = HttpOutboundClient::new(reqwest::Client::new(), "test-token", &mock.base);
    let result = request_context::census_scope(
        Some(
            json!({"case":"invalid-destination","output_class":"LegacyBody","binding_mode":"TUI"}),
        ),
        client.post_message("0", "body"),
    )
    .await;
    assert!(
        result.is_ok(),
        "observation cannot change the existing raw transport result"
    );
    assert_eq!(mock.requests().len(), 1);
    assert!(
        census::health_json()["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "OUTBOUND_DESTINATION_UNKNOWN")
    );
}

#[tokio::test]
async fn nested_observation_preserves_owner_fences_and_uncertain_results_pg() {
    if isolated(
        concat!(
            module_path!(),
            "::nested_observation_preserves_owner_fences_and_uncertain_results_pg"
        )
        .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
    ) {
        return;
    }
    let log = journal().await;
    let (_db, pool, origin) = output::tests::fixture(&CHANNEL.to_string()).await;
    let scope = output::Scope {
        pool: pool.clone(),
        provider: "claude".into(),
    };
    let artifact = origin.seal("body");
    let channel = ChannelId::new(CHANNEL);
    for case in [
        "owner_inside",
        "census_inside",
        "changed_payload",
        "census_changed_payload",
        "timeout",
        "cancelled",
        "revoked",
        "census_revoked",
    ] {
        if case == "revoked" {
            output::tests::revoke(&pool, &origin).await;
        }
        let blocked = case.ends_with("changed_payload") || case.ends_with("revoked");
        let stalled = matches!(case, "timeout" | "cancelled");
        let mock = Mock::start(vec![if stalled { Reply::Stall } else { message(9001) }]).await;
        let http = client(&mock);
        let tag = Some(json!({"case":case}));
        let body = if case.ends_with("changed_payload") {
            "changed"
        } else {
            "body"
        };
        let send = crate::services::discord::http::send_channel_message(&http, channel, body);
        let mut call: std::pin::Pin<
            Box<dyn std::future::Future<Output = serenity::Result<serenity::Message>>>,
        > = if case.starts_with("census_") {
            Box::pin(request_context::scope(
                Some(scope.clone()),
                Some(&artifact),
                body,
                request_context::census_scope(tag, send),
            ))
        } else {
            Box::pin(request_context::census_scope(
                tag,
                request_context::scope(Some(scope.clone()), Some(&artifact), body, send),
            ))
        };
        if stalled {
            tokio::select! {
                value = &mut call => panic!("request ended before the recording server: {value:?}"),
                _ = tokio::time::timeout(Duration::from_secs(5), async {
                    while mock.requests().is_empty() { tokio::task::yield_now().await; }
                }) => {}
            }
            assert_eq!(mock.requests().len(), 1);
            flushed().await;
            assert_eq!(
                phases(&log, case),
                [("begin".into(), None)],
                "begin must be stable after its drain"
            );
            if case == "timeout" {
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(61)).await;
                let error = tokio::time::timeout(Duration::from_secs(3), call)
                    .await
                    .expect("the original raw deadline must remain bounded")
                    .unwrap_err();
                assert!(error.to_string().contains("deadline"));
                tokio::time::resume();
            } else {
                drop(call);
            }
            flushed().await;
            assert_eq!(
                phases(&log, case),
                [
                    ("begin".into(), None),
                    ("result".into(), Some("uncertain".into()))
                ]
            );
        } else {
            assert_eq!(call.await.is_ok(), !blocked, "{case}");
            assert_eq!(mock.requests().len(), usize::from(!blocked), "{case}");
            flushed().await;
            let expected = if blocked {
                vec![("not_sent".into(), None)]
            } else {
                vec![
                    ("begin".into(), None),
                    ("result".into(), Some("confirmed".into())),
                ]
            };
            assert_eq!(phases(&log, case), expected, "{case}");
        }
    }
    pool.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn tagged_http_send_does_not_wait_for_a_blocked_journal() {
    if isolated(
        concat!(
            module_path!(),
            "::tagged_http_send_does_not_wait_for_a_blocked_journal"
        )
        .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
    ) {
        return;
    }
    let log = journal().await;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(log.parent().unwrap().join("writer.lock"))
        .unwrap();
    lock.lock().unwrap();
    let mock = Mock::start(vec![message(9021), message(9022)]).await;
    let http = client(&mock);
    let channel = ChannelId::new(CHANNEL);
    let control = tokio::time::timeout(
        Duration::from_secs(1),
        crate::services::discord::http::send_channel_message(&http, channel, "control"),
    )
    .await;
    assert!(matches!(control, Ok(Ok(_))));
    let tagged = request_context::census_scope(
        Some(json!({"case":"blocked-journal","site":"W30"})),
        crate::services::discord::http::send_channel_message(&http, channel, "body"),
    );
    tokio::pin!(tagged);
    let before = tokio::time::timeout(Duration::from_secs(1), &mut tagged).await;
    let completed = before.is_ok();
    let wire = mock.requests().len() - 1;
    drop(lock);
    let result = match before {
        Ok(result) => result,
        Err(_) => tokio::time::timeout(Duration::from_secs(5), &mut tagged)
            .await
            .unwrap(),
    };
    assert!(result.is_ok());
    assert!(
        completed && wire == 1,
        "journal ACK delayed HTTP: completed={completed}, wire={wire}"
    );
    flushed().await;
    assert_eq!(
        phases(&log, "blocked-journal"),
        vec![
            ("begin".into(), None),
            ("result".into(), Some("confirmed".into()))
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_full_observation_queue_keeps_the_send_and_invalidates_the_window() {
    if isolated(
        concat!(
            module_path!(),
            "::a_full_observation_queue_keeps_the_send_and_invalidates_the_window"
        )
        .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
    ) {
        return;
    }
    crate::config_live_reload::install(
        serde_json::from_value(json!({"server":{},"cluster":{"instance_id":"test-node"}})).unwrap(),
    );
    let log = journal().await;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(log.parent().unwrap().join("writer.lock"))
        .unwrap();
    lock.lock().unwrap();
    for _ in 0..128 {
        census::transport::try_record(json!({"kind":"checkpoint"}));
    }
    let mock = Mock::start(vec![message(9023)]).await;
    let http = client(&mock);
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        request_context::census_scope(
            Some(json!({"case":"full-queue"})),
            crate::services::discord::http::send_channel_message(
                &http,
                ChannelId::new(CHANNEL),
                "body",
            ),
        ),
    )
    .await;
    let health = census::health_json();
    drop(lock);
    assert!(matches!(result, Ok(Ok(_))));
    assert_eq!(mock.requests().len(), 1);
    assert_eq!(health["journal_invalid"], true);
    assert_eq!(health["window"]["status"], "INCONCLUSIVE");
    flushed().await;
    assert_eq!(census::health_json()["journal_invalid"], true);
    assert_eq!(census::health_json()["window"]["status"], "INCONCLUSIVE");
}

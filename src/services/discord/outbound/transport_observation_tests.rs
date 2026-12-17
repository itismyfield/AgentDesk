use crate::services::cluster::intake_router_hook::owner_record::output;
use crate::services::discord::krx_tui_o_test_host::repost_io::{always, dispatch, route_429};
use crate::services::discord::outbound::raw_output::test_support::Reply;
pub(in crate::services::discord) use crate::services::discord::outbound::raw_output::test_support::{
    CHANNEL, Mock, client, isolated, message, reply,
};
use crate::services::discord::outbound::raw_output;
use crate::services::tui_o::repost::send::WireOutcome;
use crate::services::tui_o::writer::{DiscordPort, PostOutcome};
use poise::serenity_prelude::{self as serenity, ChannelId, MessageId};
use serde_json::json;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn common_http_client_observes_each_raw_post_and_edit() {
    if isolated(
        concat!(
            module_path!(),
            "::common_http_client_observes_each_raw_post_and_edit"
        )
        .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
    ) {
        return;
    }
    use crate::services::discord::outbound::{DiscordOutboundClient, HttpOutboundClient};
    let mock = Mock::start(vec![message(9001), message(9001)]).await;
    let client = HttpOutboundClient::new(reqwest::Client::new(), "test-token", &mock.base);
    async {
        client
            .post_message(&CHANNEL.to_string(), "body")
            .await
            .unwrap();
        client
            .edit_message(&CHANNEL.to_string(), "9001", "body")
            .await
            .unwrap();
    }
    .await;
    assert_eq!(mock.requests().len(), 2);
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
        let result = client.post_message(&CHANNEL.to_string(), "body").await;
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
    }
    let mock = Mock::start(vec![message(9502)]).await;
    let client = HttpOutboundClient::new(reqwest::Client::new(), "test-token", &mock.base);
    let result = client.post_message("0", "body").await;
    assert!(
        result.is_ok(),
        "observation cannot change the existing raw transport result"
    );
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn raw_requests_observe_body_operations_and_retry_once() {
    if isolated(
        concat!(
            module_path!(),
            "::raw_requests_observe_body_operations_and_retry_once"
        )
        .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
    ) {
        return;
    }
    let channel = ChannelId::new(CHANNEL);
    for (case, replies, wire) in [
        ("post", vec![message(9001)], 1),
        ("edit", vec![message(9001)], 1),
        ("delete", vec![reply("204 No Content", &[], "")], 1),
        (
            "rejected",
            vec![reply(
                "403 Forbidden",
                &[],
                r#"{"code":50013,"message":"denied"}"#,
            )],
            1,
        ),
        (
            "uncertain",
            vec![reply("500 Internal Server Error", &[], "{}")],
            1,
        ),
        ("unreadable", vec![reply("200 OK", &[], "{")], 1),
        ("retry", vec![route_429("0"), message(9001)], 2),
    ] {
        let mock = Mock::start(replies).await;
        let http = client(&mock);
        let result = async {
            match case {
                "edit" => crate::services::discord::http::edit_channel_message(&http, channel, MessageId::new(9001), "body").await.map(|_| ()),
                "delete" => crate::services::discord::http::delete_channel_message(&http, channel, MessageId::new(9001)).await,
                "retry" => raw_output::request(channel, async {
                    let first = channel.send_message(&http, serenity::CreateMessage::new().content("body")).await;
                    assert!(matches!(&first, Err(serenity::Error::Http(e)) if e.status_code().is_some_and(|s| s.as_u16()==429)));
                    channel.send_message(&http, serenity::CreateMessage::new().content("body")).await.map(|_| ())
                }).await,
                _ => crate::services::discord::http::send_channel_message(&http, channel, "body").await.map(|_| ()),
            }
        }.await;
        assert_eq!(
            result.is_ok(),
            !matches!(case, "rejected" | "uncertain" | "unreadable"),
            "{case}"
        );
        assert_eq!(mock.requests().len(), wire, "{case}");
    }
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
    let (_db, pool, origin) = output::tests::fixture(&CHANNEL.to_string()).await;
    let scope = output::Scope {
        pool: pool.clone(),
        provider: "claude".into(),
    };
    let artifact = origin.seal("body");
    let channel = ChannelId::new(CHANNEL);
    for case in [
        "owner",
        "changed_payload",
        "timeout",
        "cancelled",
        "revoked",
        "revoked_nested",
    ] {
        if case == "revoked" {
            output::tests::revoke(&pool, &origin).await;
        }
        let stalled = matches!(case, "timeout" | "cancelled");
        let blocked = case == "changed_payload" || case.starts_with("revoked");
        let mock = Mock::start(vec![if stalled { Reply::Stall } else { message(9001) }]).await;
        let http = client(&mock);
        let body = if case == "changed_payload" {
            "changed"
        } else {
            "body"
        };
        let send = || crate::services::discord::http::send_channel_message(&http, channel, body);
        let mut call = raw_output::scope(Some(scope.clone()), Some(&artifact), body, async {
            if case == "owner" {
                let unsealed =
                    crate::services::discord::http::send_channel_message(&http, channel, "wrong");
                let error =
                    raw_output::scope(Some(scope.clone()), Some(&artifact), "wrong", unsealed)
                        .await
                        .unwrap_err();
                assert!(error.to_string().contains("payload changed"));
                assert!(mock.requests().is_empty());
            }
            if case == "revoked_nested" {
                raw_output::scope(Some(scope.clone()), Some(&artifact), body, send()).await
            } else {
                send().await
            }
        });
        if stalled {
            tokio::select! {
                value = &mut call => panic!("request ended before the recording server: {value:?}"),
                _ = tokio::time::timeout(Duration::from_secs(5), async {
                    while mock.requests().is_empty() { tokio::task::yield_now().await; }
                }) => {}
            }
            assert_eq!(mock.requests().len(), 1);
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
            assert_eq!(mock.requests().len(), 1);
        } else {
            assert_eq!(call.await.is_ok(), !blocked, "{case}");
            assert_eq!(mock.requests().len(), usize::from(!blocked), "{case}");
        }
    }
    pool.close().await;
}

#[tokio::test]
async fn o_ack_counts_only_fresh_created_responses() {
    if isolated(
        concat!(
            module_path!(),
            "::o_ack_counts_only_fresh_created_responses"
        )
        .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
    ) {
        return;
    }
    for (index, case) in [
        "nonce_echo",
        "post",
        "post_origin",
        "repost",
        "refused",
        "unreadable",
        "history",
    ]
    .into_iter()
    .enumerate()
    {
        let id = (((chrono::Utc::now().timestamp_millis() + 1000 - 1_420_070_400_000) as u64)
            << 22)
            | index as u64;
        let response = match case {
            "nonce_echo" => message(9001),
            "refused" => reply("403 Forbidden", &[], r#"{"code":50013,"message":"denied"}"#),
            "unreadable" => reply("200 OK", &[], "{"),
            _ => message(id),
        };
        let mock = Mock::start(vec![response]).await;
        async {
            if matches!(case, "repost" | "nonce_echo") {
                let result = dispatch(&mock.port(), always()).await;
                assert!(matches!(result.outcome, WireOutcome::Created(_)));
            } else {
                let port = crate::services::discord::outbound::o_writer_io::GatewayPort::new(
                    Arc::new(client(&mock)),
                    42,
                );
                if case == "history" {
                    assert!(port.message(CHANNEL, id).await.unwrap().is_some());
                } else {
                    let result = if case == "post_origin" {
                        port.post_origin(CHANNEL, "body".into(), None).await
                    } else {
                        port.post(CHANNEL, "body".into()).await
                    };
                    assert_eq!(
                        matches!(result, PostOutcome::Created(_)),
                        !matches!(case, "refused" | "unreadable")
                    );
                }
            }
        }
        .await;
        assert_eq!(mock.requests().len(), 1, "{case}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn claim_api_scopes_no_claim_transport_without_creating_a_tag() {
    if isolated(
        concat!(
            module_path!(),
            "::claim_api_scopes_no_claim_transport_without_creating_a_tag"
        )
        .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
    ) {
        return;
    }
    let mock = Mock::start(vec![message(9010)]).await;
    let http = client(&mock);
    let result = async {
        crate::services::tui_o::cutover::claim_then_send_at(
            crate::services::tui_o::cutover::BodySite::StandbyRelay,
            None,
            || async {
                crate::services::discord::http::send_channel_message(
                    &http,
                    ChannelId::new(CHANNEL),
                    "body",
                )
                .await
            },
        )
        .await
    }
    .await;
    assert!(matches!(
        result,
        Ok(crate::services::tui_o::cutover::BodySend::Sent(Ok(_)))
    ));
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn claim_held_context_preserves_lifetime_none_guard_and_outer_site() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::tui_o::cutover::{self, BodyClaim, BodySite};
    if isolated(
        concat!(
            module_path!(),
            "::claim_held_context_preserves_lifetime_none_guard_and_outer_site"
        )
        .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
    ) {
        return;
    }
    for claimed in [true, false] {
        let _boot = cutover::test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
        let candidate = cutover::test_override::with_channels(|boot| {
            boot.unwrap().candidate(CHANNEL).unwrap().clone()
        });
        let mock = Mock::start(vec![message(9011), message(9011)]).await;
        let http = client(&mock);
        let claim = claimed.then(|| BodyClaim::new(CHANNEL, Some(ClaudeTui)));
        let (sent, context) =
            cutover::claim_then_send_held_at(BodySite::StandbyRelay, claim, || async {
                crate::services::discord::http::send_channel_message(
                    &http,
                    ChannelId::new(CHANNEL),
                    "body",
                )
                .await
            })
            .await
            .unwrap();
        assert!(matches!(sent, cutover::BodySend::Sent(Ok(_))));
        assert_eq!(candidate.sends(), (u64::from(claimed), 0));
        async {
            tokio::task::yield_now().await;
            crate::services::discord::http::edit_channel_message(
                &http,
                ChannelId::new(CHANNEL),
                MessageId::new(9011),
                "body",
            )
            .await
            .unwrap();
        }
        .await;
        assert_eq!(candidate.sends(), (u64::from(claimed), 0));
        drop(context);
        assert_eq!(candidate.sends(), (u64::from(claimed), u64::from(claimed)));
        assert_eq!(mock.requests().len(), 2);
    }
    let mock = Mock::start(vec![message(9012)]).await;
    let http = client(&mock);
    cutover::claim_then_send_at(BodySite::StandbyRelay, None, || async {
        cutover::claim_then_send_at(BodySite::StandbyRelay, None, || async {
            crate::services::discord::http::send_channel_message(
                &http,
                ChannelId::new(CHANNEL),
                "body",
            )
            .await
            .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn recovered_body_delivery_preserves_source_without_waiting_for_journal() {
    if isolated(
        concat!(
            module_path!(),
            "::recovered_body_delivery_preserves_source_without_waiting_for_journal"
        )
        .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
    ) {
        return;
    }
    use crate::services::discord::{
        inflight::InflightTurnState, make_shared_data_for_tests, recovery_engine,
    };
    use crate::services::{agent_protocol::RuntimeHandoffKind, provider::ProviderKind};
    let mock = Mock::start(vec![message(9902)]).await;
    let http = Arc::new(client(&mock));
    let shared = make_shared_data_for_tests();
    let mut row = InflightTurnState::new(
        ProviderKind::Claude,
        CHANNEL,
        None,
        7,
        8,
        9900,
        "input".into(),
        None,
        None,
        None,
        None,
        0,
    );
    row.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
    row.host_locator = Some(
        serde_json::from_value(json!({"host_kind":"tmux",
        "host_session_id":"fixture-runtime", "execution_node":"old-producer"}))
        .unwrap(),
    );
    row.tui_terminal_source_file_identity = Some((12, 34));
    row.tui_terminal_generation_mtime_ns = Some(123);
    let context = recovery_engine::RecoveryDeliveryContext::from_state(
        &shared,
        &ProviderKind::Claude,
        &row,
        None,
        7,
    )
    .unwrap();
    let delivery = recovery_engine::relay_recovered_terminal_text_to_placeholder(
        &http,
        &shared,
        ChannelId::new(CHANNEL),
        Some(MessageId::new(9900)),
        "saved provider answer",
        Some(&context),
    );
    assert_eq!(
        delivery.await,
        crate::services::discord::recovery_paths::shared::RecoveryRelayOutcome::Delivered
    );
    assert_eq!(mock.requests().len(), 1);
}

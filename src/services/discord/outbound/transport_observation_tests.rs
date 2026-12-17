use crate::services::cluster::intake_router_hook::owner_record::output;
use crate::services::discord::outbound::raw_output::test_support::Reply;
pub(in crate::services::discord) use crate::services::discord::outbound::raw_output::test_support::{
    CHANNEL, Mock, client, isolated, message, reply,
};
use crate::services::discord::outbound::raw_output;
use poise::serenity_prelude::ChannelId;
use std::time::Duration;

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

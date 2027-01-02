#[cfg(unix)]
use super::*;

#[cfg(unix)]
#[tokio::test]
async fn thread_node_reports_execution_and_keeps_the_same_text_when_cards_fail() {
    use crate::services::chat::discord_fixture::make_shared_data_for_tests;
    use crate::services::chat::{Data, test_fixtures::recorder::Recorder};
    let data = Data {
        shared: make_shared_data_for_tests(),
        token: "test".into(),
        provider: ProviderKind::Codex,
    };
    data.shared.settings.write().await.owner_user_id = Some(1);
    let thread = ChannelId::new(1479671303940000008);
    crate::services::channel_roles::config_projection::remember_thread_parent(
        thread,
        ChannelId::new(1479671303940000007),
    );
    let card = deferred_report(&Recorder::start().await, &data, thread, "node").await;
    let refused = Recorder::start_with_status(std::sync::Arc::new(|method, _| {
        (method.as_str() == "PATCH").then(|| {
            (
                axum::http::StatusCode::BAD_REQUEST,
                serde_json::json!({"code":50035,"message":"Invalid Form Body"}),
            )
        })
    }))
    .await;
    let plain = deferred_report(&refused, &data, thread, "node").await;
    let card: serde_json::Value = serde_json::from_str(&card).unwrap();
    let plain: serde_json::Value = serde_json::from_str(&plain).unwrap();
    let front = card["components"][0]["components"][0]["content"]
        .as_str()
        .unwrap();
    for text in [front, plain["content"].as_str().unwrap()] {
        assert!(
            text.contains("실행 컴퓨터")
                && text.contains("확인 불가")
                && text.contains("부모 채널"),
            "{text}"
        );
        assert!(
            !text.contains("fallback")
                && !text.contains("labels:")
                && !text.contains("147967130394")
        );
    }
    assert!(!card.to_string().contains("node-picker"));
}

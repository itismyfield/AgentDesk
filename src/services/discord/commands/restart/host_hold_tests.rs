use super::*;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};

#[tokio::test]
async fn an_undecided_threads_restart_is_refused_and_runs_no_host() {
    let (parent, child, unresolved) = (8_118_430, 8_118_431, 8_118_432);
    let _hosts =
        crate::config::session_hosts::force_for_test(Some("test-node"), &[(parent, "test-node")]);
    let _child = force_relation_for_test(child, Relation::Child { parent });
    let _held = force_relation_for_test(unresolved, Relation::Unresolved);
    let data = Data {
        shared: crate::services::chat::discord_fixture::make_shared_data_for_tests(),
        token: "restart-hold".into(),
        provider: ProviderKind::Claude,
    };
    let http = Arc::new(serenity::Http::new(""));
    for (channel, reason) in [
        (unresolved, "스레드의 부모 채널을 확인하지 못했어요."),
        (
            child,
            "채널의 현재 실행을 확인하지 못했어요. 데이터베이스 연결이 없어요.",
        ),
    ] {
        let identity = ("restart-hold", "!restart", 8_118_433);
        let replies = restart_channel_for_tests(&http, &data, ChannelId::new(channel), identity)
            .await
            .unwrap();
        assert_eq!(
            replies,
            [
                "♻ 세션 다시 시작 중…".to_string(),
                format!(
                    "♻ 세션의 실행 컴퓨터를 확인하지 못했어요. 다시 시작하지 않았어요. {reason}"
                ),
            ],
            "{channel}"
        );
    }
}

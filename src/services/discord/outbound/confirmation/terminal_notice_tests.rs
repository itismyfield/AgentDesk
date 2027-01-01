mod handle_send_contract_tests {

    use crate::services::message_outbox::source_registry::SendCallerClass;

    use crate::services::chat::outbound::send_api::handle_send_with_caller;

    async fn assert_source_gate_body(
        caller_class: SendCallerClass,
        source: &str,
        expected_status: &str,
        expected_error: &str,
    ) {
        let _runtime_root = crate::config::TestRuntimeRootGuard::new();
        let registry = crate::services::chat::outbound::registry::new_registry();
        let body = serde_json::json!({
            "target": "channel:999999999999999999",
            "content": "hi",
            "source": source,
        })
        .to_string();

        let (status, body) = handle_send_with_caller(&registry, None, &body, caller_class).await;
        assert_eq!(status, expected_status);
        let body: serde_json::Value = serde_json::from_str(&body).unwrap(); // agentdesk-audit: allow-unwrap — test response JSON should parse
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"], expected_error);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cli_caller_can_use_cli_sources_but_not_system() {
        assert_source_gate_body(
            SendCallerClass::Cli,
            "agentdesk-cli",
            "403 Forbidden",
            "channel not in role-map",
        )
        .await;
        assert_source_gate_body(
            SendCallerClass::Cli,
            "operator",
            "403 Forbidden",
            "channel not in role-map",
        )
        .await;
        assert_source_gate_body(
            SendCallerClass::Cli,
            "system",
            "403 Forbidden",
            "source not allowed for this caller",
        )
        .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dashboard_unknown_and_loopback_use_caller_specific_source_gate() {
        assert_source_gate_body(
            SendCallerClass::Dashboard,
            "dashboard",
            "403 Forbidden",
            "channel not in role-map",
        )
        .await;
        assert_source_gate_body(
            SendCallerClass::Dashboard,
            "routine-runtime",
            "403 Forbidden",
            "source not allowed for this caller",
        )
        .await;
        assert_source_gate_body(
            SendCallerClass::Unknown,
            "slo_alerter",
            "403 Forbidden",
            "source not allowed for this caller",
        )
        .await;
        assert_source_gate_body(
            SendCallerClass::LoopbackInternal,
            "routine-runtime",
            "403 Forbidden",
            "channel not in role-map",
        )
        .await;
    }
}

mod manual_delivery_api_contract_tests {
    use crate::services::chat::outbound::send_api::handle_send;

    #[tokio::test]
    async fn api_send_rejects_user_supplied_message_outbox_delivery_id_namespace() {
        let registry = crate::services::chat::outbound::registry::new_registry();

        let body = serde_json::json!({
            "target": "channel:9000",
            "content": "forged internal delivery",
            "source": "routine-runtime",
            "bot": "notify",
            "correlation_id": "message_outbox:routine-runtime:routine_input:forged",
            "semantic_event_id": "message_outbox:41:deliver"
        })
        .to_string();
        let (status, body) = handle_send(&registry, None, &body).await;
        let response: serde_json::Value = serde_json::from_str(&body).unwrap();

        assert_eq!(status, "400 Bad Request");
        assert_eq!(response["ok"], false);
        assert_eq!(
            response["error"],
            "delivery_id correlation namespace is reserved"
        );
    }
}

mod send_gate_host_tests {
    use crate::domain::ids::ChannelId;
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::outbound::send_gate;
    #[tokio::test]
    async fn provider_notice_uses_channel_owner_tool_card_credentials() {
        use crate::services::chat::discord_fixture::make_shared_data_for_tests;
        use std::sync::Arc;
        let registry = crate::services::chat::outbound::registry::new_registry();
        let first = make_shared_data_for_tests();
        let owner = make_shared_data_for_tests();
        first.settings.write().await.allowed_channel_ids = vec![41];
        owner.settings.write().await.allowed_channel_ids = vec![42];
        first
            .http
            .cached_bot_token
            .set("first-token".into())
            .unwrap();
        owner
            .http
            .cached_bot_token
            .set("owner-token".into())
            .unwrap();
        registry.register("claude".into(), Arc::clone(&first)).await;
        registry.register("claude".into(), Arc::clone(&owner)).await;
        crate::services::chat::outbound::bot_http::clients(&registry)
            .register_http(
                "claude".into(),
                crate::services::chat::outbound::bot_http::bot(&first.http).unwrap(),
            )
            .await;
        let options = send_gate::ManualOutboundOptions {
            trusted_internal_outbox: true,
            channel_owner_provider: Some(ProviderKind::Claude),
            ..Default::default()
        };
        let http =
            send_gate::resolve_manual_bot_http(&registry, "claude", ChannelId::new(42), &options)
                .await
                .unwrap();
        assert!(http.token().ends_with("owner-token"));
        first.settings.write().await.allowed_channel_ids.push(42);
        assert_eq!(
            send_gate::resolve_manual_bot_http(&registry, "claude", ChannelId::new(42), &options)
                .await
                .unwrap_err()
                .0,
            "503 Service Unavailable"
        );
        assert!(
            send_gate::resolve_manual_bot_http(
                &crate::services::chat::outbound::registry::new_registry(),
                "claude",
                ChannelId::new(42),
                &options
            )
            .await
            .is_err()
        );
    }
}

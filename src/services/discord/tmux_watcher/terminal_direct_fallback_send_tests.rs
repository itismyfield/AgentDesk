//! HTTP recording at the watcher terminal fallback boundary.

use super::*;
use crate::services::session_host;
use axum::{Json, Router, http::Method, response::IntoResponse};

async fn recording_http(app: Router) -> (Arc<serenity::Http>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = serenity::HttpBuilder::new("test-token")
        .proxy(format!("http://{}", listener.local_addr().unwrap()))
        .ratelimiter_disabled(true)
        .build();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (Arc::new(http), server)
}

fn recorded_message(channel: u64) -> axum::response::Response {
    Json(serde_json::json!({
        "id": "6737153", "channel_id": channel.to_string(), "content": "",
        "author": {"id": "1", "username": "t", "discriminator": "0001", "avatar": null},
        "timestamp": "2026-10-09T00:00:00+00:00", "edited_timestamp": null,
        "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
        "attachments": [], "embeds": [], "pinned": false, "type": 0
    }))
    .into_response()
}

#[tokio::test(flavor = "current_thread")]
async fn tui_terminal_edit_failure_does_not_post_legacy_body() {
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::cluster::stream_relay::SourceFileIdentity;
    use crate::services::discord::test_fixtures::discord_http::MockDiscord;
    use crate::services::tui_o::cutover::test_override;
    use axum::http::Method;

    const BODY: &str = "the watcher terminal body";
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let _candidates =
        test_override::force_candidates(&[(6_737_154, ClaudeTui), (6_737_155, CodexTui)]);
    let discord = MockDiscord::start_with(Arc::new(|method, _| {
        (*method == Method::PATCH).then(|| {
            (
                403,
                serde_json::json!({"message": "Missing Permissions", "code": 50013}),
            )
        })
    }))
    .await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let mut observed = Vec::new();
    for (id, kind, provider) in [
        (6_737_154, Some(ClaudeTui), ProviderKind::Claude),
        (6_737_155, Some(CodexTui), ProviderKind::Codex),
        (6_737_156, None, ProviderKind::Antigravity),
    ] {
        let channel = ChannelId::new(id);
        let session = format!("d03-watcher-{id}");
        let source = session_host::session_temp_path(&session, "jsonl");
        std::fs::write(&source, BODY).unwrap();
        let file = std::fs::File::open(&source).unwrap();
        let _binding = kind.map(|kind| test_override::bind_tui_session(&session, kind, &source));
        let claim = o_delegated_arm::watcher_body(channel, &session, &source, None);
        assert_eq!(claim.peek_o_owns_tui_output_for_channel(), Ok(false));
        let end = BODY.len() as u64;
        let (turn, key, _) =
            pinned_watcher_delivery_lease_identity(channel, 1, 1, None, &session, end, 0);
        let mut placeholder = Some(MessageId::new(id + 10));
        let mut proof = None;
        let mut visible = false;
        let mut relayed_offset = None;
        let sent = apply_watcher_direct_fallback_send(
            &discord.http,
            &shared,
            &provider,
            channel,
            &session,
            BODY,
            false,
            0,
            end,
            0,
            0,
            None,
            None,
            Some(WatcherTerminalKind::HardResult),
            true,
            false,
            false,
            false,
            &shared.delivery_lease(channel),
            turn,
            &key,
            1,
            WatcherSourceAuthority::for_test(SourceFileIdentity::from_open_file(&file), 0, 0, None),
            0,
            end,
            &None,
            &None,
            None,
            false,
            None,
            false,
            false,
            Some(claim),
            WatcherDirectFallbackLocals {
                tui_direct_anchor_terminal_body_visible: &mut visible,
                placeholder_msg_id: &mut placeholder,
                placeholder_from_restored_inflight: &mut false,
                last_edit_text: &mut String::new(),
                watcher_streaming_rollover_frozen_msg_ids: &mut Vec::new(),
                watcher_terminal_delivery_proof: &mut proof,
                completion_footer_terminal_target: &mut None,
                retry_terminal_delivery_from_offset: &mut false,
                terminal_delivery_landed_unproven: &mut false,
                tui_direct_anchor_or_lease_present_for_lifecycle: &mut false,
                watcher_direct_terminal_idle_committed: &mut false,
                last_relayed_offset: &mut relayed_offset,
                last_observed_generation_mtime_ns: &mut None,
                task_response_claim: &mut None,
            },
        )
        .await;
        let requests = discord.requests_for(id);
        let body_requests = |method: &str| {
            requests
                .iter()
                .filter(|request| request.starts_with(method) && request.contains(BODY))
                .count()
        };
        observed.push((
            provider,
            body_requests("PATCH "),
            body_requests("POST "),
            sent,
            visible,
            proof.is_some(),
            relayed_offset,
        ));
    }
    assert_eq!(
        observed,
        [
            (ProviderKind::Claude, 0, 0, false, false, false, None),
            (ProviderKind::Codex, 0, 0, false, false, false, None),
            (ProviderKind::Antigravity, 1, 1, true, true, true, Some(0)),
        ],
        "only agy can use this arm to publish a replacement body",
    );
}

/// A legacy long replace whose edit fails keeps its claimed send counted through the fallback
/// post, and lets it go once that post is done.
#[tokio::test(flavor = "current_thread")]
async fn a_failed_edit_keeps_the_claimed_send_counted_through_its_fallback_post() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::tui_o::cutover::test_override;
    use axum::http::StatusCode;
    const CHANNEL: u64 = 6_737_151;
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let _candidates = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
    let candidate = test_override::with_channels(|boot| boot?.candidate(CHANNEL).cloned());
    let candidate = candidate.unwrap();
    // The channel's Legacy sends as each post reached Discord; every edit is refused.
    let posts: Arc<std::sync::Mutex<Vec<(u64, u64)>>> = Arc::default();
    let (seen, adoption) = (posts.clone(), candidate.clone());
    let app = Router::new().fallback(axum::routing::any(move |method: Method| {
        let (seen, adoption) = (seen.clone(), adoption.clone());
        async move {
            if method == Method::PATCH {
                let refused = r#"{"message":"Missing Permissions","code":50013}"#;
                return (StatusCode::FORBIDDEN, refused).into_response();
            }
            seen.lock().unwrap().push(adoption.sends());
            recorded_message(CHANNEL)
        }
    }));
    let (http, server) = recording_http(app).await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    // No pinned transcript identity: the failed edit's range is never read as committed.
    let recheck = EditFailureRecheck {
        provider: &ProviderKind::Claude,
        tmux_session_name: "AgentDesk-claude-s1-fallback",
        expected: None,
        range_end: 1,
    };
    let mut anchor = None;
    let sent = replace_or_post_after_edit_failure(
        &http,
        &shared,
        (ChannelId::new(CHANNEL), MessageId::new(6_737_152)),
        "the fallback body",
        recheck,
        Some(BodyClaim::new(CHANNEL, Some(ClaudeTui))),
        &mut anchor,
    )
    .await;
    server.abort();
    assert!(matches!(
        sent,
        Some(Ok(WatcherDeferredReplaceOutcome::Replace(
            ReplaceLongMessageOutcome::SentFallbackAfterEditFailure { .. }
        )))
    ));
    assert_eq!(
        *posts.lock().unwrap(),
        [(1, 0)],
        "counted at the fallback post"
    );
    assert_eq!(candidate.sends(), (1, 1), "done once the post is");
}

#[tokio::test(flavor = "current_thread")]
async fn watcher_tui_long_terminal_skips_legacy_body() {
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::cluster::stream_relay::SourceFileIdentity;
    use crate::services::discord::DeliveryLeaseKey;

    const CHANNEL: u64 = 6_737_154;
    const USER: u64 = 6_737_155;
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let _candidates = crate::services::tui_o::cutover::test_override::force_candidates(&[]);
    let requests: Arc<std::sync::Mutex<Vec<Method>>> = Arc::default();
    let recorded = requests.clone();
    let app = Router::new().fallback(axum::routing::any(
        move |method: Method, body: axum::body::Bytes| {
            let recorded = recorded.clone();
            async move {
                let has_content = serde_json::from_slice::<serde_json::Value>(&body)
                    .ok()
                    .is_some_and(|json| {
                        json["content"]
                            .as_str()
                            .is_some_and(|text| !text.is_empty())
                    });
                if method == Method::POST || (method == Method::PATCH && has_content) {
                    recorded.lock().unwrap().push(method.clone());
                }
                if method == Method::DELETE {
                    return axum::http::StatusCode::NO_CONTENT.into_response();
                }
                recorded_message(CHANNEL)
            }
        },
    ));
    let (http, server) = recording_http(app).await;
    let channel = ChannelId::new(CHANNEL);
    let body = "terminal answer\n".repeat(200);
    let mut body_requests = Vec::new();
    let mut undelivered = Vec::new();
    for (provider, runtime, session) in [
        (ProviderKind::Claude, ClaudeTui, "AgentDesk-claude-d04-test"),
        (ProviderKind::Codex, CodexTui, "AgentDesk-codex-d04-test"),
    ] {
        crate::services::tmux_common::write_tmux_runtime_kind_marker(session, runtime).unwrap();
        for (controller, anchor) in [
            (false, Some(MessageId::new(6_737_156))),
            (true, Some(MessageId::new(6_737_156))),
            (false, None),
        ] {
            let shared = crate::services::discord::make_shared_data_for_tests();
            let turn = TurnKey::new(channel, USER, shared.restart.current_generation);
            let claim = BodyClaim::tmux(CHANNEL, Some(session));
            assert_eq!(claim.peek(), Ok(false), "exercise the Legacy fallback");
            let mut placeholder = anchor;
            let mut proof = None;
            let mut visible = false;
            let mut relayed = None;
            let mut idle = false;
            let mut retry = false;
            let mut unproven = false;
            let mut footer = None;
            let sent = apply_watcher_direct_fallback_send(
                &http,
                &shared,
                &provider,
                channel,
                session,
                &body,
                false,
                10,
                100,
                10,
                0,
                None,
                None,
                None,
                true,
                true,
                controller,
                true,
                &shared.delivery_lease(channel),
                turn,
                &DeliveryLeaseKey::from(turn),
                1,
                WatcherSourceAuthority::for_test(
                    SourceFileIdentity::Unavailable,
                    read_generation_file_mtime_ns(session),
                    shared.relay_frontier_token(channel).reset_incarnation,
                    None,
                ),
                10,
                100,
                &None,
                &None,
                None,
                false,
                None,
                false,
                false,
                Some(claim),
                WatcherDirectFallbackLocals {
                    tui_direct_anchor_terminal_body_visible: &mut visible,
                    placeholder_msg_id: &mut placeholder,
                    placeholder_from_restored_inflight: &mut false,
                    last_edit_text: &mut String::new(),
                    watcher_streaming_rollover_frozen_msg_ids: &mut Vec::new(),
                    watcher_terminal_delivery_proof: &mut proof,
                    completion_footer_terminal_target: &mut footer,
                    retry_terminal_delivery_from_offset: &mut retry,
                    terminal_delivery_landed_unproven: &mut unproven,
                    tui_direct_anchor_or_lease_present_for_lifecycle: &mut false,
                    watcher_direct_terminal_idle_committed: &mut idle,
                    last_relayed_offset: &mut relayed,
                    last_observed_generation_mtime_ns: &mut None,
                    task_response_claim: &mut None,
                },
            )
            .await;
            body_requests.push((
                runtime,
                controller,
                anchor.is_some(),
                std::mem::take(&mut *requests.lock().unwrap()),
            ));
            undelivered.push(
                !sent && !visible && !idle && !retry && !unproven
                    && placeholder == anchor && proof.is_none() && relayed.is_none()
                    && footer.is_none() && shared.committed_relay_offset(channel) == 0
                    && dr::read_record(&provider, CHANNEL).is_none()
                    && !crate::services::discord::outbound::completed_turn_ledger::settled_user_msg_ids(
                        &provider, CHANNEL,
                    ).contains(&USER),
            );
        }
    }
    server.abort();
    assert!(
        body_requests
            .iter()
            .all(|(_, _, _, requests)| requests.is_empty()),
        "unexpected POST or body PATCH (runtime, controller, anchor, requests): {body_requests:?}"
    );
    assert!(
        undelivered.into_iter().all(|kept| kept),
        "no delivery evidence may be synthesized"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn watcher_terminal_fallback_arms_record_their_census_sites() {
    use crate::services::cluster::stream_relay::SourceFileIdentity;
    use crate::services::discord::DeliveryLeaseKey;
    use crate::services::discord::outbound::raw_output::test_support as recording;
    use axum::http::{StatusCode, Uri};
    if recording::isolated(
        concat!(
            module_path!(),
            "::watcher_terminal_fallback_arms_record_their_census_sites"
        )
        .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
    ) {
        return;
    }
    const REFUSED: u64 = 6_737_172;
    let log = recording::journal().await;
    let _candidates = crate::services::tui_o::cutover::test_override::force_candidates(&[]);
    let app = Router::new().fallback(axum::routing::any(
        move |method: Method, uri: Uri| async move {
            let channel = uri
                .path()
                .split("/channels/")
                .nth(1)
                .and_then(|rest| rest.split('/').next());
            let channel: u64 = channel.and_then(|id| id.parse().ok()).unwrap_or_default();
            if method == Method::DELETE {
                return StatusCode::NO_CONTENT.into_response();
            }
            if method == Method::PATCH && channel == REFUSED {
                let refused = r#"{"message":"Missing Permissions","code":50013}"#;
                return (StatusCode::FORBIDDEN, refused).into_response();
            }
            recorded_message(channel)
        },
    ));
    let (http, server) = recording_http(app).await;
    let long = "terminal answer\n".repeat(200);
    let mut observed = Vec::new();
    for (id, placeholder, controller, body, expected) in [
        (6_737_170, false, false, "terminal answer", vec!["W01a"]),
        (6_737_171, true, false, "terminal answer", vec!["W01b"]),
        (
            REFUSED,
            true,
            false,
            "terminal answer",
            vec!["W01b", "W01c"],
        ),
        (6_737_173, true, true, "terminal answer", vec!["W01d"]),
        (6_737_174, true, true, long.as_str(), vec!["W01e"]),
        (6_737_175, true, false, long.as_str(), vec!["W01f"]),
    ] {
        let channel = ChannelId::new(id);
        let session = format!("census-w01-{id}");
        let shared = crate::services::discord::make_shared_data_for_tests();
        let turn = TurnKey::new(channel, id + 1, shared.restart.current_generation);
        let mut placeholder = placeholder.then(|| MessageId::new(id + 10));
        let full_body = body.len() > 2_000;
        apply_watcher_direct_fallback_send(
            &http,
            &shared,
            &ProviderKind::Antigravity,
            channel,
            &session,
            body,
            false,
            10,
            100,
            10,
            0,
            None,
            None,
            None,
            true,
            full_body,
            controller,
            false,
            &shared.delivery_lease(channel),
            turn,
            &DeliveryLeaseKey::from(turn),
            1,
            WatcherSourceAuthority::for_test(
                SourceFileIdentity::Unavailable,
                read_generation_file_mtime_ns(&session),
                shared.relay_frontier_token(channel).reset_incarnation,
                None,
            ),
            10,
            100,
            &None,
            &None,
            None,
            false,
            None,
            false,
            false,
            Some(BodyClaim::tmux(id, Some(session.as_str()))),
            WatcherDirectFallbackLocals {
                tui_direct_anchor_terminal_body_visible: &mut false,
                placeholder_msg_id: &mut placeholder,
                placeholder_from_restored_inflight: &mut false,
                last_edit_text: &mut String::new(),
                watcher_streaming_rollover_frozen_msg_ids: &mut Vec::new(),
                watcher_terminal_delivery_proof: &mut None,
                completion_footer_terminal_target: &mut None,
                retry_terminal_delivery_from_offset: &mut false,
                terminal_delivery_landed_unproven: &mut false,
                tui_direct_anchor_or_lease_present_for_lifecycle: &mut false,
                watcher_direct_terminal_idle_committed: &mut false,
                last_relayed_offset: &mut None,
                last_observed_generation_mtime_ns: &mut None,
                task_response_claim: &mut None,
            },
        )
        .await;
        recording::flushed().await;
        let sites: std::collections::BTreeSet<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|row| row["kind"] == "target" && row["channel"] == id)
            .map(|row| row["census"]["site"].as_str().unwrap_or("").to_owned())
            .collect();
        observed.push((id, sites.into_iter().collect::<Vec<_>>()));
        assert_eq!(observed.last().unwrap().1, expected, "{observed:?}");
    }
    server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn placeholder_suppression_body_edits_record_the_w05_census_site() {
    use crate::services::discord::outbound::raw_output::test_support as recording;
    use axum::http::{StatusCode, Uri};
    if recording::isolated(
        concat!(
            module_path!(),
            "::placeholder_suppression_body_edits_record_the_w05_census_site"
        )
        .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
    ) {
        return;
    }
    let log = recording::journal().await;
    let app = Router::new().fallback(axum::routing::any(
        move |method: Method, uri: Uri| async move {
            if method == Method::DELETE {
                return StatusCode::NO_CONTENT.into_response();
            }
            let channel = uri
                .path()
                .split("/channels/")
                .nth(1)
                .and_then(|rest| rest.split('/').next())
                .and_then(|id| id.parse().ok())
                .unwrap_or_default();
            recorded_message(channel)
        },
    ));
    let (http, server) = recording_http(app).await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    for (id, decision, class) in [
        (
            6_737_180,
            PlaceholderSuppressDecision::Preserve {
                reason: "census",
                cleaned_body: "partial answer".to_owned(),
            },
            "LegacyBody",
        ),
        (
            6_737_181,
            PlaceholderSuppressDecision::Edit("partial answer\n\nsuppressed".to_owned(), true),
            "LegacyBody",
        ),
        (
            6_737_182,
            PlaceholderSuppressDecision::Edit("suppressed".to_owned(), false),
            "NonBody",
        ),
    ] {
        apply_placeholder_suppression(
            &http,
            ChannelId::new(id),
            &shared,
            &ProviderKind::Claude,
            "census-w05",
            Some(MessageId::new(id + 10)),
            PlaceholderSuppressOrigin::TaskNotificationTerminal,
            decision,
            None,
        )
        .await;
        recording::flushed().await;
        let rows: Vec<serde_json::Value> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|row| row["kind"] == "target" && row["channel"] == id)
            .collect();
        assert!(!rows.is_empty(), "{id}: the edit is journalled");
        assert!(
            rows.iter().all(|row| row["op"] == "EDIT"
                && row["census"]["site"] == "W05"
                && row["census"]["output_class"] == class),
            "{id}: {rows:?}"
        );
    }
    server.abort();
}

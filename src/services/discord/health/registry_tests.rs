use super::*;
use std::path::Path;

#[tokio::test]
async fn utility_bot_user_id_cache_rejects_stale_http_after_reload() {
    let registry = HealthRegistry::new();
    let role = UtilityBotRole::Command;
    let runtime = registry.utility_bot(role);
    assert_eq!(
        registry.utility_bot_user_id_resolution(role).await,
        UtilityBotUserIdResolution::Unconfigured
    );
    registry
        .set_utility_bot_http_for_tests(role, Arc::new(serenity::Http::new("Bot old-token")))
        .await;
    let old = runtime.client().clone();
    registry
        .set_utility_bot_http_for_tests(role, Arc::new(serenity::Http::new("Bot new-token")))
        .await;
    old.user_id.set(11).unwrap();
    assert!(runtime.client().user_id.get().is_none());
    registry.set_utility_bot_user_id_for_tests(role, 22).await;
    assert_eq!(registry.utility_bot_user_id(role).await, Some(22));
}

#[cfg(unix)]
#[tokio::test]
async fn accept_card_uses_the_requesting_channels_bot() {
    use axum::http::Method;
    use serde_json::{Value, json};

    use crate::services::agents::delegation::{
        CardOrigin, Click, Delegation, DelegationOrigin, parse_click,
    };
    use crate::services::discord::{
        delegation_card::post_accept_card, gateway_context_for_test, make_shared_data_for_tests,
        test_fixtures::discord_http::MockDiscord, tui_prompt_relay::relay_e2e::discord_mock,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let delegation = Delegation {
        origin: DelegationOrigin::parse("dlg:101:0123456789abcdef:worker").unwrap(),
        requester_provider: ProviderKind::Claude,
    };
    let channel = delegation.origin.requester_channel;
    let provider = delegation.requester_provider.as_str();
    let registry = HealthRegistry::new();
    let other_bot = await_within(
        MockDiscord::start_with(Arc::new(|method, _| {
            (*method == Method::POST).then(|| {
                (
                    403,
                    json!({"code": 50013, "message": "Missing Permissions"}),
                )
            })
        })),
        WAIT_CAP,
    )
    .await;
    let owner_bot = await_within(MockDiscord::start(), WAIT_CAP).await;
    let (_, gateway, server) = await_within(
        discord_mock::start(discord_mock::DiscordMockState::new()),
        WAIT_CAP,
    )
    .await;

    for (bot, token, allowed_channel) in [
        (&other_bot, "other-bot-token", 102),
        (&owner_bot, "owner-bot-token", channel),
    ] {
        let http = Arc::new(
            serenity::HttpBuilder::new(token)
                .proxy(format!("http://127.0.0.1:{}", bot.port))
                .ratelimiter_disabled(true)
                .build(),
        );
        let ctx = await_within(
            gateway_context_for_test(http.clone(), gateway.clone()),
            WAIT_CAP,
        )
        .await;
        let shared = make_shared_data_for_tests();
        shared.settings.write().await.allowed_channel_ids = vec![allowed_channel];
        shared.http.cached_serenity_ctx.set(ctx).unwrap();
        registry.register(provider.to_owned(), shared).await;
        registry.register_http(provider.to_owned(), http).await;
    }
    server.abort();

    let result = await_within(post_accept_card(&registry, &delegation, 103), WAIT_CAP).await;

    let post = format!("POST /api/v10/channels/{channel}/messages ");
    let other_requests = other_bot.requests_for(channel);
    assert_eq!(
        other_requests
            .iter()
            .filter(|call| call.starts_with(&post))
            .count(),
        0,
        "the non-owning bot received a card POST"
    );
    let owner_requests = owner_bot.requests_for(channel);
    let payloads: Vec<_> = owner_requests
        .iter()
        .filter_map(|call| call.strip_prefix(&post))
        .collect();
    assert_eq!(
        payloads.len(),
        1,
        "the channel owner must receive one card POST"
    );
    result.expect("post the accept card");

    let payload: Value = serde_json::from_str(payloads[0]).unwrap();
    let buttons = payload["components"][0]["components"].as_array().unwrap();
    assert_eq!(buttons.len(), 2);
    for (label, click) in [("상태", Click::Status), ("중단", Click::Stop)] {
        assert!(
            buttons.iter().any(|button| {
                button["label"] == label
                    && button["custom_id"].as_str().and_then(parse_click)
                        == Some((click, CardOrigin::Minted(delegation.origin.clone())))
            }),
            "missing {label} button for the delegation origin"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn background_subagent_card_completes_and_resume_reuses_its_thread() {
    use poise::serenity_prelude::MessageId;
    use serde_json::json;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::services::discord::subagent_card::{Tail, connect_card};
    use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
    use crate::test_support::wait::{WAIT_CAP, await_within};

    const MAIN: u64 = 871_401;
    const SOURCE: u64 = 871_402;
    const FIRST: u64 = 871_411;
    const AT: &str = "2026-12-05T14:08:00Z";
    let posts = AtomicU64::new(FIRST);
    let mock = await_within(
        MockDiscord::start_with(Arc::new(move |method, path| {
            let channel = |id, kind, parent: Option<u64>| {
                (200, json!({"id":id, "type":kind, "parent_id":parent, "guild_id":"42", "name":"test"}))
            };
            match (method.as_str(), path) {
                ("GET", "/api/v10/channels/871401") => Some(channel(MAIN, 0, None)),
                ("GET", "/api/v10/channels/871402") => Some(channel(SOURCE, 11, Some(MAIN))),
                ("GET", "/api/v10/channels/871411") =>
                    Some((404, json!({"code":10003, "message":"Unknown Channel"}))),
                ("POST", "/api/v10/channels/871401/messages") =>
                    Some((200, message_json(posts.fetch_add(1, Ordering::Relaxed), MAIN, 44, "", AT))),
                ("POST", "/api/v10/channels/871401/messages/871411/threads") =>
                    Some(channel(FIRST, 11, Some(MAIN))),
                _ => None,
            }
        })),
        WAIT_CAP,
    ).await;
    let dir = tempfile::tempdir().unwrap();
    let mut transcript = tempfile::NamedTempFile::with_suffix_in(".jsonl", dir.path()).unwrap();
    let children = transcript.path().with_extension("").join("subagents");
    std::fs::create_dir_all(&children).unwrap();
    let mut child = std::fs::File::create(children.join("agent-child.jsonl")).unwrap();
    for row in [
        json!({"type":"fork-context-ref","parentSessionId":"parent","agentId":"child"}),
        json!({"type":"assistant","timestamp":"2026-12-05T14:07:59Z","message":{"content":[{"type":"tool_use","name":"Agent","input":{}}]}}),
        json!({"type":"user","message":{"content":"private prompt"}}),
        json!({"type":"assistant","sessionId":"other","message":{"content":"wrong parent"}}),
        json!({"type":"assistant","agentId":"other","message":{"content":"wrong child"}}),
    ] {
        writeln!(child, "{row}").unwrap();
    }
    writeln!(
        child,
        "{}",
        json!({"type":"assistant", "sessionId":"parent", "agentId":"child","message":{"content":[
            {"type":"tool_use","name":"Read","input":{"file_path":"sample.rs"}},
            {"type":"thinking","thinking":"hidden"},
            {"type":"text","text":"first reply"}
        ]}})
    )
    .unwrap();
    let ack = |tool: &str, result: serde_json::Value| {
        json!({
            "timestamp": AT, "sessionId":"parent", "type":"user", "message":{"content":[{"type":"tool_result","tool_use_id":tool}]},
            "toolUseResult":result,
        })
    };
    let completion = |id: &str, tool: &str, status: &str| {
        json!({
            "timestamp":AT,"type":"user","uuid":id,"isMeta":true,
            "message":{"content":format!("<task-notification><task-id>child</task-id><tool-use-id>{tool}</tool-use-id><status>{status}</status><usage><tool_uses>3</tool_uses><duration_ms>4000</duration_ms></usage></task-notification>")}
        })
    };
    let launch = ack(
        "launch",
        json!({"status":"async_launched","agentId":"child","description":"Scout"}),
    );
    let done = completion("first-completion", "launch", "completed");
    writeln!(transcript, "{launch}\n{launch}\n{done}").unwrap();
    let since = AT.parse().unwrap();
    let mut tail = Tail::default();
    await_within(
        tail.tick(&mock.http, ChannelId::new(SOURCE), transcript.path(), since),
        WAIT_CAP,
    )
    .await
    .unwrap();
    let main = ChannelId::new(MAIN);
    let first = MessageId::new(FIRST);
    let user = serenity::UserId::new(7);
    let (left, right) = await_within(
        async {
            tokio::join!(
                connect_card(&mock.http, main, first, user),
                connect_card(&mock.http, main, first, user)
            )
        },
        WAIT_CAP,
    )
    .await;
    assert_eq!(left.unwrap().get(), FIRST);
    assert_eq!(right.unwrap().get(), FIRST);

    let relayed = || {
        mock.successful_requests_for(FIRST)
            .into_iter()
            .filter_map(|call| {
                let body = call.strip_prefix("POST /api/v10/channels/871411/messages ")?;
                let payload: serde_json::Value = serde_json::from_str(body).unwrap();
                Some(payload["content"].as_str().unwrap().to_owned())
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(relayed(), ["-# ▸ Read  sample.rs  ·", "first reply"]);
    assert!(
        mock.successful_requests_for(FIRST)
            .iter()
            .any(|call| call.starts_with("PUT /api/v10/channels/871411/thread-members/7 "))
    );
    assert!(crate::services::discord::subagent_card::is_output_thread(
        ChannelId::new(FIRST)
    ));
    let queued = ack("message", json!({"success":true,"queuedForAgent":true}));
    let resume = ack("resume", json!({"success":true,"resumedAgentId":"child"}));
    let failed = completion("second-completion", "resume", "failed");
    writeln!(transcript, "{queued}\n{resume}\n{done}").unwrap();
    let long = "가".repeat(2200);
    write!(
        child,
        "{}",
        json!({"type":"assistant","message":{"content":long}})
    )
    .unwrap();
    let tick = tail.tick(&mock.http, ChannelId::new(SOURCE), transcript.path(), since);
    await_within(tick, WAIT_CAP).await.unwrap();
    await_within(connect_card(&mock.http, main, first, user), WAIT_CAP)
        .await
        .unwrap();
    assert_eq!(relayed().len(), 2);
    writeln!(child).unwrap();
    for _ in 0..2 {
        let tick = tail.tick(&mock.http, ChannelId::new(SOURCE), transcript.path(), since);
        await_within(tick, WAIT_CAP).await.unwrap();
    }
    await_within(connect_card(&mock.http, main, first, user), WAIT_CAP)
        .await
        .unwrap();
    let replies = relayed();
    assert_eq!(replies.len(), 4);
    assert!(replies.iter().all(|s| s.encode_utf16().count() <= 2000));
    assert_eq!(replies[2..].concat(), long);
    writeln!(transcript, "{failed}").unwrap();
    await_within(
        tail.tick(&mock.http, ChannelId::new(SOURCE), transcript.path(), since),
        WAIT_CAP,
    )
    .await
    .unwrap();
    let reused = await_within(
        connect_card(&mock.http, main, MessageId::new(FIRST + 1), user),
        WAIT_CAP,
    )
    .await;
    assert_eq!(reused.unwrap().get(), FIRST);
    assert_eq!(relayed(), replies);

    let calls = mock.successful_requests_for(MAIN);
    assert!(
        calls.iter().all(|call| {
            call.starts_with("GET ")
                || call.starts_with("POST /api/v10/channels/871401/messages ")
                || call.starts_with("POST /api/v10/channels/871401/messages/871411/threads ")
                || call.starts_with("PATCH ")
        }),
        "{calls:?}"
    );
    let posts = calls
        .iter()
        .filter_map(|request| request.strip_prefix("POST /api/v10/channels/871401/messages "))
        .collect::<Vec<_>>();
    assert_eq!(posts.len(), 2, "{calls:?}");
    for body in posts {
        let payload: serde_json::Value = serde_json::from_str(body).unwrap();
        let parts = &payload["components"][0]["components"];
        assert!(parts[0]["content"].as_str().unwrap().contains("진행 중"));
        let button = &parts[1]["components"][0];
        assert_eq!(
            button["custom_id"],
            format!(
                "{}:{SOURCE}",
                crate::services::discord::subagent_card::CONNECT
            )
        );
        assert_eq!(button["label"], "스레드 연결");
    }
    let edits: Vec<_> = calls
        .iter()
        .filter(|call| call.starts_with("PATCH ") && !call.contains("연결됨"))
        .collect();
    assert_eq!(edits.len(), 2, "{calls:?}");
    for (path, status, usage) in [
        (
            "PATCH /api/v10/channels/871401/messages/871411 ",
            "완료",
            Some("도구 3회 · 4초"),
        ),
        (
            "PATCH /api/v10/channels/871401/messages/871412 ",
            "실패",
            Some("도구 3회 · 4초"),
        ),
    ] {
        assert!(
            edits.iter().any(|call| {
                call.starts_with(path)
                    && call.contains(status)
                    && usage.is_none_or(|summary| call.contains(summary))
                    && (status == "완료" || !call.contains("완료"))
            }),
            "{calls:?}"
        );
    }
    let threads: Vec<_> = calls
        .iter()
        .filter(|call| call.starts_with("POST /api/v10/channels/871401/messages/871411/threads "))
        .collect();
    assert_eq!(threads.len(), 1);
    assert!(threads[0].contains(r#""name":"Scout""#), "{threads:?}");
    assert!(
        mock.successful_requests_for(SOURCE)
            .iter()
            .all(|call| call.starts_with("GET "))
    );
}

#[cfg(unix)]
mod subagent_card_regressions {
    use super::*;
    use crate::services::discord::subagent_card::Tail;
    use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use serde_json::{Value, json};
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    const AT: &str = "2026-12-05T14:08:00Z";

    async fn discord(channel: u64, fail: Option<&'static str>) -> MockDiscord {
        let calls = AtomicU64::new(0);
        let failed = AtomicBool::new(false);
        let unknown = AtomicBool::new(false);
        await_within(
            MockDiscord::start_with(Arc::new(move |method, path| {
                let root = format!("/api/v10/channels/{channel}");
                let messages = format!("{root}/messages");
                let message =
                    |id| message_json(id, channel, 44, "**백그라운드 서브에이전트 · 진행 중**", AT);
                let verb = method.as_str();
                if fail == Some("deleted")
                    && verb == "PATCH"
                    && path == format!("{messages}/871491")
                {
                    return Some((404, json!({"code":10008,"message":"Unknown Message"})));
                }
                if fail == Some("unavailable") && verb == "PATCH" {
                    return Some((503, json!({"code":0,"message":"Service Unavailable"})));
                }
                if fail == Some(verb)
                    && path.starts_with(&messages)
                    && !failed.swap(true, Ordering::Relaxed)
                {
                    return Some((403, json!({"code":50013,"message":"Missing Permissions"})));
                }
                match verb {
                    "GET" if path == root => Some((
                        200,
                        json!({"id":channel,"type":0,"guild_id":"42","name":"test"}),
                    )),
                    "GET" if path.ends_with("/users/@me") => Some((
                        200,
                        json!({"id":"44","username":"bot","discriminator":"0001","bot":true}),
                    )),
                    "GET" if path == messages => Some((200, json!([]))),
                    "GET" if path == format!("{messages}/871491") => {
                        let mut card = message(871491);
                        if fail == Some("boxed") {
                            card["content"] = json!("");
                            card["components"] = json!([{"type":17,"components":[
                                {"type":10,"content":"**Scout**\n-# 백그라운드 서브에이전트 · 기다리는 중 · <t:1:R>"},
                                {"type":1,"components":[{"type":2,"style":1,"custom_id":"kept","label":"연결됨"}]}]}]);
                        }
                        if unknown.load(Ordering::Relaxed) {
                            card["content"] = json!("**백그라운드 서브에이전트 · 알 수 없음**");
                            card["edited_timestamp"] = json!(chrono::Utc::now());
                        }
                        Some((200, card))
                    }
                    "PATCH" if fail == Some("PATCH") && path == format!("{messages}/871491") => {
                        unknown.store(true, Ordering::Relaxed);
                        Some((200, message(871491)))
                    }
                    "POST" if path == messages => {
                        Some((200, message(871491 + calls.fetch_add(1, Ordering::Relaxed))))
                    }
                    _ => None,
                }
            })),
            WAIT_CAP,
        )
        .await
    }

    fn append(file: &mut tempfile::NamedTempFile, tool: &str, at: &str, result: Value) {
        writeln!(file, "{}", json!({"sessionId":"parent","timestamp":at,"type":"user",
            "message":{"content":[{"type":"tool_result","tool_use_id":tool}]},"toolUseResult":result})).unwrap();
    }

    fn launch(file: &mut tempfile::NamedTempFile) {
        append(
            file,
            "first",
            AT,
            json!({"status":"async_launched","agentId":"child"}),
        );
    }

    async fn tick(tail: &mut Tail, mock: &MockDiscord, channel: u64, path: &Path) -> bool {
        await_within(
            tail.tick(
                &mock.http,
                ChannelId::new(channel),
                path,
                AT.parse().unwrap(),
            ),
            WAIT_CAP,
        )
        .await
        .is_ok()
    }

    fn task_notification(at: &str, uuid: &str, origin: Value, body: &str) -> Value {
        json!({
            "timestamp": at, "type": "user", "uuid": uuid, "origin": origin,
            "message": {"content": format!("<task-notification><task-id>child</task-id>{body}</task-notification>")}
        })
    }

    fn card_writes(mut requests: Vec<String>) -> Vec<String> {
        requests.retain(|call| !call.starts_with("GET "));
        requests
    }

    #[tokio::test]
    async fn subagent_card_finishes_on_native_notice_after_waiting() {
        let channel = 871_490;
        let mock = discord(channel, None).await;
        let mut parent = tempfile::NamedTempFile::new().unwrap();
        let mut tail = Tail::default();
        launch(&mut parent);
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        let running = card_writes(mock.requests_for(channel));
        assert_eq!(running.len(), 1, "{running:?}");
        assert!(running[0].starts_with("POST") && running[0].contains("진행 중"));

        let origin = json!({"kind": "task-notification", "producer": "session-task"});
        let waiting = task_notification(
            "2026-12-05T14:08:01Z",
            "waiting",
            origin.clone(),
            "<tool-use-id>first</tool-use-id><status>completed</status><summary>Agent \"Scout\" is waiting on its own background work</summary>",
        );
        writeln!(parent, "{waiting}").unwrap();
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        let calls = card_writes(mock.requests_for(channel));
        assert_eq!(calls.len(), 2, "waiting should edit once: {calls:?}");
        assert!(calls[1].contains("기다리는 중") && !calls[1].contains("완료"));

        let finished = task_notification(
            "2026-12-05T14:08:02Z",
            "finished",
            origin,
            "<status>completed</status><summary>Agent \"Scout\" finished</summary>",
        );
        writeln!(parent, "{finished}").unwrap();
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        let calls = card_writes(mock.requests_for(channel));
        assert_eq!(calls.len(), 3, "finished should edit once: {calls:?}");
        assert!(calls[2].starts_with("PATCH") && calls[2].contains("/messages/871491"));
        assert!(calls[2].contains("완료"));
    }

    #[tokio::test]
    async fn subagent_card_ignores_human_task_notification_text() {
        let channel = 871_493;
        let mock = discord(channel, None).await;
        let mut parent = tempfile::NamedTempFile::new().unwrap();
        let mut tail = Tail::default();
        launch(&mut parent);
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        let spoof = task_notification(
            "2026-12-05T14:08:01Z",
            "human",
            json!({"kind": "human"}),
            "<tool-use-id>first</tool-use-id><status>completed</status><summary>Agent \"Scout\" finished</summary>",
        );
        writeln!(parent, "{spoof}").unwrap();
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        let calls = card_writes(mock.requests_for(channel));
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].starts_with("POST") && calls[0].contains("진행 중"));
    }

    #[tokio::test]
    async fn subagent_card_finishes_from_child_rollout_before_parent_notice_and_reopens() {
        use crate::services::discord::status_panel_orphan_store::subagent_cards;
        let _root = crate::config::TestRuntimeRootGuard::new();
        let channel = 871_481;
        let token = "child-rollout-before-parent".to_owned();
        let mock = discord(channel, None).await;
        let dir = tempfile::tempdir().unwrap();
        let mut parent = tempfile::NamedTempFile::with_suffix_in(".jsonl", dir.path()).unwrap();
        let children = parent.path().with_extension("").join("subagents");
        std::fs::create_dir_all(&children).unwrap();
        launch(&mut parent);
        let mut tail = Tail::for_bot(token.clone());
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);

        std::fs::write(children.join("agent-child.jsonl"), format!("{}\n", json!({
            "sessionId":"parent","agentId":"child","timestamp":"2026-12-05T14:08:01Z","type":"assistant",
            "message":{"stop_reason":"end_turn"}
        }))).unwrap();
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        assert!(mock.successful_requests_for(channel).iter().any(|call| {
            call.starts_with("PATCH ")
                && call.contains("/messages/871491 ")
                && call.contains("완료")
        }));
        assert_eq!(subagent_cards(&token), [(channel, 871491)]);

        append(
            &mut parent,
            "resumed",
            "2026-12-05T14:08:02Z",
            json!({"success":true,"resumedAgentId":"child"}),
        );
        notice(
            &mut parent,
            "late",
            "first",
            "2026-12-05T14:08:03Z",
            "completed",
        );
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        let calls = card_writes(mock.successful_requests_for(channel));
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert!(calls[1].contains("/messages/871491") && calls[1].contains("완료"));
        assert!(calls[2].starts_with("POST") && calls[2].contains("진행 중"));
        assert_eq!(subagent_cards(&token), [(channel, 871492)]);
        let running = card_writes(mock.requests_for(channel));
        let late = task_notification(
            "2026-12-05T14:08:03.500Z",
            "late-native",
            json!({"kind": "task-notification", "producer": "session-task"}),
            "<status>completed</status><summary>Agent \"Scout\" finished</summary>",
        );
        writeln!(parent, "{late}").unwrap();
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        assert_eq!(
            card_writes(mock.requests_for(channel)),
            running,
            "late native notice edited the resumed card"
        );

        notice(
            &mut parent,
            "second-completion",
            "resumed",
            "2026-12-05T14:08:04Z",
            "killed",
        );
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        let calls = card_writes(mock.requests_for(channel));
        let new_writes = calls.strip_prefix(running.as_slice()).unwrap();
        let [edit] = new_writes else {
            panic!("expected one new card edit: {new_writes:?}");
        };
        assert!(edit.starts_with("PATCH") && edit.contains("/messages/871492"));
        assert!(edit.contains("멈춤"));
        assert!(subagent_cards(&token).is_empty());
    }

    #[tokio::test]
    async fn subagent_card_stays_running_while_child_waits_on_its_own_work() {
        use crate::services::discord::status_panel_orphan_store::subagent_cards;
        let _root = crate::config::TestRuntimeRootGuard::new();
        let token = "child-waits-on-background".to_owned();
        for (channel, ended_first) in [(871_494, true), (871_495, false)] {
            let mock = discord(channel, None).await;
            let dir = tempfile::tempdir().unwrap();
            let mut parent = tempfile::NamedTempFile::with_suffix_in(".jsonl", dir.path()).unwrap();
            let children = parent.path().with_extension("").join("subagents");
            std::fs::create_dir_all(&children).unwrap();
            let start = if ended_first {
                json!({"status":"async_launched","agentId":"child"})
            } else {
                json!({"success":true,"resumedAgentId":"child"})
            };
            append(&mut parent, "first", AT, start);
            let mut tail = Tail::for_bot(token.clone());
            assert!(tick(&mut tail, &mock, channel, parent.path()).await);
            let ended = json!({"sessionId":"parent","agentId":"child","type":"assistant",
                "timestamp":"2026-12-05T14:08:01Z","message":{"stop_reason":"end_turn"}});
            std::fs::write(children.join("agent-child.jsonl"), format!("{ended}\n")).unwrap();
            if ended_first {
                assert!(tick(&mut tail, &mock, channel, parent.path()).await);
            }
            assert_eq!(subagent_cards(&token), [(channel, 871491)]);
            let origin = json!({"kind":"task-notification"});
            let waiting = task_notification(
                "2026-12-05T14:08:02Z",
                "waiting",
                origin.clone(),
                "<tool-use-id>first</tool-use-id><status>completed</status><summary>Agent \"Scout\" is waiting on its own background work</summary>",
            );
            writeln!(parent, "{waiting}").unwrap();
            for _ in 0..2 {
                assert!(tick(&mut tail, &mock, channel, parent.path()).await);
            }
            let calls = card_writes(mock.successful_requests_for(channel));
            assert!(calls.last().unwrap().contains("기다리는 중"), "{calls:?}");
            assert_eq!(subagent_cards(&token), [(channel, 871491)]);

            let failed = task_notification(
                "2026-12-05T14:08:03Z",
                "failed",
                origin,
                "<status>failed</status><summary>Agent \"Scout\" failed</summary>",
            );
            writeln!(parent, "{failed}").unwrap();
            assert!(tick(&mut tail, &mock, channel, parent.path()).await);
            let calls = card_writes(mock.successful_requests_for(channel));
            let looks = calls
                .iter()
                .map(|call| {
                    let body: Value =
                        serde_json::from_str(&call[call.find('{').unwrap()..]).unwrap();
                    assert!(body.get("content").is_none(), "{call}");
                    assert_eq!(body["flags"], (1 << 15) | 4, "{call}");
                    let card = &body["components"][0];
                    let parts = &card["components"];
                    assert_eq!(
                        (&card["type"], &parts[1]["components"][0]["label"]),
                        (&json!(17), &json!("스레드 연결"))
                    );
                    let text = parts[0]["content"].as_str().unwrap();
                    let (title, small) = text.split_once("\n-# ").unwrap();
                    assert!(title.starts_with("**") && title.ends_with("**"), "{text}");
                    let status = small.split(" · ").nth(1).unwrap().to_owned();
                    (status, card["accent_color"].as_u64().unwrap())
                })
                .collect::<Vec<_>>();
            let mut expected = vec![
                ("진행 중", 0x3498DB),
                ("완료", 0x2ECC71),
                ("기다리는 중", 0x95A5A6),
                ("실패", 0xE74C3C),
            ];
            if !ended_first {
                expected.remove(1);
            }
            let expected: Vec<_> = expected
                .into_iter()
                .map(|(s, c)| (s.to_owned(), c))
                .collect();
            assert_eq!(looks, expected);
            assert!(subagent_cards(&token).is_empty());
        }
    }

    #[tokio::test]
    async fn connecting_an_existing_subagent_thread_adds_the_clicker_and_disables_the_button() {
        use crate::services::discord::subagent_card::{CONNECT, connect_card};
        for boxed in [true, false] {
            let marker = if boxed {
                format!("{CONNECT}:871498")
            } else {
                CONNECT.to_owned()
            };
            let row = json!({"type":1,"components":[{"type":2,"style":1,
                "custom_id":marker,"label":"스레드 연결"}]});
            let text = json!({"type":10,"content":"**Scout**"});
            let components = if boxed {
                json!([{"type":17,"accent_color":7,"components":[text,row]}])
            } else {
                json!([row])
            };
            let mock = await_within(
                MockDiscord::start_with(Arc::new(move |method, path| {
                    if method.as_str() != "GET" {
                        return None;
                    }
                    if path == "/api/v10/channels/871497" {
                        return Some((
                            200,
                            json!({"id":871497,"type":11,"parent_id":871496,
                        "guild_id":"42","name":"test"}),
                        ));
                    }
                    let mut card = message_json(871497, 871496, 44, "", AT);
                    card["components"] = components.clone();
                    Some((200, card))
                })),
                WAIT_CAP,
            )
            .await;
            let (parent, card) = (ChannelId::new(871_496), serenity::MessageId::new(871_497));
            let link = connect_card(&mock.http, parent, card, serenity::UserId::new(7));
            assert_eq!(await_within(link, WAIT_CAP).await.unwrap().get(), 871_497);
            assert!(
                mock.successful_requests_for(871_497)
                    .iter()
                    .any(|call| call.starts_with("PUT /api/v10/channels/871497/thread-members/7 "))
            );
            let edits = card_writes(mock.successful_requests_for(871_496));
            let [edit] = edits.as_slice() else {
                panic!("{edits:?}")
            };
            let body: Value = serde_json::from_str(&edit[edit.find('{').unwrap()..]).unwrap();
            assert!(body.get("content").is_none());
            let outer = &body["components"][0];
            let row = if boxed {
                assert_eq!(
                    (&outer["accent_color"], &outer["components"][0]),
                    (&json!(7), &text)
                );
                &outer["components"][1]
            } else {
                outer
            };
            let button = &row["components"][0];
            assert_eq!(
                (&button["custom_id"], &button["label"], &button["disabled"]),
                (&json!(marker), &json!("연결됨"), &json!(true))
            );
        }
    }

    #[tokio::test]
    async fn clear_archives_only_subagent_card_threads_without_saved_state() {
        use crate::services::discord::{commands, subagent_card::CONNECT};
        const PARENT: u64 = 871_500;
        const SOURCE: u64 = 871_506;
        const BOXED: u64 = 871_504;
        const FLAT: u64 = 871_505;
        const PARENT_CARD: u64 = 871_507;
        const SOURCE_CARD: u64 = 871_508;
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _hosting = crate::services::provider_hosting::ForcedHosting::non_terminal("claude");
        let future =
            ((chrono::Utc::now().timestamp_millis() + 3_600_000 - 1_420_070_400_000) as u64) << 22;
        for clearing in [SOURCE, PARENT] {
            let expected = if clearing == PARENT {
                vec![BOXED, FLAT, PARENT_CARD]
            } else {
                vec![SOURCE_CARD]
            };
            let last = *expected.last().unwrap();
            let archived = Arc::new(tokio::sync::Notify::new());
            let done = archived.clone();
            let mock = await_within(
                MockDiscord::start_with(Arc::new(move |method, path| {
                    let thread = |id: u64, parent: u64, owner: u64| {
                        json!({"id":id,"type":11,
                        "parent_id":parent,"owner_id":owner,"guild_id":"42","name":"test"})
                    };
                    let mut threads = vec![
                        thread(871_501, PARENT, 44),
                        thread(871_502, PARENT, 45),
                        thread(871_503, 871_599, 44),
                        thread(SOURCE, PARENT, 45),
                        thread(871_509, PARENT, 44),
                        thread(871_510, PARENT, 44),
                        thread(871_511, PARENT, 44),
                        thread(871_512, PARENT, 44),
                        thread(future, PARENT, 44),
                        thread(BOXED, PARENT, 44),
                        thread(FLAT, PARENT, 44),
                        thread(PARENT_CARD, PARENT, 44),
                        thread(SOURCE_CARD, PARENT, 44),
                    ];
                    if clearing == PARENT {
                        let len = threads.len();
                        threads.swap(len - 2, len - 1);
                    }
                    let tail = path.strip_prefix("/api/v10/")?;
                    match (method.as_str(), tail) {
                        ("GET", "users/@me") => Some((
                            200,
                            json!({"id":"44","username":"bot","discriminator":"0001","bot":true}),
                        )),
                        ("GET", "channels/871500") => Some((
                            200,
                            json!({"id":PARENT,"type":0,"guild_id":"42","name":"test"}),
                        )),
                        ("GET", "guilds/42/threads/active") => Some((
                            200,
                            json!({"threads":threads,"members":[],"has_more":false}),
                        )),
                        (verb, _) => {
                            let id = tail.rsplit('/').next()?.parse::<u64>().ok()?;
                            if tail.contains("/messages/") {
                                assert!(tail.starts_with("channels/871500/messages/"));
                                let author = if id == 871_509 { 45 } else { 44 };
                                let mut message = message_json(id, PARENT, author, "", AT);
                                let custom_id = match id {
                                    PARENT_CARD => format!("{CONNECT}:{PARENT}"),
                                    SOURCE_CARD => format!("{CONNECT}:{SOURCE}"),
                                    871_502 | 871_503 | 871_509 => format!("{CONNECT}:{clearing}"),
                                    871_510 => format!("{CONNECT}:"),
                                    871_511 => format!("{CONNECT}:bad"),
                                    871_512 => format!("{CONNECT}:0"),
                                    _ if id == future => format!("{CONNECT}:{clearing}"),
                                    _ => CONNECT.to_owned(),
                                };
                                let row = json!({"type":1,"components":[{"type":2,"style":1,
                                "custom_id":custom_id,"label":"연결됨","disabled":true}]});
                                let text = json!({"type":10,"content":"**Scout**"});
                                match id {
                                    BOXED | PARENT_CARD | SOURCE_CARD => {
                                        message["components"] =
                                            json!([{"type":17,"components":[text,row]}])
                                    }
                                    871_501 => {
                                        message["components"] =
                                            json!([{"type":17,"components":[text]}])
                                    }
                                    _ => message["components"] = json!([row]),
                                }
                                return Some((200, message));
                            }
                            if verb == "PATCH" && id == last {
                                done.notify_one();
                            }
                            let thread = threads.into_iter().find(|thread| thread["id"] == id)?;
                            Some((200, thread))
                        }
                    }
                })),
                WAIT_CAP,
            )
            .await;
            let shared = crate::services::discord::make_shared_data_for_tests();
            let clear = commands::clear_channel_session_state(
                &mock.http,
                &shared,
                &ProviderKind::Claude,
                ChannelId::new(clearing),
                "/clear",
            );
            await_within(clear, WAIT_CAP).await.unwrap();
            await_within(archived.notified(), WAIT_CAP).await;
            let writes = mock.every_write();
            let expected: Vec<_> = expected
                .into_iter()
                .map(|id| format!("PATCH /api/v10/channels/{id} {{\"archived\":true}}"))
                .collect();
            assert_eq!(writes, expected, "clearing source {clearing}");
        }
    }

    fn notice(file: &mut tempfile::NamedTempFile, uuid: &str, tool: &str, at: &str, status: &str) {
        let text = format!(
            "<task-notification><task-id>child</task-id><tool-use-id>{tool}</tool-use-id><status>{status}</status></task-notification>"
        );
        writeln!(file, "{}", json!({"timestamp":at,"type":"user","isMeta":true,"uuid":uuid,"message":{"content":text}})).unwrap();
    }

    #[tokio::test]
    async fn subagent_card_routes_parent_completion_to_the_correct_run() {
        const DONE: &str = "2026-12-05T14:08:01Z";
        const RESUME: &str = "2026-12-05T14:08:02Z";
        const FINAL: &str = "2026-12-05T14:08:04Z";
        let completion = |id: &str, tool: &str, at: &str, tools: u64| {
            json!({"timestamp":at,"type":"user","isMeta":true,"uuid":id,"message":{"content":format!(
                "<task-notification><task-id>child</task-id><tool-use-id>{tool}</tool-use-id><status>completed</status><usage><tool_uses>{tools}</tool_uses></usage></task-notification>"
            )}})
        };
        for (channel, rollout_first) in [(871_485, true), (871_486, false)] {
            let mock = discord(channel, None).await;
            let dir = tempfile::tempdir().unwrap();
            let mut parent = tempfile::NamedTempFile::with_suffix_in(".jsonl", dir.path()).unwrap();
            launch(&mut parent);
            let mut tail = Tail::default();
            assert!(tick(&mut tail, &mock, channel, parent.path()).await);

            if rollout_first {
                let children = parent.path().with_extension("").join("subagents");
                std::fs::create_dir_all(&children).unwrap();
                std::fs::write(children.join("agent-child.jsonl"), format!("{}\n", json!({
                    "sessionId":"parent","agentId":"child","timestamp":DONE,"type":"assistant",
                    "message":{"stop_reason":"end_turn"}
                }))).unwrap();
            } else {
                writeln!(parent, "{}", completion("original", "first", DONE, 3)).unwrap();
            }
            assert!(tick(&mut tail, &mock, channel, parent.path()).await);
            assert!(mock.successful_requests_for(channel).iter().any(|call| {
                call.starts_with("PATCH ")
                    && call.contains("/messages/871491 ")
                    && call.contains("완료")
            }));

            append(
                &mut parent,
                "resumed",
                RESUME,
                json!({"success":true,"resumedAgentId":"child"}),
            );
            if !rollout_first {
                let same_payload = completion("new-uuid", "first", FINAL, 3);
                writeln!(parent, "{same_payload}").unwrap();
            }
            assert!(tick(&mut tail, &mock, channel, parent.path()).await);
            let calls = card_writes(mock.successful_requests_for(channel));
            assert_eq!(calls.len(), 3, "{calls:?}");
            assert!(calls[2].starts_with("POST") && calls[2].contains("진행 중"));

            let tools = if rollout_first { 5 } else { 3 };
            let finished_at = if rollout_first { FINAL } else { RESUME };
            let current = completion("resumed-completion", "resumed", finished_at, tools);
            writeln!(parent, "{current}").unwrap();
            assert!(tick(&mut tail, &mock, channel, parent.path()).await);
            let calls = card_writes(mock.successful_requests_for(channel));
            assert_eq!(calls.len(), 4, "{calls:?}");
            assert!(calls[3].contains("/messages/871492") && calls[3].contains("완료"));
            assert!(calls[3].contains(&format!("도구 {tools}회")), "{calls:?}");
            if rollout_first {
                writeln!(parent, "{}", completion("late", "first", FINAL, 3)).unwrap();
                assert!(tick(&mut tail, &mock, channel, parent.path()).await);
                assert_eq!(card_writes(mock.successful_requests_for(channel)), calls);
            }
        }
    }

    #[tokio::test]
    async fn subagent_card_deleted_message_does_not_block_following_agent() {
        use crate::services::discord::status_panel_orphan_store::subagent_cards;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let channel = 871_487;
        let mock = discord(channel, Some("deleted")).await;
        let mut parent = tempfile::NamedTempFile::new().unwrap();
        let token_hash = "deleted-subagent-card".to_owned();
        let mut tail = Tail::for_bot(token_hash.clone());
        launch(&mut parent);
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        assert_eq!(subagent_cards(&token_hash), [(channel, 871491)]);

        for (tool, agent) in [("first", "child"), ("second", "other")] {
            if tool == "second" {
                append(
                    &mut parent,
                    tool,
                    AT,
                    json!({"status":"async_launched","agentId":agent}),
                );
            }
            append(
                &mut parent,
                tool,
                AT,
                json!({"agentId":agent,"totalToolUseCount":1}),
            );
        }
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        assert!(subagent_cards(&token_hash).is_empty());
        let calls = card_writes(mock.successful_requests_for(channel));
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert!(calls[1].starts_with("POST") && calls[1].contains("진행 중"));
        assert!(calls[2].contains("/messages/871492") && calls[2].contains("완료"));
        assert_eq!(
            mock.requests_for(channel)
                .iter()
                .filter(|call| { call.starts_with("PATCH") && call.contains("/messages/871491") })
                .count(),
            1
        );
    }

    fn append_history(file: &mut tempfile::NamedTempFile, at: &str) {
        let row =
            json!({"type":"assistant","timestamp":at,"message":{"content":"x".repeat(67_000)}})
                .to_string();
        for _ in 0..32 {
            writeln!(file, "{row}").unwrap();
        }
    }

    #[tokio::test]
    async fn subagent_card_cold_tick_seeks_recent_launch_and_keeps_unfinished_line() {
        use adk_discord::services::discord::subagent_events::{Event, read_events};

        let channel = 871_551;
        let mock = discord(channel, None).await;
        let mut parent = tempfile::NamedTempFile::new().unwrap();
        let old = "2026-12-05T12:08:00Z";
        append_history(&mut parent, old);
        writeln!(
            parent,
            "{}",
            json!({"type":"file-history-snapshot","timestamp":old,"payload":"x".repeat(350_000)})
        )
        .unwrap();
        let before = parent.as_file().metadata().unwrap().len();
        launch(&mut parent);
        let launched = parent.as_file().metadata().unwrap().len();
        writeln!(
            parent,
            "{}",
            json!({"type":"user","isSidechain":true,"timestamp":old})
        )
        .unwrap();
        writeln!(
            parent,
            "{}",
            json!({"type":"file-history-snapshot","timestamp":old})
        )
        .unwrap();
        let complete = parent.as_file().metadata().unwrap().len();
        let note = task_notification(
            AT,
            "new",
            json!({"kind":"task-notification"}),
            "<tool-use-id>first</tool-use-id><status>completed</status>",
        );
        write!(parent, "{note}").unwrap();
        let since = AT.parse().unwrap();
        let first = read_events(parent.path(), None, since).unwrap();
        assert!(first.start > 0 && first.start <= before && first.next == complete);
        assert!(first.modified.is_none());
        assert!(matches!(&first.events[..], [Event::Start {offset, ..}] if *offset == launched));
        assert_eq!(read_events(parent.path(), Some(0), since).unwrap().start, 0);

        let mut tail = Tail::default();
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        writeln!(parent).unwrap();
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        let calls = card_writes(mock.successful_requests_for(channel));
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[0].starts_with("POST ") && calls[0].contains("진행 중"));
        assert!(
            calls[1].starts_with("PATCH ")
                && calls[1].contains("/messages/871491 ")
                && calls[1].contains("완료")
        );
    }

    #[test]
    fn subagent_card_seek_keeps_since_launch_before_the_final_read_window() {
        use adk_discord::services::discord::subagent_events::{Event, read_events};

        let mut parent = tempfile::NamedTempFile::new().unwrap();
        append_history(&mut parent, "2026-12-05T12:08:00Z");
        let began = parent.as_file().metadata().unwrap().len();
        launch(&mut parent);
        append(
            &mut parent,
            "large",
            AT,
            json!({"output":"x".repeat(300_000)}),
        );
        notice(&mut parent, "finished", "first", AT, "completed");
        let since = AT.parse().unwrap();
        let first = read_events(parent.path(), None, since).unwrap();
        assert!(0 < first.start && first.start <= began && first.modified.is_none());
        assert!(matches!(&first.events[..], [Event::Start { tool, .. }] if tool == "first"));
        let second = read_events(parent.path(), Some(first.next), since).unwrap();
        assert!(second.modified.is_some());
        assert!(matches!(
            &second.events[..],
            [Event::End { success: true, .. }]
        ));
    }

    async fn observe_at(
        owner: Arc<crate::services::discord::SharedData>,
        source: u64,
        parent: &Path,
        at: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        use crate::services::discord::subagent_card::observe_for_tests;
        if let Some(task) = observe_for_tests(owner, ChannelId::new(source), parent, at) {
            await_within(task, WAIT_CAP).await.unwrap();
            true
        } else {
            false
        }
    }

    fn restart_server(
        old: Arc<crate::services::discord::SharedData>,
        source: u64,
        parent: &Path,
        card: u64,
    ) -> Arc<crate::services::discord::SharedData> {
        use crate::services::discord::subagent_card::forget_observation_for_tests;
        let token = old.token_hash.clone();
        forget_observation_for_tests(
            ChannelId::new(source),
            parent,
            serenity::MessageId::new(card),
        );
        drop(old);
        let new = crate::services::discord::make_shared_data_for_tests();
        assert_eq!(new.token_hash, token);
        new
    }

    #[tokio::test]
    async fn subagent_card_owner_change_does_not_repost_launch() {
        use crate::services::discord::status_panel_orphan_store::subagent_cards;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let (old_bot, old_token, _parent) =
            finish_first_and_launch_second_after_owner_change(871_555, None).await;
        let kept = card_writes(old_bot.successful_requests_for(871_555));
        assert!(
            matches!(&kept[1..], [call] if call.starts_with("PATCH")
                && call.contains("완료") && call.contains("도구 3회")),
            "{kept:?}"
        );
        assert!(subagent_cards(&old_token).is_empty());
    }

    #[tokio::test]
    async fn subagent_card_owner_change_recovers_after_temporary_denial() {
        use crate::services::discord::status_panel_orphan_store::{drain, subagent_cards};

        let _root = crate::config::TestRuntimeRootGuard::new();
        let channel = 871_556;
        let (old_bot, old_token, _parent) =
            finish_first_and_launch_second_after_owner_change(channel, Some("PATCH")).await;
        assert_eq!(subagent_cards(&old_token), [(channel, 871_491)]);
        let restarted = crate::services::discord::make_shared_data_for_tests();
        let settle = drain(&old_bot.http, &restarted, &ProviderKind::Claude, &old_token);
        await_within(settle, WAIT_CAP).await;
        let calls = card_writes(old_bot.successful_requests_for(channel));
        assert!(
            calls.last().is_some_and(|call| call.starts_with("PATCH")
                && call.contains("완료")
                && call.contains("도구 3회")),
            "{calls:?}"
        );
        assert!(subagent_cards(&old_token).is_empty());
    }

    #[tokio::test]
    async fn subagent_card_previous_owner_outage_does_not_block_new_launch() {
        use crate::services::discord::status_panel_orphan_store::subagent_cards;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let (_old_bot, old_token, _parent) =
            finish_first_and_launch_second_after_owner_change(871_557, Some("unavailable")).await;
        assert_eq!(subagent_cards(&old_token), [(871_557, 871_491)]);
    }

    async fn finish_first_and_launch_second_after_owner_change(
        channel: u64,
        old_bot_failure: Option<&'static str>,
    ) -> (MockDiscord, String, tempfile::NamedTempFile) {
        use crate::services::discord::status_panel_orphan_store::subagent_cards;
        use crate::services::discord::subagent_card::forget_observation_for_tests;
        use crate::services::discord::test_fixtures::rest_for_test;

        let old_bot = discord(channel, old_bot_failure).await;
        let new_bot = discord(channel, None).await;
        let old_owner = crate::services::discord::make_shared_data_for_tests();
        let old_token = old_owner.token_hash.clone();
        let mut new_owner = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut new_owner)
            .unwrap()
            .set_token_hash_for_test("second-owner");
        let since = chrono::Utc::now() - chrono::Duration::seconds(2);
        let at = (since + chrono::Duration::seconds(1)).to_rfc3339();
        let mut parent = tempfile::NamedTempFile::new().unwrap();
        append(
            &mut parent,
            "first",
            &at,
            json!({"status":"async_launched","agentId":"child"}),
        );
        let old_rest = rest_for_test(old_bot.http.clone());
        assert!(observe_at(old_owner, channel, parent.path(), since).await);
        assert_eq!(
            card_writes(old_bot.successful_requests_for(channel)).len(),
            1
        );
        drop(old_rest);

        let _new_rest = rest_for_test(new_bot.http.clone());
        assert!(observe_at(new_owner.clone(), channel, parent.path(), since).await);
        let reposted = card_writes(new_bot.requests_for(channel));
        assert!(reposted.is_empty(), "{reposted:?}");

        append(
            &mut parent,
            "first",
            &at,
            json!({"agentId":"child","totalToolUseCount":3}),
        );
        append(
            &mut parent,
            "second",
            &at,
            json!({"status":"async_launched","agentId":"other"}),
        );
        assert!(observe_at(new_owner, channel, parent.path(), since).await);
        let posted = card_writes(new_bot.requests_for(channel));
        assert!(
            matches!(&posted[..], [call] if call.starts_with("POST") && call.contains("진행 중")),
            "{posted:?}"
        );
        assert!(subagent_cards("second-owner").contains(&(channel, 871_491)));
        forget_observation_for_tests(
            ChannelId::new(channel),
            parent.path(),
            serenity::MessageId::new(871_491),
        );
        (old_bot, old_token, parent)
    }

    #[tokio::test]
    async fn subagent_card_restart_keeps_pre_since_card_and_applies_its_late_notice() {
        restarted_card_takes_its_late_notice(false).await;
    }

    #[tokio::test]
    async fn subagent_card_restart_preserves_notice_on_identical_replacement() {
        restarted_card_takes_its_late_notice(true).await;
    }

    async fn restarted_card_takes_its_late_notice(replace_parent: bool) {
        use crate::services::discord::status_panel_orphan_store as store;
        use crate::services::discord::subagent_card::forget_observation_for_tests;
        use crate::services::discord::test_fixtures::rest_for_test;
        use adk_discord::services::discord::subagent_events::{Event, read_events};

        const SOURCE: u64 = 871_552;
        const PARENT: u64 = 871_553;
        const CARD: u64 = 871_554;
        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let token = shared.token_hash.clone();
        let stored = Arc::new(std::sync::Mutex::new(message_json(
            CARD, PARENT, 44, "", AT,
        )));
        let get_card = stored.clone();
        let mock = await_within(
            MockDiscord::start_with(Arc::new(move |method, path| match (method.as_str(), path) {
                ("GET", "/api/v10/channels/871552") => Some((
                    200,
                    json!({"id":SOURCE,"type":11,"parent_id":PARENT,"guild_id":"42","name":"source"}),
                )),
                ("GET", "/api/v10/channels/871553") => Some((
                    200,
                    json!({"id":PARENT,"type":0,"guild_id":"42","name":"parent"}),
                )),
                ("GET", "/api/v10/users/@me") => Some((
                    200,
                    json!({"id":"44","username":"bot","discriminator":"0001","bot":true}),
                )),
                ("GET" | "PATCH", "/api/v10/channels/871553/messages/871554")
                | ("POST", "/api/v10/channels/871553/messages") => {
                    Some((200, get_card.lock().unwrap().clone()))
                }
                _ => None,
            })),
            WAIT_CAP,
        )
        .await;
        let _rest = rest_for_test(mock.http.clone());
        let publish = |expected_writes: usize, status: &str| {
            let calls = card_writes(mock.successful_requests_for(PARENT));
            assert_eq!(calls.len(), expected_writes, "{calls:?}");
            let call = calls.last().unwrap();
            if expected_writes == 1 {
                assert!(call.starts_with("POST /api/v10/channels/871553/messages "));
            } else {
                assert!(call.starts_with("PATCH /api/v10/channels/871553/messages/871554 "));
            }
            let body: Value = serde_json::from_str(&call[call.find('{').unwrap()..]).unwrap();
            let components = &body["components"];
            let text = components[0]["components"][0]["content"].as_str().unwrap();
            assert!(
                text.starts_with("**Scout**\n-# 백그라운드 서브에이전트 · "),
                "{text}"
            );
            assert!(text.contains(status), "{text}");
            assert_eq!(
                components[0]["components"][1]["components"][0]["custom_id"],
                format!(
                    "{}:{SOURCE}",
                    crate::services::discord::subagent_card::CONNECT
                )
            );
            stored.lock().unwrap()["components"] = components.clone();
            text.to_owned()
        };
        let dir = tempfile::tempdir().unwrap();
        let mut parent = tempfile::NamedTempFile::with_suffix_in(".jsonl", dir.path()).unwrap();
        let since = chrono::Utc::now() - chrono::Duration::seconds(2);
        let launched = since - chrono::Duration::seconds(1);
        append_history(
            &mut parent,
            &(launched - chrono::Duration::hours(1)).to_rfc3339(),
        );
        append(
            &mut parent,
            "first",
            &launched.to_rfc3339(),
            json!({"status":"async_launched","agentId":"child","description":"Scout"}),
        );
        assert!(observe_at(shared.clone(), SOURCE, parent.path(), launched).await);
        publish(1, "진행 중");
        assert_eq!(store::subagent_cards(&token), [(PARENT, CARD)]);
        let restarted_shared = restart_server(shared, SOURCE, parent.path(), CARD);

        let children = parent.path().with_extension("").join("subagents");
        std::fs::create_dir_all(&children).unwrap();
        std::fs::write(
            children.join("agent-child.jsonl"),
            format!(
                "{}\n",
                json!({"sessionId":"parent","agentId":"child","timestamp":since,
                "type":"assistant","message":{"stop_reason":"end_turn"}})
            ),
        )
        .unwrap();
        let fresh = read_events(parent.path(), None, since).unwrap();
        assert!(fresh.events.is_empty());
        let mut other_bot = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut other_bot)
            .unwrap()
            .set_token_hash_for_test("other-subagent-bot");
        let requests = mock.requests_for(PARENT);
        assert!(observe_at(other_bot, SOURCE, parent.path(), since).await);
        assert_eq!(mock.requests_for(PARENT), requests);
        assert_eq!(
            forget_observation_for_tests(
                ChannelId::new(SOURCE),
                parent.path(),
                serenity::MessageId::new(CARD),
            ),
            (false, true)
        );
        assert!(observe_at(restarted_shared.clone(), PARENT, parent.path(), since).await);
        assert_eq!(mock.requests_for(PARENT), requests);
        assert_eq!(
            forget_observation_for_tests(
                ChannelId::new(PARENT),
                parent.path(),
                serenity::MessageId::new(CARD),
            ),
            (false, true)
        );
        assert!(observe_at(restarted_shared.clone(), SOURCE, parent.path(), since).await);
        publish(2, "완료");
        assert_eq!(store::subagent_cards(&token), [(PARENT, CARD)]);

        writeln!(parent, "{}", task_notification(
            &(since + chrono::Duration::seconds(1)).to_rfc3339(),
            "finished",
            json!({"kind":"task-notification"}),
            "<tool-use-id>first</tool-use-id><status>completed</status><usage><tool_uses>3</tool_uses><subagent_tokens>4321</subagent_tokens><duration_ms>4000</duration_ms></usage>",
        )).unwrap();
        if replace_parent {
            let copy = dir.path().join("parent-copy.jsonl");
            std::fs::copy(parent.path(), &copy).unwrap();
            std::fs::rename(&copy, parent.path()).unwrap();
        }
        let fresh = read_events(parent.path(), None, since).unwrap();
        assert!(matches!(
            &fresh.events[..],
            [Event::End { success: true, .. }]
        ));
        assert!(observe_at(restarted_shared.clone(), SOURCE, parent.path(), since).await);
        let text = publish(3, "완료");
        assert!(text.contains("도구 3회 · 4.3k 토큰 · 4초"), "{text}");
        assert!(store::subagent_cards(&token).is_empty());
        observe_at(restarted_shared, SOURCE, parent.path(), since).await;
        assert_eq!(card_writes(mock.successful_requests_for(PARENT)).len(), 3);
        assert!(card_writes(mock.successful_requests_for(SOURCE)).is_empty());
        forget_observation_for_tests(
            ChannelId::new(SOURCE),
            parent.path(),
            serenity::MessageId::new(CARD),
        );
    }

    #[tokio::test]
    async fn subagent_card_first_tick_recovers_launch_behind_large_result() {
        let channel = 871_488;
        let mock = discord(channel, None).await;
        let mut parent = tempfile::NamedTempFile::new().unwrap();
        launch(&mut parent);
        append(
            &mut parent,
            "large",
            AT,
            json!({"output":"x".repeat(300_000)}),
        );
        notice(&mut parent, "completed", "first", AT, "completed");

        let mut tail = Tail::default();
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        let calls = card_writes(mock.successful_requests_for(channel));
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].starts_with("POST") && calls[0].contains("진행 중"));
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        let calls = card_writes(mock.successful_requests_for(channel));
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[1].contains("/messages/871491") && calls[1].contains("완료"));
    }

    #[tokio::test]
    async fn subagent_thread_delivers_backlog_after_completion_outage() {
        use crate::services::discord::subagent_card::connect_card;
        const CHANNEL: u64 = 871_460;
        const THREAD: u64 = 871_461;
        use crate::services::discord::test_fixtures::discord_http::serve_recording_rest;
        use axum::{Json, Router, http::StatusCode, routing::post};
        let blocked = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let started = blocked.clone();
        let resume = release.clone();
        let app = Router::new()
            .route("/api/v10/channels/871460/messages/871461/threads", post(|| async {
                Json(json!({"id":THREAD,"type":11,"parent_id":CHANNEL,"guild_id":"42","name":"test"}))
            }))
            .route("/api/v10/channels/871461/messages", post(move || async move {
                started.notify_one();
                resume.notified().await;
                (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"code":0,"message":"Unavailable"})))
            }));
        let (proxy, server) = await_within(serve_recording_rest(app), WAIT_CAP).await;
        let slow = Arc::new(
            serenity::HttpBuilder::new("test-token")
                .proxy(proxy)
                .ratelimiter_disabled(true)
                .build(),
        );
        let mock = await_within(
            MockDiscord::start_with(Arc::new(move |method, path| {
                match (method.as_str(), path) {
                    ("GET", "/api/v10/channels/871460") => Some((
                        200,
                        json!({"id":CHANNEL,"type":0,"guild_id":"42","name":"test"}),
                    )),
                    ("POST", "/api/v10/channels/871460/messages") => {
                        Some((200, message_json(THREAD, CHANNEL, 44, "", AT)))
                    }
                    _ => None,
                }
            })),
            WAIT_CAP,
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let mut parent = tempfile::NamedTempFile::with_suffix_in(".jsonl", dir.path()).unwrap();
        let children = parent.path().with_extension("").join("subagents");
        std::fs::create_dir_all(&children).unwrap();
        let mut child = std::fs::File::create(children.join("agent-child.jsonl")).unwrap();
        let reply = |text| json!({"type":"assistant","message":{"content":text}});
        writeln!(child, "{}", reply("backlog")).unwrap();
        launch(&mut parent);
        let mut tail = Tail::default();
        assert!(tick(&mut tail, &mock, CHANNEL, parent.path()).await);
        let link = await_within(
            connect_card(
                &slow,
                ChannelId::new(CHANNEL),
                serenity::MessageId::new(THREAD),
                serenity::UserId::new(7),
            ),
            WAIT_CAP,
        )
        .await;
        await_within(blocked.notified(), WAIT_CAP).await;
        writeln!(
            child,
            "{}",
            json!({"type":"user","content":"x".repeat(300_000)})
        )
        .unwrap();
        writeln!(child, "{}", reply("final reply")).unwrap();
        append(
            &mut parent,
            "first",
            AT,
            json!({"agentId":"child","totalToolUseCount":3}),
        );
        assert!(tick(&mut tail, &mock, CHANNEL, parent.path()).await);
        assert!(
            mock.successful_requests_for(CHANNEL)
                .iter()
                .any(|call| call.starts_with("PATCH") && call.contains("완료"))
        );
        release.notify_one();
        let sync = || {
            connect_card(
                &mock.http,
                ChannelId::new(CHANNEL),
                serenity::MessageId::new(THREAD),
                serenity::UserId::new(7),
            )
        };
        await_within(sync(), WAIT_CAP).await.unwrap();
        server.abort();
        for _ in 0..2 {
            assert!(tick(&mut tail, &mock, CHANNEL, parent.path()).await);
            await_within(sync(), WAIT_CAP).await.unwrap();
        }
        let replies = mock
            .successful_requests_for(THREAD)
            .into_iter()
            .filter_map(|call| {
                let body = call.strip_prefix("POST /api/v10/channels/871461/messages ")?;
                Some(serde_json::from_str::<Value>(body).unwrap()["content"].clone())
            })
            .collect::<Vec<_>>();
        assert_eq!(replies, [json!("backlog"), json!("final reply")]);
        assert_eq!(link.unwrap().get(), THREAD);
    }

    #[tokio::test]
    async fn subagent_thread_permission_loss_requires_reconnect_to_deliver_pending_output() {
        use crate::services::discord::subagent_card::connect_card;
        let denied = Arc::new(tokio::sync::Notify::new());
        let failure = denied.clone();
        let forbidden = AtomicBool::new(true);
        let mock = await_within(MockDiscord::start_with(Arc::new(move |method,path| {
            match (method.as_str(),path) {
                ("GET","/api/v10/channels/871474") => Some((200,json!({"id":871474,"type":0,"guild_id":"42","name":"test"}))),
                ("POST","/api/v10/channels/871474/messages") => Some((200,message_json(871475,871474,44,"",AT))),
                ("POST","/api/v10/channels/871474/messages/871475/threads") => Some((200,json!({"id":871475,"type":11,"parent_id":871474,"guild_id":"42","name":"test"}))),
                ("POST","/api/v10/channels/871475/messages") if forbidden.swap(false,Ordering::Relaxed) => {
                    failure.notify_one();
                    Some((403,json!({"code":50013,"message":"Missing Permissions"})))
                }
                _ => None,
            }
        })),WAIT_CAP).await;
        let dir = tempfile::tempdir().unwrap();
        let mut parent = tempfile::NamedTempFile::with_suffix_in(".jsonl", dir.path()).unwrap();
        let children = parent.path().with_extension("").join("subagents");
        std::fs::create_dir_all(&children).unwrap();
        std::fs::write(
            children.join("agent-child.jsonl"),
            format!(
                "{}\n",
                json!({"type":"assistant","timestamp":AT,"message":{"content":"pending reply"}})
            ),
        )
        .unwrap();
        launch(&mut parent);
        let mut tail = Tail::default();
        assert!(tick(&mut tail, &mock, 871474, parent.path()).await);
        let click = || {
            connect_card(
                &mock.http,
                ChannelId::new(871474),
                serenity::MessageId::new(871475),
                serenity::UserId::new(7),
            )
        };
        let replies = || {
            let mut calls = mock.successful_requests_for(871475);
            calls.retain(|call| call.starts_with("POST "));
            calls
        };
        await_within(click(), WAIT_CAP).await.unwrap();
        await_within(denied.notified(), WAIT_CAP).await;
        assert!(tick(&mut tail, &mock, 871474, parent.path()).await);
        notice(&mut parent, "done", "first", AT, "completed");
        assert!(tick(&mut tail, &mock, 871474, parent.path()).await);
        assert!(replies().is_empty());
        await_within(click(), WAIT_CAP).await.unwrap();
        await_within(click(), WAIT_CAP).await.unwrap();
        let replies = replies();
        assert!(
            matches!(replies.as_slice(), [reply] if reply.contains("pending reply")),
            "{replies:?}"
        );
        let mut buttons: Vec<_> = mock
            .successful_requests_for(871474)
            .into_iter()
            .filter(|call| call.starts_with("PATCH "))
            .map(|call| call.contains("연결됨"))
            .collect();
        buttons.dedup();
        assert_eq!(buttons, [true, false, true]);
    }

    #[tokio::test]
    async fn subagent_unknown_card_retires_after_parent_loss_or_expiry() {
        use crate::services::discord::status_panel_orphan_store as store;
        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let token = &shared.token_hash;
        for (channel, age) in [(871_462, 1), (871_463, 25)] {
            let mock = discord(channel, Some("PATCH")).await;
            let mut parent = tempfile::NamedTempFile::new().unwrap();
            let at = chrono::Utc::now() - chrono::Duration::hours(age);
            append(
                &mut parent,
                "first",
                &at.to_rfc3339(),
                json!({"status":"async_launched","agentId":"child"}),
            );
            let mut tail = Tail::for_bot(token.clone());
            assert!(tick(&mut tail, &mock, channel, parent.path()).await);
            drop(tail);
            let drain = || store::drain(&mock.http, &shared, &ProviderKind::Claude, token);
            await_within(drain(), WAIT_CAP).await;
            await_within(drain(), WAIT_CAP).await;
            if age == 1 {
                assert!(
                    card_writes(mock.successful_requests_for(channel))
                        .last()
                        .unwrap()
                        .contains("진행 중")
                );
                parent.close().unwrap();
                await_within(drain(), WAIT_CAP).await;
                await_within(drain(), WAIT_CAP).await;
            }
            assert!(
                card_writes(mock.successful_requests_for(channel))
                    .last()
                    .unwrap()
                    .contains("알 수 없음")
            );
            assert!(store::subagent_cards(token).is_empty());
        }
    }

    #[tokio::test]
    async fn subagent_card_child_end_before_restart_yields_to_parent_wait_and_final_notice() {
        use crate::services::discord::status_panel_orphan_store as store;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let token = &shared.token_hash;
        let channel = 871_472;
        let message = 871_473;
        let stored = Arc::new(std::sync::Mutex::new(message_json(
            message, channel, 44, "", AT,
        )));
        let get_card = stored.clone();
        let mock = await_within(
            MockDiscord::start_with(Arc::new(move |method, path| {
                match (method.as_str(), path) {
                    ("GET", "/api/v10/channels/871472") => Some((
                        200,
                        json!({"id":channel,"type":0,"guild_id":"42","name":"test"}),
                    )),
                    ("GET", "/api/v10/users/@me") => Some((
                        200,
                        json!({"id":"44","username":"bot","discriminator":"0001","bot":true}),
                    )),
                    ("GET" | "PATCH", "/api/v10/channels/871472/messages/871473")
                    | ("POST", "/api/v10/channels/871472/messages") => {
                        Some((200, get_card.lock().unwrap().clone()))
                    }
                    _ => None,
                }
            })),
            WAIT_CAP,
        )
        .await;
        let displayed = || {
            let calls = card_writes(mock.successful_requests_for(channel));
            let last = calls.last().unwrap();
            let body: Value = serde_json::from_str(&last[last.find('{').unwrap()..]).unwrap();
            stored.lock().unwrap()["components"] = body["components"].clone();
            body["components"][0]["components"][0]["content"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let dir = tempfile::tempdir().unwrap();
        let mut parent = tempfile::NamedTempFile::with_suffix_in(".jsonl", dir.path()).unwrap();
        let children = parent.path().with_extension("").join("subagents");
        std::fs::create_dir_all(&children).unwrap();
        let launched = chrono::Utc::now() - chrono::Duration::minutes(1);
        append(
            &mut parent,
            "first",
            &launched.to_rfc3339(),
            json!({"success":true,"resumedAgentId":"child"}),
        );
        {
            let mut tail = Tail::for_bot(token.clone());
            assert!(tick(&mut tail, &mock, channel, parent.path()).await);
            std::fs::write(
                children.join("agent-child.jsonl"),
                format!(
                    "{}\n",
                    json!({
                        "sessionId":"parent","agentId":"child","type":"assistant",
                        "timestamp":launched + chrono::Duration::seconds(1),
                        "message":{"stop_reason":"end_turn"}
                    })
                ),
            )
            .unwrap();
            assert!(tick(&mut tail, &mock, channel, parent.path()).await);
            assert!(displayed().contains("완료"));
        }
        assert_eq!(store::subagent_cards(token), [(channel, message)]);
        let drain = || store::drain(&mock.http, &shared, &ProviderKind::Claude, token);
        let origin = json!({"kind":"task-notification"});
        let late = task_notification(
            &chrono::Utc::now().to_rfc3339(),
            "late",
            origin.clone(),
            "<status>failed</status><summary>Earlier run failed</summary>",
        );
        writeln!(parent, "{late}").unwrap();
        await_within(drain(), WAIT_CAP).await;
        assert_eq!(card_writes(mock.successful_requests_for(channel)).len(), 2);
        assert_eq!(store::subagent_cards(token), [(channel, message)]);

        let waiting = task_notification(
            &chrono::Utc::now().to_rfc3339(),
            "waiting",
            origin.clone(),
            "<tool-use-id>first</tool-use-id><status>completed</status><summary>Agent \"Scout\" is waiting on its own background work</summary>",
        );
        writeln!(parent, "{waiting}").unwrap();
        await_within(drain(), WAIT_CAP).await;
        let waiting = displayed();
        assert!(
            waiting.contains("기다리는 중")
                && !waiting.contains("완료")
                && !waiting.contains("Done"),
            "{waiting}"
        );
        assert_eq!(store::subagent_cards(token), [(channel, message)]);
        let writes = card_writes(mock.successful_requests_for(channel));
        await_within(drain(), WAIT_CAP).await;
        assert_eq!(card_writes(mock.successful_requests_for(channel)), writes);

        let final_notice = task_notification(
            &chrono::Utc::now().to_rfc3339(),
            "final",
            origin,
            "<status>failed</status><summary>Agent failed</summary>",
        );
        writeln!(parent, "{final_notice}").unwrap();
        await_within(drain(), WAIT_CAP).await;
        let failed = displayed();
        assert!(
            failed.contains("실패") && !failed.contains("Done"),
            "{failed}"
        );
        assert!(store::subagent_cards(token).is_empty());
        assert_eq!(card_writes(mock.successful_requests_for(channel)).len(), 4);
    }

    #[tokio::test]
    async fn subagent_card_restart_patch_is_retried_by_orphan_drain() {
        use crate::services::discord::status_panel_orphan_store;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let channel = 871_489;
        let mock = discord(channel, Some("PATCH")).await;
        let dir = tempfile::tempdir().unwrap();
        let mut parent = tempfile::NamedTempFile::with_suffix_in(".jsonl", dir.path()).unwrap();
        let launched = chrono::Utc::now() - chrono::Duration::minutes(1);
        append(
            &mut parent,
            "first",
            &launched.to_rfc3339(),
            json!({"status":"async_launched","agentId":"child"}),
        );
        let shared = crate::services::discord::make_shared_data_for_tests();
        let token = &shared.token_hash;
        {
            let mut tail = Tail::for_bot(token.clone());
            assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        }
        let drain =
            || status_panel_orphan_store::drain(&mock.http, &shared, &ProviderKind::Claude, token);
        notice(
            &mut parent,
            "old",
            "other",
            &chrono::Utc::now().to_rfc3339(),
            "failed",
        );
        await_within(drain(), WAIT_CAP).await;
        assert!(
            card_writes(mock.requests_for(channel))
                .last()
                .unwrap()
                .contains("진행 중")
        );
        notice(
            &mut parent,
            "finished",
            "first",
            &chrono::Utc::now().to_rfc3339(),
            "completed",
        );
        await_within(drain(), WAIT_CAP).await;
        assert!(
            card_writes(mock.successful_requests_for(channel))
                .last()
                .unwrap()
                .contains("진행 중")
        );
        await_within(drain(), WAIT_CAP).await;
        let calls = card_writes(mock.successful_requests_for(channel));
        assert!(
            calls.last().is_some_and(|call| call.starts_with("PATCH")
                && call.contains("/messages/871491")
                && call.contains("완료")),
            "{calls:?}"
        );
        assert!(status_panel_orphan_store::subagent_cards(token).is_empty());
    }

    #[tokio::test]
    async fn subagent_card_retries_failed_post_and_patch() {
        for (channel, verb) in [(871_482, "POST"), (871_483, "PATCH")] {
            let mock = discord(channel, Some(verb)).await;
            let mut parent = tempfile::NamedTempFile::new().unwrap();
            launch(&mut parent);
            append(
                &mut parent,
                "first",
                AT,
                json!({"agentId":"child","totalToolUseCount":3}),
            );
            let mut tail = Tail::default();
            assert!(!tick(&mut tail, &mock, channel, parent.path()).await);
            assert!(tick(&mut tail, &mock, channel, parent.path()).await);
            let calls = card_writes(mock.successful_requests_for(channel));
            assert_eq!(calls.len(), 2, "{calls:?}");
            assert!(calls[0].starts_with("POST") && calls[0].contains("진행 중"));
            assert!(calls[1].starts_with("PATCH") && calls[1].contains("/messages/871491"));
            assert!(calls[1].contains("완료") && calls[1].contains("도구 3회"));
            assert_eq!(
                mock.requests_for(channel)
                    .iter()
                    .filter(|call| call.starts_with(verb))
                    .count(),
                2
            );
        }
    }

    #[tokio::test]
    async fn subagent_card_is_finalized_on_restart_outside_the_recent_page() {
        use crate::services::discord::status_panel_orphan_store as store;
        use crate::services::discord::test_fixtures::rest_for_test;

        let _root = crate::config::TestRuntimeRootGuard::new();
        for (channel, outcome, status) in [
            (871_484, "completed", "완료"),
            (871_480, "failed", "실패"),
            (871_470, "killed", "멈춤"),
            (871_471, "completed", "완료"),
        ] {
            let boxed = channel == 871_471;
            let mock = discord(channel, boxed.then_some("boxed")).await;
            let dir = tempfile::tempdir().unwrap();
            let mut parent = tempfile::NamedTempFile::with_suffix_in(".jsonl", dir.path()).unwrap();
            launch(&mut parent);
            let shared = crate::services::discord::make_shared_data_for_tests();
            let rest = rest_for_test(mock.http.clone());
            let since = AT.parse().unwrap();
            assert!(observe_at(shared.clone(), channel, parent.path(), since).await);
            drop(rest);
            let restarted = restart_server(shared, channel, parent.path(), 871_491);
            let children = parent.path().with_extension("").join("subagents");
            std::fs::create_dir_all(&children).unwrap();
            let start = if outcome == "failed" {
                json!({"sessionId":"parent","type":"user","agentId":"child","timestamp":AT})
            } else {
                json!({"type":"fork-context-ref","agentId":"child","parentSessionId":"parent"})
            };
            let end = if outcome == "killed" {
                json!({"type":"user","sessionId":"parent","agentId":"child","timestamp":AT})
            } else {
                let stop = if outcome == "failed" {
                    "stop_sequence"
                } else {
                    "end_turn"
                };
                json!({"sessionId":"parent","agentId":"child","timestamp":AT,"type":"assistant","message":{"stop_reason":stop}})
            };
            std::fs::write(
                children.join("agent-child.jsonl"),
                format!("{start}\n{end}\n"),
            )
            .unwrap();
            append(
                &mut parent,
                "large",
                AT,
                json!({"output":"x".repeat(300_000)}),
            );
            notice(
                &mut parent,
                "done",
                "first",
                "2026-12-05T14:08:01Z",
                outcome,
            );
            let drain = store::drain(
                &mock.http,
                &restarted,
                &ProviderKind::Claude,
                &restarted.token_hash,
            );
            await_within(drain, WAIT_CAP).await;
            let calls = card_writes(mock.successful_requests_for(channel));
            assert_eq!(calls.len(), 2, "{calls:?}");
            assert!(calls[0].starts_with("POST") && calls[0].contains("진행 중"));
            assert!(
                calls[1].starts_with("PATCH")
                    && calls[1].contains("/messages/871491")
                    && calls[1].contains(status)
            );
            let body: Value =
                serde_json::from_str(&calls[1][calls[1].find('{').unwrap()..]).unwrap();
            let parts = &body["components"][0]["components"];
            if boxed {
                let text = "**Scout**\n-# 백그라운드 서브에이전트 · 완료 · 1초";
                assert_eq!(parts[0]["content"], text);
                assert_eq!(parts[1]["components"][0]["custom_id"], "kept");
                assert_eq!(body["components"][0]["accent_color"], 0x2ECC71);
                assert!(body.get("content").is_none());
            } else {
                let content = format!("**백그라운드 서브에이전트 · {status}** · 1초");
                assert_eq!(body["content"], content);
                assert!(body.get("components").is_none());
            }
            assert!(store::subagent_cards(&restarted.token_hash).is_empty());
        }
    }
}

#[tokio::test]
async fn clearing_a_thread_without_a_provider_uses_its_parents_binding() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let parent = parent_binding(1_489_000_000_010_926_410);
    let registry = HealthRegistry::new();
    let clear = async |thread: u64| {
        let thread = ChannelId::new(thread);
        registry
            .clear_channel(thread, None, "api:test", "test".into())
            .await
    };
    let thread = parent.get() + 1;
    crate::services::channel_roles::config_projection::remember_thread_parent(
        ChannelId::new(thread),
        parent,
    );
    assert!(matches!(
        clear(thread).await,
        Err(ChannelClearError::Runtime(_))
    ));
    assert!(matches!(
        clear(parent.get() + 2).await,
        Err(ChannelClearError::ProviderUnknown)
    ));
}

fn parent_binding(id: u64) -> ChannelId {
    let parent = ChannelId::new(id);
    let mut config = crate::config::Config::default();
    config.agents = serde_json::from_value(serde_json::json!([{
        "id": "parent-agent", "name": "Parent", "provider": "claude",
        "channels": {"claude": {"id": parent.to_string()}}
    }]))
    .unwrap();
    crate::config_live_reload::install(config);
    parent
}

#[cfg(unix)]
#[tokio::test]
async fn remote_channel_settings_route_keeps_thread_and_owner_boundaries() {
    use crate::server::routes::{cancel_route_test_app, cancel_route_test_post as post};
    use crate::services::claude::capability_probe::tests::{answer, stand_in};
    use crate::services::discord::{
        commands::channel_model_and_effort, settings::load_bot_settings,
    };
    use axum::http::StatusCode;

    let root = crate::config::TestRuntimeRootGuard::new();
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _config = set("AGENTDESK_CONFIG", &root.path().join("fixture.yaml"));
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let parent = parent_binding(1_489_000_000_010_926_420);
    let thread = ChannelId::new(parent.get() + 1);
    crate::services::channel_roles::config_projection::remember_thread_parent(thread, parent);
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let _hosts = crate::config::session_hosts::force_for_test(
        Some(&local),
        &[(thread.get(), &local), (parent.get(), "other-node")],
    );
    let cli = stand_in(root.path(), &answer(true, true, true));
    let _bin = set("AGENTDESK_CLAUDE_PATH", &cli);
    let registry = Arc::new(HealthRegistry::new());
    let shared = crate::services::discord::make_shared_data_for_tests();
    let token = "settings-fixture";
    shared.http.cached_bot_token.set(token.into()).unwrap();
    shared.settings.write().await.allowed_channel_ids = vec![thread.get(), parent.get()];
    test_support::seed_runtime_session(&shared, thread).await;
    shared
        .core
        .lock()
        .await
        .sessions
        .get_mut(&thread)
        .unwrap()
        .current_path = Some(root.path().display().to_string());
    registry.register("claude".into(), shared.clone()).await;
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some("fixture".into());
    let app = cancel_route_test_app(config, None, Some(registry), &local);
    let headers = [
        ("content-type", "application/json"),
        ("authorization", "Bearer fixture"),
    ];
    let uri = format!("/channels/{thread}/settings");
    let change = async |body: &str| post(&app, &uri, &headers, body).await;
    let model = r#"{"model":"claude-opus-4-8"}"#;
    assert_eq!(
        post(&app, &uri, &headers[..1], model).await.0,
        StatusCode::UNAUTHORIZED
    );
    for body in [
        r#"{"model":"opus","effort":"high"}"#,
        r#"{"fast":"on"}"#,
        "{}",
    ] {
        assert_eq!(change(body).await.0, StatusCode::BAD_REQUEST);
    }
    for body in [model, r#"{"effort":"ultra"}"#] {
        let (status, reply) = change(body).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["provider"], "claude");
        assert_eq!(reply["outcome"], "deferred");
        assert_eq!(reply["channel_id"], thread.to_string());
    }
    assert_eq!(change(model).await.1["outcome"], "unchanged");
    std::fs::write(root.path().join("answer"), answer(true, false, false)).unwrap();
    assert_eq!(
        change(r#"{"model":"sonnet"}"#).await.0,
        StatusCode::CONFLICT
    );
    let launch = || channel_model_and_effort(&shared, &shared.provider, thread);
    let saved = (Some("claude-opus-4-8".into()), Some("ultra".into()));
    assert_eq!(launch().await, saved);
    let parent_uri = format!("/channels/{parent}/settings");
    assert_eq!(
        post(&app, &parent_uri, &headers, model).await.0,
        StatusCode::CONFLICT
    );
    for body in [r#"{"effort":"unknown"}"#, r#"{"model":"bad/model"}"#] {
        assert_eq!(change(body).await.0, StatusCode::CONFLICT);
    }
    {
        let _e2e =
            crate::services::discord::e2e_control::TestControlGuard::set(true, [thread.get()]);
        assert_eq!(
            change(r#"{"effort":"default"}"#).await.0,
            StatusCode::CONFLICT
        );
    }
    {
        let _blocked = set("AGENTDESK_CONFIG", &cli.join("unwritable"));
        assert_eq!(
            change(r#"{"model":"default"}"#).await.0,
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
    assert_eq!(launch().await, saved);
    let disk = load_bot_settings(token);
    assert_eq!(disk.channel_model_overrides.len(), 1);
    assert_eq!(
        disk.channel_model_overrides[&thread.to_string()],
        "claude-opus-4-8"
    );
    assert_eq!(disk.channel_effort_levels[&thread.to_string()], "ultra");
    assert_eq!(
        shared.core.lock().await.sessions[&thread]
            .session_id
            .as_deref(),
        Some("runtime-provider-session")
    );
    assert_eq!(change(r#"{"model":"default"}"#).await.0, StatusCode::OK);
    assert_eq!(launch().await, (None, None));
    std::fs::write(root.path().join("answer"), answer(true, true, true)).unwrap();
    for body in [model, r#"{"effort":"ultra"}"#, r#"{"effort":"default"}"#] {
        assert_eq!(change(body).await.0, StatusCode::OK);
    }
    assert_eq!(launch().await, (saved.0, None));
}

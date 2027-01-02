use super::*;
use poise::serenity_prelude as serenity;
use std::path::Path;

#[tokio::test]
async fn utility_bot_user_id_cache_rejects_stale_http_after_reload() {
    let registry = crate::services::chat::outbound::registry::new_registry();
    let role = UtilityBotRole::Command;
    let runtime = crate::services::chat::outbound::bot_http::clients(&registry).utility_bot(role);
    assert_eq!(
        crate::services::chat::outbound::bot_http::clients(&registry)
            .utility_bot_user_id_resolution(role)
            .await,
        UtilityBotUserIdResolution::Unconfigured
    );
    crate::services::chat::outbound::bot_http::clients(&registry)
        .set_utility_bot_http_for_tests(role, Arc::new(serenity::Http::new("Bot old-token")))
        .await;
    let old = runtime.client().clone();
    crate::services::chat::outbound::bot_http::clients(&registry)
        .set_utility_bot_http_for_tests(role, Arc::new(serenity::Http::new("Bot new-token")))
        .await;
    old.user_id.set(11).unwrap();
    assert!(runtime.client().user_id.get().is_none());
    crate::services::chat::outbound::bot_http::clients(&registry)
        .set_utility_bot_user_id_for_tests(role, 22)
        .await;
    assert_eq!(registry.utility_bot_user_id(role).await, Some(22));
}

#[cfg(unix)]
#[tokio::test]
async fn accept_card_uses_the_requesting_channels_bot() {
    use axum::http::Method;
    use serde_json::{Value, json};

    use crate::services::agents::delegation::{
        CardOrigin, Click, Delegation, DelegationOrigin, DelegationTerms, parse_click,
    };
    use crate::services::chat::discord_fixture::make_shared_data_for_tests;
    use crate::services::chat::{
        delegation_card::{edit, post_accept_card},
        gateway_context_for_test,
        terminal::relay_e2e::discord_mock,
        test_fixtures::{
            BOT_ID,
            discord_http::{MockDiscord, message_json},
        },
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let delegation = Delegation {
        origin: DelegationOrigin::parse("dlg:101:0123456789abcdef:worker").unwrap(),
        requester_provider: ProviderKind::Claude,
    };
    let channel = delegation.origin.requester_channel;
    let provider = delegation.requester_provider.as_str();
    let registry = crate::services::chat::outbound::registry::new_registry();
    let editor = crate::services::chat::outbound::registry::new_registry();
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
    let room = channel + 10;
    let owner_bot = await_within(
        MockDiscord::start_with(Arc::new(move |method, path| {
            if *method == Method::GET && path.ends_with(&format!("/channels/{room}")) {
                return Some((
                    200,
                    json!({"id":room.to_string(),"guild_id":"999","name":"room","type":2}),
                ));
            }
            if *method == Method::POST && path.ends_with(&format!("/channels/{room}/messages")) {
                return Some((
                    200,
                    message_json(91, room, BOT_ID, "", "2026-12-05T14:08:00Z"),
                ));
            }
            if *method == Method::POST {
                return Some((
                    200,
                    message_json(90, 101, BOT_ID, "", "2026-12-05T14:08:00Z"),
                ));
            }
            (*method == Method::GET && path.ends_with("/channels/101")).then(|| {
                (
                    200,
                    json!({"id":"101","guild_id":"999","name":"asks","type":0}),
                )
            })
        })),
        WAIT_CAP,
    )
    .await;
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
        shared
            .http
            .gateway
            .set(crate::services::chat::outbound::bot_http::connection(ctx))
            .ok()
            .unwrap();
        if allowed_channel == channel {
            editor.register(provider.to_owned(), shared.clone()).await;
        }
        registry.register(provider.to_owned(), shared).await;
        crate::services::chat::outbound::bot_http::clients(&registry)
            .register_http(provider.to_owned(), http)
            .await;
    }
    server.abort();

    let request = format!("할 일\n{}끝", "다음 항목을 확인해 주세요. ".repeat(70));
    let mut terms = DelegationTerms::default();
    terms.set_request(&request, None);
    let result = await_within(
        post_accept_card(
            &registry,
            &delegation,
            103,
            serde_json::json!(terms),
            None,
            None,
        ),
        WAIT_CAP,
    )
    .await;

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
    let address = result.expect("post the accept card");

    let payload: Value = serde_json::from_str(payloads[0]).unwrap();
    let parts = &payload["components"][0]["components"];
    assert_eq!(parts[1]["type"], 24);
    let item = &parts[1]["items"][0];
    assert_eq!(item["expanded"], false);
    assert_eq!(item["components"][0]["content"], request);
    let visible = parts[0]["content"].as_str().unwrap();
    assert!(visible.starts_with("### 위임 · 할 일") && visible.contains("**전달 중**"));
    assert!(!visible.contains("다음 항목"));
    let buttons = parts[2]["components"].as_array().unwrap();
    assert_eq!(buttons.len(), 2);
    assert_eq!(buttons[0]["url"], "https://discord.com/channels/999/103");
    {
        let (label, click) = ("중단", Click::Stop);
        assert!(
            buttons.iter().any(|button| {
                button["label"] == label
                    && button["custom_id"].as_str().and_then(parse_click)
                        == Some((click, CardOrigin::Minted(delegation.origin.clone())))
            }),
            "missing {label} button for the delegation origin"
        );
    }
    let mut voice =
        json!({"title":"private title","request":"private request","preview":"private preview"});
    let voice_address = await_within(
        post_accept_card(&registry, &delegation, 103, voice.clone(), None, Some(room)),
        WAIT_CAP,
    )
    .await
    .unwrap();
    voice["card"] = voice_address;
    voice["phase"] = json!("success");
    voice["done"] = json!(75);
    voice["answer"] = json!(77);
    voice["result"] = json!("private answer");
    await_within(edit(&editor, &delegation.origin, 103, &voice), WAIT_CAP)
        .await
        .unwrap();
    let calls = owner_bot.requests_for(room);
    let writes: Vec<_> = calls
        .iter()
        .filter(|call| !call.starts_with("GET "))
        .collect();
    assert_eq!(writes.len(), 2);
    assert!(writes[0].starts_with(&format!("POST /api/v10/channels/{room}/messages ")));
    assert!(writes[0].contains("전달 중"));
    assert!(writes[1].starts_with(&format!("PATCH /api/v10/channels/{room}/messages/91 ")));
    assert!(writes[1].contains("결과 전달") && writes[1].contains("/999/103/77"));
    assert!(writes.iter().all(|call| !call.contains("private")));
    assert!(
        await_within(
            post_accept_card(&registry, &delegation, 103, voice, None, Some(channel)),
            WAIT_CAP,
        )
        .await
        .is_err()
    );
    assert_eq!(
        owner_bot
            .requests_for(channel)
            .iter()
            .filter(|call| call.starts_with(&post))
            .count(),
        1
    );
    let mut state = json!({
        "card":address,"title":terms.title,"start":10,"done":75,"answer":77,
        "request":format!("할 일 {}", "📚".repeat(2400)),
        "result":format!("확인 기록 {}\n출력 하나\n출력 둘", "🔍".repeat(2300)),
        "preview":"출력 하나\n출력 둘","action":"서명해 주세요."
    });
    for phase in ["success", "failed", "mixed"] {
        state["phase"] = json!(if phase == "mixed" { "partial" } else { phase });
        state["mixed"] = json!(phase == "mixed");
        await_within(edit(&editor, &delegation.origin, 103, &state), WAIT_CAP)
            .await
            .unwrap();
        let calls = owner_bot.requests_for(channel);
        let body = calls
            .last()
            .unwrap()
            .strip_prefix("PATCH /api/v10/channels/101/messages/90 ")
            .unwrap();
        let payload: Value = serde_json::from_str(body).unwrap();
        let parts = &payload["components"][0]["components"];
        let visible = parts[0]["content"].as_str().unwrap();
        let items = parts[1]["items"].as_array().unwrap();
        let content = |i: usize| items[i]["components"][0]["content"].as_str().unwrap();
        assert!(visible.contains("1분 5초"));
        assert!(items.iter().all(|item| item["expanded"] == false));
        assert!(content(0).starts_with("할 일 📚") && content(0).contains("/999/103)"));
        if phase == "mixed" {
            assert!(
                !["확인 기록", "출력 하나", "서명"]
                    .iter()
                    .any(|s| body.contains(s))
            );
            continue;
        }
        assert!(
            ["출력 하나", "출력 둘", "서명해 주세요."]
                .iter()
                .all(|s| visible.contains(s))
        );
        if phase == "success" {
            assert!(!visible.contains("확인 기록"));
            assert!(content(1).starts_with("확인 기록 🔍") && content(1).contains("/999/103/77)"));
        } else {
            assert!(visible.contains("실패") && visible.contains("확인 기록"));
            assert_eq!(items.len(), 1);
        }
        let size = (0..items.len())
            .map(|i| content(i).encode_utf16().count())
            .sum::<usize>();
        assert!(visible.encode_utf16().count() + size <= 4000);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn background_subagent_card_completes_and_resume_reuses_its_thread() {
    use crate::domain::ids::MessageId;
    use serde_json::json;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::services::chat::subagent_card::{Tail, connect_card};
    use crate::services::chat::test_fixtures::discord_http::{MockDiscord, message_json};
    use crate::test_support::wait::{WAIT_CAP, await_within};

    const MAIN: u64 = 871_401;
    const SOURCE: u64 = 871_402;
    const FIRST: u64 = 871_411;
    const STARTER: u64 = 871_421;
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
                ("GET", "/api/v10/channels/871421") =>
                    Some((404, json!({"code":10003, "message":"Unknown Channel"}))),
                ("POST", "/api/v10/channels/871402/messages") =>
                    Some((200, message_json(posts.fetch_add(1, Ordering::Relaxed), SOURCE, 44, "", AT))),
                ("POST", "/api/v10/channels/871401/messages") =>
                    Some((200, message_json(STARTER, MAIN, 44, "", AT))),
                ("POST", "/api/v10/channels/871401/messages/871421/threads") =>
                    Some(channel(STARTER, 11, Some(MAIN))),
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
    let source = ChannelId::new(SOURCE);
    let first = MessageId::new(FIRST);
    let user = serenity::UserId::new(7);
    let (left, right) = await_within(
        async {
            tokio::join!(
                connect_card(&mock.http, source, first, user),
                connect_card(&mock.http, source, first, user)
            )
        },
        WAIT_CAP,
    )
    .await;
    assert_eq!(left.unwrap().get(), STARTER);
    assert_eq!(right.unwrap().get(), STARTER);

    let relayed = || {
        mock.successful_requests_for(STARTER)
            .into_iter()
            .filter_map(|call| {
                let body = call.strip_prefix("POST /api/v10/channels/871421/messages ")?;
                let payload: serde_json::Value = serde_json::from_str(body).unwrap();
                Some(payload["content"].as_str().unwrap().to_owned())
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(relayed(), ["-# ▸ Read  sample.rs  ·", "first reply"]);
    assert!(
        mock.successful_requests_for(STARTER)
            .iter()
            .any(|call| call.starts_with("PUT /api/v10/channels/871421/thread-members/7 "))
    );
    assert!(crate::services::chat::subagent_card::is_output_thread(
        ChannelId::new(STARTER)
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
    await_within(connect_card(&mock.http, source, first, user), WAIT_CAP)
        .await
        .unwrap();
    assert_eq!(relayed().len(), 2);
    writeln!(child).unwrap();
    for _ in 0..2 {
        let tick = tail.tick(&mock.http, ChannelId::new(SOURCE), transcript.path(), since);
        await_within(tick, WAIT_CAP).await.unwrap();
    }
    await_within(connect_card(&mock.http, source, first, user), WAIT_CAP)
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
        connect_card(&mock.http, source, MessageId::new(FIRST + 1), user),
        WAIT_CAP,
    )
    .await;
    assert_eq!(reused.unwrap().get(), STARTER);
    assert_eq!(relayed(), replies);

    let calls = mock.successful_requests_for(SOURCE);
    let posts = calls
        .iter()
        .filter_map(|request| request.strip_prefix("POST /api/v10/channels/871402/messages "))
        .collect::<Vec<_>>();
    assert_eq!(posts.len(), 2, "{calls:?}");
    for body in posts {
        let payload: serde_json::Value = serde_json::from_str(body).unwrap();
        let parts = &payload["components"][0]["components"];
        assert!(parts[0]["content"].as_str().unwrap().contains("진행 중"));
        let button = &parts[1]["components"][0];
        assert_eq!(
            button["custom_id"],
            format!("{}:{SOURCE}", crate::services::chat::subagent_card::CONNECT)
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
            "PATCH /api/v10/channels/871402/messages/871411 ",
            "완료",
            Some("도구 3회 · 4초"),
        ),
        (
            "PATCH /api/v10/channels/871402/messages/871412 ",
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
    let mut opened = mock.successful_requests_for(MAIN);
    opened.retain(|call| !call.starts_with("GET "));
    let [starter, thread] = opened.as_slice() else {
        panic!("expected one starter and one thread: {opened:?}");
    };
    assert!(starter.starts_with("POST /api/v10/channels/871401/messages "));
    assert!(starter.contains("**Scout**") && !starter.contains("진행 중"));
    assert!(thread.starts_with("POST /api/v10/channels/871401/messages/871421/threads "));
    assert!(thread.contains(r#""name":"Scout""#), "{thread}");
}

#[cfg(unix)]
mod subagent_card_regressions {
    use super::*;
    use crate::services::chat::subagent_card::Tail;
    use crate::services::chat::test_fixtures::discord_http::{MockDiscord, message_json};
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
        assert!(!running[0].contains("스레드 연결"), "{running:?}");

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
        assert!(calls[1].contains("대기") && !calls[1].contains("완료"));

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
    async fn subagent_card_links_only_while_child_output_can_be_relayed() {
        let channel = 871_498;
        let mock = discord(channel, None).await;
        let dir = tempfile::tempdir().unwrap();
        let mut parent = tempfile::NamedTempFile::with_suffix_in(".jsonl", dir.path()).unwrap();
        let children = parent.path().with_extension("").join("subagents");
        std::fs::create_dir_all(&children).unwrap();
        let path = children.join("agent-child.jsonl");
        let mut child = std::fs::File::create(&path).unwrap();
        let mut tail = Tail::default();
        launch(&mut parent);
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        let reply = json!({"sessionId":"parent","agentId":"child","type":"assistant",
            "timestamp":AT,"message":{"content":"reply"}});
        writeln!(child, "{reply}").unwrap();
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        std::fs::remove_file(&path).unwrap();
        notice(&mut parent, "done", "first", AT, "completed");
        assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        let calls = card_writes(mock.requests_for(channel));
        let linked: Vec<_> = calls.iter().map(|c| c.contains("스레드 연결")).collect();
        assert_eq!(linked, [false, true, false], "{calls:?}");
        assert!(calls[2].contains("완료"), "{calls:?}");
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
        use crate::services::chat::status_panel_orphan_store::subagent_cards;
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
        use crate::services::chat::status_panel_orphan_store::subagent_cards;
        let token = "child-waits-on-background".to_owned();
        for (channel, ended_first) in [(871_494, true), (871_495, false)] {
            let mock = discord(channel, None).await;
            let dir = tempfile::tempdir().unwrap();
            let mut parent = tempfile::NamedTempFile::with_suffix_in(".jsonl", dir.path()).unwrap();
            let children = parent.path().with_extension("").join("subagents");
            std::fs::create_dir_all(&children).unwrap();
            let mut child = std::fs::File::create(children.join("agent-child.jsonl")).unwrap();
            let reply = json!({"sessionId":"parent","agentId":"child","type":"assistant",
                "timestamp":AT,"message":{"content":"reply"}});
            writeln!(child, "{reply}").unwrap();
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
            writeln!(child, "{ended}").unwrap();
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
            assert!(calls.last().unwrap().contains("대기"), "{calls:?}");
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
                    assert!(title.starts_with("### "), "{text}");
                    let status = small.split(" · ").nth(1).unwrap().to_owned();
                    (status, card["accent_color"].as_u64().unwrap())
                })
                .collect::<Vec<_>>();
            let mut expected = vec![
                ("진행 중", 0x3498DB),
                ("완료", 0x2ECC71),
                ("대기", 0x95A5A6),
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
    async fn clear_archives_only_subagent_card_threads_without_saved_state() {
        use crate::services::chat::{actions, subagent_card::CONNECT};
        const PARENT: u64 = 871_500;
        const SOURCE: u64 = 871_506;
        const BOXED: u64 = 871_504;
        const FLAT: u64 = 871_505;
        const PARENT_CARD: u64 = 871_507;
        const SOURCE_CARD: u64 = 871_508;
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
            let _rest = crate::services::chat::state::test_rest::install(mock.http.clone());
            let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
            let clear = actions::clear_channel_session_state(
                crate::services::chat::outbound::channel::turn_io(&mock.http),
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
        use crate::services::chat::status_panel_orphan_store::subagent_cards;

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
        use crate::services::chat::subagent_events::{Event, read_events};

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
        let first = read_events(parent.path(), None, since, &Default::default()).unwrap();
        assert!(first.start > 0 && first.start <= before && first.next == complete);
        assert!(first.modified.is_none());
        assert!(matches!(&first.events[..], [Event::Start {offset, ..}] if *offset == launched));
        assert_eq!(
            read_events(parent.path(), Some(0), since, &Default::default())
                .unwrap()
                .start,
            0
        );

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

    async fn observe_at(
        owner: Arc<crate::services::chat::SharedData>,
        source: u64,
        parent: &Path,
        at: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        use crate::services::chat::subagent_card::fixtures::observe_for_tests;
        if let Some(task) = observe_for_tests(owner, ChannelId::new(source), parent, at) {
            await_within(task, WAIT_CAP).await.unwrap();
            true
        } else {
            false
        }
    }

    fn restart_server(
        old: Arc<crate::services::chat::SharedData>,
        source: u64,
        parent: &Path,
        card: u64,
    ) -> Arc<crate::services::chat::SharedData> {
        use crate::services::chat::subagent_card::fixtures::forget_observation_for_tests;
        let token = old.token_hash.clone();
        forget_observation_for_tests(
            ChannelId::new(source),
            parent,
            crate::domain::ids::MessageId::new(card),
        );
        drop(old);
        let new = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        assert_eq!(new.token_hash, token);
        new
    }

    #[tokio::test]
    async fn subagent_card_owner_change_does_not_repost_launch() {
        use crate::services::chat::status_panel_orphan_store::subagent_cards;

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
        use crate::services::chat::status_panel_orphan_store::{drain, subagent_cards};

        let _root = crate::config::TestRuntimeRootGuard::new();
        let channel = 871_556;
        let (old_bot, old_token, _parent) =
            finish_first_and_launch_second_after_owner_change(channel, Some("PATCH")).await;
        assert_eq!(subagent_cards(&old_token), [(channel, 871_491)]);
        let restarted = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        let settle = drain(&old_bot.http, &restarted, &old_token);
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
        use crate::services::chat::status_panel_orphan_store::subagent_cards;

        let (_old_bot, old_token, _parent) =
            finish_first_and_launch_second_after_owner_change(871_557, Some("unavailable")).await;
        assert_eq!(subagent_cards(&old_token), [(871_557, 871_491)]);
    }

    async fn finish_first_and_launch_second_after_owner_change(
        channel: u64,
        old_bot_failure: Option<&'static str>,
    ) -> (MockDiscord, String, tempfile::NamedTempFile) {
        use crate::services::chat::status_panel_orphan_store::subagent_cards;
        use crate::services::chat::subagent_card::fixtures::forget_observation_for_tests;
        use crate::services::chat::test_fixtures::rest_for_test;

        let old_bot = discord(channel, old_bot_failure).await;
        let new_bot = discord(channel, None).await;
        let old_owner = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        let old_token = old_owner.token_hash.clone();
        let mut new_owner = crate::services::chat::discord_fixture::make_shared_data_for_tests();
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
            crate::domain::ids::MessageId::new(871_491),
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
        use crate::services::chat::status_panel_orphan_store as store;
        use crate::services::chat::subagent_card::fixtures::forget_observation_for_tests;
        use crate::services::chat::subagent_events::{Event, read_events};
        use crate::services::chat::test_fixtures::rest_for_test;

        const SOURCE: u64 = 871_552;
        const PARENT: u64 = 871_553;
        const CARD: u64 = 871_554;
        let home = if replace_parent { SOURCE } else { PARENT };
        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        let token = shared.token_hash.clone();
        let stored = Arc::new(std::sync::Mutex::new(message_json(
            CARD, SOURCE, 44, "", AT,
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
                (
                    "GET" | "PATCH",
                    "/api/v10/channels/871552/messages/871554"
                    | "/api/v10/channels/871553/messages/871554",
                )
                | ("POST", "/api/v10/channels/871552/messages") => {
                    Some((200, get_card.lock().unwrap().clone()))
                }
                _ => None,
            })),
            WAIT_CAP,
        )
        .await;
        let _rest = rest_for_test(mock.http.clone());
        let writes = || {
            let mut calls = card_writes(mock.successful_requests_for(SOURCE));
            calls.extend(card_writes(mock.successful_requests_for(PARENT)));
            calls
        };
        let publish = |expected_writes: usize, status: &str| {
            let calls = writes();
            assert_eq!(calls.len(), expected_writes, "{calls:?}");
            let call = calls.last().unwrap();
            if expected_writes == 1 {
                assert!(call.starts_with("POST /api/v10/channels/871552/messages "));
            } else {
                let patch = format!("PATCH /api/v10/channels/{home}/messages/{CARD} ");
                assert!(call.starts_with(&patch), "{call}");
            }
            let body: Value = serde_json::from_str(&call[call.find('{').unwrap()..]).unwrap();
            let components = &body["components"];
            let text = components[0]["components"][0]["content"].as_str().unwrap();
            assert!(
                text.starts_with("### 하위 작업\nScout\n-# 상태 · "),
                "{text}"
            );
            assert!(text.contains(status), "{text}");
            assert_eq!(
                components[0]["components"][1]["components"][0]["custom_id"],
                format!("{}:{SOURCE}", crate::services::chat::subagent_card::CONNECT)
            );
            stored.lock().unwrap()["components"] = components.clone();
            text.to_owned()
        };
        let dir = tempfile::tempdir().unwrap();
        let mut parent = tempfile::NamedTempFile::with_suffix_in(".jsonl", dir.path()).unwrap();
        let children = parent.path().with_extension("").join("subagents");
        std::fs::create_dir_all(&children).unwrap();
        let reply = json!({"type":"assistant","message":{"content":"reply"}});
        std::fs::write(children.join("agent-child.jsonl"), format!("{reply}\n")).unwrap();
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
        assert_eq!(store::subagent_cards(&token), [(SOURCE, CARD)]);
        if home == PARENT {
            let batch = read_events(parent.path(), None, launched, &Default::default()).unwrap();
            let [Event::Start { offset, at, .. }] = &batch.events[..] else {
                panic!("expected one launch");
            };
            let source = store::SubagentSource {
                parent: parent.path().to_owned(),
                origin: Some(SOURCE),
                agent: "child".into(),
                tool: "first".into(),
                offset: *offset,
                resumed: false,
                launched: *at,
            };
            store::forget_subagent_card(&token, SOURCE, CARD);
            store::record_subagent_card(&token, PARENT, CARD, Some(source));
            stored.lock().unwrap()["channel_id"] = json!(PARENT.to_string());
        }
        let restarted_shared = restart_server(shared, SOURCE, parent.path(), CARD);

        std::fs::write(
            children.join("agent-child.jsonl"),
            format!(
                "{}\n",
                json!({"sessionId":"parent","agentId":"child","timestamp":since,
                "type":"assistant","message":{"stop_reason":"end_turn"}})
            ),
        )
        .unwrap();
        let fresh = read_events(parent.path(), None, since, &Default::default()).unwrap();
        assert!(fresh.events.is_empty());
        let mut other_bot = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        Arc::get_mut(&mut other_bot)
            .unwrap()
            .set_token_hash_for_test("other-subagent-bot");
        let requests = mock.requests_for(home);
        assert!(observe_at(other_bot, SOURCE, parent.path(), since).await);
        assert_eq!(mock.requests_for(home), requests);
        assert_eq!(
            forget_observation_for_tests(
                ChannelId::new(SOURCE),
                parent.path(),
                crate::domain::ids::MessageId::new(CARD),
            ),
            (false, true)
        );
        assert!(observe_at(restarted_shared.clone(), PARENT, parent.path(), since).await);
        assert_eq!(mock.requests_for(home), requests);
        assert_eq!(
            forget_observation_for_tests(
                ChannelId::new(PARENT),
                parent.path(),
                crate::domain::ids::MessageId::new(CARD),
            ),
            (false, true)
        );
        assert!(observe_at(restarted_shared.clone(), SOURCE, parent.path(), since).await);
        publish(2, "완료");
        assert_eq!(store::subagent_cards(&token), [(home, CARD)]);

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
        let fresh = read_events(parent.path(), None, since, &Default::default()).unwrap();
        assert!(matches!(
            &fresh.events[..],
            [Event::End { success: true, .. }]
        ));
        assert!(observe_at(restarted_shared.clone(), SOURCE, parent.path(), since).await);
        let text = publish(3, "완료");
        assert!(text.contains("도구 3회 · 4.3k 토큰 · 4초"), "{text}");
        assert!(store::subagent_cards(&token).is_empty());
        observe_at(restarted_shared, SOURCE, parent.path(), since).await;
        assert_eq!(writes().len(), 3);
        forget_observation_for_tests(
            ChannelId::new(SOURCE),
            parent.path(),
            crate::domain::ids::MessageId::new(CARD),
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
        use crate::services::chat::subagent_card::connect_card;
        const CHANNEL: u64 = 871_460;
        const THREAD: u64 = 871_461;
        use crate::services::chat::test_fixtures::discord_http::serve_recording_rest;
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
                crate::domain::ids::MessageId::new(THREAD),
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
                crate::domain::ids::MessageId::new(THREAD),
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
        use crate::services::chat::subagent_card::connect_card;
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
                crate::domain::ids::MessageId::new(871475),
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
        use crate::services::chat::status_panel_orphan_store as store;
        let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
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
            let drain = || store::drain(&mock.http, &shared, token);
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
                    .contains("확인 불가")
            );
            assert!(store::subagent_cards(token).is_empty());
        }
    }

    #[tokio::test]
    async fn subagent_card_child_end_before_restart_yields_to_parent_wait_and_final_notice() {
        use crate::services::chat::status_panel_orphan_store as store;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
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
        let drain = || store::drain(&mock.http, &shared, token);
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
            waiting.contains("대기") && !waiting.contains("완료") && !waiting.contains("Done"),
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
        use crate::services::chat::status_panel_orphan_store;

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
        let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        let token = &shared.token_hash;
        {
            let mut tail = Tail::for_bot(token.clone());
            assert!(tick(&mut tail, &mock, channel, parent.path()).await);
        }
        let drain = || status_panel_orphan_store::drain(&mock.http, &shared, token);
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
        use crate::services::chat::status_panel_orphan_store as store;
        use crate::services::chat::test_fixtures::rest_for_test;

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
            let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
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
            let drain = store::drain(&mock.http, &restarted, &restarted.token_hash);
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
                let text =
                    "**Scout**\n-# 백그라운드 서브에이전트 · 완료 · 1초\n따로 하실 일은 없어요.";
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

#[cfg(unix)]
#[test]
fn messenger_uses_the_destination_and_refuses_unavailable_private_threads_pg() {
    use crate::config::snapshot_reader_support::{Fixture, isolated};
    isolated(|| {
        let fixture = Fixture::new();
        let config = "agents:
  - id: messenger-fixture
    name: Messenger
    channels:
      claude: {id: '7991002', thread_inherit: true}";
        fixture.install(config, config);
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(assert_messenger_destinations());
    });
}
#[cfg(unix)]
async fn assert_messenger_destinations() {
    use crate::domain::ids::MessageId;
    use crate::domain::outbound::{
        OutboundDelivery, OutboundIntent,
        key::OutboundTargetKey,
        result::{DeliveredMessage, DeliveryResult},
    };
    use crate::services::agents::delegation::{Delegation, DelegationOrigin, DelegationTerms};
    use crate::services::chat::{
        handoff::ThreadWorkerHandoff,
        outbound::{bot_http, ports},
        shared_state::{Messenger, PortFuture, ThreadOpen},
        state::{make_shared_data_for_tests_with_ports, test_fixture::MESSENGER},
        terminal::relay_e2e::discord_mock,
        test_fixtures::discord_http::MockDiscord,
    };
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    const FIRST: u64 = 7_991_001;
    const SECOND: u64 = 7_991_002;
    static POSTS: Mutex<Vec<(u64, u64, String)>> = Mutex::new(Vec::new());
    static PRIVATE: AtomicUsize = AtomicUsize::new(0);
    struct Sink(u64);
    impl OutboundDelivery for Sink {
        fn deliver(&self, intent: OutboundIntent) -> PortFuture<'_, DeliveryResult> {
            Box::pin(async move {
                let OutboundTargetKey::Channel { channel } = intent.target;
                POSTS
                    .lock()
                    .unwrap()
                    .push((self.0, channel.get(), intent.content));
                DeliveryResult::Sent {
                    dedup_key: intent.idempotency.key_for(intent.target, intent.operation),
                    messages: vec![DeliveredMessage::single_raw(channel, "123")],
                }
            })
        }
    }
    fn select(channel: ChannelId) -> Messenger {
        let base = Messenger {
            post_url: crate::services::chat::messenger::post_url,
            channel: ports::channel,
            ..MESSENGER
        };
        match channel.get() {
            FIRST => Messenger {
                outbound: |_, _| Some(Arc::new(Sink(FIRST))),
                open_thread: |_, _, _, _| Box::pin(async { Ok(ChannelId::new(7_991_003)) }),
                ..base
            },
            SECOND => Messenger {
                outbound: |_, _| Some(Arc::new(Sink(SECOND))),
                open_thread: |_, parent, _, open| {
                    Box::pin(async move {
                        assert_eq!(parent.get(), SECOND);
                        assert!(matches!(open, ThreadOpen::Routine { private: true, .. }));
                        PRIVATE.fetch_add(1, Ordering::SeqCst);
                        Err((0, "private threads are unavailable".into()))
                    })
                },
                ..base
            },
            _ => panic!("unexpected messenger target {channel}"),
        }
    }

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let proxy = MockDiscord::start_with(Arc::new(|method, path| {
        if *method == axum::http::Method::GET && path.ends_with(&format!("/channels/{SECOND}")) {
            return Some((200, serde_json::json!({
                "id": SECOND.to_string(), "guild_id": "999", "name": "messenger-fixture-cc", "type": 0
            })));
        }
        None
    })).await;
    let (_, gateway, server) = discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let http = Arc::new(
        serenity::HttpBuilder::new("fixture-token")
            .proxy(format!("http://127.0.0.1:{}", proxy.port))
            .ratelimiter_disabled(true)
            .build(),
    );
    let ctx = crate::services::chat::gateway_context_for_test(http, gateway).await;
    let mut registry = crate::services::chat::outbound::registry::new_registry();
    registry.bots.runtime.messenger = select;
    let mut shared = make_shared_data_for_tests_with_ports(
        Some(pool.clone()),
        Arc::default(),
        registry.bots.runtime,
    );
    let registry = Arc::new(registry);
    Arc::get_mut(&mut shared).unwrap().health_registry = Arc::downgrade(&registry);
    shared.settings.write().await.allowed_channel_ids = vec![FIRST, SECOND];
    shared
        .http
        .gateway
        .set(bot_http::connection(ctx))
        .ok()
        .unwrap();
    shared
        .http
        .cached_bot_token
        .set("fixture-token".into())
        .unwrap();
    registry.register("claude".into(), shared.clone()).await;

    for (channel, content) in [(FIRST, "first"), (SECOND, "second"), (FIRST, "again")] {
        let id = shared
            .deliver(crate::domain::outbound::intent::direct_intent(
                ChannelId::new(channel),
                content,
                false,
            ))
            .await
            .unwrap();
        assert_eq!(id, Some(MessageId::new(123)));
    }
    assert_eq!(
        *POSTS.lock().unwrap(),
        vec![
            (FIRST, FIRST, "first".into()),
            (SECOND, SECOND, "second".into()),
            (FIRST, FIRST, "again".into()),
        ]
    );
    POSTS.lock().unwrap().clear();
    let delegation = Delegation {
        origin: DelegationOrigin::parse(&format!("dlg:{SECOND}:0123456789abcdef:worker")).unwrap(),
        requester_provider: ProviderKind::Claude,
    };
    let error = ThreadWorkerHandoff {
        agent_id: "worker",
        prompt: "private fixture",
        header: None,
        expect_reply: Some(false),
        source: None,
        metadata: None,
        terms: DelegationTerms {
            title: "private fixture".into(),
            ..Default::default()
        },
        delegation: &delegation,
        parent: SECOND,
        private: true,
        reused: None,
    }
    .start(&registry, &pool, None)
    .await
    .unwrap_err();
    assert!(format!("{error:?}").contains("private threads are unavailable"));
    assert_eq!(PRIVATE.load(Ordering::SeqCst), 1);
    assert!(POSTS.lock().unwrap().is_empty());
    assert!(
        proxy
            .requests_for(SECOND)
            .iter()
            .all(|request| !request.starts_with("POST "))
    );
    let turns: i64 = sqlx::query_scalar("SELECT count(*) FROM turns")
        .fetch_one(&pool)
        .await
        .unwrap();
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM intake_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!((turns, queued), (0, 0));
    server.abort();
    pool.close().await;
    db.drop().await;
}

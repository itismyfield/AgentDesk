use super::*;

#[cfg(unix)]
async fn decision_server() -> tokio::task::JoinHandle<()> {
    use crate::services::decision_gate::DecisionGate;
    use axum::{Json, Router, http::StatusCode, routing::post};
    use serde_json::{Value, json};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/?q=canary", listener.local_addr().unwrap());
    let gate = DecisionGate::for_test(Default::default(), [Some("fixture"), None], url);
    assert!(gate.install_for_test());
    let provider = post(|Json(body): Json<Value>| async move {
        let text = body["input"][0]["text"].as_str().unwrap();
        assert_eq!(body["input"], json!([{"type":"text","text":text}]));
        let criteria = &body["questions"]["q"]["criteria"];
        let fields = criteria["0"].as_str().unwrap();
        assert!(fields.ends_with("회의록"));
        assert!(!text.contains("달연못") || fields.contains("호칭:달연못"));
        for private in [
            "앞 대화",
            "thread-start-agent",
            "expert",
            "secretary",
            "call key",
            "7336",
            "7337",
            "ghp_",
        ] {
            assert!(!body.to_string().contains(private), "{body}");
        }
        let (answer, p) = match text {
            "달연못한테 푸른섬 보고 조사하라고 해"
            | "달연못한테 일정표 초안 부탁해"
            | "달연못에게 찾아 달라고 말해 줘"
            | "모래한테 보낼 편지 초안 달연못한테 맡겨 줘"
            | "모래 보고 숫자가 맞는지 달연못한테 물어보라고 해"
            | "달연못한테 일정표 초안 맡겨 줘"
            | "달연못한테 찾아 줘"
            | "푸른 섬한테 찾아 줘"
            | "달연못보고 조사하라고 해"
            | "별한테 찾아 줘" => ("0", 1.0),
            "팀장한테 푸른섬 보고 조사하라고 해" => ("none", 0.0),
            "지난주 회의록을 찾아 줘" => ("0", 0.61),
            "누가 맡을지 애매해" => ("0", 0.6),
            "팀장한테 지난주 회의록 찾아 줘" => ("0", 0.55),
            "달연못 보고 달연못한테 물어봐 줘" => ("none", 0.45),
            "새벽별 사진 정리해 줘" => ("none", 0.45),
            "다른 사람한테 맡겨" => ("unlisted", 0.0),
            "모르는 답" => ("invalid", 0.0),
            "오류"
            | "팀장한테 종이배 자료 찾아 줘"
            | "다른 담당한테 유리병 자료 조사하라고 해"
            | "달연못 해달라고 해" => return Err(StatusCode::SERVICE_UNAVAILABLE),
            "시간 초과" => return std::future::pending().await,
            "담당 없음"
            | "드라마 달연못한테 보낼 편지 초안을 써 줘"
            | "드라마 달연못한테 보낼 편지 찾아 줘"
            | "달연못한테 온 편지 찾아 줘"
            | "달연못에게 전할 안내문 초안을 작성해 줘"
            | "푸른섬 보고 마감이라고 전해 줘"
            | "푸른섬더러 모레라고 해"
            | "푸른섬 보고 숫자가 맞는지 조사해 줘" => ("none", 0.0),
            _ => panic!("unexpected routing input: {text}"),
        };
        let other = match answer {
            "unlisted" => 1.0,
            "0" if p < 0.6 => 0.4,
            _ => 0.0,
        };
        let mut probabilities = json!({"0":p,"none":1.0-p-other,"unlisted":other});
        if criteria.get("1").is_some() {
            probabilities["1"] = json!(0.0);
        }
        Ok(Json(
            json!({"answers":{"q":{"type":"choice","choice":answer,"confidence":0.99,
            "probabilities":probabilities}}}),
        ))
    });
    tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/", provider))
            .await
            .unwrap();
    })
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_handoff_routes_only_the_task_and_reuses_the_receipt_pg() {
    use crate::domain::ids::ChannelId;
    use crate::server::routes::{AppState, agents::agent_handoff};
    use crate::services::chat::{
        admin_host_guard::tests::api_child,
        input_mailbox_for_test, runtime_store,
        status::{claim_kinded, test_support::HeadlessHost},
    };
    use crate::services::turn_orchestrator::ActiveTurnKind;
    use axum::{
        Json,
        extract::{Path, State},
        http::StatusCode,
    };
    use serde_json::json;
    use std::sync::Arc;

    if !api_child(concat!(
        module_path!(),
        "::auto_handoff_routes_only_the_task_and_reuses_the_receipt_pg"
    )) {
        return;
    }
    let desk = ChannelId::new(7_337_001);
    let worker = ChannelId::new(7_337_002);
    let host = HeadlessHost::with_provider(&[desk, worker], ProviderKind::Claude).await;
    host.hold_owner_wakes();
    let generation = runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "5").unwrap();
    let hosts = crate::config::session_hosts::force_for_test(
        Some("test-node"),
        &[(desk.get(), "test-node"), (worker.get(), "test-node")],
    )
    .with_screen();
    host.shared.settings.write().await.allowed_channel_ids = vec![desk.get(), worker.get()];
    host.shared
        .bot_connected
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut config = crate::config::Config::default();
    config.agents = serde_json::from_value(json!([
        {"id":"secretary","name":"Secretary","kind":"secretary","channels":{"claude":{"id":desk.to_string()}}},
        {"id":"expert","name":"Expert","peer_keywords":["호칭:달연못","호칭:모래","호칭:푸른섬","호칭:별","회의록"],"channels":{"claude":{"id":worker.to_string()}}},
        {"id":"no-inbox","name":"No Inbox","peer_keywords":["회의록"]},
        {"id":"hidden","name":"Hidden","peer_directory":false},
        {"id":"other","name":"Other","kind":"secretary"}
    ])).unwrap();
    for (agent, channel) in config.agents.iter().zip([
        Some(desk),
        Some(worker),
        None,
        Some(ChannelId::new(7_337_004)),
        Some(ChannelId::new(7_337_005)),
    ]) {
        let id = channel.map(|id| id.to_string());
        crate::db::agents::insert_agent_channels_for_tests(
            &host.pool,
            &agent.id,
            id.as_deref(),
            None,
        )
        .await;
    }
    crate::config_live_reload::install(config.clone());
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = AppState {
        pg_pool: Some(host.pool.clone()),
        config: Arc::new(config),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: Some(host.registry.clone()),
        cluster_instance_id: None,
    };
    let outbox = tokio::spawn(crate::server::outbox_worker::message_outbox_loop(
        Arc::new(host.pool.clone()),
        Some(host.registry.clone()),
    ));
    let tui = crate::services::chat::status::test_support::admit_child_thread(
        worker,
        ChannelId::new(7_337_003),
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    );
    let _busy = claim_kinded(&host.shared, worker.get(), ActiveTurnKind::UserOrAgent).await;
    let submit = async |to: &str, origin: &str, task: &str, expected: u64| {
        let calls = || {
            crate::services::decision_gate::usage()["calls"]
                .as_u64()
                .unwrap()
        };
        let before = calls();
        let request = json!({
            "from_agent_id":"secretary","requester_channel_id":desk.to_string(),"origin_id":origin,
            "prompt":format!("앞 대화\n{task}"),"routing_prompt":task,"delegation":true,
            "requester_key":"call key"
        });
        let (status, Json(reply)) = Box::pin(agent_handoff(
            State(state.clone()),
            Path(to.into()),
            Default::default(),
            Json(serde_json::from_value(request).unwrap()),
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert!(reply.get("requester_key").is_none(), "{reply}");
        assert_eq!(calls() - before, expected, "{to} {origin}");
        reply
    };
    let task = "지난주 회의록을 찾아 줘";
    let candidates = json!([{"id":"expert","name":"expert","peer_keywords":["회의록"]}]);
    let fallback = async |origin: &str, text: &str, calls| {
        let answer = submit("auto", origin, text, calls).await;
        assert_eq!(
            answer,
            json!({"ok":false,"reason":"undecided","candidates":candidates})
        );
        let id = answer["candidates"][0]["id"].as_str().unwrap();
        let accepted = submit(id, origin, text, 0).await;
        assert_eq!(accepted["to_agent_id"], "expert");
        assert_eq!(accepted["origin_id"], origin);
        accepted
    };
    let off = fallback("off", task, 0).await;
    let server = decision_server().await;
    for (text, expected) in [
        (task, "expert"),
        ("달연못한테 푸른섬 보고 조사하라고 해", "expert"),
        ("팀장한테 푸른섬 보고 조사하라고 해", "secretary"),
        ("드라마 달연못한테 보낼 편지 초안을 써 줘", "secretary"),
        ("드라마 달연못한테 보낼 편지 찾아 줘", "secretary"),
        ("달연못한테 온 편지 찾아 줘", "secretary"),
        ("달연못에게 전할 안내문 초안을 작성해 줘", "secretary"),
        ("푸른섬 보고 마감이라고 전해 줘", "secretary"),
        ("푸른섬 보고 숫자가 맞는지 조사해 줘", "secretary"),
        ("푸른섬더러 모레라고 해", "secretary"),
        ("새벽별 사진 정리해 줘", "secretary"),
    ] {
        let query = json!({
            "from_agent_id":"secretary","requester_channel_id":desk.to_string(),
            "select_only":true,"routing_prompt":text,"requester_key":"call key","expect_reply":false
        });
        let (status, Json(picked)) = Box::pin(agent_handoff(
            State(state.clone()),
            Path("auto".into()),
            Default::default(),
            Json(serde_json::from_value(query).unwrap()),
        ))
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(picked, json!({"ok":true,"to_agent_id":expected}));
    }
    let retry = submit("auto", "off", task, 0).await;
    assert_eq!(retry["turn_id"], off["turn_id"]);
    assert_eq!(retry["to_agent_id"], "expert");
    assert_eq!(
        submit("auto", "assigned", task, 1).await["to_agent_id"],
        "expert"
    );
    let elapsed = regex::Regex::new(r"\belapsed_ms=\d+\b").unwrap();
    let private = regex::Regex::new("앞 대화|회의록|call key|fixture|canary").unwrap();
    for (origin, text, reason, status) in [
        ("error", "오류", "provider_error", "503"),
        ("invalid", "모르는 답", "invalid_response", "200"),
        ("timeout", "시간 초과", "timeout", "none"),
    ] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(log.reopen().unwrap())
            .finish();
        let _capture = tracing::subscriber::set_default(subscriber);
        fallback(origin, text, 1).await;
        let logs = std::fs::read_to_string(log.path()).unwrap();
        let mut entries = logs
            .lines()
            .filter(|line| line.contains("handoff selection"));
        let line = entries.next().expect(reason);
        assert!(entries.next().is_none());
        assert!(line.contains(&format!("reason={reason}")));
        assert!(line.contains(&format!("http_status={status}")));
        assert!(elapsed.is_match(line));
        assert!(!line.contains(text) && !private.is_match(line));
    }
    let secret = ["ghp", "0123456789abcdefABCDEF0123456789abcd"].join("_");
    assert_eq!(
        submit("auto", "masked", &secret, 0).await["reason"],
        "undecided"
    );
    assert_eq!(
        submit("auto", "missing", "다른 사람한테 맡겨", 1).await["reason"],
        "unlisted"
    );
    let owner = input_mailbox_for_test(&host.shared, worker.get())
        .v2_request(|owner| owner.as_ref().unwrap().json())
        .await
        .unwrap();
    let items = owner["items"].as_array().unwrap();
    assert_eq!(items.len(), 5, "{owner}");
    assert!(
        items
            .iter()
            .all(|item| item["text"].as_str().unwrap().contains("앞 대화"))
    );
    let mut directory = (*state.config).clone();
    let second = directory
        .agents
        .iter_mut()
        .find(|a| a.id == "hidden")
        .unwrap();
    second.peer_directory = true;
    second.peer_keywords = vec!["호칭:모래".into(), "호칭:섬".into()];
    crate::config_live_reload::install(directory);
    let expert = json!({"ok":true,"to_agent_id":"expert"});
    let unlisted = json!({"ok":false,"reason":"unlisted"});
    for (text, expected) in [
        ("달연못한테 일정표 초안 부탁해", expert.clone()),
        ("달연못에게 찾아 달라고 말해 줘", expert.clone()),
        ("모래한테 보낼 편지 초안 달연못한테 맡겨 줘", expert.clone()),
        (
            "모래 보고 숫자가 맞는지 달연못한테 물어보라고 해",
            expert.clone(),
        ),
        ("달연못한테 일정표 초안 맡겨 줘", expert.clone()),
        ("팀장한테 종이배 자료 찾아 줘", unlisted.clone()),
        ("다른 담당한테 유리병 자료 조사하라고 해", unlisted.clone()),
        ("달연못 해달라고 해", unlisted.clone()),
        ("팀장한테 지난주 회의록 찾아 줘", unlisted.clone()),
        ("달연못 보고 달연못한테 물어봐 줘", unlisted.clone()),
        ("달연못보고 조사하라고 해", expert.clone()),
        ("푸른섬한테 물어봐 줘", expert.clone()),
        ("달연못한테 찾아 줘", expert.clone()),
        ("푸른 섬한테 찾아 줘", expert.clone()),
        ("별한테 찾아 줘", expert.clone()),
        (
            "모래한테 맡겨 줘",
            json!({"ok":false,"reason":"unlisted","ambiguous":true}),
        ),
    ] {
        let request = json!({
            "from_agent_id":"secretary","requester_channel_id":desk.to_string(),
            "select_only":true,"routing_prompt":text,"requester_key":"call key","expect_reply":false
        });
        let (status, Json(reply)) = Box::pin(agent_handoff(
            State(state.clone()),
            Path("auto".into()),
            Default::default(),
            Json(serde_json::from_value(request).unwrap()),
        ))
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reply, expected);
    }
    server.abort();
    outbox.abort();
    drop((tui, hosts));
    host.close().await;
}

#[test]
fn headless_status_and_turn_identity_pass_through_the_handoff_response() {
    for (outcome, status) in [
        (
            HeadlessTurnStartOutcome::accepted("discord:111:222".into()),
            "accepted",
        ),
        (
            HeadlessTurnStartOutcome::started("discord:111:222".into(), None),
            "started",
        ),
        (
            HeadlessTurnStartOutcome::consumed("discord:111:222".into()),
            "consumed",
        ),
    ] {
        let target = AgentHandoffTurnTarget {
            to_agent_id: "adk-dashboard".into(),
            channel_id: "111".into(),
            channel_id_num: 111,
            channel_kind: AgentHandoffChannelKind::Cc,
            provider: ProviderKind::Claude,
            content: "envelope".into(),
        };
        let response = map_turn_start_result(&target, Ok(outcome)).unwrap();
        assert_eq!(response.channel_id_num, 111);
        let response = response.to_value();
        assert_eq!(
            response,
            serde_json::json!({
                "ok": true,
                "to_agent_id": "adk-dashboard",
                "channel_id": "111",
                "channel_kind": "cc",
                "turn_id": "discord:111:222",
                "status": status,
            })
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thread_worker_dispatch_and_recursion_guard_pg() {
    if crate::services::chat::admin_host_guard::tests::api_child(concat!(
        module_path!(),
        "::thread_worker_dispatch_and_recursion_guard_pg"
    )) {
        check_self_dispatch("누가 맡을지 애매해").await;
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_handoff_without_matching_peer_pg() {
    if crate::services::chat::admin_host_guard::tests::api_child(concat!(
        module_path!(),
        "::auto_handoff_without_matching_peer_pg"
    )) {
        check_self_dispatch("담당 없음").await;
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_handoff_without_candidates_pg() {
    if crate::services::chat::admin_host_guard::tests::api_child(concat!(
        module_path!(),
        "::auto_handoff_without_candidates_pg"
    )) {
        check_self_dispatch("").await;
    }
}

#[cfg(unix)]
async fn check_self_dispatch(task: &str) {
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    use crate::server::routes::{AppState, agents::agent_handoff};
    use crate::services::agents::delegation::{
        DelegationTerms, handoff_origin, record_target, thread_worker::key_hash,
    };
    use crate::services::chat::status::test_support::{HeadlessHost, admit_child_thread};
    use crate::services::chat::{
        input_mailbox_for_test, mailbox_finish_turn, mailbox_try_start_turn, runtime_store,
    };
    use crate::services::provider::CancelToken;
    use axum::Json;
    use axum::extract::{Path, State};
    use std::sync::{Arc, atomic::Ordering};

    const AGENT: &str = "thread-start-agent";
    let parent = ChannelId::new(7_336_001);
    let thread = ChannelId::new(7_336_002);
    let host = HeadlessHost::with_thread(parent, thread, ProviderKind::Claude).await;
    host.hold_owner_wakes();
    let generation = runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "5").unwrap();
    let hosts = crate::config::session_hosts::force_for_test(
        Some("test-node"),
        &[(parent.get(), "test-node")],
    )
    .with_screen();
    let kind = crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    let tui = admit_child_thread(parent, thread, kind);
    let bound = parent.to_string();
    crate::db::agents::insert_agent_channels_for_tests(&host.pool, AGENT, Some(&bound), None).await;
    crate::db::agents::insert_agent_channels_for_tests(&host.pool, "expert", None, None).await;
    crate::db::agents::insert_agent_channels_for_tests(
        &host.pool,
        "candidate",
        Some("7336004"),
        None,
    )
    .await;
    let outbox = tokio::spawn(crate::server::outbox_worker::message_outbox_loop(
        Arc::new(host.pool.clone()),
        Some(host.registry.clone()),
    ));
    let requester = 7_336_003_u64;
    host.mock.add_thread_kind(requester, parent.get(), 12);
    host.mock.add_thread_kind(thread.get(), parent.get(), 12);
    let due = chrono::Utc::now() + chrono::Duration::minutes(10);
    let secret = ["ghp", "0123456789abcdefABCDEF0123456789abcd"].join("_");
    let first_line = format!("환불 {secret} 내역 {}", "가".repeat(60));
    let prompt = format!("{first_line}\n시험 표식");
    let key = std::sync::Mutex::new(None::<&str>);
    let menu = std::sync::Mutex::new(None::<chrono::DateTime<chrono::Utc>>);
    let delegate = async |to: &str, origin: &str, channel: Option<u64>, check: Option<bool>| {
        let mut headers = axum::http::HeaderMap::new();
        if let Some(at) = *menu.lock().unwrap() {
            use crate::services::chat::local_api::{HUMAN_PRESS, human_press};
            headers.insert(HUMAN_PRESS, human_press(at).parse().unwrap());
        }
        let broadcast_tx = crate::eventbus::new_broadcast();
        let state = AppState {
            pg_pool: Some(host.pool.clone()),
            config: Arc::new(crate::config::Config::default()),
            batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
            broadcast_tx,
            health_registry: Some(host.registry.clone()),
            cluster_instance_id: None,
        };
        let body = serde_json::from_value(serde_json::json!({
            "from_agent_id":AGENT, "prompt":prompt, "delegation":true,
            "origin_id":origin, "requester_channel_id":channel.map(|id| id.to_string()),
            "requester_key":*key.lock().unwrap(),
            "routing_prompt":task,
            "message_kind":"user_decision",
            "next_check_at":check.map(|_| due.to_rfc3339())
        }))
        .unwrap();
        let handoff = Box::pin(agent_handoff(
            State(state),
            Path(to.into()),
            headers,
            Json(body),
        ));
        let (status, Json(value)) = handoff.await;
        (status.as_u16(), value)
    };

    let mut config = crate::config::runtime_config();
    let has_peer = !task.is_empty();
    config.agents.push(
        serde_json::from_value(serde_json::json!({
            "id":"candidate","name":"Candidate","peer_directory":has_peer,"peer_keywords":["회의록"]
        }))
        .unwrap(),
    );
    crate::config_live_reload::install(config);
    let server = decision_server().await;
    let calls = || {
        crate::services::decision_gate::usage()["calls"]
            .as_u64()
            .unwrap()
    };
    let without_worker = delegate("expert", "G-0", Some(parent.get()), None).await;
    assert_eq!(calls(), 0);
    host.mock.close_thread(thread.get(), false);
    let (status, unstarted) = delegate("auto", "G-1", Some(requester), Some(true)).await;
    assert_eq!(status, 503, "{unstarted}");
    assert_eq!(calls(), u64::from(has_peer));
    host.mock.add_thread_kind(thread.get(), parent.get(), 12);

    let busy = async |channel: ChannelId, message: u64| {
        let token = Arc::new(CancelToken::new());
        let (user, message) = (UserId::new(1), MessageId::new(message));
        mailbox_try_start_turn(&host.shared, channel, token, user, message).await
    };
    assert!(busy(thread, 7_336_101).await);

    host.mock.hold_accept.store(true, Ordering::SeqCst);
    let ((status, first), (retry_status, retry), ()) = {
        let first = delegate("auto", "G-1", Some(requester), Some(true));
        tokio::pin!(first);
        tokio::select! {
            result = &mut first => panic!("missing accept card: {result:?}"),
            _ = host.mock.accept_started.notified() => {}
        }
        assert_eq!(calls(), u64::from(has_peer));
        let retry = delegate("auto", "G-1", None, None);
        let release = async {
            host.mock.release_accept.notify_one();
        };
        tokio::join!(biased; first, retry, release)
    };
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["channel_id"], thread.to_string());
    assert_eq!(first["status"], "accepted");
    assert_eq!(retry_status, 200, "{retry}");
    assert_eq!(retry["to_agent_id"], AGENT);
    assert_eq!(
        delegate("auto", "G-auto", Some(thread.get()), None).await.0,
        403
    );
    assert_eq!(calls(), u64::from(has_peer));
    let (status, refused) = delegate(AGENT, "G-2", Some(parent.get()), None).await;
    assert_eq!(status, 403, "{refused}");
    assert_eq!(refused["error"], "delegation_worker_cannot_delegate");
    assert!(busy(parent, 7_336_100).await);
    let beside_worker = delegate("expert", "G-3", Some(parent.get()), None).await;
    mailbox_finish_turn(&host.shared, &ProviderKind::Claude, parent).await;
    let earlier = handoff_origin(&host.pool, AGENT, "expert", true, None, None, None)
        .await
        .unwrap();
    let terms = DelegationTerms {
        requester_agent: Some(AGENT.into()),
        requester_key: Some(key_hash("known")),
        ..Default::default()
    };
    let metadata = earlier.metadata.as_ref();
    record_target(&host.pool, metadata, 7_336_004, &terms, None)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail)
         VALUES ('delegation_target', 'M-3', 'fixture', 'fixture',
                 jsonb_build_object('user_stopped_at', now(), 'phase', 'stopped'))",
    )
    .execute(&host.pool)
    .await
    .unwrap();
    *key.lock().unwrap() = Some("known");
    let stopped = delegate("expert", "M-3", Some(parent.get()), None).await;
    assert_eq!(stopped.0, 409, "{stopped:?}");
    *menu.lock().unwrap() = Some(chrono::Utc::now() - chrono::Duration::minutes(1));
    let pressed_before_stop = delegate("expert", "M-3", Some(parent.get()), None).await;
    assert_eq!(pressed_before_stop, stopped);
    for (origin, presented, channel, by_menu, allowed) in [
        ("K-1", "known", parent, false, true),
        ("K-2", "forged", parent, false, false),
        ("K-3", "known", thread, false, false),
        ("M-1", "forged", thread, true, true),
        ("M-2", "forged", parent, true, true),
        ("M-3", "forged", parent, true, true),
    ] {
        *key.lock().unwrap() = Some(presented);
        let after_stop = chrono::Utc::now() + chrono::Duration::seconds(1);
        *menu.lock().unwrap() = by_menu.then_some(after_stop);
        let answer = delegate("expert", origin, Some(channel.get()), None).await;
        if allowed {
            assert_eq!(answer, without_worker, "{origin}");
        } else {
            assert_eq!(answer, (403, refused.clone()), "{origin}");
        }
    }
    *menu.lock().unwrap() = None;
    let state = input_mailbox_for_test(&host.shared, thread.get())
        .v2_request(|owner| owner.as_ref().unwrap().json())
        .await
        .unwrap();
    let items = state["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{state}");
    let submitted = items[0]["text"].as_str().unwrap();
    assert_eq!(retry["turn_id"], first["turn_id"]);
    assert!(first["accept_card"]["message_id"].is_string(), "{first}");
    assert_eq!(retry["accept_card"], first["accept_card"]);
    assert_eq!(host.mock.opened_threads.load(Ordering::SeqCst), 1);
    let created = host.mock.thread_creates.lock().unwrap()[0].clone();
    assert_eq!(created["type"], 12);
    let title = match task {
        "" => format!("위임 · 환불 *** 내역 {}", "가".repeat(30)),
        task => format!("위임 · {task}"),
    };
    assert_eq!(created["name"], title);
    let header = format!("↪ {AGENT} → {AGENT} · 사용자 결정");
    assert_eq!(submitted.matches(header.as_str()).count(), 1);
    assert!(
        submitted.contains(&format!("{header}\n\n> {first_line}\n> 시험 표식")),
        "{submitted}"
    );
    assert!(!submitted.contains("회신 필수"), "{submitted}");
    assert!(!submitted.contains(&format!("--to {AGENT}")), "{submitted}");
    {
        let posts = host.mock.channel_posts.lock().unwrap();
        let mut cards = posts
            .iter()
            .filter(|(channel, text)| *channel == requester && text.contains("**대기 중**"));
        let (_, card) = cards.next().unwrap();
        assert!(card.contains(&format!("<#{requester}> → <#{}>", thread.get())));
        assert!(!card.contains("G-1") && !card.contains(&secret));
        assert!(cards.next().is_none());
    }
    mailbox_finish_turn(&host.shared, &ProviderKind::Claude, thread).await;
    let (_, ended_worker) = delegate("expert", "G-4", Some(thread.get()), None).await;
    let kept: Option<i64> = sqlx::query_scalar(
        "SELECT (detail->>'next_check_at_ms')::BIGINT FROM audit_logs
          WHERE entity_type = 'delegation_target' AND detail ? 'thread_parent'",
    )
    .fetch_one(&host.pool)
    .await
    .unwrap();
    assert_eq!(
        (beside_worker, &ended_worker["error"], kept),
        (
            without_worker,
            &serde_json::json!("delegation_worker_cannot_delegate"),
            Some(due.timestamp_millis())
        )
    );
    outbox.abort();
    server.abort();
    drop((tui, hosts));
    host.close().await;
}

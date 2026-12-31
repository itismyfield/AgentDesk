use super::*;
use axum::{Json, Router, routing::post};
use serde_json::Value;

const MESSAGES: &[(&str, bool)] = &[
    ("key=a2bC", false),
    ("Key: 1234", false),
    ("Key: ab_4", false),
    ("key: A!@b", false),
    ("key는 a2bC 야", false),
    ("계정: demo / a2bC", false),
    ("ID/PW: demo / abcd", false),
    ("admin / a2bC 로 로그인해줘", false),
    ("비번은 a2bC", false),
    ("패스워드 : a2bC", false),
    ("Pw를 a2bC 로 바꿔줘", false),
    ("Pw 를 a2bC 로 바꿔줘", false),
    ("비밀번호가 abcd 야", false),
    ("비밀번호를 1234 로 바꿔줘", false),
    ("비밀 번호는 abcd", false),
    ("비번은 abcd", false),
    ("비번이 1234", false),
    ("암호: abcd", false),
    ("암호를 1234", false),
    ("패스워드는 abcd", false),
    ("패스워드가 1234", false),
    ("pw는 abcd", false),
    ("pw가 1234", false),
    ("pw: abcd", false),
    ("DB_PW = 1234", false),
    ("비번\n1234", false),
    ("암호는 'abcd'", false),
    ("액세스 키: abcd", false),
    ("인증 키=1234", false),
    ("token=abcd", false),
    ("API_KEY = 1234", false),
    ("private-marker DB_PW=abcd", false),
    ("pw는 hunter2x 야", false),
    ("pw가 hunter2x 인데 접속이 안 돼", false),
    ("DB pw를 hunter2x 로 바꿔줘", false),
    ("DB_PW=hunter2x 로 접속해줘", false),
    ("pw hunter2x 로 접속해줘", false),
    ("DB_PASS=hunter2x", false),
    ("DBPW=hunter2x", false),
    ("서비스 키는 9f8e7d6c5b4a", false),
    ("password policy 확인 후 비밀번호를 1234 로 바꿔줘", false),
    ("pass rate 확인 후 다음 열쇠를 써 줘\nvQ8tmz", false),
    ("password policyXYZ", false),
    ("password: policy", false),
    ("pass through 확인\nDBPW=abcd", false),
    ("비밀 번호는 hunter2x 야", false),
    ("비밀키는 hunter2x 야", false),
    ("시크릿은 hunter2x 야", false),
    ("액세스 키는 hunter2x 야", false),
    ("보안 키는 hunter2x 야", false),
    ("개인 키는 hunter2x 야", false),
    ("pass는 hunter2x 야", false),
    ("pass: hunter2x", false),
    ("pass hunter2x", false),
    ("pass: abcd", false),
    ("PASS = 1234", false),
    ("pass를 abcd 로 바꿔줘", false),
    ("pass test 실패 원인 봐줘\n비번은 abcd", false),
    ("password policy 변경해줘", false),
    ("auth: hunter2x", false),
    ("pw: vQ8tmzR", false),
    ("DB_PASS=vQ8tmzR", false),
    ("DB_CRED=vQ8tmzR", false),
    ("passphrase vQ8tmzR", false),
    ("glpat-vQ8tmzR", false),
    ("npm_vQ8tmzR", false),
    ("hf_vQ8tmzR", false),
    ("mysql -u root -pvQ8tmzR", false),
    ("서버 비번은 sampleword 야", false),
    ("cookie=vQ8tmzR", false),
    ("op://<vault>/<item>/<field>", false),
    ("https://example.org/?key=vQ8tmzR", false),
    ("https://example.org/?sig=vQ8tmzR", false),
    ("비밀번호 hunter2x 로 접속해서 로그 봐줘", false),
    ("비밀번호가 hunter2x 인데 접속이 안 돼", false),
    ("비밀번호를 hunter2x 로 바꿔줘", false),
    ("암호 hunter2x 로 풀어줘", false),
    ("인증키 9f8e7d6c5b4a 로 호출해줘", false),
    ("토큰 9f8e7d6c5b4a39281706f5e4d3c2b1a0 으로 호출해줘", false),
    ("api key 9f8e7d6c5b4a 로 호출해줘", false),
    ("credential hunter2x 로 로그인", false),
    ("비번 hunter2x 로 접속해줘", false),
    ("private-marker 비번이 hunter2x 야", false),
    ("private-marker 비밀번호 hunter2x 로 접속", false),
    ("password hunter2x 로 접속해줘", false),
    ("서버 비번은 hunter2x 야", false),
    ("vQ8tmz\n다른 문장에 있는 열쇠로 다시 시도해줘", false),
    ("패스워드가 zx2v8q 라고 했어", false),
    (
        "0123456789abcdef0123456789abcdef01234567 변경의 토큰 사용량",
        false,
    ),
    (
        "https://hooks.slack.com/services/T000/B000/samplehook",
        false,
    ),
    ("https://discord.com/api/webhooks/12345/samplehook", false),
    ("토큰은 3만 개를 썼고", true),
    ("unit test pass rate 개선해줘", true),
    ("pass through 로직 수정해줘", true),
    ("pass args 구조 리팩터링해줘", true),
    ("pass flag 추가해줘", true),
    ("pass test 실패 원인 봐줘", true),
    ("pass context 전달 방식 변경해줘", true),
    ("암호는 저장하지 않습니다", true),
    ("암호를 저장하나요?", true),
    ("암호는 저장되나요?", true),
    ("토큰 갱신 방법 알려 줘", true),
    ("비밀번호 저장 위치 알려 줘", true),
    ("- key: channel_id 를 씁니다", true),
    ("key 단어의 뜻 알려줘", true),
    ("로그인 화면 / 회원 가입 화면 비교", true),
    ("alpha / beta 선택", true),
    ("auth: 실패한 이유", true),
    ("bypass 변경 abc123 의 author 확인", true),
    ("토큰 사용량 보여 줘", true),
    ("토큰 refresh 버그", true),
    ("이 코드의 토큰화 버그를 분석해줘", true),
    ("@dev https://github.com/o/r/pull/1 리뷰해줘", true),
    ("123456789012345의 cookie 처리 확인", true),
    ("0123456789abcdef0123456789abcdef01234567 변경 확인", true),
    ("간단한 요약", true),
];

async fn answer(Json(body): Json<Value>) -> Json<Value> {
    let question = &body["questions"]["q"];
    let options = question["criteria"].as_object().unwrap();
    let text = body["input"][0]["text"].as_str().unwrap();
    assert!(!body.to_string().contains("private-marker"));
    let key = {
        assert_eq!(options.len(), 4);
        let context: Value = serde_json::from_str(text).unwrap();
        assert!(matches!(
            context["채널"].as_str(),
            Some("개발·업무" | "개인·생활")
        ));
        assert_eq!(
            context.as_object().unwrap().len(),
            1 + usize::from(context.get("첫 글").is_some())
        );
        if let Some(message) = context.get("첫 글") {
            assert!(
                MESSAGES
                    .iter()
                    .any(|&(input, send)| send && message == input),
                "unexpected first message"
            );
            "하"
        } else {
            "중"
        }
    };
    let probabilities: serde_json::Map<String, Value> = options
        .keys()
        .map(|k| (k.clone(), json!(u8::from(k == key))))
        .collect();
    Json(
        json!({"answers":{"q":{"type":"choice","choice":key,"confidence":1.0,"probabilities":probabilities}}}),
    )
}

#[tokio::test]
async fn protected_input_stays_out_of_both_requests_and_local_choice_can_use_sonnet() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/", post(answer)))
            .await
            .unwrap();
    });
    let gate = DecisionGate::for_test(Default::default(), [Some("model-routing-test"), None], url);
    let long = format!("{}토큰=vQ8tmzR", "가".repeat(1200));
    let distant = format!("vQ8tmzR\n{}\n다음 열쇠를 확인해 줘", "가".repeat(1200));
    let cases = MESSAGES
        .iter()
        .map(|&(input, send)| ("ch-work", input, send));
    let private_roles = [
        ("family", "private-marker", false),
        ("family-abc", "private-marker", false),
        ("personal-desk", "private-marker", false),
        ("personal-obiseo", "private-marker", false),
        ("ch-SECRETARY", "private-marker", false),
        ("ch-obiseo", "private-marker", false),
        ("ch-생활", "private-marker", false),
        ("ch-가족", "private-marker", false),
        ("ch-비서", "private-marker", false),
        ("secretary", "private-marker", false),
        ("ch-reviewer", "private-marker", false),
        ("ch-demo-reviewer", "private-marker", false),
        ("ch-family", "private-marker", false),
        ("ch-assistant", "private-marker", false),
        ("ch-life", "private-marker", false),
        ("ch-체험단", "private-marker", false),
        ("life", "private-marker", false),
    ];
    for (agent, input, send) in cases.chain(private_roles).chain([
        ("ch-work", long.as_str(), false),
        ("ch-work", distant.as_str(), false),
    ]) {
        let (level, task) = difficulty(&gate, agent, input).await.unwrap();
        assert_eq!(level, if send { "하" } else { "중" });
        assert!(task.as_deref() == send.then_some(input));
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("models");
    let models = json!({"fetchedAt":chrono::Utc::now().timestamp_millis(),"models":[
        {"id":"Luna-edge"},{"id":"alias","display_name":"Helium"},{"id":"standard"}
    ]});
    std::fs::write(&file, models.to_string()).unwrap();
    let choices = super::super::with_test_claude_catalog_sources(
        file,
        dir.path().join("observations"),
        || {
            candidates(
                ChannelId::new(1),
                &[
                    ProviderKind::Claude,
                    ProviderKind::Unsupported("dot".into()),
                ],
            )
        },
    );
    assert!(
        choices
            .iter()
            .any(|row| row == &["claude", "standard", "low"])
    );
    assert!(choices.iter().all(|row| {
        row[0] == "claude"
            && !["haiku", "luna", "helium", "alias"]
                .iter()
                .any(|s| row[1].to_lowercase().contains(*s))
    }));
    assert!(
        choices
            .iter()
            .any(|row| row == &["claude", "sonnet", "low"])
    );
    #[cfg(unix)]
    {
        let path = dir.path().join("chat.py");
        let script = r#"import json, sys
assert sys.argv[1:] in (["chat", "중"], ["chat", "하"])
request = json.load(sys.stdin)
assert set(request) == {"task", "candidates"}
assert request["task"] == ("간단한 요약" if sys.argv[2] == "하" else None)
assert "private-marker" not in json.dumps(request)
assert request["candidates"]
choice = ["claude", "sonnet", "low"]
assert choice in request["candidates"]
print(json.dumps(choice))"#;
        std::fs::write(&path, script).unwrap();
        let command = ["python3", path.to_str().unwrap()].map(str::to_owned);
        for (agent, input, send) in private_roles.into_iter().chain([
            ("ch-work", "private-marker 비밀번호가 abcd 야", false),
            ("ch-work", "private-marker 패스워드가 1234 야", false),
            ("ch-work", "private-marker key=a2bC", false),
            ("ch-work", "private-marker 계정: demo / a2bC", false),
            ("ch-work", "간단한 요약", true),
        ]) {
            let (level, task) = difficulty(&gate, agent, input).await.unwrap();
            assert_eq!(level, if send { "하" } else { "중" });
            assert!(task.as_deref() == send.then_some(input));
            let result = assign(
                &command,
                &level,
                task.as_deref(),
                &choices,
                Instant::now() + Duration::from_secs(5),
            )
            .await
            .unwrap();
            assert_eq!(result, ["claude", "sonnet", "low"]);
        }
    }
    assert!(matches!(
        assign(&[], "하", None, &choices, Instant::now()).await,
        Err(Fallback::Deadline)
    ));
    assert!(matches!(
        assign(
            &[],
            "하",
            Some("간단한 요약"),
            &choices,
            Instant::now() + Duration::from_secs(2)
        )
        .await,
        Err(Fallback::NoAssignment)
    ));
    server.abort();
}

#[test]
fn auto_requires_both_decision_access_and_a_routing_command() {
    let gate = |key| DecisionGate::for_test(Default::default(), [key, None], String::new());
    let ready = gate(Some("model-routing-test"));
    let command = ["pick".into()];
    assert!(!can_route(&ready, &[]));
    assert!(!can_route(&ready, &[" ".into()]));
    assert!(!can_route(&gate(None), &command));
    assert!(can_route(&ready, &command));
}

#[tokio::test]
async fn live_deadline_uses_current_settings_only_for_the_active_receiver() {
    use ConversationRoute::{Current, Stale};
    use std::future::{pending, ready};
    for (owned, expected) in [(true, Current), (false, Stale)] {
        let route = live_route(Instant::now(), pending(), || owned)
            .await
            .unwrap();
        assert_eq!(route, expected);
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    for (resolved, expected) in [(Stale, Stale), (Current, Current)] {
        let route = live_route(deadline, ready(Ok(resolved)), || true)
            .await
            .unwrap();
        assert_eq!(route, expected);
    }
    assert!(
        live_route(deadline, ready(Err(anyhow::anyhow!("read failed"))), || {
            true
        })
        .await
        .is_err()
    );
}

#[tokio::test]
async fn missing_invalid_or_late_decision_keeps_usual_model_within_five_seconds() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route(
            "/empty",
            post(|| async { axum::http::StatusCode::NO_CONTENT }),
        )
        .route(
            "/invalid",
            post(|| async {
                Json(json!({"answers":{"q":{"type":"choice","choice":"unknown","confidence":1.0}}}))
            }),
        )
        .route(
            "/late",
            post(|body: Json<Value>| async {
                tokio::time::sleep(Duration::from_secs(6)).await;
                answer(body).await
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let usual = ChannelAssignment {
        provider: ProviderKind::Claude,
        model: "sonnet".into(),
        effort: "low".into(),
        reason: String::new(),
    };
    for (mode, expected) in [
        ("empty", "no_decision"),
        ("invalid", "no_decision"),
        ("late", "deadline"),
    ] {
        let gate = DecisionGate::for_test(
            Default::default(),
            [Some("model-routing-test"), None],
            format!("http://{addr}/{mode}"),
        );
        let start = Instant::now();
        let selected = select_or_usual(
            std::future::ready(usual.clone()),
            async {
                let (difficulty, _) = difficulty(&gate, "ch-work", "간단한 요약").await?;
                Ok(ChannelAssignment {
                    provider: ProviderKind::Claude,
                    model: "opus".into(),
                    effort: "high".into(),
                    reason: format!("selected:{difficulty}"),
                })
            },
            start + CHOICE_BUDGET,
        )
        .await;
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(
            selected,
            ChannelAssignment {
                reason: expected.into(),
                ..usual.clone()
            }
        );
    }
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn chat_cli_accepts_only_offered_triples_and_reads_text_from_stdin() {
    let script = r#"import json, sys
assert sys.argv[2:] == ["chat", "하"]
request = json.load(sys.stdin)
assert request["task"] and request["task"] not in " ".join(sys.argv)
choice = request["candidates"][0]
if sys.argv[1] == "other":
    choice[2] = "high"
print(json.dumps(choice))"#;
    let choices = [
        ["claude", "sonnet", "low"].map(str::to_owned),
        ["claude", "opus", "high"].map(str::to_owned),
    ];
    for mode in ["offered", "other"] {
        let command = ["python3", "-c", script, mode].map(str::to_owned);
        let result = pick_chat(
            &command,
            "하",
            Some("간단한 요약"),
            &choices,
            Duration::from_secs(3),
        )
        .await;
        assert_eq!(result, (mode == "offered").then(|| choices[0].clone()));
    }
}

#[tokio::test]
async fn http_uses_normal_defaults_without_changing_the_discord_choice() -> anyhow::Result<()> {
    use crate::services::chat::models::launch::auto_assignment_defaults;
    use ProviderKind::{Claude, Codex};

    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
    use crate::services::chat::runtime_store::channel_prefs::{change_surface, surfaces};
    use crate::services::session_host::terminal_choice::Mode;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = ChannelId::new(103);
    agents::insert_agent_channels_for_tests(&pool, "auto-solo", Some("103"), None).await;
    assert!(!agents::auto_channel_mode(&pool, 103, 103).await?);
    change_surface(&pool, channel.get(), |saved| saved.mode = Some(Mode::Tui))
        .await
        .unwrap();
    agents::set_auto_channel_mode(&pool, 103, 103, true).await?;
    assert_eq!(
        auto_assignment_defaults(Some(&pool), channel, &Claude, false).await?,
        None
    );
    assert!(agents::auto_channel_assignment(&pool, 103).await?.is_none());

    let AutoPlan::Pick(pick) =
        agents::prepare_auto_channel(&pool, 103, 103, &Claude, Some(1)).await?
    else {
        panic!("first Discord input should be eligible")
    };
    let choice = ChannelAssignment {
        provider: Claude,
        model: "sonnet".into(),
        effort: "low".into(),
        reason: "selected:중".into(),
    };
    assert_eq!(
        pick.finish(&pool, choice.clone()).await?,
        ConversationRoute::Assigned(choice.clone())
    );
    assert_eq!(
        surfaces(&pool).await.unwrap()[&channel.get()]
            .as_ref()
            .unwrap()
            .mode,
        Some(Mode::Tui)
    );
    for provider in [Claude, Codex] {
        assert_eq!(
            auto_assignment_defaults(Some(&pool), channel, &provider, false).await?,
            None
        );
    }
    assert_eq!(
        agents::auto_channel_assignment(&pool, 103).await?,
        Some(choice)
    );
    assert_eq!(
        auto_assignment_defaults(Some(&pool), channel, &Claude, true).await?,
        Some((Some("sonnet".to_string()), Some("low".to_string())))
    );
    #[cfg(unix)]
    check_auto_launches(&pool, channel).await?;
    pool.close().await;
    db.drop().await;
    Ok(())
}

#[cfg(unix)]
async fn check_auto_launches(pool: &sqlx::PgPool, parent: ChannelId) -> anyhow::Result<()> {
    use crate::services::chat::models::launch::auto_assignment_defaults;
    use crate::services::claude_tui::session::{
        ClaudeTuiLaunchConfig, account_launch_args_for_test,
    };
    use crate::services::codex::{CodexLaunchOptions, tui_option_args};
    use ProviderKind::{Antigravity, Claude, Codex};
    use adk_runtime::services::claude_command::ClaudeBinary;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir()?;
    for (id, provider, model, effort, account) in [
        (201, Claude, "sonnet", "low", Some("fixture")),
        (202, Claude, "opus", "high", None),
        (203, Codex, "gpt-6.3-astra", "high", None),
        (204, Antigravity, "gemini-pro", "low", None),
    ] {
        let AutoPlan::Pick(pick) =
            agents::prepare_auto_channel(pool, id, parent.get(), &Claude, Some(1)).await?
        else {
            panic!("expected a fresh thread")
        };
        let choice = ChannelAssignment {
            provider: provider.clone(),
            model: model.into(),
            effort: effort.into(),
            reason: "selected:중".into(),
        };
        let ConversationRoute::Assigned(saved) = pick.finish(pool, choice).await? else {
            panic!("expected an assignment")
        };
        let settings =
            auto_assignment_defaults(Some(pool), ChannelId::new(id), &saved.provider, true)
                .await?
                .unwrap();
        let bin = dir.path().join(saved.provider.as_str());
        std::fs::write(&bin, "#!/bin/sh\nprintf '%s\\n' \"${0##*/}\" \"$@\"\n")?;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700))?;
        let args = match saved.provider {
            Claude => {
                let launch = ClaudeTuiLaunchConfig {
                    tmux_session_name: id.to_string(),
                    working_dir: dir.path().into(),
                    claude_bin: ClaudeBinary::from_fixture_path(bin.to_str().unwrap()),
                    agentdesk_exe: "agentdesk".into(),
                    hook_endpoint: String::new(),
                    session_id: "fixture".into(),
                    system_prompt: None,
                    model: settings.0,
                    resume: false,
                };
                account_launch_args_for_test(&launch, settings.1.as_deref(), account).unwrap()
            }
            Codex => tui_option_args(
                &CodexLaunchOptions::new("")
                    .with_model(settings.0.as_deref())
                    .with_reasoning_effort(settings.1.as_deref()),
                false,
            ),
            Antigravity => {
                let mut launch = crate::services::agy_acp::Launch {
                    program: bin.clone(),
                    cwd: dir.path().into(),
                    resolution: None,
                    args: vec![],
                    env: vec![],
                    unset_env: vec![],
                };
                launch.on_screen(None, &settings);
                launch.args
            }
            _ => unreachable!(),
        };
        let output = std::process::Command::new(bin).args(args).output()?;
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout)?;
        let argv: Vec<_> = stdout.lines().collect();
        assert_eq!(argv[0], provider.as_str());
        let has = |k: &str, v: &str| argv.windows(2).any(|pair| pair == [k, v]);
        if provider == Codex {
            assert!(has("-m", model));
            assert!(has("-c", &format!(r#"model_reasoning_effort="{effort}""#)));
        } else {
            assert!(has("--model", model));
            assert!(has("--effort", effort));
        }
        if provider == Claude {
            assert_eq!(has("--permission-mode", "auto"), account.is_some());
            assert_eq!(
                argv.contains(&"--dangerously-skip-permissions"),
                account.is_none()
            );
        }
    }
    Ok(())
}

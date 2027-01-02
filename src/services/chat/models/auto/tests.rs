use super::super::live_auto_models_config;
use super::*;
use axum::{Json, Router, routing::post};
use serde_json::Value;

fn model_for_with(
    settings: &AutoModelsConfig,
    p: &ProviderKind,
    a: &str,
    d: &str,
    rows: &[Candidate],
) -> Option<Candidate> {
    model_for_channel(settings, p, work_channel_with(settings, a), d, rows)
}
fn readable_with(
    settings: &AutoModelsConfig,
    agent: &str,
    opener: &Opener<'_>,
    allowed: &[String],
    owner: Option<u64>,
) -> bool {
    let mut config = Config::default();
    config.discord.auto_reads_owner_text = allowed.to_vec();
    let opener = match opener {
        Opener::Routine => Opener::Routine,
        Opener::Person {
            actor,
            message_id,
            receiver_epoch,
        } => Opener::Person {
            actor: *actor,
            message_id: *message_id,
            receiver_epoch: *receiver_epoch,
        },
    };
    let usual = ProviderKind::Claude;
    let input = ConversationInput {
        channel: ChannelId::new(100),
        parent: ChannelId::new(100),
        usual: &usual,
        agent,
        text: "",
        same_provider_only: false,
        opener,
    };
    conversation_policy(Some(&config), settings, &input, owner).1
}
async fn judged_difficulty_with(
    settings: &AutoModelsConfig,
    gate: &DecisionGate,
    (agent, readable): (&str, bool),
    text: &str,
) -> Option<String> {
    judged_difficulty_for(gate, (work_channel_with(settings, agent), readable), text).await
}
async fn difficulty_with(
    settings: &AutoModelsConfig,
    gate: Option<&DecisionGate>,
    (agent, readable): (&str, bool),
    text: &str,
    deadline: Instant,
) -> String {
    difficulty_for(
        gate,
        (work_channel_with(settings, agent), readable),
        text,
        deadline,
    )
    .await
}
fn model_for(p: &ProviderKind, a: &str, d: &str, rows: &[Candidate]) -> Option<Candidate> {
    model_for_with(&live_auto_models_config(), p, a, d, rows)
}
fn company(
    leads: &[(ProviderKind, Option<f64>)],
    usual: &ProviderKind,
    d: &str,
) -> (usize, &'static str) {
    company_with(&live_auto_models_config(), leads, usual, d)
}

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
async fn protected_input_stays_out_of_the_request_and_lowest_models_are_never_offered() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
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
        let settings = live_auto_models_config();
        let level = judged_difficulty_with(
            &settings,
            &gate,
            (agent, work_channel_with(&settings, agent)),
            input,
        )
        .await
        .unwrap();
        assert_eq!(level, if send { "하" } else { "중" });
    }
    server.abort();
    let (seen, mut asked) = tokio::sync::mpsc::unbounded_channel();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let route = post(move |body: Json<Value>| {
        seen.send(body.0.to_string()).unwrap();
        answer(body)
    });
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/", route))
            .await
            .unwrap();
    });
    let gate = DecisionGate::for_test(Default::default(), [Some("model-routing-test"), None], url);
    let plain = MESSAGES.iter().find(|(_, send)| *send).unwrap().0;
    let receiver = crate::services::tui_o::ownership::OwnershipGate::default();
    for (agent, actor, text, sent) in [
        ("personal-desk", Some(7), plain, true),
        ("personal-desk", Some(8), plain, false),
        ("personal-desk", Some(7), "비번은 a2bC", false),
        ("family", Some(7), plain, false),
        ("family", None, plain, true),
        ("family", None, "비번은 a2bC", false),
        ("ch-family2", Some(8), plain, false),
        ("ch-lifecycle", Some(8), plain, false),
    ] {
        let opener = actor.map_or(Opener::Routine, |actor| Opener::Person {
            actor: UserId::new(actor),
            message_id: 1,
            receiver_epoch: (&receiver, 1),
        });
        let settings = live_auto_models_config();
        let readable = readable_with(
            &settings,
            agent,
            &opener,
            &["personal-desk".into()],
            Some(7),
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        difficulty_with(&settings, Some(&gate), (agent, readable), text, deadline).await;
        let body: Value = serde_json::from_str(&asked.try_recv().unwrap()).unwrap();
        let context: Value =
            serde_json::from_str(body["input"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            context["첫 글"].as_str(),
            sent.then_some(text),
            "{agent} {actor:?}"
        );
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
            candidates_with(
                &live_auto_models_config(),
                ChannelId::new(1),
                &[
                    ProviderKind::Claude,
                    ProviderKind::Unsupported("dot".into()),
                ],
            )
        },
    );
    assert!(!choices.iter().any(|row| row[1] == "standard"));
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
    server.abort();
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
async fn missing_invalid_or_late_decision_uses_the_usual_difficulty_within_budget() {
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
    for mode in ["empty", "invalid", "late"] {
        let gate = DecisionGate::for_test(
            Default::default(),
            [Some("model-routing-test"), None],
            format!("http://{addr}/{mode}"),
        );
        let start = Instant::now();
        let deadline = start + CHOICE_BUDGET - SAVE_MARGIN;
        let level = difficulty_with(
            &live_auto_models_config(),
            Some(&gate),
            ("ch-work", true),
            "간단한 요약",
            deadline,
        )
        .await;
        assert_eq!(level, "중", "{mode}");
        assert!(start.elapsed() < CHOICE_BUDGET, "{mode}");
    }
    server.abort();
}

#[test]
fn auto_picks_company_by_weekly_lead_and_hardest_preference() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    use ProviderKind::{Antigravity, Claude, Codex};
    let mut wrong = Vec::new();
    for (level, leads, usual, expected) in [
        (
            "중",
            [Some(10.0), Some(30.0), Some(20.0)],
            Claude,
            (Codex, "most"),
        ),
        (
            "중",
            [Some(26.0), Some(30.0), Some(20.0)],
            Claude,
            (Claude, "usual"),
        ),
        (
            "중",
            [Some(-40.0), Some(-20.0), None],
            Antigravity,
            (Codex, "most"),
        ),
        ("중", [None, None, None], Codex, (Codex, "unknown")),
        (
            "극상",
            [Some(-39.5), Some(-24.5), None],
            Codex,
            (Claude, "hardest"),
        ),
        (
            "극상",
            [Some(12.0), Some(9.0), None],
            Codex,
            (Claude, "hardest"),
        ),
        ("극상", [None, None, None], Codex, (Claude, "hardest")),
        (
            "상",
            [Some(-39.5), Some(-24.5), None],
            Codex,
            (Codex, "most"),
        ),
    ] {
        let leads: Vec<_> = [Claude, Codex, Antigravity]
            .into_iter()
            .zip(leads)
            .collect();
        let (at, basis) = company(&leads, &usual, level);
        let got = (leads[at].0.clone(), basis);
        if got != expected {
            wrong.push((level, leads, got, expected));
        }
    }
    let without_claude = [(Codex, Some(-24.5)), (Antigravity, Some(-10.0))];
    assert_eq!(company(&without_claude, &Codex, "극상"), (1, "most"));
    assert_eq!(company(&[(Codex, None)], &Claude, "극상"), (0, "only"));
    assert!(wrong.is_empty(), "{wrong:#?}");

    let neon = "gemini-4-neon-high";
    let carbon = "gemini-4-carbon-high";
    let gemini = [carbon, neon, "gemini-4-flash", "gemini-4-pro"];
    let astra = "gpt-6.3-astra";
    let opus = "claude-opus-4-5";
    for (provider, agent, models, expected) in [
        (Antigravity, "personal-desk", gemini, [neon; 4]),
        (Antigravity, "ch-생활", gemini, [neon; 4]),
        (Antigravity, "ch-life", gemini, [neon; 4]),
        (Antigravity, "ch-family2", gemini, [neon; 4]),
        (
            Antigravity,
            "ch-lifecycle",
            gemini,
            [neon, neon, carbon, carbon],
        ),
        (
            Codex,
            "personal-desk",
            ["gpt-6-sol", "gpt-6-luna", "gpt-6.2-astra", astra],
            [astra; 4],
        ),
        (
            Claude,
            "personal-desk",
            ["fable", "haiku", opus, "sonnet"],
            ["sonnet", "sonnet", opus, opus],
        ),
    ] {
        let rows = models.map(|model| [provider.as_str(), model, "high"].map(str::to_owned));
        for (level, expected) in ["하", "중", "상", "극상"].into_iter().zip(expected) {
            assert_eq!(
                model_for(&provider, agent, level, &rows).map(|[_, model, _]| model),
                Some(expected.to_owned()),
                "{agent} {level}"
            );
        }
    }
}

#[tokio::test]
async fn similar_usage_picks_the_configured_ai_instead_of_the_last_answer_pg() -> anyhow::Result<()>
{
    use crate::db::session_transcripts::{
        RecentContextBoundary, RecentContextBoundaryKind, record_recent_context_boundary,
    };
    use ProviderKind::{Antigravity, Claude, Codex};

    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    agents::insert_agent_channels_for_tests(&pool, "auto-solo", None, Some("103")).await;
    let pick = async |id, initial: &ProviderKind| -> anyhow::Result<agents::AutoPick> {
        let AutoPlan::Pick(pick) =
            agents::prepare_auto_channel(&pool, id, 103, initial, None).await?
        else {
            panic!("expected a new conversation in {id}")
        };
        Ok(pick)
    };
    let choice = |(provider, basis), level: &str| ChannelAssignment {
        provider,
        model: "selected".into(),
        effort: "medium".into(),
        reason: format!("selected:{level}:{basis}"),
    };
    let shared = crate::services::chat::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let card = async |current: &ProviderKind| {
        crate::services::chat::actions::build_status_report(&shared, current, ChannelId::new(103))
            .await
            .0
            .environment
    };
    let similar = [
        (Claude, Some(12.0)),
        (Codex, Some(10.0)),
        (Antigravity, Some(11.0)),
    ];
    let chosen_at = |leads: &[(ProviderKind, Option<f64>)], usual: &ProviderKind, level: &str| {
        let (at, basis) = company(leads, usual, level);
        (leads[at].0.clone(), basis)
    };
    let chosen =
        |leads: &[(ProviderKind, Option<f64>)], usual: &ProviderKind| chosen_at(leads, usual, "중");

    agents::set_auto_channel_mode(&pool, 103, 103, true).await?;
    let hardest = pick(103, &Codex).await?;
    let behind = [(Claude, Some(-39.5)), (Codex, Some(-24.5))];
    let selected = chosen_at(&behind, &hardest.provider, "극상");
    hardest.finish(&pool, choice(selected, "극상")).await?;
    assert_eq!(
        card(&Codex).await,
        "오토 · Claude · selected · 추론 강도 medium · 난이도 극상 · 가장 어려운 일에 먼저 쓰는 AI\n작업 폴더 없음"
    );
    agents::finish_switch(&pool, 103, &Codex, &Claude).await?;
    let cleared = RecentContextBoundary {
        kind: RecentContextBoundaryKind::Cleared,
        previous_session: None,
    };
    record_recent_context_boundary(Some(&pool), "103", &cleared).await?;
    assert_eq!(
        agents::channel_ai(&pool, 103, 103, &Codex, None).await?,
        Claude
    );
    let next = pick(103, &Claude).await?;
    assert_eq!(chosen(&similar, &next.provider), (Codex, "usual"));
    assert_eq!(next.current, Claude);

    assert_eq!(
        agents::channel_ai(&pool, 203, 103, &Codex, None).await?,
        Claude
    );
    let thread = pick(203, &Claude).await?;
    assert_eq!(chosen(&similar, &thread.provider), (Codex, "usual"));

    let selected = chosen(&similar, &next.provider);
    next.finish(&pool, choice(selected, "중")).await?;
    assert_eq!(
        card(&Claude).await,
        "오토 · Codex · selected · 추론 강도 medium · 난이도 중 · 남은 사용량이 비슷해 평소 AI\n작업 폴더 없음"
    );
    assert_eq!(
        agents::channel_selection(&pool, 103).await?,
        Some((Codex, Some(Claude)))
    );
    agents::finish_switch(&pool, 103, &Claude, &Codex).await?;
    record_recent_context_boundary(Some(&pool), "103", &cleared).await?;

    for id in [204, 103] {
        agents::channel_ai(&pool, id, 103, &Codex, None).await?;
        agents::channel_ai(&pool, id, 103, &Codex, Some(&Claude)).await?;
        agents::finish_switch(&pool, id, &Codex, &Claude).await?;
        assert!(matches!(
            agents::prepare_auto_channel(&pool, id, 103, &Claude, None).await?,
            AutoPlan::Ready(ConversationRoute::Current)
        ));
        assert_eq!(
            agents::channel_ai(&pool, id, 103, &Codex, None).await?,
            Claude
        );
    }
    agents::set_auto_channel_mode(&pool, 205, 103, true).await?;
    assert_eq!(pick(205, &Claude).await?.provider, Claude);

    sqlx::query(
        "UPDATE agents SET provider='antigravity', discord_channel_cdx=NULL,
            provider_channels='{\"antigravity\":\"103\"}' WHERE id='auto-solo'",
    )
    .execute(&pool)
    .await?;
    agents::set_auto_channel_mode(&pool, 103, 103, true).await?;
    let agy = pick(103, &Claude).await?;
    assert_eq!(chosen(&similar, &agy.provider), (Antigravity, "usual"));
    assert_eq!(chosen(&similar[..2], &agy.provider), (Claude, "most"));
    pool.close().await;
    db.drop().await;
    Ok(())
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
    use crate::services::claude_tui::session::{ClaudeTuiLaunchConfig, launch_args_for_test};
    use crate::services::codex::{CodexLaunchOptions, tui_option_args};
    use ProviderKind::{Antigravity, Claude, Codex};
    use adk_runtime::services::claude_command::ClaudeBinary;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir()?;
    for (id, provider, model, effort) in [
        (202, Claude, "opus", "high"),
        (203, Codex, "gpt-6.3-astra", "high"),
        (204, Antigravity, "gemini-pro", "low"),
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
                launch_args_for_test(&launch, settings.1.as_deref()).unwrap()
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
            assert!(argv.contains(&"--dangerously-skip-permissions"));
        }
    }
    Ok(())
}

#[test]
fn auto_models_live_reload_changes_picks_and_rejects_invalid() {
    use super::super::{auto_first_companies, selectable_models, with_test_claude_catalog_sources};
    use crate::config::load_from_path;
    use crate::config_live_reload::{ReloadOutcome, install, reload_from_path, test_live_guard};
    use ProviderKind::{Antigravity, Claude, Codex};
    use std::collections::HashMap;

    let _guard = test_live_guard(crate::config::test_env_lock::acquire_shared_test_env_lock());
    assert_eq!(crate::config::AUTO_EFFORT_LEVELS, effort::LEVELS);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agentdesk.yaml");
    let (desk, coder, adk) = ("personal-desk", "custom-coder", "project-agentdesk");
    let (neon, carbon, astra) = (
        "gemini-4-neon-high",
        "gemini-4-carbon-high",
        "gpt-6.3-astra",
    );
    let offered = [
        ("claude", "haiku", "low"),
        ("claude", "haiku", "medium"),
        ("claude", "sonnet", "low"),
        ("claude", "sonnet", "medium"),
        ("claude", "sonnet[1m]", "low"),
        ("claude", "opus", "high"),
        ("claude", "opus", "xhigh"),
        ("codex", "gpt-6-sol", "medium"),
        ("codex", "gpt-6-luna", "medium"),
        ("codex", astra, "medium"),
        ("codex", astra, "high"),
        ("antigravity", "gemini-4-neon-low", "low"),
        ("antigravity", neon, "high"),
        ("antigravity", carbon, "high"),
    ]
    .map(|(p, m, e)| [p, m, e].map(str::to_owned));
    let pick = |p: &ProviderKind, agent, level| {
        let list: Vec<_> = offered
            .iter()
            .filter(|r| r[0] == p.as_str())
            .cloned()
            .collect();
        model_for(p, agent, level, &list).map(|[_, m, e]| (m, e))
    };
    let pair = |m: &str, e: &str| Some((m.to_owned(), e.to_owned()));
    let leads = [(Claude, Some(26.0)), (Codex, Some(30.0))];
    let first_of = |key: &str| auto_first_companies().collect::<HashMap<_, _>>()[key];
    let applied = ReloadOutcome::Applied {
        restart_required: Vec::new(),
    };
    let save = |body: &str| std::fs::write(&path, body).unwrap();

    save("server: {port: 8791}\n");
    install(load_from_path(&path).unwrap());
    for (p, agent, level, model, strength) in [
        (Claude, desk, "하", "sonnet", "low"),
        (Claude, desk, "중", "sonnet", "medium"),
        (Claude, desk, "상", "opus", "high"),
        (Codex, desk, "중", astra, "medium"),
        (Antigravity, coder, "상", neon, "high"),
        (Antigravity, adk, "상", carbon, "high"),
    ] {
        assert_eq!(pick(&p, agent, level), pair(model, strength));
    }
    assert!(work(adk) && !work(coder));
    assert_eq!(company(&leads, &Claude, "중"), (0, "usual"));
    assert_eq!(company(&leads, &Claude, "극상"), (0, "hardest"));
    assert_eq!((first_of("극상"), first_of("상")), (Some("claude"), None));

    save(concat!(
        "server: {port: 8791}\ndiscord:\n  auto_models:\n",
        "    providers: {claude: {middle: [haiku]}, codex: {middle: [sol]}}\n",
        "    difficulties: {중: {tier: highest, effort: high}, 극상: {effort: high, first_company: codex}}\n",
        "    work_agents: [custom-coder]\n    similar_lead: 2.0\n",
    ));
    assert_eq!(reload_from_path(&path, || None), applied);
    for (p, agent, level, model, strength) in [
        (Claude, desk, "하", "haiku", "low"),
        (Claude, desk, "중", "opus", "high"),
        (Claude, desk, "극상", "opus", "high"),
        (Codex, desk, "하", "gpt-6-sol", "medium"),
        (Codex, desk, "상", astra, "high"),
        (Antigravity, coder, "상", carbon, "high"),
        (Antigravity, adk, "상", neon, "high"),
    ] {
        assert_eq!(pick(&p, agent, level), pair(model, strength));
    }
    assert!(work(coder) && !work(adk));
    assert_eq!(company(&leads, &Claude, "중"), (1, "most"));
    assert_eq!(company(&leads, &Claude, "극상"), (1, "hardest"));
    assert_eq!(first_of("극상"), Some("codex"));

    let catalog = dir.path().join("models");
    let models =
        json!({"fetchedAt": chrono::Utc::now().timestamp_millis(), "models": [{"id": "standard"}]});
    std::fs::write(&catalog, models.to_string()).unwrap();
    let (manual, auto_choices) =
        with_test_claude_catalog_sources(catalog, dir.path().join("observations"), || {
            let manual: Vec<_> = selectable_models(&Claude)
                .map(|e| e.value.into_owned())
                .collect();
            (
                manual,
                candidates_with(&live_auto_models_config(), ChannelId::new(1), &[Claude]),
            )
        });
    assert!(
        ["sonnet", "fable", "standard"]
            .iter()
            .all(|m| manual.iter().any(|x| x == m))
    );
    assert!(
        auto_choices.iter().any(|r| r[1] == "haiku") && auto_choices.iter().any(|r| r[1] == "opus")
    );
    assert!(!auto_choices.iter().any(|r| r[1] == "sonnet"));

    save("server: {port: 8791}\ndiscord: {auto_models: {difficulties: {중: {effort: turbo}}}}\n");
    let ReloadOutcome::Rejected { error } = reload_from_path(&path, || None) else {
        panic!("expected rejected reload");
    };
    assert!(error.contains("effort"), "{error}");
    assert_eq!(pick(&Claude, desk, "하"), pair("haiku", "low"));
    assert!(work(coder) && !work(adk) && first_of("극상") == Some("codex"));

    save(
        "server: {port: 8791}\ndiscord: {auto_models: {difficulties: {극상: {first_company: null}}}}\n",
    );
    assert_eq!(reload_from_path(&path, || None), applied);
    assert_eq!(first_of("극상"), None);
    assert_eq!(
        company(
            &[(Claude, Some(10.0)), (Codex, Some(30.0))],
            &Claude,
            "극상"
        ),
        (1, "most")
    );

    save(concat!(
        "server: {port: 8791}\ndiscord:\n  auto_models:\n",
        "    providers: {antigravity: {middle: [gemini-4-neon-high]}, claude: {middle: ['sonnet[1m]']}}\n",
    ));
    assert_eq!(reload_from_path(&path, || None), applied);
    assert_eq!(pick(&Antigravity, desk, "하"), pair(neon, "high"));
    assert_eq!(pick(&Claude, desk, "하"), pair("sonnet[1m]", "low"));
}

#[tokio::test]
async fn daily_personal_and_secretary_channels_never_pick_carbon_and_unlisted_models_fall_back_to_usual()
 {
    use crate::config::{AgentChannels, AgentDef, AgentKind, Config};
    use crate::config_live_reload::{install, test_live_guard};
    use crate::services::chat::make_shared_data_for_tests;
    use crate::services::chat::{shared_state::RegistryPorts, status::HealthRegistry};
    use ProviderKind::{Antigravity, Claude, Codex};

    let _guard = test_live_guard(crate::config::test_env_lock::acquire_shared_test_env_lock());
    let mut fresh = Config::default();
    fresh.agents.push(AgentDef {
        id: "ch-helper".into(),
        kind: Some(AgentKind::Secretary),
        o_home: None,
        memory_group: None,
        name: "Helper".into(),
        name_ko: None,
        provider: "claude".into(),
        claude: Default::default(),
        channels: AgentChannels::new(),
        peer_keywords: Vec::new(),
        peer_directory: true,
        link_previews: false,
        avatar_emoji: None,
        preferred_intake_node_labels: None,
    });
    fresh.discord.secretary_channels = vec!["55501".into()];
    install(fresh.clone());

    let defaults = AutoModelsConfig::default();
    let personal = [
        "ch-일상",
        "ch-개인",
        "ch-생활",
        "ch-daily",
        "ch-life",
        "personal-desk",
        "family",
        "ch-family2",
    ];
    for non_work in personal.into_iter().chain(["ch-helper"]) {
        assert!(!work(non_work), "{non_work}");
    }
    for coding in ["project-agentdesk", "ch-work", "ch-lifecycle"] {
        assert!(work(coding), "{coding}");
    }
    let receiver = crate::services::tui_o::ownership::OwnershipGate::default();
    let usual = Claude;
    let policy = |config: &Config, agent: &str, channel: u64, parent: u64| {
        let input = ConversationInput {
            channel: ChannelId::new(channel),
            parent: ChannelId::new(parent),
            usual: &usual,
            agent,
            text: "",
            same_provider_only: false,
            opener: Opener::Person {
                actor: UserId::new(7),
                message_id: 1,
                receiver_epoch: (&receiver, 1),
            },
        };
        conversation_policy(Some(config), &defaults, &input, Some(7))
    };
    assert_eq!(policy(&fresh, "ch-helper", 100, 100), (false, false));
    assert_eq!(policy(&fresh, "ch-work", 55501, 55501), (false, false));
    assert_eq!(policy(&fresh, "ch-work", 100, 100), (true, true));
    let mut allowed_helper = fresh.clone();
    allowed_helper.discord.auto_reads_owner_text = vec!["ch-helper".into()];
    assert_eq!(
        policy(&allowed_helper, "ch-helper", 100, 100),
        (false, true)
    );

    let gemini_rows = [
        ("antigravity", "gemini-4-carbon-high", "high"),
        ("antigravity", "gemini-4-neon-low", "low"),
        ("antigravity", "gemini-4-neon-high", "high"),
        ("antigravity", "gemini-4-neon-xhigh", "xhigh"),
        ("antigravity", "gemini-4-flash", "high"),
        ("antigravity", "gemini-5-aurora-high", "high"),
    ]
    .map(|(p, m, e)| [p, m, e].map(str::to_owned));
    let carbon_only = [["antigravity", "gemini-4-carbon-high", "high"].map(str::to_owned)];
    let mut carbon_hits = 0usize;
    for i in 0..40 {
        let agent = personal[i % personal.len()];
        let level = if i % 2 == 0 { "상" } else { "극상" };
        let [_, model, _] =
            model_for_with(&defaults, &Antigravity, agent, level, &gemini_rows).unwrap();
        carbon_hits += usize::from(model.contains("carbon"));
        assert!(
            model.starts_with("gemini-4-neon-"),
            "{agent} {level} -> {model}"
        );
        assert_eq!(
            model_for_with(&defaults, &Antigravity, agent, level, &carbon_only),
            None
        );
    }
    assert_eq!(carbon_hits, 0);
    for (agent, channel) in [("ch-helper", 100), ("ch-work", 55501)] {
        let (is_work, _) = policy(&fresh, agent, channel, channel);
        for level in ["상", "극상"] {
            let [_, model, _] =
                model_for_channel(&defaults, &Antigravity, is_work, level, &gemini_rows).unwrap();
            assert!(
                model.starts_with("gemini-4-neon-"),
                "{agent} {level} -> {model}"
            );
            assert_eq!(
                model_for_channel(&defaults, &Antigravity, is_work, level, &carbon_only),
                None
            );
        }
    }

    for (provider, row) in [
        (Claude.clone(), ["claude", "claude-nova-5", "high"]),
        (Claude.clone(), ["claude", "fable", "high"]),
        (Codex.clone(), ["codex", "gpt-6-sol", "high"]),
        (Codex.clone(), ["codex", "gpt-6-luna", "high"]),
        (Codex.clone(), ["codex", "gpt-6.3-astra-preview", "high"]),
        (Codex.clone(), ["codex", "gpt-7-quasar", "high"]),
        (
            Antigravity.clone(),
            ["antigravity", "gemini-4-flash", "high"],
        ),
        (
            Antigravity.clone(),
            ["antigravity", "gemini-5-aurora-high", "high"],
        ),
    ] {
        let rows = [row.map(str::to_owned)];
        for level in ["하", "중", "상", "극상"] {
            assert_eq!(
                model_for_with(&defaults, &provider, "project-agentdesk", level, &rows),
                None,
                "{provider:?} {level}"
            );
        }
    }

    let channel = ChannelId::new(55502);
    let shared = make_shared_data_for_tests();
    shared
        .overrides
        .model_overrides
        .insert(channel, "claude-usual-fallback".into());
    {
        let mut bot_settings = shared.settings.write().await;
        bot_settings.allowed_channel_ids.push(channel.get());
        bot_settings
            .channel_effort_levels
            .insert(channel.get().to_string(), "medium".into());
    }
    let registry = HealthRegistry::with_ports(RegistryPorts {
        clients: Box::new(()),
        api_timestamps: Default::default(),
        runtime: crate::services::chat::state::test_fixture::RUNTIME_PORTS,
        init: |_| {},
        reply: |_, _| {},
        identity: |_, _| unreachable!(),
        messenger: |_| unreachable!(),
    });
    registry.register("claude".into(), shared).await;
    let input = ConversationInput {
        channel,
        parent: channel,
        usual: &Claude,
        agent: "personal-desk",
        text: "오늘 일정 정리해 줘",
        same_provider_only: false,
        opener: Opener::Routine,
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    let fallback = select_or_usual(
        usual_assignment(&registry, &input, &Claude, deadline),
        async { None },
        deadline,
    )
    .await;
    assert_eq!(
        (
            fallback.provider,
            fallback.model.as_str(),
            fallback.effort.as_str(),
            fallback.reason.as_str()
        ),
        (Claude, "claude-usual-fallback", "medium", "no_candidates")
    );
}

#[test]
fn legacy_secretary_applies_to_posted_channel_only() {
    use ProviderKind::{Antigravity, Claude};

    let receiver = crate::services::tui_o::ownership::OwnershipGate::default();
    let usual = Claude;
    let rows = ["gemini-4-neon-high", "gemini-4-carbon-high"]
        .map(|m| ["antigravity", m, "high"].map(str::to_owned));
    let input = ConversationInput {
        channel: ChannelId::new(55502),
        parent: ChannelId::new(55501),
        agent: "ch-work",
        usual: &usual,
        text: "빌드 오류를 조사해 줘",
        same_provider_only: false,
        opener: Opener::Person {
            actor: UserId::new(7),
            message_id: 1,
            receiver_epoch: (&receiver, 1),
        },
    };
    let mut config = Config::default();
    for (listed, expected_work, expected_readable, expected_model) in [
        ("55501", true, true, "gemini-4-carbon-high"),
        ("55502", false, false, "gemini-4-neon-high"),
    ] {
        config.discord.secretary_channels = vec![listed.into()];
        let (is_work, readable) =
            conversation_policy(Some(&config), &config.discord.auto_models, &input, Some(7));
        assert_eq!(
            (is_work, readable),
            (expected_work, expected_readable),
            "listed={listed}"
        );
        let pick = model_for_channel(
            &config.discord.auto_models,
            &Antigravity,
            is_work,
            "상",
            &rows,
        )
        .unwrap();
        assert_eq!(pick[1], expected_model, "listed={listed}");
    }
    config.discord.auto_reads_owner_text = vec!["ch-work".into()];
    assert_eq!(
        conversation_policy(Some(&config), &config.discord.auto_models, &input, Some(7)),
        (false, true)
    );
}

#[test]
fn configured_daily_build_coder_keeps_highest_tier() {
    use crate::config::{AgentChannels, AgentDef, AgentKind};
    use crate::config_live_reload::{install, test_live_guard};
    use ProviderKind::{Antigravity, Claude};

    let _guard = test_live_guard(crate::config::test_env_lock::acquire_shared_test_env_lock());
    let receiver = crate::services::tui_o::ownership::OwnershipGate::default();
    let usual = Claude;
    let rows = ["gemini-4-neon-high", "gemini-4-carbon-high"]
        .map(|m| ["antigravity", m, "high"].map(str::to_owned));
    let person_input = |agent: &'static str, channel: u64| ConversationInput {
        channel: ChannelId::new(channel),
        parent: ChannelId::new(100),
        agent,
        usual: &usual,
        text: "빌드 오류를 조사해 줘",
        same_provider_only: false,
        opener: Opener::Person {
            actor: UserId::new(7),
            message_id: 1,
            receiver_epoch: (&receiver, 1),
        },
    };

    let mut config = Config::default();
    config.discord.auto_models.work_agents =
        Some(vec!["ch-daily-build".into(), "ch-개인화".into()]);
    install(config.clone());
    for agent in ["ch-daily-build", "ch-개인화"] {
        assert!(work(agent), "{agent}");
        let input = person_input(agent, 100);
        let (is_work, readable) =
            conversation_policy(Some(&config), &config.discord.auto_models, &input, Some(7));
        assert_eq!((is_work, readable), (true, false), "{agent}");
        for level in ["상", "극상"] {
            let pick = model_for_channel(
                &config.discord.auto_models,
                &Antigravity,
                is_work,
                level,
                &rows,
            )
            .unwrap();
            assert_eq!(pick[1], "gemini-4-carbon-high", "{agent} {level}");
        }
    }

    let defaults = AutoModelsConfig::default();
    let default_input = person_input("ch-daily-build", 100);
    assert_eq!(
        conversation_policy(None, &defaults, &default_input, Some(7)),
        (false, false)
    );

    config.discord.secretary_channels = vec!["101".into()];
    config.agents.push(AgentDef {
        id: "ch-daily-build".into(),
        kind: Some(AgentKind::Secretary),
        o_home: None,
        memory_group: None,
        name: "Daily Secretary".into(),
        name_ko: None,
        provider: "claude".into(),
        claude: Default::default(),
        channels: AgentChannels::new(),
        peer_keywords: Vec::new(),
        peer_directory: true,
        link_previews: false,
        avatar_emoji: None,
        preferred_intake_node_labels: None,
    });
    install(config.clone());
    assert!(!work("ch-daily-build"));
    for (agent, channel) in [("ch-daily-build", 100), ("ch-개인화", 101)] {
        let input = person_input(agent, channel);
        let (is_work, readable) =
            conversation_policy(Some(&config), &config.discord.auto_models, &input, Some(7));
        assert_eq!((is_work, readable), (false, false), "{agent} {channel}");
        let pick = model_for_channel(
            &config.discord.auto_models,
            &Antigravity,
            is_work,
            "상",
            &rows,
        )
        .unwrap();
        assert_eq!(pick[1], "gemini-4-neon-high", "{agent} {channel}");
    }
}

#[tokio::test]
async fn auto_models_live_reload_applies_to_next_conversation_and_manual_picker_keeps_non_auto_models_pg()
-> anyhow::Result<()> {
    use super::super::{
        SOURCE_PROVIDER_DEFAULT, launch::auto_assignment_defaults, validate_model_input,
        with_test_claude_catalog_sources,
    };
    use crate::config::load_from_path;
    use crate::config_live_reload::{
        ReloadOutcome, install, reload_from_path, test_live_guard_after_shared_test_env_lock,
    };
    use crate::services::chat::actions::model_options::{
        build_model_picker_option_specs, persist_model_picker_notice,
    };
    use crate::services::chat::make_shared_data_for_tests_with_storage;
    use ProviderKind::{Antigravity, Claude, Codex};

    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _live = test_live_guard_after_shared_test_env_lock();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("agentdesk.yaml");
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    agents::insert_agent_channels_for_tests(&pool, "auto-solo", Some("103"), None).await;
    agents::set_auto_channel_mode(&pool, 103, 103, true).await?;

    let offered = [
        ("claude", "haiku", "low"),
        ("claude", "haiku", "medium"),
        ("claude", "haiku", "high"),
        ("claude", "sonnet", "low"),
        ("claude", "sonnet", "medium"),
        ("claude", "sonnet", "high"),
        ("claude", "opus", "high"),
    ]
    .map(|(p, m, e)| [p, m, e].map(str::to_owned));

    let save = |body: &str| std::fs::write(&path, body).unwrap();
    let apply_pick = async |channel: u64, level: &str| -> anyhow::Result<(String, String)> {
        let AutoPlan::Pick(pick) =
            agents::prepare_auto_channel(&pool, channel, 103, &Claude, Some(1)).await?
        else {
            panic!("expected new conversation pick for {channel}");
        };
        let [_, model, strength] =
            model_for(&Claude, "auto-solo", level, &offered).expect("claude model must match");
        let choice = ChannelAssignment {
            provider: Claude.clone(),
            model: model.clone(),
            effort: strength.clone(),
            reason: format!("selected:{level}:only"),
        };
        assert_eq!(
            pick.finish(&pool, choice.clone()).await?,
            ConversationRoute::Assigned(choice)
        );
        Ok((model, strength))
    };

    save("server: {port: 8791}\n");
    install(load_from_path(&path)?);
    assert_eq!(
        apply_pick(103, "중").await?,
        ("sonnet".into(), "medium".into())
    );

    save(concat!(
        "server: {port: 8791}\ndiscord:\n  auto_models:\n",
        "    providers: {claude: {middle: [haiku]}}\n",
        "    difficulties: {중: {effort: high}}\n",
    ));
    assert_eq!(
        reload_from_path(&path, || None),
        ReloadOutcome::Applied {
            restart_required: Vec::new()
        }
    );
    assert!(matches!(
        agents::prepare_auto_channel(&pool, 103, 103, &Claude, Some(2)).await?,
        AutoPlan::Ready(ConversationRoute::Assigned(ref saved))
            if saved.model == "sonnet" && saved.effort == "medium"
    ));
    assert_eq!(
        auto_assignment_defaults(Some(&pool), ChannelId::new(103), &Claude, true).await?,
        Some((Some("sonnet".into()), Some("medium".into())))
    );
    assert_eq!(
        apply_pick(203, "중").await?,
        ("haiku".into(), "high".into())
    );

    save("server: {port: 8791}\ndiscord: {auto_models: {difficulties: {중: {effort: turbo}}}}\n");
    let ReloadOutcome::Rejected { error } = reload_from_path(&path, || None) else {
        panic!("expected invalid auto_models reload rejection");
    };
    assert!(error.contains("effort"), "{error}");
    assert_eq!(
        apply_pick(204, "중").await?,
        ("haiku".into(), "high".into())
    );

    let catalog = dir.path().join("claude-models.json");
    std::fs::write(
        &catalog,
        json!({"fetchedAt": chrono::Utc::now().timestamp_millis(), "models": [{"id": "claude-custom-9"}]})
            .to_string(),
    )?;
    let specs = with_test_claude_catalog_sources(catalog, dir.path().join("obs.json"), || {
        build_model_picker_option_specs(&Claude, None, None, "default", SOURCE_PROVIDER_DEFAULT)
    });
    for manual in ["fable", "haiku", "sonnet", "opus", "claude-custom-9"] {
        assert!(
            specs.iter().any(|entry| entry.value == manual),
            "manual picker missing {manual}"
        );
        assert!(validate_model_input(&Claude, manual).is_ok(), "{manual}");
    }
    for (provider, manual) in [
        (&Codex, "gpt-6-sol"),
        (&Codex, "gpt-6-luna"),
        (&Antigravity, "gemini-4-carbon-high"),
        (&Antigravity, "gemini-4-flash"),
    ] {
        assert!(validate_model_input(provider, manual).is_ok(), "{manual}");
    }

    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let channel = ChannelId::new(103);
    let notice = persist_model_picker_notice(
        &shared,
        "test-token",
        channel,
        &Claude,
        Some(Some("fable".into())),
    )
    .await?;
    assert!(notice.contains("오토를 껐어요."), "{notice}");
    assert!(notice.contains("`fable`"), "{notice}");
    assert!(!agents::auto_channel_mode(&pool, 103, 103).await?);
    assert_eq!(
        channel_launch_settings(&shared, channel)
            .await
            .model_for_turn(&Claude),
        Some("fable".to_string())
    );

    pool.close().await;
    db.drop().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn decision_fixture_records_total_and_first_text_counts_for_family_allowlist_and_secret_cases()
 {
    use crate::services::chat::terminal::relay_e2e::discord_mock::{
        self, DecisionFixture, DiscordMockState, NON_OWNER_USER_ID, USER_ID,
    };
    use std::sync::atomic::Ordering;

    let dir = tempfile::tempdir().unwrap();
    let events_path = dir.path().join("fake-discord-events.jsonl");
    let mock = DiscordMockState::new();
    *mock.decision_fixture.lock().unwrap() = Some(DecisionFixture::Answer);
    *mock.events.lock().unwrap() = Some(std::fs::File::create(&events_path).unwrap());
    let (origin, _, server) = discord_mock::start(mock.clone()).await;
    let gate = DecisionGate::for_test(
        Default::default(),
        [Some("fake-decision-fixture"), None],
        format!("{origin}/api/v10/decision-fixture"),
    );
    let receiver = crate::services::tui_o::ownership::OwnershipGate::default();
    let allowed = vec!["family-allowed".to_string()];
    let cases = [
        ("family-allowed", USER_ID, "오늘 일정 정리해 줘"),
        ("family-blocked", USER_ID, "가족 모임 사진 정리해 줘"),
        ("family-allowed", NON_OWNER_USER_ID, "생활 가계부 정리해 줘"),
        ("family-allowed", USER_ID, "서버 비번은 synthetic9876 야"),
    ];
    let settings = AutoModelsConfig::default();
    for (agent, actor, text) in cases {
        let opener = Opener::Person {
            actor: UserId::new(actor),
            message_id: 1,
            receiver_epoch: (&receiver, 1),
        };
        let can_read = readable_with(&settings, agent, &opener, &allowed, Some(USER_ID));
        let deadline = Instant::now() + Duration::from_secs(2);
        let chosen =
            difficulty_with(&settings, Some(&gate), (agent, can_read), text, deadline).await;
        assert_eq!(chosen, "중", "{agent} {actor}");
    }
    assert_eq!(mock.decision_calls.load(Ordering::SeqCst), cases.len());
    assert_eq!(mock.decision_first_text_calls.load(Ordering::SeqCst), 1);
    let inputs = mock.decision_inputs.lock().unwrap().clone();
    assert_eq!(inputs.len(), cases.len());
    let control: Value = serde_json::from_str(&inputs[0]).unwrap();
    assert_eq!(control["채널"], "개인·생활");
    assert_eq!(control["첫 글"], "오늘 일정 정리해 줘");
    for (idx, withheld) in [
        (1, "가족 모임 사진 정리해 줘"),
        (2, "생활 가계부 정리해 줘"),
        (3, "synthetic9876"),
    ] {
        let payload: Value = serde_json::from_str(&inputs[idx]).unwrap();
        assert_eq!(payload["채널"], "개인·생활");
        assert!(payload.get("첫 글").is_none(), "{payload}");
        assert!(!inputs[idx].contains(withheld), "{}", inputs[idx]);
    }
    server.abort();

    let log = std::fs::read_to_string(&events_path).unwrap();
    let records: Vec<Value> = log
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|row| row.get("event")?.get("decision_fixture").cloned())
        .collect();
    assert_eq!(records.len(), cases.len(), "{log}");
    assert_eq!(
        records,
        vec![
            json!({"calls": 1, "with_first_text": 1, "has_first_text": true}),
            json!({"calls": 2, "with_first_text": 1, "has_first_text": false}),
            json!({"calls": 3, "with_first_text": 1, "has_first_text": false}),
            json!({"calls": 4, "with_first_text": 1, "has_first_text": false}),
        ]
    );
    for forbidden in [
        "가족 모임 사진 정리해 줘",
        "생활 가계부 정리해 줘",
        "synthetic9876",
    ] {
        assert!(!log.contains(forbidden), "event log leaked {forbidden}");
    }
}

use super::*;
use axum::{Json, Router, routing::post};
use serde_json::Value;

async fn answer(Json(body): Json<Value>) -> Json<Value> {
    let question = &body["questions"]["q"];
    let options = question["criteria"].as_object().unwrap();
    let text = body["input"][0]["text"].as_str().unwrap();
    assert!(!body.to_string().contains("private-marker"));
    let key: &str = if options.contains_key("하") {
        assert_eq!(options.len(), 4);
        let context: Value = serde_json::from_str(text).unwrap();
        assert!(context["채널"].is_string());
        if let Some(message) = context.get("첫 글") {
            assert_eq!(message, "간단한 요약");
            "하"
        } else {
            "중"
        }
    } else {
        assert_eq!(text, "하");
        assert!(options.values().any(|v| v == "claude standard low"));
        assert!(options.values().all(|v| {
            let row = v.as_str().unwrap().to_lowercase();
            row.starts_with("claude ")
                && !["haiku", "luna", "helium", "alias"]
                    .iter()
                    .any(|s| row.contains(*s))
        }));
        options
            .iter()
            .find(|(_, v)| *v == "claude sonnet low")
            .unwrap()
            .0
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
    let gate = DecisionGate::for_test(Default::default(), [Some("fixture"), None], url);
    let secret = format!("private-marker {}토큰=fixture", "가".repeat(1200));
    for (agent, text) in [("family", "private-marker"), ("ch-work", secret.as_str())] {
        let (level, task) = difficulty(&gate, agent, text).await.unwrap();
        assert_eq!((level.as_str(), task), ("중", None));
    }
    let (level, task) = difficulty(&gate, "ch-work", "간단한 요약").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("models");
    let models = json!({"fetchedAt":chrono::Utc::now().timestamp_millis(),"models":[
        {"id":"Luna-edge"},{"id":"alias","display_name":"Helium"},{"id":"standard"}
    ]});
    std::fs::write(&file, models.to_string()).unwrap();
    let choices = super::super::with_test_claude_catalog_sources(
        file,
        dir.path().join("observations"),
        || candidates(ChannelId::new(1), &[ProviderKind::Claude]),
    );
    let result = assign(
        &gate,
        &[],
        &level,
        task.as_deref(),
        choices,
        Instant::now() + Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(result, ["claude", "sonnet", "low"]);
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

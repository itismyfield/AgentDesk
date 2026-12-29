use super::*;

fn render(outcome: Outcome, elapsed: Option<u64>, context: Option<u8>) -> String {
    super::render(
        outcome,
        Footer {
            elapsed_ms: elapsed,
            context_pct: context,
            ..Footer::default()
        },
    )
}

#[test]
fn footer_omits_unknown_or_unsafe_model_fields_and_keeps_independent_metadata() {
    for (model, expected) in [
        (Model::default(), "-# ⏱️ 1초"),
        (
            Model {
                name: Some("  "),
                effort: Some(" "),
                ..Model::default()
            },
            "-# ⏱️ 1초",
        ),
        (
            Model {
                name: Some("a\n-# injection"),
                effort: Some("()"),
                ..Model::default()
            },
            "-# ⏱️ 1초",
        ),
        (
            Model {
                name: Some("gpt-6.2-sol"),
                effort: None,
                ..Model::default()
            },
            "-# ⏱️ 1초 · gpt-6.2-sol",
        ),
        (
            Model {
                name: None,
                effort: Some("ultra"),
                ..Model::default()
            },
            "-# ⏱️ 1초 · ultra",
        ),
        (
            Model {
                name: Some("Opus"),
                effort: None,
                fast: true,
                ..Model::default()
            },
            "-# ⏱️ 1초 · Opus (fast)",
        ),
    ] {
        let line = super::render(
            Outcome::Completed,
            Footer {
                elapsed_ms: Some(1000),
                model,
                quota: Some(quota::Quota::default()),
                ..Footer::default()
            },
        );
        assert!(!line.contains("()"));
        assert_eq!(line, expected);
    }
}

#[test]
fn claude_record_rate_limit_precedence_decides_the_footer() {
    use crate::domain::provider_error::{FailureEvidence, claude_failure};
    use serde_json::json;

    let provider_limit = "The provider rate limit was reached";
    let five_hour = "You've hit your 5-hour limit";
    let account_limited = |failure: Option<FailureEvidence>| {
        Outcome::from(failure.unwrap()) == Outcome::AccountLimited
    };
    for (text, code, limited) in [
        (provider_limit, None, true),
        (
            "API Error: Server is temporarily limiting requests (not your usage limit) · The provider rate limit was reached",
            None,
            true,
        ),
        (five_hour, None, true),
        (
            "You've hit your 5-hour limit · resets 7pm (Asia/Seoul)",
            None,
            true,
        ),
        ("HTTP 429", Some("rate_limit"), true),
        ("New diagnostic", Some("rate_limit"), true),
        ("context window", Some("rate_limit"), true),
        (five_hour, Some("authentication_failed"), false),
        ("HTTP 429", None, false),
        (
            "HTTP 429: Server is temporarily limiting requests (not your usage limit)",
            None,
            false,
        ),
        ("API connection timed out", None, false),
    ] {
        let mut assistant = json!({"type":"assistant", "isApiErrorMessage":true,
            "message":{"content":[{"type":"text","text":text}]}});
        let mut result = json!({"type":"result", "is_error":true, "result":text});
        if let Some(code) = code {
            assistant["error"] = json!(code);
            result["error"] = json!(code);
        }
        for row in [&assistant, &result] {
            assert_eq!(
                render(claude_failure(row).unwrap().into(), None, None)
                    .contains("계정 사용량 한도"),
                limited,
                "{row}"
            );
        }
        assert_eq!(
            account_limited(FailureEvidence::terminal(
                claude_failure(&assistant),
                claude_failure(&result)
            )),
            limited,
            "{result}"
        );

        assistant["isApiErrorMessage"] = json!(false);
        result["is_error"] = json!(false);
        assert!(claude_failure(&assistant).is_none() && claude_failure(&result).is_none());
    }

    let error = json!({"type":"assistant", "isApiErrorMessage":true, "error":"rate_limit",
        "message":{"content":[{"type":"text","text":five_hour}]}});
    let mut sdk_error = error.clone();
    sdk_error
        .as_object_mut()
        .unwrap()
        .remove("isApiErrorMessage");
    assert!(account_limited(claude_failure(&sdk_error)));
    let mut sidechain = error.clone();
    sidechain["isSidechain"] = json!(true);
    let mut refusal = error;
    refusal["message"]["stop_reason"] = json!("refusal");
    for row in [sidechain, refusal] {
        assert!(!account_limited(claude_failure(&row)));
    }

    for (assistant_text, assistant_code, result_text, result_code, limited) in [
        (
            five_hour,
            None,
            "Request failed",
            Some("authentication_failed"),
            false,
        ),
        (
            "Request failed",
            Some("authentication_failed"),
            five_hour,
            None,
            false,
        ),
        (
            "New diagnostic",
            Some("rate_limit"),
            "Request failed",
            None,
            true,
        ),
        (
            "New diagnostic",
            Some("rate_limit"),
            "Connection refused",
            None,
            true,
        ),
        ("Connection refused", None, five_hour, None, true),
    ] {
        let assistant = json!({"type":"assistant","isApiErrorMessage":true,"error":assistant_code,
            "message":{"content":[{"type":"text","text":assistant_text}]}});
        let result =
            json!({"type":"result","is_error":true,"result":result_text,"error":result_code});
        assert_eq!(
            account_limited(FailureEvidence::terminal(
                claude_failure(&assistant),
                claude_failure(&result)
            )),
            limited,
            "{assistant} {result}"
        );
    }

    let refused =
        "API Error: Connection refused — a firewall or proxy may be blocking it (ECONNREFUSED)";
    let mut assistant = json!({"type":"assistant","isApiErrorMessage":true,"error":"server_error",
        "message":{"content":[{"type":"text","text":refused}]}});
    let mut result = json!({"type":"result","is_error":true,"result":refused});
    let ended = FailureEvidence::terminal(claude_failure(&assistant), claude_failure(&result));
    let generic = json!({"type":"assistant","isApiErrorMessage":true,"error":"server_error",
        "message":{"content":[{"type":"text","text":"Request failed"}]}});
    let clarified = FailureEvidence::terminal(claude_failure(&generic), claude_failure(&result));
    let coded =
        json!({"type":"result","is_error":true,"result":"Request failed","error":"ECONNREFUSED"});
    for failure in [&assistant, &result, &coded]
        .map(claude_failure)
        .into_iter()
        .chain([ended, clarified])
    {
        assert_eq!(
            render(failure.unwrap().into(), None, None),
            "-# 답변 실행 실패\n모델 서버에 연결하지 못했어요. 잠시 뒤 같은 요청을 다시 보내 주세요."
        );
    }
    assistant.as_object_mut().unwrap().remove("error");
    assistant["isApiErrorMessage"] = json!(false);
    result["is_error"] = json!(false);
    assert!(claude_failure(&assistant).is_none() && claude_failure(&result).is_none());
}

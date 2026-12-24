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
fn elapsed_completion_uses_clock_and_keeps_context_order() {
    assert_eq!(
        render(Outcome::Completed, Some(150_000), Some(45)),
        "-# ⏱️ 2분 30초 · 📦 45%"
    );
}

fn canonical_pattern() -> regex::Regex {
    let duration = r"(?:\d+시간 \d+분|\d+분(?: \d+초)?|\d+초)";
    let percent = r"(?:100|[1-9]?\d)";
    regex::Regex::new(&format!(
        r"^-# (?:⏱️ {duration}(?: · 📦 {percent}%)?|✅(?: 완료| · 📦 {percent}%)|(?:⏹ 중단|⚠️ 오류)(?: · {duration})?(?: · 📦 {percent}%)?)$"
    )).unwrap()
}

#[test]
fn canonical_completed_cancelled_and_failed_examples_match_exactly() {
    for (outcome, milliseconds, percent, expected) in [
        (
            Outcome::Completed,
            Some(434_000),
            Some(45),
            "-# ⏱️ 7분 14초 · 📦 45%",
        ),
        (
            Outcome::Cancelled,
            Some(123_000),
            Some(41),
            "-# ⏹ 중단 · 2분 3초 · 📦 41%",
        ),
        (Outcome::Failed, Some(12_000), None, "-# ⚠️ 오류 · 12초"),
        (Outcome::Completed, None, None, "-# ✅ 완료"),
        (Outcome::Cancelled, None, None, "-# ⏹ 중단"),
        (Outcome::Failed, None, None, "-# ⚠️ 오류"),
        (Outcome::Completed, None, Some(45), "-# ✅ · 📦 45%"),
        (Outcome::Cancelled, None, Some(45), "-# ⏹ 중단 · 📦 45%"),
        (Outcome::Failed, None, Some(45), "-# ⚠️ 오류 · 📦 45%"),
    ] {
        assert_eq!(render(outcome, milliseconds, percent), expected);
    }
}

#[test]
fn elapsed_milliseconds_floor_at_every_second_minute_and_hour_boundary() {
    for (milliseconds, expected) in [
        (0, "0초"),
        (999, "0초"),
        (1000, "1초"),
        (59_000, "59초"),
        (59_999, "59초"),
        (60_000, "1분"),
        (60_999, "1분"),
        (61_000, "1분 1초"),
        (3_599_000, "59분 59초"),
        (3_599_999, "59분 59초"),
        (3_600_000, "1시간 0분"),
        (3_600_999, "1시간 0분"),
        (3_660_000, "1시간 1분"),
        (7_199_999, "1시간 59분"),
        (7_200_000, "2시간 0분"),
        (86_400_000, "24시간 0분"),
        (u64::MAX, "5124095576030시간 25분"),
    ] {
        for outcome in [Outcome::Completed, Outcome::Cancelled, Outcome::Failed] {
            let prefix = match outcome {
                Outcome::Completed => "-# ⏱️ ",
                Outcome::Cancelled => "-# ⏹ 중단 · ",
                Outcome::Failed
                | Outcome::AccountLimited
                | Outcome::ModelUnavailable
                | Outcome::AuthenticationFailed => "-# ⚠️ 오류 · ",
            };
            assert_eq!(
                render(outcome, Some(milliseconds), None),
                format!("{prefix}{expected}")
            );
        }
    }
}

#[test]
fn all_percent_values_and_elapsed_extremes_are_bounded_single_lines_in_the_canonical_grammar() {
    let pattern = canonical_pattern();
    for outcome in [Outcome::Completed, Outcome::Cancelled, Outcome::Failed] {
        for milliseconds in [
            None,
            Some(0),
            Some(59_999),
            Some(60_000),
            Some(3_599_999),
            Some(3_600_000),
            Some(u64::MAX),
        ] {
            for percent in std::iter::once(None).chain((0..=u8::MAX).map(Some)) {
                let line = render(outcome, milliseconds, percent);
                assert!(!line.is_empty());
                assert!(line.encode_utf16().count() <= 80, "{line:?}");
                assert!(!line.chars().any(char::is_control), "{line:?}");
                assert!(pattern.is_match(&line), "{line:?}");
                if let Some(percent) = percent {
                    assert!(
                        line.ends_with(&format!("📦 {}%", percent.min(100))),
                        "{line:?}"
                    );
                } else {
                    assert!(!line.contains('📦'));
                }
            }
        }
    }
}

#[test]
fn canonical_grammar_requires_the_completed_space_and_rejects_extra_status_text() {
    let pattern = canonical_pattern();
    for accepted in [
        "-# ⏱️ 7분 14초 · 📦 45%",
        "-# ⏹ 중단 · 2분 3초 · 📦 41%",
        "-# ⚠️ 오류 · 12초",
    ] {
        assert!(pattern.is_match(accepted), "{accepted:?}");
    }
    for rejected in [
        "-# ✅ · 7분 14초 · 📦 45%",
        "-# ✅",
        "-# ✅ 완료 · 📦 45%",
        "-# ⏹ 중단 2분 3초",
        "-# ⏱️ 1초 · 📦 101%",
        "-# ⏱️ 1초 · 도구 실행 중",
        "answer\n-# ✅ 완료",
    ] {
        assert!(!pattern.is_match(rejected), "{rejected:?}");
    }
}

#[test]
fn end_date_changes_at_kst_midnight_only() {
    for (start, end, expected) in [
        (
            "2026-12-31T14:59:59Z",
            "2026-12-31T15:00:01Z",
            "01/01 00:00",
        ),
        ("2026-10-19T23:59:59Z", "2026-10-20T00:00:01Z", "09:00"),
    ] {
        for (outcome, prefix) in [
            (Outcome::Completed, "-# ⏱️ 2초"),
            (Outcome::Cancelled, "-# ⏹ 중단 · 2초"),
            (Outcome::Failed, "-# ⚠️ 오류 · 2초"),
        ] {
            assert_eq!(
                super::render(
                    outcome,
                    Footer {
                        elapsed_ms: Some(2000),
                        started: Some(start.parse().unwrap()),
                        ended: Some(end.parse().unwrap()),
                        model: Model {
                            name: Some("Opus 4.6"),
                            effort: Some("high"),
                            fast: true
                        },
                        context_pct: Some(45),
                        ..Footer::default()
                    }
                ),
                format!("{prefix} ({expected}) · Opus 4.6 (high, fast) · 📦 45%")
            );
        }
    }
}

#[test]
fn footer_omits_unknown_or_unsafe_model_fields_and_keeps_independent_metadata() {
    for (model, expected) in [
        (Model::default(), "-# ⏱️ 1초"),
        (
            Model {
                name: Some("  "),
                effort: Some(" "),
                fast: false,
            },
            "-# ⏱️ 1초",
        ),
        (
            Model {
                name: Some("a\n-# injection"),
                effort: Some("()"),
                fast: false,
            },
            "-# ⏱️ 1초",
        ),
        (
            Model {
                name: Some("gpt-6.2-sol"),
                effort: None,
                fast: false,
            },
            "-# ⏱️ 1초 · gpt-6.2-sol",
        ),
        (
            Model {
                name: None,
                effort: Some("ultra"),
                fast: false,
            },
            "-# ⏱️ 1초 · ultra",
        ),
        (
            Model {
                name: Some("Opus"),
                effort: None,
                fast: true,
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
fn claude_record_rate_limit_precedence_matches_notice_and_footer() {
    use crate::domain::provider_error::{FailureEvidence, claude_failure};
    use crate::services::agent_protocol::StreamMessage;
    use crate::services::session_backend::{
        StreamLineState, observe_stream_context, parse_stream_message_with_state,
    };
    use serde_json::json;

    let provider_limit = "The provider rate limit was reached";
    let five_hour = "You've hit your 5-hour limit";
    let now = "2026-12-24T00:00:00Z".parse().unwrap();
    for (text, code, limited, kst) in [
        (provider_limit, None, true, false),
        (
            "API Error: Server is temporarily limiting requests (not your usage limit) · The provider rate limit was reached",
            None,
            true,
            false,
        ),
        (five_hour, None, true, false),
        (
            "You've hit your 5-hour limit · resets 7pm (Asia/Seoul)",
            None,
            true,
            true,
        ),
        ("HTTP 429", Some("rate_limit"), true, false),
        ("New diagnostic", Some("rate_limit"), true, false),
        ("context window", Some("rate_limit"), true, false),
        (five_hour, Some("authentication_failed"), false, false),
        ("HTTP 429", None, false, false),
        (
            "HTTP 429: Server is temporarily limiting requests (not your usage limit)",
            None,
            false,
            false,
        ),
        ("API connection timed out", None, false, false),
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
        let mut state = StreamLineState::new();
        observe_stream_context(&assistant, &mut state);
        let Some(StreamMessage::Error {
            recorded_limit: recorded,
            message,
            ..
        }) = parse_stream_message_with_state(&result, &state)
        else {
            panic!("missing failure: {result}")
        };
        assert_eq!(text, message);
        assert_eq!(
            recorded,
            code.map(|value| value == "rate_limit")
                .or(limited.then_some(true))
        );
        let notice = provider_failure_summary("Claude", text, "", recorded, now, || {
            panic!("no inferred Claude reset")
        })
        .expect("not a prompt-length failure");
        assert_eq!(notice.contains("계정 사용량 한도"), limited, "{result}");
        assert_eq!(notice.contains("!clear"), !limited, "{result}");
        assert_eq!(notice.contains("재설정 시각"), kst);
        if kst {
            assert!(notice.contains("2026-12-24 19:00:00 KST"));
        }

        assistant["isApiErrorMessage"] = json!(false);
        result["is_error"] = json!(false);
        assert!(claude_failure(&assistant).is_none() && claude_failure(&result).is_none());
        assert!(matches!(
            parse_stream_message_with_state(&result, &state),
            Some(StreamMessage::Done { .. })
        ));
    }

    let error = json!({"type":"assistant", "isApiErrorMessage":true, "error":"rate_limit",
        "message":{"content":[{"type":"text","text":five_hour}]}});
    let mut sdk_error = error.clone();
    sdk_error
        .as_object_mut()
        .unwrap()
        .remove("isApiErrorMessage");
    assert_eq!(
        claude_failure(&sdk_error).and_then(FailureEvidence::limit),
        Some(true)
    );
    let mut sidechain = error.clone();
    sidechain["isSidechain"] = json!(true);
    let mut refusal = error;
    refusal["message"]["stop_reason"] = json!("refusal");
    for row in [sidechain, refusal] {
        assert_eq!(
            claude_failure(&row).and_then(FailureEvidence::limit),
            Some(false)
        );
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
    ] {
        let assistant = json!({"type":"assistant","isApiErrorMessage":true,"error":assistant_code,
            "message":{"content":[{"type":"text","text":assistant_text}]}});
        let result =
            json!({"type":"result","is_error":true,"result":result_text,"error":result_code});
        let mut state = StreamLineState::new();
        observe_stream_context(&assistant, &mut state);
        let Some(StreamMessage::Error { recorded_limit, .. }) =
            parse_stream_message_with_state(&result, &state)
        else {
            panic!("missing failure")
        };
        assert_eq!(recorded_limit, Some(limited));
        assert_eq!(
            FailureEvidence::terminal(claude_failure(&assistant), claude_failure(&result))
                .and_then(FailureEvidence::limit),
            recorded_limit
        );
    }
}

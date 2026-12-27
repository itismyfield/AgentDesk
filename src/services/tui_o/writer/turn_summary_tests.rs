use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::pieces::{Derived, PieceWork, SummaryInputs, UnitDeriver};
use super::tool_card_tests::record;
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider};

fn timed(mut value: Value, timestamp: Option<&str>) -> CapturedRecord {
    if let Some(timestamp) = timestamp {
        value["timestamp"] = json!(timestamp);
    }
    record(value)
}

fn inputs(context_window: Option<u64>) -> SummaryInputs {
    SummaryInputs {
        turn_marks: BTreeSet::new(),
        disposed: BTreeSet::new(),
        context_window,
    }
}

fn enabled(provider: ShadowProvider, inputs: SummaryInputs) -> UnitDeriver {
    UnitDeriver::new(7, provider).with_turn_summary(inputs)
}

fn event(kind: &str, id: Option<&str>, timestamp: Option<&str>) -> CapturedRecord {
    let mut value = json!({"type":"event_msg","payload":{"type":kind}});
    if let Some(id) = id {
        value["payload"]["turn_id"] = json!(id);
    }
    timed(value, timestamp)
}

fn codex_body(id: &str) -> CapturedRecord {
    record(json!({"type":"response_item","payload":{
        "type":"message","role":"assistant","id":id,
        "content":[{"type":"output_text","text":"codex answer"}]
    }}))
}

fn pieces(work: &[Derived]) -> Vec<&PieceWork> {
    work.iter()
        .filter_map(|item| match item {
            Derived::Piece(piece) => Some(piece),
            _ => None,
        })
        .collect()
}

fn summaries(work: &[Derived]) -> Vec<&PieceWork> {
    pieces(work)
        .into_iter()
        .filter(|piece| piece.unit_key.native_key.ends_with("#turn_end"))
        .collect()
}

#[test]
fn claude_api_quota_surfaces_in_the_failed_footer_not_in_quoted_answers() {
    for (api_error, text, error, quota) in [
        (
            true,
            "API Error: Server is temporarily limiting requests (not your usage limit) · The usage limit has been reached",
            None,
            true,
        ),
        (
            true,
            "HTTP 429: Server is temporarily limiting requests (not your usage limit)",
            None,
            false,
        ),
        (
            false,
            "API Error: The usage limit has been reached",
            None,
            false,
        ),
        (false, "Partial answer", Some("quota_exceeded"), true),
    ] {
        let mut derive = enabled(ShadowProvider::Claude, inputs(None));
        let row = record(json!({"type":"assistant","uuid":"err","apiBlockIndex":0,
            "isApiErrorMessage":api_error,"message":{"id":"id","content":[{"type":"text","text":text}]}}));
        let work = derive.derive(&row);
        assert_eq!(pieces(&work)[0].payload, text);
        let work = derive.derive(&record(
            json!({"type":"result","is_error":error.is_some(),"errors":[],"result":error}),
        ));
        let footer = &summaries(&work)[0].payload;
        assert_eq!(footer.contains("계정 사용량 한도"), quota, "{footer}");
        assert_eq!(footer.contains("계정으로 전환"), quota, "{footer}");
    }
}

#[cfg(unix)]
#[test]
fn claude_footer_distinguishes_ultra_launch_from_plain_xhigh() {
    use crate::services::claude_tui::hook_bundle::{
        HookBundleConfig, statusline, write_claude_launch_settings,
    };
    use crate::services::claude_tui::session::LaunchEffort;
    use chrono::{Duration, Utc};
    use std::io::Write;
    use std::process::{Command, Stdio};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let launch = dir.path().join("launch.json");
    let model = "claude-opus-5-6";
    for (level, expected) in [
        ("ultra", "Opus 5.6 (xhigh, ultra 설정)"),
        ("xhigh", "Opus 5.6 (xhigh)"),
    ] {
        let session = uuid::Uuid::new_v4().to_string();
        let config = HookBundleConfig {
            endpoint: "http://127.0.0.1:1".into(),
            provider: "claude".into(),
            session_id: session.clone(),
            agentdesk_exe: "/fixture/agentdesk".into(),
        };
        let effort = LaunchEffort::parse(Some(level)).unwrap();
        write_claude_launch_settings(&launch, &config, None, effort.ultracode(), None).unwrap();
        let settings: Value = serde_json::from_slice(&std::fs::read(&launch).unwrap()).unwrap();
        assert_eq!(settings["ultracode"], level == "ultra");
        let start = Utc::now() - Duration::seconds(2);
        let mut child = Command::new("sh")
            .args(["-c", settings["statusLine"]["command"].as_str().unwrap()])
            .env("CLAUDE_CONFIG_DIR", dir.path())
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let sample = json!({"session_id":session,"model":{"id":model},"effort":{"level":"xhigh"}});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(sample.to_string().as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());

        let mut derive = enabled(ShadowProvider::Claude, inputs(None));
        derive.derive(&record(
            json!({"type":"user","sessionId":session,"timestamp":start,
            "message":{"content":"request"}}),
        ));
        derive.derive(&record(
            json!({"type":"assistant","sessionId":session,"uuid":"answer",
            "timestamp":start + Duration::seconds(1),"apiBlockIndex":0,"effort":"xhigh",
            "message":{"id":"answer","model":model,"content":[{"type":"text","text":"ok"}]}}),
        ));
        let work = derive.derive(&record(
            json!({"type":"system","subtype":"stop_hook_summary",
            "sessionId":session,"timestamp":Utc::now()}),
        ));
        std::fs::remove_file(statusline::record_path(&statusline::record_dir(), &session)).unwrap();
        let footer = &summaries(&work)[0].payload;
        assert!(footer.ends_with(expected), "{level}: {footer}");
    }
}

#[test]
fn short_claude_turns_use_the_answer_model_and_effort_at_close() {
    use crate::services::claude_tui::hook_bundle::statusline::{record_dir, record_path};
    use chrono::{Duration, Utc};

    let session = uuid::Uuid::new_v4().to_string();
    let dir = record_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let path = record_path(&dir, &session);
    let mut derive = enabled(ShadowProvider::Claude, inputs(None));
    let now = chrono::DateTime::from_timestamp(Utc::now().timestamp() - 40, 0).unwrap();
    let mut turn = |index, secs: i64, model: &str, per_turn: Option<&str>, effort: Option<&str>| {
        let start = now + Duration::seconds(index);
        let id = format!("short-{index}");
        derive.derive(&record(
            json!({"type":"user","sessionId":session,"timestamp":start,
            "message":{"content":"request"}}),
        ));
        derive.derive(&record(
            json!({"type":"assistant","sessionId":session,"uuid":id,
            "timestamp":start + Duration::milliseconds(500),"apiBlockIndex":0,
            "requestedModel":"requested-only","advisorModel":"advisor-only",
            "perTurnEffort":per_turn,"effort":effort,
            "message":{"id":id,"model":model,"content":[{"type":"text","text":"ok"}]}}),
        ));
        let work = derive.derive(&record(
            json!({"type":"system","subtype":"stop_hook_summary",
            "sessionId":session,"timestamp":start + Duration::milliseconds(secs * 1000 + 758)}),
        ));
        let footers = summaries(&work);
        assert_eq!(footers.len(), 1);
        assert!(footers[0].payload.starts_with(&format!("-# ⏱️ {secs}초 (")));
        footers[0]
            .payload
            .split_once(") · ")
            .map(|(_, fields)| fields.to_owned())
    };
    let short = turn(0, 0, "claude-haiku-5-5", None, Some("low"));
    assert_eq!(short.as_deref(), Some("Haiku 5.5 (low)"));

    let sample = |index, model, fast| {
        let value = json!({"session_id":session,"model":{"id":model,"display_name":"Old display"},
            "effort":{"level":"max"},"fast_mode":fast});
        std::fs::write(&path, value.to_string()).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new().set_modified((now + Duration::seconds(index)).into()),
            )
            .unwrap();
    };
    sample(0, "claude-haiku-5-5", true);
    assert_eq!(
        turn(2, 0, "claude-sonnet-5-5", Some("high"), Some("medium")).as_deref(),
        Some("Sonnet 5.5 (high)")
    );
    assert_eq!(
        turn(4, 0, "claude-haiku-5-5", None, None).as_deref(),
        Some("Haiku 5.5")
    );
    sample(6, "claude-haiku-5-5", true);
    assert_eq!(
        turn(6, 0, "claude-sonnet-5-5", None, None).as_deref(),
        Some("Sonnet 5.5")
    );
    sample(8, "claude-sonnet-5-5", true);
    assert_eq!(
        turn(8, 0, "claude-sonnet-5-5", None, None).as_deref(),
        Some("Sonnet 5.5 (max, fast)")
    );
    sample(10, "claude-opus-5-5", true);
    assert_eq!(
        turn(10, 0, "", None, Some("ultracode")).as_deref(),
        Some("Opus 5.5 (ultra, fast)")
    );
    assert_eq!(turn(12, 0, "", None, None), None);
    sample(14, "claude-haiku-5-5", false);
    assert_eq!(turn(14, 5, "claude-haiku-5-5", None, Some("low")), short);
    for (index, model, expected) in [
        (22, "claude-haiku-4-5-20251001", "Haiku 4.5"),
        (24, "claude-sonnet-4-20250514", "claude-sonnet-4-20250514"),
    ] {
        assert_eq!(turn(index, 0, model, None, None).as_deref(), Some(expected));
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn claude_footer_ignores_synthetic_sidechain_and_foreign_answer_settings() {
    let session = uuid::Uuid::new_v4().to_string();
    let answer = |id: &str| {
        json!({"type":"assistant","uuid":id,"apiBlockIndex":0,
        "sessionId":session,"message":{"id":id,"model":"foreign","content":[{"type":"text","text":"ok"}]},
        "effort":"high"})
    };
    for (later_model, expected) in [
        (Value::Null, "-# ✅ · Haiku 5.5 (low)"),
        (json!("claude-haiku-5-5"), "-# ✅ · Haiku 5.5 (low)"),
        (json!("claude-sonnet-5-5"), "-# ✅ · Sonnet 5.5"),
    ] {
        let mut derive = enabled(ShadowProvider::Claude, inputs(None));
        let mut child = answer("first-side");
        child["sessionId"] = json!("child-session");
        child["isSidechain"] = json!(true);
        derive.derive(&record(child));
        let mut own = answer("own");
        own["message"]["model"] = json!("claude-haiku-5-5");
        own["effort"] = json!("low");
        derive.derive(&record(own));
        for (id, key, value) in [
            ("side", "isSidechain", json!(true)),
            ("meta", "isMeta", json!(true)),
            ("foreign", "sessionId", json!("foreign-session")),
            ("failed", "isApiErrorMessage", json!(true)),
            ("failed-code", "error", json!("rate_limit")),
        ] {
            let mut row = answer(id);
            row[key] = value;
            derive.derive(&record(row));
        }
        let mut chrome = answer("chrome");
        chrome["message"]["model"] = json!("<synthetic>");
        derive.derive(&record(chrome));
        let mut sparse = answer("sparse");
        sparse["message"]["model"] = later_model;
        sparse["effort"] = Value::Null;
        derive.derive(&record(sparse));
        let work = derive.derive(&record(
            json!({"type":"system","subtype":"stop_hook_summary","sessionId":session}),
        ));
        assert_eq!(summaries(&work)[0].payload, expected);
    }
}

#[test]
fn codex_footer_uses_matching_rollout_settings_and_kst_end_date() {
    let mut derive = enabled(ShadowProvider::Codex, inputs(None));
    derive.derive(&record(json!({"type":"turn_context","payload":{
        "turn_id":"ours","model":"gpt-6.2-sol","effort":"ultra"
    }})));
    derive.derive(&record(
        json!({"type":"event_msg","timestamp":"2026-12-31T14:59:57Z",
            "payload":{"type":"task_started","turn_id":"ours","model_context_window":1000}
        }),
    ));
    derive.derive(&record(json!({"type":"turn_context","payload":{
        "turn_id":"later","model":"foreign","effort":"low"
    }})));
    derive.derive(&record(json!({"type":"event_msg","payload":{
        "type":"token_count","info":{"last_token_usage":{"input_tokens":420,
        "cached_input_tokens":100,"output_tokens":500}}
    }})));
    derive.derive(&codex_body("ours-answer"));
    let work = derive.derive(&event(
        "task_complete",
        Some("ours"),
        Some("2026-12-31T15:00:01Z"),
    ));
    assert_eq!(
        summaries(&work)[0].payload,
        "-# ⏱️ 4초 (01/01 00:00) · gpt-6.2-sol (ultra) · 📦 42%"
    );
}

#[test]
fn settled_replay_preserves_codex_context_and_bodyless_turn_until_terminal_error() {
    let source = crate::services::tui_o::shadow::SourceId {
        session_id: "codex-summary".into(),
        path: "/fixture/rollout.jsonl".into(),
        dev: 1,
        ino: 2,
    };
    let mut derive = enabled(ShadowProvider::Codex, inputs(None));
    derive.enter_source(&source);
    derive.derive(&record(json!({"type":"turn_context","payload":{
        "turn_id":"ours","model":"gpt-6.2-sol"
    }})));
    let pending = derive.ready_to_certify(&source);
    derive.derive(&event("task_started", Some("ours"), None));
    let open = derive.ready_to_certify(&source);
    assert!(!derive.has_pending_parked_projection(&source.path));
    let work = derive.derive(&record(json!({"type":"event_msg","payload":{
        "type":"task_complete","turn_id":"ours","error":{"message":"quota exceeded"},
        "codex_error_info":"usage_limit_exceeded"
    }})));
    assert_eq!(pieces(&work)[0].unit_key.native_key, "ours#terminal_error");
    assert_eq!(
        [pending, open, derive.ready_to_certify(&source)],
        [false, false, true]
    );
}

#[test]
fn codex_model_and_login_terminal_errors_name_the_cause_and_action() {
    let model = "⚠️ 잠시 모델을 부르지 못했어요. 같은 글을 다시 보내 주세요. 계속되면 `/model`에서 모델을 확인해 주세요.";
    let login = "⚠️ 계정 인증에 실패했어요. 계정에 다시 로그인한 뒤 같은 요청을 보내 주세요.";
    let safety =
        "⚠️ Codex 안전 검토로 응답이 차단되었어요. 요청 내용을 검토한 뒤 다시 보내 주세요.";
    let other = "⚠️ provider가 응답을 완료하지 못했어요.";
    let hint = "\n모델 서버에 연결하지 못했어요. 잠시 뒤 같은 요청을 다시 보내 주세요.";
    let refused = "Connection failed: error sending request";
    let source = crate::services::tui_o::shadow::SourceId {
        session_id: "codex-cause-test".into(),
        path: "/fixture/rollout.jsonl".into(),
        dev: 1,
        ino: 2,
    };
    let finish = |payload: serde_json::Value| {
        let mut derive = enabled(ShadowProvider::Codex, inputs(None));
        derive.enter_source(&source);
        derive.derive(&event("task_started", Some("ours"), None));
        derive.derive(&codex_body("ours-answer"));
        derive.derive(&record(json!({"type":"event_msg","payload":payload})))
    };
    let normal = finish(json!({"type":"task_complete","turn_id":"ours",
        "error":null,"message":"Connection refused"}));
    let quota = finish(json!({"type":"task_complete","turn_id":"ours",
        "codex_error_info":"quota_exceeded","error":{"message":"Connection refused"}}));
    let http = finish(json!({"type":"task_complete","turn_id":"ours",
        "codex_error_info":{"http_connection_failed":{"http_status_code":503}},
        "error":{"code":"ECONNREFUSED","message":"Request failed"}}));
    assert_eq!(
        (
            pieces(&normal).len(),
            summaries(&normal)[0].payload.starts_with("-# ✅"),
            pieces(&quota)[0]
                .payload
                .contains("Codex 계정 사용량 한도에 도달했어요."),
            summaries(&quota)[0]
                .payload
                .contains("같은 요청을 다시 보내 주세요."),
            pieces(&http)[0].payload.as_str(),
            summaries(&http)[0]
                .payload
                .contains("같은 요청을 다시 보내 주세요."),
        ),
        (1, true, true, false, other, false),
        "{normal:?} {quota:?} {http:?}"
    );
    for (info, message, expected, hinted) in [
        (json!("model_not_found"), refused, model, false),
        (json!("unauthorized"), refused, login, false),
        (json!("cyberPolicy"), "request failed", safety, false),
        (json!("cyber_policy"), "request failed", safety, false),
        (json!({"type":"bioPolicy"}), "request failed", safety, false),
        (json!({"bio_policy":{}}), "request failed", safety, false),
        (
            json!({"code":"misalignmentPolicyViolation"}),
            "request failed",
            safety,
            false,
        ),
        (
            json!("misalignment_policy_violation"),
            "request failed",
            safety,
            false,
        ),
        (
            json!({"http_connection_failed":{"http_status_code":401}}),
            refused,
            login,
            false,
        ),
        (
            json!({"http_connection_failed":{"http_status_code":503}}),
            refused,
            other,
            false,
        ),
        (
            json!({"http_connection_failed":{"http_status_code":null}}),
            refused,
            other,
            true,
        ),
        (json!("ECONNREFUSED"), "request failed", other, true),
    ] {
        let mut derive = enabled(ShadowProvider::Codex, inputs(None));
        derive.enter_source(&source);
        derive.derive(&event("task_started", Some("ours"), None));
        let work = derive.derive(&record(json!({"type":"event_msg","payload":{
            "type":"task_complete","turn_id":"ours",
            "error":{"message":message},"codex_error_info":info
        }})));
        assert_eq!((work.len(), summaries(&work).len()), (2, 1), "{info}");
        assert_eq!(pieces(&work)[0].payload, expected, "{info}");
        let footer = &summaries(&work)[0].payload;
        assert_eq!(footer.ends_with(hint), hinted, "{info}: {footer}");
    }
}

#[test]
fn bodyless_codex_quota_terminal_yields_its_own_guidance_and_one_footer() {
    let fixture =
        include_str!("../../../../tests/fixtures/tui_input/codex-task-complete-error.jsonl");
    let mut rows = fixture
        .lines()
        .map(|line| record(serde_json::from_str(line).unwrap()));
    let start = rows.next().unwrap();
    let foreign = rows.next().unwrap();
    let own = rows.next().unwrap();
    let next = rows.next().unwrap();
    let empty = rows.next().unwrap();
    let mut derive = enabled(ShadowProvider::Codex, inputs(None));
    let source = crate::services::tui_o::shadow::SourceId {
        session_id: "codex-quota-test".into(),
        path: "/fixture/rollout.jsonl".into(),
        dev: 1,
        ino: 2,
    };
    let other = crate::services::tui_o::shadow::SourceId {
        ino: 3,
        ..source.clone()
    };
    derive.enter_source(&source);
    let model = record(json!({"type":"turn_context","payload":{
        "turn_id":"ours","model":"gpt-6.2-sol"
    }}));
    assert!(derive.derive(&start).is_empty());
    assert!(derive.derive(&model).is_empty());
    assert!(derive.derive(&foreign).is_empty());
    derive.enter_source(&other);
    assert!(derive.derive(&own).is_empty());
    derive.enter_source(&source);
    let work = derive.derive(&own);
    let pieces = pieces(&work);
    assert_eq!(pieces.len(), 2, "{pieces:?}");
    assert_eq!(pieces[0].unit_key.native_key, "ours#terminal_error");
    assert_eq!(pieces[1].unit_key.native_key, "ours#turn_end");
    assert_eq!(pieces[1].payload, "-# ⚠️ 오류 · 2초 (10:01) · gpt-6.2-sol");
    assert!(
        pieces[0]
            .payload
            .contains("Codex 계정 사용량 한도에 도달했어요.")
    );
    assert!(pieces[0].payload.contains("2026-12-13 10:29:00 KST"));
    assert!(!pieces[0].payload.contains("응답 내용 없이"));
    assert!(!pieces[0].payload.contains("completion body"));
    assert!(derive.derive(&own).is_empty());
    assert!(derive.derive(&next).is_empty());
    assert!(derive.derive(&empty).is_empty());

    let mut old = enabled(ShadowProvider::Codex, inputs(None));
    old.enter_source(&source);
    assert!(old.derive_with_version(&start, 11).is_empty());
    assert!(old.derive_with_version(&own, 11).is_empty());
    old.derive_with_version(&start, 16);
    let before_footer = old.derive_with_version(&own, 16);
    assert_eq!(
        (before_footer.len(), summaries(&before_footer).len()),
        (1, 0)
    );
}

#[test]
fn codex_abort_before_the_first_answer_yields_one_cancelled_line() {
    let start = event("task_started", Some("ours"), Some("2026-12-25T06:00:00Z"));
    let abort = event("turn_aborted", Some("ours"), Some("2026-12-25T06:00:02Z"));
    let mut derive = enabled(ShadowProvider::Codex, inputs(None));
    derive.derive(&start);
    assert!(
        derive
            .derive(&event("turn_aborted", Some("foreign"), None))
            .is_empty()
    );
    let work = derive.derive(&abort);
    let lines = summaries(&work);
    assert_eq!((work.len(), lines.len()), (1, 1), "{work:?}");
    assert_eq!(lines[0].unit_key.native_key, "ours#turn_end");
    assert!(lines[0].payload.contains("중단"), "{}", lines[0].payload);
    assert!(derive.derive(&abort).is_empty());

    let mut old = enabled(ShadowProvider::Codex, inputs(None));
    old.derive_with_version(&start, 15);
    assert!(old.derive_with_version(&abort, 15).is_empty());
}

#[test]
fn only_the_first_turn_after_a_context_restore_reports_its_pair_count() {
    const RESTORED: u64 = 8_452_007;
    let at = |seconds| {
        (chrono::Utc::now() + chrono::Duration::seconds(seconds))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    };
    let mut derive =
        UnitDeriver::new(RESTORED, ShadowProvider::Codex).with_turn_summary(inputs(None));
    let mut turn = |id: &str, seconds: i64| {
        derive.derive(&event("task_started", Some(id), Some(&at(seconds))));
        derive.derive(&codex_body(&format!("{id}-answer")));
        let work = derive.derive(&event("task_complete", Some(id), Some(&at(seconds + 1))));
        summaries(&work)[0].payload.clone()
    };
    crate::services::turn_summary_line::recovery::publish("codex", RESTORED, 3);
    let line = "\n-# (최근 대화 3개를 읽어들였습니다)";
    assert!(!turn("older", -60).contains(line));
    assert!(turn("first", 10).ends_with(line));
    assert!(!turn("second", 20).contains("최근 대화"));
}

#[cfg(unix)]
mod public_translations {
    use super::*;
    use crate::services::tui_o::shadow::THINKING_LABEL;
    use crate::services::tui_o::store::ledger::confirmed_post;
    use crate::services::tui_o::writer::{
        deliver::Step,
        test_support::{BOT, Harness, Reply, Writer},
        translate::tests::serve,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use axum::{Json, Router, http::StatusCode, routing::post};
    use std::sync::atomic::Ordering;
    use tokio::sync::{mpsc, oneshot};

    const EN: &str = "Checking the status of the current request.";
    const KO: &str = "현재 요청의 상태를 확인합니다.";
    const ANSWER: &str = "A regular public answer that must not be translated.";
    const PROVIDERS: [(ShadowProvider, &str); 2] = [
        (ShadowProvider::Claude, THINKING_LABEL),
        (ShadowProvider::Codex, ""),
    ];
    type Response = oneshot::Sender<Result<Json<Value>, StatusCode>>;

    fn install(endpoint: Option<String>) {
        let mut config = crate::config::Config::default();
        config.agy_acp.thinking_translate_endpoint = endpoint;
        crate::config_live_reload::install(config);
    }

    async fn translator() -> (
        mpsc::UnboundedReceiver<(String, Response)>,
        tokio::task::JoinHandle<()>,
    ) {
        let (tx, rx) = mpsc::unbounded_channel();
        let (url, server) = serve(Router::new().route(
            "/completion",
            post(move |Json(request): Json<Value>| {
                let tx = tx.clone();
                async move {
                    let (reply, result) = oneshot::channel();
                    tx.send((request["prompt"].as_str().unwrap().to_owned(), reply))
                        .unwrap();
                    result.await.unwrap_or(Err(StatusCode::SERVICE_UNAVAILABLE))
                }
            }),
        ))
        .await;
        install(Some(url));
        (rx, server)
    }

    fn visible(provider: ShadowProvider, id: &str, thought: bool) -> CapturedRecord {
        let body = if thought { EN } else { ANSWER };
        record(match provider {
            ShadowProvider::Claude => {
                json!({"type":"assistant","uuid":id,"apiBlockIndex":0,"message":{"id":id,"content":[
                    if thought { json!({"type":"thinking","thinking":body}) } else { json!({"type":"text","text":body}) }
                ]}})
            }
            ShadowProvider::Codex => {
                let phase = if thought {
                    "commentary"
                } else {
                    "final_answer"
                };
                json!({"type":"response_item","payload":{
                    "type":"message","role":"assistant","phase":phase,"id":id,
                    "content":[{"type":"output_text","text":body}]
                }})
            }
        })
    }

    fn begin(provider: ShadowProvider, writer: &mut Writer) -> UnitDeriver {
        let run = writer.store().ledger();
        let mut deriver = enabled(
            provider,
            SummaryInputs {
                turn_marks: run.summary_turn_marks(),
                disposed: run.disposed_unit_hashes(),
                context_window: None,
            },
        );
        if provider == ShadowProvider::Codex {
            deriver.derive(&event("task_started", Some("turn"), None));
        }
        deriver
    }

    async fn deliver(
        derive: &mut UnitDeriver,
        writer: &mut Writer,
        row: &CapturedRecord,
    ) -> Vec<Derived> {
        let work = derive.derive(row);
        for piece in &work {
            assert_eq!(writer.deliver(piece).await, Step::Done);
        }
        for thoughts in derive.summary.as_mut().unwrap().thoughts() {
            writer.advance_thoughts(thoughts).await;
        }
        work
    }

    #[tokio::test]
    async fn a_padded_silent_turn_posts_nothing() {
        const SILENT: &str = "\n\n\n\n\n\nNO_REPLY";
        for (provider, row) in [
            (
                ShadowProvider::Claude,
                json!({"type":"assistant","uuid":"silent","apiBlockIndex":0,"message":{
                    "id":"silent","content":[{"type":"text","text":SILENT}]}}),
            ),
            (
                ShadowProvider::Codex,
                json!({"type":"response_item","payload":{
                    "type":"message","role":"assistant","phase":"final_answer","id":"silent",
                    "content":[{"type":"output_text","text":SILENT}]}}),
            ),
        ] {
            let h = Harness::new();
            h.gate.acquired();
            h.port.use_fast_settlement();
            let mut writer = h.writer();
            let mut derive = begin(provider, &mut writer);
            let work = deliver(&mut derive, &mut writer, &record(row)).await;
            assert!(!work.is_empty(), "{provider:?}");
            let answer = visible(provider, "answer", false);
            deliver(&mut derive, &mut writer, &answer).await;
            assert_eq!(h.port.posts(), [ANSWER], "{provider:?}");
        }
    }

    #[tokio::test]
    async fn a_visible_native_thought_is_edited_once_and_restarts_without_an_english_repost() {
        let _config = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let (mut requests, server) = translator().await;
        for (provider, label) in PROVIDERS {
            let h = Harness::new();
            h.gate.acquired();
            h.port.use_fast_settlement();
            h.port
                .replies
                .lock()
                .unwrap()
                .push_back(Reply::CreatedUnseen);
            let mut writer = h.writer();
            let mut derive = begin(provider, &mut writer);
            let row = visible(provider, "public-thought", true);
            let work = deliver(&mut derive, &mut writer, &row).await;
            let key = pieces(&work)[0].unit_key.clone();
            let (prompt, release) = await_within(requests.recv(), WAIT_CAP).await.unwrap();
            assert!(prompt.contains(EN));
            let message = h.port.history.lock().unwrap()[0].id;
            deliver(
                &mut derive,
                &mut writer,
                &visible(provider, "answer", false),
            )
            .await;
            assert_eq!(h.port.posts(), [format!("{label}{EN}"), ANSWER.to_owned()]);
            assert!(h.port.edits.lock().unwrap().is_empty());
            release.send(Ok(Json(json!({"content":KO})))).unwrap();
            poll_within(
                async || {
                    for thoughts in derive.summary.as_mut().unwrap().thoughts() {
                        writer.advance_thoughts(thoughts).await;
                    }
                    (!h.port.edits.lock().unwrap().is_empty())
                        .then_some(())
                        .ok_or_else(|| "no edit".into())
                },
                WAIT_CAP,
                "same-message translation",
            )
            .await
            .unwrap();
            let expected = format!("{label}{KO}");
            assert_eq!(
                *h.port.edits.lock().unwrap(),
                vec![(message, expected.clone())]
            );
            drop((derive, writer));
            let mut writer = h.writer();
            assert_eq!(writer.store().ledger().violation(), None);
            let piece = (key.clone(), 0);
            assert_eq!(
                confirmed_post(h._runtime.path(), h.channel_id, &piece, BOT),
                Some(message)
            );
            let mut replay = begin(provider, &mut writer);
            deliver(&mut replay, &mut writer, &row).await;
            deliver(
                &mut replay,
                &mut writer,
                &visible(provider, "answer", false),
            )
            .await;
            assert_eq!(h.port.posts().len(), 2);
            assert_eq!(h.port.history.lock().unwrap()[0].content, expected);
            assert_eq!(h.port.history.lock().unwrap()[1].content, ANSWER);
            assert_eq!(h.port.edits.lock().unwrap().len(), 1);
            assert!(requests.try_recv().is_err());
        }
        server.abort();
    }

    fn summarized(provider: ShadowProvider, id: &str, text: &str) -> CapturedRecord {
        record(match provider {
            ShadowProvider::Codex => json!({"type":"response_item","payload":{
                "type":"reasoning","id":id,"encrypted_content":"opaque",
                "summary":[{"type":"summary_text","text":text}]}}),
            _ => json!({"type":"assistant","uuid":id,"apiBlockIndex":0,"message":{
                "id":id,"content":[{"type":"thinking","thinking":text}]}}),
        })
    }

    #[tokio::test]
    async fn native_thoughts_follow_the_channel_switch_and_keep_posted_lines_after_restart() {
        use crate::services::tui_o::shadow::CODEX_REASONING_SUMMARY_VERSION;
        use crate::services::tui_o::store::tool_card_switch::ToolCardSwitch;
        use crate::services::tui_o::writer::actor::fresh_resume::configured_deriver;

        let _config = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        install(None);
        for provider in [ShadowProvider::Claude, ShadowProvider::Codex] {
            let h = Harness::new();
            let root = h._runtime.path();
            let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                root,
            );
            h.gate.acquired();
            h.port.use_fast_settlement();
            let set = |on| {
                ToolCardSwitch::Thinking
                    .set(root, h.channel_id, on, 456)
                    .unwrap()
            };
            let start = |writer: &mut Writer| {
                let ledger = writer.store().ledger();
                let mut deriver = configured_deriver(h.channel_id, provider, ledger);
                deriver.restore_started_bodies(ledger);
                if provider == ShadowProvider::Codex {
                    deriver.derive(&event("task_started", Some("turn"), None));
                }
                deriver
            };
            let shown = summarized(provider, "shown", "첫 생각");
            let hidden = summarized(provider, "hidden", "숨긴 생각");
            let mut writer = h.writer();
            let mut derive = start(&mut writer);
            let blank = derive.derive(&summarized(provider, "blank", " \n"));
            assert!(blank.is_empty(), "{provider:?} {blank:?}");
            deliver(&mut derive, &mut writer, &shown).await;
            let first = format!("{THINKING_LABEL}첫 생각");
            assert_eq!(h.port.posts(), [first.as_str()], "{provider:?}");

            set(false);
            let work = deliver(&mut derive, &mut writer, &hidden).await;
            let [Derived::Excluded { unit_key, .. }] = work.as_slice() else {
                panic!("{provider:?} {work:?}");
            };
            assert!(writer.store().ledger().excluded(unit_key).is_some());
            let answer = visible(provider, "answer", false);
            deliver(&mut derive, &mut writer, &answer).await;
            assert_eq!(h.port.posts(), [first.as_str(), ANSWER], "{provider:?}");

            for on in [false, true] {
                set(on);
                drop((derive, writer));
                writer = h.writer();
                derive = start(&mut writer);
                let replay = deliver(&mut derive, &mut writer, &shown).await;
                let key = &pieces(&replay)[0].unit_key;
                assert_eq!(writer.store().ledger().excluded(key), None);
                for row in [&hidden, &answer] {
                    deliver(&mut derive, &mut writer, row).await;
                }
                assert_eq!(h.port.posts().len(), 2, "{provider:?} on={on}");
            }
            let next = summarized(provider, "next", "다음 생각");
            deliver(&mut derive, &mut writer, &next).await;
            assert_eq!(h.port.posts()[2], format!("{THINKING_LABEL}다음 생각"));
        }
        let old = summarized(ShadowProvider::Codex, "old", "예전 요약");
        let mut derive = UnitDeriver::new(7, ShadowProvider::Codex);
        assert!(
            derive
                .derive_with_version(&old, CODEX_REASONING_SUMMARY_VERSION - 1)
                .is_empty()
        );
    }

    #[tokio::test]
    async fn disabled_slow_and_failed_translation_do_not_hold_native_output() {
        let _config = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        for (provider, label) in PROVIDERS {
            for mode in ["off", "late", "failed"] {
                let (mut requests, server) = translator().await;
                if mode == "off" {
                    install(None);
                }
                let h = Harness::new();
                h.gate.acquired();
                let mut writer = h.writer();
                let mut derive = begin(provider, &mut writer).with_tool_cards(
                    crate::services::tui_o::writer::pieces::ToolCardInputs {
                        known: Default::default(),
                        recorded_cards: Default::default(),
                        switch: std::sync::Arc::new(|| {
                            crate::services::tui_o::store::tool_card_switch::Level::Detail
                        }),
                    },
                );
                deliver(
                    &mut derive,
                    &mut writer,
                    &visible(provider, "thought", true),
                )
                .await;
                let mut reply = if mode == "off" {
                    assert_eq!(h.port.message_reads.load(Ordering::SeqCst), 0);
                    None
                } else {
                    Some(await_within(requests.recv(), WAIT_CAP).await.unwrap().1)
                };
                if mode == "failed" {
                    reply
                        .take()
                        .unwrap()
                        .send(Err(StatusCode::SERVICE_UNAVAILABLE))
                        .unwrap();
                }
                let tool = record(match provider {
                    ShadowProvider::Claude => {
                        json!({"type":"assistant","uuid":"tool-row","apiBlockIndex":0,"message":{"id":"tool-row","content":[{"type":"tool_use","id":"tool-a","name":"Read","input":{"file_path":"notes"}}]}})
                    }
                    _ => {
                        json!({"type":"response_item","payload":{"type":"function_call","id":"tool-row","call_id":"tool-a","name":"functions.exec_command","arguments":"{}"}})
                    }
                });
                deliver(&mut derive, &mut writer, &tool).await;
                deliver(
                    &mut derive,
                    &mut writer,
                    &visible(provider, "ordinary", false),
                )
                .await;
                let end = if provider == ShadowProvider::Claude {
                    record(json!({"type":"result","is_error":false}))
                } else {
                    event("task_complete", Some("turn"), None)
                };
                let output = deliver(&mut derive, &mut writer, &end).await;
                assert_eq!(summaries(&output).len(), 1);
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(Json(json!({"content":KO}))));
                }
                tokio::task::yield_now().await;
                for thoughts in derive.summary.as_mut().unwrap().thoughts() {
                    writer.advance_thoughts(thoughts).await;
                }
                assert!(requests.try_recv().is_err());
                assert!(h.port.edits.lock().unwrap().is_empty());
                let posts = h.port.posts();
                assert_eq!(posts[0], format!("{label}{EN}"));
                assert!(posts.iter().any(|post| post == ANSWER));
                assert_eq!(posts.len(), 4);
                server.abort();
            }
        }
    }
}

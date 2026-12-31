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

#[tokio::test]
async fn final_answer_projects_both_pieces_from_one_display() {
    use super::reply_anchor::ReplyRef;
    let middle = "A line of regular text.\n".repeat(95);
    let raw = format!("| 항목 | 값 |\n|---|---|\n| 가 | 1 |\n\n{middle}\n- [x] 끝");
    let shown = format!("-# 항목 · 값\n**가**\n1\n\n{middle}\n✅ 끝");
    let row = record(
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer",
        "id":"answer","content":[{"type":"output_text","text":raw}]}}),
    );
    let derived = UnitDeriver::new(7, ShadowProvider::Codex).derive(&row);
    let parts = pieces(&derived);
    assert_eq!(parts.len(), 2);
    let mut posted = Vec::new();
    for part in parts {
        let Some(ReplyRef::Answer(_, answer)) = &part.reply else {
            panic!("expected final answer")
        };
        assert_eq!(answer.raw, raw);
        posted.push(
            answer
                .project(part.index, async {
                    assert_eq!(part.index, 0);
                    Some(shown.clone())
                })
                .await
                .unwrap(),
        );
    }
    assert_eq!(posted, crate::domain::message_split::split_message(&shown));
}

#[test]
fn only_joined_prompts_extend_the_answer_window() {
    use crate::services::tui_o::shadow::{UnitKey, UnitKind, identity::UnitContent};
    for (provider, queued) in [
        (ShadowProvider::Claude, false),
        (ShadowProvider::Claude, true),
        (ShadowProvider::Codex, false),
    ] {
        let mut derive = enabled(provider, inputs(None));
        let summary = derive.summary.as_mut().unwrap();
        let key = UnitKey {
            provider,
            channel_id: 7,
            native_key: "body".into(),
            kind: UnitKind::Body,
        };
        let open = json!({"timestamp":"2026-01-01T00:00:00.200Z"});
        let prompt = json!({"timestamp":"2026-01-01T00:00:00.750Z","type":"event_msg","payload":{"type":"user_message","turn_id":"turn"}});
        let end = json!({"timestamp":"2026-01-01T00:00:02Z","type":"result","payload":{"type":"task_complete","turn_id":"turn"}});
        match provider {
            ShadowProvider::Claude => {
                let command = json!({"type":"user","isMeta":false,"timestamp":"2025-12-31T21:00:00Z",
                    "message":{"content":"<command-name>/compact</command-name>"}});
                summary.prompt(&command, 0, || Some("process".into()));
                summary.prompt(&open, 1, || Some("process".into()));
            }
            ShadowProvider::Codex => summary.start(&open, Some("turn".into()), 0),
        }
        summary.first(&key);
        summary.body(&key, &UnitContent::Payload("before".into()), 1);
        match provider {
            ShadowProvider::Claude if !queued => {
                summary.prompt(&prompt, 2, || Some("process".into()));
            }
            ShadowProvider::Claude => {
                for (kind, at) in [("human", "00.750"), ("agent", "01.000")] {
                    let queued = json!({"type":"attachment","uuid":kind,"attachment":{"type":"queued_command",
                        "commandMode":"prompt","prompt":"추가", "origin":{"kind":kind}}});
                    derive.derive(&timed(queued, Some(&format!("2026-01-01T00:00:{at}Z"))));
                }
            }
            ShadowProvider::Codex => {
                summary.observe(&prompt);
                let mut foreign = prompt.clone();
                foreign["payload"]["turn_id"] = json!("other");
                foreign["timestamp"] = json!("2026-01-01T00:00:01.000Z");
                summary.observe(&foreign);
            }
        }
        let summary = derive.summary.as_mut().unwrap();
        summary.body(&key, &UnitContent::Payload("after".into()), 1);
        summary.close(&end, Some("turn"), (None, 16), (|| None, || None));
        let (start, joined, (_, _, text)) = summary.finished.take().unwrap();
        assert_eq!(start, 1_767_225_600_200);
        assert_eq!(joined, Some(start + 550));
        assert_eq!(text, "after");
    }
}

#[test]
fn claude_footer_keeps_main_context_after_subagent_usage() {
    let mut derive = enabled(ShadowProvider::Claude, inputs(Some(1000)));
    for (id, child, tokens) in [("main", false, 120), ("side", true, 820)] {
        derive.derive(&record(
            json!({"type":"assistant","uuid":id,"apiBlockIndex":0,"isSidechain":child,
            "message":{"id":id,"usage":{"input_tokens":tokens,"cache_read_input_tokens":80},
            "content":[{"type":"text","text":id}]}}),
        ));
    }
    let work = derive.derive(&record(json!({"type":"result","is_error":false})));
    assert!(summaries(&work)[0].payload.contains("📦 20%"));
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
    assert_eq!(
        pieces[1].payload,
        "-# 답변 실행 실패\n-# 작업 정보 · 2초 (10:01) · gpt-6.2-sol"
    );
    assert!(pieces[0].payload.contains("계정 사용량 한도에 도달했어요."));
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
fn interrupted_turn_reports_only_live_delegations() {
    for finished in [false, true] {
        let mut derive = enabled(ShadowProvider::Claude, inputs(None));
        derive.derive(&record(
            json!({"type":"assistant","uuid":"first","apiBlockIndex":0,"message":{
            "id":"first","content":[{"type":"text","text":"working"}]}}),
        ));
        derive.derive(&record(
            json!({"type":"assistant","uuid":"call","apiBlockIndex":0,
            "timestamp":"2026-12-25T06:00:01Z","message":{
            "id":"call","content":[{"type":"tool_use","id":"launch","name":"Agent","input":{}}]}}),
        ));
        if finished {
            derive.derive(&record(json!({"type":"user","uuid":"end","message":{
                "content":[{"type":"tool_result","tool_use_id":"launch","content":"done"}]}})));
        }
        let work = derive.derive(&record(json!({"type":"user","uuid":"abort","message":{
            "role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}})));
        let notice = "맡긴 일은 계속 돌고, 성공하면 답이 와요.";
        assert_eq!(summaries(&work)[0].payload.contains(notice), !finished);

        for legacy in [true, false] {
            let mut derive = enabled(ShadowProvider::Codex, inputs(None));
            derive.derive(&event(
                "task_started",
                Some("ours"),
                Some("2026-12-25T06:00:00Z"),
            ));
            let activity = |kind: &str| {
                let item =
                    json!({"type":"SubAgentActivity","agent_thread_id":"worker","kind":kind});
                let payload = if legacy && kind == "started" {
                    json!({"type":"sub_agent_activity","agent_thread_id":"worker","kind":kind})
                } else {
                    json!({"type":"item_completed","turn_id":"ours","item":item})
                };
                record(json!({"type":"event_msg","payload":payload}))
            };
            derive.derive(&activity("started"));
            if finished {
                derive.derive(&activity("completed"));
            }
            let work = derive.derive(&record(
                json!({"type":"event_msg","timestamp":"2026-12-25T06:00:02Z","payload":{
                "type":"turn_aborted","turn_id":"ours","reason":"interrupted"}}),
            ));
            assert_eq!(summaries(&work)[0].payload.contains(notice), !finished);
        }
    }
}

#[test]
fn codex_stop_tracks_followups_and_unfinished_children_across_turns() {
    for (version, call, expected) in [
        ("v2", "followup_task", true),
        ("v2", "send_message", false),
        ("v3", "send_message", true),
        ("v2", "unmatched", false),
        ("v2", "running", true),
        ("v2", "finished_late", false),
    ] {
        let mut derive = enabled(ShadowProvider::Codex, inputs(None));
        derive.derive(&record(
            json!({"type":"session_meta","payload":{"multi_agent_version":version}}),
        ));
        derive.derive(&event("task_started", Some("first"), None));
        derive.derive(&record(json!({"type":"event_msg","payload":{
            "type":"sub_agent_activity","agent_thread_id":"child","kind":"started","event_id":"start"}})));
        let done = record(json!({"type":"event_msg","payload":{
            "type":"item_completed","turn_id":"first","item":{"type":"SubAgentActivity",
            "agent_thread_id":"child","kind":"completed","id":"subagent-completed-old"}}}));
        if !matches!(call, "running" | "finished_late") {
            derive.derive(&done);
        }
        derive.derive(&event("task_complete", Some("first"), None));
        derive.derive(&event(
            "task_started",
            Some("second"),
            Some("2026-12-25T06:00:00Z"),
        ));
        if call == "finished_late" {
            derive.derive(&done);
        } else if call != "running" {
            let name = if call == "unmatched" {
                "followup_task"
            } else {
                call
            };
            let id = if call == "unmatched" {
                "another"
            } else {
                "next"
            };
            derive.derive(&record(json!({"type":"response_item","payload":{
                "type":"function_call","name":name,"call_id":"next","arguments":"{}"}})));
            derive.derive(&record(json!({"type":"event_msg","payload":{
                "type":"sub_agent_activity","agent_thread_id":"child","agent_path":"/root/child",
                "kind":"interacted","event_id":id}})));
        }
        let work = derive.derive(&record(
            json!({"type":"event_msg","timestamp":"2026-12-25T06:00:02Z",
            "payload":{"type":"turn_aborted","turn_id":"second","reason":"interrupted"}}),
        ));
        assert_eq!(
            summaries(&work)[0]
                .payload
                .contains("맡긴 일은 계속 돌고, 성공하면 답이 와요."),
            expected,
            "{version} {call}"
        );
    }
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
    assert_eq!(
        lines[0].payload,
        "답변을 멈췄어요. 실행 중이던 명령은 남아 있을 수 있어요. 이어 쓴 글이 다시 대기 중이면 바로 이어서 처리해요.\n-# 작업 정보 · 2초 (15:00)"
    );
    assert!(derive.derive(&abort).is_empty());

    let mut old = enabled(ShadowProvider::Codex, inputs(None));
    old.derive_with_version(&start, 15);
    assert!(old.derive_with_version(&abort, 15).is_empty());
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
                disposed: run.summary_text_and_piece_hashes().collect(),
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

    fn tool_call(provider: ShadowProvider) -> CapturedRecord {
        record(match provider {
            ShadowProvider::Claude => {
                json!({"type":"assistant","uuid":"tool-row","apiBlockIndex":0,"message":{"id":"tool-row","content":[{"type":"tool_use","id":"tool-a","name":"Read","input":{"file_path":"notes"}}]}})
            }
            _ => {
                json!({"type":"response_item","payload":{"type":"function_call","id":"tool-row","call_id":"tool-a","name":"functions.exec_command","arguments":"{}"}})
            }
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
        for provider in [ShadowProvider::Claude, ShadowProvider::Codex] {
            install(None);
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

            crate::config_live_reload::install(
                serde_json::from_value(json!({
                    "server": {},
                    "tui_o": {"tool_cards": {"default_level": "off", "default_thinking": false}}
                }))
                .unwrap(),
            );
            deliver(&mut derive, &mut writer, &tool_call(provider)).await;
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
                deliver(&mut derive, &mut writer, &tool_call(provider)).await;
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

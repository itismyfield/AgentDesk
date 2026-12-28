use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::turn_finalizer::native_effects::{
    NativeEffectPorts, capture_evidence,
};
use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_terminal::read_probe::after_next_read;
use crate::services::discord::test_fixtures::discord_http::MockDiscord;
use crate::services::tui_o::writer::input_facts::native::Evidence;
use serde_json::json;

mod work_dispatch {
    use super::*;
    use crate::services::discord::turn_view_reconciler::TurnViewTarget;
    use poise::serenity_prelude::MessageId;

    #[tokio::test]
    async fn native_classifier_cleanup_retries_after_restart_but_never_clears_a_successor() {
        let fixture = CompletionFixture::new().await;
        for case in [
            "reboot",
            "successor",
            "same-generation-successor",
            "observe",
            "large",
            "original",
        ] {
            refusal_case(&fixture, case).await;
        }
        fixture.close().await;
    }

    async fn refusal_case(fixture: &CompletionFixture, case: &str) {
        use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
        use crate::services::discord::turn_finalizer::native_effects::{
            NativeEffectPorts, capture_evidence,
        };
        use crate::services::tui_o::cutover::test_override::force_channels;
        use crate::services::turn_orchestrator::native_settlement::{self as owner, EffectReason};

        use crate::services::discord::turn_view_reconciler::{
            TurnViewDelivery, TurnViewReconciler, note_intake_turn_started_current,
        };
        let observe = case == "observe";
        let reboot = matches!(case, "reboot" | "successor" | "same-generation-successor");
        let generation = if case == "original" || reboot { 1 } else { 2 };
        let offset = match case {
            "reboot" => 30,
            "successor" => 40,
            "same-generation-successor" => 50,
            "large" => 60,
            _ => 10 * (generation - 1 + u64::from(observe)),
        };
        let channel = 1_430_000_000_000_008_748 + offset;
        let _owned = force_channels(&[(channel, ClaudeTui)]);
        let runtime = fixture._runtime.path().canonicalize().unwrap();
        let mut shared = r3_boot(&runtime, &fixture.singleton, &fixture.pool, generation);
        if reboot {
            Arc::get_mut(&mut shared).unwrap().turn_view_reconciler =
                TurnViewReconciler::with_test_deliveries(vec![
                    TurnViewDelivery::Delivered,
                    TurnViewDelivery::Failed,
                ]);
        }
        let (mut f, id, owner) = effect_fixture(
        &shared,
        &fixture.root.join(format!("refusal-{case}.json")),
        channel,
        !observe,
        json!({"host":"herdr_core","owner":"fixture-pane","root":runtime,"execution_nonce":"incarnation-1"}),
    ).await;
        if observe {
            f.ticket.owning_episode = Some(crate::domain::human_input::native_source::Episode {
                user_message_id: channel + 2,
                generation,
                turn_nonce: "unrelated-live-primary".into(),
                extra: Default::default(),
            });
        }
        let (key, actor) = b2b_active(&f, &shared).await;
        if observe {
            f.ticket.owning_episode = None;
        }
        let original = f.ticket.key.primary().unwrap();
        let queued = f.ticket.key.queued_generation().unwrap();
        let target = if reboot {
            let message = MessageId::new(key.user_msg_id);
            let http = Arc::new(poise::serenity_prelude::Http::new("test-token"));
            assert!(
                note_intake_turn_started_current(
                    &shared,
                    &http,
                    key.channel_id,
                    message,
                    "fixture"
                )
                .await
            );
            TurnViewTarget::intake_user_message(key.channel_id, message)
        } else {
            queued_view(&shared, channel, original, queued).await
        };
        let member = format!(
            "{}\n",
            json!({
                "type":"user","uuid":"own","sessionId":"native","message":{"role":"user","content":"한국어 원본 입력"}
            })
        );
        let refusal = format!(
            "{}\n",
            json!({
                "type":"system","subtype":"model_refusal_no_fallback","uuid":"blocked","sessionId":"native",
                "isSidechain":false,"content":"","refusedUserMessageUuid":"own"
            })
        );
        let opening = member.len() as u64;
        let between = if case == "large" {
            format!(
                "{}\n",
                json!({"type":"progress","detail":"x".repeat(1 << 20)})
            )
            .repeat(17)
        } else {
            String::new()
        };
        let refusal_start = opening + between.len() as u64;
        let end = refusal_start + refusal.len() as u64;
        std::fs::write(
            &f.ticket.source.as_ref().unwrap().transcript,
            member + &between + &refusal,
        )
        .unwrap();
        let evidence = Evidence::completed_for_test(
            id.namespace.clone(),
            f.ticket.clone(),
            opening,
            (opening, refusal_start, end),
            "own".into(),
            Disposition::Cancelled,
        );
        exact_member(&owner, &id, &f, opening, end).await;
        let mut store = owner.lock().await;
        let waiting = owner::AttemptId {
            namespace: id.namespace.clone(),
            key: "waiting-after-refusal".into(),
        };
        let epoch = store.settlement().epoch();
        store
            .apply(
                epoch,
                owner::SettlementEvent::Plan {
                    attempt: waiting.clone(),
                    ticket: owner::Ticket {
                        input: original + 1,
                        generation: 1,
                    },
                    frame: owner::Frame {
                        hash: owner::FrameHash::Sha256([3; 32]),
                        offset: 0,
                    },
                    attribution: None,
                },
            )
            .unwrap();
        store.wait_commit().unwrap();
        let capture = || {
            capture_evidence(
                store.settlement().attempt(&id).unwrap(),
                &id,
                &evidence,
                None,
                true,
            )
        };
        let mut failed = evidence.clone();
        failed.disposition = Disposition::Failed;
        let (_, failed) = capture_evidence(
            store.settlement().attempt(&id).unwrap(),
            &id,
            &failed,
            None,
            true,
        )
        .expect("a refusal after an error row still closes as a refusal");
        assert!(matches!(
            failed.reason,
            EffectReason::ClassifierRefused { .. }
        ));
        if case == "large" {
            let path = f.ticket.source.as_ref().unwrap().transcript.clone();
            let _grown = after_next_read(move |_| append(&path, "later row"));
            assert!(matches!(
                capture().unwrap().1.reason,
                EffectReason::ClassifierRefused { .. }
            ));
        }
        if case == "original" {
            let path = &f.ticket.source.as_ref().unwrap().transcript;
            let exact = std::fs::read_to_string(path).unwrap();
            for foreign in [
                exact.replace(
                    r#""refusedUserMessageUuid":"own""#,
                    r#""refusedUserMessageUuid":"old""#,
                ),
                exact.replace(r#""isSidechain":false"#, r#""isSidechain":true "#),
            ] {
                assert_ne!(foreign, exact);
                assert_eq!(foreign.len(), exact.len());
                std::fs::write(path, foreign).unwrap();
                assert_eq!(capture().unwrap().1.reason, EffectReason::Outcome);
            }
            std::fs::write(path, exact).unwrap();
        }
        let (command, mut capture) = capture().unwrap();
        crate::services::discord::turn_finalizer::native_effects::pin_classifier_view(
            &shared,
            &mut capture,
        )
        .await
        .unwrap();
        assert_eq!(
            capture.reason,
            EffectReason::ClassifierRefused {
                notice_key: "own#safety_classifier".into()
            }
        );
        if reboot {
            store
                .publish_effect(id.clone(), command, capture)
                .await
                .unwrap();
            drop(store);
            assert!(
                NativeEffectPorts::new(&shared)
                    .drive(&owner, &id)
                    .await
                    .is_err()
            );
            drop(owner);
            let after = if case == "same-generation-successor" {
                shared
            } else {
                stop_shared(shared).await;
                r3_boot(&runtime, &fixture.singleton, &fixture.pool, generation + 1)
            };
            let reopened = after
                .restart
                .native_channel_owners
                .get()
                .unwrap()
                .channel(channel)
                .await
                .unwrap();
            if case != "reboot" {
                let http = Arc::new(poise::serenity_prelude::Http::new("test-token"));
                assert!(
                    note_intake_turn_started_current(
                        &after,
                        &http,
                        key.channel_id,
                        MessageId::new(key.user_msg_id),
                        "successor"
                    )
                    .await
                );
            }
            let before = after.turn_view_reconciler.ops().len();
            assert!(
                NativeEffectPorts::new(&after)
                    .drive(&reopened, &id)
                    .await
                    .unwrap()
            );
            let ops = after.turn_view_reconciler.ops();
            let mut updates = ops.iter().skip(before).filter(|op| op.target == target);
            assert!(
                !updates.clone().any(|op| op.emoji == '✅' && op.add),
                "{case}"
            );
            assert_eq!(
                updates.any(|op| op.emoji == '⏳' && !op.add),
                case == "reboot",
                "{case}: clear only the refused turn's hourglass"
            );
            stop_shared(after).await;
            return;
        }
        let port = NativeEffectPorts::new(&shared);
        for _ in 0..2 {
            store
                .publish_effect(id.clone(), command.clone(), capture.clone())
                .await
                .unwrap();
        }
        drop(store);
        for _ in 0..2 {
            assert!(port.drive(&owner, &id).await.unwrap());
        }
        let store = owner.lock().await;
        use crate::services::discord::safety_refusal_card::refused;
        let api = MockDiscord::start().await;
        let next = if case == "original" {
            refused(channel, "second#safety_classifier", None);
            "third#safety_classifier"
        } else {
            "next#safety_classifier"
        };
        refused(channel, next, Some(api.http.clone()))
            .unwrap()
            .await
            .unwrap();
        assert!(
            api.requests_for(channel)
                .iter()
                .any(|call| call.starts_with("POST ")
                    && call.contains(&format!("/channels/{channel}/messages")))
        );
        if observe {
            let state = shared.mailbox(key.channel_id).snapshot().await;
            assert!(Arc::ptr_eq(&actor, state.cancel_token.as_ref().unwrap()));
            assert!(!store.settlement().queue_eligible(&id));
        }
        let mut visible = std::collections::BTreeSet::new();
        for op in shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|op| op.target == target)
        {
            if op.add {
                assert_ne!(op.emoji, '✅', "{case}: refused input marked complete");
                visible.insert(op.emoji);
            } else {
                visible.remove(&op.emoji);
            }
        }
        assert!(visible.is_empty(), "{case}: stale reactions {visible:?}");
        assert!(matches!(
            store.settlement().attempt(&waiting).unwrap().phase,
            owner::AttemptPhase::Planned { .. }
        ));
        let posted: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
        assert_eq!(posted, 0);
        drop(store);
        stop_shared(shared).await;
    }
}

fn append(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let row = json!({"type":"assistant","uuid":"later","sessionId":"native",
        "message":{"id":"later","role":"assistant","content":[{"type":"text","text":text}]}});
    writeln!(
        std::fs::OpenOptions::new().append(true).open(path)?,
        "{row}"
    )
}

#[tokio::test]
async fn a_closed_run_keeps_its_transcript_when_only_later_rows_arrive_during_its_read_pg() {
    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(1);
    for (index, (case, kept)) in [
        ("unchanged", true),
        ("grown", true),
        ("shortened", false),
        ("rewritten", false),
        ("replaced", false),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 98790600 + index as u64;
        let key = format!("fixture-host:{case}");
        sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3)")
            .bind(&key).bind(&shared.token_hash).bind(channel.to_string())
            .execute(&fixture.pool).await.unwrap();
        let (f, id, owner, run) = fixture
            .primary(&shared, channel, |run| run.session_key = Some(key))
            .await;
        let path = f.ticket.source.as_ref().unwrap().transcript.clone();
        let fired = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = fired.clone();
        let _during = after_next_read(move |_| {
            seen.set(true);
            let text = std::fs::read_to_string(&path)?;
            match case {
                "unchanged" => Ok(()),
                "grown" => append(&path, "next run"),
                "shortened" => std::fs::write(&path, &text[..1]),
                "rewritten" => std::fs::write(&path, text.replace("own answer", "new answer")),
                _ => {
                    let next = path.with_extension("next");
                    std::fs::write(&next, text)?;
                    std::fs::rename(&next, &path)
                }
            }
        });
        fixture.commit(&owner, &id, &f, Some("own answer")).await;
        assert!(fired.get(), "{case}");
        assert!(
            NativeEffectPorts::new(&shared)
                .drive(&owner, &id)
                .await
                .unwrap()
        );
        let stored: Option<(Option<String>, String)> = sqlx::query_as(
            "SELECT session_key, assistant_message FROM session_transcripts WHERE turn_id = $1",
        )
        .bind(turn(&run))
        .fetch_optional(&fixture.pool)
        .await
        .unwrap();
        assert_eq!(stored.is_some(), kept, "{case}: {stored:?}");
        if let Some((session, body)) = stored {
            assert_eq!(session, run.session_key);
            assert!(body.contains("own answer") && body.contains("continued answer"));
            assert!(!body.contains("next run"), "{body}");
        }
    }
    fixture.close().await;
}

#[tokio::test]
async fn codex_clear_accepts_only_the_captured_pending_pane_binding_pg() {
    use crate::db::dispatched_sessions::{
        hosted_execution::{HostedState, test_support as host},
        rotation_selector::{SelectorClear, capture_selector_pg, clear_selector_pg},
    };
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut owner = host::owner("1018401");
    owner.provider = "codex".into();
    let mut execution = host::record(&owner, "launch", HostedState::Bound);
    execution.expected.as_mut().unwrap().binding_provider = owner.provider.clone();
    execution.state = HostedState::Pending;
    host::insert_session(&pool, &execution).await;
    let row = sqlx::query_scalar("SELECT id FROM sessions WHERE channel_id = $1")
        .bind(&owner.channel_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let selector = capture_selector_pg(
        &pool,
        row,
        &owner.provider,
        &owner.discord_token_hash,
        &owner.channel_id,
        Some((&execution.execution_nonce, None)),
    )
    .await
    .unwrap()
    .unwrap();
    execution.state = HostedState::Bound;
    let mut changed = execution.clone();
    changed.location = Some(host::location("other-pane"));
    let request = uuid::Uuid::new_v4();
    for (current, expected) in [
        (&changed, SelectorClear::Changed),
        (&execution, SelectorClear::Cleared),
    ] {
        sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE id = $1")
            .bind(row)
            .bind(host::wire(current))
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            clear_selector_pg(&pool, &selector, request).await.unwrap(),
            expected
        );
    }
    assert_eq!(
        clear_selector_pg(&pool, &selector, request).await.unwrap(),
        SelectorClear::Cleared
    );
    pool.close().await;
    db.drop().await;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClaudeResultBatch {
    Original,
    Reordered,
    SharedUuid,
    MissingUuid,
    SingleWithoutUuid,
    DuplicateResult,
    MismatchedSource,
    OrdinaryReordered,
    OrdinarySharedUuid,
    PastLimitClaimsChild,
}

#[tokio::test]
async fn native_claude_tool_offsets_persist_pg() {
    use ClaudeResultBatch::Original;
    check_native_claude_tool_offsets(&[
        (855601, "herdr_core", None, true, Original),
        (855602, "tmux", Some(855600), true, Original),
        (855603, "herdr_core", None, false, Original),
    ])
    .await;
}

#[tokio::test]
async fn native_claude_result_uuid_survives_reordering_pg() {
    use ClaudeResultBatch::*;
    check_native_claude_tool_offsets(&[
        (855604, "herdr_core", None, true, Reordered),
        (855605, "herdr_core", None, true, Original),
        (855606, "herdr_core", None, true, SharedUuid),
        (855607, "herdr_core", None, true, MissingUuid),
        (855608, "herdr_core", None, true, SingleWithoutUuid),
        (855609, "herdr_core", None, true, DuplicateResult),
        (855610, "herdr_core", None, true, MismatchedSource),
        (855611, "herdr_core", None, true, OrdinaryReordered),
        (855612, "herdr_core", None, true, OrdinarySharedUuid),
        (855613, "herdr_core", None, true, PastLimitClaimsChild),
    ])
    .await;
}

async fn check_native_claude_tool_offsets(
    cases: &[(u64, &str, Option<u64>, bool, ClaudeResultBatch)],
) {
    use crate::services::discord::session_runtime::remember_thread_parent_for_tests;
    use crate::services::tui_o::writer::input_facts::native::Projection;
    use crate::services::turn_orchestrator::native_settlement::{Receipt, ReceiptKind};
    use ClaudeResultBatch::*;
    use sha2::{Digest, Sha256};

    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(1);
    let started_at = "2026-12-05T03:00:00.100Z";
    let prompt = |id, body, timestamp: Option<&str>| {
        json!({"type":"user","uuid":id,"sessionId":"native","timestamp":timestamp,
            "message":{"role":"user","content":body}})
    };
    let assistant = |id: &str, block, timestamp: Option<&str>| {
        json!({"type":"assistant","uuid":id,"sessionId":"native","apiBlockIndex":0,
            "timestamp":timestamp,"message":{"id":id,"role":"assistant","model":"claude-sonnet","content":[block]}})
    };
    let tool = |id, span_id: Option<&str>, timestamp| {
        assistant(
            id,
            json!({"type":"tool_use","id":span_id,"name":"Bash","input":{"command":"pwd"}}),
            timestamp,
        )
    };
    let finished = |span_id: &str, timestamp: &str| {
        json!({"type":"user","sessionId":"native","timestamp":timestamp,"message":{"role":"user",
            "content":[{"type":"tool_result","tool_use_id":span_id,"content":"done"}]}})
    };
    let close = json!({"type":"system","subtype":"turn_duration","sessionId":"native"});
    for &(channel, host, parent, timed, batch) in cases {
        let opener_time = timed.then_some(started_at);
        let mut run = b2b_context(channel, channel + 1);
        if let Some(parent) = parent {
            let thread = ChannelId::new(channel);
            remember_thread_parent_for_tests(thread, ChannelId::new(parent));
            run.channel_name = Some(
                crate::services::discord::session_runtime::synthetic_thread_channel_name(
                    "fixture", thread,
                ),
            );
        }
        let (f, id, owner) = effect_fixture_with_context(
            &shared,
            &fixture.root.join(format!("{channel}.json")),
            channel,
            run.user_msg_id,
            true,
            json!({"host":host,"owner":"fixture-pane","root":fixture._runtime.path(),"execution_nonce":"incarnation-1"}),
            Some(run.stored()),
        )
        .await;
        b2b_active(&f, &shared).await;
        let source = f.ticket.source.as_ref().unwrap();
        let agent_call = |span: &str, name, description| {
            json!({
                "type":"tool_use","id":span,"name":name,"input":{"description":description}
            })
        };
        let mut a = assistant(
            "agent-a",
            agent_call("toolu_agent_a", "Agent", "first child"),
            Some("2026-12-05T03:00:00.300Z"),
        );
        let past_limit = matches!(batch, OrdinaryReordered | PastLimitClaimsChild);
        let ordinary = past_limit || batch == OrdinarySharedUuid;
        let shared_uuid = matches!(batch, SharedUuid | OrdinarySharedUuid);
        let b = if ordinary {
            json!({"type":"tool_use","id":"toolu_agent_b","name":"Bash","input":{"command":"pwd"}})
        } else {
            agent_call("toolu_agent_b", "Task", "second child")
        };
        let mut records = vec![
            prompt("before", "earlier prompt", Some("2026-12-05T02:59:00Z")),
            tool("earlier", Some("toolu_earlier"), Some(started_at)),
            close.clone(),
            prompt("own", "한국어 원본 입력", opener_time),
            tool("first", Some("toolu_first"), Some(started_at)),
            finished("toolu_first", "2026-12-05T03:00:00.250Z"),
        ];
        let b_uuid = if shared_uuid {
            a["message"]["content"].as_array_mut().unwrap().push(b);
            records.push(a);
            "agent-a"
        } else {
            records.push(a);
            if past_limit {
                records.extend((0..64).map(|i| {
                    let call = agent_call(&format!("toolu_pad_{i}"), "Agent", "pad");
                    assistant(&format!("pad-{i}"), call, None)
                }));
            }
            records.push(assistant("agent-b", b, Some("2026-12-05T03:00:00.400Z")));
            "agent-b"
        };
        let result_a = json!({"type":"tool_result","tool_use_id":"toolu_agent_a","content":"done"});
        let mut result_b =
            json!({"type":"tool_result","tool_use_id":"toolu_agent_b","content":"done"});
        if !ordinary {
            result_b["sourceToolAssistantUUID"] = json!(b_uuid);
            result_b["toolUseResult"] =
                json!({"agentId":"child-b","isAsync":true,"totalDurationMs":20,"totalTokens":1});
        }
        let content = match batch {
            Reordered => vec![result_b, result_a],
            OrdinaryReordered | PastLimitClaimsChild => {
                let mut pad = json!({"type":"tool_result","tool_use_id":"toolu_pad_63"});
                if batch == PastLimitClaimsChild {
                    pad["toolUseResult"] = json!({"agentId":"child-a"});
                }
                vec![result_b, pad, result_a]
            }
            SingleWithoutUuid => vec![result_a],
            DuplicateResult => vec![result_a.clone(), result_b, result_a],
            _ => vec![result_a, result_b],
        };
        let mut result = json!({"type":"user","sessionId":"native","timestamp":"2026-12-05T03:00:01.300Z",
            "toolUseResult":{"agentId":"child-a","totalDurationMs":415,"totalTokens":23},
            "message":{"role":"user","content":content}});
        if !matches!(batch, MissingUuid | SingleWithoutUuid) {
            result["sourceToolAssistantUUID"] = json!(if batch == MismatchedSource {
                "other"
            } else {
                "agent-a"
            });
        }
        let notice_span = if parent.is_some() {
            ""
        } else {
            "<tool-use-id>toolu_agent_b</tool-use-id>"
        };
        records.extend([
            json!({"type":"progress","sessionId":"native","parentToolUseID":"toolu_agent_a",
            "data":{"type":"agent_progress","agentId":"unrelated-child","message":{
                "type":"assistant","sessionId":"different-parent-session",
                "message":{"content":[{"type":"tool_use","id":"toolu_foreign_progress","name":"Read"}]}
            }}}),
            result,
            json!({"type":"attachment","uuid":"notice-b","sessionId":"native","attachment":{
                "type":"queued_command","commandMode":"task-notification",
                "origin":{"kind":"task-notification"},
                "prompt":format!("<task-notification><task-id>child-b</task-id>\
                    {notice_span}<status>completed</status>\
                    <summary>Agent \"second child\" finished</summary><usage>\
                    <subagent_tokens>37800</subagent_tokens><tool_uses>1</tool_uses>\
                    <duration_ms>2046</duration_ms></usage></task-notification>")}}),
            tool(
                "second",
                Some("toolu_second"),
                Some("2026-12-05T03:00:01.456Z"),
            ),
            finished("toolu_second", "2026-12-05T03:00:01.400Z"),
            tool("untimed", Some("toolu_untimed"), None),
            finished("toolu_untimed", "2026-12-05T03:00:01.500Z"),
            tool(
                "reversed",
                Some("toolu_reversed"),
                Some("2026-12-05T03:00:00.099999Z"),
            ),
            tool("unidentified", None, Some("2026-12-05T03:00:02.100Z")),
            assistant("answer", json!({"type":"text","text":"own answer"}), None),
            close.clone(),
            prompt("after", "later prompt", None),
            tool("later", Some("toolu_later"), None),
            close.clone(),
        ]);
        let transcript: String = records.iter().map(|record| format!("{record}\n")).collect();
        std::fs::write(&source.transcript, &transcript).unwrap();
        let child_dir = source.transcript.with_extension("").join("subagents");
        std::fs::create_dir_all(&child_dir).unwrap();
        for (agent, id, at) in [
            ("child-a", "toolu_child_a", "2026-12-05T03:00:00.500Z"),
            ("child-b", "toolu_child_b", "2026-12-05T03:00:00.600Z"),
        ] {
            let child = |id, at| {
                json!({
                    "type":"assistant","isSidechain":true,"agentId":agent,"sessionId":"native",
                    "timestamp":at,"message":{"role":"assistant","content":[
                        {"type":"tool_use","id":id,"name":"Read","input":{"file_path":"child-private-argument"}},
                        {"type":"text","text":"not the parent answer"}
                    ]}
                })
            };
            let outside = child("toolu_after_run", "2026-12-05T03:00:06Z");
            let mut inside = child(id, at);
            if agent == "child-b" && opener_time.is_none() {
                inside["sessionId"] = json!("different-parent-session");
            }
            let mut wrong_parent = child("toolu_wrong_parent", at);
            wrong_parent["parentToolUseID"] = json!("different-parent-tool");
            std::fs::write(
                child_dir.join(format!("agent-{agent}.jsonl")),
                format!(
                    "{inside}\n{wrong_parent}\n{}\n{outside}\n",
                    finished(id, "2026-12-05T03:00:00.700Z")
                ),
            )
            .unwrap();
        }

        let binding = SourceBinding {
            channel_id: channel,
            provider: ShadowProvider::Claude,
            source: SourceId {
                session_id: source.session_id.clone(),
                path: source.transcript.clone(),
                dev: source.file[0],
                ino: source.file[1],
            },
        };
        let hash = hex::encode(Sha256::digest(transcript.as_bytes()));
        let (_, projection) = Projection::reopen(binding, transcript.len() as u64, &hash).unwrap();
        let registrations = owner.lock().await.native_evidence_registrations();
        let analysis = projection.unwrap().analyze(&registrations).unwrap();
        let [evidence] = analysis.evidence.as_slice() else {
            panic!("expected one verified run for {host} in {channel}: {analysis:?}");
        };
        let (member, end) = evidence.membership_range.unwrap();
        let revision = crate::db::session_transcripts::capture_native_transcript_revision(
            &fixture.pool,
            &turn(&run),
            &run.channel_id.to_string(),
        )
        .await
        .unwrap();
        {
            let mut store = owner.lock().await;
            let bound = store
                .settlement()
                .attempt(&id)
                .unwrap()
                .phase
                .source()
                .unwrap();
            let receipt = Receipt {
                source: bound.source.clone(),
                generation: bound.generation,
                kind: ReceiptKind::User,
                row: member,
                end,
            };
            let hash = hex::encode(Sha256::digest("한국어 원본 입력".as_bytes()));
            assert!(
                store
                    .record_exact_receipt(
                        &id,
                        &f.ticket,
                        receipt,
                        "own",
                        &hash,
                        transcript.len() as u64
                    )
                    .await
                    .unwrap()
            );
            let (command, payload) = capture_evidence(
                store.settlement().attempt(&id).unwrap(),
                &id,
                evidence,
                Some(revision),
                true,
            )
            .unwrap();
            store
                .publish_effect(id.clone(), command, payload)
                .await
                .unwrap();
        }
        NativeEffectPorts::new(&shared)
            .drive(&owner, &id)
            .await
            .unwrap();

        let (answer, events): (String, serde_json::Value) = sqlx::query_as(
            "SELECT assistant_message, events_json FROM session_transcripts WHERE turn_id = $1",
        )
        .bind(turn(&run))
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
        let tools = events
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["kind"] == "tool_use")
            .filter(|event| !event["span_id"].to_string().contains("toolu_pad_"));
        let actual: Vec<_> = tools
            .map(|event| {
                (
                    event.get("span_id").cloned(),
                    event.get("offset_ms").cloned(),
                    event.get("parent_span_id").cloned(),
                )
            })
            .collect();
        let owns_shared = matches!(
            batch,
            Original | Reordered | SingleWithoutUuid | OrdinaryReordered
        );
        let rows = events.as_array().unwrap();
        let agent = rows
            .iter()
            .find(|e| e["span_id"] == "toolu_agent_a")
            .unwrap();
        assert_eq!(
            agent.get("exec_ms").cloned(),
            owns_shared.then(|| json!(415)),
            "{channel}"
        );
        assert_eq!(
            agent.get("tokens").cloned(),
            owns_shared.then(|| json!(23)),
            "{channel}"
        );
        let expected = [
            (Some("toolu_first"), Some(0), None),
            (Some("toolu_agent_a"), Some(200), None),
            (Some("toolu_child_a"), Some(400), Some("toolu_agent_a")),
            (
                Some("toolu_agent_b"),
                Some(if shared_uuid { 200 } else { 300 }),
                None,
            ),
            (Some("toolu_child_b"), Some(500), Some("toolu_agent_b")),
            (Some("toolu_second"), Some(1356), None),
            (Some("toolu_untimed"), None, None),
            (Some("toolu_reversed"), None, None),
            (None, Some(2000), None),
        ]
        .into_iter()
        .filter(|(id, _, _)| match *id {
            Some("toolu_child_a") => owns_shared,
            Some("toolu_child_b") => timed && !ordinary && batch != SingleWithoutUuid,
            _ => true,
        })
        .map(|(id, offset, parent)| {
            (
                id.map(|id| json!(id)),
                opener_time.and(offset).map(|ms| json!(ms)),
                parent.map(|id| json!(id)),
            )
        })
        .collect::<Vec<_>>();
        assert_eq!(actual, expected, "{host} in {channel}: {events}");
        let notified = !ordinary;
        let agent = rows
            .iter()
            .find(|e| e["span_id"] == "toolu_agent_b")
            .unwrap();
        assert_eq!(
            (agent.get("exec_ms"), agent.get("tokens")),
            (
                Some(&json!(match (notified, shared_uuid) {
                    (true, _) => 2046,
                    (false, true) => 1000,
                    (false, false) => 900,
                })),
                notified.then(|| json!(37800)).as_ref()
            ),
            "{channel}"
        );
        for event in rows
            .iter()
            .filter(|e| e["span_id"] != "toolu_agent_a" && e["span_id"] != "toolu_agent_b")
        {
            let expected = match event["span_id"].as_str() {
                Some("toolu_first") => Some(150),
                Some("toolu_child_a") => Some(200),
                Some("toolu_child_b") => Some(100),
                _ => None,
            };
            assert_eq!(
                event.get("exec_ms").cloned(),
                expected.map(|ms| json!(ms)),
                "{channel}: {event}"
            );
            assert!(event.get("tokens").is_none());
        }
        assert_eq!(
            rows.iter().find(|e| e["kind"] == "assistant").unwrap()["model"],
            "claude-sonnet"
        );
        assert_eq!(answer, "own answer");
        assert!(!events.to_string().contains("child-private-argument"));
    }
    fixture.close().await;
}

#[tokio::test]
async fn native_completion_keeps_the_input_checkmark_across_reconciliation_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::turn_view_reconciler::{
        note_intake_turn_cleared, note_intake_turn_completed,
    };
    use crate::services::tui_o::cutover::test_override::force_channels;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use std::collections::BTreeSet;

    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(2);
    let (f, id, owner, run) = fixture
        .primary(&shared, 1_430_000_000_000_008_487, |_| {})
        .await;
    let generation = shared.restart.current_generation;
    let _owned = force_channels(&[(run.channel_id, ClaudeTui)]);
    let target = queued_view(&shared, run.channel_id, run.user_msg_id, generation).await;
    let http = Arc::new(poise::serenity_prelude::Http::new("test-token"));
    assert!(
        crate::services::discord::turn_view_reconciler::note_intake_turn_started_current(
            &shared,
            &http,
            target.channel_id,
            target.message_id,
            "fixture",
        )
        .await
    );
    use crate::services::discord::safety_refusal_card::refused;
    let api = MockDiscord::start().await;
    refused(run.channel_id, "before", None);
    refused(run.channel_id, "second", Some(api.http.clone()))
        .unwrap()
        .await
        .unwrap();
    fixture
        .commit(&owner, &id, &f, Some("restored answer"))
        .await;
    assert!(
        await_within(NativeEffectPorts::new(&shared).drive(&owner, &id), WAIT_CAP)
            .await
            .unwrap()
    );
    assert!(
        api.requests_for(run.channel_id)
            .iter()
            .any(|call| call.starts_with("PATCH ")
                && call.contains(&format!("/channels/{}/messages/900001", run.channel_id)))
    );
    assert!(refused(run.channel_id, "after", Some(api.http.clone())).is_none());
    for _ in 0..3 {
        assert!(
            await_within(
                note_intake_turn_completed(
                    &shared,
                    &http,
                    target.channel_id,
                    target.message_id,
                    generation,
                    "late_completion",
                ),
                WAIT_CAP,
            )
            .await
        );
    }
    assert!(
        await_within(
            note_intake_turn_cleared(
                &shared,
                &http,
                target.channel_id,
                target.message_id,
                generation,
                "clear",
            ),
            WAIT_CAP,
        )
        .await
    );

    let mut visible = BTreeSet::new();
    for op in shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.target == target)
    {
        if op.emoji == '✅' {
            assert!(
                op.add && !visible.contains(&'✅'),
                "the completed input's checkmark changed"
            );
        }
        if op.add {
            visible.insert(op.emoji);
        } else {
            visible.remove(&op.emoji);
        }
    }
    fixture.close().await;
    assert_eq!(
        visible,
        BTreeSet::from(['✅']),
        "the first input still has stale reactions"
    );
}

#[tokio::test]
async fn native_8148_completion_empty_boot_settles_its_origins_once_pg() {
    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(1);
    let channel = 81480520;
    let (f, id, owner, run) = fixture
        .primary(&shared, channel, |run| {
            run.user_text = "DISPATCH: unrelated native boot quote".into();
            run.input_origin_ids = vec!["native-receipt-origin".into()];
        })
        .await;
    let turn_id = turn(&run);
    fixture.commit(&owner, &id, &f, None).await;
    drop(owner);
    drop(shared);

    let shared = fixture.shared(2);
    let before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM turns WHERE turn_id=$1 AND terminal_outcome IS NOT NULL",
    )
    .bind(&turn_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(before, 0);
    let owner = r3_channel(&shared, channel).await;
    let port = NativeEffectPorts::new(&shared);
    assert!(port.drive(&owner, &id).await.unwrap());
    let revision = owner.lock().await.settlement().revision();
    let origins: Vec<String> =
        sqlx::query_scalar("SELECT consumed_origin_ids FROM turns WHERE turn_id=$1")
            .bind(&turn_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(
        origins,
        [
            "native-receipt-origin".to_string(),
            crate::db::turns::discord_delivery_origin(channel, channel + 1)
        ]
    );
    assert!(port.drive(&owner, &id).await.unwrap());
    assert_eq!(owner.lock().await.settlement().revision(), revision);
    assert_eq!(transcript(&fixture.pool, &turn_id).await, None);
    fixture.close().await;
}

#[test]
fn native_8261_completion_stores_the_run_session_as_channel_selector_pg() {
    use crate::db::session_transcripts::{
        clear_fence_pg_tests::CLEARED, record_recent_context_boundary,
    };
    use crate::services::tui_prompt_dedupe as dedupe;
    let _rotations = dedupe::lock_claude_session_rotations_for_tests();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build().unwrap().block_on(async {
            let fixture = CompletionFixture::new().await;
            let pool = &fixture.pool;
            for (i, case) in ["after-clear", "fresh", "boot", "cleared", "clear-boundary", "rotated", "foreign"].into_iter().enumerate() {
                let shared = fixture.shared(1);
                let channel_id = 82610500 + i as u64;
                let channel = ChannelId::new(channel_id);
                let channel_text = channel_id.to_string();
                let boundary = || record_recent_context_boundary(Some(pool), &channel_text, &CLEARED);
                let message = if case == "after-clear" {
                    boundary().await.unwrap();
                    let millis = chrono::Utc::now().timestamp_millis() + 1 - 1_420_070_400_000;
                    (millis as u64) << 22
                } else { channel_id + 1 };
                let target = json!({"host":"herdr_core","owner":"fixture-pane","root":fixture.root,"execution_nonce":"incarnation-1"});
                let key = format!("fixture-host:{case}");
                let mut context = b2b_context(channel_id, message);
                context.session_key = Some(key.clone());
                context.tmux_session_name = Some(format!("pane-{case}"));
                let (f, attempt, owner) = effect_fixture_with_context(
                    &shared, &fixture.root.join(format!("selector-{channel_id}.json")), channel_id, message, true, target,
                    Some(context.stored()),
                ).await;
                b2b_active(&f, &shared).await;
                let run = f.ticket.source.as_ref().unwrap().session_id.clone();
                let row_channel = channel_id + if case == "foreign" { 500 } else { 0 };
                sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3)")
                    .bind(&key).bind(&shared.token_hash).bind(row_channel.to_string()).execute(pool).await.unwrap();
                if case != "boot" {
                    crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, case).await;
                    shared.core.lock().await.sessions.get_mut(&channel).unwrap().cleared = case == "cleared";
                }
                if case == "clear-boundary" {
                    boundary().await.unwrap();
                }
                if case == "rotated" {
                    dedupe::record_claude_session_rotation(dedupe::ClaudeSessionRotation {
                        tmux_session_name: "pane-rotated".into(),
                        old_session_id: Some(run.clone()),
                        new_session_id: "moved-on".into(),
                        selector_followed: false,
                        left_session_ids: Vec::new(),
                    });
                }
                fixture.commit(&owner, &attempt, &f, Some("own answer")).await;
                let (shared, owner) = if case == "boot" {
                    drop(owner);
                    drop(shared);
                    let shared = fixture.shared(2);
                    let owner = r3_channel(&shared, channel_id).await;
                    (shared, owner)
                } else { (shared, owner) };
                let port = NativeEffectPorts::new(&shared);
                assert!(port.drive(&owner, &attempt).await.unwrap());
                if case == "after-clear" {
                    let revision = owner.lock().await.settlement().revision();
                    assert!(port.drive(&owner, &attempt).await.unwrap());
                    assert_eq!(owner.lock().await.settlement().revision(), revision);
                }
                let expected = match case {
                    "after-clear" | "fresh" | "boot" => Some(run),
                    "rotated" => Some("moved-on".to_string()),
                    _ => None,
                };
                let stored: (Option<String>, Option<String>) = sqlx::query_as("SELECT claude_session_id, raw_provider_session_id FROM sessions WHERE session_key = $1")
                    .bind(&key).fetch_one(pool).await.unwrap();
                assert_eq!(stored, (expected.clone(), expected.clone()), "{case}");
                let cached = shared.core.lock().await.sessions.get(&channel).and_then(|live| live.session_id.clone());
                assert_eq!(cached, expected.filter(|_| case != "boot"), "{case}");
                stop_shared(shared).await;
            }
            fixture.close().await;
        });
}

#[tokio::test]
async fn a_thread_turn_ends_as_its_parents_agent_unless_its_session_has_an_owner_pg() {
    use crate::db::agents::insert_agent_channels_for_tests;
    use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_completion::turn_role;
    use crate::services::observability::events::test_capture::capture_async;

    let fixture =
        CompletionFixture::in_runtime(crate::config::TestRuntimeRootGuard::with_env_lock()).await;
    let live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let parent = 1_489_000_000_010_926_100_u64;
    let mut config = crate::config::Config::default();
    config.agents = serde_json::from_value(json!([{
        "id": "parent-agent", "name": "Parent", "provider": "claude",
        "channels": {"claude": {"id": parent.to_string()}}
    }]))
    .unwrap();
    crate::config_live_reload::install(config);
    let pool = &fixture.pool;
    insert_agent_channels_for_tests(pool, "parent-agent", None, None).await;
    insert_agent_channels_for_tests(pool, "session-owner", None, None).await;
    let shared = fixture.shared(1);
    let port = NativeEffectPorts::new(&shared);
    for (thread, owner, expected, settings) in [
        (parent + 1, None, "parent-agent", Some("parent-agent")),
        (parent + 2, Some("session-owner"), "session-owner", None),
    ] {
        let channel = ChannelId::new(thread);
        crate::services::channel_roles::config_projection::remember_thread_parent(
            channel,
            ChannelId::new(parent),
        );
        let key = format!("fixture-host:thread-{thread}");
        sqlx::query(
            "INSERT INTO sessions (session_key, agent_id, provider, status, identity_kind, discord_token_hash, channel_id)
             VALUES ($1, $2, 'claude', 'idle', 'discord_channel', $3, $4)",
        )
        .bind(&key)
        .bind(owner)
        .bind(&shared.token_hash)
        .bind(thread.to_string())
        .execute(pool)
        .await
        .unwrap();
        let (input, id, attempt_owner, _) = fixture
            .primary(&shared, thread, |run| {
                run.session_key = Some(key.clone());
                run.logical_channel_id = Some(parent);
                run.thread_id = Some(thread);
            })
            .await;
        fixture
            .commit(&attempt_owner, &id, &input, Some("done"))
            .await;
        let (ended, events) = capture_async(port.drive(&attempt_owner, &id)).await;
        assert!(ended.unwrap());
        let agents: Vec<_> = events
            .iter()
            .filter(|event| event.event_type == "agent_quality_event")
            .map(|event| event.payload["agent_id"].as_str())
            .collect();
        assert_eq!(agents, [Some(expected)]);
        let role = turn_role(Some(pool), channel, None, Some(&key)).await;
        assert_eq!(
            role.binding.map(|binding| binding.role_id).as_deref(),
            settings
        );
    }
    stop_shared(shared).await;
    drop(live);
    fixture.close().await;
}

mod live_turn {
    use super::*;
    use crate::services::discord::turn_finalizer::live_turn::{changed, read};
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use serde_json::Value;
    use sqlx::postgres::PgListener;
    use std::time::Duration;

    async fn notice(listener: &mut PgListener) -> Value {
        let notice = await_within(listener.recv(), WAIT_CAP).await.unwrap();
        serde_json::from_str(notice.payload()).unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unchanged_running_turn_stays_quiet_and_closes_with_its_stored_id_pg() {
        let fixture = CompletionFixture::new().await;
        let shared = fixture.shared(1);
        let channel = 101_640_000;
        let (f, id, owner, run) = fixture.primary(&shared, channel, |_| {}).await;
        let mut listener = PgListener::connect_with(&fixture.pool).await.unwrap();
        listener.listen("adk_dashboard").await.unwrap();

        let live = read(&shared, channel, None).await.unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].turn.turn_id, turn(&run));
        assert_eq!(live[0].turn.user_message, run.user_text);

        let hint = |running: bool| json!({"agent_id":null,"channel_id":channel.to_string(),"running":running});
        changed(&shared, channel);
        let created = notice(&mut listener).await;
        assert_eq!(
            created,
            json!({"topic":"turn","id":turn(&run),"project_id":null,"op":"created",
            "revision":null,"hint":hint(true)})
        );
        for _ in 0..50 {
            changed(&shared, channel);
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(2500), listener.recv())
                .await
                .is_err()
        );

        fixture.commit(&owner, &id, &f, Some("own answer")).await;
        let port = NativeEffectPorts::new(&shared);
        assert!(port.drive(&owner, &id).await.unwrap());
        let stored = notice(&mut listener).await;
        assert_eq!(stored["id"], turn(&run));
        assert_eq!(
            (&stored["op"], &stored["hint"]),
            (&json!("updated"), &hint(false))
        );
        assert!(transcript(&fixture.pool, &turn(&run)).await.is_some());
        assert!(read(&shared, channel, None).await.unwrap().is_empty());
        sqlx::query("UPDATE session_transcripts SET assistant_message = 'stored again'")
            .execute(&fixture.pool)
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(2500), listener.recv())
                .await
                .is_err()
        );
        drop(listener);
        fixture.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_turn_that_ends_without_a_record_is_announced_as_deleted_pg() {
        let fixture = CompletionFixture::new().await;
        let shared = fixture.shared(1);
        let channel = 101_640_100;
        let (f, id, owner, run) = fixture.primary(&shared, channel, |_| {}).await;
        let mut listener = PgListener::connect_with(&fixture.pool).await.unwrap();
        listener.listen("adk_dashboard").await.unwrap();
        changed(&shared, channel);
        assert_eq!(notice(&mut listener).await["op"], "created");
        commit_fixture_effect(&fixture.pool, &owner, &id, &f, None, Disposition::Cancelled).await;
        let port = NativeEffectPorts::new(&shared);
        assert!(port.drive(&owner, &id).await.unwrap());
        let ended = notice(&mut listener).await;
        assert_eq!(
            (&ended["id"], &ended["op"]),
            (&json!(turn(&run)), &json!("deleted"))
        );
        assert_eq!(ended["hint"]["running"], false);
        drop(listener);
        fixture.close().await;
    }
}

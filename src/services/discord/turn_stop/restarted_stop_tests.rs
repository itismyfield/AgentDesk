use super::*;
use crate::services::claude_tui::activity;
use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::runtime_bootstrap::test_fixture::StoredRuntime;
use crate::services::discord::turn_stop::codex_stop_delivery::{HerdrDelivery, HerdrStop};
use crate::services::discord::turn_stop::codex_stop_delivery_hook_test_support::TestBindingRoot;
use crate::services::discord::turn_stop::codex_stop_delivery_test_support::{
    Case, capture_stop_events,
};
use crate::services::discord::turn_stop::judged_stop::begin_slash_stop;
use crate::services::discord::turn_stop::stop_host::tests::Fixture as HostFixture;
use crate::services::provider::cancel_token_claude_interrupt::HERDR_CANCEL_OVERRIDE;
use crate::services::session_host::HostKind::{self, HerdrCore, Rex};
use crate::services::session_host::registry::session_core_rig_tests::{FakeCore, boot_config};
use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
use crate::services::tui_o::turn_mode::TestConfirmation;
use crate::services::tui_prompt_dedupe::TEST_LOCK;
use ProviderKind::{Claude, Codex};

#[derive(Debug, Clone, Copy)]
enum Reply {
    First,
    Fresh,
    Several,
    Thread,
    Direct,
    Ended,
    Blocked,
    Retired,
    Submitted,
    ToolRunning,
    ToolDone,
    Compacted,
}

#[test]
fn slash_stop_reaches_the_restarted_reply_on_the_first_request_pg() {
    use Reply::*;
    check_stops(
        109680,
        &[
            (Rex, Claude, First),
            (Rex, Claude, Several),
            (Rex, Claude, Fresh),
            (HerdrCore, Claude, Several),
            (Rex, Claude, Thread),
            (Rex, Codex, Several),
            (HerdrCore, Codex, Several),
            (Rex, Claude, Ended),
            (HerdrCore, Claude, Blocked),
        ],
    );
}

#[test]
fn slash_stop_leaves_a_direct_claude_turn_after_restart_and_reports_why_pg() {
    check_stops(109690, &[(Rex, Claude, Reply::Direct)]);
}

#[test]
fn slash_stop_on_a_settled_claude_turn_answers_no_active_turn_pg() {
    check_stops(
        109700,
        &[
            (Rex, Claude, Reply::Retired),
            (HerdrCore, Claude, Reply::Retired),
        ],
    );
}

#[test]
fn slash_stop_reaches_a_restarted_claude_turn_without_open_text_pg() {
    use Reply::*;
    check_stops(
        109710,
        &[
            (Rex, Claude, Submitted),
            (Rex, Claude, ToolRunning),
            (HerdrCore, Claude, ToolRunning),
            (Rex, Claude, ToolDone),
            (Rex, Claude, Compacted),
        ],
    );
}

fn check_stops(first: u64, cases: &[(HostKind, ProviderKind, Reply)]) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(|| HERDR_CANCEL_OVERRIDE.set(Some(true)))
        .build()
        .unwrap();
    let host = HostFixture::new();
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _switch = Switch::on();
    let db = runtime.block_on(TestPostgresDb::create());
    let pool = runtime.block_on(db.connect_and_migrate());
    let session_root = crate::config::runtime_root().unwrap();
    let _log = TestBindingRoot::enter(Some(&session_root));
    let mut failures = Vec::new();
    for (index, &(kind, ref provider, reply)) in cases.iter().enumerate() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let n = first + index as u64;
        let case = runtime.block_on(Case::new(make, &pool, &session_root, provider.clone(), n));
        let channel = case.channel.get();
        let _turns = TestConfirmation::new(channel);
        let core = FakeCore::start(kind);
        let mut record = case.record.clone();
        let hosts = runtime.block_on(core.take_over_stored(&pool, &mut record, &[]));
        let _scope = if matches!(reply, Reply::Thread) {
            drop(hosts);
            let parent = channel + 100;
            let config = boot_config(
                (&record.owner.owner_node, &parent.to_string(), provider),
                kind,
                &[&core],
            );
            let relation = force_relation_for_test(channel, Relation::Child { parent });
            (
                crate::config::session_hosts::force_config_for_test(&config),
                Some(relation),
            )
        } else {
            (hosts, None)
        };
        let status = if matches!(reply, Reply::Blocked) {
            "blocked"
        } else {
            "working"
        };
        core.world().sessions[0].report(status);
        let stored = StoredRuntime::at(dir);
        let mut before = stored.restart(case.shared.clone());
        Arc::get_mut(&mut before)
            .unwrap()
            .restart
            .current_generation = 1;
        let count = match reply {
            Reply::Submitted => 0,
            Reply::First => 1,
            _ => 4,
        };
        runtime.block_on(record_reply(&before, &case, dir, &record, count));
        let shared = stored.restart(before);
        activity::forget_for_tests(&case.owner.logical_key);
        if matches!(reply, Reply::Direct | Reply::Ended | Reply::Retired) {
            case.append_claude_row(json!({"type":"system","subtype":"turn_duration"}));
        }
        if matches!(reply, Reply::Retired) {
            runtime
                .block_on(
                    sqlx::query("UPDATE sessions SET active_turn_nonce=NULL WHERE channel_id=$1")
                        .bind(channel.to_string())
                        .execute(&pool),
                )
                .unwrap();
        }
        if matches!(reply, Reply::ToolRunning | Reply::ToolDone) {
            case.append_claude_row(json!({"type":"assistant","sessionId":"parent",
                "timestamp":chrono::Utc::now(),"message":{"role":"assistant","content":[
                {"type":"tool_use","id":"fg","name":"Bash","input":{}}]}}));
        }
        if matches!(reply, Reply::ToolDone) {
            case.append_claude_row(json!({"type":"user","sessionId":"parent",
                "timestamp":chrono::Utc::now(),"message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"fg","content":"ok"}]}}));
        }
        if matches!(reply, Reply::Compacted) {
            case.append_claude_row(json!({"type":"system","subtype":"compact_boundary",
                "compactMetadata":{"trigger":"auto"},"sessionId":"parent",
                "timestamp":chrono::Utc::now()}));
            case.append_claude_row(json!({"type":"user","uuid":"summary","isCompactSummary":true,
                "isVisibleInTranscriptOnly":true,"sessionId":"parent","timestamp":chrono::Utc::now(),
                "message":{"role":"user","content":"This session is being continued"}}));
            case.append_claude_row(part(9));
        }
        if matches!(reply, Reply::Direct) {
            case.append_claude_row(json!({"type":"user","uuid":"other","sessionId":"parent",
                "timestamp":chrono::Utc::now(),"message":{"role":"user","content":"private direct input"}}));
            case.append_claude_row(part(9));
        } else if *provider == Claude && !matches!(reply, Reply::Fresh) {
            activity::advance_clock_for_tests(
                &case.owner.logical_key,
                chrono::Duration::seconds(8),
            );
        }
        let (logs, _capture) = capture_stop_events();
        let (stop, _) = runtime.block_on(begin_slash_stop(&shared, provider, case.channel));
        let events = logs.lock().unwrap();
        let keys = core.world().sessions[0].keys.clone();
        let sent = matches!(
            stop,
            CommandStop::Herdr(HerdrStop::Requested(HerdrDelivery::Sent))
        );
        let ok = match reply {
            Reply::Direct | Reply::Blocked => {
                let reason = if matches!(reply, Reply::Direct) {
                    "foreign_prompt"
                } else {
                    "foreground"
                };
                matches!(stop, CommandStop::HostRefused)
                    && keys.is_empty()
                    && events
                        .iter()
                        .filter(|s| s.contains("restarted stop refused") && s.contains(reason))
                        .count()
                        == 1
                    && events.iter().all(|s| !s.contains("private direct input"))
            }
            Reply::Ended | Reply::Retired => {
                matches!(stop, CommandStop::NoActiveTurn) && keys.is_empty()
            }
            _ => sent && matches!(keys.as_slice(), [key] if key == "esc" || key == "escape"),
        };
        if !ok {
            failures.push(format!(
                "{kind:?} {provider:?} {reply:?} sent={sent} keys={keys:?} {events:?}"
            ));
        }
        assert_eq!(case.escapes(), 0);
    }
    assert!(failures.is_empty(), "{failures:#?}");
    runtime.block_on(pool.close());
    runtime.block_on(db.drop());
    assert!(host.take_calls().is_empty());
}

fn part(i: usize) -> Value {
    json!({"type":"assistant","uuid":format!("part-{i}"),"sessionId":"parent",
        "timestamp":chrono::Utc::now(),"apiBlockIndex":i,"message":{"id":"reply","role":"assistant",
        "stop_reason":null,"content":[{"type":"text","text":format!("part {i}")}]}})
}

pub(in crate::services::discord) async fn record_reply(
    shared: &Arc<SharedData>,
    case: &Case,
    dir: &Path,
    record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
    count: usize,
) {
    let location = record.location.as_ref().unwrap();
    let target = json!({"host":location.host, "owner":record.owner.logical_key,
            "root":location.socket_addr, "execution_nonce":record.execution_nonce});

    let channel = case.channel.get();
    let (dev, ino) =
        crate::services::tui_o::shadow::capture::file_identity(&case.path.metadata().unwrap());
    let source = crate::domain::human_input::native_source::Source {
        target,
        provider: case.provider.as_str().into(),
        session_id: "parent".into(),
        transcript: case.path.clone(),
        file: [dev, ino],
        offset: 0,
        binding_watermark: None,
    };
    let (id, key) = reserve_receipt(shared, channel, channel + 1, &source, "go", true).await;
    r3_keyed(shared, channel, &id, &key).await;
    let owner = active_owner(shared, channel).await;
    let f = receipt_fixture(&owner, &id, &dir.join("frames.json")).await;
    let nonce = &f.ticket.owning_episode.as_ref().unwrap().turn_nonce;
    sqlx::query(
        "UPDATE sessions SET status='turn_active', active_turn_nonce=$2 WHERE channel_id=$1",
    )
    .bind(channel.to_string())
    .bind(nonce)
    .execute(shared.pg_pool.as_ref().unwrap())
    .await
    .unwrap();
    if case.provider == Codex {
        for row in codex_input("turn-a", "go") {
            case.append_claude_row(row);
        }
    }
    for i in 0..count {
        if case.provider == Claude {
            case.append_claude_row(part(i));
        } else {
            for row in codex_reply("turn-a", &format!("part {i}"), "commentary") {
                case.append_claude_row(row);
            }
        }
    }
    let mut capture = SupplyCapture::new(&f, &dir.join("writer"), true);
    native_poll(&mut capture, shared).await;
    assert!(
        !owned_receipts(&owner, &id).await.is_empty(),
        "{:?} user receipt",
        case.provider
    );
}

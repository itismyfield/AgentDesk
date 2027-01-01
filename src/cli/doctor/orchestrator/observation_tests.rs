use super::report_assembly::build_report;
use super::*;
use crate::services::chat::status::HealthRegistry;
use CheckStatus::{Fail, Warn};
use stale_mailbox_repair::apply_stale_mailbox_fixes_with_post;

pub(super) fn fixture() -> Value {
    json!({"status":"healthy", "degraded_reasons":[], "global_active":0,
        "providers":[{"name":"discord", "connected":true}], "mailboxes":[{
        "channel_id":42, "has_cancel_token":true, "queue_depth":0,
        "watcher_attached":false,
        "provider":"claude", "active_user_message_id":43, "recovery_started":false,
        "queue_holds_input":false, "relay_health":{"active_turn":"foreground","delivery_active":false},
        "execution":{"state":"ended","nonce":"n1","revision":"3/7","token_generation":"boot/8"},
        "session_record_present":false, "session_status":null}]})
}

fn expected_repair() -> Value {
    json!({"channel_id":42, "provider":"claude", "expected_has_cancel_token":true,
        "expected_active_user_message_id":43,
        "expected_execution":{"state":"ended","nonce":"n1","revision":"3/7","token_generation":"boot/8"}})
}

fn snapshot(body: Value) -> HealthSnapshot {
    HealthSnapshot {
        base: "injected".into(),
        body: Some(body),
        error: None,
        failure: None,
    }
}

fn replace(body: &mut Value, key: &str, value: Option<Value>) {
    let object = body.as_object_mut().unwrap();
    if let Some(value) = value {
        object.insert(key.into(), value);
    } else {
        object.remove(key);
    }
}

fn unavailable_cases() -> Vec<(Value, String)> {
    let mut cases = Vec::new();
    for key in [
        "has_cancel_token",
        "watcher_attached",
        "execution",
        "queue_depth",
        "channel_id",
    ] {
        for (cancel, queue, record) in [(true, 0, false), (false, 0, true), (true, 3, false)] {
            for value in [None, Some(Value::Null), Some(json!("wrong"))] {
                let mut body = fixture();
                for (key, value) in [
                    ("has_cancel_token", json!(cancel)),
                    ("queue_depth", json!(queue)),
                    ("session_record_present", json!(record)),
                    ("session_status", json!("working")),
                ] {
                    body["mailboxes"][0][key] = value;
                }
                let code = match value.as_ref() {
                    None => "missing",
                    Some(Value::Null) => "null",
                    _ => "wrong_type",
                };
                replace(&mut body["mailboxes"][0], key, value);
                cases.push((body, format!("{key}/{code}")));
            }
        }
    }
    for (key, value) in [
        ("queue_depth", json!(-1)),
        ("queue_depth", json!(0.5)),
        ("channel_id", json!(0)),
    ] {
        let mut body = fixture();
        body["mailboxes"][0][key] = value;
        cases.push((body, key.into()));
    }
    for key in ["session_record_present", "session_status"] {
        let mut body = fixture();
        body["mailboxes"][0]["has_cancel_token"] = json!(false);
        body["mailboxes"][0]["session_record_present"] = json!(true);
        body["mailboxes"][0].as_object_mut().unwrap().remove(key);
        cases.push((body, key.into()));
    }
    let mut body = fixture();
    body["mailboxes"][0]["execution"] = json!({"state":"unconfirmed"});
    cases.push((body, "execution/unconfirmed".into()));
    cases
}

#[test]
fn disk_usage_excludes_only_root_workspaces_and_worktrees() {
    use std::fs;
    let temp = crate::config::TestRuntimeRootGuard::new();
    for (dir, size) in [
        ("runtime", 1),
        ("runtime/a/b", 3),
        ("runtime/worktrees", 5),
        ("workspaces", 7),
        ("worktrees", 11),
    ] {
        let path = temp.path().join(dir);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("data"), vec![0; size]).unwrap();
    }

    let evidence = check_disk_usage().evidence.unwrap();
    assert_eq!(evidence["total_bytes"], 9);
    assert_eq!(
        evidence["excluded_root_children"],
        json!(["workspaces", "worktrees"])
    );
    let children = evidence["top_children"].as_array().unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0]["name"], "runtime");
}

#[test]
fn server_check_classifies_failure_by_status_not_error_text() {
    for (failure, detail, expected) in [
        (
            Some(HealthFailure::Status(401)),
            "Request failed (401)",
            "unauthorized",
        ),
        (
            Some(HealthFailure::Status(403)),
            "Request failed (403)",
            "unauthorized",
        ),
        (None, "transport detail (401) --allow-remote", "unreachable"),
        (
            Some(HealthFailure::RemoteBlocked),
            "non-loopback URL",
            "blocked_remote_token",
        ),
    ] {
        let check = runtime_checks::check_server_running(&HealthSnapshot {
            base: "http://127.0.0.1:1234".into(),
            body: None,
            error: Some(detail.into()),
            failure,
        });
        assert!(check.detail.starts_with(expected), "{}", check.detail);
    }
}

#[test]
fn observations_gate_stale_mailbox_posts() {
    let mut cases: Vec<_> = unavailable_cases()
        .into_iter()
        .map(|(body, field)| (body, 0, field))
        .collect();
    for reasons in [
        None,
        Some(Value::Null),
        Some(json!(["db_unavailable", null])),
        Some(json!({})),
    ] {
        let mut body = fixture();
        replace(&mut body, "degraded_reasons", reasons);
        cases.push((body, 0, "degraded_reasons".into()));
    }
    let mut live = fixture();
    live["mailboxes"][0]["execution"] = json!({"state":"alive"});
    cases.push((live, 0, "live".into()));
    cases.push((fixture(), 1, String::new()));
    let mut text_ids = fixture();
    text_ids["mailboxes"][0]["channel_id"] = json!("42");
    text_ids["mailboxes"][0]["active_user_message_id"] = json!("43");
    cases.push((text_ids, 1, String::new()));
    for key in ["recovery_started", "queue_holds_input"] {
        let mut held = fixture();
        held["mailboxes"][0][key] = json!(true);
        cases.push((held, 0, String::new()));
    }
    let mut background = fixture();
    background["mailboxes"][0]["relay_health"]["active_turn"] = json!("explicit_background");
    cases.push((background, 0, String::new()));
    let mut queued = fixture();
    queued["mailboxes"][0]["queue_depth"] = json!(3);
    queued["degraded_reasons"] = json!(["future_reason"]);
    cases.push((queued, 0, String::new()));
    let mut stale = fixture();
    stale["mailboxes"][0]["has_cancel_token"] = json!(false);
    cases.push((stale, 0, String::new()));
    for value in [None, Some(Value::Null), Some(json!({})), Some(json!([]))] {
        let mut body = fixture();
        replace(&mut body, "mailboxes", value);
        cases.push((body, 0, String::new()));
    }
    for context in [
        RunContext::ManualCli,
        RunContext::StartupOnce,
        RunContext::RestartFollowup,
    ] {
        let options = repair_response_options(context);
        for (body, count, field) in &cases {
            let mut requests = Vec::new();
            let actions = apply_stale_mailbox_fixes_with_post(
                &snapshot(body.clone()),
                &options,
                |path, request| {
                    requests.push((path.to_string(), request));
                    Ok(json!({"status":"applied"}))
                },
            );
            assert_eq!(requests.len(), *count, "{context:?} {body}");
            if *count == 1 {
                assert_eq!(
                    requests[0],
                    ("/api/doctor/stale-mailbox/repair".into(), expected_repair())
                );
            }
            if field == "live" {
                assert!(actions.is_empty(), "{context:?} {body}");
            } else if !field.is_empty() {
                let action = actions
                    .iter()
                    .find(|action| action.safety_gate == "measurement_unavailable")
                    .expect(field);
                assert!(action.skipped && !action.requires_explicit_consent);
                assert_eq!(action.fix_safety, FixSafety::NotFixable);
                assert!(action.skipped_reason.as_deref().unwrap().contains(field));
            }
        }
        assert!(
            apply_stale_mailbox_fixes_with_post(
                &HealthSnapshot {
                    base: "injected".into(),
                    body: None,
                    error: Some("offline".into()),
                    failure: None,
                },
                &options,
                |_, _| panic!("unavailable snapshot must not POST")
            )
            .is_empty()
        );
    }
}

fn repair_response_options(run_context: RunContext) -> DoctorOptions {
    DoctorOptions {
        fix: true,
        json: true,
        allow_restart: true,
        allow_remote: false,
        profile: None,
        run_context,
        artifact_path: None,
    }
}

fn repair_response_report(response: Value, run_context: RunContext) -> DoctorReport {
    let options = repair_response_options(run_context);
    let mut calls = 0;
    let actions =
        apply_stale_mailbox_fixes_with_post(&snapshot(fixture()), &options, |path, request| {
            calls += 1;
            assert_eq!(path, "/api/doctor/stale-mailbox/repair");
            assert_eq!(request, expected_repair());
            Ok(response.clone())
        });
    assert_eq!(calls, 1, "exactly one initial POST, no retry");
    assert_eq!(actions.len(), 1);
    build_report(&options, &[], &actions)
}

#[test]
fn repair_responses_preserve_unmeasured_results() {
    for context in [
        RunContext::ManualCli,
        RunContext::StartupOnce,
        RunContext::RestartFollowup,
    ] {
        for (field, gate) in [
            ("fix_safety", "safety_classification_unavailable"),
            ("status", "repair_status_unavailable"),
        ] {
            for value in [
                None,
                Some(Value::Null),
                Some(json!(7)),
                Some(json!("unknown")),
            ] {
                let mut response = json!({"status":"applied", "fix_safety":"safe_local_repair", "safety_gate":"no_live_work_evidence"});
                replace(&mut response, field, value);
                let report = repair_response_report(response.clone(), context);
                let action = &report.fixes[0];
                assert!(
                    !report.ok && !report.fix_applied && !action.ok,
                    "{response}"
                );
                assert_eq!(action.fix_safety, FixSafety::NotFixable);
                assert_eq!(action.safety_gate, gate);
                assert_eq!(action.evidence.as_ref().unwrap()["repair"], response);
                assert_eq!(report.summary.failed, 1);
            }
        }
    }
}

#[test]
fn repair_responses_preserve_measured_safety_and_gates() {
    for (wire, expected) in [
        ("safe_local_repair", FixSafety::SafeLocalRepair),
        ("safe_idle_tmux_repair", FixSafety::SafeIdleTmuxRepair),
        (
            "explicit_restart_required",
            FixSafety::ExplicitRestartRequired,
        ),
        (
            "explicit_db_repair_required",
            FixSafety::ExplicitDbRepairRequired,
        ),
        ("read_only", FixSafety::ReadOnly),
        ("not_fixable", FixSafety::NotFixable),
    ] {
        for status in ["applied", "partial_repair", "skipped"] {
            let gate = if wire == "safe_idle_tmux_repair" {
                "tmux_ready_for_input_no_unsent_output"
            } else {
                "no_live_work_evidence"
            };
            let response = json!({"status":status, "fix_safety":wire, "safety_gate":gate,
                "skipped_reason":"server protected the request"});
            let report = repair_response_report(response.clone(), RunContext::ManualCli);
            let action = &report.fixes[0];
            assert_eq!(action.status, status);
            assert_eq!(action.ok, status != "partial_repair");
            assert_eq!(report.fix_applied, status == "applied");
            assert_eq!(report.summary.failed, 0);
            assert_eq!(action.evidence.as_ref().unwrap()["repair"], response);
            assert!(action.detail.contains(wire) && action.detail.contains(gate));
            if status == "partial_repair" {
                assert_eq!(action.fix_safety, FixSafety::ExplicitRestartRequired);
                assert_eq!(action.safety_gate, "partial_repair_requires_operator");
                assert!(action.requires_explicit_consent);
                assert!(action.detail.contains("operator follow-up required"));
            } else {
                assert_eq!(action.fix_safety, expected);
                assert_eq!(action.safety_gate, gate);
                assert_eq!(serde_json::to_value(action).unwrap()["fix_safety"], wire);
            }
        }
    }
    let report = repair_response_report(
        json!({"status":"applied", "fix_safety":"safe_idle_tmux_repair"}),
        RunContext::ManualCli,
    );
    assert_eq!(report.fixes[0].safety_gate, "repair_gate_unavailable");
    for error in ["HTTP 404: mailbox_not_found", "HTTP 409: queue_not_empty"] {
        let options = repair_response_options(RunContext::ManualCli);
        let mut calls = 0;
        let actions =
            apply_stale_mailbox_fixes_with_post(&snapshot(fixture()), &options, |_, _| {
                calls += 1;
                Err(error.into())
            });
        assert_eq!(calls, 1);
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].status, "failed");
        assert_eq!(actions[0].safety_gate, "protected_repair_failed");
        assert!(actions[0].detail.contains(error));
    }
}

#[test]
fn reason_aggregation_and_human_checks_preserve_safety_restrictions() {
    let ordered = [
        FixSafety::ReadOnly,
        FixSafety::SafeLocalRepair,
        FixSafety::SafeIdleTmuxRepair,
        FixSafety::ExplicitRestartRequired,
        FixSafety::ExplicitDbRepairRequired,
        FixSafety::NotFixable,
    ];
    for (i, &left) in ordered.iter().enumerate() {
        for (j, &right) in ordered.iter().enumerate() {
            let reasons = [left, right].map(|fix_safety| health::ClassifiedReason {
                fix_safety,
                ..health::classify_degraded_reason("future_reason")
            });
            assert_eq!(
                highest_reason_fix_safety(&reasons),
                ordered[i.max(j)],
                "{left:?} {right:?}"
            );
        }
    }
    assert_eq!(highest_reason_fix_safety(&[]), FixSafety::ReadOnly);
    let check = CheckTemplate::new("idle", CheckGroup::ProviderRuntime, "Idle repair")
        .warn("idle tmux repair", "inspect the response")
        .with_fix_safety(FixSafety::SafeIdleTmuxRepair);
    let report = build_report(
        &repair_response_options(RunContext::ManualCli),
        &[check],
        &[],
    );
    assert_eq!(report.checks[0].fix_safety, FixSafety::SafeIdleTmuxRepair);
    assert_eq!(
        serde_json::to_value(&report.checks[0]).unwrap()["fix_safety"],
        "safe_idle_tmux_repair"
    );
}

async fn health_detail(registry: std::sync::Arc<HealthRegistry>, pool: &sqlx::PgPool) -> Value {
    let request = axum::http::Request::get("/health/detail")
        .body(axum::body::Body::empty())
        .unwrap();
    doctor_api(registry, pool, request).await.1
}

async fn doctor_api(
    registry: std::sync::Arc<HealthRegistry>,
    pool: &sqlx::PgPool,
    mut request: axum::http::Request<axum::body::Body>,
) -> (axum::http::StatusCode, Value) {
    use tower::ServiceExt;
    let tx = crate::eventbus::new_broadcast();
    let app = crate::server::routes::api_router_with_pg(
        crate::config::Config::default(),
        tx.clone(),
        crate::eventbus::spawn_batch_flusher(tx),
        Some(registry),
        Some(pool.clone()),
    );
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        "127.0.0.1:8791".parse::<std::net::SocketAddr>().unwrap(),
    ));
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn outcomes(checks: &[Check]) -> Vec<(CheckStatus, &'static str)> {
    checks
        .iter()
        .map(|check| (check.status, check.id))
        .collect()
}

fn manual_repairs(body: Value) -> (usize, Vec<FixAction>) {
    let mut posts = 0;
    let actions = apply_stale_mailbox_fixes_with_post(
        &snapshot(body),
        &repair_response_options(RunContext::ManualCli),
        |_, _| {
            posts += 1;
            Ok(json!({"status": "applied"}))
        },
    );
    (posts, actions)
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_accepts_live_direct_turn_without_a_core_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::services::chat::{self, host_teardown_gate::test_support::busy_turn};
    use std::sync::Arc;

    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let channel = 93_070_001u64;
    let owner = test_support::owner(&channel.to_string());
    let _hosts = crate::config::session_hosts::force_for_test(Some(&owner.owner_node), &[]);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut record = test_support::record(&owner, "direct", HostedState::Bound);
    record.direct = true;
    record.location = None;
    record.source_ref.initial_source = Some("stream".into());
    record.expected.as_mut().unwrap().root =
        crate::services::session_host::test_support::current_process_stamp();
    test_support::insert_session(&pool, &record).await;
    let mut shared =
        chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    Arc::get_mut(&mut shared)
        .unwrap()
        .set_token_hash_for_test(&owner.discord_token_hash);
    let registry = Arc::new(chat::outbound::registry::new_registry());
    registry
        .register(owner.provider.clone(), shared.clone())
        .await;
    busy_turn(&shared, channel.into(), &owner.logical_key).await;
    let body = health_detail(registry, &pool).await;
    assert_eq!(
        body["mailboxes"][0]["execution"]["state"], "alive",
        "{body}"
    );
    assert!(
        check_mailbox_consistency(&snapshot(body.clone())).is_empty(),
        "{body}"
    );
    assert_eq!(manual_repairs(body).0, 0);

    let slow =
        crate::db::pg_wire_proxy::PgWireProxy::start(&db.database_url, std::time::Duration::ZERO)
            .await;
    slow.stall("AS revision");
    let mut other =
        chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(slow.pool(8)));
    Arc::get_mut(&mut other)
        .unwrap()
        .set_token_hash_for_test(&owner.discord_token_hash);
    let both = Arc::new(chat::outbound::registry::new_registry());
    both.register("codex".into(), other.clone()).await;
    both.register(owner.provider.clone(), shared).await;
    busy_turn(&other, (channel + 1).into(), "other").await;
    let body = health_detail(both, &pool).await;
    slow.release();
    let live = body["mailboxes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["channel_id"] == channel.to_string())
        .unwrap();
    assert_eq!(live["execution"]["state"], "alive", "{body}");
    assert_eq!(
        outcomes(&check_mailbox_consistency(&snapshot(body.clone()))),
        [(Warn, "mailbox_observation_unavailable")],
        "{body}"
    );
    assert_eq!(manual_repairs(body).0, 0);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_reports_and_targets_only_ended_mailboxes_pg() {
    use crate::services::chat::{self, host_teardown_gate::test_support::busy_turn};
    use crate::services::provider::cancel_token_claude_interrupt::HostedTurnStart;
    use crate::services::session_host::{
        HostKind,
        hosted_turn_launch::tests::{NODE, Rig},
        registry::execution_ended,
    };
    use std::sync::Arc;

    let token_channel = 1_000_000_000_000_009_307u64;
    let thread = token_channel + 2;
    let mut reports = Vec::new();
    let mut posts = Vec::new();
    for (kind, channel, parent) in [
        (HostKind::HerdrCore, token_channel, None),
        (HostKind::Rex, thread, Some(token_channel)),
    ] {
        let rig = Rig::open(kind, ProviderKind::Claude, channel, parent).await;
        let _node = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_INSTANCE_ID",
            NODE.as_ref(),
        );
        rig.answers();
        rig.turn().unwrap();
        let record = rig.record();
        let proxy = crate::db::pg_wire_proxy::PgWireProxy::with_options(
            (*rig.pool.connect_options()).clone(),
            std::time::Duration::ZERO,
        )
        .await;
        let mut shared =
            chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(proxy.pool(8)));
        Arc::get_mut(&mut shared)
            .unwrap()
            .set_token_hash_for_test(&record.owner.discord_token_hash);
        let registry = Arc::new(chat::outbound::registry::new_registry());
        registry.register("claude".into(), shared.clone()).await;
        let mailbox = shared.mailbox(channel.into());
        let record_working = async |parent: u64| {
            let hook = json!({
                "session_key": rig.session_key(), "status": "working",
                "channel_id": channel.to_string(), "thread_channel_id": channel.to_string(),
                "parent_channel_id": parent.to_string(), "provider": "claude"
            });
            let request = axum::http::Request::post("/dispatched-sessions/webhook")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(hook.to_string()))
                .unwrap();
            let (status, body) = doctor_api(registry.clone(), &rig.pool, request).await;
            assert!(status.is_success(), "{status} {body}");
        };
        let bind_turn = |token: &crate::services::provider::CancelToken| {
            let state = token.prepare_hosted_interrupt(rig.provider.clone(), &record.owner);
            assert!(state.record_turn_start(HostedTurnStart::at_end_of(
                &record.execution_nonce,
                &std::path::Path::new(&record.owner.runtime_root).join("session"),
                None,
            )));
        };
        if let Some(parent) = parent {
            chat::session_runtime::remember_thread_parent_for_tests(channel.into(), parent.into());
            record_working(parent).await;
        } else {
            let token = busy_turn(&shared, channel.into(), &record.owner.logical_key).await;
            bind_turn(&token);
        }

        let live = health_detail(registry.clone(), &rig.pool).await;
        assert!(
            mailbox::classify_mailbox_findings(&live).is_empty(),
            "{live}"
        );
        assert_eq!(live["mailboxes"][0]["execution"]["state"], "alive");
        assert_eq!(manual_repairs(live).0, 0);
        rig.core(kind).reachable(false);
        let unknown = health_detail(registry.clone(), &rig.pool).await;
        rig.core(kind).reachable(true);
        assert_eq!(
            unknown["mailboxes"][0]["execution"]["state"], "unconfirmed",
            "{unknown}"
        );
        assert_eq!(
            outcomes(&check_mailbox_consistency(&snapshot(unknown.clone()))),
            [(Warn, "mailbox_observation_unavailable")],
            "{unknown}"
        );
        assert_eq!(manual_repairs(unknown).0, 0);
        rig.core(kind).world().sessions[0].end(Some(0));
        assert_eq!(execution_ended(&record).await.unwrap(), Some(true));
        let body = health_detail(registry.clone(), &rig.pool).await;
        let row = &body["mailboxes"][0];
        assert_eq!(row["channel_id"], channel.to_string(), "{body}");
        assert_eq!(row["has_cancel_token"], parent.is_none(), "{row}");
        assert_eq!(row["queue_depth"], 0);
        if parent.is_some() {
            assert_eq!(row["session_status"], "turn_active", "{row}");
        }
        for finding in mailbox::classify_mailbox_findings(&body) {
            reports.push((
                finding.id,
                finding.evidence["mailbox"]["channel_id"].clone(),
            ));
        }
        let repair = |body| {
            let mut requests = Vec::new();
            apply_stale_mailbox_fixes_with_post(
                &snapshot(body),
                &repair_response_options(RunContext::ManualCli),
                |path, request| {
                    assert_eq!(path, "/api/doctor/stale-mailbox/repair");
                    requests.push(request);
                    Ok(json!({"status":"applied"}))
                },
            );
            assert_eq!(requests.len(), 1);
            requests.pop().unwrap()
        };
        let post = async |request: &Value| {
            let request = axum::http::Request::post("/doctor/stale-mailbox/repair")
                .body(axum::body::Body::from(request.to_string()))
                .unwrap();
            doctor_api(registry.clone(), &rig.pool, request).await
        };
        let mut request = repair(body);
        posts.push((
            request["channel_id"].clone(),
            request["expected_has_cancel_token"].clone(),
        ));
        let mut stale = request.clone();
        stale["expected_execution"]["nonce"] = json!("different");
        assert_eq!(post(&stale).await.0, axum::http::StatusCode::CONFLICT);
        if let Some(parent) = parent {
            record_working(parent).await;
            assert_eq!(post(&request).await.0, axum::http::StatusCode::CONFLICT);
        } else {
            let mut other_message = request.clone();
            other_message["expected_active_user_message_id"] = json!(channel + 5);
            assert_eq!(
                post(&other_message).await.0,
                axum::http::StatusCode::CONFLICT
            );
            let old = mailbox.snapshot().await.cancel_token.unwrap();
            mailbox
                .finish_turn_if_token(Some(old), shared.queue_persistence_context(&rig.provider))
                .await;
            let replacement = busy_turn(&shared, channel.into(), &record.owner.logical_key).await;
            replacement.prepare_hosted_interrupt(rig.provider.clone(), &record.owner);
            let starting = health_detail(registry.clone(), &rig.pool).await;
            assert_eq!(
                outcomes(&check_mailbox_consistency(&snapshot(starting.clone()))),
                [(Warn, "mailbox_observation_unavailable")],
                "{starting}"
            );
            assert_eq!(manual_repairs(starting).0, 0);
            bind_turn(&replacement);
            assert_eq!(post(&request).await.0, axum::http::StatusCode::CONFLICT);
            assert!(Arc::ptr_eq(
                &replacement,
                &mailbox.snapshot().await.cancel_token.unwrap()
            ));
        }
        request = repair(health_detail(registry.clone(), &rig.pool).await);
        let (status, result) = post(&request).await;
        assert!(status.is_success(), "{status} {result}");
        assert_eq!(result["status"], "applied", "{result}");
        assert_eq!(result["applied"], true, "{result}");
        assert!(mailbox.snapshot().await.cancel_token.is_none());
        if parent.is_some() {
            assert_eq!(result["post_repair_session"]["status"], "disconnected");
        }
        let after = health_detail(registry.clone(), &rig.pool).await;
        assert!(
            mailbox::classify_mailbox_findings(&after).is_empty(),
            "{after}"
        );
        assert_eq!(manual_repairs(after).0, 0);
        if parent.is_none() {
            use crate::services::turn_orchestrator::test_support::queue_item;
            let interrupted = busy_turn(&shared, channel.into(), &record.owner.logical_key).await;
            bind_turn(&interrupted);
            let request = repair(health_detail(registry.clone(), &rig.pool).await);
            proxy.interrupt_next_commit();
            let (status, partial) = post(&request).await;
            assert!(status.is_success(), "{status} {partial}");
            assert_eq!(partial["status"], "partial_repair", "{partial}");
            assert_eq!(partial["applied"], true);
            assert_eq!(partial["skipped"], false);
            assert_eq!(partial["post_repair_mailbox"]["has_cancel_token"], false);
            assert!(partial["session_disconnect_error"].is_string());
            let token = busy_turn(&shared, channel.into(), &record.owner.logical_key).await;
            bind_turn(&token);
            let stale = repair(health_detail(registry.clone(), &rig.pool).await);
            let ctx = shared.queue_persistence_context(&rig.provider);
            mailbox
                .v2_ensure_channel(&ctx, channel.into())
                .await
                .unwrap();
            mailbox
                .v2_admit_ticket(queue_item(channel, 9109, 7, 1, "waiting"), "later".into())
                .await
                .unwrap();
            assert_eq!(post(&stale).await.0, axum::http::StatusCode::CONFLICT);
            let now = mailbox.snapshot().await;
            assert!(now.holds_input());
            assert!(Arc::ptr_eq(&token, &now.cancel_token.unwrap()));
        }
        drop(mailbox);
    }
    assert_eq!(
        reports,
        [
            (
                "mailbox_busy_without_active_turn",
                json!(token_channel.to_string())
            ),
            (
                "tmux_missing_with_session_record",
                json!(thread.to_string())
            ),
        ]
    );
    assert_eq!(
        posts,
        [
            (json!(token_channel), json!(true)),
            (json!(thread), json!(false))
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn doctor_session_lookup_timeout_never_posts_repair() {
    use crate::db::pg_wire_proxy::PgWireProxy;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let seed = db.connect_and_migrate().await;
    let proxy = PgWireProxy::start(&db.database_url, std::time::Duration::ZERO).await;
    let pool = proxy.pool(8);
    proxy.stall("DISTINCT ON (thread_channel_id)");
    let registry = std::sync::Arc::new(crate::services::chat::outbound::registry::new_registry());
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    registry
        .register("claude".to_string(), shared.clone())
        .await;
    let channel = 6_871_300_001u64;
    crate::services::chat::host_teardown_gate::test_support::nameless_turn(
        &shared,
        crate::domain::ids::ChannelId::new(channel),
    )
    .await;
    let body = health_detail(registry, &pool).await;
    let row = body["mailboxes"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["channel_id"] == channel.to_string())
        })
        .unwrap_or_else(|| panic!("the busy mailbox is listed: {body}"));
    assert_eq!(row["has_cancel_token"], true, "{row}");
    assert_eq!(
        row["session_lookup_error"]["safety_gate"], "measurement_unavailable",
        "{row}"
    );

    let findings = crate::cli::doctor::mailbox::classify_mailbox_findings(&body);
    assert!(
        findings
            .iter()
            .any(|f| f.id == "mailbox_measurement_unavailable")
            && findings.iter().all(|f| f.request.is_none()),
        "{findings:?}"
    );
    let checks = outcomes(&check_mailbox_consistency(&snapshot(body.clone())));
    assert!(
        checks.contains(&(Fail, "mailbox_measurement_unavailable")),
        "{checks:?}"
    );
    let (posts, actions) = manual_repairs(body);
    assert_eq!(
        posts, 0,
        "a session lookup cut by the deadline must not lead to a POST"
    );
    assert!(
        actions
            .iter()
            .any(|action| action.safety_gate == "measurement_unavailable")
    );

    proxy.release();
    pool.close().await;
    seed.close().await;
    drop(proxy);
    db.drop().await;
}

#[test]
fn unanswered_snapshot_read_withholds_only_the_active_count() {
    let failure = |provider: &str, read: &str| {
        Some(
            json!([{"provider": provider, "channel_id": 43, "read": read,
            "observation_failure": "unreachable"}]),
        )
    };
    let row_failure = (Fail, "mailbox_busy_without_active_turn");
    let excess = (Fail, "global_active_without_active_turn");
    let withheld = (Warn, "mailbox_observation_unavailable");
    let options = repair_response_options(RunContext::ManualCli);
    let cases = [
        (failure("discord", "snapshot"), Some(false), None, true),
        (failure("discord", "snapshot"), None, None, true),
        (None, Some(false), None, true),
        (Some(json!({})), None, None, true),
        (failure("codex", "snapshot"), Some(true), Some(true), true),
        (None, Some(true), Some(false), true),
        (failure("discord", "reconfirm"), Some(true), None, false),
        (
            failure("codex", "thread_proof"),
            Some(true),
            Some(true),
            false,
        ),
        (None, Some(true), Some(true), false),
        (None, None, None, false),
    ];
    for global in [1, 2, 50] {
        for row_fails in [true, false] {
            for (failures, complete, other, incomplete) in cases.clone() {
                let mut body = fixture();
                body["global_active"] = json!(global);
                if !row_fails {
                    body["mailboxes"][0]["execution"] = json!({"state":"alive"});
                    body["mailboxes"][0]["watcher_attached"] = json!(true);
                }
                replace(&mut body, "mailbox_observation_failures", failures);
                replace(
                    &mut body["providers"][0],
                    "runtime_state_complete",
                    complete.map(Value::from),
                );
                if let Some(other) = other {
                    let codex = json!({"name": "codex", "connected": true,
                        "runtime_state_complete": other});
                    body["providers"].as_array_mut().unwrap().push(codex);
                }
                let mut expected: Vec<_> = row_fails.then_some(row_failure).into_iter().collect();
                if incomplete {
                    expected.push(withheld);
                } else if global > 1 {
                    expected.push(excess);
                }
                let checks = check_mailbox_consistency(&snapshot(body.clone()));
                assert_eq!(outcomes(&checks), expected, "{body}");
                let mut posted = Vec::new();
                let actions = apply_stale_mailbox_fixes_with_post(
                    &snapshot(body.clone()),
                    &options,
                    |_, request| {
                        posted.push(request["channel_id"].clone());
                        Ok(json!({"status": "applied"}))
                    },
                );
                let own_repair: Vec<_> = row_fails.then_some(json!(42)).into_iter().collect();
                assert_eq!(
                    posted, own_repair,
                    "only the row's own repair posts: {body}"
                );
                let report =
                    serde_json::to_value(build_report(&options, &checks, &actions)).unwrap();
                let warned: Vec<_> = report["checks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|check| check["id"] == withheld.1)
                    .map(|check| (check["status"].clone(), check["fix_safety"].clone()))
                    .collect();
                let expected_warned: Vec<_> = incomplete
                    .then(|| (json!("warn"), json!("not_fixable")))
                    .into_iter()
                    .collect();
                assert_eq!(warned, expected_warned, "{report}");
                let fails = row_fails || (!incomplete && global > 1);
                assert_eq!(report["ok"], !fails, "{report}");
                assert_eq!(
                    report["summary"]["warned"],
                    usize::from(incomplete),
                    "{report}"
                );
            }
        }
    }
}

#[test]
fn session_lookup_not_started_is_a_warning_without_repair() {
    let lookup_error = |cause: Option<&str>| {
        let mut error = json!({"safety_gate": "measurement_unavailable",
            "fix_safety": "not_fixable", "message": "health deadline elapsed"});
        if let Some(cause) = cause {
            error["cause"] = json!(cause);
        }
        error
    };
    let unavailable = (Fail, "mailbox_measurement_unavailable");
    for (error, expected, expected_posts) in [
        (None, (Fail, "mailbox_busy_without_active_turn"), 1),
        (
            Some(lookup_error(Some("not_started"))),
            (Warn, "mailbox_session_lookup_not_started"),
            0,
        ),
        (Some(lookup_error(None)), unavailable, 0),
        (Some(lookup_error(Some("future_cause"))), unavailable, 0),
        (
            Some(json!("query channel sessions: pool timed out")),
            unavailable,
            0,
        ),
    ] {
        let mut body = fixture();
        if let Some(error) = error {
            body["mailboxes"][0]["session_lookup_error"] = error;
        }
        let checks = check_mailbox_consistency(&snapshot(body.clone()));
        let actual = outcomes(&checks);
        assert_eq!(actual, vec![expected], "{body}");
        let (posts, _) = manual_repairs(body.clone());
        assert_eq!(posts, expected_posts, "{body}");
    }
}

#[test]
fn doctor_stalled_actor_leaves_answered_rows_a_warning_without_repair() {
    use crate::db::pg_wire_proxy::PgWireProxy;
    use crate::domain::ids::ChannelId;
    let main = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    let parked = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let registry = std::sync::Arc::new(crate::services::chat::outbound::registry::new_registry());
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    main.block_on(registry.register_worker("claude".to_string(), shared.clone()));
    let nameless_turn = crate::services::chat::host_teardown_gate::test_support::nameless_turn;
    parked.block_on(nameless_turn(&shared, ChannelId::new(6_871_400_001)));
    let answered = 6_871_400_002u64;
    main.block_on(async {
        nameless_turn(&shared, ChannelId::new(answered)).await;
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let seed = db.connect_and_migrate().await;
        let proxy = PgWireProxy::start(&db.database_url, std::time::Duration::ZERO).await;
        let pool = proxy.pool(8);
        let body = health_detail(registry, &pool).await;
        let row = body["mailboxes"]
            .as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|row| row["channel_id"] == answered.to_string())
            })
            .unwrap_or_else(|| panic!("the answered mailbox is listed: {body}"));
        assert_eq!(row["session_lookup_error"]["cause"], "not_started", "{row}");

        let checks = check_mailbox_consistency(&snapshot(body.clone()));
        let actual = outcomes(&checks);
        assert_eq!(
            actual,
            vec![
                (Warn, "mailbox_session_lookup_not_started"),
                (Warn, "mailbox_observation_unavailable"),
            ],
            "{body}"
        );
        let (posts, _) = manual_repairs(body);
        assert_eq!(
            posts, 0,
            "a lookup that never started must not lead to a POST"
        );

        pool.close().await;
        seed.close().await;
        drop(proxy);
        db.drop().await;
    });
}

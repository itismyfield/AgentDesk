use super::discord_checks::discord_bot_check_from_health;
use super::report_assembly::build_report;
use super::*;
use CheckStatus::{Fail, Pass, Warn};
use stale_mailbox_repair::apply_stale_mailbox_fixes_with_post;

#[test]
fn optional_connector_checks_keep_doctor_contract() {
    use super::optional_connector_checks::optional_connector_check;
    use crate::services::operator_connectors::{OptionalConnectorState, OptionalConnectorStatus};

    let prompts_setup = "Set AGENTDESK_OBSIDIAN_AGENTS_SRC to an existing directory.";
    let missing_config = optional_connector_check(OptionalConnectorStatus {
        id: "obsidian_agent_prompts",
        name: "Obsidian agent prompts",
        state: OptionalConnectorState::MissingConfig,
        optional: true,
        env_var: "AGENTDESK_OBSIDIAN_AGENTS_SRC",
        source: None,
        reason: Some("home_unavailable"),
        detail: "state=missing_config reason=home_unavailable".into(),
        setup_actions: vec![prompts_setup.into()],
        capabilities: vec!["obsidian_agent_prompts"],
    });
    let evidence = json!({
        "connector": "obsidian_agent_prompts",
        "state": "missing_config",
        "source": null,
        "reason": "home_unavailable",
        "optional": true,
        "env_var": "AGENTDESK_OBSIDIAN_AGENTS_SRC",
        "capabilities": ["obsidian_agent_prompts"],
        "setup_actions": [prompts_setup],
    });
    assert_eq!(missing_config.status, Pass);
    assert_eq!(missing_config.id, "optional_obsidian_agents");
    assert_eq!(missing_config.evidence, Some(evidence));
    assert!(missing_config.guidance.is_none());
    assert!(missing_config.next_steps.is_empty());

    let path = "/missing/obsidian-skills";
    let skills_setup = "Create the configured directory: /missing/obsidian-skills";
    let missing_path = optional_connector_check(OptionalConnectorStatus {
        id: "obsidian_skill_root",
        name: "Obsidian skill root",
        state: OptionalConnectorState::MissingPath,
        optional: true,
        env_var: "AGENTDESK_OBSIDIAN_SKILL_ROOT",
        source: Some(path.into()),
        reason: Some("missing_path"),
        detail: "state=missing_path reason=missing_path".into(),
        setup_actions: vec![skills_setup.into()],
        capabilities: vec!["obsidian_skill_root"],
    });
    let evidence = json!({
        "connector": "obsidian_skill_root",
        "state": "missing_path",
        "source": path,
        "reason": "missing_path",
        "optional": true,
        "env_var": "AGENTDESK_OBSIDIAN_SKILL_ROOT",
        "capabilities": ["obsidian_skill_root"],
        "setup_actions": [skills_setup],
    });
    let guidance = "AGENTDESK_OBSIDIAN_SKILL_ROOT is not ready (state=missing_path). Core runtime can continue, but connector-backed routines stay disabled until setup is fixed.";
    assert_eq!(missing_path.status, Warn);
    assert_eq!(missing_path.id, "optional_obsidian_skill_root");
    assert_eq!(missing_path.path.as_deref(), Some(path));
    assert_eq!(missing_path.evidence, Some(evidence));
    assert_eq!(missing_path.guidance.as_deref(), Some(guidance));
    assert_eq!(missing_path.next_steps, [skills_setup]);
}

fn fixture() -> Value {
    json!({"status":"healthy", "degraded_reasons":[], "global_active":0,
        "providers":[{"name":"discord", "connected":true}], "mailboxes":[{
        "channel_id":42, "has_cancel_token":true, "queue_depth":0,
        "watcher_attached":false, "inflight_state_present":true,
        "tmux_present":false, "process_present":false, "active_dispatch_present":false,
        "session_record_present":false, "session_status":null, "session_active_dispatch_id":null}]})
}

fn snapshot(body: Value) -> HealthSnapshot {
    HealthSnapshot {
        base: "injected".into(),
        body: Some(body),
        error: None,
    }
}

#[test]
fn provider_bindings_module_preserves_health_evidence() {
    let cfg = config::Config::default();
    let health = snapshot(json!({
        "providers": [
            {"name": "slack", "connected": false},
            {"name": "discord", "connected": true},
            {"name": "slack", "connected": false},
            {"name": "discord", "connected": false},
        ]
    }));

    let check = super::provider_bindings::check_provider_bindings(&cfg, &health);

    assert_eq!(check.id, "provider_bindings");
    assert_eq!(check.status, Warn);
    assert_eq!(check.severity, Severity::Warning);
    assert_eq!(
        check.evidence,
        Some(json!({
            "bindings": [],
            "duplicate_providers": ["discordx2", "slackx2"],
            "disconnected_providers": ["discord", "slack"],
            "missing_channels": [],
            "missing_runtime_providers": [],
            "missing_auth_hints": [],
        }))
    );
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
        "inflight_state_present",
        "tmux_present",
        "process_present",
        "active_dispatch_present",
        "queue_depth",
        "channel_id",
    ] {
        for (cancel, queue, tmux, inflight, record) in [
            (true, 0, false, true, false),
            (false, 0, false, true, false),
            (false, 0, false, false, true),
            (true, 3, true, true, false),
        ] {
            for value in [None, Some(Value::Null), Some(json!("wrong"))] {
                let mut body = fixture();
                for (key, value) in [
                    ("has_cancel_token", json!(cancel)),
                    ("queue_depth", json!(queue)),
                    ("tmux_present", json!(tmux)),
                    ("inflight_state_present", json!(inflight)),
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
    for value in [json!(-1), json!(0.5)] {
        let mut body = fixture();
        body["mailboxes"][0]["queue_depth"] = value;
        cases.push((body, "queue_depth".into()));
    }
    for (key, value) in [
        ("channel_id", json!(0)),
        ("session_active_dispatch_id", json!(false)),
    ] {
        let mut body = fixture();
        body["mailboxes"][0][key] = value;
        cases.push((body, key.into()));
    }
    for key in ["session_record_present", "session_status"] {
        let mut body = fixture();
        body["mailboxes"][0]["has_cancel_token"] = json!(false);
        body["mailboxes"][0]["inflight_state_present"] = json!(false);
        body["mailboxes"][0]["session_record_present"] = json!(true);
        body["mailboxes"][0].as_object_mut().unwrap().remove(key);
        cases.push((body, key.into()));
    }
    let mut body = fixture();
    body["mailboxes"][0]["process_present"] = json!(true);
    body["mailboxes"][0]
        .as_object_mut()
        .unwrap()
        .remove("tmux_present");
    cases.push((body, "tmux_present".into()));
    cases
}

#[test]
fn observations_preserve_unmeasured_diagnostics() {
    for (value, expected, field) in [
        (None, Fail, "degraded_reasons/missing"),
        (Some(Value::Null), Fail, "degraded_reasons/null"),
        (Some(json!(7)), Fail, "degraded_reasons/wrong_type"),
        (Some(json!({})), Fail, "degraded_reasons/wrong_type"),
        (
            Some(json!([{}])),
            Fail,
            "degraded_reasons[0]/invalid_element",
        ),
        (
            Some(json!(["db_unavailable", null])),
            Fail,
            "degraded_reasons[1]/invalid_element",
        ),
        (Some(json!([])), Pass, ""),
        (Some(json!(["future_reason"])), Warn, ""),
        (Some(json!(["db_unavailable"])), Fail, ""),
    ] {
        let mut body = fixture();
        replace(&mut body, "degraded_reasons", value);
        let check = runtime_checks::check_degraded_reasons(&snapshot(body.clone()));
        assert_eq!(check.status, expected, "{body}");
        if !field.is_empty() {
            assert_eq!(check.fix_safety, FixSafety::NotFixable);
            assert!(check.actual.as_deref().unwrap().contains(field));
            assert!(check.detail.contains("unmeasured"));
            let mut degraded = body.clone();
            degraded["status"] = json!("degraded");
            let server = runtime_checks::check_server_running(&snapshot(degraded.clone()));
            assert!(server.detail.contains("unmeasured"));
            assert!(
                server
                    .evidence
                    .as_ref()
                    .unwrap()
                    .get("degraded_reasons")
                    .is_none()
            );
            assert!(
                discord_bot_check_from_health("injected", &degraded)
                    .detail
                    .contains("unmeasured")
            );
        }
        assert_eq!(
            runtime_checks::check_server_running(&snapshot(body.clone())).status,
            Pass
        );
        assert_eq!(
            discord_bot_check_from_health("injected", &body).status,
            Pass
        );
    }
    for (body, field) in unavailable_cases() {
        let checks = check_mailbox_consistency(&snapshot(body));
        let check = checks
            .iter()
            .find(|check| check.detail.contains(&field))
            .expect(&field);
        assert_eq!(check.status, Fail);
        assert_eq!(check.fix_safety, FixSafety::NotFixable);
        assert!(
            check
                .next_steps
                .iter()
                .all(|step| !step.contains("--fix") && !step.contains("POST"))
        );
    }
    for (value, count) in [
        (None, 0),
        (Some(json!([])), 0),
        (Some(Value::Null), 1),
        (Some(json!({})), 1),
    ] {
        let mut body = fixture();
        replace(&mut body, "mailboxes", value);
        let checks = check_mailbox_consistency(&snapshot(body));
        assert_eq!(checks.len(), count);
        if count == 1 {
            assert_eq!(checks[0].status, Warn);
            assert_eq!(checks[0].fix_safety, FixSafety::NotFixable);
        }
    }
    for value in [None, Some(Value::Null), Some(json!(-1))] {
        let mut body = fixture();
        replace(&mut body, "global_active", value);
        assert!(
            check_mailbox_consistency(&snapshot(body))
                .iter()
                .any(|check| check.detail.contains("global_active")
                    && check.fix_safety == FixSafety::NotFixable)
        );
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
        if let Some(reasons) = reasons {
            body["degraded_reasons"] = reasons;
        } else {
            body.as_object_mut().unwrap().remove("degraded_reasons");
        }
        cases.push((body, 0, "degraded_reasons".into()));
    }
    for key in [
        "tmux_present",
        "process_present",
        "active_dispatch_present",
        "session_active_dispatch_id",
    ] {
        let mut body = fixture();
        body["mailboxes"][0][key] = if key == "session_active_dispatch_id" {
            json!("dispatch")
        } else {
            json!(true)
        };
        cases.push((body, 0, "live".into()));
    }
    for value in [None, Some(Value::Null), Some(json!(""))] {
        let mut body = fixture();
        replace(
            &mut body["mailboxes"][0],
            "session_active_dispatch_id",
            value,
        );
        cases.push((body, 1, String::new()));
    }
    let mut queued = fixture();
    queued["mailboxes"][0]["queue_depth"] = json!(3);
    queued["degraded_reasons"] = json!(["future_reason"]);
    cases.push((queued, 1, String::new()));
    let mut stale = fixture();
    stale["mailboxes"][0]["has_cancel_token"] = json!(false);
    cases.push((stale, 1, String::new()));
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
        let options = DoctorOptions {
            fix: true,
            json: true,
            allow_restart: true,
            repair_sqlite_cache: true,
            allow_remote: false,
            profile: None,
            run_context: context,
            artifact_path: None,
        };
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
                    (
                        "/api/doctor/stale-mailbox/repair".into(),
                        json!({"channel_id":42, "expected_has_cancel_token":body["mailboxes"][0]["has_cancel_token"]})
                    )
                );
            }
            if field == "live" {
                if context == RunContext::StartupOnce {
                    assert!(actions.is_empty());
                } else {
                    assert_eq!(
                        actions[0].skipped_reason.as_deref(),
                        Some("live tmux/process/dispatch evidence present")
                    );
                }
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
                    error: Some("offline".into())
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
        repair_sqlite_cache: true,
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
            assert_eq!(
                request,
                json!({"channel_id":42, "expected_has_cancel_token":true})
            );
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
        for status in ["skipped", "applied", "partial_repair"] {
            for (value, code) in [
                (None, "missing"),
                (Some(Value::Null), "null"),
                (Some(json!(7)), "wrong_type"),
                (Some(json!(false)), "wrong_type"),
                (Some(json!([])), "wrong_type"),
                (Some(json!({})), "wrong_type"),
                (Some(json!("future_grade")), "unknown_value"),
            ] {
                let mut response = json!({"status":status});
                replace(&mut response, "fix_safety", value);
                let report = repair_response_report(response.clone(), context);
                let action = &report.fixes[0];
                assert_eq!(action.fix_safety, "not_fixable", "{response}");
                assert_eq!(action.safety_gate, "safety_classification_unavailable");
                assert_eq!(
                    action.skipped_reason.as_deref(),
                    Some("safety_classification_unavailable")
                );
                assert!(!action.ok && !action.requires_explicit_consent);
                assert_eq!(action.skipped, status == "skipped");
                assert!(!report.ok && !report.fix_applied);
                assert_eq!(report.summary.failed, 1);
                assert_eq!(report.checks[0].status, "fail");
                assert_eq!(report.checks[0].fix_safety, "not_fixable");
                assert!(
                    report.checks[0]
                        .detail
                        .contains(&format!("fix_safety/{code}"))
                );
                assert!(action.detail.contains(&format!("서버 응답 상태={status}; 실제 변경 여부를 확인하세요. 자동 재시도하지 않습니다.")));
                assert_eq!(action.evidence.as_ref().unwrap()["repair"], response);
            }
        }
        for hint in [
            json!({"ok":true}),
            json!({}),
            json!({"skipped":true}),
            json!({"safety_gate":"tmux_present"}),
        ] {
            for (value, code) in [
                (None, "missing"),
                (Some(Value::Null), "null"),
                (Some(json!(3)), "wrong_type"),
                (Some(json!("future_status")), "unknown_value"),
            ] {
                let mut response = hint.clone();
                response["fix_safety"] = json!("safe_local_repair");
                replace(&mut response, "status", value);
                let report = repair_response_report(response.clone(), context);
                assert_eq!(report.fixes[0].status, "failed", "{response}");
                assert_eq!(report.fixes[0].safety_gate, "repair_status_unavailable");
                assert_eq!(report.fixes[0].fix_safety, "not_fixable");
                assert!(!report.ok && !report.fix_applied);
                assert_eq!(report.summary.failed, 1);
                assert!(report.checks[0].detail.contains(&format!("status/{code}")));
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
                assert_eq!(action.fix_safety, "explicit_restart_required");
                assert_eq!(action.safety_gate, "partial_repair_requires_operator");
                assert!(action.requires_explicit_consent);
                assert!(action.detail.contains("operator follow-up required"));
            } else {
                assert_eq!(action.fix_safety, wire);
                assert_eq!(action.safety_gate, gate);
                assert_eq!(report_display::fix_action(action).fix_safety, expected);
            }
        }
    }
    let report = repair_response_report(
        json!({"status":"applied", "fix_safety":"safe_idle_tmux_repair"}),
        RunContext::ManualCli,
    );
    assert_eq!(report.fixes[0].safety_gate, "repair_gate_unavailable");
    for error in [
        "HTTP 404: mailbox_not_found",
        "HTTP 409: active_dispatch_present",
    ] {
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
    for (index, higher) in ordered.iter().enumerate() {
        for lower in &ordered[..=index] {
            for pair in [[lower, higher], [higher, lower]] {
                let reasons: Vec<_> = pair
                    .into_iter()
                    .map(|grade| {
                        let mut reason = health::classify_degraded_reason("future_reason");
                        reason.fix_safety = *grade;
                        reason
                    })
                    .collect();
                assert_eq!(highest_reason_fix_safety(&reasons), *higher);
            }
        }
    }
    assert_eq!(highest_reason_fix_safety(&[]), FixSafety::ReadOnly);
    let check = Check::warn(
        "idle",
        CheckGroup::ProviderRuntime,
        "Idle repair",
        "idle tmux repair",
        "inspect the response",
    )
    .with_fix_safety(FixSafety::SafeIdleTmuxRepair);
    let report = build_report(
        &repair_response_options(RunContext::ManualCli),
        &[check],
        &[],
    );
    assert_eq!(report.checks[0].fix_safety, "safe_idle_tmux_repair");
    assert_eq!(
        report_display::check(&report.checks[0]).fix_safety,
        FixSafety::SafeIdleTmuxRepair
    );
}

/// A real detail body whose session lookup ran past the health deadline is a measurement gap:
/// the busy mailbox it would otherwise repair is unmeasured, and nothing is posted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn doctor_session_lookup_timeout_never_posts_repair() {
    use crate::db::pg_wire_proxy::PgWireProxy;
    use tower::ServiceExt;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let seed = db.connect_and_migrate().await;
    let proxy = PgWireProxy::start(&db.database_url, std::time::Duration::ZERO).await;
    let pool = proxy.pool(8);
    proxy.stall("DISTINCT ON (thread_channel_id)");
    let registry = std::sync::Arc::new(crate::services::discord::health::HealthRegistry::new());
    let shared = crate::services::discord::make_shared_data_for_tests();
    registry
        .register("claude".to_string(), shared.clone())
        .await;
    let channel = 6_871_300_001u64;
    crate::services::discord::host_teardown_gate::test_support::nameless_turn(
        &shared,
        poise::serenity_prelude::ChannelId::new(channel),
    )
    .await;
    let mut engine_config = crate::config::Config::default();
    engine_config.policies.hot_reload = false;
    let tx = crate::eventbus::new_broadcast();
    let app = crate::server::routes::api_router_with_pg(
        crate::ke_engine_test_host::policy_engine(&engine_config).unwrap(),
        crate::config::Config::default(),
        tx.clone(),
        crate::eventbus::spawn_batch_flusher(tx),
        Some(registry),
        Some(pool.clone()),
    );
    let mut request = axum::http::Request::builder()
        .uri("/health/detail")
        .body(axum::body::Body::empty())
        .unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        "127.0.0.1:8791".parse::<std::net::SocketAddr>().unwrap(),
    ));
    let response = app.oneshot(request).await.unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    let row = body["mailboxes"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["channel_id"] == json!(channel)))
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
    // A lookup cut after it started is still a failed measurement, not the not-started warning.
    let checks = check_mailbox_consistency(&snapshot(body.clone()));
    let checks: Vec<_> = checks
        .iter()
        .map(|check| (check.status, check.id))
        .collect();
    assert!(
        checks.contains(&(Fail, "mailbox_measurement_unavailable")),
        "{checks:?}"
    );
    let mut posts = 0;
    let actions = apply_stale_mailbox_fixes_with_post(
        &snapshot(body.clone()),
        &repair_response_options(RunContext::ManualCli),
        |_, _| {
            posts += 1;
            Ok(json!({"status": "applied"}))
        },
    );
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

#[tokio::test]
async fn doctor_current_health_detail_reports_stale_inflight_without_repair_pg() {
    use crate::services::discord::health::HealthRegistry;
    use adk_discord::services::discord::inflight;
    use poise::serenity_prelude::ChannelId;
    use tower::ServiceExt;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let registry = std::sync::Arc::new(HealthRegistry::new());
    let shared = crate::services::discord::make_shared_data_for_tests();
    registry
        .register("claude".to_string(), shared.clone())
        .await;
    let healthy = 6_871_300_101;
    let stale = 6_871_300_102;
    shared.mailboxes.handle(ChannelId::new(healthy));
    shared.mailboxes.handle(ChannelId::new(stale));
    let row = inflight::InflightTurnState::new(
        ProviderKind::Claude,
        stale,
        None,
        7,
        stale + 1,
        stale + 2,
        "recover an unfinished turn".into(),
        None,
        None,
        None,
        None,
        0,
    );
    inflight::save_inflight_state_create_new(&row).unwrap();

    let mut config = crate::config::Config::default();
    config.policies.hot_reload = false;
    let events = crate::eventbus::new_broadcast();
    let app = crate::server::routes::api_router_with_pg(
        crate::ke_engine_test_host::policy_engine(&config).unwrap(),
        config,
        events.clone(),
        crate::eventbus::spawn_batch_flusher(events),
        Some(registry),
        Some(pool.clone()),
    );
    let mut request = axum::http::Request::builder()
        .uri("/health/detail")
        .body(axum::body::Body::empty())
        .unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        "127.0.0.1:8791".parse::<std::net::SocketAddr>().unwrap(),
    ));
    let response = app.oneshot(request).await.unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    let rows = body["mailboxes"]
        .as_array()
        .expect("detail includes mailbox observations");
    for (channel, inflight) in [(healthy, false), (stale, true)] {
        let row = rows
            .iter()
            .find(|row| row["channel_id"] == json!(channel))
            .unwrap();
        assert!(row.get("tmux_present").is_none() && row.get("process_present").is_none());
        assert_eq!(row["inflight_state_present"], inflight);
    }

    let findings = mailbox::classify_mailbox_findings(&body);
    let [finding] = findings.as_slice() else {
        panic!("expected one stale mailbox: {findings:?}")
    };
    assert_eq!(finding.id, "stale_watcher_inflight_without_active_turn");
    assert_eq!(finding.evidence["mailbox"]["channel_id"], stale);
    assert!(finding.live_work_present.is_err());
    assert!(finding.request.is_none());

    let snapshot = snapshot(body);
    let checks = check_mailbox_consistency(&snapshot);
    assert_eq!(checks[0].fix_safety, FixSafety::NotFixable);
    let actions = apply_stale_mailbox_fixes_with_post(
        &snapshot,
        &repair_response_options(RunContext::ManualCli),
        |_, _| panic!("unmeasured Herdr execution must not request repair"),
    );
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].safety_gate, "measurement_unavailable");
    pool.close().await;
    db.drop().await;
}

/// An unanswered snapshot read withholds the active count as a warning whatever its excess, and
/// that warning repairs nothing; a complete count's excess and each row's own finding still stand.
#[test]
fn unanswered_snapshot_read_withholds_only_the_active_count() {
    let failure = |provider: &str, read: &str| {
        json!([{"provider": provider, "channel_id": 43, "read": read,
            "observation_failure": "unreachable"}])
    };
    let row_failure = (Fail, "mailbox_busy_without_active_turn");
    let excess = (Fail, "global_active_without_active_turn");
    let withheld = (Warn, "mailbox_observation_unavailable");
    let options = repair_response_options(RunContext::ManualCli);
    // `(failures, this provider complete, another provider complete, count withheld)`.
    let cases = [
        (
            Some(failure("discord", "snapshot")),
            Some(false),
            None,
            true,
        ),
        (Some(failure("discord", "snapshot")), None, None, true),
        (None, Some(false), None, true),
        (Some(json!({})), None, None, true),
        // Another provider's unanswered read or incomplete state withholds the shared count.
        (
            Some(failure("codex", "snapshot")),
            Some(true),
            Some(true),
            true,
        ),
        (None, Some(true), Some(false), true),
        // A failed second read keeps its row, so the count is still complete.
        (
            Some(failure("discord", "reconfirm")),
            Some(true),
            None,
            false,
        ),
        (
            Some(failure("codex", "thread_proof")),
            Some(true),
            Some(true),
            false,
        ),
        (None, Some(true), Some(true), false),
        // A dcserver predating both fields.
        (None, None, None, false),
    ];
    // The fixture row is one active turn, so these exceed it by 0, 1 and 49.
    for global in [1, 2, 50] {
        for row_fails in [true, false] {
            for (failures, complete, other, incomplete) in cases.clone() {
                let mut body = fixture();
                body["global_active"] = json!(global);
                if !row_fails {
                    body["mailboxes"][0]["tmux_present"] = json!(true);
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
                let actual: Vec<_> = checks
                    .iter()
                    .map(|check| (check.status, check.id))
                    .collect();
                assert_eq!(actual, expected, "{body}");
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
                // `ok` means no failure, so a withheld count leaves it true and stays a warning.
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

/// A session lookup the deadline never let start is a warning with no repair; one that failed,
/// was cut after starting, or names no cause (an older dcserver) still fails without repair.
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
    for (error, expected, expected_posts) in [
        (None, (Fail, "mailbox_busy_without_active_turn"), 1),
        (
            Some(lookup_error(Some("not_started"))),
            (Warn, "mailbox_session_lookup_not_started"),
            0,
        ),
        (
            Some(lookup_error(None)),
            (Fail, "mailbox_measurement_unavailable"),
            0,
        ),
        (
            Some(lookup_error(Some("future_cause"))),
            (Fail, "mailbox_measurement_unavailable"),
            0,
        ),
        (
            Some(json!("query channel sessions: pool timed out")),
            (Fail, "mailbox_measurement_unavailable"),
            0,
        ),
    ] {
        let mut body = fixture();
        if let Some(error) = error {
            body["mailboxes"][0]["session_lookup_error"] = error;
        }
        let checks = check_mailbox_consistency(&snapshot(body.clone()));
        let actual: Vec<_> = checks
            .iter()
            .map(|check| (check.status, check.id))
            .collect();
        assert_eq!(actual, vec![expected], "{body}");
        let mut posts = 0;
        apply_stale_mailbox_fixes_with_post(
            &snapshot(body.clone()),
            &repair_response_options(RunContext::ManualCli),
            |_, _| {
                posts += 1;
                Ok(json!({"status": "applied"}))
            },
        );
        assert_eq!(posts, expected_posts, "{body}");
    }
}

/// A stalled actor spends the request deadline, so the session lookup never starts: the busy
/// channel that answered is a warning rather than a failure, and doctor posts no repair.
#[test]
fn doctor_stalled_actor_leaves_answered_rows_a_warning_without_repair() {
    use crate::db::pg_wire_proxy::PgWireProxy;
    use poise::serenity_prelude::ChannelId;
    use tower::ServiceExt;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let main = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    // Nothing drives `parked`, so the actor started on it never answers.
    let parked = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let registry = std::sync::Arc::new(crate::services::discord::health::HealthRegistry::new());
    let shared = crate::services::discord::make_shared_data_for_tests();
    main.block_on(registry.register_worker("claude".to_string(), shared.clone()));
    let nameless_turn = crate::services::discord::host_teardown_gate::test_support::nameless_turn;
    parked.block_on(nameless_turn(&shared, ChannelId::new(6_871_400_001)));
    let answered = 6_871_400_002u64;
    main.block_on(async {
        nameless_turn(&shared, ChannelId::new(answered)).await;
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let seed = db.connect_and_migrate().await;
        let proxy = PgWireProxy::start(&db.database_url, std::time::Duration::ZERO).await;
        let pool = proxy.pool(8);
        let mut engine_config = crate::config::Config::default();
        engine_config.policies.hot_reload = false;
        let tx = crate::eventbus::new_broadcast();
        let app = crate::server::routes::api_router_with_pg(
            crate::ke_engine_test_host::policy_engine(&engine_config).unwrap(),
            crate::config::Config::default(),
            tx.clone(),
            crate::eventbus::spawn_batch_flusher(tx),
            Some(registry),
            Some(pool.clone()),
        );
        let mut request = axum::http::Request::builder()
            .uri("/health/detail")
            .body(axum::body::Body::empty())
            .unwrap();
        request.extensions_mut().insert(axum::extract::ConnectInfo(
            "127.0.0.1:8791".parse::<std::net::SocketAddr>().unwrap(),
        ));
        let response = app.oneshot(request).await.unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let row = body["mailboxes"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["channel_id"] == json!(answered)))
            .unwrap_or_else(|| panic!("the answered mailbox is listed: {body}"));
        assert_eq!(row["session_lookup_error"]["cause"], "not_started", "{row}");

        let checks = check_mailbox_consistency(&snapshot(body.clone()));
        let actual: Vec<_> = checks
            .iter()
            .map(|check| (check.status, check.id))
            .collect();
        assert_eq!(
            actual,
            vec![
                (Warn, "mailbox_session_lookup_not_started"),
                (Warn, "mailbox_observation_unavailable"),
            ],
            "{body}"
        );
        let mut posts = 0;
        apply_stale_mailbox_fixes_with_post(
            &snapshot(body),
            &repair_response_options(RunContext::ManualCli),
            |_, _| {
                posts += 1;
                Ok(json!({"status": "applied"}))
            },
        );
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

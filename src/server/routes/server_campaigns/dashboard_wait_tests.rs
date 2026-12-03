use super::*;
use crate::domain::campaign::decision_item::ApprovalBinding;

#[tokio::test]
async fn dashboard_v3_gate_projection_is_bound_to_the_view_sequence_pg() {
    let h = Harness::new().await;
    let mut state = domain::running();
    let mut definition = state.definition.input().clone();
    definition.workflow_options.as_mut().unwrap().start = true;
    state.definition =
        crate::domain::campaign::definition::validate_definition(definition).unwrap();
    h.seed_running_state(&state).await;
    let detail_path = "/server-campaigns/campaign";
    let node_path = "/campaign/view/nodes/2/runtime";
    let (status, detail) = request(&h.app, "GET", detail_path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        detail.pointer(node_path).unwrap()["pending_gate"],
        json!({"gate": "start", "binding": null})
    );
    assert_eq!(
        detail.pointer(node_path).unwrap()["human_status"],
        "decision_required"
    );
    assert_eq!(
        detail["campaign"]["view"]["nodes"][1]["runtime"]["human_status"],
        Value::Null
    );

    let mut binding = json!({
        "run_id": "run", "node_id": "c", "gate": "start", "definition_revision": 1,
        "target": {"kind": "candidate", "base_sha": "a".repeat(40), "head_sha": "b".repeat(40)},
        "policy_hash": "c".repeat(64)
    });
    let open = |label: &'static str, binding: Value, observed_at| {
        let binding: ApprovalBinding = serde_json::from_value(binding).unwrap();
        let envelope = CommandEnvelope {
            idempotency_key: label.into(),
            observed_at,
            command: Command::OpenApprovalGate {
                binding: Box::new(binding),
            },
        };
        let pool = &h.pool;
        async move {
            let reply = commands::execute(pool, "campaign", &envelope, protocol::commanded)
                .await
                .unwrap();
            assert_eq!(reply.response.status, 202, "{:?}", reply.response.body);
        }
    };
    let first_at = domain::now() + chrono::Duration::nanoseconds(123);
    open("first-open", binding.clone(), first_at).await;
    let saved = store::get(&h.pool, "campaign").await.unwrap().unwrap();

    let first_binding = binding.clone();
    binding["target"]["head_sha"] = json!("d".repeat(40));
    let other_at = domain::now() + chrono::Duration::seconds(2);
    open("other-open", binding.clone(), other_at).await;
    let (_, list) = request(&h.app, "GET", "/server-campaigns", None).await;
    let runtime = &list["campaigns"][0]["view"]["nodes"][2]["runtime"];
    assert_eq!(runtime["pending_gate"]["binding"], binding);
    assert_eq!(runtime["wait_started_at"], json!(other_at));

    let reopened_at = domain::now() + chrono::Duration::seconds(3);
    open("reopen-original", first_binding.clone(), reopened_at).await;
    let (_, detail) = request(&h.app, "GET", detail_path, None).await;
    let current = detail.pointer(node_path).unwrap();
    assert_eq!(current["human_status"], "awaiting_approval");
    assert_eq!(current["pending_gate"]["binding"], first_binding);
    assert_eq!(current["wait_started_at"], json!(reopened_at));
    assert_eq!(current.get("evidence_url"), Some(&Value::Null));
    assert_eq!(current.get("reminder_interval_seconds"), Some(&Value::Null));

    let mut old_view = view::view(&saved, Utc::now());
    fill_approval_opening_times(&h.pool, std::slice::from_mut(&mut old_view))
        .await
        .unwrap();
    assert_eq!(old_view.nodes[2].runtime.wait_started_at, Some(first_at));
    old_view.last_event_sequence -= 1;
    old_view.nodes[2].runtime.wait_started_at = None;
    fill_approval_opening_times(&h.pool, std::slice::from_mut(&mut old_view))
        .await
        .unwrap();
    assert_eq!(old_view.nodes[2].runtime.wait_started_at, None);

    let mut approval = json!({
        "command": "approve", "expected_definition_revision": 1, "expected_run": "run",
        "node_id": "c", "gate": "start", "target": first_binding["target"],
        "policy_hash": first_binding["policy_hash"], "evidence": {
            "decision_ref": "release-start",
            "response_ref": "https://forum.example/decisions/release-start#response-2",
            "response_at": domain::now()
        }
    });
    let approve_path = "/server-campaigns/campaign/commands";
    for (field, invalid) in [
        ("decision_ref", " "),
        ("response_ref", "http://forum.example/r/2"),
    ] {
        let mut rejected = approval.clone();
        rejected["evidence"][field] = json!(invalid);
        assert_eq!(
            request(
                &h.app,
                "POST",
                approve_path,
                Some(command_body(field, rejected))
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut missing_time = approval.clone();
    missing_time["evidence"]
        .as_object_mut()
        .unwrap()
        .remove("response_at");
    assert_eq!(
        request(
            &h.app,
            "POST",
            approve_path,
            Some(command_body("missing-time", missing_time))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    approval["evidence"]["response_at"] = json!(reopened_at);
    assert_eq!(
        request(
            &h.app,
            "POST",
            approve_path,
            Some(command_body("approve", approval))
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    let (_, detail) = request(&h.app, "GET", detail_path, None).await;
    let after = detail.pointer(node_path).unwrap();
    assert_eq!(after["human_status"], "awaiting_start");
    assert_eq!(after["pending_gate"], Value::Null);
    assert_eq!(after["wait_started_at"], Value::Null);
    assert!(!detail.to_string().contains("forum.example"));
    h.close().await;
}

mod human_waits {
    use std::{net::SocketAddr, sync::Arc};

    use axum::{
        Router,
        body::{Body, to_bytes},
        extract::ConnectInfo,
        http::{Request, StatusCode, header},
        response::Response,
    };
    use chrono::{DateTime, TimeDelta, Utc};
    use serde_json::{Value, json};
    use sqlx::PgPool;
    use tower::ServiceExt;

    use crate::{
        db::server_campaigns as store,
        dispatch::test_support::DispatchPostgresTestDb,
        domain::campaign::{
            decision_item::{ApprovalBinding, ForumApproval},
            model::{CampaignControl, Command, CommandEnvelope},
            workflow_options::ApprovalGate,
        },
        server::routes::{
            AppState,
            domains::admin::{self, human_waits::project_page},
        },
        services::campaign_execution::{
            commands,
            control::{self, test_support as domain},
        },
    };

    const LIST: &str = "/api/human-waits";
    const TOKEN: &str = "human-waits-test-token";

    fn app(pool: Option<PgPool>) -> (Router, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::default();
        config.data.dir = dir.path().join("data");
        config.policies.dir = dir.path().join("policies");
        config.policies.hot_reload = false;
        config.server.auth_token = Some(TOKEN.into());
        std::fs::create_dir_all(&config.policies.dir).unwrap();
        let state = AppState {
            engine: crate::ke_engine_test_host::policy_engine(&config).unwrap(),
            config: Arc::new(config),
            pg_pool: pool,
            broadcast_tx: crate::eventbus::new_broadcast(),
            batch_buffer: Default::default(),
            health_registry: None,
            cluster_instance_id: None,
        };
        let admin = admin::router(state.clone()).with_state(state);
        (Router::new().nest("/api", admin), dir)
    }

    async fn get(app: &Router, path: &str, authorized: bool) -> Response {
        let mut request = Request::get(path);
        if authorized {
            request = request.header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
        }
        let mut request = request.body(Body::empty()).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo("192.0.2.2:1234".parse::<SocketAddr>().unwrap()));
        app.clone().oneshot(request).await.unwrap()
    }

    async fn expect_json(response: Response, expected: StatusCode) -> Value {
        let status = response.status();
        let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        assert_eq!(status, expected, "{}", String::from_utf8_lossy(&body));
        serde_json::from_slice(&body).unwrap()
    }

    async fn waits(app: &Router) -> Vec<Value> {
        let response = get(app, LIST, true).await;
        let cache_control = response.headers().get(header::CACHE_CONTROL).cloned();
        let body = expect_json(response, StatusCode::OK).await;
        assert_eq!(cache_control.unwrap(), "no-store");
        body["waits"].as_array().unwrap().clone()
    }

    struct Harness {
        fixture: DispatchPostgresTestDb,
        pool: PgPool,
        app: Router,
        _dir: tempfile::TempDir,
    }

    impl Harness {
        async fn new() -> Self {
            let fixture =
                DispatchPostgresTestDb::create("human_waits", "human waits HTTP tests").await;
            let pool = fixture.connect_and_migrate_with_max_connections(4).await;
            let (app, dir) = app(Some(pool.clone()));
            Self {
                fixture,
                pool,
                app,
                _dir: dir,
            }
        }

        async fn close(self) {
            self.pool.close().await;
            self.fixture.drop().await;
        }
    }

    async fn seed(pool: &PgPool, id: &str, control: CampaignControl) {
        let mut input = domain::input();
        input.title = format!("Campaign {id}");
        input.nodes[2].title = format!("Node {id}");
        input.nodes[2].issue_url = format!("https://github.com/itismyfield/AgentDesk/issues/{id}");
        input.workflow_options.as_mut().unwrap().start = true;
        let mut decision =
            control::create_definition(id.into(), input, "create", domain::now()).unwrap();
        if control != CampaignControl::Prepared {
            let fixture = domain::running();
            let mut run = fixture.run.unwrap();
            run.attempts.get_mut("attempt").unwrap().binding.campaign_id = id.into();
            decision.state.control = control;
            decision.state.run = Some(run);
            decision.state.nodes = fixture.nodes;
        }
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("INSERT INTO server_campaign_keys (campaign_id) VALUES ($1)")
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
        store::persist_for_test(&mut tx, None, &decision)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    async fn command(pool: &PgPool, id: &str, key: &str, at: DateTime<Utc>, command: Command) {
        let reply = commands::execute(
            pool,
            id,
            &CommandEnvelope {
                idempotency_key: key.into(),
                observed_at: at,
                command,
            },
            |_| {
                Ok(store::ReceiptResponse {
                    status: 202,
                    body: json!({}),
                })
            },
        )
        .await
        .unwrap();
        assert!(
            matches!(reply.outcome, store::CommandOutcome::Decided(Ok(_))),
            "{reply:?}"
        );
    }

    fn approval_binding(head: &str) -> ApprovalBinding {
        serde_json::from_value(json!({
            "run_id": "run", "node_id": "c", "gate": ApprovalGate::Start, "definition_revision": 1,
            "target": {"kind": "candidate", "base_sha": "a".repeat(40), "head_sha": head.repeat(40)},
            "policy_hash": "c".repeat(64)
        }))
        .unwrap()
    }

    async fn open(pool: &PgPool, key: &str, at: DateTime<Utc>, binding: &ApprovalBinding) {
        command(
            pool,
            "7438",
            key,
            at,
            Command::OpenApprovalGate {
                binding: Box::new(binding.clone()),
            },
        )
        .await;
    }

    #[tokio::test]
    async fn human_waits_reads_beyond_first_campaign_page_pg() {
        let h = Harness::new().await;
        for n in 1..=201 {
            let control = match n {
                9 | 201 => CampaignControl::Running,
                101 => CampaignControl::Stopped,
                _ => CampaignControl::Prepared,
            };
            seed(&h.pool, &format!("{n:03}"), control).await;
        }
        let rows = waits(&h.app).await;
        let expected = ["009", "201"].map(|id| {
            json!({
                "source": "server", "campaign_id": id, "node_id": "c",
                "title": format!("Node {id}"), "campaign_title": format!("Campaign {id}"),
                "issue_url": format!("https://github.com/itismyfield/AgentDesk/issues/{id}"),
                "human_status": "decision_required", "wait_started_at": null
            })
        });
        assert_eq!(rows.as_slice(), expected.as_slice());
        h.close().await;
    }

    #[tokio::test]
    async fn human_waits_matches_current_gate_and_snapshot_sequence_pg() {
        let h = Harness::new().await;
        seed(&h.pool, "7438", CampaignControl::Running).await;
        let first = waits(&h.app).await;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["node_id"], "c");
        assert_eq!(first[0]["human_status"], "decision_required");
        assert_eq!(first[0].get("wait_started_at"), Some(&Value::Null));

        let binding = approval_binding("b");
        let first_at = domain::now() + TimeDelta::nanoseconds(123);
        open(&h.pool, "first", first_at, &binding).await;
        let first_page = store::list(&h.pool, 100, 0).await.unwrap();

        let other_at = domain::now() + TimeDelta::seconds(2);
        open(&h.pool, "other", other_at, &approval_binding("d")).await;
        assert_eq!(waits(&h.app).await[0]["wait_started_at"], json!(other_at));

        let reopened_at = domain::now() + TimeDelta::seconds(3);
        open(&h.pool, "reopen", reopened_at, &binding).await;
        let detail = expect_json(
            get(&h.app, "/api/server-campaigns/7438", true).await,
            StatusCode::OK,
        )
        .await;
        let runtime = &detail["campaign"]["view"]["nodes"][2]["runtime"];
        let current = waits(&h.app).await;
        assert_eq!(current.len(), 1);
        assert_eq!(current[0]["human_status"], "awaiting_approval");
        assert_eq!(current[0]["human_status"], runtime["human_status"]);
        assert_eq!(current[0]["wait_started_at"], json!(reopened_at));
        assert_eq!(current[0]["wait_started_at"], runtime["wait_started_at"]);

        let from_first_page = project_page(&h.pool, &first_page, Utc::now())
            .await
            .unwrap();
        assert_eq!(from_first_page.len(), 1);
        assert_eq!(from_first_page[0].wait_started_at, Some(first_at));

        command(
            &h.pool,
            "7438",
            "approve",
            reopened_at,
            Command::ApproveGate {
                binding: Box::new(binding),
                evidence: Box::new(ForumApproval {
                    decision_ref: "start-7438".into(),
                    response_ref: "https://forum.example/decisions/start-7438#response-2".into(),
                    response_at: reopened_at,
                }),
            },
        )
        .await;
        let approved = waits(&h.app).await;
        assert_eq!(approved.len(), 1);
        assert_eq!(approved[0]["human_status"], "awaiting_start");
        assert_eq!(approved[0].get("wait_started_at"), Some(&Value::Null));
        h.close().await;
    }

    #[tokio::test]
    async fn human_waits_reports_empty_and_query_failure_pg() {
        let h = Harness::new().await;
        assert!(waits(&h.app).await.is_empty());
        seed(&h.pool, "7438", CampaignControl::Prepared).await;
        sqlx::query(
            "UPDATE server_campaign_definitions SET nodes = 'null'::jsonb WHERE campaign_id = $1",
        )
        .bind("7438")
        .execute(&h.pool)
        .await
        .unwrap();
        let failed = expect_json(
            get(&h.app, LIST, true).await,
            StatusCode::INTERNAL_SERVER_ERROR,
        )
        .await;
        assert!(failed.get("waits").is_none());

        h.pool.close().await;
        let unavailable = expect_json(
            get(&h.app, LIST, true).await,
            StatusCode::SERVICE_UNAVAILABLE,
        )
        .await;
        assert!(unavailable.get("waits").is_none());
        h.close().await;
    }

    #[tokio::test]
    async fn human_waits_requires_dashboard_auth_and_pg() {
        let (app, _dir) = app(None);
        assert_eq!(
            get(&app, LIST, false).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let unavailable =
            expect_json(get(&app, LIST, true).await, StatusCode::SERVICE_UNAVAILABLE).await;
        assert!(unavailable.get("waits").is_none());
    }
}

#[tokio::test]
async fn join_gate_inputs_match_campaign_and_queue_authority_pg() {
    let h = Harness::new().await;
    let mut state = domain::running();
    let mut definition = state.definition.input().clone();
    definition.workflow_options.as_mut().unwrap().start = true;
    definition.nodes[2].dependencies = vec!["a".into(), "b".into()];
    state.definition =
        crate::domain::campaign::definition::validate_definition(definition).unwrap();
    state.run.as_mut().unwrap().attempts.clear();
    *state.nodes.get_mut("a").unwrap() = NodeRuntime {
        stage: Stage::FinalVerification,
        disposition: NodeDisposition::Verifying,
        main_integrated: true,
        ..NodeRuntime::default()
    };
    *state.nodes.get_mut("b").unwrap() = NodeRuntime {
        stage: Stage::Complete,
        disposition: NodeDisposition::Complete,
        ..NodeRuntime::default()
    };
    h.seed_running_state(&state).await;

    let detail_path = "/server-campaigns/campaign";
    let node_path = "/campaign/view/nodes/2/runtime";
    let (status, partial) = request(&h.app, "GET", detail_path, None).await;
    assert_eq!(status, StatusCode::OK);

    state.nodes.get_mut("b").unwrap().main_integrated = true;
    sqlx::query(
        "WITH updated_run AS (
             UPDATE server_campaign_runs SET nodes = $1 WHERE campaign_id = 'campaign' AND run_id = 'run'
         )
         UPDATE server_campaign_definitions SET nodes = $1 WHERE campaign_id = 'campaign'",
    )
    .bind(sqlx::types::Json(&state.nodes))
    .execute(&h.pool)
    .await
    .unwrap();
    let (status, integrated) = request(&h.app, "GET", detail_path, None).await;
    assert_eq!(status, StatusCode::OK);

    sqlx::raw_sql(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('gate-agent', 'Gate Agent', 'claude', '999');
         INSERT INTO auto_queue_runs (id, agent_id, status)
         VALUES ('queue-run', 'gate-agent', 'active');",
    )
    .execute(&h.pool)
    .await
    .unwrap();
    let passed =
        json!({"checks":{"merge_verified":"pass","issue_closed":"pass","build_passed":"pass"}});
    let unverified = json!({"verdict":"phase_gate_passed"});
    let mut gate = crate::phase_gate::resolve_declaration_value("pr-confirm").unwrap();
    gate["run_id"] = json!("queue-run");
    for (id, phase, status, result) in [
        ("passed", 0_i64, "completed", Some(&passed)),
        ("waiting", 0, "pending", None),
        ("failed", 0, "failed", Some(&passed)),
        ("unverified", 0, "completed", Some(&unverified)),
        ("other-phase", 1, "completed", Some(&passed)),
    ] {
        gate["batch_phase"] = json!(phase);
        sqlx::query(
            "WITH dispatch AS (
                 INSERT INTO task_dispatches (id, to_agent_id, dispatch_type, status, context, result)
                 VALUES ($1, 'gate-agent', 'phase-gate', $2, CAST($3 AS jsonb), CAST($4 AS jsonb))
                 RETURNING id
             )
             INSERT INTO auto_queue_phase_gates (run_id, phase, dispatch_id)
             SELECT 'queue-run', $5, id FROM dispatch",
        )
        .bind(id)
        .bind(status)
        .bind(json!({"phase_gate": &gate}).to_string())
        .bind(result.map(Value::to_string))
        .bind(phase)
        .execute(&h.pool)
        .await
        .unwrap();
    }
    let (status, queue) = request(&h.app, "GET", "/queue/status", None).await;
    assert_eq!(status, StatusCode::OK, "{queue}");
    h.close().await;

    let partial = partial.pointer(node_path).unwrap();
    assert_eq!(partial["required_inputs"], json!(["a", "b"]));
    assert_eq!(partial["satisfied_inputs"], json!(["a"]));
    assert_eq!(partial["awaiting_human"], false);
    let integrated = integrated.pointer(node_path).unwrap();
    assert_eq!(integrated["required_inputs"], json!(["a", "b"]));
    assert_eq!(integrated["satisfied_inputs"], json!(["a", "b"]));
    assert_eq!(integrated["awaiting_human"], true);

    let gates = queue["phase_gates"].as_array().unwrap();
    assert_eq!(gates.len(), 5);
    for gate in &gates[..4] {
        assert_eq!(gate["phase"], 0);
        let required = gate["required_inputs"].as_array().unwrap();
        assert_eq!(required.len(), 4);
        for id in ["passed", "waiting", "failed", "unverified"] {
            assert!(required.contains(&json!(id)), "missing {id} in {gate}");
        }
        assert_eq!(gate["satisfied_inputs"], json!(["passed"]));
    }
    assert_eq!(gates[4]["phase"], 1);
    assert_eq!(gates[4]["required_inputs"], json!(["other-phase"]));
    assert_eq!(gates[4]["satisfied_inputs"], json!(["other-phase"]));
}

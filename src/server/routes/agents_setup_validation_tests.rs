use super::super::agents_crud;
use super::super::api_transport_tests::pg_route_state;
use super::*;
use crate::config::test_env::{TestEnvVarGuard, TestRuntimeRootGuard};
use crate::db::dispatch_test_db::DispatchPostgresTestDb;
use crate::error::AppResult;
use crate::test_support::wait::{WAIT_CAP, await_within};

fn body(path: &Path, id: &str) -> AgentSetupBody {
    AgentSetupBody {
        agent_id: id.into(),
        channel_id: "123456789012345678".into(),
        provider: "claude".into(),
        prompt_template_path: path.display().to_string(),
        skills: vec![],
        dry_run: true,
        display: None,
    }
}

#[test]
fn setup_rejects_absolute_and_parent_templates_outside_runtime_root() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("runtime");
    std::fs::create_dir(&root).unwrap();
    let outside = parent.path().join("outside.md");
    std::fs::write(&outside, "outside").unwrap();
    let _env = crate::config::test_env::set_agentdesk_root_for_test(&root);
    for path in [outside, PathBuf::from("../outside.md")] {
        let errors = SetupContext::from_body(body(&path, "valid-agent_2"))
            .expect_err("outside template must be rejected before planning");
        assert!(
            errors
                .iter()
                .any(|e| e.kind == "validation" && e.message.contains("runtime root"))
        );
    }
    assert!(!crate::runtime_layout::config_file_path(&root).exists());
    assert!(!root.join("workspaces").exists());
}

#[cfg(unix)]
#[test]
fn setup_accepts_managed_symlinks_and_rejects_lexical_escape() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("runtime");
    std::fs::create_dir(&root).unwrap();
    let outside = parent.path().join("outside.md");
    std::fs::write(&outside, "outside").unwrap();
    std::fs::write(root.join("inside.md"), "inside").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("escape.md")).unwrap();
    std::os::unix::fs::symlink(root.join("inside.md"), root.join("alias.md")).unwrap();
    let _env = crate::config::test_env::set_agentdesk_root_for_test(&root);
    let external = SetupContext::from_body(body(Path::new("escape.md"), "valid")).unwrap();
    assert_eq!(external.prompt_template_path, root.join("escape.md"));
    assert_eq!(
        std::fs::read(&external.prompt_template_path).unwrap(),
        b"outside"
    );
    assert!(SetupContext::from_body(body(Path::new("../outside.md"), "valid")).is_err());
    let ctx = SetupContext::from_body(body(Path::new("alias.md"), "valid")).unwrap();
    assert_eq!(ctx.prompt_template_path, root.join("alias.md"));
}

const AGENT: &str = "setup-golden";
const CHANNEL: &str = "123456789012345678";

struct ExpectedStep {
    name: &'static str,
    action: &'static str,
    target: String,
    created: &'static str,
}

impl ExpectedStep {
    fn record(&self, status: &str, validation: &str) -> Value {
        let target_key = self.target.replace(
            |ch: char| !ch.is_ascii_alphanumeric() && !"-_:.".contains(ch),
            "_",
        );
        json!({
            "step": self.name,
            "idempotency_key": format!("agent-setup:{AGENT}:claude:{}:{target_key}", self.name),
            "target": self.target,
            "action": self.action,
            "status": status,
            "rollback_available": true,
            "validation": validation,
        })
    }
}

fn setup_fixture(root: &Path) -> AgentSetupBody {
    std::fs::write(root.join("template.md"), "fixture prompt").unwrap();
    for skill in ["first", "second"] {
        std::fs::create_dir_all(root.join("skills").join(skill)).unwrap();
    }
    AgentSetupBody {
        skills: vec!["first".into(), "second".into()],
        ..body(Path::new("template.md"), AGENT)
    }
}

fn expected_steps(root: &Path) -> [ExpectedStep; 7] {
    [
        (
            "agentdesk_yaml",
            "upsert_agent_config",
            crate::runtime_layout::config_file_path(root)
                .display()
                .to_string(),
            "agent added to agentdesk.yaml",
        ),
        (
            "discord_binding",
            "register_existing_channel_binding",
            format!("discord_channel:{CHANNEL}"),
            "channel binding added through agentdesk.yaml",
        ),
        (
            "prompt_file",
            "copy_prompt_template",
            root.join("config/agents")
                .join(AGENT)
                .join("IDENTITY.md")
                .display()
                .to_string(),
            "prompt template copied",
        ),
        (
            "workspace_seed",
            "create_agent_workspace",
            root.join("workspaces").join(AGENT).display().to_string(),
            "workspace created",
        ),
        (
            "db_seed",
            "seed_agent_row",
            format!("agents:{AGENT}"),
            "agent row inserted",
        ),
        (
            "skill_mapping",
            "map_skill_to_agent_workspace",
            "skills:first".into(),
            "skill mapped to agent workspace",
        ),
        (
            "skill_mapping",
            "map_skill_to_agent_workspace",
            "skills:second".into(),
            "skill mapped to agent workspace",
        ),
    ]
    .map(|(name, action, target, created)| ExpectedStep {
        name,
        action,
        target,
        created,
    })
}

#[tokio::test]
async fn setup_dry_run_returns_ordered_plan_without_writing_pg() {
    let root = TestRuntimeRootGuard::with_isolated_config();
    let db = await_within(
        DispatchPostgresTestDb::create("setup_plan", "setup plan"),
        WAIT_CAP,
    )
    .await;
    let pool = await_within(db.connect_and_migrate(), WAIT_CAP).await;
    let state = pg_route_state(pool.clone(), None);
    let request = setup_fixture(root.path());
    let steps = expected_steps(root.path());
    std::fs::create_dir_all(&steps[3].target).unwrap();

    let (status, Json(body)) =
        await_within(setup_agent(State(state), Json(request)), WAIT_CAP).await;
    let body = json!(body);
    let mut planned: Vec<_> = steps
        .iter()
        .map(|step| step.record("planned", "validated"))
        .collect();
    planned[3] = steps[3].record("skipped", "idempotent match");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "ok": true, "dry_run": true, "created": [], "skipped": [], "rolled_back": [], "errors": [],
            "planned": planned, "transaction": {"audit_log": null},
        })
    );
    assert!(!Path::new(&steps[0].target).exists());
    assert!(!Path::new(&steps[2].target).exists());
    assert!(!root.path().join("skills/manifest.json").exists());
    assert!(!root.path().join("config/.audit").exists());
    assert_agent_absent(&pool).await;
    await_within(pool.close(), WAIT_CAP).await;
    await_within(db.drop(), WAIT_CAP).await;
}

#[tokio::test]
async fn setup_failures_report_created_skipped_and_rollback_order_pg() {
    let runtime = TestRuntimeRootGuard::with_isolated_config();
    let db = await_within(
        DispatchPostgresTestDb::create("setup_rollback", "setup rollback"),
        WAIT_CAP,
    )
    .await;
    let pool = await_within(db.connect_and_migrate(), WAIT_CAP).await;

    let cases: [(usize, &[usize], &[usize], &[usize]); 5] = [
        (0, &[0, 1, 2, 3, 4, 5, 6], &[], &[6, 5, 4, 3, 2, 1, 0]),
        (2, &[0, 1], &[], &[1, 0]),
        (3, &[0, 1, 2], &[], &[2, 1, 0]),
        (4, &[0, 1, 3], &[2], &[3, 1, 0]),
        (5, &[0, 1, 2, 3, 4, 5], &[], &[4, 3, 2, 1, 0]),
    ];
    for (failed, created, skipped, rolled_back) in cases {
        let root = tempfile::tempdir_in(runtime.path()).unwrap();
        let _root =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", root.path());
        let request = setup_fixture(root.path());
        let steps = expected_steps(root.path());
        let config_path = Path::new(&steps[0].target);
        let prompt_path = Path::new(&steps[2].target);
        let workspace_path = Path::new(&steps[3].target);
        if failed == 4 {
            std::fs::create_dir_all(prompt_path.parent().unwrap()).unwrap();
            std::fs::write(prompt_path, "fixture prompt").unwrap();
        }
        let begun = agents::begin_definition_edit_pg(&pool);
        let mut tx = await_within(begun, WAIT_CAP).await.unwrap();
        let ctx = SetupContext::from_body(request).unwrap();
        let plan = await_within(build_setup_plan(&mut tx, &ctx), WAIT_CAP).await;
        assert!(plan.errors.is_empty(), "{:?}", plan.errors);

        let (kind, message) = match failed {
            0 => {
                std::fs::create_dir_all(config_path).unwrap();
                (
                    "io",
                    format!(
                        "write '{}': Failed to read config {}",
                        config_path.display(),
                        config_path.display()
                    ),
                )
            }
            2 => {
                std::fs::create_dir_all(prompt_path).unwrap();
                (
                    "conflict",
                    format!(
                        "prompt destination '{}' is a directory",
                        prompt_path.display()
                    ),
                )
            }
            3 => {
                std::fs::create_dir_all(workspace_path.parent().unwrap()).unwrap();
                std::fs::write(workspace_path, "fixture obstruction").unwrap();
                (
                    "conflict",
                    format!(
                        "workspace target '{}' exists and is not a directory",
                        workspace_path.display()
                    ),
                )
            }
            4 => {
                let taken = agents::insert_agent_row_pg(&mut tx, AGENT, "Taken");
                assert!(await_within(taken, WAIT_CAP).await.unwrap());
                (
                    "conflict",
                    format!("agent '{AGENT}' already exists in DB with different setup data"),
                )
            }
            5 => {
                std::fs::remove_dir(root.path().join("skills/second")).unwrap();
                (
                    "conflict",
                    format!(
                        "skill 'second' does not exist under '{}'",
                        root.path().join("skills").display()
                    ),
                )
            }
            _ => unreachable!(),
        };
        let report = await_within(execute_setup(tx, ctx, plan), WAIT_CAP).await;
        let body = json!(report);
        let records = |indices: &[usize], status, validation: Option<&str>| {
            Value::Array(
                indices
                    .iter()
                    .map(|&index| {
                        steps[index].record(status, validation.unwrap_or(steps[index].created))
                    })
                    .collect(),
            )
        };
        let errors = json!([{"step": steps[failed].name, "message": message, "kind": kind}]);
        assert_eq!(body["errors"], errors);
        assert_eq!(body["created"], records(created, "created", None));
        assert_eq!(
            body["skipped"],
            records(skipped, "skipped", Some("already present"))
        );
        assert_eq!(
            body["rolled_back"],
            records(rolled_back, "rolled_back", Some("rollback applied"))
        );

        let audit_path = Path::new(body["transaction"]["audit_log"].as_str().unwrap());
        assert_eq!(
            audit_path.parent(),
            Some(root.path().join("config/.audit").as_path())
        );
        let audit: Value = serde_json::from_slice(&std::fs::read(audit_path).unwrap()).unwrap();
        assert_eq!(
            audit,
            json!({
                "kind": "agent_setup", "ok": false, "agent_id": AGENT, "provider": "claude", "channel_id": CHANNEL,
                "created": body["created"], "skipped": body["skipped"], "rolled_back": body["rolled_back"],
                "errors": errors, "planned": body["planned"],
            })
        );
        assert_eq!(config_path.exists(), failed == 0);
        assert_eq!(prompt_path.exists(), matches!(failed, 2 | 4));
        assert_eq!(workspace_path.exists(), failed == 3);
        assert!(!root.path().join("skills/manifest.json").exists());
        assert_agent_absent(&pool).await;
    }
    await_within(pool.close(), WAIT_CAP).await;
    await_within(db.drop(), WAIT_CAP).await;
}

async fn assert_agent_absent(pool: &sqlx::PgPool) {
    let exists: bool = await_within(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM agents WHERE id = $1)")
            .bind(AGENT)
            .fetch_one(pool),
        WAIT_CAP,
    )
    .await
    .unwrap();
    assert!(!exists);
}

#[tokio::test]
async fn agents_read_omits_retired_departments_pg() {
    use tower::ServiceExt;
    let root = TestRuntimeRootGuard::with_isolated_config();
    let prompt_path = root.path().join("config/agents/dept-agent/IDENTITY.md");
    std::fs::create_dir_all(prompt_path.parent().unwrap()).unwrap();
    std::fs::write(&prompt_path, "Dept Agent prompt").unwrap();
    let db = await_within(
        DispatchPostgresTestDb::create("agents_read_departments", "agents read departments"),
        WAIT_CAP,
    )
    .await;
    let pool = await_within(db.connect_and_migrate(), WAIT_CAP).await;
    await_within(
        sqlx::raw_sql(
            "INSERT INTO departments (id, name, name_ko, color) VALUES ('eng', 'Engineering', '개발', '#123456');
             INSERT INTO agents (id, name, department, provider, discord_channel_id, discord_channel_cdx)
             VALUES ('dept-agent', 'Dept Agent', 'eng', 'codex', '123456789012345678', '987654321098765432');",
        )
        .execute(&pool),
        WAIT_CAP,
    )
    .await
    .unwrap();
    let state = pg_route_state(pool.clone(), None);
    let app = axum::Router::new().nest(
        "/api",
        super::super::domains::agents::router(state.clone()).with_state(state),
    );
    let fetch = |uri: &'static str| {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(
                    axum::http::Request::get(uri)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        }
    };
    let list = await_within(fetch("/api/agents"), WAIT_CAP).await;
    let mut detail = await_within(fetch("/api/agents/dept-agent"), WAIT_CAP).await;
    for agent in [&list["agents"][0], &detail["agent"]] {
        assert_eq!(agent["id"], "dept-agent");
        assert_eq!(agent["name"], "Dept Agent");
        assert_eq!(agent["provider"], "codex");
        assert_eq!(agent["discord_channel_id"], CHANNEL);
        for key in [
            "department",
            "department_id",
            "department_name",
            "department_name_ko",
            "department_color",
        ] {
            assert!(agent.get(key).is_none(), "{key} leaked: {agent}");
        }
    }
    let agent = &list["agents"][0];
    let fields = detail["agent"].as_object_mut().unwrap();
    assert_eq!(fields.remove("prompt_path"), Some(json!(prompt_path)));
    assert_eq!(
        fields.remove("prompt_content"),
        Some(json!("Dept Agent prompt"))
    );
    assert_eq!(
        fields.remove("secretary_answers"),
        Some(json!(["", "", "", "", ""]))
    );
    assert_eq!(agent, &detail["agent"]);
    assert_eq!(agent["cli_provider"], agent["provider"]);
    assert_eq!(agent["discord_channel_cdx"], "987654321098765432");
    assert_eq!(
        agent["discord_channel_id_codex"],
        agent["discord_channel_cdx"]
    );
    assert_eq!(agent["role_id"], "dept-agent");
    assert_eq!(agent["identity"]["agent_id"], "dept-agent");
    assert_eq!(agent["status"], "idle");
    assert_eq!(agent["visual_status_code"], "idle-no-pending");
    assert_eq!(agent["stats_tasks_done"], 0);
    assert_eq!(agent["stats_tokens"], 0);
    for key in ["visual_status", "visual_status_emoji", "created_at"] {
        assert!(agent[key].is_string(), "{key}: {agent}");
    }
    for key in [
        "name_ko",
        "avatar_emoji",
        "discord_channel_alt",
        "discord_channel_cc",
        "sprite_number",
        "personality",
        "current_task_id",
        "current_thread_channel_id",
    ] {
        assert_eq!(agent.get(key), Some(&Value::Null), "{key}");
    }
    await_within(pool.close(), WAIT_CAP).await;
    await_within(db.drop(), WAIT_CAP).await;
}

struct Definitions {
    root: TestRuntimeRootGuard,
    db: DispatchPostgresTestDb,
    pool: sqlx::PgPool,
    state: AppState,
}

impl Definitions {
    async fn open(label: &str) -> Self {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let db = DispatchPostgresTestDb::create("agent_definition", label);
        let db = await_within(db, WAIT_CAP).await;
        let pool = db.connect_and_migrate_with_max_connections(4);
        let pool = await_within(pool, WAIT_CAP).await;
        let state = pg_route_state(pool.clone(), None);
        Self {
            root,
            db,
            pool,
            state,
        }
    }

    fn path(&self) -> PathBuf {
        crate::runtime_layout::config_file_path(self.root.path())
    }

    fn config(&self) -> Config {
        crate::config::load_from_path(&self.path()).unwrap()
    }

    async fn create(&self, body: Value) -> AppResult<StatusCode> {
        let body = Json(serde_json::from_value(body).unwrap());
        let created = agents_crud::create_agent(State(self.state.clone()), body);
        let (status, _) = await_within(created, WAIT_CAP).await?;
        Ok(status)
    }

    async fn patch(&self, id: &str, body: Value) -> AppResult<StatusCode> {
        let id = axum::extract::Path(id.to_owned());
        let body = Json(serde_json::from_value(body).unwrap());
        let updated = agents_crud::update_agent(State(self.state.clone()), id, body);
        let (status, _) = await_within(updated, WAIT_CAP).await?;
        Ok(status)
    }

    async fn delete(&self, id: &str) -> AppResult<StatusCode> {
        let id = axum::extract::Path(id.to_owned());
        let deleted = agents_crud::delete_agent(State(self.state.clone()), id);
        let (status, _) = await_within(deleted, WAIT_CAP).await?;
        Ok(status)
    }

    async fn boot(&self) {
        let agents = self.config().agents;
        let sync = crate::db::postgres::sync_agents_from_config_pg(&self.pool, &agents);
        assert_eq!(await_within(sync, WAIT_CAP).await, Ok(agents.len()));
    }

    async fn rows(&self) -> Vec<Value> {
        let rows = sqlx::query_scalar(
            "SELECT jsonb_build_array(id, name, name_ko, provider, description, sprite_number, status)
             FROM agents ORDER BY id",
        );
        await_within(rows.fetch_all(&self.pool), WAIT_CAP)
            .await
            .unwrap()
    }

    fn refuse_writes(&self) -> String {
        let saved = std::fs::read_to_string(self.path()).unwrap();
        let mut yaml: serde_yaml::Value = serde_yaml::from_str(&saved).unwrap();
        let unsaved = "{id: unsaved, name: Unsaved, channels: {future: {model: only-in-the-file}}}";
        let agents = yaml["agents"].as_sequence_mut().unwrap();
        agents.push(serde_yaml::from_str(unsaved).unwrap());
        let refused = serde_yaml::to_string(&yaml).unwrap();
        std::fs::write(self.path(), &refused).unwrap();
        refused
    }

    async fn close(self) {
        await_within(self.pool.close(), WAIT_CAP).await;
        await_within(self.db.drop(), WAIT_CAP).await;
    }
}

#[tokio::test]
async fn an_edited_agent_survives_restarts_and_a_failed_config_write_changes_nothing_pg() {
    let agents = Definitions::open("agent edit").await;
    let create = json!({"id": AGENT, "name": "Wizard", "discord_channel_id": CHANNEL});
    agents.create(create).await.unwrap();
    let edit = json!({"name": "Edited", "name_ko": "고친 이름", "provider": "codex", "description": "kept", "sprite_number": 7});
    agents.patch(AGENT, edit).await.unwrap();
    let expected = [json!([
        AGENT,
        "Edited",
        "고친 이름",
        "codex",
        "kept",
        7,
        "idle"
    ])];
    assert_eq!(agents.rows().await, expected);
    for _ in 0..2 {
        agents.boot().await;
        assert_eq!(agents.rows().await, expected);
    }

    let refused = agents.refuse_writes();
    let lost = agents.patch(AGENT, json!({"name": "Lost"})).await;
    let error = lost.unwrap_err();
    assert!(error.message().contains("typed section agents"), "{error}");
    assert_eq!(agents.rows().await, expected);
    assert_eq!(std::fs::read_to_string(agents.path()).unwrap(), refused);
    agents.close().await;
}

#[tokio::test]
async fn a_deleted_agent_stays_deleted_after_a_restart_and_its_id_can_be_used_again_pg() {
    let agents = Definitions::open("agent delete").await;
    let create = json!({"id": AGENT, "name": "Wizard", "discord_channel_id": CHANNEL});
    agents.create(create.clone()).await.unwrap();
    agents.delete(AGENT).await.unwrap();
    assert!(!agents.config().agents.iter().any(|a| a.id == AGENT));
    agents.boot().await;
    assert!(agents.rows().await.is_empty());
    agents.create(create).await.unwrap();

    let stored = agents.rows().await;
    let refused = agents.refuse_writes();
    let error = agents.delete(AGENT).await.unwrap_err();
    assert!(error.message().contains("typed section agents"), "{error}");
    assert_eq!(agents.rows().await, stored);
    assert_eq!(std::fs::read_to_string(agents.path()).unwrap(), refused);
    agents.close().await;
}

fn onboarding_commands(root: &Path) -> [TestEnvVarGuard; 2] {
    let cli = root.join(if cfg!(windows) {
        "claude.cmd"
    } else {
        "claude"
    });
    let socket = root.join("hc.sock");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = r#"#!/bin/sh
case "$*" in
    --version) echo 1.6.4 ;;
    "auth status"|ls) exit 0 ;;
    *) exit 2 ;;
esac
"#;
        std::fs::write(&cli, script).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        crate::services::session_host::registry::use_core_binary_for_test(
            root.join("hc"),
            cli.clone(),
        );
    }
    #[cfg(windows)]
    std::fs::write(
        &cli,
        "@echo off\r\nif \"%1\"==\"--version\" echo 1.6.4\r\nexit /b 0\r\n",
    )
    .unwrap();
    [
        TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &cli),
        TestEnvVarGuard::set_path_after_shared_test_env_lock("HC_SOCKET", &socket),
    ]
}

async fn add_agent(route: &str, state: AppState, id: String, channel: String) -> StatusCode {
    match route {
        "setup" => {
            let body = AgentSetupBody {
                channel_id: channel,
                dry_run: false,
                ..body(Path::new("template.md"), &id)
            };
            setup_agent(State(state), Json(body)).await.0
        }
        "duplicate" => {
            let body = json!({"new_agent_id": id, "channel_id": channel});
            let body = Json(serde_json::from_value(body).unwrap());
            let source = axum::extract::Path("source".to_owned());
            agents_crud::duplicate_agent(State(state), source, body)
                .await
                .map_or_else(|error| error.status(), |(status, _)| status)
        }
        _ => {
            let mapping = json!({"channel_id": channel, "channel_name": id, "role_id": id});
            let body = json!({"token": "fixture", "guild_id": "1", "channels": [mapping]});
            let body = Json(serde_json::from_value(body).unwrap());
            let (status, Json(reply)) =
                super::super::onboarding::complete(State(state), body).await;
            let reply = json!(reply);
            assert_eq!(
                reply["agents_created"], 1,
                "{id}: {status} {}",
                reply["error"]
            );
            status
        }
    }
}

#[tokio::test]
async fn a_delete_during_a_setup_duplicate_or_onboarding_is_not_undone_pg() {
    let agents = Definitions::open("agent delete overlap").await;
    let source = json!({"id": "source", "name": "Source"});
    agents.create(source).await.unwrap();
    for prompt in ["template.md", "config/agents/source/IDENTITY.md"] {
        let prompt = agents.root.path().join(prompt);
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(prompt, "prompt").unwrap();
    }
    await_within(check_overlapping_deletes(&agents), WAIT_CAP).await;
    agents.close().await;
}

async fn check_overlapping_deletes(agents: &Definitions) {
    let single = agents.db.connect_and_migrate_with_max_connections(1);
    let single = await_within(single, WAIT_CAP).await;
    let state = pg_route_state(single.clone(), None);
    let mut channel = 400;
    for route in ["setup", "duplicate", "onboarding"] {
        let _commands = (route == "onboarding").then(|| onboarding_commands(agents.root.path()));
        for turns in 0.. {
            let [old, new] = ["old", "new"].map(|age| format!("{route}-{turns}-{age}"));
            let create = json!({"id": old, "name": old});
            agents.create(create).await.unwrap();
            channel += 1;
            let request = add_agent(route, state.clone(), new.clone(), channel.to_string());
            let mut request = Box::pin(request);
            let connection = await_within(single.acquire(), WAIT_CAP).await;
            let mut connection = Some(connection.unwrap());
            assert!(futures::poll!(&mut request).is_pending());
            let mut finished = None;
            for _ in 0..turns {
                drop(connection.take());
                tokio::select! {
                    biased;
                    status = &mut request => finished = Some(status),
                    next = single.acquire() => connection = Some(next.unwrap()),
                }
                if finished.is_some() {
                    break;
                }
            }
            assert_eq!(agents.delete(&old).await.unwrap(), StatusCode::OK, "{old}");
            let new_exists = match agents.delete(&new).await {
                Ok(StatusCode::OK) => false,
                Err(error) if finished.is_none() && error.status() == StatusCode::NOT_FOUND => true,
                result => panic!("{new}: unexpected delete result {result:?}"),
            };
            drop(connection);
            let overlapped = finished.is_none();
            let status = match finished {
                Some(status) => status,
                None => await_within(request, WAIT_CAP).await,
            };
            assert!(status.is_success(), "{new}: {status}");
            let (config, rows) = (agents.config().agents, agents.rows().await);
            for (id, expected) in [(old, false), (new, new_exists)] {
                assert_eq!(
                    config.iter().any(|agent| agent.id == id),
                    expected,
                    "config: {id}"
                );
                assert_eq!(
                    rows.iter().any(|row| row[0] == id.as_str()),
                    expected,
                    "DB: {id}"
                );
            }
            if !overlapped {
                break;
            }
        }
    }
    await_within(single.close(), WAIT_CAP).await;
}

#[tokio::test]
async fn a_refused_edit_leaves_the_prompt_file_alone_pg() {
    let agents = Definitions::open("refused prompt edit").await;
    let create = json!({"id": AGENT, "name": "Wizard", "discord_channel_id": CHANNEL});
    agents.create(create).await.unwrap();
    let row = sqlx::query("INSERT INTO agents (id, name) VALUES ('retired', 'Retired')");
    await_within(row.execute(&agents.pool), WAIT_CAP)
        .await
        .unwrap();
    let prompt =
        |id: &str| crate::services::agent_prompt::resolve_agent_prompt_path(id, None).unwrap();
    for id in [AGENT, "retired"] {
        std::fs::create_dir_all(prompt(id).parent().unwrap()).unwrap();
        std::fs::write(prompt(id), "before").unwrap();
    }
    let refused = async |id: &str, mut edit: Value| {
        edit["prompt_content"] = json!("after");
        let error = agents.patch(id, edit).await.unwrap_err();
        assert_eq!(
            std::fs::read_to_string(prompt(id)).unwrap(),
            "before",
            "{error}"
        );
        error.status()
    };
    let unknown = json!({"provider": "no-such-provider"});
    assert_eq!(refused(AGENT, unknown).await, StatusCode::BAD_REQUEST);
    let cleared = json!({"discord_channel_cc": ""});
    assert_eq!(refused(AGENT, cleared).await, StatusCode::BAD_REQUEST);
    let profile = json!({"auth_profile": 7});
    assert_eq!(refused(AGENT, profile).await, StatusCode::BAD_REQUEST);
    let undefined = json!({"name": "Renamed"});
    assert_eq!(refused("retired", undefined).await, StatusCode::NOT_FOUND);
    agents.refuse_writes();
    let unsaved = json!({"name": "Lost"});
    let status = refused(AGENT, unsaved).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    agents.close().await;
}

#[tokio::test]
async fn an_agent_without_a_definition_refuses_definition_edits_pg() {
    let agents = Definitions::open("agent without definition").await;
    let row = sqlx::query("INSERT INTO agents (id, name) VALUES ('retired', 'Retired')");
    await_within(row.execute(&agents.pool), WAIT_CAP)
        .await
        .unwrap();
    let stored = agents.rows().await;
    for edit in [
        json!({"name": "Renamed", "description": "half"}),
        json!({"provider": "no-such-provider"}),
        json!({"discord_channel_cc": CHANNEL}),
    ] {
        let error = agents.patch("retired", edit).await.unwrap_err();
        assert_eq!(error.status(), StatusCode::NOT_FOUND, "{error}");
        assert_eq!(agents.rows().await, stored);
    }
    let note = json!({"description": "kept", "sprite_number": 7});
    agents.patch("retired", note).await.unwrap();
    let noted = json!(["retired", "Retired", null, "claude", "kept", 7, "idle"]);
    assert_eq!(agents.rows().await, [noted]);
    agents.close().await;
}

#[tokio::test]
async fn a_provider_change_moves_the_only_channel_and_keeps_several_pg() {
    use crate::services::channel_roles::config_projection::{
        find_channel_binding, role_projection_from_channel,
    };
    let agents = Definitions::open("agent provider").await;
    let single = json!({"id": AGENT, "name": "Single", "discord_channel_id": CHANNEL});
    agents.create(single).await.unwrap();
    let pair = json!({"id": "pair", "name": "Pair", "discord_channel_cc": "201", "discord_channel_cdx": "202"});
    agents.create(pair).await.unwrap();
    let mut config = agents.config();
    let mut channel = config.agents[0].channels.get("claude").unwrap().clone();
    channel.provider = Some("claude".into());
    channel.model = Some("claude-only".into());
    channel.workspace = Some("/srv/kept".into());
    config.agents[0].channels.insert("claude", channel);
    crate::config::save_to_path(&agents.path(), &config).unwrap();

    for id in [AGENT, "pair"] {
        let provider = json!({"name": "Codex", "cli_provider": "codex"});
        agents.patch(id, provider).await.unwrap();
    }
    let config = agents.config();
    let role = |channel: &str| {
        let channel = poise::serenity_prelude::ChannelId::new(channel.parse().unwrap());
        let (agent, key, channel) = find_channel_binding(&config, channel, None).unwrap();
        let role = role_projection_from_channel(agent, key, channel);
        (role.provider.unwrap(), role.model, channel.workspace())
    };
    let kept = Some("/srv/kept".to_owned());
    assert_eq!(role(CHANNEL), (ProviderKind::Codex, None, kept));
    assert_eq!(role("201"), (ProviderKind::Claude, None, None));
    assert_eq!(role("202"), (ProviderKind::Codex, None, None));
    let stored = crate::db::agents::load_agent_channel_bindings_pg(&agents.pool, AGENT);
    let stored = await_within(stored, WAIT_CAP).await.unwrap().unwrap();
    assert_eq!(
        stored.provider_for_channel(|channel| channel == CHANNEL),
        Some(ProviderKind::Codex)
    );
    agents.close().await;
}

#[tokio::test]
async fn concurrent_edits_of_two_agents_are_both_kept_pg() {
    let agents = Definitions::open("concurrent agent edits").await;
    for id in ["first", "second"] {
        agents.create(json!({"id": id, "name": id})).await.unwrap();
    }
    let (first, second) = tokio::join!(
        agents.patch("first", json!({"name": "First edited"})),
        agents.patch("second", json!({"name": "Second edited"})),
    );
    assert!(first.is_ok() && second.is_ok(), "{first:?} {second:?}");
    let expected = ["First edited", "Second edited"];
    let config = agents.config().agents;
    let names: Vec<_> = config.iter().map(|agent| agent.name.as_str()).collect();
    assert_eq!(names, expected);
    agents.boot().await;
    let rows = agents.rows().await;
    let names: Vec<_> = rows.iter().map(|row| row[1].as_str().unwrap()).collect();
    assert_eq!(names, expected);
    agents.close().await;
}

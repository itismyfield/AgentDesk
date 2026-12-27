use super::super::agents_crud;
use super::super::api_transport_tests::pg_route_state;
use super::*;
use crate::config::test_env::TestRuntimeRootGuard;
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
        let sync =
            crate::services::settings::startup::sync_agents_from_config_pg(&self.pool, &agents);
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
            use crate::services::onboarding::{
                plan_completion, save_existing_for_test as save_completion,
            };
            let mapping = json!({"channel_id": channel, "channel_name": id, "role_id": id});
            let body = json!({"token": "fixture", "guild_id": "1", "channels": [mapping]});
            let body = serde_json::from_value(body).unwrap();
            let plan = plan_completion(&state.config, &body).unwrap_or_else(|(status, reply)| {
                panic!("{id}: {status} {}", json!(reply)["error"])
            });
            let (status, reply) = save_completion(state.pg_pool_ref().unwrap(), plan)
                .await
                .unwrap_or_else(std::convert::identity);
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
    let single = agents.db.connect_and_migrate_with_max_connections(1);
    let single = await_within(single, WAIT_CAP).await;
    let state = pg_route_state(single.clone(), None);
    let mut channel = 400;
    let mut undone = Vec::new();
    for route in ["setup", "duplicate", "onboarding"] {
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
            let mut deleted = Vec::new();
            for id in [old, new.clone()] {
                if agents.delete(&id).await.is_ok() {
                    deleted.push(id);
                }
            }
            drop(connection);
            let overlapped = finished.is_none();
            let status = match finished {
                Some(status) => status,
                None => await_within(request, WAIT_CAP).await,
            };
            let (config, rows) = (agents.config().agents, agents.rows().await);
            deleted.retain(|id| {
                config.iter().any(|agent| agent.id == *id)
                    || rows.iter().any(|row| row[0] == id.as_str())
            });
            undone.extend(deleted);
            if !status.is_success() {
                undone.push(format!("{new}: {status}"));
            }
            if !overlapped {
                break;
            }
        }
    }
    assert_eq!(undone, Vec::<String>::new());
    await_within(single.close(), WAIT_CAP).await;
    agents.close().await;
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

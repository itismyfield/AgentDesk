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
    _switch: Option<crate::config_live_reload::TestLiveGuard>,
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
            _switch: None,
            root,
            db,
            pool,
            state,
        }
    }

    async fn switching(label: &str) -> Self {
        let mut fixture = Self::open(label).await;
        fixture._switch = Some(crate::config_live_reload::enable_channel_ai_switch_for_test());
        fixture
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
async fn renaming_a_switched_agent_keeps_its_configured_ai_pg() {
    use crate::server::routes::agents_turn_target::resolve_agent_turn_target;
    use crate::services::routines::provider_choice::{AgentProviderChannels, ProviderChoice};
    use ProviderKind::{Claude, Codex};
    let agents = Definitions::switching("rename switched").await;
    agents
        .create(json!({"id": AGENT, "name": "Wizard", "discord_channel_cc": CHANNEL}))
        .await
        .unwrap();
    let mut config = agents.config();
    let mut channel = config.agents[0].channels.get("claude").unwrap().clone();
    channel.model = Some("claude-only".into());
    channel.reasoning_effort = Some("high".into());
    config.agents[0].channels.insert("claude", channel);
    crate::config::save_to_path(&agents.path(), &config).unwrap();
    let id: u64 = CHANNEL.parse().unwrap();
    crate::db::agents::channel_ai(&agents.pool, id, id, &Claude, Some(&Codex))
        .await
        .unwrap();
    crate::db::agents::finish_switch(&agents.pool, id, &Claude, &Codex)
        .await
        .unwrap();
    let channels = AgentProviderChannels::load(&agents.pool, AGENT)
        .await
        .unwrap();
    for (provider, expected) in [(None, Codex), (Some("claude"), Claude)] {
        let choice = ProviderChoice {
            provider: provider.map(str::to_owned),
            model: None,
        };
        let route = channels.route(AGENT, &choice).unwrap();
        assert_eq!(route.provider, expected);
        assert_eq!(route.channel, CHANNEL);
        assert_eq!(
            channels.registered_parent(id, Some(&expected)),
            Some((expected.clone(), CHANNEL.into()))
        );
        let target = resolve_agent_turn_target(&agents.pool, None, AGENT, provider, None)
            .await
            .unwrap();
        assert_eq!((target.provider, target.channel_id), (expected, id));
    }
    let (_, Json(shown)) = agents_crud::get_agent(
        State(agents.state.clone()),
        axum::extract::Path(AGENT.to_owned()),
    )
    .await
    .unwrap();
    let shown = serde_json::to_value(shown).unwrap();
    assert_eq!(shown["agent"]["cli_provider"], "codex");
    assert_eq!(shown["agent"]["provider"], "claude");
    let form = json!({"name": "Renamed", "cli_provider": shown["agent"]["provider"]});
    agents.patch(AGENT, form).await.unwrap();
    let saved = agents.config();
    assert_eq!(saved.agents[0].provider, "claude");
    let channel = saved.agents[0].channels.get("claude").unwrap();
    assert_eq!(channel.model.as_deref(), Some("claude-only"));
    assert_eq!(channel.reasoning_effort.as_deref(), Some("high"));
    agents.close().await;
}

#[tokio::test]
async fn codex_only_registration_and_execution_lookup_agree_pg() {
    use crate::domain::agent_handoff::AgentHandoffChannelKind;
    use crate::services::{chat::handoff::handoff_channel, cluster::agent_execution_node};
    let fixture = Definitions::open("codex registration").await;
    let request = json!({"id":"solo", "name":"Solo", "discord_channel_cdx": CHANNEL});
    let (_, Json(created)) = agents_crud::create_agent(
        State(fixture.state.clone()),
        Json(serde_json::from_value(request).unwrap()),
    )
    .await
    .unwrap();
    let registered = serde_json::to_value(created).unwrap();
    let bindings = agents::load_agent_channel_bindings_pg(&fixture.pool, "solo")
        .await
        .unwrap()
        .unwrap();
    let (_, provider, channel) =
        handoff_channel(&bindings, "solo", AgentHandoffChannelKind::Cc).unwrap();
    assert_eq!(provider, ProviderKind::Codex);
    assert_eq!(channel.to_string(), CHANNEL);
    assert!(
        agent_execution_node::set(
            &fixture.pool,
            "solo",
            &agent_execution_node::AgentExecutionNode {
                default_node_id: Some("worker".into())
            }
        )
        .await
        .unwrap()
    );
    assert_eq!(
        agent_execution_node::for_channel(&fixture.pool, CHANNEL)
            .await
            .unwrap()
            .as_deref(),
        Some("worker")
    );
    assert_eq!(registered["agent"]["provider"], "codex");
    fixture.close().await;
}

#[tokio::test]
async fn setup_restores_files_when_commit_is_rejected_pg() {
    let agents = Definitions::open("setup commit").await;
    agents
        .create(json!({"id": "existing", "name": "Existing"}))
        .await
        .unwrap();
    let original = std::fs::read(agents.path()).unwrap();
    let root = agents.root.path();
    std::fs::write(root.join("template.md"), "prompt").unwrap();
    std::fs::create_dir_all(crate::runtime_layout::managed_skills_root(root).join("review"))
        .unwrap();
    let manifest = crate::runtime_layout::managed_skills_manifest_path(root);
    let skills = std::fs::read(&manifest).ok();
    sqlx::raw_sql(
        "CREATE FUNCTION reject_setup() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN RAISE EXCEPTION 'setup commit refused'; END $$;
        CREATE CONSTRAINT TRIGGER refuse_setup AFTER INSERT ON agents
        DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_setup()",
    )
    .execute(&agents.pool)
    .await
    .unwrap();
    let request = AgentSetupBody {
        skills: vec!["review".into()],
        dry_run: false,
        ..body(Path::new("template.md"), "rejected")
    };
    let (status, Json(report)) = setup_agent(State(agents.state.clone()), Json(request)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        report
            .errors
            .iter()
            .any(|e| e.message.contains("setup commit refused"))
    );
    assert_eq!(std::fs::read(agents.path()).unwrap(), original);
    assert_eq!(std::fs::read(manifest).ok(), skills);
    assert!(!root.join("workspaces/rejected").exists());
    assert!(
        !crate::runtime_layout::managed_agents_root(root)
            .join("rejected/IDENTITY.md")
            .exists()
    );
    assert!(report.rolled_back.iter().any(|r| r.step == CONFIG));
    agents.close().await;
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
async fn a_provider_change_moves_the_only_channel_and_keeps_several_pg() {
    use crate::db::agents::{channel_ai, channel_selection, finish_switch};
    use crate::domain::provider::ProviderKind::{Claude, Codex};

    use crate::services::channel_roles::config_projection::{
        find_channel_binding, role_projection_from_channel,
    };
    let agents = Definitions::switching("agent provider").await;
    let single = json!({"id": AGENT, "name": "Single", "discord_channel_id": CHANNEL});
    agents.create(single).await.unwrap();
    let pair = json!({"id": "pair", "name": "Pair", "discord_channel_cc": "201", "discord_channel_cdx": "202"});
    agents.create(pair).await.unwrap();
    let mut config = agents.config();
    let live = crate::config_live_reload::current().unwrap();
    config.discord.channel_ai_switch = live.discord.channel_ai_switch.clone();
    let mut channel = config.agents[0].channels.get("claude").unwrap().clone();
    channel.provider = Some("claude".into());
    channel.model = Some("claude-only".into());
    channel.workspace = Some("/srv/kept".into());
    config.agents[0].channels.insert("claude", channel);
    crate::config::save_to_path(&agents.path(), &config).unwrap();

    let id = CHANNEL.parse::<u64>().unwrap();
    assert_eq!(
        channel_ai(&agents.pool, id, id, &Claude, None)
            .await
            .unwrap(),
        Claude
    );
    for id in [AGENT, "pair"] {
        let provider = json!({"name": "Codex", "cli_provider": "codex"});
        agents.patch(id, provider).await.unwrap();
    }
    assert_eq!(
        channel_selection(&agents.pool, id).await.unwrap(),
        Some((Codex, Some(Claude)))
    );
    agents.boot().await;
    assert_eq!(
        channel_selection(&agents.pool, id).await.unwrap(),
        Some((Codex, Some(Claude)))
    );
    finish_switch(&agents.pool, id, &Claude, &Codex)
        .await
        .unwrap();
    let config = agents.config();
    let role = |channel: &str| {
        let channel = crate::domain::ids::ChannelId::new(channel.parse().unwrap());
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
    channel_ai(&agents.pool, id, id, &Codex, Some(&Claude))
        .await
        .unwrap();
    finish_switch(&agents.pool, id, &Codex, &Claude)
        .await
        .unwrap();
    agents.boot().await;
    assert_eq!(
        channel_selection(&agents.pool, id).await.unwrap(),
        Some((Claude, None))
    );
    agents
        .patch(AGENT, json!({"name":"Renamed"}))
        .await
        .unwrap();
    assert_eq!(
        channel_selection(&agents.pool, id).await.unwrap(),
        Some((Claude, None))
    );
    agents
        .patch(AGENT, json!({"cli_provider":"codex"}))
        .await
        .unwrap();
    assert_eq!(
        channel_selection(&agents.pool, id).await.unwrap(),
        Some((Codex, Some(Claude)))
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

#[tokio::test]
async fn new_agents_without_an_ai_follow_the_default_or_a_registered_ai_pg() {
    let mut agents = Definitions::open("default registered").await;
    agents._switch = Some(crate::config_live_reload::test_live_guard_after_shared_test_env_lock());
    let source = json!({"id": "source", "name": "Source"});
    agents.create(source).await.unwrap();
    sqlx::query("UPDATE agents SET provider = NULL WHERE id = 'source'")
        .execute(&agents.pool)
        .await
        .unwrap();
    let prompt = agents.root.path().join("config/agents/source/IDENTITY.md");
    std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    std::fs::write(prompt, "prompt").unwrap();
    let mut wrong = Vec::new();
    for (row, (default, registered, used, expected)) in [
        (Some("codex"), &["claude", "antigravity"][..], 2, "codex"),
        (None, &["claude", "codex"][..], 2, "claude"),
        (None, &["codex"][..], 1, "codex"),
        (None, &["codex"][..], 0, "codex"),
        (None, &["antigravity"][..], 1, "antigravity"),
        (None, &["antigravity", "codex"][..], 2, "codex"),
        (None, &[][..], 0, "claude"),
    ]
    .into_iter()
    .enumerate()
    {
        let slots: serde_json::Map<_, _> = registered
            .iter()
            .map(|ai| (ai.to_string(), json!({"provider": ai})))
            .collect();
        let channels: serde_json::Map<_, _> = registered
            .iter()
            .take(used)
            .enumerate()
            .map(|(index, ai)| (ai.to_string(), json!({"id": format!("90{index}")})))
            .collect();
        let live = json!({
            "server": {},
            "discord": {"bots": slots},
            "onboarding": {"default_provider": default},
            "agents": [{"id": "live", "name": "Live", "channels": channels}],
        });
        crate::config_live_reload::install(serde_json::from_value(live).unwrap());
        let case = format!("{default:?} {registered:?} used={used}");
        let chosen = crate::config_live_reload::default_channel_provider();
        assert_eq!(chosen, ProviderKind::from_str(expected), "{case}");
        for (route, channel) in [("create", 1000 + row), ("duplicate", 2000 + row)] {
            let id = format!("{route}-{row}");
            let channel = channel.to_string();
            let status = if route == "create" {
                let new = json!({"id": id, "name": "New", "discord_channel_id": channel});
                agents.create(new).await.unwrap()
            } else {
                add_agent(route, agents.state.clone(), id.clone(), channel.clone()).await
            };
            assert_eq!(status, StatusCode::CREATED, "{case} {route}");
            let bindings = agents::load_agent_channel_bindings_pg(&agents.pool, &id)
                .await
                .unwrap()
                .unwrap();
            let owner = bindings.provider_for_channel(|bound| bound == channel);
            let saved = agents.config();
            let saved = saved.agents.iter().find(|agent| agent.id == id).unwrap();
            if owner != chosen || saved.provider != expected {
                wrong.push(format!("{case} {route}: {owner:?} {}", saved.provider));
            }
        }
    }
    let named = json!({"id": "named", "name": "Named", "discord_channel_cc": "3000"});
    crate::config_live_reload::install(
        serde_json::from_value(json!({
            "server": {}, "onboarding": {"default_provider": "codex"}
        }))
        .unwrap(),
    );
    agents.create(named).await.unwrap();
    let saved = agents.config();
    let named = saved.agents.iter().find(|agent| agent.id == "named");
    assert_eq!(named.unwrap().provider, "claude");
    assert!(wrong.is_empty(), "{wrong:#?}");
    agents.close().await;
}

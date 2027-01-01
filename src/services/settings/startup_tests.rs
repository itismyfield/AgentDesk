use super::{apply_kv_seed_actions, startup_reseed, startup_reseed_with_warmup_pool};
use crate::config::{ClusterRole, Config};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::logging::tests::capture_logs_with_default_filter;
use crate::services::settings::{KvSeedAction, join};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::{runtime::Handle, task::block_in_place};

const PROJECT_ORG: &str = "version: 1
agents: {}
shared_prompt: private-fixture
provider_auth_profiles:
  build: {provider: claude, cswap_account: builder}
  review: {provider: claude, cswap_account: reviewer}
provider_auth_fallbacks:
  claude: {project_profiles: [build, review]}
";

#[test]
fn join_document_excludes_secrets_and_access_controls() {
    let dir = tempfile::tempdir().unwrap();
    let org = dir.path().join("org.yaml");
    std::fs::write(&org, PROJECT_ORG).unwrap();
    let mut hub = Config::default();
    hub.server.auth_token = Some("private-fixture".into());
    hub.discord.owner_id = Some(7001);
    let bot = hub.discord.bots.entry("claude".into()).or_default();
    bot.token = Some("private-fixture".into());
    bot.auth.allowed_user_ids = Some(vec![7002]);
    bot.auth.allowed_bot_ids = Some(vec![7003]);
    hub.agents = serde_yaml::from_str(
        "- id: worker\n  name: Worker\n  channels:\n    claude: {id: '123', owner_id: 7004, o_home: private-fixture}",
    ).unwrap();
    hub.workspaces = serde_yaml::from_str(
        "lab: {name: Lab, decision_agent: worker, nodes: [runner], tools_dir: tools}",
    )
    .unwrap();
    let text = join::document(&hub, &org).unwrap();
    for field in [
        "token",
        "private-fixture",
        "allowed_user_ids",
        "allowed_bot_ids",
        "owner_id",
        "7001",
        "7002",
        "7003",
        "7004",
    ] {
        assert!(!text.contains(field), "{field}");
    }
    let data: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        data["profiles"],
        serde_json::json!([["build", "builder"], ["review", "reviewer"]])
    );
    assert_eq!(data["agents"][0]["channels"]["claude"]["id"], "123");
    hub.workspaces.get_mut("lab").unwrap().tools = serde_json::from_value(serde_json::json!({
        "run": {"argv": ["run", "@input", "{ \"mode\": \"fast\" }"]}
    }))
    .unwrap();
    let shared = join::document(&hub, &org).unwrap();
    let data: serde_json::Value = serde_json::from_str(&shared).unwrap();
    assert_eq!(
        data["workspaces"]["lab"]["tools"]["run"]["argv"][2],
        "{ \"mode\": \"fast\" }"
    );
    for args in [
        vec!["run", "--password", "private-fixture"],
        vec!["run", r#"{ "token": "private-fixture" }"#],
    ] {
        let tools = &mut hub.workspaces.get_mut("lab").unwrap().tools;
        tools.get_mut("run").unwrap().argv = args.into_iter().map(str::to_owned).collect();
        let error = join::document(&hub, &org).unwrap_err();
        assert!(error.contains("workspaces.lab.tools.run.argv"));
        assert!(!error.contains("private-fixture"));
    }
}

#[test]
fn join_notice_lists_only_absent_channel_directories() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("absent");
    let mut hub = Config::default();
    hub.workspaces = serde_yaml::from_str(
        "lab: {name: Lab, decision_agent: worker, nodes: [runner], tools_dir: tools}",
    )
    .unwrap();
    hub.agents = serde_json::from_value(serde_json::json!([{
        "id": "worker", "name": "Worker",
        "channels": {
            "codex": {"id": "101", "workspace": dir.path()},
            "claude": {"id": "102", "workspace": absent},
            "agy": {"id": "103"}
        }
    }]))
    .unwrap();
    let text = join::document(&hub, &dir.path().join("org.yaml")).unwrap();
    let settings: join::JoinSettings = serde_json::from_str(&text).unwrap();
    assert_eq!(
        settings.missing_dirs().collect::<Vec<_>>(),
        [absent.to_str().unwrap()]
    );
}

#[test]
fn join_notice_lists_only_missing_login_names() {
    let dir = tempfile::tempdir().unwrap();
    let org = dir.path().join("org.yaml");
    std::fs::write(&org, PROJECT_ORG).unwrap();
    let settings: join::JoinSettings =
        serde_json::from_str(&join::document(&Config::default(), &org).unwrap()).unwrap();
    let accounts: Vec<_> = serde_json::from_value(serde_json::json!([
        {"alias": "builder"}, {"number": 2}, {"alias": "reviewer"}
    ]))
    .unwrap();
    let notice = settings.missing_message(&accounts[..2]).unwrap();
    assert_eq!(
        notice,
        "이 컴퓨터에 다음 이름의 cswap 로그인이 필요합니다: reviewer"
    );
    assert!(!notice.contains('@'));
    assert!(settings.missing_message(&accounts).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn runner_startup_imports_only_the_assigned_workspace_agent_pg() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    let hub: Config = serde_yaml::from_str(
        "server: {}
cluster: {enabled: true, role: hub}
agents:
  - {id: worker, name: Worker, channels: {claude: {aliases: [work]}}}
  - {id: family, name: Family, channels: {claude: '421'}}
  - {id: assistant, name: Assistant, kind: secretary, channels: {claude: '422'}}
workspaces:
  lab: {name: Lab, decision_agent: worker, nodes: [other, runner], tools_dir: tools}
  home: {name: Home, decision_agent: family, nodes: [other], tools_dir: tools}
  private: {name: Private, decision_agent: assistant, tools_dir: tools}
",
    )
    .unwrap();
    startup_reseed(&pool, &hub).await.unwrap();
    join::publish(&pool, &hub).await.unwrap();
    let path = root.path().join("agentdesk.yaml");
    let start = |node: &str| {
        let text = "server: {}
cluster: {enabled: true, role: runner, instance_id: NODE}
agents: [{id: local, name: Local, channels: {codex: '423'}}]
";
        std::fs::write(&path, text.replace("NODE", node)).unwrap();
        let mut runner = crate::config::load_from_path(&path).unwrap();
        let log = capture_logs_with_default_filter(|| {
            let ready = join::prepare_server(&pool, &mut runner);
            block_in_place(|| Handle::current().block_on(ready)).unwrap();
        });
        (runner, log)
    };
    let (_, log) = start("idle");
    assert!(log.contains("배정한 작업 공간이 없습니다") && log.contains("nodes에 idle"));
    let joined = join::read(&pool, "idle").await.unwrap();
    assert!(log.contains(&joined.unassigned_message("idle").unwrap()));
    let (runner, log) = start("runner");
    assert!(!log.contains("작업 공간"), "{log}");
    let saved = crate::config::load_from_path(&path).unwrap();
    assert_eq!(runner.agents, saved.agents);
    assert_eq!(saved.agents.len(), 2);
    assert_eq!(saved.agents[0].id, "local");
    assert_eq!(saved.agents[1], hub.agents[0]);
    assert_eq!(saved.workspaces.len(), 1);
    assert_eq!(saved.workspaces["lab"], hub.workspaces["lab"]);
    pool.close().await;
    database.drop().await;
}

#[tokio::test]
async fn runner_startup_only_adds_missing_execution_settings_pg() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    let mut hub = Config::default();
    hub.cluster.enabled = true;
    hub.cluster.role = ClusterRole::Hub;
    let dir = root.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("org.yaml"), PROJECT_ORG).unwrap();
    startup_reseed(&pool, &hub).await.unwrap();
    join::publish(&pool, &hub).await.unwrap();
    hub.projects.resources.insert("slot".into(), 4);
    hub.projects.resources.insert("extra".into(), 3);
    hub.agents =
        serde_yaml::from_str("[{id: worker, name: Hub}, {id: judge, name: Judge}]").unwrap();
    hub.workspaces = serde_yaml::from_str(
        "lab: {name: Hub, decision_agent: worker, nodes: [runner], tools_dir: tools}\nother: {name: Other, decision_agent: judge, nodes: [runner], tools_dir: tools}",
    ).unwrap();
    join::publish(&pool, &hub).await.unwrap();
    let runner = tempfile::tempdir().unwrap();
    let path = runner.path().join("agentdesk.yaml");
    let org = path.with_file_name("org.yaml");
    std::fs::write(
        &path,
        "server: {}
cluster: {enabled: true, role: runner, instance_id: runner}
projects: {resources: {slot: 1}}
agents: [{id: worker, name: Local}]
workspaces: {lab: {name: Local, decision_agent: worker, tools_dir: local}}
",
    )
    .unwrap();
    let home = crate::services::provider_auth_profile::extra_account_home(
        &crate::domain::provider::ProviderKind::Claude,
        "build",
    )
    .unwrap();
    let personal = serde_json::json!({
        "version": 1, "agents": {},
        "provider_auth_profiles": {"build": {"provider": "claude", "home": home}}
    })
    .to_string();
    crate::services::org_catalog::parse_org_schema(&personal).unwrap();
    for original in ["invalid: [", personal.as_str()] {
        std::fs::write(&org, original).unwrap();
        let mut local = crate::config::load_from_path(&path).unwrap();
        let before = local.clone();
        join::prepare_server(&pool, &mut local).await.unwrap();
        assert_eq!(local, before);
        assert_eq!(crate::config::load_from_path(&path).unwrap(), before);
        assert_eq!(std::fs::read_to_string(&org).unwrap(), original);
    }
    std::fs::write(
        &org,
        "version: 1
agents: {}
provider_auth_profiles:
  build: {provider: claude, cswap_account: local}
provider_auth_fallbacks:
  claude: {project_profiles: [build]}
",
    )
    .unwrap();
    for _ in 0..2 {
        let mut config = crate::config::load_from_path(&path).unwrap();
        join::prepare_server(&pool, &mut config).await.unwrap();
        let saved = crate::config::load_from_path(&path).unwrap();
        assert_eq!(config.workspaces, saved.workspaces);
        assert_eq!(saved.workspaces["lab"].tools_dir, "local");
        assert_eq!(saved.workspaces["other"], hub.workspaces["other"]);
        assert_eq!(saved.projects.resources["slot"], 1);
        assert_eq!(saved.projects.resources["extra"], 3);
        assert_eq!(saved.agents.len(), 2);
        assert_eq!(saved.agents[0].name, "Local");
        assert_eq!(saved.agents[1].id, "judge");
        let doc =
            crate::services::org_catalog::parse_org_schema(&std::fs::read_to_string(&org).unwrap())
                .unwrap();
        assert_eq!(
            doc.provider_auth_fallbacks["claude"].project_profiles,
            ["build"]
        );
        let accounts = doc.provider_auth_profiles.unwrap();
        assert_eq!(accounts["build"].cswap_account.as_deref(), Some("local"));
        assert_eq!(
            accounts["review"].cswap_account.as_deref(),
            Some("reviewer")
        );
    }
    pool.close().await;
    database.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn runner_startup_takes_the_hub_gateway_and_terminal_engine_pg() {
    use crate::services::session_host::registry::use_core_binary_for_test;
    use std::os::unix::fs::PermissionsExt;
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let socket = root.path().join("runner.sock");
    let _socket = root.set_value("HC_SOCKET", socket.to_str().unwrap());
    let binary = root.path().join("fake-core");
    std::fs::write(&binary, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    use_core_binary_for_test(socket.clone(), binary.clone());
    use_core_binary_for_test(root.path().join("hc"), binary);
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    let hub: Config = serde_yaml::from_str(
        "server: {}
cluster: {enabled: true, role: hub, instance_id: hub, gateway_preferred_instance_id: hub}
session_hosts: {herdr_core: {default_endpoint: main, endpoints: {main: {execution_node: hub, socket_path: /hub/hc.sock}}}}
agents: [{id: worker, name: Worker, channels: {codex: '431'}}]
workspaces: {lab: {name: Lab, decision_agent: worker, nodes: [runner], tools_dir: tools}}
",
    )
    .unwrap();
    startup_reseed(&pool, &hub).await.unwrap();
    join::publish(&pool, &hub).await.unwrap();
    let path = root.path().join("agentdesk.yaml");
    let start = async |extra: &str| {
        let text = "server: {}\ncluster: {enabled: true, role: runner, instance_id: runner";
        std::fs::write(&path, format!("{text}{extra}\n")).unwrap();
        for _ in 0..2 {
            let mut runner = crate::config::load_from_path(&path).unwrap();
            join::prepare_server(&pool, &mut runner).await.unwrap();
        }
        crate::config::load_from_path(&path).unwrap()
    };
    let joined = start("}").await;
    assert_eq!(joined.cluster.preferred_node().as_deref(), Some("hub"));
    let core = &joined.session_hosts.herdr_core;
    let engine = &core.endpoints[core.default_endpoint.as_ref().unwrap()];
    assert_eq!(engine.execution_node, "runner");
    assert_eq!(engine.socket_path, socket);
    assert_eq!(core.endpoints.len(), 1);
    let kept = start(", gateway_preferred_instance_id: local}\nsession_hosts: {herdr_core: {endpoints: {own: {execution_node: runner, socket_path: /own/hc.sock}}}}").await;
    assert_eq!(kept.cluster.preferred_node().as_deref(), Some("local"));
    let core = &kept.session_hosts.herdr_core;
    assert!(core.default_endpoint.is_none());
    assert_eq!(
        core.endpoints["own"].socket_path.to_str(),
        Some("/own/hc.sock")
    );
    pool.close().await;
    database.drop().await;
}

async fn configuration_snapshot(pool: &PgPool) -> BTreeMap<&'static str, serde_json::Value> {
    let mut snapshot = BTreeMap::new();
    for (table, query) in [
        (
            "kv_meta",
            "SELECT COALESCE(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), '[]'::jsonb) FROM kv_meta t",
        ),
        (
            "agents",
            "SELECT COALESCE(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), '[]'::jsonb) FROM agents t",
        ),
        (
            "github_repos",
            "SELECT COALESCE(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), '[]'::jsonb) FROM github_repos t",
        ),
    ] {
        let rows = sqlx::query_scalar(query)
            .fetch_one(pool)
            .await
            .expect("snapshot shared configuration");
        snapshot.insert(table, rows);
    }
    snapshot
}

async fn kv_value(pool: &PgPool, key: &str) -> Option<String> {
    sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .expect("read fixture KV value")
}

#[tokio::test]
async fn runner_missing_shared_keys_matrix_pg() {
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    let mut config = Config::default();
    config.cluster.enabled = true;
    config.server.port = 41001;
    config.runtime.reset_overrides_on_restart = true;
    config.runtime.rate_limit_warning_pct = Some(89);
    config.github.repos = vec!["fixture/runner-must-not-register".to_string()];
    config.agents.clear();
    let expected_error = "shared configuration is not initialized; start a node configured as \
        cluster.role=hub before starting runner/auto nodes (missing server_port \
        or runtime-config); this node will not seed the shared database";

    for mask in 0..4 {
        sqlx::query("DELETE FROM kv_meta WHERE key IN ('server_port', 'runtime-config')")
            .execute(&pool)
            .await
            .expect("reset shared-key fixture");
        for (bit, key, value) in [(1, "server_port", "31001"), (2, "runtime-config", "{}")] {
            if mask & bit != 0 {
                sqlx::query("INSERT INTO kv_meta (key, value) VALUES ($1, $2)")
                    .bind(key)
                    .bind(value)
                    .execute(&pool)
                    .await
                    .expect("install shared-key fixture");
            }
        }
        let before = configuration_snapshot(&pool).await;
        for role in [ClusterRole::Runner, ClusterRole::Auto] {
            config.cluster.role = role;
            let result = startup_reseed(&pool, &config).await;
            if mask == 3 {
                result.expect("both hub-owned shared keys permit runner startup");
            } else {
                assert_eq!(
                    result.expect_err("every missing shared-key combination refuses startup"),
                    expected_error
                );
            }
            assert_eq!(
                configuration_snapshot(&pool).await,
                before,
                "runner startup must not seed or delete shared configuration; mask={mask}"
            );
        }
    }
    pool.close().await;
    database.drop().await;
}

#[tokio::test]
async fn warmup_failure_uses_runtime_pool_pg() {
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    let mut config = Config::default();
    config.database.enabled = true;
    config.database.host = "127.0.0.1".to_string();
    config.database.port = 0;
    config.database.dbname = "startup_warmup_connection_must_fail".to_string();
    config.cluster.enabled = true;
    config.cluster.role = ClusterRole::Hub;
    config.server.port = 41002;
    config.github.repos = vec!["fixture/runtime-fallback".to_string()];
    config.agents.clear();

    tokio::time::timeout(
        Duration::from_secs(30),
        startup_reseed_with_warmup_pool(&pool, &config),
    )
    .await
    .expect("warmup failure and fallback remain bounded")
    .expect("failed warmup connection must use the supplied runtime pool");

    assert_eq!(
        kv_value(&pool, "server_port").await.as_deref(),
        Some("41002")
    );
    assert!(kv_value(&pool, "runtime-config").await.is_some());
    let registered: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM github_repos WHERE id = $1)")
            .bind("fixture/runtime-fallback")
            .fetch_one(&pool)
            .await
            .expect("runtime fallback registers the configured repository");
    assert!(registered);
    pool.close().await;
    database.drop().await;
}

#[tokio::test]
async fn seed_failure_propagates_without_warmup_pg() {
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    pool.close().await;
    let mut config = Config::default();
    config.database.enabled = false;

    let error = startup_reseed_with_warmup_pool(&pool, &config)
        .await
        .expect_err("a seed failure must not be converted into successful startup");
    assert!(error.contains("kv_meta"), "{error}");
    assert!(
        error.ends_with(&sqlx::Error::PoolClosed.to_string()),
        "{error}"
    );
    database.drop().await;
}

#[tokio::test]
async fn seed_actions_keep_order_and_partial_writes_pg() {
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    sqlx::query("INSERT INTO kv_meta (key, value) VALUES ('s401-delete', 'original')")
        .execute(&pool)
        .await
        .expect("seed delete fixture");
    sqlx::raw_sql(
        "CREATE TABLE startup_action_events (sequence BIGSERIAL, key TEXT, operation TEXT);
         CREATE FUNCTION record_startup_action() RETURNS trigger LANGUAGE plpgsql AS $$
         DECLARE affected_key TEXT;
         BEGIN
             IF TG_OP = 'DELETE' THEN affected_key := OLD.key;
             ELSE affected_key := NEW.key;
             END IF;
             IF affected_key = 's401-fail' THEN
                 RAISE EXCEPTION 'synthetic seed action failure';
             END IF;
             INSERT INTO startup_action_events (key, operation) VALUES (affected_key, TG_OP);
             RETURN NULL;
         END $$;
         CREATE TRIGGER startup_action_event AFTER INSERT OR UPDATE OR DELETE ON kv_meta
         FOR EACH ROW EXECUTE FUNCTION record_startup_action()",
    )
    .execute(&pool)
    .await
    .expect("install synthetic seed failure and ordering observer");

    let actions = [
        KvSeedAction::Put {
            key: "s401-first".to_string(),
            value: "first".to_string(),
        },
        KvSeedAction::PutIfAbsent {
            key: "s401-first".to_string(),
            value: "must-not-replace".to_string(),
        },
        KvSeedAction::Delete {
            key: "s401-delete".to_string(),
        },
        KvSeedAction::Put {
            key: "s401-fail".to_string(),
            value: "rejected".to_string(),
        },
        KvSeedAction::Put {
            key: "s401-never".to_string(),
            value: "must-not-run".to_string(),
        },
    ];
    let error = apply_kv_seed_actions(&pool, &actions)
        .await
        .expect_err("stop at the first failed action");
    assert!(error.starts_with("upsert kv_meta s401-fail:"), "{error}");
    assert!(error.contains("synthetic seed action failure"), "{error}");
    assert_eq!(
        kv_value(&pool, "s401-first").await.as_deref(),
        Some("first")
    );
    for key in ["s401-delete", "s401-fail", "s401-never"] {
        assert_eq!(kv_value(&pool, key).await, None, "key={key}");
    }
    let events: Vec<(String, String)> =
        sqlx::query_as("SELECT key, operation FROM startup_action_events ORDER BY sequence")
            .fetch_all(&pool)
            .await
            .expect("read committed action ordering");
    assert_eq!(
        events,
        vec![
            ("s401-first".to_string(), "INSERT".to_string()),
            ("s401-delete".to_string(), "DELETE".to_string()),
        ]
    );
    pool.close().await;
    database.drop().await;
}

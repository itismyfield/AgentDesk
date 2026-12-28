use crate::config::session_hosts::{self, BootSessionHosts};
use crate::db::dispatched_sessions::hosted_execution::test_support::{owner, record};
use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
use crate::db::postgres;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::host_observation::HostKind;

fn config(root: &std::path::Path, socket: &str) -> crate::config::Config {
    serde_json::from_value(serde_json::json!({
        "server": {}, "data": {"dir": root.join("data")},
        "cluster": {"instance_id": "test-node"},
        "agents": [{"id": "fixture", "name": "fixture", "channels": {
            "claude": {"id": "41", "runtime": "tui"}, "codex": {"id": "42", "runtime": "tui"}
        }}], "session_hosts": {"herdr_core": {
            "endpoints": {"core": {"execution_node": "test-node", "socket_path": root.join(socket)}},
            "channels": {"41": "core", "42": "core"}
        }}
    })).unwrap()
}

async fn seed(
    pool: &sqlx::PgPool,
    root: &std::path::Path,
    state: HostedState,
    host: HostKind,
    channel: u64,
) {
    let mut previous = owner(&channel.to_string());
    previous.runtime_root = root.display().to_string();
    let mut row = record(&previous, &format!("nonce-{channel}"), state);
    if let Some(launch) = row.launch.as_mut() {
        launch.host = host.as_str().into();
    }
    if let Some(location) = row.location.as_mut() {
        location.host = host.as_str().into();
        location.endpoint_config_key = "core".into();
        location.socket_addr = config(root, "old.sock").session_hosts.herdr_core.endpoints["core"]
            .socket_path
            .display()
            .to_string();
    }
    sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution, instance_id) VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4, 'single-node')")
        .bind(format!("claude/discord_0123456789abcdef/test-node:fixture-{channel}"))
        .bind(&row.owner.discord_token_hash).bind(channel.to_string()).bind(serde_json::to_value(row).unwrap())
        .execute(pool).await.unwrap();
}

async fn hosts_health(config: &crate::config::Config, pool: &sqlx::PgPool) -> serde_json::Value {
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = crate::app_state::AppState {
        pg_pool: Some(pool.clone()),
        config: std::sync::Arc::new(config.clone()),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: Some(std::sync::Arc::new(
            crate::services::discord::health::HealthRegistry::new(),
        )),
        cluster_instance_id: None,
    };
    let response = crate::server::routes::health_api::health_detail_handler(
        axum::extract::State(state),
        axum::extract::ConnectInfo("127.0.0.1:0".parse().unwrap()),
    )
    .await;
    let bytes = axum::body::to_bytes(response.into_body(), 256 * 1024)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(body["session_hosts"].is_object(), "{body}");
    body["session_hosts"].clone()
}

async fn migration_run(pool: &sqlx::PgPool) -> String {
    sqlx::query_scalar(
        "SELECT md5(string_agg(version::text || ':' || extract(epoch FROM installed_on)::text,
                               ',' ORDER BY version))
         FROM _sqlx_migrations",
    )
    .fetch_one(pool)
    .await
    .expect("read applied migration ledger")
}

#[test]
fn boot_entries_install_configured_hosts_pg() {
    const MCP_URL: &str = "http://127.0.0.1:0/mcp";
    const CELL: &str = "ADK_TEST_HOSTS_BOOT_CELL";
    const MIGRATION_RUN: &str = "boot-migration-run=";
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let Ok(cell) = std::env::var(CELL) else {
        runtime.block_on(async {
            let template = TestPostgresDb::create().await;
            let pool = template.connect_and_migrate().await;
            let mut runs = std::collections::BTreeSet::from([migration_run(&pool).await]);
            pool.close().await;
            for entry in ["dcserver", "runserver"] {
                for scenario in [
                    "first",
                    "unchanged",
                    "interrupted",
                    "moved",
                    "removed-agent",
                    "newer",
                    "unknown-engine",
                    "unwritable",
                    "no-pool",
                ] {
                    use std::os::unix::fs::PermissionsExt;
                    let home = tempfile::tempdir().unwrap();
                    let codex = home.path().join("codex");
                    std::fs::write(&codex, "#!/bin/sh\necho 9.9.9\n").unwrap();
                    let codex_config = home.path().join(".codex/config.toml");
                    let broken_codex_config = entry == "runserver" && scenario == "first";
                    if broken_codex_config {
                        std::fs::create_dir(codex_config.parent().unwrap()).unwrap();
                        std::fs::write(&codex_config, "[broken").unwrap();
                    }
                    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o700))
                        .unwrap();
                    let output = template
                        .with_clone_for_child(|database| {
                            std::process::Command::new(std::env::current_exe().unwrap())
                                .args([
                                    "--exact",
                                    "bootstrap::tests::boot_entries_install_configured_hosts_pg",
                                    "--nocapture",
                                ])
                                .env("HOME", home.path())
                                .env("CODEX_HOME", home.path().join(".codex"))
                                .env("AGENTDESK_CODEX_PATH", &codex)
                                .env("NO_PROXY", "127.0.0.1")
                                .env(CELL, format!("{entry}:{scenario}:{database}"))
                                .output()
                                .unwrap()
                        })
                        .await;
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    assert!(
                        output.status.success(),
                        "{entry}:{scenario}\n{stdout}\n{}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                    assert!(stdout.contains("1 passed; 0 failed"));
                    if scenario == "first" {
                        let codex = std::fs::read_to_string(&codex_config)
                            .expect("boot must publish Codex MCP servers");
                        if broken_codex_config {
                            assert_eq!(codex, "[broken");
                        } else {
                            let codex = codex.parse::<toml_edit::DocumentMut>().unwrap();
                            let url = &codex["mcp_servers"]["memento"]["url"];
                            assert_eq!(url.as_str(), Some(MCP_URL));
                        }
                        let published: serde_json::Value = serde_json::from_slice(
                            &std::fs::read(home.path().join(".gemini/config/mcp_config.json"))
                                .expect("Antigravity publication must survive Codex failure"),
                        )
                        .unwrap();
                        assert_eq!(published["mcpServers"]["memento"]["serverUrl"], MCP_URL);
                    }
                    let run = stdout
                        .lines()
                        .find_map(|line| line.strip_prefix(MIGRATION_RUN))
                        .expect("child reports its applied migration ledger");
                    runs.insert(run.to_owned());
                }
            }
            template.drop().await;
            assert_eq!(runs.len(), 1, "the boot cells share one migration run");
        });
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let root = crate::config::runtime_root().unwrap();
    let (entry, rest) = cell.split_once(':').unwrap();
    let (scenario, database) = rest.split_once(':').unwrap();
    let suffix = database.strip_prefix("agentdesk_db_auto_queue_").unwrap();
    assert_eq!(
        uuid::Uuid::try_parse(suffix).unwrap().simple().to_string(),
        suffix
    );
    runtime.block_on(async {
        let base = postgres::postgres_test_database_url_base().expect("boot test postgres base");
        let pool = postgres::connect_test_pool_with_max_connections(
            &format!("{base}/{database}"),
            "boot session hosts",
            4,
        )
        .await
        .unwrap();
        let mut old_config = config(&root, "old.sock");
        if matches!(scenario, "first" | "unchanged" | "interrupted") {
            let hc = &mut old_config.session_hosts.herdr_core;
            hc
                .endpoints
                .get_mut("core")
                .unwrap()
                .execution_node = " test-node ".into();
            if scenario == "first" {
                hc.channels.clear();
                hc.default_endpoint = Some("core".into());
                let claude = old_config.agents[0].channels.get("claude").unwrap().clone();
                old_config.agents[0].channels =
                    crate::config::AgentChannels::new().with("claude", claude);
            } else {
                for (raw, padded) in [("41", " 41"), ("42", "42 ")] {
                    let endpoint = hc.channels.remove(raw).unwrap();
                    hc.channels.insert(padded.into(), endpoint);
                }
            }
        }
        let mut candidate = old_config.clone();
        let prior = root.join("runtime/session_hosts_approval");
        let stale = match scenario {
            "newer" => Some(serde_json::json!({"schema": 999})),
            "unknown-engine" => Some(serde_json::json!({"schema": 1, "projection": {"hosts": {"unknown": {}}}})),
            "moved" | "removed-agent" | "interrupted" => Some(serde_json::json!({
                "schema": 1, "projection": {"local_node": "test-node", "hosts": old_config.session_hosts}
            })),
            _ => None,
        };
        if let Some(snapshot) = &stale {
            std::fs::create_dir_all(&prior).unwrap();
            std::fs::write(prior.join("current.json"), snapshot.to_string()).unwrap();
            if scenario == "interrupted" {
                std::fs::write(prior.join("pending"), br#"{"state":"pending","had_previous":true}"#).unwrap();
            }
        } else if scenario == "unwritable" {
            std::fs::create_dir_all(prior.parent().unwrap()).unwrap();
            std::fs::write(&prior, "occupied").unwrap();
        }
        if matches!(scenario, "moved" | "removed-agent" | "no-pool") {
            candidate = config(&root, "new.sock");
        }
        if matches!(scenario, "moved" | "removed-agent") {
            seed(&pool, &root, HostedState::Bound, HostKind::HerdrCore, 41).await;
            seed(&pool, &root.join("other"), HostedState::Bound, HostKind::HerdrCore, 42).await;
        }
        if scenario == "moved" {
            let hc = &mut candidate.session_hosts.herdr_core;
            hc.channels.clear();
            hc.default_endpoint = Some("core".into());
        }
        if scenario == "removed-agent" {
            candidate.agents.clear();
            candidate.session_hosts.herdr_core.channels.clear();
        }
        if scenario == "first" {
            candidate.mcp_servers.insert(
                "memento".into(),
                crate::config::McpServerConfig {
                    url: MCP_URL.into(),
                    auth: None,
                },
            );
        }
        let restores_quota = scenario == "first";
        let _tmp = restores_quota.then(|| _root.set_value("TMPDIR", root.to_str().unwrap()));
        let account_footer = || {
            use crate::services::turn_summary_line::{Footer, Outcome, quota::snapshot, render};
            let quota =
                snapshot("claude", 41, None, Some("before-boot"), Some("boot-quota"), true).quota;
            let footer = Footer {
                elapsed_ms: Some(2_000),
                quota,
                ..Footer::default()
            };
            render(Outcome::Completed, footer)
        };
        if restores_quota {
            let now = chrono::Utc::now().timestamp();
            let data = serde_json::json!({"buckets": [
                {"name": "5h", "used": 13, "limit": 100, "reset": now + 18_000}
            ]});
            sqlx::query("INSERT INTO rate_limit_cache (provider,profile_id,data,fetched_at) VALUES ('claude','boot-account',$1,$2)")
                .bind(data.to_string())
                .bind(now - 30)
                .execute(&pool)
                .await
                .unwrap();
            crate::services::tmux_common::write_claude_session_auth(
                "boot-quota",
                "before-boot",
                "boot-account",
            )
            .unwrap();
            assert!(!account_footer().contains("5h"));
        }
        let passed_pool = (scenario != "no-pool").then_some(&pool);
        if entry == "dcserver" && scenario != "no-pool" {
            let _config_hot_reload_guard =
                crate::bootstrap::prepare_dcserver_boot(&candidate, &pool).await;
        } else if entry == "runserver" {
            crate::launch::after_database_ready(&candidate, passed_pool, || async { Ok(()) })
                .await
                .unwrap();
        } else {
            crate::bootstrap::prepare_and_install_boot_snapshots(&candidate, passed_pool)
                .await
                .unwrap();
        }
        if restores_quota {
            let footer = account_footer();
            assert!(footer.contains("5h 13%"), "{entry} boot: {footer}");
        }
        session_hosts::with_boot(|boot| {
            assert_eq!(boot.unwrap(), &BootSessionHosts::from_config(&candidate).unwrap());
        });
        if matches!(scenario, "moved" | "removed-agent") {
            let owners = sqlx::query_scalar::<_, String>(
                "SELECT instance_id FROM sessions WHERE channel_id IN ('41','42') ORDER BY channel_id"
            ).fetch_all(&pool).await.unwrap();
            assert_eq!(owners, ["test-node", "single-node"]);
        }
        if let Some(snapshot) = stale {
            assert_eq!(std::fs::read_to_string(prior.join("current.json")).unwrap(), snapshot.to_string());
            if scenario == "interrupted" {
                assert_eq!(std::fs::read(prior.join("pending")).unwrap(), br#"{"state":"pending","had_previous":true}"#);
            }
        } else if scenario == "unwritable" {
            assert_eq!(std::fs::read_to_string(&prior).unwrap(), "occupied");
        } else {
            assert!(!prior.exists());
        }
        let health = hosts_health(&candidate, &pool).await;
        assert_eq!(health["restart_required"], false);
        if scenario == "first" {
            use crate::domain::provider::ProviderKind::{Claude, Codex};
            use crate::services::session_host::surface_policy::{
                Relation, force_relation_for_test,
            };
            use crate::services::turn_host::{TurnHost, for_observation};
            let vacant = Some("mac-mini:boot-vacant");
            assert_eq!(health["configured_channels"], serde_json::json!(["41"]));
            assert!(matches!(
                for_observation(Some(&pool), &Claude, 41, vacant).await,
                TurnHost::Hosted(_)
            ));
            assert!(matches!(
                for_observation(Some(&pool), &Codex, 42, vacant).await,
                TurnHost::Refused(crate::services::turn_host::HostedRefusal::HostUnconfigured)
            ));
            let _thread = force_relation_for_test(43, Relation::Child { parent: 41 });
            assert!(matches!(
                for_observation(Some(&pool), &Claude, 43, vacant).await,
                TurnHost::Hosted(_)
            ));
        }
        if scenario == "moved" {
            assert_eq!(health["configured_channels"], serde_json::json!(["41", "42"]));
            assert_eq!(session_hosts::core_endpoint(42).unwrap().socket_path, root.join("new.sock"));
            let mut edited = candidate.clone();
            edited.agents.clear();
            assert_eq!(hosts_health(&edited, &pool).await["restart_required"], true);
            let mut edited = candidate.clone();
            edited.session_hosts.herdr_core.endpoints.get_mut("core").unwrap().socket_path.push("edited");
            assert_eq!(hosts_health(&edited, &pool).await["restart_required"], true);
            assert_eq!(session_hosts::core_endpoint(41).unwrap().socket_path, root.join("new.sock"));
        }
        if scenario == "removed-agent" {
            assert_eq!(health["configured_channels"], serde_json::json!([]));
        }
        println!("{MIGRATION_RUN}{}", migration_run(&pool).await);
        pool.close().await;
    });
}

#[tokio::test]
async fn hosted_lookup_preserves_unplaced_remote_unknown_and_conflicting_rows_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed(
        &pool,
        std::path::Path::new("/fixture"),
        HostedState::Pending,
        HostKind::Rex,
        41,
    )
    .await;
    seed(
        &pool,
        std::path::Path::new("/fixture"),
        HostedState::Bound,
        HostKind::HerdrCore,
        42,
    )
    .await;
    sqlx::query("UPDATE sessions SET hosted_execution = jsonb_set(hosted_execution, '{location,execution_node}', '\"remote-node\"'::jsonb) WHERE channel_id = '42'").execute(&pool).await.unwrap();
    seed(
        &pool,
        std::path::Path::new("/fixture"),
        HostedState::Retired,
        HostKind::HerdrCore,
        43,
    )
    .await;
    sqlx::query(
        "UPDATE sessions SET hosted_execution = '{\"schema\":999}'::jsonb WHERE channel_id = '43'",
    )
    .execute(&pool)
    .await
    .unwrap();
    seed(
        &pool,
        std::path::Path::new("/fixture"),
        HostedState::Retired,
        HostKind::HerdrCore,
        44,
    )
    .await;
    sqlx::query("UPDATE sessions SET discord_token_hash = 'discord_fedcba9876543210' WHERE channel_id = '44'")
        .execute(&pool).await.unwrap();
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, load_hosted_execution_pg,
    };
    let lookup = async |channel| {
        let key = format!("claude/discord_0123456789abcdef/test-node:fixture-{channel}");
        load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey(&key)).await
    };
    assert!(
        matches!(lookup(41).await, HostedLookup::Found(row) if matches!(&row.record, HostedRecord::Known(r) if r.location.is_none() && r.persisted_host() == HostKind::Rex.as_str()))
    );
    assert!(
        matches!(lookup(42).await, HostedLookup::Found(row) if matches!(&row.record, HostedRecord::Known(r) if r.location.as_ref().unwrap().execution_node == "remote-node"))
    );
    assert!(
        matches!(lookup(43).await, HostedLookup::Found(row) if matches!(&row.record, HostedRecord::Unknown(_)))
    );
    assert!(matches!(lookup(44).await, HostedLookup::Conflict(_)));
    pool.close().await;
    db.drop().await;
}

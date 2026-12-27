use crate::config::session_hosts::approval_store::{ApprovalStore, FileApprovalStore, Loaded};
use crate::config::session_hosts::migration::{self, RowSource};
use crate::config::session_hosts::{self, BootSessionHosts};
use crate::db::dispatched_sessions::hosted_execution::test_support::{owner, record};
use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
use crate::db::postgres;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::host_observation::HostKind;
use crate::services::settings::startup::PgRows;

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
    let mut row = record(
        &owner(&channel.to_string()),
        &format!("nonce-{channel}"),
        state,
    );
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
    sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution) VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4)")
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
fn boot_entries_select_approved_hosts_pg() {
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
                    "unchanged-not-durable",
                    "refused",
                    "removed-agent",
                    "unreadable",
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
                                    "bootstrap::tests::boot_entries_select_approved_hosts_pg",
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
                    if entry != "cli" && scenario == "first" {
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
            assert_eq!(runs.len(), 1, "the 21 cells share one migration run");
            println!("boot cells passed=21 migration_runs={}", runs.len());
        });
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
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
        if matches!(scenario, "first" | "unchanged" | "unchanged-not-durable") {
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
        let old = BootSessionHosts::from_config(&old_config).unwrap();
        let store = FileApprovalStore::runtime(crate::services::discord::runtime_store::atomic_write);
        if matches!(scenario, "unchanged" | "unchanged-not-durable") {
            store.save(&old).unwrap();
        }
        if scenario == "unchanged-not-durable" {
            store.save(&old).unwrap();
            std::fs::write(
                store.0.as_ref().unwrap().join("pending"),
                br#"{"state":"pending","had_previous":true}"#,
            )
            .unwrap();
            if entry != "cli" {
                crate::config::session_hosts::approval_store::FAIL_CURRENT_SYNC
                    .with(|fault| fault.set(true));
            }
        }
        if matches!(scenario, "refused" | "removed-agent" | "no-pool") {
            store.save(&old).unwrap();
            candidate = config(&root, "new.sock");
        }
        if matches!(scenario, "refused" | "removed-agent") {
            seed(&pool, &root, HostedState::Bound, HostKind::HerdrCore, 41).await;
        }
        if scenario == "refused" {
            let hc = &mut candidate.session_hosts.herdr_core;
            hc.channels.clear();
            hc.default_endpoint = Some("core".into());
            let claude = candidate.agents[0].channels.get("claude").unwrap().clone();
            candidate.agents[0].channels =
                crate::config::AgentChannels::new().with("claude", claude);
        }
        if scenario == "removed-agent" {
            candidate.agents.clear();
            candidate.session_hosts.herdr_core.channels.clear();
        }
        if scenario == "unreadable" {
            std::fs::create_dir_all(store.0.as_ref().unwrap()).unwrap();
            std::fs::write(store.0.as_ref().unwrap().join("current.json"), "{").unwrap();
        }
        if entry != "cli" && scenario == "first" {
            candidate.mcp_servers.insert(
                "memento".into(),
                crate::config::McpServerConfig {
                    url: MCP_URL.into(),
                    auth: None,
                },
            );
        }
        let restores_quota = entry != "cli" && scenario == "first";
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
        if matches!(scenario, "first" | "unchanged" | "unchanged-not-durable") {
            session_hosts::with_boot(|boot| {
                assert_eq!(
                    boot.unwrap(),
                    &BootSessionHosts::from_config(&candidate).unwrap(),
                    "boot equality contract: {scenario} ({entry})"
                );
            });
        }
        if scenario == "unreadable" {
            use crate::services::turn_host::{HostedRefusal, TurnHost, for_turn};
            let mut tmux = 0;
            let result = for_turn(
                Some(&pool),
                &crate::services::provider::ProviderKind::Claude,
                41,
                Some("no-such-session"),
            )
            .await;
            if matches!(result, TurnHost::NonTerminal) {
                tmux += 1;
            }
            assert!(
                matches!(
                    result,
                    TurnHost::Refused(HostedRefusal::AdmissionStopped {
                        cause: crate::services::hosted_admission::StopCause::ApprovalSnapshot
                    })
                ),
                "{result:?}"
            );
            assert_eq!(
                tmux, 0,
                "an unreadable approval cannot send a new channel to tmux"
            );
        }
        session_hosts::with_boot(|boot| {
            let boot = boot.unwrap();
            assert_eq!(
                boot.channel_endpoints(),
                old.channel_endpoints(),
                "installed registry differs from the pre-change registry"
            );
            assert_eq!(boot.config(), old.config());
            assert_eq!(boot.local_node(), old.local_node());
        });
        let health = hosts_health(&candidate, &pool).await;
        assert_eq!(health["restart_required"], false);
        if scenario == "first" {
            use crate::services::provider::ProviderKind::{Claude, Codex};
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
            if entry != "cli" {
                let Loaded::Known(approved, None) = store.load() else {
                    panic!("boot did not save the resolved default assignment");
                };
                assert_eq!(approved.channel_endpoints(), old.channel_endpoints());
            }
        }
        match scenario {
            "first" | "unchanged" => {
                assert!(health.get("migration").is_none());
                assert_eq!(
                    store.0.as_ref().unwrap().join("current.json").exists(),
                    entry != "cli" || scenario == "unchanged",
                    "the read-only CLI never seeds approval"
                );
            }
            "unchanged-not-durable" => {
                assert_eq!(
                    health["migration"]["reason"],
                    "approval_snapshot_not_durable"
                );
                let action = health["migration"]["action"].as_str().unwrap();
                assert!(
                    action.contains(
                        &store
                            .0
                            .as_ref()
                            .unwrap()
                            .join("pending")
                            .display()
                            .to_string()
                    )
                );
                assert!(action.contains("interrupted"));
            }
            "refused" | "removed-agent" => {
                let reason = if entry == "cli" {
                    "session_hosts_migration_pending"
                } else {
                    "session_hosts_migration_refused"
                };
                assert_eq!(health["migration_refused"], entry != "cli");
                assert_eq!(health["migration"]["reason"], reason);
                if scenario == "refused" {
                    assert_eq!(
                        health["configured_channels"],
                        serde_json::json!(["41", "42"])
                    );
                    assert_eq!(
                        health["candidate_channels"],
                        serde_json::json!({"41": "core"})
                    );
                    let mut edited = candidate.clone();
                    edited.agents.clear();
                    assert_eq!(hosts_health(&edited, &pool).await["restart_required"], true);
                } else {
                    assert_eq!(health["candidate_channels"], serde_json::json!({}));
                }
                let before = std::fs::read(store.0.as_ref().unwrap().join("current.json")).unwrap();
                let cli = migration::select(
                    BootSessionHosts::from_config(&candidate).unwrap(),
                    &store,
                    &PgRows(Some(&pool)),
                    true,
                )
                .await
                .into_parts_for_test()
                .0;
                assert_eq!(
                    cli.channel_endpoints(),
                    old.channel_endpoints(),
                    "read-only CLI must follow the approved endpoint"
                );
                assert_eq!(
                    std::fs::read(store.0.as_ref().unwrap().join("current.json")).unwrap(),
                    before
                );
                candidate
                    .session_hosts
                    .herdr_core
                    .endpoints
                    .get_mut("core")
                    .unwrap()
                    .socket_path
                    .push("edited");
                assert_eq!(
                    hosts_health(&candidate, &pool).await["restart_required"],
                    true
                );
            }
            "unreadable" => {}
            "no-pool" => assert_eq!(
                health["migration"]["reason"],
                if entry == "cli" {
                    "session_hosts_migration_pending"
                } else {
                    "session_hosts_migration_unverified"
                }
            ),
            _ => unreachable!(),
        }
        println!("{MIGRATION_RUN}{}", migration_run(&pool).await);
        pool.close().await;
    });
}

#[tokio::test]
async fn migration_row_query_preserves_all_channel_records_pg() {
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
    let rows = PgRows(Some(&pool))
        .rows(&[41, 42, 43, 44].into(), &[])
        .await
        .unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row.channel)
            .collect::<std::collections::BTreeSet<_>>(),
        [41, 42, 43, 44].into()
    );
    assert!(matches!(&rows[0].record, HostedRecord::Known(row) if row.location.is_none()));
    assert!(
        matches!(&rows[1].record, HostedRecord::Known(row) if row.location.as_ref().unwrap().execution_node == "remote-node")
    );
    assert!(matches!(rows[2].record, HostedRecord::Unknown(_)));
    assert!(
        matches!(rows[3].record, HostedRecord::Unknown(_)),
        "an internally valid Retired payload with a different row owner must remain protected"
    );
    let moved = |host| session_hosts::ChannelEndpoint {
        host,
        key: "core".into(),
        execution_node: "remote-node".into(),
        socket_path: Default::default(),
        session_name: String::new(),
    };
    for (host, expected) in [
        (HostKind::HerdrCore, vec![42, 44]),
        (HostKind::Rex, vec![41]),
    ] {
        let placed = PgRows(Some(&pool))
            .rows(&[].into(), &[moved(host)])
            .await
            .unwrap();
        let channels: Vec<_> = placed.iter().map(|row| row.channel).collect();
        assert_eq!(channels, expected);
    }
    pool.close().await;
    db.drop().await;
}

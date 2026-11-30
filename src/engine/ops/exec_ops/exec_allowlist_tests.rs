use rquickjs::Object;
use std::cell::RefCell;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
#[cfg(windows)]
use std::os::windows::process::ExitStatusExt;
use std::process::Output;
use std::rc::Rc;

use crate::engine::ops::exec_ops::register_exec_ops_with_runner;

#[test]
fn public_and_raw_exec_enforce_allowlist_before_runner() {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let mut rejected: Vec<String> = [
        "tmux",
        "sh",
        "bash",
        "env",
        "/usr/bin/git",
        "/usr/bin/gh",
        "/bin/tmux",
        "GH",
        "Git",
        "GIT",
        "git ",
        " git",
        "git\t",
        "git\0",
        "./git",
        "../gh",
        "bin/git",
        "git-link",
        "git.exe",
        "C:\\bin\\git.exe",
        "",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let fixture = tempfile::tempdir().unwrap();
    let git_path = fixture.path().join("git");
    std::fs::write(&git_path, "never execute this fixture").unwrap();
    rejected.push(git_path.to_string_lossy().into_owned());
    #[cfg(unix)]
    {
        let alias = fixture.path().join("git-link");
        std::os::unix::fs::symlink(&git_path, &alias).unwrap();
        rejected.push(alias.to_string_lossy().into_owned());
    }
    let runtime = rquickjs::Runtime::new().unwrap();
    let context = rquickjs::Context::full(&runtime).unwrap();
    context.with(|ctx| {
        ctx.globals()
            .set("agentdesk", Object::new(ctx.clone()).unwrap())
            .unwrap();
        let recorded = Rc::clone(&calls);
        register_exec_ops_with_runner(&ctx, move |cmd, _path, args, timeout| {
            recorded
                .borrow_mut()
                .push((cmd.to_string(), args.to_vec(), timeout));
            Ok(Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: b"exec success sentinel\n".to_vec(),
                stderr: Vec::new(),
            })
        })
        .unwrap();
        for invocation in [
            r#"agentdesk.exec(command, ["--sentinel", "one arg"], {timeout_ms: 1234})"#,
            r#"agentdesk.__execRaw(command, '["--sentinel","one arg"]', 1234)"#,
        ] {
            for command in ["gh", "git"] {
                calls.borrow_mut().clear();
                ctx.globals().set("command", command).unwrap();
                let result: String = ctx.eval(invocation).unwrap();
                assert_eq!(result, "exec success sentinel", "{invocation}: {command}");
                assert_eq!(
                    *calls.borrow(),
                    vec![(
                        command.to_string(),
                        vec!["--sentinel".into(), "one arg".into()],
                        1234
                    )],
                    "{invocation}: {command}"
                );
            }
            for command in &rejected {
                calls.borrow_mut().clear();
                ctx.globals().set("command", command.as_str()).unwrap();
                let result: String = ctx.eval(invocation).unwrap();
                assert_eq!(
                    result,
                    format!("ERROR: command '{command}' not allowed"),
                    "{invocation}"
                );
                assert!(
                    calls.borrow().is_empty(),
                    "runner called by {invocation}: {command:?}"
                );
            }
        }
    });
}

mod engine_probes {
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::domain::outbound::port::{DispatchMessagePostError, DispatchMessagePostErrorKind};
    use crate::domain::outbound::{
        DeliveryResult, DiscordOutboundPolicy, OutboundDelivery, OutboundIntent, OutboundTargetKey,
        first_raw_message_id,
    };
    use crate::services::discord::{install_engine_probes, outbound::install_engine_ports};
    use crate::services::dispatches::{
        http_outbound::HttpOutbound, thread_archive_defer::should_defer_thread_archive_pg,
    };
    use crate::services::process::{configure_child_process_group, wait_with_output_timeout};
    use adk_test_support::test_support::wait::WAIT_CAP;

    fn in_fresh_child(name: &str) -> bool {
        const CHILD: &str = "AGENTDESK_ENGINE_PROBE_TEST_CHILD";
        let test = format!("{}::{name}", module_path!().split_once("::").unwrap().1);
        if std::env::var(CHILD).as_deref() == Ok(test.as_str()) {
            return true;
        }

        let root = tempfile::tempdir().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", &test, "--nocapture"])
            .env(CHILD, &test)
            .env("AGENTDESK_ROOT_DIR", root.path())
            .env_remove("AGENTDESK_CONFIG")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_child_process_group(&mut command);
        let output = wait_with_output_timeout(command.spawn().unwrap(), WAIT_CAP, &test).unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success()
                && stdout.contains("test result: ok. 1 passed; 0 failed; 0 ignored"),
            "{test}: {}\n{stdout}\n{stderr}",
            output.status
        );
        false
    }

    #[test]
    fn inflight_remove_requires_installation() {
        if !in_fresh_child("inflight_remove_requires_installation") {
            return;
        }
        use serde_json::{Value, json};

        let root = crate::config::runtime_root().unwrap();
        // Joined piece by piece as the op joins it, so the reported path matches on Windows too.
        let row = root
            .join("runtime/discord_inflight")
            .join("claude")
            .join("901.json");
        let bytes = br#"{"channel_id":901,"user_msg_id":7}"#;
        std::fs::create_dir_all(row.parent().unwrap()).unwrap();
        std::fs::write(&row, bytes).unwrap();

        let runtime = rquickjs::Runtime::new().unwrap();
        let context = rquickjs::Context::full(&runtime).unwrap();
        context.with(|ctx| {
            ctx.globals()
                .set("agentdesk", rquickjs::Object::new(ctx.clone()).unwrap())
                .unwrap();
            crate::engine::ops::exec_ops::register_exec_ops(&ctx).unwrap();
            let remove = || -> Value {
                let output: String = ctx
                    .eval("JSON.stringify(agentdesk.inflight.remove('claude', '901'))")
                    .unwrap();
                serde_json::from_str(&output).unwrap()
            };
            assert_eq!(
                remove(),
                json!({"ok": false, "reason": "Io", "error": "inflight store not installed"})
            );
            assert_eq!(std::fs::read(&row).unwrap().as_slice(), bytes);

            install_engine_probes();
            assert_eq!(
                remove(),
                json!({"ok": true, "removed": row.display().to_string()})
            );
            assert!(!row.exists());
            assert_eq!(remove(), json!({"ok": false, "error": "not found"}));
        });
    }

    #[tokio::test]
    async fn archive_defer_requires_installation_to_archive_missing_rows() {
        if !in_fresh_child("archive_defer_requires_installation_to_archive_missing_rows") {
            return;
        }
        assert_eq!(should_defer_thread_archive_pg(None, "901").await, Ok(true));
        install_engine_probes();
        assert_eq!(should_defer_thread_archive_pg(None, "901").await, Ok(false));
    }

    #[tokio::test]
    async fn outbound_requires_installation() {
        if !in_fresh_child("outbound_requires_installation") {
            return;
        }
        use axum::{
            Json, Router,
            extract::State,
            routing::{patch, post},
        };
        use serde_json::{Value, json};

        async fn receive(
            State(hits): State<Arc<AtomicUsize>>,
            Json(body): Json<Value>,
        ) -> Json<Value> {
            assert_eq!(body["content"], "engine probe");
            hits.fetch_add(1, Ordering::Relaxed);
            Json(json!({"id": "9001"}))
        }

        let hits = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route("/channels/123/messages", post(receive))
            .route("/channels/123/messages/9001", patch(receive))
            .with_state(hits.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let outbound = HttpOutbound::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            "test-token",
            base,
        );
        let intent = OutboundIntent::new(
            "engine-probe",
            "send",
            "engine probe",
            OutboundTargetKey::channel(123),
            DiscordOutboundPolicy::review_notification(),
        );
        let edit = || outbound.clone().edit_message("123", "9001", "engine probe");
        let missing = "discord http outbound not installed";
        assert_eq!(
            edit().await,
            Err(DispatchMessagePostError::new(
                DispatchMessagePostErrorKind::Other,
                missing.to_string()
            ))
        );
        assert_eq!(
            outbound.deliver(intent.clone()).await,
            DeliveryResult::PermanentFailure {
                reason: missing.to_string()
            }
        );
        assert_eq!(hits.load(Ordering::Relaxed), 0);

        install_engine_ports();
        let delivery = outbound.deliver(intent).await;
        let DeliveryResult::Sent { messages, .. } = delivery else {
            panic!("expected a delivered message: {delivery:?}");
        };
        assert_eq!(first_raw_message_id(&messages).as_deref(), Some("9001"));
        assert_eq!(edit().await.unwrap(), "9001");
        assert_eq!(hits.load(Ordering::Relaxed), 2);
        server.abort();
    }
}

#[cfg(any(test, feature = "test-support"))]
mod registry_tests {
    use rquickjs::Object;
    use std::sync::Arc;

    use crate::engine::ops::turn_ops::test_support::{
        install_runtime_handle, register_turn_ops, register_turn_ops_with,
    };
    use crate::services::discord::health::HealthRegistry;
    use crate::services::discord::health::runtime_registry::{
        RestoreRuntimeRegistry, RuntimeRegistrySlot, publish_runtime_registry,
    };

    #[test]
    fn turn_start_returns_error_without_registry() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .min_connections(0)
            .connect_lazy("postgres://handoff-test@127.0.0.1:1/none")
            .unwrap();
        let slot = Arc::new(RuntimeRegistrySlot::default());
        let lookup_slot = slot.clone();
        let runtime_handle = runtime.handle().clone();
        let js = rquickjs::Runtime::new().unwrap();
        let ctx = rquickjs::Context::full(&js).unwrap();
        ctx.with(|ctx| {
            ctx.globals()
                .set("agentdesk", Object::new(ctx.clone()).unwrap())
                .unwrap();
            register_turn_ops_with(
                &ctx,
                Some(pool),
                move || lookup_slot.port(),
                move || Some(runtime_handle.clone()),
            )
            .unwrap();
        });
        let assert_unavailable_without_spawn = || {
            let before = runtime.metrics().num_alive_tasks();
            let response = ctx.with(|ctx| {
                ctx.eval::<String, _>(r#"agentdesk.turn.__startRaw("some-agent", "hello", "{}")"#)
                    .unwrap()
            });
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&response).unwrap(),
                serde_json::json!({
                    "ok": false,
                    "status": "unavailable",
                    "error": "Discord not available (standalone mode)"
                })
            );
            assert_eq!(runtime.metrics().num_alive_tasks() - before, 0);
        };
        assert_unavailable_without_spawn();

        let registry = Arc::new(HealthRegistry::new());
        slot.publish(&registry);
        assert!(Arc::ptr_eq(&slot.get().unwrap(), &registry));
        drop(registry);
        assert_unavailable_without_spawn();
    }

    struct HandoffLogWriter(tokio::sync::mpsc::UnboundedSender<String>);

    impl std::io::Write for HandoffLogWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if let Ok(line) = std::str::from_utf8(buf)
                && line.contains("js turn.start failed")
            {
                let _ = self.0.send(line.to_owned());
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn turn_start_dispatches_on_durable_runtime_with_live_registry() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // A closed pool stops the real registry port at the binding lookup without network I/O.
        let pool = runtime.block_on(async {
            let pool = sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://handoff-test@127.0.0.1:1/none")
                .unwrap();
            pool.close().await;
            pool
        });
        let registry = Arc::new(HealthRegistry::new());
        let _restore_registry = RestoreRuntimeRegistry::capture();
        publish_runtime_registry(&registry);
        let _restore_runtime = install_runtime_handle(runtime.handle().clone());

        let js = rquickjs::Runtime::new().unwrap();
        let ctx = rquickjs::Context::full(&js).unwrap();
        let tasks_before_dispatch = runtime.metrics().num_alive_tasks();
        let reply = ctx.with(|ctx| {
            ctx.globals()
                .set("agentdesk", Object::new(ctx.clone()).unwrap())
                .unwrap();
            register_turn_ops(&ctx, Some(pool)).unwrap();
            ctx.eval::<String, _>(
                r#"JSON.stringify(agentdesk.turn.start(" target ", "hello", {channel_kind: " cdx "}))"#,
            )
            .unwrap()
        });
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reply).unwrap(),
            serde_json::json!({"ok": true, "status": "dispatched", "to_agent_id": "target"})
        );
        assert_eq!(
            runtime.metrics().num_alive_tasks(),
            tasks_before_dispatch + 1
        );

        let (logs, mut received) = tokio::sync::mpsc::unbounded_channel();
        crate::logging::test_capture::pin_callsite_interest();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || HandoffLogWriter(logs.clone()))
            .finish();
        let failure = tracing::subscriber::with_default(subscriber, || {
            runtime.block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(5), received.recv())
                    .await
                    .expect("durable runtime should run the handoff")
                    .unwrap()
            })
        });
        assert!(failure.contains("status=500"), "{failure}");
        assert!(failure.contains("query agent channels:"), "{failure}");
    }
}

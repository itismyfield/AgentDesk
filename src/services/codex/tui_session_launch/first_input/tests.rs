#[path = "native_tests.rs"]
mod native_tests;

use crate::config::TestEnvVarGuard as Guard;
use crate::services::codex::{
    CodexHerdrLaunchable, CodexLaunchOptions, CodexSourceMode, Create, SOURCE_MODE_TEST,
    create_for_test, prepare_codex_herdr_launch_for_test, prepare_codex_tui_launch_script,
    resolve_codex_binary_for_test,
};
use crate::services::discord::health::v2_cold_bootstrap;
use crate::services::discord::queue_io::v2_cold_fixture_test_support::v2_cold_fixture;
use crate::services::process::shell_escape;
use crate::services::provider::ProviderKind;
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context::tests as fixture};
use std::os::unix::fs::PermissionsExt;

#[test]
fn cold_codex_argv_create_returns_before_rollout_and_failed_create_cleans_its_files() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _state = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (root, _guards) = fixture::fixture_after_shared_test_env_lock();
    let _tmux = fixture::fake_tmux(root.path());
    let binary = root.path().join("codex");
    std::fs::write(&binary, "#!/bin/bash\nprintf 'codex-cli 0.160.0\\n'\n").unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _bin = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CODEX_PATH", &binary);
    let _home = Guard::set_path_after_shared_test_env_lock("CODEX_HOME", &root.path().join("home"));
    let _hooks = Guard::set_value_after_shared_test_env_lock(
        "AGENTDESK_CODEX_DIRECT_TUI_HOOKS",
        "0".as_ref(),
    );
    let _hosts = crate::config::session_hosts::force_for_test(None, &[]);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let registry = crate::services::turn_orchestrator::ChannelMailboxRegistry::default();
    for failed in [false, true] {
        let name = if failed {
            "cold-codex-refused"
        } else {
            "cold-codex-created"
        };
        let prompt = "raw\nvoice _ 'literal'";
        let options = CodexLaunchOptions::new(prompt);
        let overlay = crate::services::provider_auth_profile::ProviderAuthOverlay::default_for(
            ProviderKind::Codex,
        );
        let launch = prepare_codex_tui_launch_script(
            name,
            None,
            prompt,
            &options,
            (None, None),
            false,
            &overlay,
        )
        .unwrap();
        let script_path = launch.script_path_for_test().to_owned();
        let owner_path = launch.owner_path_for_test().to_owned();
        let script = std::fs::read_to_string(&script_path).unwrap();
        assert_eq!(
            script.matches(shell_escape(prompt).as_str()).count(),
            1,
            "cold Codex argv owns the exact prompt bytes once"
        );
        if failed {
            std::fs::write(root.path().join("tmux"), "#!/bin/bash\nexit 1\n").unwrap();
        }
        let selection = crate::services::codex_tui::session::resolve_codex_tui_session(
            None,
            root.path(),
            None,
            true,
        );
        let mut end =
            crate::services::codex_tui::execution_end::producer::LaunchObservation::new_for_test(
                None, name,
            );
        let channel = 727396 + u64::from(failed);
        let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
        runtime.block_on(v2_cold_fixture(&mailbox, root.path().join(format!("owner-{channel}.json")),serde_json::json!({"nonce":format!("codex-scope-{channel}"),"provider":"codex","target":{"host":"tmux","owner":name,"root":launch.prepared_for_test().context.owner_runtime_root,"execution_nonce":launch.prepared_for_test().context.execution_nonce},"source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}}),prompt.into(),channel)).unwrap();
        let working = root.path().display().to_string();
        let profile = overlay.profile_id.clone();
        let (_, result) = runtime
            .block_on(v2_cold_bootstrap(
                &mailbox,
                1,
                std::sync::Arc::new(|| 10000),
                move |frame| {
                    assert!(
                        crate::services::tui_input::human_frame::history::v2::scoped_source()
                            .is_some(),
                        "actual Codex create requires exact source scope"
                    );
                    assert!(
                        crate::services::claude_tui::owner_input::active(),
                        "actual Codex create requires owner scope"
                    );
                    create_for_test(Create {
                        turn_nonce: None,
                        tmux_session_name: name,
                        working_dir: &working,
                        prompt: &frame,
                        auth_profile: &profile,
                        launch,
                        selection: &selection,
                        end_observation: &mut end,
                    })
                },
            ))
            .unwrap();
        let owner_snapshot = runtime
            .block_on(mailbox.v2_request(|s| s.as_ref().unwrap().json()))
            .unwrap();
        assert_eq!(
            owner_snapshot["head_injection"]["payload_window"]["kind"], "started",
            "actual argv create must commit payload in owner scope"
        );
        if failed {
            assert!(
                result.is_err(),
                "failed create cannot produce a submit ticket"
            );
            assert!(
                !std::path::Path::new(&script_path).exists()
                    && !std::path::Path::new(&owner_path).exists(),
                "failed Codex create preserves existing cleanup policy"
            );
        } else {
            let submitted =
                result.unwrap_or_else(|e| panic!("cold create must return before rollout: {e}"));
            assert!(
                !root.path().join("home/sessions").exists(),
                "no rollout is needed for physical create"
            );
            assert_eq!(submitted.prepared_for_test().context.provider, "codex");
            let calls = std::fs::read_to_string(root.path().join("tmux.calls")).unwrap();
            assert_eq!(
                calls
                    .lines()
                    .filter(|line| line.contains("new-session"))
                    .count(),
                1,
                "cold Codex creates once"
            );
            assert!(
                !calls.contains("paste-buffer") && !calls.contains("send-keys"),
                "argv prompt must never also be pasted"
            );
        }
    }
}

#[test]
fn test_instance_codex_native_and_herdr_scripts_execute_with_declared_environment() {
    use crate::services::provider_auth_profile::{self as profiles, instance_env_tests as scope};
    scope::with_instance(
        concat!(
            module_path!(),
            "::test_instance_codex_native_and_herdr_scripts_execute_with_declared_environment"
        ),
        || {
            let _state = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let instance = crate::config::test_instance::current().unwrap().unwrap();
            let binary = scope::fake_provider(&instance.root, "codex");
            let env_capture = instance.root.join("codex.env");
            let script = std::fs::read_to_string(&binary).unwrap();
            std::fs::write(
                &binary,
                format!(
                    "{script}env > {}\n",
                    shell_escape(env_capture.to_str().unwrap())
                ),
            )
            .unwrap();
            let _binary =
                Guard::set_path_after_shared_test_env_lock("AGENTDESK_CODEX_PATH", &binary);
            let _hooks = Guard::set_value_after_shared_test_env_lock(
                "AGENTDESK_CODEX_DIRECT_TUI_HOOKS",
                "0".as_ref(),
            );
            let _hosts = crate::config::session_hosts::force_for_test(None, &[]);
            SOURCE_MODE_TEST.with(|slot| slot.set(Some(CodexSourceMode::Legacy)));
            let overlay = profiles::resolve(
                ProviderKind::Codex,
                Some("test-codex"),
                None,
                &profiles::queries::provider_auth_catalog(),
            )
            .unwrap();
            let name = format!("{}-codex-native-env", instance.tmux.prefix);
            let prompt = "instance native argv 한글";
            let options = CodexLaunchOptions::new(prompt).with_cwd(instance.root.to_str());
            let launch = prepare_codex_tui_launch_script(
                &name,
                None,
                prompt,
                &options,
                (None, None),
                false,
                &overlay,
            )
            .unwrap();
            let run = |script: &str| {
                let output = std::process::Command::new("/bin/bash")
                    .arg(script)
                    .env_clear()
                    .env("MEMENTO_ACCESS_KEY", "synthetic-parent")
                    .output()
                    .unwrap();
                scope::assert_child_environment(output, &instance.root, "native-capture");
            };
            run(launch.script_path_for_test());
            let argv = std::fs::read_to_string(instance.root.join("codex.argv")).unwrap();
            assert_eq!(argv.lines().last(), Some(prompt));
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _entered = runtime.enter();
            let _endpoint = crate::services::claude_tui::hook_server::publish_hook_endpoint(
                "http://127.0.0.1:9".into(),
            );
            let launchable = CodexHerdrLaunchable::from_parts_for_test(
                binary.to_string_lossy().into_owned(),
                resolve_codex_binary_for_test(),
                "legacy",
            );
            let herdr = prepare_codex_herdr_launch_for_test(
                launch.prepared_for_test(),
                &launchable,
                &options,
                &overlay,
                overlay.home.as_deref().unwrap(),
            )
            .unwrap();
            let output = std::process::Command::new("/bin/bash")
                .args(["-c", &herdr.command])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .envs([
                    ("HERDR_ENV", "1"),
                    ("HERDR_PANE_ID", "w1:p1"),
                    ("HERDR_SOCKET_PATH", "/pane/herdr.sock"),
                    ("HERDR_SESSION", "pane-session"),
                    ("HERDR_BIN_PATH", "/pane/herdr"),
                    ("HERDR_CONFIG_PATH", "/pane/config"),
                    ("HERDR_TAB_ID", "t1"),
                    ("HERDR_WORKSPACE_ID", "w1"),
                ])
                .output()
                .unwrap();
            scope::assert_child_environment(output, &instance.root, "native-capture");
            let env = std::fs::read_to_string(env_capture).unwrap();
            let mut herdr_env: Vec<_> = env
                .lines()
                .filter(|line| line.starts_with("HERDR_"))
                .collect();
            herdr_env.sort_unstable();
            assert_eq!(herdr_env, ["HERDR_ENV=1", "HERDR_PANE_ID=w1:p1"]);
            let argv = std::fs::read_to_string(instance.root.join("codex.argv")).unwrap();
            assert!(argv.lines().any(|argument| argument == "--no-daemon"));
            assert!(!argv.lines().any(|argument| argument == prompt));
            SOURCE_MODE_TEST.with(|slot| slot.set(None));
        },
    );
}

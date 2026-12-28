#[path = "../src/config/runtime_root_guard/test_process.rs"]
mod test_runtime_process;

#[path = "../src/config/runtime_root_guard/process_tests.rs"]
mod process_tests;

#[cfg(unix)]
#[test]
fn test_instance_startup_rejects_tool_shell() {
    use adk_runtime::config::test_instance::test_support;
    let (_temp, root) = test_support::fixture();
    let env = test_support::command(&root);
    let path = format!(
        "/tools:{}/fixture-worktree/target/debug:/usr/bin:/bin",
        root.display()
    );
    let run = |args: &str, home: bool, tools: bool| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_agentdesk"));
        cmd.env_clear()
            .envs(env.get_envs().map(|(k, v)| (k, v.unwrap())));
        if home {
            cmd.env("HOME", "/synthetic/host");
        }
        if tools {
            cmd.env("PATH", &path);
        }
        cmd.args(args.split_whitespace()).output().unwrap()
    };
    let rejected = "test instance host declaration rejected";
    for args in [
        "--help",
        "guide --help",
        "--version",
        "guide --invalid",
        "unknown",
    ] {
        let expected = run(args, false, false);
        let out = run(args, true, true);
        assert_eq!(out.status, expected.status, "{args}: {out:?}");
        assert_eq!(out.stdout, expected.stdout, "{args}");
        assert_eq!(out.stderr, expected.stderr, "{args}");
        assert!(!String::from_utf8_lossy(&out.stderr).contains(rejected));
    }
    for args in [
        "",
        "dcserver",
        "dcserver --invalid",
        "--json cluster --invalid",
        "restart-dcserver --help",
        "dev-instance --help",
        "dev-instance state-measure",
    ] {
        for (home, tools) in [(true, false), (false, true)] {
            let out = run(args, home, tools);
            assert!(!out.status.success(), "{args}");
            assert!(
                String::from_utf8_lossy(&out.stderr).contains(rejected),
                "{args}: {out:?}"
            );
        }
    }
}

#![cfg(unix)]

#[path = "../src/config/runtime_root_guard/test_process.rs"]
mod test_runtime_process;

use adk_test_support::test_support::wait::await_within;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};

#[test]
fn onboarding_private_input_resumes_without_echoing_secrets_or_touching_settings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let run = |args: &[&str], input: &str, code| {
        let mut child = isolated_command(root)
            .arg("onboarding")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        for bytes in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains(&secret));
        }
        assert_eq!(output.status.code(), Some(code));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let stdin = ["--input", "-"];
    assert_eq!(run(&[], "", 3)["stage"], "none");
    assert_eq!(run(&["--token", &secret], "", 2)["state"], "invalid_input");
    for bad in ["", &format!("{{{secret}"), "[]"] {
        assert_eq!(run(&stdin, bad, 2)["field"], "input");
    }
    let file = ["--input", "private.json"];
    assert_eq!(run(&file, "", 2)["field"], "input");
    let payload = json!({
        "draft": {
            "agents": [{"id":"assistant","prompt":"Help"}],
            "provider_bots": [
                {"provider":"codex","token":format!("one-{secret}")},
                {"provider":"claude","token":format!("two-{secret}")},
                {"provider":"antigravity","token":format!("three-{secret}")}
            ],
            "notify_token":secret
        },
        "database":{"password":secret}
    })
    .to_string();
    let path = root.join("private.json");
    fs::write(&path, &payload).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(run(&file, "", 2)["field"], "input");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(run(&file, "", 2)["field"], "command_token");
    let draft = root.join("config/onboarding_draft.json");
    let stored = fs::read_to_string(&draft).unwrap();
    assert!(!stored.contains(&secret));
    let resumed = run(&[], "", 3);
    assert_eq!(resumed["stage"], "checking");
    assert!(
        !resumed["required"]
            .as_array()
            .unwrap()
            .contains(&json!("agents"))
    );
    assert!(
        resumed["required"]
            .as_array()
            .unwrap()
            .contains(&json!("provider_bots"))
    );
    assert_eq!(
        run(
            &stdin,
            &json!({"draft":{"owner_id":secret},"apply":true}).to_string(),
            2
        )["field"],
        "owner_id"
    );
    assert_eq!(fs::read_to_string(&draft).unwrap(), stored);
    assert_eq!(run(&stdin, &payload, 2)["field"], "command_token");
    assert!(!root.join("config/agentdesk.yaml").exists());
}

fn isolated_command(root: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agentdesk"));
    command
        .env_clear()
        .env("HOME", root)
        .env("AGENTDESK_ROOT_DIR", root)
        .env("AGENTDESK_TEST_RUNTIME", "1")
        .env("RUST_MIN_STACK", "8388608")
        .env("PATH", root)
        .current_dir(root);
    command
}

fn first_run(root: &std::path::Path) -> Command {
    let mut command = isolated_command(root);
    command.env("AGENTDESK_CONFIG", root.join("first-run.yaml"));
    command
}

async fn start_server(
    root: &std::path::Path,
    db: &adk_runtime::db::test_postgres_db::TestPostgresDb,
    port: u16,
) -> (tokio::process::Child, String) {
    use tokio::io::{AsyncBufReadExt, BufReader};

    fs::write(
        root.join("first-run.yaml"),
        format!("server:\n  port: {port}\ndatabase:\n  enabled: true\n"),
    )
    .unwrap();
    let (read, write) = std::os::unix::net::UnixStream::pair().unwrap();
    read.set_nonblocking(true).unwrap();
    let mut lines = BufReader::new(tokio::net::UnixStream::from_std(read).unwrap()).lines();
    let write = std::os::fd::OwnedFd::from(write);
    let server = tokio::process::Command::from(first_run(root))
        .arg("dcserver")
        .env("DATABASE_URL", &db.database_url)
        .kill_on_drop(true)
        .stdout(write.try_clone().unwrap())
        .stderr(write)
        .spawn()
        .unwrap();
    let mut log = String::new();
    await_within(
        async {
            while let Some(line) = lines.next_line().await.unwrap() {
                log.push_str(&line);
                if line.contains("HTTP server error")
                    || line.contains("server.port")
                    || line.contains("onboarding mode unavailable")
                    || line.contains("아직 봇이 없어 설정 화면만 켰어요.")
                {
                    return;
                }
            }
            panic!("dcserver exited before startup notice");
        },
        std::time::Duration::from_secs(60),
    )
    .await;
    (server, log)
}

#[tokio::test]
async fn first_run_occupied_port_reports_recovery_without_listening_pg() {
    let root = tempfile::tempdir().unwrap();
    let db = adk_runtime::db::test_postgres_db::TestPostgresDb::create().await;
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    let (mut server, log) = start_server(root.path(), &db, port).await;
    assert!(!log.contains("listening") && !log.contains("agentdesk onboarding"));
    let status = await_within(server.wait(), std::time::Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(status.code(), Some(1));
    db.drop().await;
    assert!(
        log.contains(&port.to_string()) && log.contains("사용 중") && log.contains("server.port")
    );
}

#[tokio::test]
async fn first_run_botless_setup_matches_cli_and_web_pg() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let db = adk_runtime::db::test_postgres_db::TestPostgresDb::create().await;
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (mut server, log) = start_server(root, &db, port).await;
    let base = format!("http://127.0.0.1:{port}/");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap();
    let get = |path: &str| client.get(format!("{base}api/{path}")).send();
    let status = get("onboarding/status")
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(status["setup_mode"], "fresh");
    let cli = first_run(root).arg("onboarding").output().unwrap();
    assert_eq!(cli.status.code(), Some(3));
    let reply: Value = serde_json::from_slice(&cli.stdout).unwrap();
    let required = reply["required"].as_array().unwrap();
    assert!(required.contains(&json!("provider_bots")));
    let path = root.join("first-run.yaml");
    let before = fs::read(&path).unwrap();
    let skip = json!({"choice":"skip"});
    let mut cli = first_run(root)
        .args(["onboarding", "--input", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(cli.stdin.take().unwrap(), &json!({"memory":skip})).unwrap();
    let result = cli.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(2));
    let rejection: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(rejection["field"], "draft");
    let web = client
        .post(format!("{base}api/onboarding/memory"))
        .json(&skip)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let health = get("health").await.unwrap().status();
    server.kill().await.unwrap();
    db.drop().await;
    assert_eq!(health, 503);
    assert_eq!(
        (
            log.contains(&base)
                && log.contains("agentdesk onboarding")
                && log.contains(&format!("listening on 127.0.0.1:{port}")),
            required.contains(&json!("confirm_rerun_overwrite")),
            web["error"] == rejection["action"],
            fs::read(path).unwrap() == before
        ),
        (true, false, true, true),
        "setup guidance, overwrite required, matching rejection, unchanged settings"
    );
}

#[test]
fn config_validate_reports_only_local_repo_problems_without_failing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for args in [
        "init repo",
        "-C repo remote add origin https://github.com/owner/repo.git",
    ] {
        adk_runtime::services::git::GitCommand::new()
            .repo(root)
            .args(args.split_whitespace())
            .run_output()
            .unwrap();
    }
    fs::write(root.join("check.yaml"), "server: {}\ndatabase: {enabled: false}\ncluster: {instance_id: local}\ngithub:\n  repo_dirs: {owner/repo: repo, owner/other: repo, owner/missing: absent}").unwrap();
    let check = |node| {
        let output = isolated_command(root)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("AGENTDESK_INSTANCE_ID", node)
            .args(["config", "validate", "check.yaml"])
            .output()
            .unwrap();
        let warnings = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{warnings}");
        warnings
    };
    let warnings = check("local");
    assert!(warnings.contains("github.repo_dirs.owner/missing") && warnings.contains("absent"));
    assert!(warnings.contains("github.repo_dirs.owner/other") && warnings.contains("owner/repo"));
    assert!(!warnings.contains("github.repo_dirs.owner/repo"));
    assert!(!check("elsewhere").contains("github.repo_dirs"));
}

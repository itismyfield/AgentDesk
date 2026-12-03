use super::*;
use crate::domain::tool_summary::{safe_section, safe_tool_summary};
use serde_json::json;

#[test]
fn accuracy_code_mode_literal_calls_are_summarized_without_executing_js() {
    for code in [
        r#"const r = await tools.exec_command({cmd: "cargo check", yield_time_ms: 1000}); text(r);"#,
        r#"// @exec: {"max_output_tokens": 1000}
text(await tools.exec_command({"cmd":"cargo check"}));"#,
    ] {
        let out = safe_tool_summary("functions.exec", code, None).expect("literal JS call");
        assert!(out.contains("cargo check"), "{out}");
    }
    let out = safe_tool_summary("exec", r#"await Promise.all([tools.exec_command({cmd:'cargo check'}), tools.read_file({path:'src/lib.rs'})]);"#, None).unwrap();
    assert!(out.contains("Bash") && out.contains("Read"), "{out}");
    for code in [
        r#"const s = 'tools.exec_command({cmd:"FAKE_CALL"})';"#,
        "// tools.exec_command({cmd:'FAKE_CALL'})",
        "text(`tools.exec_command({cmd:'FAKE_CALL'})`)",
        "tools.exec_command({cmd: secretCommand})",
        "tools.exec_command({cmd: 'safe', ...override})",
        "tools.exec_command({cmd: `echo ${secret}`})",
        "tools.exec_command({cmd: 'gh auth login'})",
    ] {
        let out = safe_tool_summary("exec", code, None).unwrap_or_default();
        assert!(
            !out.contains("FAKE_CALL")
                && !out.contains("secret")
                && !out.contains("safe")
                && !out.contains("auth login"),
            "{out}"
        );
    }
}

#[test]
fn accuracy_non_shell_credentials_use_wrappers_chains_and_case() {
    for command in [
        "env MYSQL NonshellSentinel",
        "echo ready; MYSQL NonshellSentinel",
        "timeout 30s /bin/Redis-CLI NonshellSentinel",
        "sudo GH AUTH NonshellSentinel",
        "env MONGOSH NonshellSentinel",
        "-mysql status; MYSQL NonshellSentinel",
        "'MYSQL NonshellSentinel'",
    ] {
        for raw in [command.to_string(), format!("- [ ] {command}")] {
            assert!(
                description_text(&raw, false).is_none(),
                "description: {raw}"
            );
            assert!(
                safe_section(&format!("Plan\n{raw}")).is_none(),
                "section: {raw}"
            );
        }
    }
    for safe in [
        "inspect mysql pooling",
        "echo mysql",
        "command -v mysql",
        "src/mysql.rs",
        "repair env handling",
        "-mysql status",
        "bash -lc 'cargo check'",
        "'inspect source'",
    ] {
        assert!(description_text(safe, false).is_some(), "{safe}");
    }
}

#[test]
fn accuracy_account_operands_and_versioned_hosts_are_anonymous_while_versions_stay() {
    let shown = |raw: &str| {
        let bash = safe_tool_summary("Bash", &json!({"command":raw}).to_string(), None);
        let plain = text(raw, 120).map(|out| out.replace('\u{200b}', ""));
        (bash.unwrap_or_default(), plain)
    };
    for raw in [
        "sudo -u LaneAlice cargo check",
        "sudo -E -u LaneAlice make",
        "sudo --user=LaneAlice make",
        "ssh -l LaneAlice build-host uptime",
        "ssh -p 22 -l LaneAlice build-host uptime",
        "su - LaneAlice",
        "chown LaneAlice:staff build.log",
        "chown -R LaneAlice target",
        "sudo chown LaneAlice build.log",
        "ssh LaneAlice@v2 uptime",
        "ssh LaneAlice@canary uptime",
        "rsync -a target LaneAlice@main:/srv",
        "echo LaneAlice@canary",
    ] {
        let (bash, plain) = shown(raw);
        let plain = plain.expect(raw);
        assert!(
            plain.contains("\\*\\*\\*")
                && !plain.contains("LaneAlice")
                && !bash.contains("LaneAlice"),
            "{raw}: {plain} / {bash}"
        );
    }
    for raw in [
        "npm i node-lib@18.x",
        "pnpm add react@experimental",
        "npx next@canary build",
        "npm i some-lib@main",
        "uvx ruff@v0.6 check",
        "npm i react@18",
        "ssh -L 8080:localhost:80 build-host",
        "ssh build-host ls -la",
        "echo chown handling",
    ] {
        assert_eq!(shown(raw).1.as_deref(), Some(raw), "{raw}");
    }
}

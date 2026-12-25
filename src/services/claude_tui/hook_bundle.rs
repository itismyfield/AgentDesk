use crate::config::test_instance::environment::LoginRelay;
#[cfg(test)]
use std::path::Path;

use serde_json::{Value, json};

mod launch_settings;
pub(super) mod session_state;
pub mod statusline;
pub use launch_settings::write_claude_launch_settings;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookBundleConfig {
    pub endpoint: String,
    pub provider: String,
    pub session_id: String,
    pub agentdesk_exe: String,
}

const CLAUDE_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "Stop",
    "StopFailure",
    "PreToolUse",
    "PostToolUse",
    "PreCompact",
    "PostCompact",
    "Notification",
    "SubagentStop",
];

const CODEX_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "Stop",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "PreCompact",
    "PostCompact",
];

pub fn render_claude_hook_settings(config: &HookBundleConfig) -> Value {
    let mut hooks = serde_json::Map::new();
    for event in CLAUDE_HOOK_EVENTS {
        let hook = json!({
            "type": "command",
            "command": hook_relay_command(config, event),
            "timeout": 5
        });
        let matcher = if matches!(*event, "PreToolUse" | "PostToolUse") {
            json!({
                "matcher": "*",
                "hooks": [hook]
            })
        } else {
            json!({
                "hooks": [hook]
            })
        };
        hooks.insert((*event).to_string(), json!([matcher]));
    }

    statusline::hook_settings(config, hooks)
}

pub fn render_codex_hook_config_override(config: &HookBundleConfig) -> String {
    let mut rendered = String::from("hooks={");
    let mut first_event = true;
    for event in CODEX_HOOK_EVENTS {
        if !first_event {
            rendered.push(',');
        }
        first_event = false;
        rendered.push_str(event);
        rendered.push_str("=[");
        let matchers = codex_event_matchers(event);
        let mut first_group = true;
        for matcher in &matchers {
            if !first_group {
                rendered.push(',');
            }
            first_group = false;
            rendered.push('{');
            if let Some(matcher_value) = matcher {
                rendered.push_str("matcher = ");
                rendered.push_str(&toml_string(matcher_value));
                rendered.push(',');
            }
            rendered.push_str("hooks=[{type=\"command\",command=");
            rendered.push_str(&toml_string(&codex_hook_relay_command(config, event)));
            rendered.push_str(",timeout=5,statusMessage=");
            rendered.push_str(&toml_string(&format!("AgentDesk {event} hook relay")));
            rendered.push_str(",async=false}]}");
        }
        rendered.push(']');
    }
    rendered.push('}');
    rendered
}

pub fn codex_hook_config_overrides(config: &HookBundleConfig) -> Vec<String> {
    vec![
        "features.hooks=true".to_string(),
        render_codex_hook_config_override(config),
    ]
}

/// The hook bundle alone, as the fixtures that need no launch setting write it.
#[cfg(test)]
pub fn write_claude_hook_settings(path: &Path, config: &HookBundleConfig) -> Result<(), String> {
    write_claude_launch_settings(path, config, None, None, None)
}

pub(crate) fn render_agy_memento_hook(agentdesk_exe: String) -> Value {
    let config = HookBundleConfig {
        endpoint: String::new(),
        provider: "antigravity".into(),
        session_id: String::new(),
        agentdesk_exe,
    };
    json!({"PreToolUse": [{
        "matcher": "call_mcp_tool",
        "hooks": [{
            "type": "command",
            "command": hook_relay_command(&config, "PreToolUse"),
            "timeout": 5
        }]
    }]})
}

fn hook_relay_command(config: &HookBundleConfig, event: &str) -> String {
    LoginRelay::Claude.command(config, event, &config.session_id, shell_quote)
}

fn codex_hook_relay_command(config: &HookBundleConfig, event: &str) -> String {
    LoginRelay::Codex.command(
        config,
        event,
        codex_hook_command_session_id(config),
        shell_quote,
    )
}

fn codex_hook_command_session_id(config: &HookBundleConfig) -> &str {
    if config.provider.trim().eq_ignore_ascii_case("codex") {
        "agentdesk-codex-hook-relay"
    } else {
        config.session_id.as_str()
    }
}

/// Returns the matcher group list for a given Codex hook event.
///
/// Codex CLI 0.130 deserializes the matcher field as a regex (the binary's
/// internally-tagged enum `HookHandlerConfig` declares the matcher as `regex`).
/// That means `"startup|resume|clear"` would match the three SessionStart
/// triggers via regex alternation. To future-proof against any silent
/// transition to literal matching (which would silently disable SessionStart
/// hooks on Codex CLI upgrade — see issue #2210), AgentDesk emits one
/// matcher group per literal trigger for SessionStart. Each literal value is
/// also a valid regex matching only itself, so the contract works under
/// either interpretation.
fn codex_event_matchers(event: &str) -> Vec<Option<&'static str>> {
    match event {
        "SessionStart" => vec![Some("startup"), Some("resume"), Some("clear")],
        "PreToolUse" | "PermissionRequest" | "PostToolUse" => vec![Some("*")],
        _ => vec![None],
    }
}

fn toml_string(value: &str) -> String {
    let escaped = value
        .chars()
        .flat_map(|ch| match ch {
            '\\' => "\\\\".chars().collect::<Vec<_>>(),
            '"' => "\\\"".chars().collect::<Vec<_>>(),
            '\n' => "\\n".chars().collect::<Vec<_>>(),
            '\r' => "\\r".chars().collect::<Vec<_>>(),
            '\t' => "\\t".chars().collect::<Vec<_>>(),
            other => vec![other],
        })
        .collect::<String>();
    format!("\"{escaped}\"")
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | ':' | '='))
    {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', r#"'\''"#))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_config() -> HookBundleConfig {
        HookBundleConfig {
            endpoint: "http://127.0.0.1:49152".to_string(),
            provider: "claude".to_string(),
            session_id: "01234567-89ab-cdef-0123-456789abcdef".to_string(),
            agentdesk_exe: "/tmp/Agent Desk/agentdesk".to_string(),
        }
    }

    #[test]
    fn hook_settings_render_all_required_claude_events() {
        let settings = render_claude_hook_settings(&sample_config());
        let hooks = settings["hooks"].as_object().unwrap();

        for event in CLAUDE_HOOK_EVENTS {
            assert!(hooks.contains_key(*event), "missing {event}");
        }
        assert_eq!(hooks.len(), 10);
        assert_eq!(hooks["PreToolUse"][0]["matcher"], "*");
        assert_eq!(hooks["PostToolUse"][0]["matcher"], "*");
        assert!(hooks["Stop"][0]["matcher"].is_null());
        let command = hooks["Stop"][0]["hooks"][0]["command"].as_str().unwrap();

        assert!(command.starts_with("'/tmp/Agent Desk/agentdesk' claude-hook-relay"));
        assert!(command.contains("--event Stop"));
        assert!(command.contains("--session-id 01234567-89ab-cdef-0123-456789abcdef"));
    }

    #[test]
    fn codex_hook_config_override_renders_all_current_events() {
        let mut config = sample_config();
        config.provider = "codex".to_string();
        let settings = render_codex_hook_config_override(&config);

        for event in CODEX_HOOK_EVENTS {
            assert!(settings.contains(&format!("{event}=[")), "missing {event}");
        }
        assert!(settings.starts_with("hooks={"));
        // Issue #2210 item 3: SessionStart MUST emit one matcher group per
        // literal trigger so the contract works whether Codex CLI matches as
        // regex or literal. The legacy regex alternation form is removed.
        assert!(
            settings.contains("matcher = \"startup\""),
            "expected literal startup matcher: {settings}"
        );
        assert!(
            settings.contains("matcher = \"resume\""),
            "expected literal resume matcher: {settings}"
        );
        assert!(
            settings.contains("matcher = \"clear\""),
            "expected literal clear matcher: {settings}"
        );
        assert!(
            !settings.contains("matcher = \"startup|resume|clear\""),
            "regex-alternation matcher must be removed: {settings}"
        );
        assert!(settings.contains("matcher = \"*\""));
        assert!(settings.contains("codex-hook-relay"));
        assert!(settings.contains("--provider codex"));

        let session_start_block = settings
            .split("SessionStart=[")
            .nth(1)
            .expect("SessionStart block present")
            .split("],")
            .next()
            .expect("SessionStart block delimited");
        let matcher_groups = session_start_block.matches("matcher = ").count();
        assert_eq!(
            matcher_groups, 3,
            "SessionStart must have three matcher groups, got {matcher_groups} in: \
             {session_start_block}"
        );
    }

    #[test]
    fn rendered_hook_override_is_accepted_by_real_codex_cli() {
        let codex_path = match std::env::var("AGENTDESK_CODEX_CLI") {
            Ok(path) if !path.trim().is_empty() => path,
            _ => {
                eprintln!(
                    "AGENTDESK_CODEX_CLI not set; skipping #2259 integration test \
                     (set to a Codex CLI binary path to exercise this check)"
                );
                return;
            }
        };

        // Step 2: confirm the binary actually exists and responds.
        let version_output = std::process::Command::new(&codex_path)
            .arg("--version")
            .output();
        let version_output = match version_output {
            Ok(o) if o.status.success() => o,
            Ok(o) => {
                panic!(
                    "AGENTDESK_CODEX_CLI={codex_path} did not respond to --version: \
                     status={:?}, stderr={}",
                    o.status,
                    String::from_utf8_lossy(&o.stderr)
                );
            }
            Err(error) => {
                panic!("failed to invoke AGENTDESK_CODEX_CLI={codex_path}: {error}");
            }
        };
        let detected_version = String::from_utf8_lossy(&version_output.stdout)
            .trim()
            .to_string();

        // Step 3: render the full override exactly as production does.
        let config = HookBundleConfig {
            endpoint: "http://127.0.0.1:0".to_string(),
            provider: "codex".to_string(),
            session_id: "agentdesk-2259-integration-test".to_string(),
            agentdesk_exe: "agentdesk".to_string(),
        };
        let overrides = codex_hook_config_overrides(&config);
        assert!(
            !overrides.is_empty(),
            "production renderer must emit at least the feature flag + hook override"
        );

        // Step 4: try a parser-accepting subcommand. The exact subcommand
        // surface varies across Codex CLI versions; we probe a small set of
        // safe non-interactive flags and accept the first one Codex
        // recognises. If none of them are accepted, surface a clear
        // diagnostic so the operator can pin a different subcommand for
        // this Codex CLI version.
        //
        // For each probe we pass every override via `-c <toml>` (Codex's
        // standard config-override flag) so the parser actually loads our
        // bundle. A parse failure at this step is the regression we are
        // testing for.
        // Codex review HIGH on PR #2457: top-level `--help` exits 0 without
        // loading the config, so the previous probe set ([config show,
        // --help, config list]) was a false positive on codex-cli >= 0.130
        // where `config show`/`config list` are unsupported. Put
        // `exec --help` first — exec is the actual hook-evaluating entry
        // point, so an invalid `[hooks]` block makes exec fail-fast even
        // with `--help`. The remaining subcommands are kept as fallbacks
        // for older Codex CLIs that still support them.
        let probe_subcommands: &[&[&str]] = &[
            &["exec", "--help"],
            &["config", "show"],
            &["--help"],
            &["config", "list"],
        ];
        let mut accepted = false;
        let mut last_failure: Option<(Vec<String>, String, String)> = None;
        for subcommand in probe_subcommands {
            let mut cmd = std::process::Command::new(&codex_path);
            for override_ in &overrides {
                cmd.arg("-c").arg(override_);
            }
            for arg in *subcommand {
                cmd.arg(arg);
            }
            // Force a temp CODEX_HOME so the test never touches the real
            // user config directory.
            let temp_home = tempfile::tempdir().expect("temp codex home");
            cmd.env("CODEX_HOME", temp_home.path());
            let output = cmd.output();
            match output {
                Ok(o) if o.status.success() => {
                    accepted = true;
                    break;
                }
                Ok(o) => {
                    last_failure = Some((
                        subcommand.iter().map(|s| (*s).to_string()).collect(),
                        String::from_utf8_lossy(&o.stdout).to_string(),
                        String::from_utf8_lossy(&o.stderr).to_string(),
                    ));
                }
                Err(error) => {
                    last_failure = Some((
                        subcommand.iter().map(|s| (*s).to_string()).collect(),
                        String::new(),
                        error.to_string(),
                    ));
                }
            }
        }

        assert!(
            accepted,
            "Codex CLI {detected_version} ({codex_path}) rejected the AgentDesk \
             rendered hook override for every parser-acceptance probe. This is \
             the #2259 regression we guard against — Codex's canonicalisation or \
             config schema has drifted from AgentDesk's renderer. Last failure: \
             subcommand={:?}, stdout={}, stderr={}. \
             Update render_codex_hook_config_override in \
             src/services/claude_tui/hook_bundle.rs before rolling out the \
             new Codex CLI version.",
            last_failure
                .as_ref()
                .map(|(sub, _, _)| sub.clone())
                .unwrap_or_default(),
            last_failure
                .as_ref()
                .map(|(_, out, _)| out.as_str())
                .unwrap_or(""),
            last_failure
                .as_ref()
                .map(|(_, _, err)| err.as_str())
                .unwrap_or(""),
        );
    }
}

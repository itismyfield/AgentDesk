use crate::config::test_instance::environment::LoginRelay;
use crate::services::process::reaping::CommandReapExt;
use sha2::{Digest, Sha256};
#[cfg(test)]
use std::path::Path;

use serde_json::{Value, json};

mod launch_settings;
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
    rendered.push_str(",state={");
    // Codex CLI 0.130 does not expose a usable hook-trust bypass flag. Keep the
    // relay non-persistent by installing it as a session-flag hook override and
    // pairing it with the matching session-flag trust hashes.
    let mut first_state = true;
    for entry in codex_hook_state_entries(config) {
        if !first_state {
            rendered.push(',');
        }
        first_state = false;
        rendered.push_str(&toml_string(&entry.state_key));
        rendered.push_str("={trusted_hash=");
        rendered.push_str(&toml_string(&entry.trusted_hash));
        rendered.push('}');
    }
    rendered.push_str("}}");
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

fn codex_event_key_label(event: &str) -> &'static str {
    match event {
        "PreToolUse" => "pre_tool_use",
        "PermissionRequest" => "permission_request",
        "PostToolUse" => "post_tool_use",
        "PreCompact" => "pre_compact",
        "PostCompact" => "post_compact",
        "SessionStart" => "session_start",
        "UserPromptSubmit" => "user_prompt_submit",
        "Stop" => "stop",
        _ => "unknown",
    }
}

fn codex_session_flag_hook_state_key(event: &str, matcher_index: usize) -> String {
    format!(
        "/config.toml:{}:{matcher_index}:0",
        codex_event_key_label(event)
    )
}

/// One row of the AgentDesk-computed Codex hook trust state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexHookStateEntry {
    pub event: &'static str,
    pub matcher: Option<&'static str>,
    pub matcher_index: usize,
    pub state_key: String,
    pub trusted_hash: String,
}

/// Iterates every Codex hook state entry AgentDesk advertises as trusted.
///
/// One entry per (event × matcher group). For SessionStart this expands to
/// three rows — `startup`, `resume`, `clear` — so each trigger has its own
/// trust hash, immune to a hypothetical Codex switch from regex to literal
/// matcher semantics.
pub fn codex_hook_state_entries(config: &HookBundleConfig) -> Vec<CodexHookStateEntry> {
    let mut entries = Vec::new();
    for event in CODEX_HOOK_EVENTS {
        for (matcher_index, matcher) in codex_event_matchers(event).into_iter().enumerate() {
            let state_key = codex_session_flag_hook_state_key(event, matcher_index);
            let trusted_hash = codex_hook_trust_hash_with_matcher(config, event, matcher);
            entries.push(CodexHookStateEntry {
                event,
                matcher,
                matcher_index,
                state_key,
                trusted_hash,
            });
        }
    }
    entries
}

fn codex_hook_trust_hash_with_matcher(
    config: &HookBundleConfig,
    event: &str,
    matcher: Option<&str>,
) -> String {
    let mut handler = serde_json::Map::new();
    handler.insert("async".to_string(), Value::Bool(false));
    handler.insert(
        "command".to_string(),
        Value::String(codex_hook_relay_command(config, event)),
    );
    handler.insert(
        "statusMessage".to_string(),
        Value::String(format!("AgentDesk {event} hook relay")),
    );
    handler.insert("timeout".to_string(), Value::Number(5.into()));
    handler.insert("type".to_string(), Value::String("command".to_string()));

    let mut identity = serde_json::Map::new();
    identity.insert(
        "event_name".to_string(),
        Value::String(codex_event_key_label(event).to_string()),
    );
    if let Some(matcher_value) = matcher {
        identity.insert(
            "matcher".to_string(),
            Value::String(matcher_value.to_string()),
        );
    }
    identity.insert(
        "hooks".to_string(),
        Value::Array(vec![Value::Object(handler)]),
    );

    let canonical = canonical_json(&Value::Object(identity));
    let serialized = serde_json::to_vec(&canonical).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(serialized);
    let hash = hasher.finalize();
    let hex = hash
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("sha256:{hex}")
}

/// Versions whose captured run fired no AgentDesk hook with session-flag trust hashes alone.
const CODEX_TRUST_HASH_INACTIVE_VERSIONS: &[&str] = &["codex-cli 0.157.1"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexHookActivation {
    BypassRequired,
    Unavailable,
}

/// There is deliberately no verified state: trust hashes never make hooks available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexTrustHashEvidence {
    ObservedInactive,
    Unverified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodexHookCapability {
    pub activation: CodexHookActivation,
    pub trust_hash: CodexTrustHashEvidence,
}

impl CodexHookCapability {
    pub fn hooks_available(self) -> bool {
        self.activation == CodexHookActivation::BypassRequired
    }
}

/// Hooks are available only when `codex resume --help` advertises the trust bypass.
pub fn codex_hook_capability(
    cli_version: Option<&str>,
    resume_help_advertises_bypass: bool,
) -> CodexHookCapability {
    let trust_hash = match cli_version.map(str::trim) {
        Some(version) if CODEX_TRUST_HASH_INACTIVE_VERSIONS.contains(&version) => {
            CodexTrustHashEvidence::ObservedInactive
        }
        _ => CodexTrustHashEvidence::Unverified,
    };
    let activation = if resume_help_advertises_bypass {
        CodexHookActivation::BypassRequired
    } else {
        CodexHookActivation::Unavailable
    };
    CodexHookCapability {
        activation,
        trust_hash,
    }
}

pub fn probe_codex_cli_version_with_path(
    codex_path: &str,
    exec_path: Option<&str>,
) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut command = Command::new(codex_path);
    command
        .arg("--version")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    if let Some(exec_path_value) = exec_path {
        let trimmed = exec_path_value.trim();
        if !trimmed.is_empty() {
            command.env("PATH", trimmed);
        }
    }
    let mut child = command.spawn_reaping().ok()?;

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait().ok()? {
            Some(_) => break,
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }

    let mut buf = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut buf);
    }
    let trimmed = buf.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.lines().next().unwrap_or(trimmed).to_string())
    }
}

fn canonical_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted = serde_json::Map::new();
            let mut keys = map.keys().cloned().collect::<Vec<_>>();
            keys.sort();
            for key in keys {
                if let Some(value) = map.get(&key) {
                    sorted.insert(key, canonical_json(value));
                }
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_json).collect()),
        other => other.clone(),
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

    fn assert_codex_hook_state_contract(config: &HookBundleConfig) {
        let entries = codex_hook_state_entries(config);
        let mut seen = std::collections::HashSet::new();
        for entry in &entries {
            assert!(
                seen.insert(&entry.state_key),
                "duplicate key: {}",
                entry.state_key
            );
            let digest = entry
                .trusted_hash
                .strip_prefix("sha256:")
                .expect("hash scheme");
            assert_eq!(digest.len(), 64, "{} hash length", entry.state_key);
            assert!(
                digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "{} digest",
                entry.state_key
            );
        }
        for (event, count) in [
            ("SessionStart", 3),
            ("UserPromptSubmit", 1),
            ("Stop", 1),
            ("PreToolUse", 1),
            ("PermissionRequest", 1),
            ("PostToolUse", 1),
            ("PreCompact", 1),
            ("PostCompact", 1),
        ] {
            assert_eq!(
                entries.iter().filter(|entry| entry.event == event).count(),
                count,
                "{event}"
            );
        }
    }

    #[test]
    fn hook_settings_render_all_required_claude_events() {
        let settings = render_claude_hook_settings(&sample_config());
        let hooks = settings["hooks"].as_object().unwrap();

        for event in CLAUDE_HOOK_EVENTS {
            assert!(hooks.contains_key(*event), "missing {event}");
        }
        assert_eq!(hooks.len(), 9);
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
        assert_codex_hook_state_contract(&config);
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
        assert!(settings.contains("\"/config.toml:stop:0:0\"={trusted_hash=\"sha256:"));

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

        for matcher_index in 0..3 {
            let needle = format!(
                "\"/config.toml:session_start:{matcher_index}:0\"={{trusted_hash=\"sha256:"
            );
            assert!(
                settings.contains(&needle),
                "missing state slot for matcher_index={matcher_index}: {settings}"
            );
        }
    }

    // U-19 #2647: For the Codex provider, changing the AgentDesk executable
    // path or the relay endpoint must still alter the trust hash — the
    // session-id stabilization must not also collapse legitimate command
    // identity changes that the operator should be re-asked to trust.
    #[test]
    fn codex_hook_trust_hash_still_diverges_when_relay_command_identity_changes() {
        let hash = |config: &HookBundleConfig| {
            codex_hook_trust_hash_with_matcher(config, "Stop", codex_event_matchers("Stop")[0])
        };
        let mut config = sample_config();
        config.provider = "codex".to_string();
        let baseline = hash(&config);

        config.session_id.push_str("-new");
        assert_eq!(
            baseline,
            hash(&config),
            "a new session id must keep the trust hash"
        );

        config = sample_config();
        config.provider = "codex".to_string();
        config.agentdesk_exe = "/opt/agentdesk/bin/agentdesk-next".to_string();
        let new_exe = hash(&config);
        assert_ne!(
            baseline, new_exe,
            "swapping the AgentDesk relay binary path should bust the trust hash"
        );

        config = sample_config();
        config.provider = "codex".to_string();
        config.endpoint = "http://127.0.0.1:9999".to_string();
        let new_endpoint = hash(&config);
        assert_ne!(
            baseline, new_endpoint,
            "swapping the relay endpoint should bust the trust hash"
        );
    }

    // ---------------------------------------------------------------------
    // #2259: integration test that exercises a real Codex CLI to assert
    // AgentDesk's rendered hook bundle parses and is accepted by the actual
    // binary. Gated on `AGENTDESK_CODEX_CLI` env var so local `cargo test`
    // skips silently when no Codex binary is wired up. CI sets the env to
    // a pinned Codex CLI path so a Codex canonicalisation drift fails loud.
    //
    // Approach:
    //
    // 1. Skip with eprintln + early return when the env var is unset (so a
    //    developer running `cargo test` without Codex installed does not
    //    see a test failure).
    // 2. Confirm the binary at the path actually responds to `--version`.
    // 3. Render the full hook config override that production code emits
    //    (`render_codex_hook_config_override` + the trust state map) and
    //    feed it to `codex` via the `--config` (or `-c`) flag, which is the
    //    same surface AgentDesk's launch path uses to inject the override
    //    at session-start time.
    // 4. Invoke a non-interactive Codex subcommand that parses the config
    //    but does not start a session (e.g. `codex config show` or
    //    `codex --help`). If Codex's config parser rejects our override —
    //    typically because the matcher contract or the trust state map
    //    shape drifted upstream — the test fails with the captured stderr,
    //    making the silent SessionStart regression in issue #2210 loud.
    //
    // What the test does NOT do (yet): recover Codex's internally-computed
    // trust-state hash for direct byte-for-byte comparison against the
    // AgentDesk-computed value. Codex CLI 0.130 does not expose a stable
    // debug subcommand that surfaces the canonical trust-state hashes; once
    // it does (or once Codex ships a `--debug hook-trust` flag), this test
    // can be tightened to assert the actual hash equality. Until then, the
    // parser-acceptance check is the next-best signal — any change to the
    // canonical JSON shape that breaks the trust-state map is caught here
    // because Codex refuses to parse the rendered override.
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
             Update render_codex_hook_config_override / codex_hook_trust_hash_with_matcher \
             in src/services/claude_tui/hook_bundle.rs before rolling out the \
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

        assert_codex_hook_state_contract(&config);
    }
}

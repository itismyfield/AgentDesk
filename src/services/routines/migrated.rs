use serde_json::Value;
use std::collections::HashMap;

use crate::error::{AppError, AppResult};
use crate::services::operator_connectors::{
    OptionalConnectorState, optional_connector_status_by_id,
};

pub fn is_migrated_launchd_script_ref(script_ref: &str) -> bool {
    script_ref.starts_with("migrated-launchd/")
}

pub fn validate_migrated_launchd_activation(
    script: &super::loader::LoadedRoutineScript,
    checkpoint: Option<&Value>,
) -> AppResult<()> {
    let script_ref = script.script_ref.as_str();
    if !is_migrated_launchd_script_ref(script_ref) {
        return Ok(());
    }
    let metadata = Some(&script.metadata);
    validate_migrated_launchd_entrypoint(script_ref, metadata, &script.root)?;
    validate_migrated_launchd_required_paths(script_ref, metadata, checkpoint)?;
    validate_migrated_launchd_required_connectors(script_ref, metadata, checkpoint)
}

fn validate_migrated_launchd_entrypoint(
    script_ref: &str,
    metadata: Option<&Value>,
    routine_root: &std::path::Path,
) -> AppResult<()> {
    let relative = migrated_launchd_entrypoint_relative_path(metadata)?.ok_or_else(|| {
        AppError::conflict(format!(
            "migrated routine {script_ref} is invalid: metadata must declare a shell entrypoint"
        ))
    })?;
    let missing = || {
        AppError::conflict(format!(
            "migrated routine {script_ref} is invalid: shell entrypoint not found within its loaded routine root"
        ))
    };
    let root = routine_root.canonicalize().map_err(|_| missing())?;
    let path = root.join(relative).canonicalize().map_err(|_| missing())?;
    if path.starts_with(root) && path.is_file() {
        Ok(())
    } else {
        Err(missing())
    }
}

fn migrated_launchd_entrypoint_relative_path(
    metadata: Option<&Value>,
) -> AppResult<Option<std::path::PathBuf>> {
    for pointer in ["/migrated_launchd/entrypoint", "/portable/entrypoint"] {
        let Some(value) = metadata.and_then(|metadata| metadata.pointer(pointer)) else {
            continue;
        };
        let raw = value
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                AppError::conflict(format!(
                    "migrated routine metadata field {pointer} must be a non-empty string"
                ))
            })?;
        return validate_relative_entrypoint_path(raw).map(Some);
    }
    Ok(None)
}

fn validate_relative_entrypoint_path(raw_path: &str) -> AppResult<std::path::PathBuf> {
    let normalized = raw_path.trim().replace('\\', "/");
    let path = std::path::PathBuf::from(&normalized);
    if normalized.contains(':')
        || path.as_os_str().is_empty()
        || path
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err(AppError::conflict(
            "migrated routine metadata entrypoint must be relative to its routine root",
        ));
    }
    Ok(path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequiredPathKind {
    Any,
    File,
    Dir,
}

impl RequiredPathKind {
    fn from_value(value: Option<&Value>) -> AppResult<Self> {
        let Some(value) = value else {
            return Ok(Self::Any);
        };
        let Some(kind) = value
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return Err(AppError::conflict(
                "migrated routine required path kind must be a non-empty string",
            ));
        };
        match kind {
            "any" | "path" => Ok(Self::Any),
            "file" => Ok(Self::File),
            "dir" | "directory" => Ok(Self::Dir),
            other => Err(AppError::conflict(format!(
                "unsupported migrated routine required path kind '{other}'"
            ))),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Any => "path",
            Self::File => "file",
            Self::Dir => "directory",
        }
    }

    fn exists(self, path: &std::path::Path) -> bool {
        match self {
            Self::Any => path.exists(),
            Self::File => path.is_file(),
            Self::Dir => path.is_dir(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RequiredPath {
    label: String,
    path: std::path::PathBuf,
    kind: RequiredPathKind,
}

fn validate_migrated_launchd_required_paths(
    script_ref: &str,
    metadata: Option<&Value>,
    checkpoint: Option<&Value>,
) -> AppResult<()> {
    let mut required_paths = migrated_required_paths_from_metadata(metadata)?;
    required_paths.extend(migrated_required_paths_from_checkpoint(checkpoint)?);
    for required in required_paths {
        if required.kind.exists(&required.path) {
            continue;
        }
        return Err(AppError::conflict(format!(
            "migrated routine {script_ref} is invalid: required {} '{}' not found: {}",
            required.kind.label(),
            required.label,
            required.path.display()
        )));
    }
    Ok(())
}

fn migrated_required_paths_from_checkpoint(
    checkpoint: Option<&Value>,
) -> AppResult<Vec<RequiredPath>> {
    migrated_required_paths_from_value("checkpoint", checkpoint)
}

fn migrated_required_paths_from_metadata(metadata: Option<&Value>) -> AppResult<Vec<RequiredPath>> {
    migrated_required_paths_from_value("metadata", metadata)
}

fn migrated_required_paths_from_value(
    source: &str,
    value: Option<&Value>,
) -> AppResult<Vec<RequiredPath>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let mut paths = Vec::new();
    for pointer in [
        "/migrated_launchd/required_paths",
        "/portable/required_paths",
    ] {
        let Some(value) = value.pointer(pointer) else {
            continue;
        };
        let Some(entries) = value.as_array() else {
            return Err(AppError::conflict(format!(
                "migrated routine {source} field {pointer} must be an array"
            )));
        };
        for entry in entries {
            if let Some(required) = parse_migrated_required_path(entry)? {
                paths.push(required);
            }
        }
    }
    Ok(paths)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RequiredConnector {
    id: String,
    label: String,
}

fn validate_migrated_launchd_required_connectors(
    script_ref: &str,
    metadata: Option<&Value>,
    checkpoint: Option<&Value>,
) -> AppResult<()> {
    let mut required_connectors = migrated_required_connectors_from_value("metadata", metadata)?;
    required_connectors.extend(migrated_required_connectors_from_value(
        "checkpoint",
        checkpoint,
    )?);
    for required in required_connectors {
        if migrated_required_connector_is_ready(&required.id) {
            continue;
        }
        let Some(status) = optional_connector_status_by_id(&required.id) else {
            return Err(AppError::conflict(format!(
                "migrated routine {script_ref} is invalid: unsupported required connector '{}'",
                required.id
            )));
        };
        if status.state == OptionalConnectorState::Ready {
            continue;
        }
        let setup = if status.setup_actions.is_empty() {
            String::new()
        } else {
            format!(" setup: {}", status.setup_actions.join(" | "))
        };
        return Err(AppError::conflict(format!(
            "migrated routine {script_ref} is invalid: required connector '{}' is {}: {}{}",
            required.label,
            status.state.as_str(),
            status.detail,
            setup
        )));
    }
    Ok(())
}

fn migrated_required_connector_is_ready(id: &str) -> bool {
    match id {
        "obsidian_skill_root" => migrated_env_path("AGENTDESK_OBSIDIAN_SKILL_ROOT")
            .as_deref()
            .is_some_and(crate::services::operator_connectors::obsidian_skill_root_contains_skill),
        "obsidian_agent_prompts" => migrated_env_path("AGENTDESK_OBSIDIAN_AGENTS_SRC")
            .as_deref()
            .is_some_and(std::path::Path::is_dir),
        _ => false,
    }
}

fn migrated_required_connectors_from_value(
    source: &str,
    value: Option<&Value>,
) -> AppResult<Vec<RequiredConnector>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let mut connectors = Vec::new();
    for pointer in [
        "/migrated_launchd/required_connectors",
        "/portable/required_connectors",
    ] {
        let Some(value) = value.pointer(pointer) else {
            continue;
        };
        let Some(entries) = value.as_array() else {
            return Err(AppError::conflict(format!(
                "migrated routine {source} field {pointer} must be an array"
            )));
        };
        for entry in entries {
            if let Some(required) = parse_migrated_required_connector(entry)? {
                connectors.push(required);
            }
        }
    }
    Ok(connectors)
}

fn parse_migrated_required_connector(value: &Value) -> AppResult<Option<RequiredConnector>> {
    if let Some(id) = value.as_str() {
        let id = id.trim();
        if id.is_empty() {
            return Err(AppError::conflict(
                "migrated routine required connector must not be empty",
            ));
        }
        return Ok(Some(RequiredConnector {
            id: id.to_string(),
            label: id.to_string(),
        }));
    }

    let Some(object) = value.as_object() else {
        return Err(AppError::conflict(
            "migrated routine required connector must be a string or object",
        ));
    };
    if object
        .get("required")
        .and_then(Value::as_bool)
        .is_some_and(|required| !required)
    {
        return Ok(None);
    }
    let id = object
        .get("id")
        .or_else(|| object.get("connector"))
        .or_else(|| object.get("capability"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AppError::conflict("migrated routine required connector object needs a non-empty id")
        })?;
    let label = object
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(id);
    Ok(Some(RequiredConnector {
        id: id.to_string(),
        label: label.to_string(),
    }))
}

fn parse_migrated_required_path(value: &Value) -> AppResult<Option<RequiredPath>> {
    if let Some(path) = value.as_str() {
        let raw_path = path.trim();
        if raw_path.is_empty() {
            return Err(AppError::conflict(
                "migrated routine required path must not be empty",
            ));
        }
        return Ok(Some(RequiredPath {
            label: raw_path.to_string(),
            path: expand_migrated_required_path(raw_path)?,
            kind: RequiredPathKind::Any,
        }));
    }

    let Some(object) = value.as_object() else {
        return Err(AppError::conflict(
            "migrated routine required path must be a string or object",
        ));
    };
    if object
        .get("required")
        .and_then(Value::as_bool)
        .is_some_and(|required| !required)
    {
        return Ok(None);
    }
    let raw_path = object
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| {
            AppError::conflict("migrated routine required path object needs a non-empty path")
        })?;
    let label = object
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .unwrap_or(raw_path);
    Ok(Some(RequiredPath {
        label: label.to_string(),
        path: expand_migrated_required_path(raw_path)?,
        kind: RequiredPathKind::from_value(object.get("kind"))?,
    }))
}

fn expand_migrated_required_path(raw_path: &str) -> AppResult<std::path::PathBuf> {
    let trimmed = raw_path.trim();
    if trimmed == "~" {
        return dirs::home_dir().ok_or_else(|| {
            AppError::conflict("migrated routine required path uses ~ but home is unavailable")
        });
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = dirs::home_dir().ok_or_else(|| {
            AppError::conflict("migrated routine required path uses ~ but home is unavailable")
        })?;
        return Ok(home.join(rest));
    }
    if let Some(rest) = trimmed.strip_prefix("${")
        && let Some((name, suffix)) = rest.split_once('}')
    {
        return expand_migrated_env_required_path(name, suffix);
    }
    if let Some(rest) = trimmed.strip_prefix('$') {
        let name_len = rest
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
            .map(char::len_utf8)
            .sum::<usize>();
        if name_len > 0 {
            let (name, suffix) = rest.split_at(name_len);
            return expand_migrated_env_required_path(name, suffix);
        }
    }
    Ok(std::path::PathBuf::from(trimmed))
}

fn expand_migrated_env_required_path(
    env_name: &str,
    suffix: &str,
) -> AppResult<std::path::PathBuf> {
    let base = migrated_env_path(env_name).ok_or_else(|| {
        AppError::conflict(format!(
            "migrated routine required path references unset env var {env_name}"
        ))
    })?;
    let suffix = suffix.trim_start_matches(['/', '\\']);
    if suffix.is_empty() {
        Ok(base)
    } else {
        Ok(base.join(suffix))
    }
}

fn migrated_env_path(env_name: &str) -> Option<std::path::PathBuf> {
    if let Some(value) = std::env::var_os(env_name).filter(|value| !value.is_empty()) {
        return Some(std::path::PathBuf::from(value));
    }
    let profile_env = migrated_zprofile_env();
    migrated_env_string_inner(env_name, &profile_env, 0).map(std::path::PathBuf::from)
}

const WORKSPACE_ROOT_ENV: &str = "AGENTDESK_WORKSPACE_ROOT";
const MIGRATED_RESOLVER_ENV_KEYS: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "AGENTDESK_ROOT_DIR",
    WORKSPACE_ROOT_ENV,
    "AGENTDESK_OBSIDIAN_AGENTS_SRC",
    "AGENTDESK_OBSIDIAN_SKILL_ROOT",
];

fn migrated_zprofile_env() -> HashMap<String, String> {
    if !crate::utils::env_flag("AGENTDESK_SOURCE_ZPROFILE", false) {
        return HashMap::new();
    }
    let Some(home) = migrated_home_dir() else {
        return HashMap::new();
    };
    let Ok(contents) = std::fs::read_to_string(home.join(".zprofile")) else {
        return HashMap::new();
    };
    let mut env = HashMap::new();
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let assignment = line.strip_prefix("export ").unwrap_or(line).trim();
        let Some((key, value)) = assignment.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if !MIGRATED_RESOLVER_ENV_KEYS.contains(&key)
            || !key
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            continue;
        }
        let value = strip_shell_quotes(value.trim());
        if !value.is_empty() {
            env.insert(key.to_string(), value);
        }
    }
    env
}

fn migrated_env_string_inner(
    env_name: &str,
    profile_env: &HashMap<String, String>,
    depth: usize,
) -> Option<String> {
    if depth > 16 {
        return None;
    }
    if let Ok(value) = std::env::var(env_name)
        && !value.is_empty()
    {
        return Some(value);
    }
    if let Some(value) = profile_env.get(env_name).filter(|value| !value.is_empty()) {
        return migrated_expand_env_value(value, profile_env, depth + 1);
    }
    let value = migrated_env_default_value(env_name, profile_env, depth + 1)?;
    migrated_expand_env_value(&value, profile_env, depth + 1)
}

fn migrated_env_default_value(
    env_name: &str,
    profile_env: &HashMap<String, String>,
    depth: usize,
) -> Option<String> {
    match env_name {
        "HOME" => migrated_home_dir().map(path_to_string),
        "USERPROFILE" => std::env::var_os("USERPROFILE")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .map(path_to_string),
        "AGENTDESK_ROOT_DIR" => migrated_env_path_string("HOME", profile_env, depth).map(|home| {
            path_to_string(std::path::PathBuf::from(home).join(".adk").join("release"))
        }),
        WORKSPACE_ROOT_ENV => migrated_env_path_string("AGENTDESK_ROOT_DIR", profile_env, depth)
            .map(|root| path_to_string(std::path::PathBuf::from(root).join("workspaces"))),
        _ => None,
    }
}

fn migrated_env_path_string(
    env_name: &str,
    profile_env: &HashMap<String, String>,
    depth: usize,
) -> Option<String> {
    migrated_env_string_inner(env_name, profile_env, depth)
}

fn migrated_home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|value| !value.is_empty())
                .map(std::path::PathBuf::from)
        })
        .or_else(dirs::home_dir)
}

fn migrated_expand_env_value(
    raw_value: &str,
    profile_env: &HashMap<String, String>,
    depth: usize,
) -> Option<String> {
    if depth > 16 {
        return None;
    }
    let value = if raw_value == "~" {
        path_to_string(migrated_home_dir()?)
    } else if let Some(rest) = raw_value.strip_prefix("~/") {
        path_to_string(migrated_home_dir()?.join(rest))
    } else {
        raw_value.to_string()
    };
    let mut expanded = String::new();
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '$' {
            expanded.push(ch);
            continue;
        }
        if chars.peek() == Some(&'{') {
            chars.next();
            let mut expr = String::new();
            for next in chars.by_ref() {
                if next == '}' {
                    break;
                }
                expr.push(next);
            }
            expanded.push_str(&migrated_expand_braced_env(&expr, profile_env, depth + 1)?);
            continue;
        }
        let mut name = String::new();
        while let Some(next) = chars.peek().copied() {
            if next.is_ascii_alphanumeric() || next == '_' {
                name.push(next);
                chars.next();
            } else {
                break;
            }
        }
        if name.is_empty() {
            expanded.push('$');
        } else {
            expanded.push_str(
                &migrated_env_string_inner(&name, profile_env, depth + 1).unwrap_or_default(),
            );
        }
    }
    Some(expanded)
}

fn migrated_expand_braced_env(
    expr: &str,
    profile_env: &HashMap<String, String>,
    depth: usize,
) -> Option<String> {
    if let Some((name, fallback)) = expr.split_once(":-") {
        let name = name.trim();
        if let Some(value) = migrated_env_string_inner(name, profile_env, depth + 1)
            && !value.is_empty()
        {
            return Some(value);
        }
        return migrated_expand_env_value(fallback, profile_env, depth + 1);
    }
    let name = expr.trim();
    Some(migrated_env_string_inner(name, profile_env, depth + 1).unwrap_or_default())
}

fn strip_shell_quotes(value: &str) -> String {
    let value = value.trim();
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        return value[1..value.len() - 1].to_string();
    }
    value.to_string()
}

fn path_to_string(path: std::path::PathBuf) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use serde_json::json;

    use super::{
        validate_migrated_launchd_entrypoint, validate_migrated_launchd_required_connectors,
        validate_migrated_launchd_required_paths,
    };

    struct MigratedEnvGuard {
        _env: [crate::config::TestEnvVarGuard; 9],
        _lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
    }

    fn env_lock() -> MigratedEnvGuard {
        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let env = MIGRATED_ENV_TEST_VARS
            .map(crate::config::TestEnvVarGuard::capture_after_shared_test_env_lock);
        MigratedEnvGuard {
            _env: env,
            _lock: lock,
        }
    }

    const MIGRATED_ENV_TEST_VARS: [&str; 9] = [
        "HOME",
        "USERPROFILE",
        "AGENTDESK_SOURCE_ZPROFILE",
        "AGENTDESK_ROOT_DIR",
        "AGENTDESK_WORKSPACE_ROOT",
        "OBSIDIAN_VAULT_ROOT",
        "OBSIDIAN_REMOTE_VAULT_ROOT",
        "AGENTDESK_OBSIDIAN_AGENTS_SRC",
        "AGENTDESK_OBSIDIAN_SKILL_ROOT",
    ];

    const ENV_FIXTURES: &[fn()] = &[
        migrated_launchd_required_path_validation_uses_zprofile_env,
        migrated_launchd_required_connector_validation_blocks_missing_connector,
        migrated_launchd_required_connector_validation_accepts_ready_connector,
        migrated_launchd_required_connector_validation_uses_zprofile_skill_root,
        migrated_launchd_required_paths_honor_workspace_root,
    ];

    fn check_teardown(index: usize, present: bool) {
        crate::config::test_env::teardown_probe::assert_scope_isolated(
            present,
            false,
            ENV_FIXTURES[index],
        );
    }

    fn check_panic(index: usize, present: bool) {
        crate::config::test_env::panic_probe::assert_restores_on_return_and_panic(
            &MIGRATED_ENV_TEST_VARS,
            present,
            ENV_FIXTURES[index],
        );
    }

    fn observe_home(home: &std::path::Path) {
        crate::config::test_env::panic_probe::checkpoint_changes(&[
            ("HOME", Some(home.as_os_str())),
            ("USERPROFILE", None),
            ("AGENTDESK_SOURCE_ZPROFILE", Some(std::ffi::OsStr::new("1"))),
            ("AGENTDESK_OBSIDIAN_SKILL_ROOT", None),
        ]);
    }

    fn observe_skill(root: &std::path::Path) {
        crate::config::test_env::panic_probe::checkpoint_changes(&[(
            "AGENTDESK_OBSIDIAN_SKILL_ROOT",
            Some(root.as_os_str()),
        )]);
    }

    #[test]
    fn zprofile_paths_teardown_present() {
        check_teardown(0, true);
    }

    #[test]
    fn zprofile_paths_teardown_absent() {
        check_teardown(0, false);
    }

    #[test]
    fn zprofile_paths_restores_env_after_panic_present() {
        check_panic(0, true);
    }

    #[test]
    fn zprofile_paths_restores_env_after_panic_absent() {
        check_panic(0, false);
    }

    #[test]
    fn missing_connector_restores_env_after_panic_present() {
        check_panic(1, true);
    }

    #[test]
    fn missing_connector_restores_env_after_panic_absent() {
        check_panic(1, false);
    }

    #[test]
    fn ready_connector_restores_env_after_panic_present() {
        check_panic(2, true);
    }

    #[test]
    fn ready_connector_restores_env_after_panic_absent() {
        check_panic(2, false);
    }

    #[test]
    fn zprofile_connector_teardown_present() {
        check_teardown(3, true);
    }

    #[test]
    fn zprofile_connector_teardown_absent() {
        check_teardown(3, false);
    }

    #[test]
    fn zprofile_connector_restores_env_after_panic_present() {
        check_panic(3, true);
    }

    #[test]
    fn zprofile_connector_restores_env_after_panic_absent() {
        check_panic(3, false);
    }

    #[test]
    fn workspace_root_restores_env_after_panic_present() {
        check_panic(4, true);
    }

    #[test]
    fn workspace_root_restores_env_after_panic_absent() {
        check_panic(4, false);
    }

    #[test]
    fn migrated_launchd_required_paths_honor_workspace_root() {
        let _lock = env_lock();
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("project");
        unsafe { std::env::set_var("AGENTDESK_WORKSPACE_ROOT", temp.path()) };
        crate::config::test_env::panic_probe::checkpoint_changes(&[(
            "AGENTDESK_WORKSPACE_ROOT",
            Some(temp.path().as_os_str()),
        )]);
        let metadata = json!({
            "migrated_launchd": {
                "required_paths": [{"path": "$AGENTDESK_WORKSPACE_ROOT/project", "kind": "dir"}]
            }
        });
        let script = "migrated-launchd/operator-task.js";
        let error = validate_migrated_launchd_required_paths(script, Some(&metadata), None)
            .expect_err("missing declared workspace directory must block validation");
        assert_eq!(error.status(), StatusCode::CONFLICT);
        std::fs::create_dir(&dir).unwrap();
        validate_migrated_launchd_required_paths(script, Some(&metadata), None)
            .expect("declared directory under the workspace root should pass");
    }

    #[test]
    fn migrated_launchd_entrypoint_validation_requires_a_declaration() {
        let error = validate_migrated_launchd_entrypoint(
            "migrated-launchd/operator-briefing.js",
            None,
            std::path::Path::new("."),
        )
        .unwrap_err();
        assert_eq!(error.status(), StatusCode::CONFLICT);
        assert!(
            error
                .message()
                .contains("metadata must declare a shell entrypoint")
        );
    }

    #[test]
    fn migrated_launchd_entrypoint_validation_uses_its_loaded_root_only() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("routines");
        std::fs::create_dir(&root).unwrap();
        let script = "migrated-launchd/operator-job.js";
        let metadata = |entrypoint: &str| json!({"migrated_launchd":{"entrypoint":entrypoint}});
        std::fs::write(temp.path().join("job.sh"), "").unwrap();
        assert!(
            validate_migrated_launchd_entrypoint(script, Some(&metadata("job.sh")), &root).is_err()
        );
        for invalid in ["../job.sh", "/job.sh", r"C:\job.sh", "."] {
            assert!(
                validate_migrated_launchd_entrypoint(script, Some(&metadata(invalid)), &root)
                    .is_err()
            );
        }
        #[cfg(unix)]
        {
            let entry = root.join("job.sh");
            std::os::unix::fs::symlink(temp.path().join("job.sh"), &entry).unwrap();
            assert!(
                validate_migrated_launchd_entrypoint(script, Some(&metadata("job.sh")), &root)
                    .is_err()
            );
            std::fs::remove_file(entry).unwrap();
        }
        std::fs::write(root.join("job.sh"), "").unwrap();
        validate_migrated_launchd_entrypoint(script, Some(&metadata("job.sh")), &root).unwrap();
    }

    #[test]
    fn migrated_launchd_required_path_validation_rejects_missing_path() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing-vault");
        let checkpoint = json!({
            "migrated_launchd": {
                "required_paths": [
                    { "label": "operator vault", "path": missing, "kind": "dir" }
                ]
            }
        });

        let err = validate_migrated_launchd_required_paths(
            "migrated-launchd/queue-stability-batch.js",
            None,
            Some(&checkpoint),
        )
        .expect_err("missing required path must block migrated routine enablement");

        assert_eq!(err.status(), StatusCode::CONFLICT);
        assert!(
            err.message()
                .contains("migrated routine migrated-launchd/queue-stability-batch.js is invalid")
        );
        assert!(
            err.message()
                .contains("required directory 'operator vault' not found")
        );
    }

    #[test]
    fn migrated_launchd_required_path_validation_accepts_existing_file() {
        let temp = tempfile::tempdir().unwrap();
        let prompt = temp.path().join("prompt.md");
        std::fs::write(&prompt, "prompt").unwrap();
        let checkpoint = json!({
            "portable": {
                "required_paths": [
                    { "label": "operator prompt", "path": prompt, "kind": "file" },
                    { "label": "optional legacy path", "path": temp.path().join("missing"), "required": false }
                ]
            }
        });

        validate_migrated_launchd_required_paths(
            "migrated-launchd/queue-stability-batch.js",
            None,
            Some(&checkpoint),
        )
        .expect("existing required file should pass");
    }

    #[test]
    fn migrated_launchd_required_path_validation_uses_zprofile_env() {
        let _lock = env_lock();
        let temp = tempfile::tempdir().unwrap();
        let skill_root = temp.path().join("profile-skills");
        let custom = skill_root.join("custom");
        std::fs::create_dir_all(&custom).unwrap();
        std::fs::write(custom.join("SKILL.md"), "# Custom\n").unwrap();
        std::fs::write(
            temp.path().join(".zprofile"),
            format!(
                "export AGENTDESK_OBSIDIAN_SKILL_ROOT=\"{}\"\n",
                skill_root.display()
            ),
        )
        .unwrap();
        unsafe {
            std::env::set_var("HOME", temp.path());
            std::env::remove_var("USERPROFILE");
            std::env::set_var("AGENTDESK_SOURCE_ZPROFILE", "1");
            std::env::remove_var("AGENTDESK_OBSIDIAN_SKILL_ROOT");
        }
        observe_home(temp.path());
        let checkpoint = json!({
            "migrated_launchd": {
                "required_paths": [
                    {
                        "label": "custom skill",
                        "path": "$AGENTDESK_OBSIDIAN_SKILL_ROOT/custom/SKILL.md",
                        "kind": "file"
                    }
                ]
            }
        });

        validate_migrated_launchd_required_paths(
            "migrated-launchd/queue-stability-batch.js",
            None,
            Some(&checkpoint),
        )
        .expect("zprofile-only migrated env should satisfy required path validation");
    }

    #[test]
    fn migrated_launchd_required_connector_validation_blocks_missing_connector() {
        let _lock = env_lock();
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing-skills");
        unsafe { std::env::set_var("AGENTDESK_OBSIDIAN_SKILL_ROOT", &missing) };
        observe_skill(&missing);
        let metadata = json!({
            "migrated_launchd": {
                "required_connectors": ["obsidian_skill_root"]
            }
        });

        let err = validate_migrated_launchd_required_connectors(
            "migrated-launchd/operator-briefing.js",
            Some(&metadata),
            None,
        )
        .expect_err("missing required connector must block enablement");

        assert_eq!(err.status(), StatusCode::CONFLICT);
        assert!(
            err.message()
                .contains("required connector 'obsidian_skill_root' is missing_path")
        );
    }

    #[test]
    fn migrated_launchd_required_connector_validation_accepts_ready_connector() {
        let _lock = env_lock();
        let temp = tempfile::tempdir().unwrap();
        let skill = temp.path().join("operator-briefing");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "# Operator briefing\n").unwrap();
        unsafe { std::env::set_var("AGENTDESK_OBSIDIAN_SKILL_ROOT", temp.path()) };
        observe_skill(temp.path());
        let metadata = json!({
            "migrated_launchd": {
                "required_connectors": [
                    { "id": "obsidian_skill_root", "label": "Obsidian skills" }
                ]
            }
        });

        validate_migrated_launchd_required_connectors(
            "migrated-launchd/operator-briefing.js",
            Some(&metadata),
            None,
        )
        .expect("ready connector should pass validation");
    }

    #[test]
    fn migrated_launchd_required_connector_validation_uses_zprofile_skill_root() {
        let _lock = env_lock();
        let temp = tempfile::tempdir().unwrap();
        let skill_root = temp.path().join("profile-skills");
        let skill = skill_root.join("operator-briefing");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "# AI\n").unwrap();
        std::fs::write(
            temp.path().join(".zprofile"),
            format!(
                "export AGENTDESK_OBSIDIAN_SKILL_ROOT=\"{}\"\n",
                skill_root.display()
            ),
        )
        .unwrap();
        unsafe {
            std::env::set_var("HOME", temp.path());
            std::env::remove_var("USERPROFILE");
            std::env::set_var("AGENTDESK_SOURCE_ZPROFILE", "1");
            std::env::remove_var("AGENTDESK_OBSIDIAN_SKILL_ROOT");
        }
        observe_home(temp.path());
        let metadata = json!({
            "migrated_launchd": {
                "required_connectors": ["obsidian_skill_root"]
            }
        });

        validate_migrated_launchd_required_connectors(
            "migrated-launchd/operator-briefing.js",
            Some(&metadata),
            None,
        )
        .expect("zprofile-only skill root should satisfy migrated connector validation");
    }
}

use crate::services::codex::CodexLaunchOptions;
use crate::services::codex_tui::session::{self, LaunchEvidenceFile};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

fn hash_field(hasher: &mut Sha256, label: &str, value: &str) {
    hasher.update(label.len().to_le_bytes());
    hasher.update(label.as_bytes());
    hasher.update(value.len().to_le_bytes());
    hasher.update(value.as_bytes());
}

const LAUNCH_OPTIONS_SCHEMA: &str = "agentdesk-codex-tui-launch-v1";

fn launch_option_fields(options: &CodexLaunchOptions) -> Vec<(&'static str, String)> {
    let optional = |value: Option<String>| value.unwrap_or_else(|| "<none>".to_string());
    let mut fields = vec![
        ("model", optional(options.model.clone())),
        (
            "reasoning_effort",
            optional(options.reasoning_effort.clone()),
        ),
        (
            "compact_token_limit",
            optional(options.compact_token_limit.map(|value| value.to_string())),
        ),
        ("readonly_mode", options.readonly_mode.to_string()),
        (
            "fast_mode_enabled",
            optional(options.fast_mode_enabled.map(|value| value.to_string())),
        ),
        ("cwd", optional(options.cwd.clone())),
    ];
    fields.extend(
        options
            .add_dirs
            .iter()
            .map(|add_dir| ("add_dir", add_dir.clone())),
    );
    let hooks_enabled = crate::services::codex::codex_direct_tui_hook_overrides_enabled();
    fields.push(("direct_tui_hooks", hooks_enabled.to_string()));
    fields
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct LaunchOptionsSnapshot {
    schema: String,
    fingerprint: String,
    fields: BTreeMap<String, Vec<String>>,
}

impl LaunchOptionsSnapshot {
    pub(crate) fn of(options: &CodexLaunchOptions) -> Self {
        Self::from_fields(launch_option_fields(options))
    }

    fn from_fields(options: Vec<(&str, String)>) -> Self {
        let mut hasher = Sha256::new();
        hash_field(&mut hasher, "schema", LAUNCH_OPTIONS_SCHEMA);
        let mut fields = BTreeMap::<String, Vec<String>>::new();
        for (label, value) in options {
            hash_field(&mut hasher, label, &value);
            fields.entry(label.to_string()).or_default().push(value);
        }
        Self {
            schema: LAUNCH_OPTIONS_SCHEMA.to_string(),
            fingerprint: format!("{:x}", hasher.finalize()),
            fields,
        }
    }

    fn changes_from(&self, stored: &Self) -> Vec<LaunchOptionChange> {
        let names: BTreeSet<_> = self.fields.keys().chain(stored.fields.keys()).collect();
        names
            .into_iter()
            .filter_map(|name| {
                let before = stored.fields.get(name).map(Vec::as_slice);
                let after = self.fields.get(name).map(Vec::as_slice);
                let removed = after.is_none() && name != "add_dir";
                (before != after).then(|| LaunchOptionChange {
                    name: name.clone(),
                    removed,
                    before: if removed {
                        "<redacted>"
                    } else {
                        diagnostic_value(name, before)
                    }
                    .into(),
                    after: diagnostic_value(name, after).into(),
                })
            })
            .collect()
    }
}

pub(crate) fn write_snapshot(
    tmux_session_name: &str,
    snapshot: &LaunchOptionsSnapshot,
    nonce: &str,
) -> Result<(), String> {
    let fingerprint = format!("{nonce} {}", snapshot.fingerprint);
    session::write_codex_tui_launch_options_fingerprint(tmux_session_name, &fingerprint)?;
    let written = serde_json::to_string(snapshot)
        .map_err(|error| error.to_string())
        .and_then(|json| {
            session::write_codex_tui_launch_options_snapshot(tmux_session_name, &json)
        });
    if let Err(error) = written {
        tracing::warn!(
            tmux_session_name,
            error,
            "Codex TUI launch-options snapshot not recorded; a later mismatch cannot name its fields"
        );
    }
    Ok(())
}

fn diagnostic_value<'a>(field: &str, values: Option<&'a [String]>) -> &'a str {
    let value = match values.unwrap_or_default() {
        [] => return "<none>",
        [value] => value.as_str(),
        _ => return "<redacted>",
    };
    let allowed = value == "<none>"
        || match field {
            "model" => value == "default" || session::codex_model_is_installed(value),
            "reasoning_effort" => {
                matches!(value, "low" | "medium" | "high" | "xhigh" | "max" | "ultra")
            }
            "compact_token_limit" => value.len() <= 20 && value.parse::<u64>().is_ok(),
            "readonly_mode" | "fast_mode_enabled" | "direct_tui_hooks" => {
                matches!(value, "true" | "false")
            }
            _ => false,
        };
    if allowed { value } else { "<redacted>" }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LaunchOptionChange {
    name: String,
    removed: bool,
    before: String,
    after: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LaunchOptionsMismatch {
    Foreign,
    Missing,
    Unreadable(String),
    Changed(Result<Vec<LaunchOptionChange>, String>),
}

impl LaunchOptionsMismatch {
    pub(crate) fn log(&self, tmux_session_name: &str, message: &'static str) {
        tracing::warn!(
            tmux_session_name,
            fallback_reason = "launch_options_changed",
            detail = "eligibility gate rejected reuse",
            launch_options_mismatch = self.kind(),
            changed_fields = self.changed_fields_log().as_str(),
            launch_options_detail = self.detail_log().as_str(),
            "{message}"
        );
    }

    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::Foreign => "foreign",
            Self::Missing => "missing",
            Self::Unreadable(_) => "unreadable",
            Self::Changed(_) => "changed",
        }
    }

    pub(crate) fn changed_field_names(&self) -> Option<Vec<&str>> {
        self.field_names(false)
    }

    fn field_names(&self, include_removed: bool) -> Option<Vec<&str>> {
        match self {
            Self::Changed(Ok(changes)) => Some(
                changes
                    .iter()
                    .filter(|change| include_removed || !change.removed)
                    .map(|change| change.name.as_str())
                    .collect(),
            ),
            _ => None,
        }
    }

    fn changed_fields_log(&self) -> String {
        match (self, self.field_names(true)) {
            (_, Some(names)) => names.join(","),
            (Self::Changed(Err(_)), None) => "unknown".to_string(),
            _ => String::new(),
        }
    }

    pub(super) fn detail_log(&self) -> String {
        match self {
            Self::Foreign => "fingerprint belongs to another execution".into(),
            Self::Missing => "fingerprint missing".to_string(),
            Self::Unreadable(error) => format!("fingerprint unreadable: {error}"),
            Self::Changed(Err(why)) => why.clone(),
            Self::Changed(Ok(changes)) => changes
                .iter()
                .map(|change| format!("{}: {} -> {}", change.name, change.before, change.after))
                .collect::<Vec<_>>()
                .join("; "),
        }
    }
}

fn stored_launch_options_snapshot(
    tmux_session_name: &str,
    stored_fingerprint: &str,
) -> Result<LaunchOptionsSnapshot, String> {
    let text = match session::read_codex_tui_launch_options_snapshot_file(tmux_session_name) {
        LaunchEvidenceFile::Missing => return Err("snapshot missing".to_string()),
        LaunchEvidenceFile::Unreadable(error) => {
            return Err(format!("snapshot unreadable: {error}"));
        }
        LaunchEvidenceFile::Present(text) => text,
    };
    let snapshot: LaunchOptionsSnapshot = serde_json::from_str(&text)
        .map_err(|_| "snapshot unreadable: invalid fields".to_string())?;
    if snapshot.schema != LAUNCH_OPTIONS_SCHEMA {
        return Err("snapshot schema mismatch".to_string());
    }
    if snapshot.fingerprint != stored_fingerprint {
        return Err("snapshot describes another fingerprint".to_string());
    }
    if snapshot.fields.iter().any(|(name, values)| {
        name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            || values.is_empty()
    }) {
        return Err("snapshot unreadable: invalid fields".into());
    }
    Ok(snapshot)
}

fn stored_digest(tmux_session_name: &str, nonce: &str) -> Result<String, LaunchOptionsMismatch> {
    let stored_fingerprint =
        match session::read_codex_tui_launch_options_fingerprint_file(tmux_session_name) {
            LaunchEvidenceFile::Missing => return Err(LaunchOptionsMismatch::Missing),
            LaunchEvidenceFile::Unreadable(error) => {
                return Err(LaunchOptionsMismatch::Unreadable(error));
            }
            LaunchEvidenceFile::Present(fingerprint) => fingerprint,
        };
    let digest = match stored_fingerprint.split_once(' ') {
        Some((stored, digest)) if stored == nonce => digest,
        Some(_) => return Err(LaunchOptionsMismatch::Foreign),
        None => {
            return Err(LaunchOptionsMismatch::Unreadable(
                "missing execution nonce".into(),
            ));
        }
    };
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(LaunchOptionsMismatch::Unreadable("invalid digest".into()));
    }
    Ok(digest.to_owned())
}

pub(crate) fn judge_snapshot(
    tmux_session_name: &str,
    current: &LaunchOptionsSnapshot,
    nonce: &str,
) -> Result<(), LaunchOptionsMismatch> {
    let stored = stored_digest(tmux_session_name, nonce)?;
    if stored == current.fingerprint {
        return Ok(());
    }
    match stored_launch_options_snapshot(tmux_session_name, &stored)
        .map(|stored| current.changes_from(&stored))
    {
        Ok(changes) if changes.is_empty() => Err(LaunchOptionsMismatch::Changed(Err(
            "fingerprint differs without a field change".into(),
        ))),
        Ok(changes) if changes.iter().all(|change| change.removed) => Ok(()),
        changes => Err(LaunchOptionsMismatch::Changed(changes)),
    }
}

pub(crate) fn skips_approvals(tmux_session_name: &str, nonce: &str) -> bool {
    stored_digest(tmux_session_name, nonce)
        .ok()
        .and_then(|digest| stored_launch_options_snapshot(tmux_session_name, &digest).ok())
        .and_then(|mut stored| stored.fields.remove("readonly_mode"))
        .is_some_and(|readonly| readonly == ["false"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removed_launch_fields_do_not_replace_the_execution_or_mask_an_active_change() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let key = "removed-launch-field";
        let nonce = "execution";
        let options = CodexLaunchOptions::new("followup").with_add_dirs(&["/fixture/work"]);
        let current = LaunchOptionsSnapshot::of(&options);
        let mut fields = launch_option_fields(&options);
        let cwd = fields
            .iter()
            .position(|(label, _)| *label == "cwd")
            .unwrap();
        fields.insert(cwd, ("goals_enabled", "true".into()));
        let mut stored = LaunchOptionsSnapshot::from_fields(fields);
        assert_ne!(stored.fingerprint, current.fingerprint);
        write_snapshot(key, &stored, nonce).unwrap();
        assert_eq!(judge_snapshot(key, &current, nonce), Ok(()));
        assert_eq!(
            judge_snapshot(key, &current, "other"),
            Err(LaunchOptionsMismatch::Foreign)
        );

        let mismatch = |options: CodexLaunchOptions| {
            judge_snapshot(key, &LaunchOptionsSnapshot::of(&options), nonce).unwrap_err()
        };
        let mixed = mismatch(options.clone().with_fast_mode_enabled(Some(false)));
        assert_eq!(
            mixed.changed_fields_log(),
            "fast_mode_enabled,goals_enabled"
        );
        assert_eq!(mixed.changed_field_names(), Some(vec!["fast_mode_enabled"]));
        assert_eq!(
            mixed.detail_log(),
            "fast_mode_enabled: <none> -> false; goals_enabled: <redacted> -> <none>"
        );
        let no_dirs = mismatch(options.clone().with_add_dirs(&[]));
        assert_eq!(no_dirs.changed_field_names(), Some(vec!["add_dir"]));

        stored.fields.remove("readonly_mode");
        write_snapshot(key, &stored, nonce).unwrap();
        assert_eq!(
            mismatch(options.clone()).changed_field_names(),
            Some(vec!["readonly_mode"])
        );
        stored.fields.clone_from(&current.fields);
        write_snapshot(key, &stored, nonce).unwrap();
        assert_eq!(mismatch(options).changed_fields_log(), "unknown");
    }
}

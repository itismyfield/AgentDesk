use super::CodexLaunchOptions;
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
        (
            "goals_enabled",
            optional(options.goals_enabled.map(|value| value.to_string())),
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
        let mut hasher = Sha256::new();
        hash_field(&mut hasher, "schema", LAUNCH_OPTIONS_SCHEMA);
        let mut fields = BTreeMap::<String, Vec<String>>::new();
        for (label, value) in launch_option_fields(options) {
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
        let names: BTreeSet<&str> = self
            .fields
            .keys()
            .map(String::as_str)
            .chain(["add_dir"])
            .collect();
        names
            .into_iter()
            .filter_map(|name| {
                let before = stored
                    .fields
                    .get(name)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let after = self.fields.get(name).map(Vec::as_slice).unwrap_or_default();
                (before != after).then(|| LaunchOptionChange {
                    name: name.to_string(),
                    before: diagnostic_value(name, before).to_owned(),
                    after: diagnostic_value(name, after).to_owned(),
                })
            })
            .collect()
    }
}

pub fn write_codex_tui_launch_options_evidence(
    tmux_session_name: &str,
    options: &CodexLaunchOptions,
) -> Result<(), String> {
    write(tmux_session_name, options, None)
}

pub(crate) fn write(
    tmux_session_name: &str,
    options: &CodexLaunchOptions,
    nonce: Option<&str>,
) -> Result<(), String> {
    write_snapshot(
        tmux_session_name,
        &LaunchOptionsSnapshot::of(options),
        nonce,
    )
}

pub(crate) fn write_snapshot(
    tmux_session_name: &str,
    snapshot: &LaunchOptionsSnapshot,
    nonce: Option<&str>,
) -> Result<(), String> {
    let fingerprint = match nonce {
        Some(nonce) => format!("{nonce} {}", snapshot.fingerprint),
        None => snapshot.fingerprint.clone(),
    };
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

fn diagnostic_value<'a>(field: &str, values: &'a [String]) -> &'a str {
    let value = match values {
        [] => return "<none>",
        [value] => value.as_str(),
        _ => return "<redacted>",
    };
    let allowed = value == "<none>"
        || match field {
            "model" => matches!(
                value,
                "default"
                    | "gpt-5"
                    | "gpt-5-codex"
                    | "gpt-5.1-codex-max"
                    | "gpt-5.1-codex-mini"
                    | "gpt-5.2"
                    | "gpt-5.2-codex"
                    | "gpt-5.3-codex"
                    | "gpt-5.3-codex-spark"
                    | "gpt-5.4"
                    | "gpt-5.4-mini"
                    | "gpt-5.5"
                    | "gpt-6-astra"
                    | "gpt-6-luna"
                    | "gpt-6-sol"
                    | "o3"
                    | "o4-mini"
            ),
            "reasoning_effort" => {
                matches!(value, "low" | "medium" | "high" | "xhigh" | "max" | "ultra")
            }
            "compact_token_limit" => value.len() <= 20 && value.parse::<u64>().is_ok(),
            "readonly_mode" | "fast_mode_enabled" | "goals_enabled" | "direct_tui_hooks" => {
                matches!(value, "true" | "false")
            }
            _ => false,
        };
    if allowed { value } else { "<redacted>" }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LaunchOptionChange {
    name: String,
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
            fallback_reason = super::CodexWarmFallbackReason::LaunchOptionsChanged.reason_code(),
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
        match self {
            Self::Changed(Ok(changes)) => {
                Some(changes.iter().map(|change| change.name.as_str()).collect())
            }
            _ => None,
        }
    }

    fn changed_fields_log(&self) -> String {
        match (self, self.changed_field_names()) {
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
    Ok(snapshot)
}

pub(crate) fn judge(
    tmux_session_name: &str,
    options: &CodexLaunchOptions,
    nonce: Option<&str>,
) -> Result<(), LaunchOptionsMismatch> {
    judge_snapshot(
        tmux_session_name,
        &LaunchOptionsSnapshot::of(options),
        nonce,
    )
}

pub(crate) fn judge_snapshot(
    tmux_session_name: &str,
    current: &LaunchOptionsSnapshot,
    nonce: Option<&str>,
) -> Result<(), LaunchOptionsMismatch> {
    let stored_fingerprint =
        match session::read_codex_tui_launch_options_fingerprint_file(tmux_session_name) {
            LaunchEvidenceFile::Missing => return Err(LaunchOptionsMismatch::Missing),
            LaunchEvidenceFile::Unreadable(error) => {
                return Err(LaunchOptionsMismatch::Unreadable(error));
            }
            LaunchEvidenceFile::Present(fingerprint) => fingerprint,
        };
    let stored_fingerprint = match nonce {
        Some(nonce) => match stored_fingerprint.split_once(' ') {
            Some((stored, digest)) if stored == nonce => digest,
            Some(_) => return Err(LaunchOptionsMismatch::Foreign),
            None => {
                return Err(LaunchOptionsMismatch::Unreadable(
                    "missing execution nonce".into(),
                ));
            }
        },
        None => stored_fingerprint.as_str(),
    };
    if stored_fingerprint.len() != 64
        || !stored_fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(LaunchOptionsMismatch::Unreadable("invalid digest".into()));
    }
    if stored_fingerprint == current.fingerprint {
        return Ok(());
    }
    Err(LaunchOptionsMismatch::Changed(
        stored_launch_options_snapshot(tmux_session_name, stored_fingerprint)
            .map(|stored| current.changes_from(&stored)),
    ))
}

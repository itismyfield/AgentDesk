use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_yaml::Value;

const LEGACY_MINUTES: &str = "idle_workspace_minutes";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionIdleConfig {
    pub close_minutes: u64,
    pub new_session_hours: u64,
}

impl Default for SessionIdleConfig {
    fn default() -> Self {
        Self {
            close_minutes: 90,
            new_session_hours: 48,
        }
    }
}

impl SessionIdleConfig {
    pub(crate) fn close_after(self) -> Duration {
        Duration::from_secs(self.close_minutes.saturating_mul(60))
    }

    pub(crate) fn new_session_after(self) -> Duration {
        Duration::from_secs(self.new_session_hours.saturating_mul(3600))
    }
}

pub(super) fn migrate(raw: &str) -> Result<Option<String>> {
    if !raw.contains(LEGACY_MINUTES) {
        return Ok(None);
    }
    let mut expected: Value = serde_yaml::from_str(raw)?;
    let Some(herdr) = expected
        .get_mut("session_hosts")
        .and_then(|hosts| hosts.get_mut("herdr"))
        .and_then(Value::as_mapping_mut)
    else {
        return Ok(None);
    };
    let Some(old) = herdr.remove(LEGACY_MINUTES) else {
        return Ok(None);
    };
    let mut edited = remove_minutes(raw, &expected)?;
    if !old.is_null() && expected["session_idle"].get("close_minutes").is_none() {
        let minutes = old
            .as_u64()
            .context("expected unsigned idle workspace minutes")?;
        let existing = expected.get("session_idle").is_some();
        if existing && !expected["session_idle"].is_mapping() {
            bail!("expected a session_idle mapping");
        }
        expected["session_idle"]["close_minutes"] = Value::from(minutes);
        edited = insert_minutes(&edited, &expected, existing, minutes)?;
    }
    Ok(Some(edited))
}

fn remove_minutes(raw: &str, expected: &Value) -> Result<String> {
    let field = Regex::new(&format!(
        r#"["']?{LEGACY_MINUTES}["']?[ \t]*:[ \t]*[^,}}#\r\n]*,?"#
    ))?;
    for span in field.find_iter(raw) {
        for replacement in ["", "{}"] {
            let mut range = span.range();
            let line = raw[..range.start].rsplit('\n').next().unwrap_or_default();
            if replacement.is_empty()
                && line.trim().is_empty()
                && raw[range.end..].starts_with(['\r', '\n'])
            {
                range.start -= line.len();
                range.end += if raw[range.end..].starts_with("\r\n") {
                    2
                } else {
                    1
                };
            } else {
                range.end = range.start + span.as_str().trim_end().len();
            }
            let mut edited = raw.to_owned();
            edited.replace_range(range, replacement);
            if serde_yaml::from_str::<Value>(&edited).as_ref().ok() == Some(expected) {
                return Ok(edited);
            }
        }
    }
    bail!("cannot remove the legacy idle setting without changing other YAML values")
}

fn insert_minutes(raw: &str, expected: &Value, existing: bool, minutes: u64) -> Result<String> {
    let start = if existing {
        r#"["']?session_idle["']?[ \t]*:"#
    } else {
        r"\A\x{feff}?(?:\s|[#%][^\r\n]*)*(?:---\s+)?"
    };
    let mapping = Regex::new(&format!(r"{start}(?:\s|#[^\r\n]*)*"))?;
    let newline = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    for span in mapping.find_iter(raw) {
        let at = span.end();
        let field = format!("close_minutes: {minutes}");
        let mut edited = raw.to_owned();
        if raw[at..].starts_with('{') {
            let pair = if existing {
                field
            } else {
                format!("session_idle: {{{field}}}")
            };
            edited.insert_str(at + 1, &format!("{pair}, "));
        } else {
            let indent = raw[..at].rsplit('\n').next().unwrap_or_default();
            let pair = if existing {
                field
            } else {
                format!("session_idle:{newline}{indent}  {field}")
            };
            edited.insert_str(at, &format!("{pair}{newline}{indent}"));
        }
        if serde_yaml::from_str::<Value>(&edited).as_ref().ok() == Some(expected) {
            return Ok(edited);
        }
    }
    bail!("cannot insert session_idle.close_minutes without changing other YAML values")
}

pub(super) fn persist(path: &Path, original: &str, migrated: &str) -> Result<()> {
    crate::utils::secret_file::update_private_config(path, Duration::from_secs(2), |current| {
        if current == migrated {
            return Ok(None);
        }
        if current != original {
            return Err(std::io::Error::other(
                "config changed during session_idle migration",
            ));
        }
        Ok(Some(migrated.to_owned()))
    })
    .with_context(|| format!("Failed to migrate config {}", path.display()))?;
    Ok(())
}

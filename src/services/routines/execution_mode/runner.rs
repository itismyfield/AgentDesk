use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum RunnerSpec {
    Quickjs {
        script_ref: String,
    },
    Command {
        program: String,
        args: Vec<String>,
        cwd: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum RunnerRequest {
    Quickjs {
        #[serde(default)]
        script_ref: Option<Value>,
    },
    Command {
        program: String,
        args: Vec<String>,
        cwd: String,
    },
}

impl RunnerSpec {
    pub fn quickjs(script_ref: &str) -> Self {
        Self::Quickjs {
            script_ref: script_ref.to_string(),
        }
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("runner spec serializes to JSON")
    }

    pub fn is_command(&self) -> bool {
        matches!(self, Self::Command { .. })
    }

    pub fn source(&self) -> &str {
        match self {
            Self::Quickjs { script_ref } => script_ref,
            Self::Command { program, .. } => program,
        }
    }
}

pub(in crate::services::routines) fn validate_runner(
    runner: &Value,
    script_ref: Option<&str>,
) -> Result<RunnerSpec, String> {
    if super::super::action::retired_target(runner) {
        return Err("unsupported routine delivery target".into());
    }
    let request = RunnerRequest::deserialize(runner).map_err(|error| {
        format!("runner must be {{kind: quickjs|command}} with valid fields: {error}")
    })?;
    match (request, script_ref) {
        (RunnerRequest::Quickjs { .. }, None) => Err("a quickjs runner requires script_ref".into()),
        (RunnerRequest::Quickjs { script_ref: alias }, Some(script_ref)) => match alias {
            None | Some(Value::Null) => Ok(RunnerSpec::quickjs(script_ref)),
            Some(Value::String(value)) if value.trim().replace('\\', "/") == script_ref => {
                Ok(RunnerSpec::quickjs(script_ref))
            }
            Some(_) => Err(format!(
                "runner.script_ref must match the routine script_ref '{script_ref}'"
            )),
        },
        (RunnerRequest::Command { .. }, Some(_)) => {
            Err("a command runner has no script_ref; omit it".into())
        }
        (RunnerRequest::Command { program, args, cwd }, None) => {
            check_program(&program)?;
            check_cwd(&cwd)?;
            Ok(RunnerSpec::Command { program, args, cwd })
        }
    }
}

fn check_program(program: &str) -> Result<(), String> {
    let path = Path::new(program);
    if !path.is_absolute() {
        return Err(format!(
            "runner.program '{program}' must be an absolute path"
        ));
    }
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("runner.program '{program}' is not accessible: {error}"))?;
    if !metadata.is_file() || !is_executable(&metadata) {
        return Err(format!(
            "runner.program '{program}' is not an executable file"
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &std::fs::Metadata) -> bool {
    true
}

fn check_cwd(cwd: &str) -> Result<(), String> {
    let path = Path::new(cwd);
    if !path.is_absolute() || !path.is_dir() {
        return Err(format!(
            "runner.cwd '{cwd}' must be an existing absolute directory"
        ));
    }
    Ok(())
}

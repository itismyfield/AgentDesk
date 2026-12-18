use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum RunnerSpec {
    Quickjs { script_ref: String },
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

}

pub(in crate::services::routines) fn validate_runner(
    runner: &Value,
    script_ref: Option<&str>,
) -> Result<RunnerSpec, String> {
    if super::super::action::retired_target(runner) {
        return Err("unsupported routine delivery target".into());
    }
    if runner["kind"] != "quickjs" {
        return Err("runner kind must be quickjs".into());
    }
    let script_ref = script_ref.ok_or("a quickjs runner requires script_ref")?;
    match runner.get("script_ref") {
        None | Some(Value::Null) => Ok(RunnerSpec::quickjs(script_ref)),
        Some(Value::String(value)) if value.trim().replace('\\', "/") == script_ref => {
            Ok(RunnerSpec::quickjs(script_ref))
        }
        _ => Err(format!(
            "runner.script_ref must match the routine script_ref '{script_ref}'"
        )),
    }
}

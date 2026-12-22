//! Model selection adapted from T3 Code (MIT), AntigravityAcpSupport.ts.

use serde_json::{Value, json};

const MODEL_CONFIG: &str = "model";
const DEFAULT_MODEL: &str = "antigravity-default";
#[cfg(unix)]
const EFFORT_CONFIG: &str = "thought_level";

#[derive(Default)]
pub(super) struct ModelOptions(Vec<Value>);

impl ModelOptions {
    /// Setup, config updates and successful writes can each replace the advertised options.
    pub(super) fn update(&mut self, payload: &Value) -> bool {
        let Some(options) = payload.get("configOptions").and_then(Value::as_array) else {
            return false;
        };
        self.0.clone_from(options);
        true
    }

    /// Returns a config write only when an explicit, available model needs applying.
    pub(super) fn selection(
        &self,
        session: &str,
        model: Option<&str>,
    ) -> Result<Option<Value>, String> {
        let Some(model) = model.filter(|model| !model.is_empty() && *model != DEFAULT_MODEL) else {
            return Ok(None);
        };
        if self.resolve(model).is_none() {
            return Err(format!(
                "Antigravity model '{model}' is unavailable for this Google account. Select an available model."
            ));
        }
        // An advertised current value already confirms the selection.
        if self.current() == Some(model) {
            return Ok(None);
        }
        Ok(Some(json!({
            "sessionId": session,
            "configId": MODEL_CONFIG,
            "value": model,
        })))
    }

    /// Whether the advertised current value is the requested model or the listed value it names.
    pub(super) fn applied(&self, model: &str) -> bool {
        self.current()
            .is_some_and(|current| current == model || self.resolve(model) == Some(current))
    }

    fn current(&self) -> Option<&str> {
        self.config()?["currentValue"].as_str()
    }

    /// The listed value a request names: an exact value first, else the longest listed family
    /// the request extends with a thinking level (legacy IDs such as `<family>-high`).
    fn resolve(&self, model: &str) -> Option<&str> {
        let values = || self.values();
        values().find(|value| *value == model).or_else(|| {
            values()
                .filter(|value| {
                    model
                        .strip_prefix(*value)
                        .is_some_and(|suffix| suffix.starts_with('-'))
                })
                .max_by_key(|value| value.len())
        })
    }

    /// The current model with the effort it runs at: the advertised thinking level first, else
    /// the level in the current ID, else the one in the `requested` ID the current model applied.
    #[cfg(unix)]
    pub(super) fn selected(&self, requested: Option<&str>) -> Option<SelectedModel> {
        let id = self.current().filter(|s| !s.is_empty())?;
        let name = self
            .resolve(id)
            .and_then(|listed| self.options().find(|o| o["value"] == listed))
            .and_then(|o| o["name"].as_str());
        let effort = self
            .select(EFFORT_CONFIG)
            .and_then(|config| config["currentValue"].as_str())
            .or_else(|| effort_suffix(id))
            .or_else(|| effort_suffix(requested.filter(|model| self.applied(model))?));
        Some(SelectedModel {
            id: id.into(),
            name: name.map(str::to_owned),
            effort: effort.map(str::to_owned),
        })
    }

    fn values(&self) -> impl Iterator<Item = &str> {
        self.options().filter_map(|option| option["value"].as_str())
    }

    fn options(&self) -> impl Iterator<Item = &Value> {
        self.config()
            .and_then(|config| config["options"].as_array())
            .into_iter()
            .flatten()
            .flat_map(|entry| {
                if entry.get("value").is_some() {
                    std::slice::from_ref(entry)
                } else {
                    entry["options"]
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or_default()
                }
            })
    }

    fn config(&self) -> Option<&Value> {
        self.select(MODEL_CONFIG)
    }

    fn select(&self, id: &str) -> Option<&Value> {
        self.0
            .iter()
            .find(|option| option["id"] == id)
            .filter(|option| option["type"] == "select")
    }
}

#[cfg(unix)]
fn effort_suffix(model: &str) -> Option<&str> {
    let (_, level) = model.rsplit_once('-')?;
    matches!(level, "low" | "medium" | "high" | "xhigh" | "max").then_some(level)
}

#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedModel {
    pub id: String,
    pub name: Option<String>,
    pub effort: Option<String>,
}

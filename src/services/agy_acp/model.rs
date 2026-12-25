//! Model selection adapted from T3 Code (MIT), AntigravityAcpSupport.ts.

use serde_json::{Value, json};

const MODEL_CONFIG: &str = "model";
const DEFAULT_MODEL: &str = "antigravity-default";
const EFFORT_CONFIG: &str = "thought_level";

#[derive(Default)]
pub struct ModelOptions {
    advertised: Vec<Value>,
    opened: Vec<Value>,
    listed: Vec<(String, String)>,
}

impl ModelOptions {
    /// Setup, config updates and successful writes can each replace the advertised options.
    pub(super) fn update(&mut self, payload: &Value) -> bool {
        if let Some(models) = payload["models"]["availableModels"].as_array() {
            let entry = |model: &Value| {
                let id = model["modelId"].as_str()?;
                let name = model["name"].as_str().unwrap_or(id);
                Some((id.to_owned(), name.to_owned()))
            };
            self.listed = models.iter().filter_map(entry).collect();
        }
        let Some(options) = payload.get("configOptions").and_then(Value::as_array) else {
            return false;
        };
        if self.opened.is_empty() {
            self.opened.clone_from(options);
        }
        self.advertised.clone_from(options);
        true
    }

    pub(super) fn selection(
        &self,
        session: &str,
        model: Option<&str>,
    ) -> Result<Option<Value>, String> {
        let opened = || current(&self.opened, MODEL_CONFIG).filter(|m| self.resolve(m).is_some());
        let Some(model) = explicit(model).or_else(opened) else {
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
        Ok(Some(config_write(session, MODEL_CONFIG, model)))
    }

    pub(super) fn effort_selection(
        &self,
        session: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Option<Value> {
        let level = effort
            .or_else(|| effort_suffix(explicit(model)?))
            .or_else(|| current(&self.opened, EFFORT_CONFIG))?;
        if !self.choices(EFFORT_CONFIG).any(|o| o["value"] == level) {
            if effort.is_some() {
                tracing::warn!(%level, model = self.current(), "agy session does not offer the channel effort");
            }
            return None;
        }
        (current(&self.advertised, EFFORT_CONFIG) != Some(level))
            .then(|| config_write(session, EFFORT_CONFIG, level))
    }

    /// Whether the advertised current value is the requested model or the listed value it names.
    pub(super) fn applied(&self, model: &str) -> bool {
        self.current()
            .is_some_and(|current| current == model || self.resolve(model) == Some(current))
    }

    pub(super) fn runs_effort(&self, level: &Value) -> bool {
        current(&self.advertised, EFFORT_CONFIG).is_some_and(|current| level == current)
    }

    fn current(&self) -> Option<&str> {
        current(&self.advertised, MODEL_CONFIG)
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

    pub(super) fn selected(&self, requested: Option<&str>) -> Option<SelectedModel> {
        let id = self.current().filter(|s| !s.is_empty())?;
        let name = self
            .resolve(id)
            .and_then(|listed| self.choices(MODEL_CONFIG).find(|o| o["value"] == listed))
            .and_then(|o| o["name"].as_str());
        let effort = current(&self.advertised, EFFORT_CONFIG)
            .or_else(|| effort_suffix(id))
            .or_else(|| effort_suffix(requested.filter(|model| self.applied(model))?));
        Some(SelectedModel {
            id: id.into(),
            name: name.map(str::to_owned),
            effort: effort.map(str::to_owned),
        })
    }

    pub fn listed(&self) -> &[(String, String)] {
        &self.listed
    }

    pub fn efforts(&self, model: Option<&str>) -> Vec<&str> {
        let family = match explicit(model) {
            Some(model) => self.resolve(model),
            None => current(&self.opened, MODEL_CONFIG),
        };
        self.listed
            .iter()
            .filter_map(|(id, _)| {
                let level = effort_suffix(id)?;
                (id.strip_suffix(level)?.strip_suffix('-') == family).then_some(level)
            })
            .collect()
    }

    fn values(&self) -> impl Iterator<Item = &str> {
        self.choices(MODEL_CONFIG)
            .filter_map(|option| option["value"].as_str())
    }

    fn choices(&self, id: &str) -> impl Iterator<Item = &Value> {
        select(&self.advertised, id)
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
}

fn explicit(model: Option<&str>) -> Option<&str> {
    model.filter(|model| !model.is_empty() && *model != DEFAULT_MODEL)
}

fn select<'a>(options: &'a [Value], id: &str) -> Option<&'a Value> {
    options
        .iter()
        .find(|option| option["id"] == id)
        .filter(|option| option["type"] == "select")
}

fn current<'a>(options: &'a [Value], id: &str) -> Option<&'a str> {
    select(options, id)?["currentValue"].as_str()
}

fn config_write(session: &str, id: &str, value: &str) -> Value {
    json!({"sessionId": session, "configId": id, "value": value})
}

pub fn effort_suffix(model: &str) -> Option<&str> {
    let (_, level) = model.rsplit_once('-')?;
    matches!(level, "low" | "medium" | "high" | "xhigh" | "max").then_some(level)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedModel {
    pub id: String,
    pub name: Option<String>,
    pub effort: Option<String>,
}

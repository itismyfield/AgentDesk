use serde_json::{Value, json};

const MODEL_CONFIG: &str = "model";
const DEFAULT_MODEL: &str = "antigravity-default";
pub(super) const EFFORT_CONFIG: &str = "thought_level";

pub type Settings = (Option<String>, Option<String>);

#[derive(Default)]
pub struct ModelOptions {
    advertised: Vec<Value>,
    opened: Vec<Value>,
    listed: Vec<(String, String)>,
}

impl ModelOptions {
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
        if self.current() == Some(model) {
            return Ok(None);
        }
        Ok(Some(config_write(session, MODEL_CONFIG, model)))
    }

    pub(super) fn setting(
        &self,
        session: &str,
        config: &str,
        wanted: Option<&str>,
    ) -> Option<Value> {
        let value = wanted.or_else(|| current(&self.opened, config))?;
        if !self.choices(config).any(|o| o["value"] == value) {
            tracing::debug!(
                config,
                value,
                model = self.current(),
                "session does not offer the setting"
            );
            return None;
        }
        (current(&self.advertised, config) != Some(value))
            .then(|| config_write(session, config, value))
    }

    pub(super) fn applied(&self, model: &str) -> bool {
        self.current()
            .is_some_and(|current| current == model || self.resolve(model) == Some(current))
    }

    pub(super) fn runs(&self, config: &str, value: &Value) -> bool {
        current(&self.advertised, config).is_some_and(|current| value == current)
    }

    pub(super) fn has_mode(&self, mode: &str) -> bool {
        self.advertised
            .iter()
            .any(|option| option["id"] == "mode" && option["currentValue"] == mode)
    }

    fn current(&self) -> Option<&str> {
        current(&self.advertised, MODEL_CONFIG)
    }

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

    pub(super) fn selected(
        &self,
        dialect: super::dialect::Dialect,
        requested: Option<&str>,
    ) -> Option<SelectedModel> {
        let id = self.current().filter(|s| !s.is_empty())?;
        let config = dialect.effort_config();
        let name = self
            .resolve(id)
            .and_then(|listed| self.choices(MODEL_CONFIG).find(|o| o["value"] == listed))
            .and_then(|o| {
                if dialect == super::dialect::Dialect::Claude && id == "default" {
                    o["description"]
                        .as_str()
                        .and_then(crate::services::turn_summary_line::model_name)
                        .or_else(|| o["name"].as_str())
                } else {
                    o["name"].as_str()
                }
            });
        let reported = current(&self.advertised, config);
        let effort = if config == EFFORT_CONFIG {
            reported
                .or_else(|| effort_suffix(id))
                .or_else(|| effort_suffix(requested.filter(|model| self.applied(model))?))
        } else {
            reported.filter(|level| self.choices(config).any(|o| o["value"] == *level))
        };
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

    pub fn screen(&self, model: Option<&str>, effort: Option<&str>) -> Settings {
        if explicit(model).or(effort).is_none() {
            return Settings::default();
        }
        let family = match explicit(model) {
            Some(model) => self.resolve(model),
            None => current(&self.opened, MODEL_CONFIG),
        };
        let level = requested_effort(model, effort);
        let level = level.or_else(|| current(&self.opened, EFFORT_CONFIG));
        let paired = family
            .zip(level)
            .map(|(family, level)| format!("{family}-{level}"));
        let listed = |id: &str| self.listed.iter().any(|(known, _)| known == id);
        let id = paired.filter(|id| listed(id));
        let id = id.or_else(|| Some(explicit(model).filter(|id| listed(id))?.to_owned()));
        let effort = id.as_deref().and_then(effort_suffix).map(str::to_owned);
        (id, effort)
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

pub(super) fn requested_effort<'a>(
    model: Option<&'a str>,
    effort: Option<&'a str>,
) -> Option<&'a str> {
    effort.or_else(|| effort_suffix(explicit(model)?))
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

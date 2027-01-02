use super::surface::{OPENUI, Surface, SurfaceError, check_flags, components, fields, text};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

#[derive(Debug)]
pub enum Control {
    Button {
        action: Value,
    },
    Copy {
        text: String,
    },
    Modal {
        form: ModalForm,
        close: bool,
        selections: Map<String, Value>,
        ready: bool,
    },
    ChoicePicker {
        path: String,
    },
}

#[derive(Debug)]
pub struct ModalForm {
    pub title: String,
    pub fields: Vec<ModalField>,
}

#[derive(Debug)]
pub struct ModalField {
    pub id: String,
    pub label: String,
    pub required: bool,
    pub multiline: bool,
    pub number: bool,
    pub value: Option<String>,
}

#[derive(Debug)]
pub(crate) enum Face {
    Button {
        label: String,
        style: ButtonStyle,
        disabled: bool,
    },
    Picker {
        options: Vec<Choice>,
        maximum: Option<usize>,
        label: Option<String>,
    },
}

#[derive(Debug, Copy, Clone)]
pub(crate) enum ButtonStyle {
    Primary,
    Secondary,
    Success,
    Danger,
}

#[derive(Debug)]
pub(crate) struct Choice {
    pub(crate) value: String,
    pub(crate) label: String,
    pub(crate) selected: bool,
    pub(crate) description: Option<String>,
}

impl Control {
    pub fn button_action_at(&self, timestamp: DateTime<Utc>) -> Option<Value> {
        let Self::Button { action } = self else {
            return None;
        };
        let mut action = action.clone();
        action["action"]["timestamp"] = Value::String(timestamp.to_rfc3339());
        Some(action)
    }
}

pub(super) fn parse<'a>(
    surface: &Surface,
    node: &Value,
    take: &mut dyn FnMut(&str) -> Result<&'a Value, SurfaceError>,
    strict: bool,
) -> Result<(Face, Control), SurfaceError> {
    check_flags(node)?;
    let cap = |limit| if strict { limit } else { usize::MAX };
    Ok(match node["component"].as_str() {
        Some("Modal") if surface.catalog == OPENUI => {
            let title = limited(&node["title"], cap(45))?;
            let label = limited(&node["label"], cap(80))?;
            let inputs = components(&node["fields"])?;
            if inputs.is_empty() || (strict && inputs.len() > 5) {
                return Err(SurfaceError("expected 1–5 modal fields"));
            }
            let fields = modal_fields(surface, inputs, strict)?;
            let mut selections = Map::new();
            let mut ready = true;
            for selection in node["selections"].as_array().into_iter().flatten() {
                let chosen = components(surface.resolve(&selection["value"])?)?;
                ready &= !chosen.is_empty() || selection["required"] != true;
                let value = if selection["multiple"] == true {
                    json!(chosen)
                } else {
                    json!(chosen.first())
                };
                selections.insert(text(&selection["id"])?.to_owned(), value);
            }
            let close = node["oneShot"]
                .as_bool()
                .or(surface.one_shot)
                .unwrap_or(false);
            (
                Face::Button {
                    label: label.to_owned(),
                    style: ButtonStyle::Primary,
                    disabled: !ready,
                },
                Control::Modal {
                    form: ModalForm {
                        title: title.to_owned(),
                        fields,
                    },
                    close,
                    selections,
                    ready,
                },
            )
        }
        Some("ChoicePicker") => picker(surface, node, strict)?,
        Some("Select") if surface.catalog == OPENUI => picker(surface, node, strict)?,
        Some("CopyButton") if surface.catalog == OPENUI => {
            let data = fields(
                node,
                &["id", "component", "label", "text"],
                &["variant", "style"],
            )?;
            let style = button_style(surface, data)?;
            let label = limited(surface.resolve(&data["label"])?, cap(80))?;
            let value = text(surface.resolve(&data["text"])?)?;
            (
                Face::Button {
                    label: label.to_owned(),
                    style,
                    disabled: false,
                },
                Control::Copy {
                    text: value.to_owned(),
                },
            )
        }
        Some("Button") => {
            let data = fields(
                node,
                &["id", "component", "action", "child"],
                if surface.catalog == OPENUI {
                    &["variant", "style", "oneShot"]
                } else if surface.publication {
                    &["variant", "oneShot"]
                } else {
                    &["variant"]
                },
            )?;
            let style = button_style(surface, data)?;
            let label = label(surface, take(text(&data["child"])?)?, cap(80))?;
            (
                Face::Button {
                    label: label.to_owned(),
                    style,
                    disabled: false,
                },
                Control::Button {
                    action: action(surface, node)?,
                },
            )
        }
        _ => return Err(SurfaceError("expected a button or choice picker")),
    })
}

fn button_style(surface: &Surface, data: &Map<String, Value>) -> Result<ButtonStyle, SurfaceError> {
    if data.contains_key("style") && data.contains_key("variant") {
        return Err(SurfaceError("provide only one button style"));
    }
    Ok(match data.get("variant").or_else(|| data.get("style")) {
        None => ButtonStyle::Secondary,
        Some(v) if v == "default" || (surface.catalog == OPENUI && v == "secondary") => {
            ButtonStyle::Secondary
        }
        Some(v) if v == "primary" => ButtonStyle::Primary,
        Some(v) if surface.catalog == OPENUI && v == "success" => ButtonStyle::Success,
        Some(v) if surface.catalog == OPENUI && v == "danger" => ButtonStyle::Danger,
        _ => return Err(SurfaceError("unsupported component variant")),
    })
}

pub(super) fn label<'a>(
    surface: &'a Surface,
    node: &'a Value,
    limit: usize,
) -> Result<&'a str, SurfaceError> {
    fields(node, &["id", "component", "text"], &[])?;
    if node["component"] != "Text" {
        return Err(SurfaceError("expected a Text component"));
    }
    limited(surface.resolve(&node["text"])?, limit)
}

fn picker(surface: &Surface, node: &Value, strict: bool) -> Result<(Face, Control), SurfaceError> {
    let node = fields(
        node,
        &["id", "component", "options", "value"],
        if surface.publication {
            &["variant", "label", "submitOnSelect", "oneShot"]
        } else {
            &["variant", "label"]
        },
    )?;
    let cap = |limit| if strict { limit } else { usize::MAX };
    let multi = variant(
        node.get("variant"),
        "mutuallyExclusive",
        "multipleSelection",
    )?;
    let options = node["options"]
        .as_array()
        .filter(|options| !options.is_empty() && (!strict || options.len() <= 25))
        .ok_or(SurfaceError("expected 1–25 picker options"))?;
    let maximum = if multi { options.len() } else { 1 };
    let path = text(&fields(&node["value"], &["@path"], &[])?["@path"])?;
    let selected = surface
        .resolve(&node["value"])?
        .as_array()
        .filter(|values| values.len() <= maximum)
        .ok_or(SurfaceError("invalid bound selection"))?;
    let mut values = HashSet::new();
    let mut rendered = Vec::with_capacity(options.len());
    for option in options {
        fields(
            option,
            &["value", "label"],
            if surface.catalog == OPENUI {
                &["description"]
            } else {
                &[]
            },
        )?;
        let value = limited(&option["value"], cap(100))?;
        let label = limited(surface.resolve(&option["label"])?, cap(100))?;
        if !values.insert(value) {
            return Err(SurfaceError("duplicate picker option"));
        }
        let description = if let Some(raw) = option.get("description") {
            let description = limited(surface.resolve(raw)?, cap(100))?;
            if description
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            {
                return Err(SurfaceError("expected a single-line option description"));
            }
            Some(description.to_owned())
        } else {
            None
        };
        rendered.push(Choice {
            value: value.to_owned(),
            label: label.to_owned(),
            selected: selected.iter().any(|v| v == value),
            description,
        });
    }
    if !selected
        .iter()
        .all(|value| value.as_str().is_some_and(|value| values.remove(value)))
    {
        return Err(SurfaceError("invalid bound selection"));
    }
    let label = node
        .get("label")
        .map(|label| limited(surface.resolve(label)?, cap(150)).map(str::to_owned))
        .transpose()?;
    Ok((
        Face::Picker {
            options: rendered,
            maximum: multi.then_some(maximum),
            label,
        },
        Control::ChoicePicker {
            path: path.to_owned(),
        },
    ))
}

fn modal_fields(
    surface: &Surface,
    inputs: &[Value],
    strict: bool,
) -> Result<Vec<ModalField>, SurfaceError> {
    let cap = |limit| if strict { limit } else { usize::MAX };
    let mut ids = HashSet::new();
    let mut fields = Vec::new();
    for field in inputs {
        let id = limited(&field["id"], cap(100))?;
        let label = limited(surface.resolve(&field["label"])?, cap(45))?;
        if !ids.insert(id) {
            return Err(SurfaceError("duplicate modal field"));
        }
        let required = field
            .get("required")
            .map_or(Some(true), Value::as_bool)
            .ok_or(SurfaceError("invalid modal required flag"))?;
        let number = match field.get("type").map_or(Some("text"), Value::as_str) {
            Some("text") => false,
            Some("number") => true,
            _ => return Err(SurfaceError("invalid modal field type")),
        };
        let multiline = field
            .get("multiline")
            .map_or(Some(false), Value::as_bool)
            .ok_or(SurfaceError("invalid modal multiline flag"))?;
        if number && multiline {
            return Err(SurfaceError("numeric modal input must be single-line"));
        }
        let value = if let Some(value) = field.get("value") {
            let value = match surface.resolve(value)? {
                Value::Number(n) if number => n
                    .as_i64()
                    .map(|n| n.to_string())
                    .or_else(|| n.as_u64().map(|n| n.to_string()))
                    .or_else(|| n.as_f64().map(|n| n.to_string()))
                    .ok_or(SurfaceError("invalid modal number initial value"))?,
                Value::String(s) if !number => s.clone(),
                _ => return Err(SurfaceError("invalid modal initial value")),
            };
            if value.encode_utf16().count() > 4000 {
                return Err(SurfaceError("modal initial value too long"));
            }
            Some(value)
        } else {
            None
        };
        fields.push(ModalField {
            id: id.to_owned(),
            label: label.to_owned(),
            required,
            multiline,
            number,
            value,
        });
    }
    Ok(fields)
}

fn action(surface: &Surface, node: &Value) -> Result<Value, SurfaceError> {
    let event = &fields(&node["action"], &["event"], &[])?["event"];
    let event = fields(event, &["name"], &["context", "userMessage"])?;
    let mut context = Map::new();
    if let Some(value) = event.get("context") {
        for (key, value) in value
            .as_object()
            .ok_or(SurfaceError("expected an action context object"))?
        {
            if value.is_null() {
                return Err(SurfaceError("literal action context value cannot be null"));
            }
            context.insert(key.clone(), surface.resolve(value)?.clone());
        }
    } else if surface.publication
        && surface
            .nodes
            .iter()
            .any(|node| matches!(node["component"].as_str(), Some("ChoicePicker" | "Select")))
    {
        context = surface.model.as_object().cloned().unwrap_or_default();
    }
    let mut action = json!({"surfaceId": surface.id, "sourceComponentId": node["id"], "name": text(&event["name"])?, "context": context});
    if let Some(message) = event.get("userMessage") {
        action["userMessage"] = json!(text(surface.resolve(message)?)?);
    }
    Ok(json!({"version": "1.0", "action": action}))
}

fn variant(value: Option<&Value>, default: &str, alternative: &str) -> Result<bool, SurfaceError> {
    match value {
        None => Ok(false),
        Some(value) if value == default => Ok(false),
        Some(value) if value == alternative => Ok(true),
        _ => Err(SurfaceError("unsupported component variant")),
    }
}

pub(super) fn plain_value(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Bool(v) => Some(v.to_string()),
        Value::Number(v) => Some(v.to_string()),
        Value::String(v) => (!v.is_empty()).then(|| v.clone()),
        Value::Array(items) => {
            let parts: Vec<_> = items.iter().filter_map(plain_value).collect();
            (!parts.is_empty()).then(|| parts.join(", "))
        }
        Value::Object(map) => {
            let parts: Vec<_> = map
                .iter()
                .filter_map(|(k, v)| plain_value(v).map(|v| format!("{k}: {v}")))
                .collect();
            (!parts.is_empty()).then(|| parts.join(", "))
        }
    }
}

pub(super) fn limited(value: &Value, limit: usize) -> Result<&str, SurfaceError> {
    let value = text(value)?;
    if value.encode_utf16().count() > limit {
        return Err(SurfaceError("text exceeds the Discord component limit"));
    }
    Ok(value)
}

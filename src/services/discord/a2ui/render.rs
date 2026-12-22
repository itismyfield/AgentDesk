use super::{Surface, SurfaceError, component_index, components, fields, text};
use crate::domain::message_split::discord_message_units;
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

const TEXT_LIMIT: usize = 4000;
const COMPONENT_LIMIT: usize = 40;

static IMAGE_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\A(?:attachment://[A-Za-z0-9_-][A-Za-z0-9_.-]*|",
        r"https://[A-Za-z0-9]+(?:(?:-+|\.)[A-Za-z0-9]+)*",
        r"(?:[/?#](?:[A-Za-z0-9._~!$&'()*+,;=:@/?#-]|%[0-9A-Fa-f]{2})*)?)\z",
    ))
    .expect("valid image URL pattern")
});

#[derive(Debug, Serialize)]
pub struct DiscordMessage {
    flags: u16,
    allowed_mentions: Value,
    pub(super) components: [Value; 1],
}

impl DiscordMessage {
    pub fn container(components: Vec<Value>, allowed_mentions: Value) -> Self {
        Self {
            flags: 1 << 15,
            allowed_mentions,
            components: [json!({"type": 17, "components": components})],
        }
    }
}

#[derive(Debug)]
pub struct RenderedSurface {
    pub message: DiscordMessage,
    pub controls: HashMap<String, Control>,
}

#[derive(Debug)]
pub enum Control {
    Button { action: Value },
    ChoicePicker { path: String },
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

enum Part {
    Display(Value),
    Row(Vec<RowControl>),
    Section(String, RowControl),
}

struct RowControl {
    id: String,
    payload: Value,
    control: Control,
}

pub(super) fn validate(surface: &Surface) -> Result<(), SurfaceError> {
    parts(surface, true).map(|_| ())
}

pub(super) fn message(
    surface: &Surface,
    mut custom_id: impl FnMut(&str) -> String,
    strict: bool,
) -> Result<RenderedSurface, SurfaceError> {
    let mut components = Vec::new();
    let mut controls = HashMap::new();
    let mut mount = |RowControl {
                         id,
                         mut payload,
                         control,
                     }: RowControl| {
        let id = custom_id(&id);
        if id.is_empty() || discord_message_units(&id) > 100 {
            return Err(SurfaceError("custom ID must have 1–100 UTF-16 units"));
        }
        payload["custom_id"] = json!(id);
        if controls.insert(id, control).is_some() {
            return Err(SurfaceError("duplicate custom ID"));
        }
        Ok(payload)
    };
    for part in parts(surface, strict)? {
        components.push(match part {
            Part::Display(payload) => payload,
            Part::Row(row) => {
                let children = row
                    .into_iter()
                    .map(&mut mount)
                    .collect::<Result<Vec<_>, _>>()?;
                json!({"type":1,"components":children})
            }
            Part::Section(content, button) => {
                let accessory = mount(button)?;
                json!({"type":9,"components":[{"type":10,"content":content}],"accessory":accessory})
            }
        });
    }
    let mut message = DiscordMessage::container(components, json!({"parse":[]}));
    if let Some(root) = surface
        .nodes
        .iter()
        .find(|n| n["id"] == "root" && n["component"] == "Card")
        && let Some(accent) = root.get("accent_color")
    {
        if !accent.as_u64().is_some_and(|v| v <= 0xffffff) {
            return Err(SurfaceError("invalid accent color"));
        }
        message.components[0]["accent_color"] = accent.clone();
    }
    Ok(RenderedSurface { message, controls })
}

fn parts(surface: &Surface, strict: bool) -> Result<Vec<Part>, SurfaceError> {
    if !surface.model.is_object() {
        return Err(SurfaceError("data model must be an object"));
    }
    let index = component_index(&surface.nodes)?;
    let mut seen = HashSet::new();
    let mut take = |id: &str| {
        let (&key, &position) = index
            .get_key_value(id)
            .ok_or(SurfaceError("missing component"))?;
        if !seen.insert(key) {
            return Err(SurfaceError("repeated component"));
        }
        Ok(&surface.nodes[position])
    };
    let mut pending = vec!["root"];
    let mut parts = Vec::new();
    let open = surface.catalog == super::OPENUI;
    while let Some(id) = pending.pop() {
        let node = take(id)?;
        let part = match node["component"].as_str() {
            Some("Card") if open => {
                if id != "root" {
                    parts.push(Part::Display(json!({"type":14})));
                }
                if let Some(title) = node.get("title") {
                    parts.push(display(format!("### {}", text(surface.resolve(title)?)?))?);
                }
                for child in components(&node["children"])?.iter().rev() {
                    pending.push(text(child)?);
                }
                continue;
            }
            Some("List") if open => {
                let mut lines = Vec::new();
                for item in components(&node["items"])? {
                    let line = text(surface.resolve(item.get("text").unwrap_or(item))?)?;
                    if let Some(action) = item.get("action") {
                        if !lines.is_empty() {
                            parts.push(display(lines.join("\n"))?);
                            lines.clear();
                        }
                        let button = control(surface, take(text(action)?)?, &mut take, strict)?;
                        if !matches!(button.control, Control::Button { .. }) {
                            return Err(SurfaceError("expected list button"));
                        }
                        parts.push(Part::Section(line.to_owned(), button));
                    } else {
                        lines.push(format!("- {line}"));
                    }
                }
                if !lines.is_empty() {
                    parts.push(display(lines.join("\n"))?);
                }
                continue;
            }
            Some("Column") => {
                fields(node, &["id", "component", "children"], &[])?;
                for child in components(&node["children"])?.iter().rev() {
                    pending.push(text(child)?);
                }
                continue;
            }
            Some("Row") => {
                fields(node, &["id", "component", "children"], &[])?;
                let children = components(&node["children"])?;
                if !(1..=5).contains(&children.len()) {
                    return Err(SurfaceError("expected 1–5 controls in a row"));
                }
                let mut row = Vec::with_capacity(children.len());
                for child in children {
                    let node = take(text(child)?)?;
                    row.push(control(surface, node, &mut take, strict)?);
                }
                if row.len() > 1
                    && row
                        .iter()
                        .any(|item| matches!(item.control, Control::ChoicePicker { .. }))
                {
                    return Err(SurfaceError("a picker must occupy its own row"));
                }
                Part::Row(row)
            }
            Some("Divider") => {
                fields(node, &["id", "component"], &["axis"])?;
                if node.get("axis").is_some_and(|axis| axis != "horizontal") {
                    return Err(SurfaceError("only horizontal dividers are supported"));
                }
                Part::Display(json!({"type": 14}))
            }
            Some("Text") => {
                let content = label(surface, node, if strict { TEXT_LIMIT } else { usize::MAX })?;
                Part::Display(json!({"type": 10, "content": content}))
            }
            Some("Image") => Part::Display(image(surface, node)?),
            Some("Button" | "ChoicePicker") => {
                Part::Row(vec![control(surface, node, &mut take, strict)?])
            }
            Some("Select") if open => Part::Row(vec![control(surface, node, &mut take, strict)?]),
            _ if open => {
                parts.push(display(super::openui::display(surface, node)?)?);
                if node["component"] == "Header" && node["separator"] == true {
                    parts.push(Part::Display(json!({"type":14})));
                }
                continue;
            }
            _ => return Err(SurfaceError("unsupported component")),
        };
        parts.push(part);
    }
    let mut count = 1;
    let mut characters = 0;
    for part in &parts {
        count += 1;
        match part {
            Part::Display(payload) => {
                characters += discord_message_units(payload["content"].as_str().unwrap_or(""))
            }
            Part::Row(row) => count += row.len(),
            Part::Section(line, _) => {
                count += 2;
                characters += discord_message_units(line);
            }
        }
    }
    if strict && (count > COMPONENT_LIMIT || characters > TEXT_LIMIT) {
        return Err(SurfaceError("oversized Discord message"));
    }
    if parts.is_empty() {
        return Err(SurfaceError("empty Discord message"));
    }
    Ok(parts)
}

fn display(content: String) -> Result<Part, SurfaceError> {
    if content.is_empty() {
        return Err(SurfaceError("empty display"));
    }
    Ok(Part::Display(json!({"type":10,"content":content})))
}

fn control<'a>(
    surface: &Surface,
    node: &Value,
    take: &mut impl FnMut(&str) -> Result<&'a Value, SurfaceError>,
    strict: bool,
) -> Result<RowControl, SurfaceError> {
    if ["oneShot", "submitOnSelect"]
        .iter()
        .any(|key| node.get(*key).is_some_and(|v| !v.is_boolean()))
    {
        return Err(SurfaceError("invalid control flag"));
    }
    let (payload, control) = match node["component"].as_str() {
        Some("ChoicePicker") => picker(surface, node, strict)?,
        Some("Select") if surface.catalog == super::OPENUI => picker(surface, node, strict)?,
        Some("Button") => {
            let data = fields(
                node,
                &["id", "component", "action", "child"],
                if surface.publication {
                    &["variant", "oneShot"]
                } else {
                    &["variant"]
                },
            )?;
            let style = if variant(data.get("variant"), "default", "primary")? {
                1
            } else {
                2
            };
            let label = label(surface, take(text(&data["child"])?)?, 80)?;
            (
                json!({"type": 2, "style": style, "label": label}),
                Control::Button {
                    action: action(surface, node)?,
                },
            )
        }
        _ => return Err(SurfaceError("expected a button or choice picker")),
    };
    Ok(RowControl {
        id: text(&node["id"])?.to_owned(),
        payload,
        control,
    })
}

fn label<'a>(surface: &'a Surface, node: &'a Value, limit: usize) -> Result<&'a str, SurfaceError> {
    fields(node, &["id", "component", "text"], &[])?;
    if node["component"] != "Text" {
        return Err(SurfaceError("expected a Text component"));
    }
    limited(surface.resolve(&node["text"])?, limit)
}

fn image(surface: &Surface, node: &Value) -> Result<Value, SurfaceError> {
    let data = fields(node, &["id", "component", "url"], &["description"])?;
    let url = text(surface.resolve(&data["url"])?)?;
    if !IMAGE_URL.is_match(url) {
        return Err(SurfaceError(
            "expected an HTTPS image URL or attachment filename",
        ));
    }
    let mut item = json!({"media": {"url": url}});
    if let Some(description) = data.get("description") {
        item["description"] = json!(limited(surface.resolve(description)?, 1024)?);
    }
    Ok(json!({"type": 12, "items": [item]}))
}

fn picker(surface: &Surface, node: &Value, strict: bool) -> Result<(Value, Control), SurfaceError> {
    let node = fields(
        node,
        &["id", "component", "options", "value"],
        if surface.publication {
            &["variant", "label", "submitOnSelect", "oneShot"]
        } else {
            &["variant", "label"]
        },
    )?;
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
        fields(option, &["value", "label"], &[])?;
        let value = limited(&option["value"], 100)?;
        let label = limited(surface.resolve(&option["label"])?, 100)?;
        if !values.insert(value) {
            return Err(SurfaceError("duplicate picker option"));
        }
        rendered.push(
            json!({"value": value, "label": label, "default": selected.iter().any(|v| v == value)}),
        );
    }
    if !selected
        .iter()
        .all(|value| value.as_str().is_some_and(|value| values.remove(value)))
    {
        return Err(SurfaceError("invalid bound selection"));
    }
    let mut payload = json!({"type": 3, "options": rendered});
    if multi {
        payload["max_values"] = json!(maximum);
    }
    if let Some(label) = node.get("label") {
        payload["placeholder"] = json!(limited(surface.resolve(label)?, 150)?);
    }
    Ok((
        payload,
        Control::ChoicePicker {
            path: path.to_owned(),
        },
    ))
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

fn limited(value: &Value, limit: usize) -> Result<&str, SurfaceError> {
    let value = text(value)?;
    if discord_message_units(value) > limit {
        return Err(SurfaceError("text exceeds the Discord component limit"));
    }
    Ok(value)
}

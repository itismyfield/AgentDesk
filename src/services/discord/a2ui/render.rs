use super::{Surface, SurfaceError, component_index, components, fields, text};
use crate::domain::message_split::byte_index_at_discord_message_units as unit_end;
use crate::domain::message_split::{UnicodeWidthStr, discord_message_units};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

pub const OPENUI: &str = "https://openui.com/catalogs/channels";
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
    flags: u64,
    allowed_mentions: Value,
    pub(super) components: Vec<Value>,
}

impl DiscordMessage {
    fn new(components: Vec<Value>, allowed_mentions: Value) -> Self {
        Self {
            flags: (1 << 15) | crate::services::discord::http::NO_LINK_PREVIEWS.bits(),
            allowed_mentions,
            components,
        }
    }

    pub fn container(components: Vec<Value>, allowed_mentions: Value) -> Self {
        Self::new(
            vec![json!({"type": 17, "components": components})],
            allowed_mentions,
        )
    }

    pub fn accent(mut self, color: u32) -> Self {
        self.components[0]["accent_color"] = json!(color);
        self
    }
}

#[derive(Debug)]
pub struct RenderedSurface {
    pub message: DiscordMessage,
    pub charts: Vec<super::chart::Chart>,
    pub controls: HashMap<String, Control>,
}

#[derive(Debug)]
pub enum Control {
    Button {
        action: Value,
    },
    Modal {
        data: Value,
        close: bool,
        numbers: Vec<String>,
        selections: Map<String, Value>,
        ready: bool,
    },
    ChoicePicker {
        path: String,
    },
}

#[derive(Clone, Copy)]
pub enum Phase<'a> {
    Live,
    Disabled,
    Refused(&'a str),
    Pressed(&'a str, usize),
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

pub(super) fn validate(surface: &Surface) -> Result<(), SurfaceError> {
    message(surface, |_, i| i.to_string(), true, Phase::Live).map(drop)
}

pub(super) fn message<'a>(
    surface: &'a Surface,
    mut custom_id: impl FnMut(&'a Value, usize) -> String,
    strict: bool,
    phase: Phase<'_>,
) -> Result<RenderedSurface, SurfaceError> {
    if !surface.model.is_object() {
        return Err(SurfaceError("data model must be an object"));
    }
    let mut index = component_index(&surface.nodes)?;
    let mut take = |id: &str| {
        index
            .remove(id)
            .map(|pos| &surface.nodes[pos])
            .ok_or(SurfaceError("missing or repeated component"))
    };
    let open = surface.catalog == OPENUI;
    let mut controls = HashMap::new();
    let mut paths = Vec::new();
    let mut choices = Vec::new();
    let mut button = String::new();
    let mut mount =
        |node: &'a Value, take: &mut dyn FnMut(&str) -> Result<&'a Value, SurfaceError>| {
            if open && node["component"] == "LinkButton" {
                fields(node, &["id", "component", "url", "label"], &[])?;
                let url = limited(surface.resolve(&node["url"])?, 512)?;
                let label = limited(surface.resolve(&node["label"])?, 80)?;
                let valid = url
                    .strip_prefix("https://")
                    .is_some_and(|s| !s.starts_with('/'))
                    && !url
                        .chars()
                        .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
                    && reqwest::Url::parse(url).is_ok_and(|u| {
                        u.has_host() && u.username().is_empty() && u.password().is_none()
                    });
                if !valid {
                    return Err(SurfaceError(
                        "expected an HTTPS link URL without credentials",
                    ));
                }
                return Ok(json!({"type":2,"style":5,"url":url,"label":label}));
            }
            let pressed = matches!(phase, Phase::Pressed(_, index) if index == controls.len());
            let (mut payload, control) =
                control(surface, node, take, strict, pressed.then_some(&mut paths))?;
            let id = custom_id(node, controls.len());
            if id.is_empty() || discord_message_units(&id) > 100 || controls.contains_key(&id) {
                return Err(SurfaceError("invalid or duplicate custom ID"));
            }
            payload["custom_id"] = json!(id);
            if matches!(phase, Phase::Disabled | Phase::Pressed(..)) {
                payload["disabled"] = json!(true);
            }
            if let Phase::Pressed(word, _) = phase {
                if let Control::ChoicePicker { path } = &control {
                    if pressed {
                        paths.push(text(&node["value"]["@path"])?);
                    }
                    let options = components(&payload["options"])?;
                    for (i, value) in components(surface.resolve(&node["value"])?)?
                        .iter()
                        .enumerate()
                    {
                        if let Some(option) = options.iter().find(|o| o["value"] == *value) {
                            choices
                                .push((format!("{path}/{i}"), text(&option["label"])?.to_owned()));
                        }
                    }
                } else if pressed {
                    button = text(&payload["label"])?.to_owned();
                    payload["label"] = json!(word);
                }
            }
            controls.insert(id, control);
            Ok(payload)
        };
    let mut characters = 0;
    let mut display = |content: &str| {
        characters += discord_message_units(content);
        json!({"type":10,"content":content})
    };
    let mut charts = Vec::new();
    let mut accent = None;
    let mut pending = vec!["root"];
    let mut parts = Vec::new();
    while let Some(id) = pending.pop() {
        let node = take(id)?;
        let part = match node["component"].as_str() {
            Some("Card" | "Column") if open || node["component"] == "Column" => {
                if node["component"] == "Column" {
                    fields(node, &["id", "component", "children"], &[])?;
                } else {
                    if id == "root" {
                        accent = node.get("accentColor").or_else(|| node.get("accent_color"));
                    } else {
                        parts.push(json!({"type":14}));
                    }
                    if let Some(title) = node.get("title") {
                        parts.push(display(&format!("### {}", text(surface.resolve(title)?)?)));
                    }
                }
                for child in components(&node["children"])?.iter().rev() {
                    pending.push(text(child)?);
                }
                continue;
            }
            Some("List") if open => {
                let mut lines = Vec::new();
                let ordered = node
                    .get("ordered")
                    .map_or(Some(false), Value::as_bool)
                    .ok_or(SurfaceError("expected a boolean ordered flag"))?;
                for (i, item) in components(&node["items"])?.iter().enumerate() {
                    let content = text(surface.resolve(item.get("text").unwrap_or(item))?)?;
                    let line = if ordered {
                        format!("{}. {content}", i + 1)
                    } else if item.get("action").is_some() {
                        content.to_owned()
                    } else {
                        format!("- {content}")
                    };
                    if let Some(action) = item.get("action") {
                        if !lines.is_empty() {
                            parts.push(display(&lines.join("\n")));
                            lines.clear();
                        }
                        let node = take(text(action)?)?;
                        let start = parts.len();
                        if !menus(node, &mut parts, &mut take, &mut mount)? {
                            parts.insert(start, display(&line));
                            continue;
                        }
                        let button = mount(node, &mut take)?;
                        if button["type"] != 2 {
                            return Err(SurfaceError("expected list button"));
                        }
                        parts.push(
                            json!({"type":9,"components":[display(&line)],"accessory":button}),
                        );
                    } else {
                        lines.push(line);
                    }
                }
                if !lines.is_empty() {
                    parts.push(display(&lines.join("\n")));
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
                    if menus(node, &mut parts, &mut take, &mut mount)? {
                        row.push(mount(node, &mut take)?);
                    }
                }
                if row.is_empty() {
                    continue;
                }
                if row.len() > 1 && row.iter().any(|item| item["type"] == 3) {
                    return Err(SurfaceError("a picker must occupy its own row"));
                }
                json!({"type":1,"components":row})
            }
            Some("Divider") => {
                fields(node, &["id", "component"], &["axis"])?;
                if node.get("axis").is_some_and(|axis| axis != "horizontal") {
                    return Err(SurfaceError("only horizontal dividers are supported"));
                }
                json!({"type": 14})
            }
            Some("Text") => display(label(surface, node, usize::MAX)?),
            Some("Image") => image(surface, node)?,
            Some("Section") if open => {
                fields(node, &["id", "component", "text", "image"], &[])?;
                let content = limited(surface.resolve(&node["text"])?, TEXT_LIMIT)?;
                let url = text(surface.resolve(&node["image"])?)?;
                if !IMAGE_URL.is_match(url) {
                    return Err(SurfaceError("invalid thumbnail URL"));
                }
                json!({"type":9,"components":[display(content)],"accessory":{"type":11,"media":{"url":url}}})
            }
            Some("Chart") if open => {
                let chart = super::chart::Chart::parse(node).map_err(SurfaceError)?;
                parts.push(display(&chart.caption()));
                if !strict {
                    continue;
                }
                if charts.len() >= 10 {
                    return Err(SurfaceError("too many attachments"));
                }
                let url = format!("attachment://chart-{}.png", charts.len());
                charts.push(chart);
                json!({"type":12,"items":[{"media":{"url":url}}]})
            }
            Some("Button" | "ChoicePicker" | "Select" | "Modal") => {
                if !menus(node, &mut parts, &mut take, &mut mount)? {
                    continue;
                }
                json!({"type":1,"components":[mount(node,&mut take)?]})
            }
            _ if open => {
                let content = openui_text(surface, node)?;
                if content.is_empty() {
                    return Err(SurfaceError("empty display"));
                }
                parts.push(display(&content));
                if node["component"] == "Header" && node["separator"] == true {
                    parts.push(json!({"type":14}));
                }
                continue;
            }
            _ => return Err(SurfaceError("unsupported component")),
        };
        parts.push(part);
    }
    let count = parts.iter().fold(1, |n, p| {
        n + 1
            + p["components"].as_array().map_or(0, Vec::len)
            + usize::from(p.get("accessory").is_some())
    });
    if strict && (count > COMPONENT_LIMIT || characters > TEXT_LIMIT) {
        return Err(SurfaceError("oversized Discord message"));
    }
    if parts.is_empty() {
        return Err(SurfaceError("empty Discord message"));
    }
    let line = match phase {
        Phase::Pressed(word, _) => {
            let labels = choices
                .into_iter()
                .filter_map(|(choice, name)| {
                    paths
                        .iter()
                        .any(|path| {
                            *path == "/"
                                || choice == *path
                                || choice
                                    .strip_prefix(*path)
                                    .is_some_and(|tail| tail.starts_with('/'))
                        })
                        .then_some(name)
                })
                .collect::<Vec<_>>();
            let sent = if labels.is_empty() {
                button
            } else {
                labels.join(", ")
            };
            format!("{word} · {}", sent.replace(['\r', '\n'], " "))
        }
        Phase::Refused(reason) => reason.to_owned(),
        _ => String::new(),
    };
    let mentions = json!({"parse":[]});
    let flatten = !line.is_empty() && append_receipt(&mut parts, count, line);
    let mut message = if flatten {
        DiscordMessage::new(parts, mentions)
    } else {
        DiscordMessage::container(parts, mentions)
    };
    if let Some(color) = accent {
        if !color.as_u64().is_some_and(|v| v <= 0xffffff) {
            return Err(SurfaceError("invalid accent color"));
        }
        if !flatten {
            message.components[0]["accent_color"] = color.clone();
        }
    }
    Ok(RenderedSurface {
        message,
        controls,
        charts,
    })
}

fn append_receipt(parts: &mut Vec<Value>, count: usize, mut line: String) -> bool {
    let mut displays: Vec<_> = parts
        .iter_mut()
        .filter_map(|part| match part["type"].as_u64() {
            Some(10) => part.get_mut("content"),
            Some(9) => part.pointer_mut("/components/0/content"),
            _ => None,
        })
        .collect();
    let merge = count == COMPONENT_LIMIT && !displays.is_empty();
    let budget = TEXT_LIMIT - displays.len() - usize::from(merge);
    line.truncate(unit_end(&line, budget));
    let mut remaining = budget - discord_message_units(&line);
    for display in &mut displays {
        let content = display.as_str().unwrap_or_default();
        let units = discord_message_units(content);
        if units > remaining + 1 {
            let prefix = &content[..unit_end(content, remaining)];
            remaining -= discord_message_units(prefix);
            **display = json!(format!("{prefix}…"));
        } else {
            remaining = remaining + 1 - units;
        }
    }
    if merge {
        let first = displays[0].as_str().unwrap_or_default();
        *displays[0] = json!(format!("{line}\n{first}"));
        false
    } else {
        parts.push(json!({"type":10,"content":line}));
        count == COMPONENT_LIMIT
    }
}

type Take<'r, 'a> = &'r mut (dyn FnMut(&str) -> Result<&'a Value, SurfaceError> + 'r);

fn menus<'a>(
    node: &'a Value,
    parts: &mut Vec<Value>,
    take: Take<'_, 'a>,
    mount: &mut dyn FnMut(&'a Value, Take<'_, 'a>) -> Result<Value, SurfaceError>,
) -> Result<bool, SurfaceError> {
    if node["component"] != "Modal" || node.get("selections").is_none() {
        return Ok(true);
    }
    for selection in components(&node["selections"])? {
        let menu = mount(take(text(&selection["menu"])?)?, take)?;
        parts.push(json!({"type":1,"components":[menu]}));
    }
    Ok(!components(&node["fields"])?.is_empty())
}

pub(super) fn check_flags(node: &Value) -> Result<(), SurfaceError> {
    if ["oneShot", "submitOnSelect"]
        .iter()
        .any(|key| node.get(*key).is_some_and(|v| !v.is_boolean()))
    {
        return Err(SurfaceError("invalid control flag"));
    }
    Ok(())
}

fn control<'a>(
    surface: &Surface,
    node: &Value,
    take: &mut dyn FnMut(&str) -> Result<&'a Value, SurfaceError>,
    strict: bool,
    mut paths: Option<&mut Vec<&'a str>>,
) -> Result<(Value, Control), SurfaceError> {
    check_flags(node)?;
    Ok(match node["component"].as_str() {
        Some("Modal") if surface.catalog == OPENUI => {
            let title = limited(&node["title"], 45)?;
            let label = limited(&node["label"], 80)?;
            let inputs = components(&node["fields"])?;
            if !(1..=5).contains(&inputs.len()) {
                return Err(SurfaceError("expected 1–5 modal fields"));
            }
            let (rows, numbers) = modal_rows(surface, inputs)?;
            let mut selections = Map::new();
            let mut ready = true;
            for selection in node["selections"].as_array().into_iter().flatten() {
                let chosen = components(surface.resolve(&selection["value"])?)?;
                if let Some(paths) = &mut paths
                    && let Some(path) = selection["value"]["@path"].as_str()
                {
                    paths.push(path);
                }
                ready &= !chosen.is_empty() || selection["required"] != true;
                let value = if selection["multiple"] == true {
                    json!(chosen)
                } else {
                    json!(chosen.first())
                };
                selections.insert(text(&selection["id"])?.to_owned(), value);
            }
            let mut button = json!({"type":2,"style":1,"label":label});
            if !ready {
                button["disabled"] = json!(true);
            }
            let close = node["oneShot"]
                .as_bool()
                .or(surface.one_shot)
                .unwrap_or(false);
            (
                button,
                Control::Modal {
                    data: json!({"title":title,"components":rows}),
                    close,
                    numbers,
                    selections,
                    ready,
                },
            )
        }
        Some("ChoicePicker") => picker(surface, node, strict)?,
        Some("Select") if surface.catalog == OPENUI => picker(surface, node, strict)?,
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
            if data.contains_key("style") && data.contains_key("variant") {
                return Err(SurfaceError("provide only one button style"));
            }
            let style = match data.get("variant").or_else(|| data.get("style")) {
                None => 2,
                Some(v) if v == "default" || (surface.catalog == OPENUI && v == "secondary") => 2,
                Some(v) if v == "primary" => 1,
                Some(v) if surface.catalog == OPENUI && v == "success" => 3,
                Some(v) if surface.catalog == OPENUI && v == "danger" => 4,
                _ => return Err(SurfaceError("unsupported component variant")),
            };
            let label = label(surface, take(text(&data["child"])?)?, 80)?;
            (
                json!({"type": 2, "style": style, "label": label}),
                Control::Button {
                    action: action(surface, node, paths)?,
                },
            )
        }
        _ => return Err(SurfaceError("expected a button or choice picker")),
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
        fields(
            option,
            &["value", "label"],
            if surface.catalog == OPENUI {
                &["description"]
            } else {
                &[]
            },
        )?;
        let value = limited(&option["value"], 100)?;
        let label = limited(surface.resolve(&option["label"])?, 100)?;
        if !values.insert(value) {
            return Err(SurfaceError("duplicate picker option"));
        }
        let mut item =
            json!({"value": value, "label": label, "default": selected.iter().any(|v| v == value)});
        if let Some(raw) = option.get("description") {
            let description = limited(surface.resolve(raw)?, 100)?;
            if description
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            {
                return Err(SurfaceError("expected a single-line option description"));
            }
            item["description"] = json!(description);
        }
        rendered.push(item);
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

fn modal_rows(
    surface: &Surface,
    inputs: &[Value],
) -> Result<(Vec<Value>, Vec<String>), SurfaceError> {
    let mut ids = HashSet::new();
    let mut numbers = Vec::new();
    let mut rows = Vec::new();
    for field in inputs {
        let id = limited(&field["id"], 100)?;
        let label = limited(surface.resolve(&field["label"])?, 45)?;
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
        if number {
            numbers.push(id.to_owned());
        }
        let mut input = json!({"type":4,"custom_id":id,"label":label,"style":if multiline {2}else{1},"required":required});
        if let Some(value) = field.get("value") {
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
            if discord_message_units(&value) > 4000 {
                return Err(SurfaceError("modal initial value too long"));
            }
            input["value"] = json!(value);
        }
        rows.push(json!({"type":1,"components":[input]}));
    }
    Ok((rows, numbers))
}

fn action<'a>(
    surface: &Surface,
    node: &'a Value,
    mut paths: Option<&mut Vec<&'a str>>,
) -> Result<Value, SurfaceError> {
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
            if let Some(paths) = &mut paths
                && let Some(path) = value["@path"].as_str()
            {
                paths.push(path);
            }
            context.insert(key.clone(), surface.resolve(value)?.clone());
        }
    } else if surface.publication
        && surface
            .nodes
            .iter()
            .any(|node| matches!(node["component"].as_str(), Some("ChoicePicker" | "Select")))
    {
        if let Some(paths) = paths {
            paths.push("/");
        }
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

fn limited(value: &Value, limit: usize) -> Result<&str, SurfaceError> {
    let value = text(value)?;
    if discord_message_units(value) > limit {
        return Err(SurfaceError("text exceeds the Discord component limit"));
    }
    Ok(value)
}

fn openui_text(surface: &Surface, node: &Value) -> Result<String, SurfaceError> {
    let resolve = |value| text(surface.resolve(value)?);
    Ok(match node["component"].as_str() {
        Some("Header") => {
            let size = node
                .get("size")
                .map_or(Some(2), Value::as_u64)
                .filter(|n| (1..=3).contains(n))
                .ok_or(SurfaceError("expected a header size of 1–3"))?;
            format!("{} {}", "#".repeat(size as usize), resolve(&node["text"])?)
        }
        Some("Context") => format!("-# {}", resolve(&node["text"])?),
        Some("Fields") => {
            let mut lines = Vec::new();
            for f in components(&node["fields"])? {
                let key = resolve(&f["label"])?;
                let value = resolve(&f["value"])?;
                lines.push(format!("**{key}** {value}"));
            }
            lines.join("\n")
        }
        Some("Table") => table(
            surface.resolve(&node["headers"])?,
            surface.resolve(&node["rows"])?,
        )?,
        _ => return Err(SurfaceError("unsupported component")),
    })
}

pub(super) fn table(headers: &Value, rows: &Value) -> Result<String, SurfaceError> {
    let headers = components(headers)?;
    if headers.is_empty() {
        return Err(SurfaceError("missing table headers"));
    }
    let mut widths = vec![0; headers.len()];
    let mut grid = Vec::new();
    let mut fixed = headers.len() <= 2;
    for row in std::iter::once(Ok(headers)).chain(components(rows)?.iter().map(components)) {
        let row = row?;
        if row.len() != headers.len() {
            return Err(SurfaceError("table row width mismatch"));
        }
        let mut cells = Vec::new();
        for (cell, width) in row.iter().zip(&mut widths) {
            let s = if grid.is_empty() {
                text(cell)?.to_owned()
            } else {
                cell.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| cell.to_string())
            };
            fixed &= (headers.len() != 2 || s.is_ascii())
                && !s.contains(['\n', '\r', '\t'])
                && !s.contains("```");
            *width = (*width).max(s.width());
            cells.push(s);
        }
        grid.push(cells);
    }
    let width = widths.iter().sum::<usize>() + 3 * (headers.len() - 1);
    let mut lines = Vec::new();
    if !fixed || width > 32 {
        for row in &grid[1..] {
            if headers.len() == 2 {
                lines.push(format!(
                    "- **{}**: {} · **{}**: {}",
                    grid[0][0], row[0], grid[0][1], row[1]
                ));
                continue;
            }
            lines.push(format!("**{}**", row[0]));
            for (key, value) in grid[0].iter().zip(row) {
                lines.push(format!("- {key}: {value}"));
            }
        }
        return Ok(lines.join("\n"));
    }
    for row in grid {
        let mut cells = Vec::new();
        for (s, w) in row.iter().zip(&widths) {
            cells.push(format!("{s}{}", " ".repeat(w - s.width())));
        }
        lines.push(cells.join(" | "));
    }
    lines.insert(1, "-".repeat(width));
    Ok(format!("```\n{}\n```", lines.join("\n")))
}

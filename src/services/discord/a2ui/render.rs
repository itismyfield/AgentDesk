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
pub(crate) const TEXT_LIMIT: usize = 4000;
pub(super) const COMPONENT_LIMIT: usize = 40;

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
    pub(super) components: [Value; 1],
}

impl DiscordMessage {
    pub fn container(components: Vec<Value>, allowed_mentions: Value) -> Self {
        Self {
            flags: (1 << 15) | crate::services::chat::http::NO_LINK_PREVIEWS.bits(),
            allowed_mentions,
            components: [json!({"type": 17, "components": components})],
        }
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
    let strict = !surface.publication;
    message(surface, |_, i| i.to_string(), strict, Phase::Live).map(drop)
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
    let cap = |limit| if strict { limit } else { usize::MAX };
    let mut index = component_index(&surface.nodes)?;
    let mut take = |id: &str| {
        index
            .remove(id)
            .map(|pos| &surface.nodes[pos])
            .ok_or(SurfaceError("missing or repeated component"))
    };
    let open = surface.catalog == OPENUI;
    let mut controls = HashMap::new();
    let mut mounted = Vec::new();
    let mut mount_control =
        |node: &'a Value, take: &mut dyn FnMut(&str) -> Result<&'a Value, SurfaceError>| {
            if open && node["component"] == "LinkButton" {
                fields(node, &["id", "component", "url", "label"], &[])?;
                let url = limited(surface.resolve(&node["url"])?, cap(512))?;
                let label = limited(surface.resolve(&node["label"])?, cap(80))?;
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
            let (mut payload, control) = control(surface, node, take, strict)?;
            let id = custom_id(node, controls.len());
            if id.is_empty() || discord_message_units(&id) > 100 || controls.contains_key(&id) {
                return Err(SurfaceError("invalid or duplicate custom ID"));
            }
            payload["custom_id"] = json!(id);
            if matches!(phase, Phase::Disabled | Phase::Pressed(..)) {
                payload["disabled"] = json!(true);
            }
            mounted.push((node, payload.clone()));
            if let (Phase::Pressed(word, index), Some(label)) = (phase, payload.get_mut("label"))
                && index == controls.len()
            {
                *label = json!(word);
            }
            controls.insert(id, control);
            Ok(payload)
        };
    let mut mount = |node: &'a Value, take: Take<'_, 'a>| {
        if !open || node["component"] != "Overflow" {
            return mount_control(node, take);
        }
        fields(node, &["id", "component", "options"], &[])?;
        let options = components(&node["options"])?;
        if options.is_empty() || (strict && options.len() > 8) {
            return Err(SurfaceError("expected 1–8 menu items"));
        }
        let mut items = Vec::new();
        for id in options {
            let option = take(text(id)?)?;
            if !matches!(option["component"].as_str(), Some("Button" | "LinkButton")) {
                return Err(SurfaceError("expected a button or link"));
            }
            items.push(mount_control(option, take)?);
        }
        Ok(super::overflow(items))
    };
    let mut characters = 0;
    let mut display = |content: &str| {
        characters += discord_message_units(content);
        json!({"type":10,"content":content})
    };
    let mut charts = Vec::new();
    let mut accent = None;
    let mut pending = vec![Some("root")];
    let mut detail = None;
    let mut parts: Vec<Value> = Vec::new();
    while let Some(id) = pending.pop() {
        let Some(id) = id else {
            let (start, label, expanded) = detail.take().ok_or(SurfaceError("missing details"))?;
            let children = parts.split_off(start);
            if children.is_empty() {
                return Err(SurfaceError("empty details"));
            }
            let item = json!({"label":label,"expanded":expanded,"components":children});
            if let Some(previous) = parts.last_mut().filter(|p| p["type"] == 24) {
                let items = previous["items"].as_array_mut().unwrap();
                if items.len() == 10 {
                    return Err(SurfaceError("too many details"));
                }
                items.push(item);
            } else {
                parts.push(json!({"type":24,"items":[item]}));
            }
            continue;
        };
        let node = take(id)?;
        let part = match node["component"].as_str() {
            Some("Details") if open => {
                fields(
                    node,
                    &["id", "component", "summary"],
                    &["open", "text", "children"],
                )?;
                let label = text(surface.resolve(&node["summary"])?)?;
                let expanded = node
                    .get("open")
                    .map_or(Some(false), Value::as_bool)
                    .ok_or(SurfaceError("expected a boolean open flag"))?;
                if strict {
                    if detail.is_some() || discord_message_units(label) > 100 {
                        return Err(SurfaceError("nested details or oversized summary"));
                    }
                    detail = Some((parts.len(), label, expanded));
                    pending.push(None);
                } else {
                    parts.push(display(label));
                }
                match (node.get("text"), node.get("children")) {
                    (Some(value), None) => parts.push(display(text(surface.resolve(value)?)?)),
                    (None, Some(children)) => {
                        for child in components(children)?.iter().rev() {
                            pending.push(Some(text(child)?));
                        }
                    }
                    _ => return Err(SurfaceError("expected either text or children")),
                }
                continue;
            }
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
                    pending.push(Some(text(child)?));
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
                        if !menus(node, &mut parts, &mut take, &mut mount, strict)? {
                            parts.insert(start, display(&line));
                            continue;
                        }
                        let button = mount(node, &mut take)?;
                        if button["type"] != 2 && button["type"] != 25 {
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
                if !(1..=cap(5)).contains(&children.len()) {
                    return Err(SurfaceError("expected 1–5 controls in a row"));
                }
                let mut row = Vec::with_capacity(children.len());
                for child in children {
                    let node = take(text(child)?)?;
                    if menus(node, &mut parts, &mut take, &mut mount, strict)? {
                        row.push(mount(node, &mut take)?);
                    }
                }
                if row.is_empty() {
                    continue;
                }
                if strict && row.len() > 1 && row.iter().any(|item| item["type"] == 3) {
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
            Some("Image") => image(surface, node, cap(1024))?,
            Some("Section") if open => {
                fields(node, &["id", "component", "text", "image"], &[])?;
                let content = limited(surface.resolve(&node["text"])?, cap(TEXT_LIMIT))?;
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
                    charts.push(chart);
                    continue;
                }
                if charts.len() >= 10 {
                    return Err(SurfaceError("too many attachments"));
                }
                let url = format!("attachment://chart-{}.png", charts.len());
                charts.push(chart);
                json!({"type":12,"items":[{"media":{"url":url}}]})
            }
            Some("Button" | "ChoicePicker" | "Select" | "Modal" | "Overflow") => {
                if !menus(node, &mut parts, &mut take, &mut mount, strict)? {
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
    fn count(node: &Value) -> usize {
        usize::from(node.get("type").is_some())
            + ["components", "items", "groups"]
                .into_iter()
                .flat_map(|key| node[key].as_array().into_iter().flatten())
                .chain(node.get("accessory"))
                .map(count)
                .sum::<usize>()
    }
    let count = 1 + parts.iter().map(count).sum::<usize>();
    if strict && (count > COMPONENT_LIMIT || characters > TEXT_LIMIT) {
        return Err(SurfaceError("oversized Discord message"));
    }
    if parts.is_empty() {
        return Err(SurfaceError("empty Discord message"));
    }
    let line = match phase {
        Phase::Pressed(word, index) if index < mounted.len() => {
            let (node, button) = &mounted[index];
            let mut names = Vec::new();
            for (menu, payload) in &mounted {
                let path = menu["value"]["@path"].as_str().unwrap_or_default();
                let options = payload["options"].as_array();
                let chosen = options.and_then(|_| surface.model.pointer(path)?.as_array());
                for (i, value) in chosen.into_iter().flatten().enumerate() {
                    let mut options = options.into_iter().flatten();
                    let option = options.find(|option| option["value"] == *value);
                    let sent = option.filter(|_| sends(node, &format!("{path}/{i}/")));
                    names.extend(sent.and_then(|option| option["label"].as_str()));
                }
            }
            let name = button["label"].as_str().filter(|_| names.is_empty());
            names.extend(name);
            format!("{word} · {}", names.join(", ").replace('\n', " "))
        }
        Phase::Refused(reason) => reason.to_owned(),
        _ => String::new(),
    };
    let line = &line[..unit_end(&line, TEXT_LIMIT.saturating_sub(characters))];
    if !line.is_empty() && count < COMPONENT_LIMIT {
        parts.push(json!({"type":10,"content":line}));
    }
    let mut message = DiscordMessage::container(parts, json!({"parse":[]}));
    if let Some(color) = accent {
        if !color.as_u64().is_some_and(|v| v <= 0xffffff) {
            return Err(SurfaceError("invalid accent color"));
        }
        message.components[0]["accent_color"] = color.clone();
    }
    Ok(RenderedSurface {
        message,
        controls,
        charts,
    })
}

fn sends(node: &Value, choice: &str) -> bool {
    let context = &node["action"]["event"]["context"];
    let bound = context.as_object().into_iter().flat_map(Map::values);
    let own = node["selections"].as_array().into_iter().flatten();
    let bound = bound.chain(own.map(|own| &own["value"]));
    let paths = bound
        .chain([&node["value"]])
        .filter_map(|v| v["@path"].as_str());
    let mut rests = paths.filter_map(|p| choice.strip_prefix(if p == "/" { "" } else { p }));
    rests.any(|rest| rest.starts_with('/')) || (node["component"] == "Button" && context.is_null())
}

type Take<'r, 'a> = &'r mut (dyn FnMut(&str) -> Result<&'a Value, SurfaceError> + 'r);

fn menus<'a>(
    node: &'a Value,
    parts: &mut Vec<Value>,
    take: Take<'_, 'a>,
    mount: &mut dyn FnMut(&'a Value, Take<'_, 'a>) -> Result<Value, SurfaceError>,
    strict: bool,
) -> Result<bool, SurfaceError> {
    if node["component"] != "Modal" || node.get("selections").is_none() {
        return Ok(true);
    }
    let fields = components(&node["fields"])?;
    let selections = components(&node["selections"])?;
    if strict && fields.len() + selections.len() > 5 {
        return Err(SurfaceError("expected 1–5 modal fields"));
    }
    for selection in selections {
        let menu = mount(take(text(&selection["menu"])?)?, take)?;
        parts.push(json!({"type":1,"components":[menu]}));
    }
    Ok(!fields.is_empty())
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
) -> Result<(Value, Control), SurfaceError> {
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
            let (rows, numbers) = modal_rows(surface, inputs, strict)?;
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
            let label = label(surface, take(text(&data["child"])?)?, cap(80))?;
            (
                json!({"type": 2, "style": style, "label": label}),
                Control::Button {
                    action: action(surface, node)?,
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

fn image(surface: &Surface, node: &Value, limit: usize) -> Result<Value, SurfaceError> {
    let data = fields(node, &["id", "component", "url"], &["description"])?;
    let url = text(surface.resolve(&data["url"])?)?;
    if !IMAGE_URL.is_match(url) {
        return Err(SurfaceError(
            "expected an HTTPS image URL or attachment filename",
        ));
    }
    let mut item = json!({"media": {"url": url}});
    if let Some(description) = data.get("description") {
        item["description"] = json!(limited(surface.resolve(description)?, limit)?);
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
        let mut item =
            json!({"value": value, "label": label, "default": selected.iter().any(|v| v == value)});
        if let Some(raw) = option.get("description") {
            let description = limited(surface.resolve(raw)?, cap(100))?;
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
        payload["placeholder"] = json!(limited(surface.resolve(label)?, cap(150))?);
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
    strict: bool,
) -> Result<(Vec<Value>, Vec<String>), SurfaceError> {
    let cap = |limit| if strict { limit } else { usize::MAX };
    let mut ids = HashSet::new();
    let mut numbers = Vec::new();
    let mut rows = Vec::new();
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
    render_table(headers, rows, false)
}

pub(super) fn markdown_table(headers: &Value, rows: &Value) -> Result<String, SurfaceError> {
    render_table(headers, rows, true)
}

fn render_table(headers: &Value, rows: &Value, markdown: bool) -> Result<String, SurfaceError> {
    let formatted = |cell: &str| markdown && cell.contains(['*', '_', '`', '~', '[', '<', '\\']);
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
            let mut s = if grid.is_empty() && !markdown {
                text(cell)?.to_owned()
            } else {
                cell.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| cell.to_string())
            };
            fixed &= !formatted(&s)
                && (headers.len() != 2 || s.is_ascii())
                && !s.contains(['\n', '\r', '\t'])
                && !s.contains("```");
            if markdown && s.trim().is_empty() {
                s = "(빈칸)".into();
            }
            *width = (*width).max(s.width());
            cells.push(s);
        }
        grid.push(cells);
    }
    let width = widths.iter().sum::<usize>() + 3 * (headers.len() - 1);
    let mut lines = Vec::new();
    if !fixed || width > 32 {
        for cell in grid.iter_mut().flatten() {
            let value = cell.trim();
            *cell = if value.is_empty() { "-" } else { value }.replace(['\n', '\r'], " ");
        }
        lines.push(format!("-# {}", grid[0].join(" · ")));
        for row in &grid[1..] {
            if formatted(&row[0]) {
                lines.push(row[0].clone());
            } else if markdown {
                lines.push(format!("**{}**", row[0]));
            } else {
                let first = row[0].replace('\\', r"\\").replace('*', r"\*");
                lines.push(format!("**{first}**"));
            }
            if row.len() > 1 {
                static MARKER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                    regex::Regex::new(r"^(?:([0-9]+)(\.)|([-*+>#]))(\s|$)").unwrap()
                });
                let line = row[1..].join(" · ");
                lines.push(MARKER.replace(&line, r"$1\$2$3$4").into_owned());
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

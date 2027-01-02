use super::chart::Chart;
use super::control::{self, Control, Face, label, limited};
use super::surface::{
    COMPONENT_LIMIT, OPENUI, Phase, Surface, SurfaceError, TEXT_LIMIT, component_index, components,
    fields, text,
};
use crate::domain::message_split::byte_index_at_discord_message_units;
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

static IMAGE_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\A(?:attachment://[A-Za-z0-9_-][A-Za-z0-9_.-]*|",
        r"https://[A-Za-z0-9]+(?:(?:-+|\.)[A-Za-z0-9]+)*",
        r"(?:[/?#](?:[A-Za-z0-9._~!$&'()*+,;=:@/?#-]|%[0-9A-Fa-f]{2})*)?)\z",
    ))
    .expect("valid image URL pattern")
});

pub(crate) struct Layout<'a> {
    pub(crate) parts: Vec<Part>,
    pub(crate) mounted: Vec<Mounted<'a>>,
    pub(crate) charts: Vec<Chart>,
    pub(crate) accent: Option<u32>,
    count: usize,
    characters: usize,
}

pub(crate) struct Mounted<'a> {
    pub(crate) node: &'a Value,
    pub(crate) face: Face,
    pub(crate) control: Control,
}

pub(crate) enum Widget {
    Control(usize),
    Link { url: String, label: String },
    Overflow(Vec<Widget>),
    Thumbnail(String),
}

pub(crate) enum Part {
    Text(String),
    Divider,
    Row(Vec<Widget>),
    Gallery {
        url: String,
        description: Option<String>,
    },
    Section {
        text: String,
        accessory: Widget,
    },
    Details(Vec<Detail>),
    Chart(usize),
}

pub(crate) struct Detail {
    pub(crate) label: String,
    pub(crate) expanded: bool,
    pub(crate) parts: Vec<Part>,
}

struct Builder<'a> {
    surface: &'a Surface,
    strict: bool,
    remaining: HashMap<&'a str, usize>,
    mounted: Vec<Mounted<'a>>,
}

impl<'a> Builder<'a> {
    fn take(&mut self, id: &str) -> Result<&'a Value, SurfaceError> {
        self.remaining
            .remove(id)
            .map(|i| &self.surface.nodes[i])
            .ok_or(SurfaceError("missing or repeated component"))
    }

    fn control(&mut self, node: &'a Value) -> Result<Widget, SurfaceError> {
        let surface = self.surface;
        let strict = self.strict;
        let cap = |limit| if strict { limit } else { usize::MAX };
        if surface.catalog == OPENUI && node["component"] == "LinkButton" {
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
            return Ok(Widget::Link {
                url: url.into(),
                label: label.into(),
            });
        }
        let (face, control) = control::parse(surface, node, &mut |id| self.take(id), strict)?;
        let i = self.mounted.len();
        self.mounted.push(Mounted {
            node,
            face,
            control,
        });
        Ok(Widget::Control(i))
    }

    fn mount(&mut self, node: &'a Value) -> Result<Widget, SurfaceError> {
        if self.surface.catalog != OPENUI || node["component"] != "Overflow" {
            return self.control(node);
        }
        fields(node, &["id", "component", "options"], &[])?;
        let options = components(&node["options"])?;
        if options.is_empty() || (self.strict && options.len() > 8) {
            return Err(SurfaceError("expected 1–8 menu items"));
        }
        let mut items = Vec::new();
        for id in options {
            let option = self.take(text(id)?)?;
            if !matches!(
                option["component"].as_str(),
                Some("Button" | "LinkButton" | "CopyButton")
            ) {
                return Err(SurfaceError("expected a button or link"));
            }
            items.push(self.control(option)?);
        }
        Ok(Widget::Overflow(items))
    }

    fn menus(&mut self, node: &'a Value, parts: &mut Vec<Part>) -> Result<bool, SurfaceError> {
        if node["component"] != "Modal" || node.get("selections").is_none() {
            return Ok(true);
        }
        let fields = components(&node["fields"])?;
        let selections = components(&node["selections"])?;
        if self.strict && fields.len() + selections.len() > 5 {
            return Err(SurfaceError("expected 1–5 modal fields"));
        }
        for selection in selections {
            let node = self.take(text(&selection["menu"])?)?;
            parts.push(Part::Row(vec![self.mount(node)?]));
        }
        Ok(!fields.is_empty())
    }

    fn picker(&self, item: &Widget) -> bool {
        matches!(item, Widget::Control(i) if matches!(self.mounted[*i].face, Face::Picker { .. }))
    }
}

impl Surface {
    pub(crate) fn layout(&self, strict: bool) -> Result<Layout<'_>, SurfaceError> {
        if !self.model.is_object() {
            return Err(SurfaceError("data model must be an object"));
        }
        let mut b = Builder {
            surface: self,
            strict,
            remaining: component_index(&self.nodes)?,
            mounted: Vec::new(),
        };
        let cap = |limit| if strict { limit } else { usize::MAX };
        let open = self.catalog == OPENUI;
        let display = |content: &str| Part::Text(content.to_owned());
        let mut charts = Vec::new();
        let mut accent = None;
        let mut pending = vec![Some("root")];
        let mut detail = None;
        let mut parts = Vec::new();
        while let Some(id) = pending.pop() {
            let Some(id) = id else {
                let (start, label, expanded) =
                    detail.take().ok_or(SurfaceError("missing details"))?;
                let children = parts.split_off(start);
                if children.is_empty() {
                    return Err(SurfaceError("empty details"));
                }
                let item = Detail {
                    label,
                    expanded,
                    parts: children,
                };
                if let Some(Part::Details(items)) = parts.last_mut() {
                    if items.len() == 10 {
                        return Err(SurfaceError("too many details"));
                    }
                    items.push(item);
                } else {
                    parts.push(Part::Details(vec![item]));
                }
                continue;
            };
            let node = b.take(id)?;
            let part = match node["component"].as_str() {
                Some("Details") if open => {
                    fields(
                        node,
                        &["id", "component", "summary"],
                        &["open", "text", "children"],
                    )?;
                    let label = text(self.resolve(&node["summary"])?)?;
                    let expanded = node
                        .get("open")
                        .map_or(Some(false), Value::as_bool)
                        .ok_or(SurfaceError("expected a boolean open flag"))?;
                    if strict {
                        if detail.is_some() || label.encode_utf16().count() > 100 {
                            return Err(SurfaceError("nested details or oversized summary"));
                        }
                        detail = Some((parts.len(), label.to_owned(), expanded));
                        pending.push(None);
                    } else {
                        parts.push(display(label));
                    }
                    match (node.get("text"), node.get("children")) {
                        (Some(value), None) => parts.push(display(text(self.resolve(value)?)?)),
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
                            parts.push(Part::Divider);
                        }
                        if let Some(title) = node.get("title") {
                            parts.push(display(&format!("### {}", text(self.resolve(title)?)?)));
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
                        let content = text(self.resolve(item.get("text").unwrap_or(item))?)?;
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
                            let node = b.take(text(action)?)?;
                            let start = parts.len();
                            if !b.menus(node, &mut parts)? {
                                parts.insert(start, display(&line));
                                continue;
                            }
                            let button = b.mount(node)?;
                            if b.picker(&button) {
                                return Err(SurfaceError("expected list button"));
                            }
                            parts.push(Part::Section {
                                text: line,
                                accessory: button,
                            });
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
                        let node = b.take(text(child)?)?;
                        if b.menus(node, &mut parts)? {
                            row.push(b.mount(node)?);
                        }
                    }
                    if row.is_empty() {
                        continue;
                    }
                    if strict && row.len() > 1 && row.iter().any(|item| b.picker(item)) {
                        return Err(SurfaceError("a picker must occupy its own row"));
                    }
                    Part::Row(row)
                }
                Some("Divider") => {
                    fields(node, &["id", "component"], &["axis"])?;
                    if node.get("axis").is_some_and(|axis| axis != "horizontal") {
                        return Err(SurfaceError("only horizontal dividers are supported"));
                    }
                    Part::Divider
                }
                Some("Text") => display(label(self, node, usize::MAX)?),
                Some("Image") => {
                    let data = fields(node, &["id", "component", "url"], &["description"])?;
                    let url = text(self.resolve(&data["url"])?)?;
                    if !IMAGE_URL.is_match(url) {
                        return Err(SurfaceError(
                            "expected an HTTPS image URL or attachment filename",
                        ));
                    }
                    let description = data
                        .get("description")
                        .map(|v| limited(self.resolve(v)?, cap(1024)).map(str::to_owned))
                        .transpose()?;
                    Part::Gallery {
                        url: url.into(),
                        description,
                    }
                }
                Some("Section") if open => {
                    fields(node, &["id", "component", "text", "image"], &[])?;
                    let content = limited(self.resolve(&node["text"])?, cap(TEXT_LIMIT))?;
                    let url = text(self.resolve(&node["image"])?)?;
                    if !IMAGE_URL.is_match(url) {
                        return Err(SurfaceError("invalid thumbnail URL"));
                    }
                    Part::Section {
                        text: content.to_owned(),
                        accessory: Widget::Thumbnail(url.to_owned()),
                    }
                }
                Some("Chart") if open => {
                    let chart = Chart::parse(node).map_err(SurfaceError)?;
                    parts.push(display(&chart.caption()));
                    let index = charts.len();
                    charts.push(chart);
                    if !strict {
                        continue;
                    }
                    if index >= 10 {
                        return Err(SurfaceError("too many attachments"));
                    }
                    Part::Chart(index)
                }
                Some(
                    "Button" | "CopyButton" | "ChoicePicker" | "Select" | "Modal" | "Overflow",
                ) => {
                    if !b.menus(node, &mut parts)? {
                        continue;
                    }
                    Part::Row(vec![b.mount(node)?])
                }
                _ if open => {
                    let content = openui_text(self, node)?;
                    if content.is_empty() {
                        return Err(SurfaceError("empty display"));
                    }
                    parts.push(display(&content));
                    if node["component"] == "Header" && node["separator"] == true {
                        parts.push(Part::Divider);
                    }
                    continue;
                }
                _ => return Err(SurfaceError("unsupported component")),
            };
            parts.push(part);
        }
        let (mut count, mut characters) = (1, 0);
        for part in &parts {
            part.measure(&mut count, &mut characters);
        }
        if strict && (count > COMPONENT_LIMIT || characters > TEXT_LIMIT) {
            return Err(SurfaceError("oversized Discord message"));
        }
        if parts.is_empty() {
            return Err(SurfaceError("empty Discord message"));
        }
        let accent = accent
            .map(|v| {
                v.as_u64()
                    .filter(|v| *v <= 0xffffff)
                    .map(|v| v as u32)
                    .ok_or(SurfaceError("invalid accent color"))
            })
            .transpose()?;
        Ok(Layout {
            parts,
            mounted: b.mounted,
            charts,
            accent,
            count,
            characters,
        })
    }
}

impl Widget {
    fn count(&self) -> usize {
        match self {
            Self::Overflow(items) => 1 + items.iter().map(Self::count).sum::<usize>(),
            _ => 1,
        }
    }
}

impl Part {
    fn measure(&self, count: &mut usize, units: &mut usize) {
        *count += 1;
        match self {
            Self::Text(s) => *units += s.encode_utf16().count(),
            Self::Row(items) => *count += items.iter().map(Widget::count).sum::<usize>(),
            Self::Section { text, accessory } => {
                *count += 1 + accessory.count();
                *units += text.encode_utf16().count();
            }
            Self::Details(items) => {
                for part in items.iter().flat_map(|d| &d.parts) {
                    part.measure(count, units);
                }
            }
            _ => {}
        }
    }
}

impl Layout<'_> {
    pub(super) fn selected_labels(&self, surface: &Surface, node: &Value) -> Vec<&str> {
        let mut names = Vec::new();
        let mut seen = HashSet::new();
        for menu in &self.mounted {
            let Face::Picker { options, .. } = &menu.face else {
                continue;
            };
            let path = menu.node["value"]["@path"].as_str().unwrap_or_default();
            if !seen.insert(path) {
                continue;
            }
            let selected = surface.model.pointer(path).and_then(Value::as_array);
            for (i, value) in selected.into_iter().flatten().enumerate() {
                if sends(node, &format!("{path}/{i}/"))
                    && let Some(option) = options
                        .iter()
                        .find(|o| value.as_str() == Some(o.value.as_str()))
                {
                    names.push(option.label.as_str());
                }
            }
        }
        names
    }

    pub(super) fn prompt_text(
        &self,
        surface: &Surface,
        index: usize,
        action: &Value,
    ) -> Option<String> {
        let mounted = self.mounted.get(index)?;
        match &mounted.face {
            Face::Button { label, .. } => {
                let user_message = action["action"]["userMessage"]
                    .as_str()
                    .filter(|s| !s.is_empty());
                let head = user_message.unwrap_or(label.as_str());
                let choices = self.selected_labels(surface, mounted.node);
                let text = if choices.is_empty() {
                    head.to_owned()
                } else {
                    format!("{head}: {}", choices.join(", "))
                };
                let extras = self.explicit_context_details(
                    mounted.node,
                    &action["action"]["context"],
                    &text,
                    user_message.is_some(),
                );
                Some(if extras.is_empty() {
                    text
                } else {
                    format!("{text} ({})", extras.join(", "))
                })
            }
            Face::Picker { label, options, .. } => {
                let path = mounted.node["value"]["@path"].as_str().unwrap_or_default();
                let selected = surface.model.pointer(path).and_then(Value::as_array)?;
                let chosen: Vec<_> = selected
                    .iter()
                    .filter_map(|value| {
                        let raw = value.as_str()?;
                        options
                            .iter()
                            .find(|option| option.value == raw)
                            .map(|option| option.label.as_str())
                            .or(Some(raw))
                    })
                    .collect();
                if chosen.is_empty() {
                    return None;
                }
                let picked = chosen.join(", ");
                Some(match label {
                    Some(title) => format!("{title}: {picked}"),
                    None => picked,
                })
            }
        }
    }

    fn explicit_context_details(
        &self,
        node: &Value,
        resolved: &Value,
        shown: &str,
        has_user_message: bool,
    ) -> Vec<String> {
        let Some(raw_ctx) = node["action"]["event"]
            .get("context")
            .and_then(Value::as_object)
        else {
            return Vec::new();
        };
        let message_path = has_user_message
            .then(|| {
                node["action"]["event"]
                    .get("userMessage")
                    .and_then(|value| value["@path"].as_str())
            })
            .flatten();
        let mut details = Vec::new();
        for (key, raw_value) in raw_ctx {
            if let Some(path) = raw_value["@path"].as_str()
                && (self.path_targets_picker(path) || message_path == Some(path))
            {
                continue;
            }
            let Some(resolved_value) = resolved.get(key) else {
                continue;
            };
            let Some(value) = control::plain_value(resolved_value) else {
                continue;
            };
            let detail = format!("{key}: {value}");
            if mentions_value(shown, &detail)
                || (!resolved_value.is_boolean() && mentions_value(shown, &value))
            {
                continue;
            }
            details.push(detail);
        }
        details
    }

    fn path_targets_picker(&self, path: &str) -> bool {
        let covers = |outer: &str, inner: &str| {
            outer == inner
                || inner
                    .strip_prefix(if outer == "/" { "" } else { outer })
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        self.mounted.iter().any(|menu| {
            matches!(menu.face, Face::Picker { .. })
                && menu.node["value"]["@path"]
                    .as_str()
                    .is_some_and(|menu_path| covers(path, menu_path) || covers(menu_path, path))
        })
    }

    pub(crate) fn status_line(&self, surface: &Surface, phase: Phase<'_>) -> Option<String> {
        if self.count >= COMPONENT_LIMIT {
            return None;
        }
        let mut line = match phase {
            Phase::Pressed(word, index) if index < self.mounted.len() => {
                let mounted = &self.mounted[index];
                let mut names = self.selected_labels(surface, mounted.node);
                if names.is_empty()
                    && let Face::Button { label, .. } = &mounted.face
                {
                    names.push(label.as_str());
                }
                format!("{word} · {}", names.join(", ").replace('\n', " "))
            }
            Phase::Refused(reason) => reason.to_owned(),
            _ => return None,
        };
        line.truncate(byte_index_at_discord_message_units(
            &line,
            TEXT_LIMIT.saturating_sub(self.characters),
        ));
        (!line.is_empty()).then_some(line)
    }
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

fn mentions_value(haystack: &str, needle: &str) -> bool {
    let needle = needle.trim();
    let (Some(first), Some(last)) = (needle.chars().next(), needle.chars().next_back()) else {
        return false;
    };
    let numeric = needle.chars().all(|c| c.is_ascii_digit());
    let glued_before = |adj: Option<char>| {
        adj.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '/'))
    };
    let glued_after = |adj: Option<char>| match adj {
        None => false,
        Some(c) if matches!(c, '_' | '-' | '/') => true,
        Some(c) if !numeric && last.is_ascii_alphanumeric() => c.is_ascii_alphanumeric(),
        Some(c) => c.is_alphanumeric(),
    };
    let dot_glued = |edge: char, rest: &str, forward: bool| {
        let mut chars = rest.chars();
        let dot = if forward {
            chars.next()
        } else {
            chars.next_back()
        };
        let beyond = if forward {
            chars.next()
        } else {
            chars.next_back()
        };
        dot == Some('.')
            && edge.is_ascii_alphanumeric()
            && beyond.is_some_and(|c| c.is_ascii_alphanumeric())
    };
    haystack.match_indices(needle).any(|(start, _)| {
        let prefix = &haystack[..start];
        let suffix = &haystack[start + needle.len()..];
        !glued_before(prefix.chars().next_back())
            && !glued_after(suffix.chars().next())
            && !dot_glued(first, prefix, false)
            && !dot_glued(last, suffix, true)
    })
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
        Some("Table") => super::table::table(
            surface.resolve(&node["headers"])?,
            surface.resolve(&node["rows"])?,
        )?,
        _ => return Err(SurfaceError("unsupported component")),
    })
}

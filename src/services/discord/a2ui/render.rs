use crate::domain::message_split::discord_message_units;
use crate::services::chat::a2ui::{
    Chart, Control, ModalForm, Phase, Surface, SurfaceError,
    control::{ButtonStyle, Face},
    layout::{Layout, Part, Widget},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Serialize)]
pub struct DiscordMessage {
    flags: u64,
    allowed_mentions: Value,
    pub(crate) components: [Value; 1],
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
    pub charts: Vec<Chart>,
    pub controls: HashMap<String, Control>,
}

pub fn render(
    surface: &Surface,
    custom_id: impl FnMut(&str) -> String,
) -> Result<RenderedSurface, SurfaceError> {
    render_as(surface, custom_id, Phase::Live)
}

pub fn render_as(
    surface: &Surface,
    mut custom_id: impl FnMut(&str) -> String,
    phase: Phase<'_>,
) -> Result<RenderedSurface, SurfaceError> {
    message(
        surface,
        |node, _| custom_id(node["id"].as_str().expect("indexed component")),
        true,
        phase,
    )
}

pub fn card(
    surface: &Surface,
    token: &str,
    revision: i64,
    phase: Phase<'_>,
) -> Result<RenderedSurface, SurfaceError> {
    addressed(surface, token, revision, true, phase)
}

pub fn unbounded(
    surface: &Surface,
    token: &str,
    revision: i64,
) -> Result<RenderedSurface, SurfaceError> {
    addressed(surface, token, revision, false, Phase::Live)
}

fn addressed(
    surface: &Surface,
    token: &str,
    revision: i64,
    strict: bool,
    phase: Phase<'_>,
) -> Result<RenderedSurface, SurfaceError> {
    message(
        surface,
        |node, i| {
            let prefix = match node["component"].as_str() {
                Some("Modal") => "a2m",
                Some("CopyButton") => "a2y",
                _ => "a2c",
            };
            format!("{prefix}:{token}:{revision}:{i}")
        },
        strict,
        phase,
    )
}

fn message(
    surface: &Surface,
    mut custom_id: impl FnMut(&Value, usize) -> String,
    strict: bool,
    phase: Phase<'_>,
) -> Result<RenderedSurface, SurfaceError> {
    let layout = surface.layout(strict)?;
    let mut controls = HashMap::new();
    let mut unique = HashSet::with_capacity(layout.mounted.len());
    let mut ids = Vec::with_capacity(layout.mounted.len());
    for (i, item) in layout.mounted.iter().enumerate() {
        let id = custom_id(item.node, i);
        if id.is_empty() || discord_message_units(&id) > 100 || !unique.insert(id.clone()) {
            return Err(SurfaceError("invalid or duplicate custom ID"));
        }
        ids.push(id);
    }

    let mut components: Vec<Value> = layout
        .parts
        .iter()
        .map(|part| project_part(part, &layout, &ids, phase))
        .collect();
    if let Some(line) = layout.status_line(surface, phase) {
        components.push(json!({"type":10,"content":line}));
    }

    for (item, id) in layout.mounted.into_iter().zip(ids) {
        controls.insert(id, item.control);
    }
    let mut message = DiscordMessage::container(components, json!({"parse":[]}));
    if let Some(color) = layout.accent {
        message = message.accent(color);
    }
    Ok(RenderedSurface {
        message,
        charts: layout.charts,
        controls,
    })
}

fn project_part(part: &Part, layout: &Layout<'_>, ids: &[String], phase: Phase<'_>) -> Value {
    let widget = |w| project_widget(w, layout, ids, phase);
    match part {
        Part::Text(content) => json!({"type":10,"content":content}),
        Part::Divider => json!({"type":14}),
        Part::Row(widgets) => {
            let components: Vec<_> = widgets.iter().map(widget).collect();
            json!({"type":1,"components":components})
        }
        Part::Gallery { url, description } => {
            let mut item = json!({"media":{"url":url}});
            if let Some(description) = description {
                item["description"] = json!(description);
            }
            json!({"type":12,"items":[item]})
        }
        Part::Section { text, accessory } => json!({
            "type":9,
            "components":[{"type":10,"content":text}],
            "accessory":widget(accessory)
        }),
        Part::Details(details) => {
            let items: Vec<_> = details
                .iter()
                .map(|d| {
                    let children: Vec<_> = d
                        .parts
                        .iter()
                        .map(|p| project_part(p, layout, ids, phase))
                        .collect();
                    json!({"label":d.label,"expanded":d.expanded,"components":children})
                })
                .collect();
            json!({"type":24,"items":items})
        }
        Part::Chart(index) => {
            let url = format!("attachment://chart-{index}.png");
            json!({"type":12,"items":[{"media":{"url":url}}]})
        }
    }
}

fn project_widget(widget: &Widget, layout: &Layout<'_>, ids: &[String], phase: Phase<'_>) -> Value {
    match widget {
        Widget::Link { url, label } => json!({"type":2,"style":5,"url":url,"label":label}),
        Widget::Thumbnail(url) => json!({"type":11,"media":{"url":url}}),
        Widget::Overflow(widgets) => {
            let mut items: Vec<_> = widgets
                .iter()
                .map(|w| project_widget(w, layout, ids, phase))
                .collect();
            for item in &mut items {
                item["type"] = json!(26);
                item["style"] = json!(match item["style"].as_u64() {
                    Some(4) => 2,
                    Some(5) => 3,
                    _ => 1,
                });
            }
            json!({"type":25,"groups":[{"components":items}]})
        }
        Widget::Control(index) => {
            let mut payload = match &layout.mounted[*index].face {
                Face::Button {
                    label,
                    style,
                    disabled,
                } => {
                    let style = match style {
                        ButtonStyle::Primary => 1,
                        ButtonStyle::Secondary => 2,
                        ButtonStyle::Success => 3,
                        ButtonStyle::Danger => 4,
                    };
                    let mut button = json!({"type":2,"style":style,"label":label});
                    if *disabled {
                        button["disabled"] = json!(true);
                    }
                    button
                }
                Face::Picker {
                    options,
                    maximum,
                    label,
                } => {
                    let options: Vec<_> = options.iter().map(|choice| {
                        let mut item = json!({"value":choice.value,"label":choice.label,"default":choice.selected});
                        if let Some(description) = &choice.description {
                            item["description"] = json!(description);
                        }
                        item
                    }).collect();
                    let mut picker = json!({"type":3,"options":options});
                    if let Some(maximum) = maximum {
                        picker["max_values"] = json!(maximum);
                    }
                    if let Some(label) = label {
                        picker["placeholder"] = json!(label);
                    }
                    picker
                }
            };
            payload["custom_id"] = json!(ids[*index]);
            if matches!(phase, Phase::Disabled | Phase::Pressed(..)) {
                payload["disabled"] = json!(true);
            }
            if let (Phase::Pressed(word, i), Some(label)) = (phase, payload.get_mut("label"))
                && i == *index
            {
                *label = json!(word);
            }
            payload
        }
    }
}

pub fn modal_data(form: &ModalForm, id: &str) -> Value {
    let rows: Vec<_> = form
        .fields
        .iter()
        .map(|field| {
            let mut input = json!({
                "type":4,"custom_id":field.id,"label":field.label,
                "style":if field.multiline {2}else{1},"required":field.required
            });
            if let Some(value) = &field.value {
                input["value"] = json!(value);
            }
            json!({"type":1,"components":[input]})
        })
        .collect();
    json!({"title":form.title,"components":rows,"custom_id":id})
}

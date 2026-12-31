pub(crate) mod blocks;
mod chart;
pub(crate) mod command;
mod fallback;
mod render;
#[cfg(test)]
mod tests;

use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

pub(crate) use render::TEXT_LIMIT;
pub use render::{Control, DiscordMessage, OPENUI, Phase, RenderedSurface};

const CARD_BYTES: usize = 256 * 1024;
pub const CATALOG: &str = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json";

fn overflow(mut items: Vec<Value>) -> Value {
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

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SurfaceError(&'static str);

#[derive(Clone)]
pub struct Surface {
    catalog: &'static str,
    publication: bool,
    one_shot: Option<bool>,
    id: String,
    nodes: Vec<Value>,
    model: Value,
}

impl Surface {
    pub fn new(envelope: &Value) -> Result<Self, SurfaceError> {
        let surface = Self::parse(envelope, false)?;
        render::validate(&surface)?;
        Ok(surface)
    }

    pub fn publication(envelope: &Value) -> Result<Self, SurfaceError> {
        Self::parse(envelope, true)
    }

    pub fn posted(envelope: &Value) -> Result<Self, SurfaceError> {
        if envelope.to_string().len() > CARD_BYTES {
            return Err(SurfaceError("card larger than 256 KB"));
        }
        let surface = Self::publication(envelope)?;
        render::validate(&surface)?;
        Ok(surface)
    }

    fn parse(envelope: &Value, publication: bool) -> Result<Self, SurfaceError> {
        fields(envelope, &["version", "createSurface"], &[])?;
        let source = fields(
            &envelope["createSurface"],
            &["surfaceId", "catalogId", "components"],
            &["dataModel", "oneShot"],
        )?;
        let catalog = match text(&source["catalogId"])? {
            CATALOG => CATALOG,
            OPENUI if publication => OPENUI,
            _ => return Err(SurfaceError("unsupported catalog")),
        };
        let one_shot = source.get("oneShot");
        if envelope["version"] != "1.0" || one_shot.is_some_and(|v| !publication || !v.is_boolean())
        {
            return Err(SurfaceError("invalid version or oneShot"));
        }
        let mut surface = Self {
            publication,
            catalog,
            one_shot: one_shot.and_then(Value::as_bool),
            id: text(&source["surfaceId"])?.to_owned(),
            nodes: components(&source["components"])?.clone(),
            model: source
                .get("dataModel")
                .cloned()
                .unwrap_or_else(|| json!({})),
        };
        if catalog == OPENUI {
            surface.promote_modal_selects()?;
        }
        Ok(surface)
    }

    fn promote_modal_selects(&mut self) -> Result<(), SurfaceError> {
        for index in 0..self.nodes.len() {
            let node = &self.nodes[index];
            let Some(fields) = node["fields"].as_array().filter(|fields| {
                node["component"] == "Modal" && fields.iter().any(|f| f["type"] == "select")
            }) else {
                continue;
            };
            render::check_flags(node)?;
            if fields.len() > 5 {
                return Err(SurfaceError("expected 1–5 modal fields"));
            }
            let modal = text(&node["id"])?.to_owned();
            let mut names = HashSet::new();
            for field in fields {
                if !names.insert(text(&field["id"])?) {
                    return Err(SurfaceError("duplicate modal field"));
                }
            }
            let (selects, inputs): (Vec<_>, Vec<_>) = fields
                .iter()
                .cloned()
                .partition(|field| field["type"] == "select");
            let one_shot = if selects.len() == 1 {
                node["oneShot"].clone()
            } else {
                json!(false)
            };
            let mut selections = Vec::new();
            for field in selects {
                let (mut menu, selection) = self.promoted_select(&modal, field)?;
                menu["submitOnSelect"] = json!(inputs.is_empty());
                if !one_shot.is_null() {
                    menu["oneShot"] = one_shot.clone();
                }
                self.nodes.push(menu);
                selections.push(selection);
            }
            self.nodes[index]["fields"] = json!(inputs);
            self.nodes[index]["selections"] = json!(selections);
        }
        Ok(())
    }

    fn promoted_select(
        &mut self,
        modal: &str,
        mut field: Value,
    ) -> Result<(Value, Value), SurfaceError> {
        text(self.resolve(&field["label"])?)?;
        let required = field
            .get("required")
            .map_or(Some(true), Value::as_bool)
            .ok_or(SurfaceError("invalid modal required flag"))?;
        let selected = match field.get("value").map(|v| self.resolve(v)).transpose()? {
            None => json!([]),
            Some(Value::String(value)) if value.is_empty() => json!([]),
            Some(Value::String(value)) => json!([value]),
            Some(Value::Array(values)) => json!(values),
            _ => return Err(SurfaceError("invalid modal initial value")),
        };
        let id = format!("{modal}.{}", text(&field["id"])?);
        let model = self
            .model
            .as_object_mut()
            .ok_or(SurfaceError("data model must be an object"))?;
        if model.insert(id.clone(), selected).is_some() {
            return Err(SurfaceError("modal selection path is already used"));
        }
        let value = json!({"@path": format!("/{}", id.replace('~', "~0").replace('/', "~1"))});
        let selection = json!({"id":field["id"],"menu":id,"value":value,"required":required,
            "multiple":field["variant"] == "multipleSelection"});
        if let Some(field) = field.as_object_mut() {
            field.remove("type");
            field.remove("required");
        }
        field["id"] = json!(id);
        field["component"] = json!("Select");
        field["value"] = value;
        Ok((field, selection))
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn model(&self) -> &Value {
        &self.model
    }

    pub fn snapshot(&self) -> Value {
        let mut snapshot = json!({"version": "1.0", "createSurface": {
            "surfaceId": self.id, "catalogId": self.catalog, "components": self.nodes,
            "dataModel": self.model,
        }});
        if let Some(value) = self.one_shot {
            snapshot["createSurface"]["oneShot"] = json!(value);
        }
        snapshot
    }

    pub fn fallback(&self) -> Result<Vec<String>, SurfaceError> {
        let rendered = render::message(self, |_, i| i.to_string(), false, Phase::Live)?;
        Ok(fallback::render_markdown(&rendered.message.components[0]))
    }

    pub fn card(
        &self,
        token: &str,
        revision: i64,
        phase: Phase<'_>,
    ) -> Result<RenderedSurface, SurfaceError> {
        self.addressed(token, revision, true, phase)
    }

    pub fn unbounded(&self, token: &str, revision: i64) -> Result<RenderedSurface, SurfaceError> {
        self.addressed(token, revision, false, Phase::Live)
    }

    pub fn index_of(&self, component: &str) -> Option<usize> {
        let mut found = None;
        let id = |node: &Value, i: usize| {
            if node["id"] == component {
                found = Some(i);
            }
            i.to_string()
        };
        render::message(self, id, false, Phase::Live).ok()?;
        found
    }

    fn addressed(
        &self,
        token: &str,
        revision: i64,
        strict: bool,
        phase: Phase<'_>,
    ) -> Result<RenderedSurface, SurfaceError> {
        let id = |node: &Value, i| {
            let prefix = if node["component"] == "Modal" {
                "a2m"
            } else {
                "a2c"
            };
            format!("{prefix}:{token}:{revision}:{i}")
        };
        render::message(self, id, strict, phase)
    }

    pub fn activate(
        &mut self,
        index: usize,
        selection: Option<&[String]>,
    ) -> Result<(Option<Value>, bool), SurfaceError> {
        let mut target = None;
        let rendered = render::message(
            self,
            |node, i| {
                if i == index {
                    target = Some(node);
                }
                i.to_string()
            },
            !self.publication,
            Phase::Live,
        )?;
        let node = target.ok_or(SurfaceError("unknown control"))?;
        let control = &rendered.controls[&index.to_string()];
        let close = node["oneShot"].as_bool().or(self.one_shot).unwrap_or(false);
        match (control, selection) {
            (button @ Control::Button { .. }, None) => {
                Ok((button.button_action_at(chrono::Utc::now()), close))
            }
            (Control::ChoicePicker { path }, Some(values)) => {
                let submit = node["submitOnSelect"].as_bool().unwrap_or(true);
                let selected: Vec<_> = values.iter().cloned().map(Value::String).collect();
                let payload = submit.then(|| {
                    json!({"version":"1.0","action":{
                        "surfaceId":self.id,"sourceComponentId":node["id"],"name":"select",
                        "context":{"path":path,"values":selected}
                    }})
                });
                self.select(path, &selected)?;
                Ok((payload, submit && close))
            }
            _ => Err(SurfaceError("control type mismatch")),
        }
    }

    pub fn render(
        &self,
        custom_id: impl FnMut(&str) -> String,
    ) -> Result<RenderedSurface, SurfaceError> {
        self.render_as(custom_id, Phase::Live)
    }

    pub fn render_as(
        &self,
        mut custom_id: impl FnMut(&str) -> String,
        phase: Phase<'_>,
    ) -> Result<RenderedSurface, SurfaceError> {
        let id = |node: &Value, _| custom_id(node["id"].as_str().expect("indexed component"));
        render::message(self, id, true, phase)
    }

    pub fn apply(&mut self, envelope: &Value) -> Result<(), SurfaceError> {
        let component_update = envelope.get("updateComponents").is_some();
        let operation = if component_update {
            "updateComponents"
        } else {
            "updateDataModel"
        };
        fields(envelope, &["version", operation], &[])?;
        let data = &envelope[operation];
        if envelope["version"] != "1.0" || data["surfaceId"] != self.id {
            return Err(SurfaceError("wrong update version or surface"));
        }
        if !component_update {
            let data = fields(data, &["surfaceId", "value"], &["path"])?;
            let path = data.get("path").map(text).transpose()?.unwrap_or("/");
            return self.update_model(path, &data["value"]);
        }

        fields(data, &["surfaceId", "components"], &[])?;
        let updates = components(&data["components"])?;
        component_index(updates)?;
        let existing = component_index(&self.nodes)?;
        let mut next = self.clone();
        for node in updates {
            let id = text(&node["id"])?;
            if let Some(&index) = existing.get(id) {
                next.nodes[index] = node.clone();
            } else {
                next.nodes.push(node.clone());
            }
        }
        self.replace(next)
    }

    pub fn select(&mut self, path: &str, values: &[Value]) -> Result<(), SurfaceError> {
        if values.is_empty() {
            return Err(SurfaceError("selection must contain at least one value"));
        }
        self.update_model(path, &Value::Array(values.to_vec()))
    }

    fn update_model(&mut self, path: &str, value: &Value) -> Result<(), SurfaceError> {
        let mut next = self.clone();
        if path == "/" {
            next.model = value.clone();
        } else {
            let (parent, key) = pointer(path)?
                .rsplit_once('/')
                .ok_or(SurfaceError("invalid path"))?;
            let key = key.replace("~1", "/").replace("~0", "~");
            match next.model.pointer_mut(parent) {
                Some(Value::Object(object)) if value.is_null() => {
                    object.remove(&key);
                }
                Some(Value::Object(object)) => {
                    object.insert(key, value.clone());
                }
                Some(Value::Array(items)) => {
                    let index = key
                        .parse::<usize>()
                        .ok()
                        .filter(|&index| index < items.len() && index.to_string() == key)
                        .ok_or(SurfaceError("invalid array index"))?;
                    if value.is_null() {
                        items.remove(index);
                    } else {
                        items[index] = value.clone();
                    }
                }
                _ => {
                    return Err(SurfaceError(
                        "expected an object or array at the parent path",
                    ));
                }
            }
        }
        self.replace(next)
    }

    fn replace(&mut self, next: Self) -> Result<(), SurfaceError> {
        render::validate(&next)?;
        *self = next;
        Ok(())
    }

    fn resolve<'a>(&'a self, value: &'a Value) -> Result<&'a Value, SurfaceError> {
        if !value
            .as_object()
            .is_some_and(|obj| obj.keys().any(|key| key.starts_with('@')))
        {
            return Ok(value);
        }
        fields(value, &["@path"], &[])?;
        let path = pointer(text(&value["@path"])?)?;
        if path == "/" {
            return Ok(&self.model);
        }
        self.model
            .pointer(path)
            .ok_or(SurfaceError("missing bound field"))
    }
}

fn fields<'a>(
    value: &'a Value,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Map<String, Value>, SurfaceError> {
    let object = value
        .as_object()
        .ok_or(SurfaceError("expected an object"))?;
    if required.iter().any(|key| !object.contains_key(*key)) {
        return Err(SurfaceError("missing required field"));
    }
    if object
        .keys()
        .any(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    {
        return Err(SurfaceError("unsupported field"));
    }
    Ok(object)
}

fn components(value: &Value) -> Result<&Vec<Value>, SurfaceError> {
    value
        .as_array()
        .ok_or(SurfaceError("expected a list of components"))
}

fn component_index(nodes: &[Value]) -> Result<HashMap<&str, usize>, SurfaceError> {
    let mut indexed = HashMap::new();
    for (index, node) in nodes.iter().enumerate() {
        let id = text(&node["id"])?;
        if !node["component"].is_string() || indexed.insert(id, index).is_some() {
            return Err(SurfaceError("invalid or duplicate component"));
        }
    }
    Ok(indexed)
}

fn text(value: &Value) -> Result<&str, SurfaceError> {
    value
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or(SurfaceError("expected nonempty text"))
}

fn pointer(path: &str) -> Result<&str, SurfaceError> {
    if !path.starts_with('/')
        || path
            .split('~')
            .skip(1)
            .any(|suffix| !suffix.starts_with(['0', '1']))
    {
        return Err(SurfaceError("expected an absolute JSON Pointer"));
    }
    Ok(path)
}

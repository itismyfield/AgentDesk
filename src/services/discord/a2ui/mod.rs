//! Render the A2UI 1.0 Surface subset as Discord Components V2.

mod fence;
pub mod projection;
mod render;
pub mod store;
#[cfg(test)]
mod tests;

use serde_json::{Map, Value, json};
use std::collections::HashMap;

pub use fence::{DetectedReply, DetectedSurface, detect_surfaces};
pub use render::{Control, DiscordMessage, RenderedSurface};

pub const CATALOG: &str = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json";

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SurfaceError(&'static str);

#[derive(Clone)]
pub struct Surface {
    id: String,
    nodes: Vec<Value>,
    model: Value,
}

impl Surface {
    pub fn new(envelope: &Value) -> Result<Self, SurfaceError> {
        fields(envelope, &["version", "createSurface"], &[])?;
        let source = fields(
            &envelope["createSurface"],
            &["surfaceId", "catalogId", "components"],
            &["dataModel"],
        )?;
        if envelope["version"] != "1.0" || source["catalogId"] != CATALOG {
            return Err(SurfaceError("expected the A2UI 1.0 basic catalog"));
        }
        let surface = Self {
            id: text(&source["surfaceId"])?.to_owned(),
            nodes: components(&source["components"])?.clone(),
            model: source
                .get("dataModel")
                .cloned()
                .unwrap_or_else(|| json!({})),
        };
        render::validate(&surface)?;
        Ok(surface)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn model(&self) -> &Value {
        &self.model
    }

    pub fn snapshot(&self) -> Value {
        json!({"version": "1.0", "createSurface": {
            "surfaceId": self.id, "catalogId": CATALOG, "components": self.nodes,
            "dataModel": self.model,
        }})
    }

    /// The caller supplies a server-issued custom ID for each mounted control.
    pub fn render(
        &self,
        custom_id: impl FnMut(&str) -> String,
    ) -> Result<RenderedSurface, SurfaceError> {
        render::message(self, custom_id)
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

    /// Apply a nonempty selection to the path projected by a rendered picker.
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

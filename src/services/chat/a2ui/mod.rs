pub(crate) mod blocks;
mod chart;
pub(crate) mod control;
mod fallback;
pub(crate) mod layout;
mod surface;
mod table;
#[cfg(test)]
mod tests;

use serde_json::{Value, json};
use surface::{component_index, components, fields, pointer, text};

pub use chart::Chart;
pub use control::{Control, ModalField, ModalForm};
pub(crate) use surface::TEXT_LIMIT;
pub use surface::{CARD_BYTES, CATALOG, OPENUI, Phase, Surface, SurfaceError};

impl Surface {
    pub fn new(envelope: &Value) -> Result<Self, SurfaceError> {
        let surface = Self::parse(envelope, false)?;
        surface.layout(!surface.publication)?;
        Ok(surface)
    }

    pub fn publication(envelope: &Value) -> Result<Self, SurfaceError> {
        let surface = Self::parse(envelope, true)?;
        if surface.has_copy_button() && envelope.to_string().len() > CARD_BYTES {
            return Err(SurfaceError("card larger than 256 KB"));
        }
        Ok(surface)
    }

    fn has_copy_button(&self) -> bool {
        self.nodes
            .iter()
            .any(|node| node["component"] == "CopyButton")
    }

    pub fn posted(envelope: &Value) -> Result<Self, SurfaceError> {
        if envelope.to_string().len() > CARD_BYTES {
            return Err(SurfaceError("card larger than 256 KB"));
        }
        let surface = Self::publication(envelope)?;
        surface.layout(!surface.publication)?;
        Ok(surface)
    }

    pub fn fallback(&self) -> Result<Vec<String>, SurfaceError> {
        Ok(fallback::markdown(&self.layout(false)?))
    }

    pub fn controls(&self) -> Result<Vec<Control>, SurfaceError> {
        Ok(self
            .layout(false)?
            .mounted
            .into_iter()
            .map(|m| m.control)
            .collect())
    }

    pub fn charts(&self) -> Result<Vec<Chart>, SurfaceError> {
        Ok(self.layout(false)?.charts)
    }

    pub fn index_of(&self, component: &str) -> Option<usize> {
        self.layout(false)
            .ok()?
            .mounted
            .iter()
            .position(|m| m.node["id"] == component)
    }

    pub fn prompt_text(&self, index: usize, action: &Value) -> Option<String> {
        self.layout(!self.publication)
            .ok()?
            .prompt_text(self, index, action)
    }

    pub fn activate(
        &mut self,
        index: usize,
        selection: Option<&[String]>,
    ) -> Result<(Option<Value>, bool), SurfaceError> {
        let mounted = self
            .layout(!self.publication)?
            .mounted
            .into_iter()
            .nth(index)
            .ok_or(SurfaceError("unknown control"))?;
        let node = mounted.node;
        let close = node["oneShot"].as_bool().or(self.one_shot).unwrap_or(false);
        match (mounted.control, selection) {
            (button @ Control::Button { .. }, None) => {
                Ok((button.button_action_at(chrono::Utc::now()), close))
            }
            (Control::Copy { .. }, _) => Err(SurfaceError("copy is not an action")),
            (Control::ChoicePicker { path }, Some(values)) => {
                let submit = node["submitOnSelect"].as_bool().unwrap_or(true);
                let selected: Vec<_> = values.iter().cloned().map(Value::String).collect();
                let payload = submit.then(|| {
                    json!({"version":"1.0","action":{
                        "surfaceId":self.id,"sourceComponentId":node["id"],"name":"select",
                        "context":{"path":path,"values":selected}
                    }})
                });
                self.select(&path, &selected)?;
                Ok((payload, submit && close))
            }
            _ => Err(SurfaceError("control type mismatch")),
        }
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
        if next.has_copy_button() && next.snapshot().to_string().len() > CARD_BYTES {
            return Err(SurfaceError("card larger than 256 KB"));
        }
        next.layout(!next.publication)?;
        *self = next;
        Ok(())
    }
}

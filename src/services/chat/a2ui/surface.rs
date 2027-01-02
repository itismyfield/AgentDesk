use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

pub const OPENUI: &str = "https://openui.com/catalogs/channels";
pub(crate) const TEXT_LIMIT: usize = 4000;
pub(super) const COMPONENT_LIMIT: usize = 40;

#[derive(Clone, Copy)]
pub enum Phase<'a> {
    Live,
    Disabled,
    Refused(&'a str),
    Pressed(&'a str, usize),
}

pub const CARD_BYTES: usize = 256 * 1024;
pub const CATALOG: &str = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json";

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SurfaceError(pub(crate) &'static str);

#[derive(Clone)]
pub struct Surface {
    pub(super) catalog: &'static str,
    pub(super) publication: bool,
    pub(super) one_shot: Option<bool>,
    pub(super) id: String,
    pub(super) nodes: Vec<Value>,
    pub(super) model: Value,
}

impl Surface {
    pub(super) fn parse(envelope: &Value, publication: bool) -> Result<Self, SurfaceError> {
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
            check_flags(node)?;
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

    pub(super) fn resolve<'a>(&'a self, value: &'a Value) -> Result<&'a Value, SurfaceError> {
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

pub(super) fn fields<'a>(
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

pub(super) fn components(value: &Value) -> Result<&Vec<Value>, SurfaceError> {
    value
        .as_array()
        .ok_or(SurfaceError("expected a list of components"))
}

pub(super) fn component_index(nodes: &[Value]) -> Result<HashMap<&str, usize>, SurfaceError> {
    let mut indexed = HashMap::new();
    for (index, node) in nodes.iter().enumerate() {
        let id = text(&node["id"])?;
        if !node["component"].is_string() || indexed.insert(id, index).is_some() {
            return Err(SurfaceError("invalid or duplicate component"));
        }
    }
    Ok(indexed)
}

pub(super) fn text(value: &Value) -> Result<&str, SurfaceError> {
    value
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or(SurfaceError("expected nonempty text"))
}

pub(super) fn pointer(path: &str) -> Result<&str, SurfaceError> {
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

pub(super) fn check_flags(node: &Value) -> Result<(), SurfaceError> {
    if ["oneShot", "submitOnSelect"]
        .iter()
        .any(|key| node.get(*key).is_some_and(|v| !v.is_boolean()))
    {
        return Err(SurfaceError("invalid control flag"));
    }
    Ok(())
}

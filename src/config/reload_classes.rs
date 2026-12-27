use std::collections::BTreeMap;

use serde_json::Value;

use super::Config;

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ReloadClass {
        Live => "live",
        Restart => "restart",
        SeededAtBoot => "seeded-at-boot",
    }
    pub fn as_str(self) -> &'static str
);

#[derive(Clone, Copy)]
pub struct BootWriter {
    pub selected: &'static std::collections::BTreeSet<u64>,
    pub dormant: &'static std::collections::BTreeSet<u64>,
    pub late_adopt: bool,
}

pub type BootWriterReader = fn() -> Option<BootWriter>;

#[derive(Clone, Copy)]
pub enum Detect {
    Value,
    Custom(fn(&Config, &Config, BootWriterReader) -> bool),
    Covered,
}

pub struct FieldReload {
    pub path: &'static str,
    pub class: ReloadClass,
    pub detect: Detect,
    pub reader: &'static str,
}

pub(super) const fn row(
    path: &'static str,
    class: ReloadClass,
    reader: &'static str,
) -> FieldReload {
    custom(path, class, Detect::Value, reader)
}

pub(super) const fn custom(
    path: &'static str,
    class: ReloadClass,
    detect: Detect,
    reader: &'static str,
) -> FieldReload {
    FieldReload {
        path,
        class,
        detect,
        reader,
    }
}

mod detect;
mod table;
pub use table::FIELDS;

use ReloadClass::Live;

#[cfg(test)]
mod tests;

pub fn changed_non_live(
    old: &Config,
    new: &Config,
    boot: BootWriterReader,
) -> Vec<&'static FieldReload> {
    let values = snapshot(old).and_then(|old| Ok((old, snapshot(new)?)));
    FIELDS
        .iter()
        .filter(|field| field.class != Live)
        .filter(|field| match (field.detect, &values) {
            (Detect::Value, Ok((old_value, new_value))) => {
                values_at(old_value, field.path) != values_at(new_value, field.path)
            }
            (Detect::Value, Err(_)) => true,
            (Detect::Custom(changed), _) => changed(old, new, boot),
            (Detect::Covered, _) => false,
        })
        .collect()
}

pub fn class_of(path: &str) -> Option<ReloadClass> {
    FIELDS
        .iter()
        .find(|field| field.path == path)
        .map(|field| field.class)
}

fn snapshot(config: &Config) -> serde_json::Result<Value> {
    let mut root = serde_json::to_value(config)?;
    root["cluster"] = serde_json::to_value(&config.cluster)?;
    root["cluster"]["intake_routing"] = serde_json::to_value(&config.cluster.intake_routing)?;
    root["routines"] = serde_json::to_value(&config.routines)?;
    let tui_o = super::TuiOConfig::or_default(config.tui_o.as_ref()).resolved();
    root["tui_o"] = serde_json::to_value(&tui_o)?;
    Ok(root)
}

fn values_at<'a>(root: &'a Value, path: &str) -> BTreeMap<String, &'a Value> {
    let mut found = BTreeMap::new();
    collect(root, path.split('.'), String::new(), &mut found);
    found
}

fn collect<'a>(
    value: &'a Value,
    mut segments: std::str::Split<'_, char>,
    at: String,
    found: &mut BTreeMap<String, &'a Value>,
) {
    let Some(head) = segments.next() else {
        found.insert(at, value);
        return;
    };
    let mut descend = |key: &str, child: &'a Value| {
        collect(child, segments.clone(), format!("{at}.{key}"), found);
    };
    match (value, head) {
        (Value::Object(map), "*") => map.iter().for_each(|(k, v)| descend(k, v)),
        (Value::Array(items), "*") => items
            .iter()
            .enumerate()
            .for_each(|(i, v)| descend(&i.to_string(), v)),
        (Value::Object(map), key) => {
            if let Some(child) = map.get(key) {
                descend(key, child);
            }
        }
        (Value::Array(_), _) | (Value::Null, _) => {}
        (scalar, _) => {
            found.insert(at, scalar);
        }
    }
}

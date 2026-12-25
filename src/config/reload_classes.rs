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
pub enum Detect {
    Value,
    Custom(fn(&Config, &Config) -> bool),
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

pub fn changed_non_live(old: &Config, new: &Config) -> Vec<&'static FieldReload> {
    let values = snapshot(old).and_then(|old| Ok((old, snapshot(new)?)));
    FIELDS
        .iter()
        .filter(|field| field.class != Live)
        .filter(|field| match (field.detect, &values) {
            (Detect::Value, Ok((old_value, new_value))) => {
                values_at(old_value, field.path) != values_at(new_value, field.path)
            }
            (Detect::Value, Err(_)) => true,
            (Detect::Custom(changed), _) => changed(old, new),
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
    let mut put = |path: &[&str], value: Value| {
        let (last, parents) = path.split_last().expect("non-empty path");
        let mut at = &mut root;
        for key in parents {
            at = &mut at[*key];
        }
        at[*last] = value;
    };
    put(&["cluster"], serde_json::to_value(&config.cluster)?);
    let routing = &config.cluster;
    put(
        &["cluster", "intake_routing"],
        serde_json::to_value(&routing.intake_routing)?,
    );
    put(&["kanban"], serde_json::to_value(&config.kanban)?);
    put(&["runtime"], serde_json::to_value(&config.runtime)?);
    put(&["routines"], serde_json::to_value(&config.routines)?);
    put(&["onboarding"], serde_json::to_value(&config.onboarding)?);
    let tui_o = crate::services::tui_o::channel_policy::tui_o_of(config).resolved();
    put(&["tui_o"], serde_json::to_value(&tui_o)?);
    Ok(root)
}

fn values_at(root: &Value, path: &str) -> BTreeMap<String, Value> {
    let mut found = BTreeMap::new();
    collect(
        root,
        &path.split('.').collect::<Vec<_>>(),
        String::new(),
        &mut found,
    );
    found
}

fn collect(value: &Value, segments: &[&str], at: String, found: &mut BTreeMap<String, Value>) {
    let Some((head, rest)) = segments.split_first() else {
        found.insert(at, value.clone());
        return;
    };
    let mut descend = |key: String, child: &Value| {
        collect(child, rest, format!("{at}.{key}"), found);
    };
    match (value, *head) {
        (Value::Object(map), "*") => map.iter().for_each(|(k, v)| descend(k.clone(), v)),
        (Value::Array(items), "*") => items
            .iter()
            .enumerate()
            .for_each(|(i, v)| descend(i.to_string(), v)),
        (Value::Object(map), key) => {
            if let Some(child) = map.get(key) {
                descend(key.to_string(), child);
            }
        }
        (Value::Array(_), _) | (Value::Null, _) => {}
        (scalar, _) => {
            found.insert(at, scalar.clone());
        }
    }
}

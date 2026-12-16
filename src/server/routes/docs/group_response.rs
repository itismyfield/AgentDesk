use serde_json::{Value, json};

use super::{
    inventory::EndpointDoc,
    taxonomy::{
        GROUP_NAMES, categories_for_group, category_description, category_to_group,
        effective_category, group_description,
    },
};

pub(super) fn resolve(endpoints: &[EndpointDoc], segment: &str, flat: bool) -> Option<Value> {
    if !GROUP_NAMES.contains(&segment) {
        return None;
    }
    if flat {
        let matching: Vec<&EndpointDoc> = endpoints
            .iter()
            .filter(|endpoint| category_to_group(effective_category(endpoint)) == segment)
            .collect();
        return Some(json!({ "endpoints": matching }));
    }

    let categories: Vec<Value> = categories_for_group(endpoints, segment)
        .into_iter()
        .map(|(name, count)| {
            json!({
                "name": name,
                "description": category_description(name),
                "endpoint_count": count,
                "canonical_path": format!("/api/docs/{segment}/{name}"),
            })
        })
        .collect();
    let mut body = json!({
        "group": segment,
        "description": group_description(segment),
        "categories": categories,
    });
    if endpoints
        .iter()
        .any(|endpoint| endpoint.category == segment || effective_category(endpoint) == segment)
    {
        let canonical_path = format!("/api/docs/{}/{segment}", category_to_group(segment));
        body["name_collision"] = json!({
            "resolved_as": "group",
            "category": segment,
            "canonical_path": canonical_path,
            "next_request": format!("GET {canonical_path}"),
        });
    }
    Some(body)
}

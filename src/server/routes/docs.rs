use axum::{
    Json,
    extract::{Path, Query},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::respond::{Reply, error, ok, trimmed_nonempty};

mod group_response;
mod guides;
mod inventory;
mod taxonomy;

pub(crate) use guides::api_friction_markers_body;
use guides::guide_index;
pub(crate) use inventory::{EndpointDoc, all_endpoints};
pub(crate) use taxonomy::{
    GROUP_NAMES, categories_for_group, category_description, category_to_group, effective_category,
    endpoints_for_category, group_description,
};
use taxonomy::{canonical_category, is_canonical_category, subcategory_summaries};

const OK: StatusCode = StatusCode::OK;
const NOT_FOUND: StatusCode = StatusCode::NOT_FOUND;

#[derive(Debug, Default, Deserialize)]
pub struct ApiDocsQuery {
    pub format: Option<String>,
    pub category: Option<String>,
}

pub async fn api_docs(Query(query): Query<ApiDocsQuery>) -> Reply {
    let endpoints = all_endpoints();
    if query
        .format
        .as_deref()
        .is_some_and(|format| format.eq_ignore_ascii_case("flat"))
    {
        return ok(json!({ "endpoints": endpoints }));
    }

    if let Some(category) = trimmed_nonempty(query.category.as_deref()) {
        let category = canonical_category(category);
        let matching: Vec<&EndpointDoc> = endpoints
            .iter()
            .filter(|endpoint| effective_category(endpoint) == category)
            .collect();
        if matching.is_empty() {
            return error(NOT_FOUND, format!("unknown docs category: {category}"));
        }
        return ok(json!({
            "group": category_to_group(category),
            "category": category,
            "description": category_description(category),
            "count": matching.len(),
            "endpoints": matching,
        }));
    }

    let groups: Vec<Value> = GROUP_NAMES
        .iter()
        .map(|group| {
            let categories: Vec<&str> = categories_for_group(endpoints, group)
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            json!({
                "name": group,
                "description": group_description(group),
                "categories": categories,
            })
        })
        .collect();

    ok(json!({"groups": groups, "guides": guide_index()}))
}

fn resolve_docs_segment(segment: &str, flat: bool) -> (StatusCode, HeaderMap, Value) {
    if segment == "api-friction-markers" {
        return (OK, HeaderMap::new(), api_friction_markers_body());
    }

    let endpoints = all_endpoints();

    if let Some(body) = group_response::resolve(endpoints, segment, flat) {
        return (OK, HeaderMap::new(), body);
    }

    let canonical = if is_canonical_category(segment) {
        Some(segment)
    } else {
        endpoints
            .iter()
            .find(|endpoint| endpoint.subcategory.as_deref() == Some(segment))
            .map(|endpoint| endpoint.category.as_str())
    };

    let unknown = || {
        let body = json!({ "error": format!("unknown docs group or category: {segment}") });
        (NOT_FOUND, HeaderMap::new(), body)
    };
    let Some(canonical) = canonical else {
        return unknown();
    };

    let legacy_drilldown = segment != canonical;
    let matching: Vec<&EndpointDoc> = if legacy_drilldown {
        endpoints
            .iter()
            .filter(|endpoint| endpoint.subcategory.as_deref() == Some(segment))
            .collect()
    } else {
        endpoints
            .iter()
            .filter(|endpoint| endpoint.category == canonical)
            .collect()
    };

    if matching.is_empty() {
        return unknown();
    }

    let mut headers = HeaderMap::new();
    let group_for_category = category_to_group(segment);
    let canonical_path = format!("/api/docs/{group_for_category}/{segment}");
    if let Ok(value) = HeaderValue::from_str(&canonical_path) {
        headers.insert("X-Deprecated", value);
    }

    (
        OK,
        headers,
        json!({
            "category": segment,
            "canonical_category": canonical,
            "description": category_description(segment),
            "count": matching.len(),
            "legacy_docs_path": true,
            "deprecation": {
                "kind": "docs_route",
                "scope": "docs_path",
                "api_status": "active",
                "replacement": canonical_path.clone(),
                "sunset": Value::Null,
                "note": "Only the flat /api/docs/<category> docs URL shape is \
                         retired; the underlying API and its endpoints remain \
                         fully supported. Use `replacement` (the canonical \
                         group/category docs path) for docs. This is NOT an API \
                         deprecation — no endpoint is going away.",
            },
            "canonical_path": canonical_path,
            "subcategories": subcategory_summaries(matching.iter().copied(), canonical),
            "endpoints": matching,
        }),
    )
}

pub async fn api_docs_group_or_category(
    Path(segment): Path<String>,
    Query(query): Query<ApiDocsQuery>,
) -> impl IntoResponse {
    let flat = query
        .format
        .as_deref()
        .is_some_and(|format| format.eq_ignore_ascii_case("flat"));
    let (status, headers, body) = resolve_docs_segment(&segment, flat);
    (status, headers, Json(body))
}

pub async fn api_docs_category(Path(category): Path<String>) -> Reply {
    let (status, _headers, body) = resolve_docs_segment(&category, false);
    (status, Json(body))
}

pub async fn api_docs_group_category(Path((group, category)): Path<(String, String)>) -> Reply {
    if !GROUP_NAMES.contains(&group.as_str()) {
        return error(NOT_FOUND, format!("unknown docs group: {group}"));
    }
    if category_to_group(&category) != group.as_str() {
        return error(
            NOT_FOUND,
            format!("category {category} does not belong to group {group}"),
        );
    }

    let matching = endpoints_for_category(all_endpoints(), &category);

    if matching.is_empty() {
        return error(
            NOT_FOUND,
            format!("no endpoints documented for {group}/{category}"),
        );
    }
    ok(json!({
        "group": group,
        "category": category,
        "description": category_description(&category),
        "count": matching.len(),
        "endpoints": matching,
    }))
}

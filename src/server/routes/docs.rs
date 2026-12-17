use axum::{
    Json,
    extract::{Path, Query},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::respond::{Reply, error, ok};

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
use taxonomy::{
    canonical_category, category_summaries, is_canonical_category, subcategory_summaries,
};

const OK: StatusCode = StatusCode::OK;
const NOT_FOUND: StatusCode = StatusCode::NOT_FOUND;

// Category: ops

#[derive(Debug, Default, Deserialize)]
pub struct ApiDocsQuery {
    pub format: Option<String>,
    pub category: Option<String>,
}

/// GET /api/help — combined category summary plus detailed endpoint inventory.
pub async fn api_help() -> Reply {
    let endpoints = all_endpoints();
    ok(json!({"categories": category_summaries(endpoints), "endpoints": endpoints}))
}

/// GET /api/docs — the group hierarchy with its `guides` index, `?format=flat` for every
/// endpoint, or `?category=` for one category's endpoints.
pub async fn api_docs(Query(query): Query<ApiDocsQuery>) -> Reply {
    let endpoints = all_endpoints();
    if query
        .format
        .as_deref()
        .is_some_and(|format| format.eq_ignore_ascii_case("flat"))
    {
        return ok(json!({ "endpoints": endpoints }));
    }

    if let Some(category) = query
        .category
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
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

/// Core logic for the single-segment docs route, shared between the HTTP
/// handler and the in-process CLI helper. Returns `(status, headers, body)`.
fn resolve_docs_segment(segment: &str, flat: bool) -> (StatusCode, HeaderMap, Value) {
    if segment == "api-friction-markers" {
        return (OK, HeaderMap::new(), api_friction_markers_body());
    }

    let endpoints = all_endpoints();

    if let Some(body) = group_response::resolve(endpoints, segment, flat) {
        return (OK, HeaderMap::new(), body);
    }

    // Backward compat: legacy flat category route.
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

    // Only the flat `/api/docs/<category>` URL shape is retired, never the API itself.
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

/// GET /api/docs/{group_or_category}
///
/// Group names take precedence; summaries list categories and their canonical paths.
/// Name collisions also expose `name_collision.next_request` for category details.
///
/// Backward-compatible fallback: if the segment matches a legacy category name
/// (e.g. `admin`, `queue`, `dispatches`, `ops`, or a fine-grained sub-category
/// like `reviews`), returns the old category-detail shape with an
/// `X-Deprecated` header pointing at the new route. The body carries a
/// structured `deprecation` marker (`kind: "docs_route"`, `api_status:
/// "active"`) — this signals only that the flat docs *URL shape* is retired,
/// NOT that the category's API is deprecated (#3900). Callers should migrate to
/// `GET /api/docs/{group}/{category}`.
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

/// Back-compat shim for the in-process CLI `cmd_docs` path. Routes a single
/// category name through the legacy branch and returns the body with the
/// resolved status. Headers (including `X-Deprecated`) are dropped because
/// the CLI prints JSON only.
pub async fn api_docs_category(Path(category): Path<String>) -> Reply {
    let (status, _headers, body) = resolve_docs_segment(&category, false);
    (status, Json(body))
}

/// GET /api/docs/{group}/{category} — endpoints for one fine-grained
/// category nested under a specific group.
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Method, Request},
        routing::get,
    };
    use tower::ServiceExt;

    use super::taxonomy::CANONICAL_CATEGORIES;
    use super::*;

    #[tokio::test]
    async fn offline_guide_and_api_publish_the_same_category_endpoint_contract() {
        let router = docs_router();
        for topic in [
            "agents/agents",
            "automation/queue",
            "internal/ops",
            "internal/admin",
        ] {
            let (status, api) = request_docs_json(&router, &format!("/api/docs/{topic}")).await;
            assert_eq!(status, StatusCode::OK);
            let guide =
                crate::cli::guide::render(Some(&format!("api/{topic}")), true, "provider").unwrap();
            let offline: Value = serde_json::from_str(&guide).unwrap();
            assert_eq!(offline["endpoints"], api["endpoints"]);
        }
    }

    fn docs_router() -> Router {
        Router::new()
            .route("/api/docs/{segment}", get(api_docs_group_or_category))
            .route("/api/docs/{group}/{category}", get(api_docs_group_category))
    }

    async fn request_docs_json(router: &Router, uri: &str) -> (StatusCode, Value) {
        let (status, _, body) = request_docs_response(router, uri).await;
        (status, body)
    }

    async fn request_docs_response(router: &Router, uri: &str) -> (StatusCode, HeaderMap, Value) {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(uri)
                    .body(Body::empty())
                    .expect("build docs request"),
            )
            .await
            .expect("route docs request");
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, usize::MAX)
            .await
            .expect("read docs response");
        let body = serde_json::from_slice(&bytes).expect("decode docs response");
        (parts.status, parts.headers, body)
    }

    // Root docs routes keep their top-level JSON contract.
    #[tokio::test]
    async fn root_docs_and_help_routes_keep_top_level_contract() {
        let router = Router::new()
            .route("/api/docs", get(api_docs))
            .route("/api/help", get(api_help));

        let (status, body) = request_docs_json(&router, "/api/docs").await;
        assert_eq!(status, StatusCode::OK, "/api/docs: {body}");
        let keys: BTreeSet<&str> = body
            .as_object()
            .expect("/api/docs body must be an object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, BTreeSet::from(["groups", "guides"]));
        let groups = body["groups"].as_array().expect("groups array");
        assert_eq!(groups.len(), GROUP_NAMES.len());
        for group in groups {
            assert!(group["name"].is_string(), "group.name: {group}");
            assert!(
                group["description"].is_string(),
                "group.description: {group}"
            );
            assert!(group["categories"].is_array(), "group.categories: {group}");
        }
        assert!(body["guides"].is_array(), "guides: {}", body["guides"]);

        let (status, body) = request_docs_json(&router, "/api/help").await;
        assert_eq!(status, StatusCode::OK, "/api/help");
        let keys: BTreeSet<&str> = body
            .as_object()
            .expect("/api/help body must be an object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, BTreeSet::from(["categories", "endpoints"]));
        assert!(body["categories"].is_array());
        assert_eq!(
            body["endpoints"].as_array().map(Vec::len),
            Some(all_endpoints().len())
        );

        let (status, flat) = request_docs_json(&router, "/api/docs?format=flat").await;
        assert_eq!(status, StatusCode::OK, "{flat}");
        let endpoints = flat["endpoints"].as_array().unwrap();
        for method in ["GET", "PATCH"] {
            assert!(
                endpoints.iter().any(|endpoint| {
                    endpoint["method"] == method
                        && endpoint["path"] == "/api/campaigns/{id}/nodes/{node_id}"
                }),
                "GET /api/docs must advertise node {method}"
            );
        }
    }

    #[tokio::test]
    async fn advertised_group_category_paths_resolve_without_behavior_regressions() {
        let docs_router = docs_router();
        let endpoints = all_endpoints();
        let expected_pairs: BTreeSet<(String, String)> = GROUP_NAMES
            .iter()
            .flat_map(|group| {
                categories_for_group(endpoints, group)
                    .into_iter()
                    .map(|(category, _)| ((*group).to_owned(), category.to_owned()))
            })
            .collect();
        let mut advertised_pairs = BTreeSet::new();

        for guide in guide_index() {
            let guide_name = guide["name"].as_str().expect("guide name");
            let expected_path = guide["path"].as_str().expect("guide path");
            let (status, headers, body) = resolve_docs_segment(guide_name, false);
            let (flat_status, flat_headers, flat_body) = resolve_docs_segment(guide_name, true);
            assert_eq!(status, StatusCode::OK, "guide {guide_name}");
            assert!(headers.is_empty(), "guide {guide_name}");
            assert_eq!(body["path"], expected_path, "guide {guide_name}");
            assert_eq!(flat_status, status, "guide {guide_name}");
            assert_eq!(flat_headers, headers, "guide {guide_name}");
            assert_eq!(flat_body, body, "guide {guide_name}");
        }

        for group in GROUP_NAMES {
            let group_path = format!("/api/docs/{group}");
            let (status, headers, body) = request_docs_response(&docs_router, &group_path).await;
            assert_eq!(status, StatusCode::OK, "group {group}");
            assert!(!headers.contains_key("X-Deprecated"), "group {group}");
            assert_eq!(body["group"], group, "group {group}");
            assert!(body["description"].is_string(), "group {group}");
            let collision_path = match group {
                "agents" => Some("/api/docs/agents/agents"),
                "integrations" => Some("/api/docs/internal/integrations"),
                "internal" => Some("/api/docs/internal/internal"),
                _ => None,
            };
            if let Some(path) = collision_path {
                assert_eq!(body["name_collision"]["resolved_as"], "group");
                assert_eq!(body["name_collision"]["category"], group);
                assert_eq!(body["name_collision"]["canonical_path"], path);
                assert_eq!(
                    body["name_collision"]["next_request"],
                    format!("GET {path}")
                );
                let (status, child) = request_docs_json(&docs_router, path).await;
                assert_eq!(status, StatusCode::OK, "collision {group}");
                assert_eq!(child["category"], group);
                assert!(
                    child["endpoints"]
                        .as_array()
                        .is_some_and(|items| !items.is_empty())
                );
            } else {
                assert_eq!(body.as_object().expect("group body").len(), 3);
                assert!(body.get("name_collision").is_none(), "group {group}");
            }

            let categories = body["categories"]
                .as_array()
                .unwrap_or_else(|| panic!("group {group} must advertise categories"));
            assert!(!categories.is_empty(), "group {group}");

            for category in categories {
                let category_fields: BTreeSet<&str> = category
                    .as_object()
                    .unwrap_or_else(|| panic!("group {group} category object"))
                    .keys()
                    .map(String::as_str)
                    .collect();
                assert_eq!(
                    category_fields,
                    BTreeSet::from(["canonical_path", "description", "endpoint_count", "name",]),
                    "update this category field pin when adding fields for group {group}"
                );

                let name = category["name"]
                    .as_str()
                    .unwrap_or_else(|| panic!("group {group} category name"));
                let advertised_count = category["endpoint_count"]
                    .as_u64()
                    .unwrap_or_else(|| panic!("endpoint count for {group}/{name}"));
                assert!(category["description"].is_string(), "{group}/{name}");

                assert!(
                    advertised_pairs.insert((group.to_owned(), name.to_owned())),
                    "duplicate advertised category {group}/{name}"
                );
                let expected_path = format!("/api/docs/{group}/{name}");
                let advertised_path = category["canonical_path"]
                    .as_str()
                    .unwrap_or_else(|| panic!("canonical path for {group}/{name}"));
                assert_eq!(
                    advertised_path, expected_path,
                    "advertised child path for {group}/{name}"
                );

                let (child_status, child) = request_docs_json(&docs_router, advertised_path).await;
                assert_eq!(child_status, StatusCode::OK, "child {advertised_path}");
                assert_eq!(child["group"], group, "child {advertised_path}");
                assert_eq!(child["category"], name, "child {advertised_path}");
                assert_eq!(child["count"], advertised_count, "child {advertised_path}");
                assert!(child["description"].is_string(), "child {advertised_path}");
                assert_eq!(
                    child["endpoints"]
                        .as_array()
                        .unwrap_or_else(|| panic!("child endpoints for {advertised_path}"))
                        .len() as u64,
                    advertised_count,
                    "child {advertised_path}"
                );
            }

            let flat_path = format!("{group_path}?format=flat");
            let (status, headers, flat) = request_docs_response(&docs_router, &flat_path).await;
            assert_eq!(status, StatusCode::OK, "flat group {group}");
            assert!(!headers.contains_key("X-Deprecated"), "flat group {group}");
            let expected: Vec<&EndpointDoc> = endpoints
                .iter()
                .filter(|item| category_to_group(effective_category(item)) == group)
                .collect();
            assert!(!expected.is_empty(), "flat group {group}");
            assert_eq!(flat, json!({"endpoints": expected}), "flat group {group}");
        }

        assert_eq!(
            advertised_pairs, expected_pairs,
            "every currently emitted group/category pair must be exercised"
        );

        let legacy_segments: BTreeSet<&str> = CANONICAL_CATEGORIES
            .iter()
            .copied()
            .chain(
                endpoints
                    .iter()
                    .filter_map(|endpoint| endpoint.subcategory.as_deref()),
            )
            .filter(|segment| !GROUP_NAMES.contains(segment))
            .collect();
        let mut unresolved_legacy_canonical_paths = Vec::new();
        for segment in legacy_segments {
            let (status, headers, body) = resolve_docs_segment(segment, false);
            let expected_path = format!("/api/docs/{}/{segment}", category_to_group(segment));
            assert_eq!(status, StatusCode::OK, "legacy {segment}");
            assert_eq!(
                headers
                    .get("X-Deprecated")
                    .and_then(|value| value.to_str().ok()),
                Some(expected_path.as_str()),
                "legacy {segment}"
            );
            assert_eq!(body["legacy_docs_path"], true, "legacy {segment}");
            assert_eq!(body["canonical_path"], expected_path, "legacy {segment}");
            assert_eq!(
                body["deprecation"]["replacement"], expected_path,
                "legacy {segment}"
            );
            assert_eq!(
                body["deprecation"]["kind"], "docs_route",
                "legacy {segment}"
            );
            assert_eq!(
                body["deprecation"]["api_status"], "active",
                "legacy {segment}"
            );

            let canonical_path = body["canonical_path"]
                .as_str()
                .unwrap_or_else(|| panic!("legacy {segment} canonical path"));
            let (child_status, child) = request_docs_json(&docs_router, canonical_path).await;
            if child_status != StatusCode::OK {
                unresolved_legacy_canonical_paths.push(format!(
                    "legacy {segment} advertises {canonical_path}, which returned {child_status}"
                ));
                continue;
            }
            assert_eq!(
                child["group"],
                category_to_group(segment),
                "legacy child {canonical_path}"
            );
            assert_eq!(child["category"], segment, "legacy child {canonical_path}");
        }
        assert!(
            unresolved_legacy_canonical_paths.is_empty(),
            "every advertised legacy canonical_path must resolve through the real child route: \
             {unresolved_legacy_canonical_paths:?}"
        );
    }

    #[test]
    fn github_issue_create_docs_surface_block_on_and_auto_dispatch_capabilities() {
        let endpoints = all_endpoints();
        let endpoint = endpoints
            .iter()
            .find(|endpoint| {
                endpoint.method == "POST" && endpoint.path == "/api/github/issues/create"
            })
            .expect("POST /api/github/issues/create must be documented");

        assert!(
            !endpoint.params.contains_key("auto_dispatch"),
            "unsupported auto_dispatch must not be advertised as a public request param"
        );
        assert!(
            endpoint.params.contains_key("block_on"),
            "supported block_on dependency contract must be documented"
        );
        assert!(
            endpoint.description.contains("capabilities")
                && endpoint.description.contains("auto_dispatch")
                && endpoint.description.contains("block_on records positive"),
            "docs must explain block_on support and dry_run capability discovery: {}",
            endpoint.description
        );

        let dry_run = endpoint
            .dry_run_example
            .as_ref()
            .expect("issue create docs must include dry_run discovery example");
        assert_eq!(dry_run.status, Some(200));
        assert_eq!(dry_run.response["capabilities"]["auto_dispatch"], false);
        assert_eq!(dry_run.response["capabilities"]["block_on"], true);
        assert_eq!(
            dry_run.response["capabilities"]["unsupported_features"],
            json!(["auto_dispatch"])
        );
        assert_eq!(dry_run.response["block_on"], json!([3718]));
        assert_eq!(dry_run.response["unsupported_features"], json!([]));
    }

    #[test]
    fn discord_send_docs_include_canonical_fields_and_legacy_aliases() {
        let endpoints = all_endpoints();
        let send = endpoints
            .iter()
            .find(|endpoint| endpoint.method == "POST" && endpoint.path == "/api/discord/send")
            .expect("POST /api/discord/send must be documented");

        for param in [
            "target",
            "content",
            "channel_id",
            "message",
            "source",
            "bot",
            "X-AgentDesk-Source",
        ] {
            assert!(
                send.params.contains_key(param),
                "send docs must include {param}"
            );
        }
        assert_eq!(
            send.params
                .get("channel_id")
                .expect("channel_id alias should be documented")
                .description,
            "Alias for target=channel:<id>"
        );
        assert_eq!(
            send.params
                .get("message")
                .expect("message alias should be documented")
                .description,
            "Alias for content"
        );
        let example_body = &send
            .example
            .as_ref()
            .expect("send docs must include an example")
            .request["body"];
        assert_eq!(example_body["target"], "channel:example-id-19d-03");
        assert_eq!(example_body["content"], "hello");
        assert_eq!(example_body["source"], "operator");
        assert!(
            send.curl_example
                .as_deref()
                .expect("send docs must include a curl example")
                .contains("X-AgentDesk-Source: cli")
        );
    }

    #[test]
    fn session_termination_events_docs_include_filters_and_response_shape() {
        let endpoints = all_endpoints();
        let endpoint = endpoints
            .iter()
            .find(|endpoint| {
                endpoint.method == "GET" && endpoint.path == "/api/session-termination-events"
            })
            .expect("GET /api/session-termination-events must be documented");

        for param in ["dispatch_id", "card_id", "session_key", "limit"] {
            assert!(
                endpoint.params.contains_key(param),
                "termination event docs must include {param}"
            );
        }
        assert_eq!(
            endpoint
                .params
                .get("limit")
                .expect("limit should be documented")
                .default,
            Some(json!(50))
        );
        assert!(
            !endpoint.description.contains("TODO"),
            "termination event docs should not be a placeholder"
        );

        let event = &endpoint
            .example
            .as_ref()
            .expect("termination event docs must include an example")
            .response["events"][0];
        assert_eq!(event["tmux_alive"], false);
        assert_eq!(event["last_offset"], Value::Null);
        assert_eq!(event["created_at"], "2026-05-16T04:15:48.151Z");
    }
}

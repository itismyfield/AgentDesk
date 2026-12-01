use axum::{
    Json,
    extract::{Path, Query},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[cfg(not(feature = "test-support"))]
mod group_response;
#[cfg(feature = "test-support")]
pub mod group_response;
#[cfg(not(feature = "test-support"))]
mod guides;
#[cfg(feature = "test-support")]
pub mod guides;
#[cfg(not(feature = "test-support"))]
mod inventory;
#[cfg(feature = "test-support")]
pub mod inventory;
#[cfg(not(feature = "test-support"))]
mod taxonomy;
#[cfg(feature = "test-support")]
pub mod taxonomy;

#[cfg(test)]
mod snapshot_tests;

use guides::{api_friction_markers_body, card_lifecycle_ops_body, guide_index};
use inventory::{EndpointDoc, all_endpoints};
use taxonomy::{
    GROUP_NAMES, canonical_category, categories_for_group, category_description,
    category_summaries, category_to_group, effective_category, group_description,
    is_canonical_category, subcategory_summaries,
};

// Keep coverage constants visible at `crate::server::routes::docs::*` while
// their bodies live in focused child modules.
#[allow(unused_imports)]
pub(crate) use guides::{API_FRICTION_MARKERS_LAST_REFRESHED, CARD_LIFECYCLE_OPS_LAST_REFRESHED};

// Category: ops

#[derive(Debug, Default, Deserialize)]
pub struct ApiDocsQuery {
    pub format: Option<String>,
    pub category: Option<String>,
}

/// GET /api/help — combined category summary plus detailed endpoint inventory.
pub async fn api_help() -> (StatusCode, Json<Value>) {
    let endpoints = all_endpoints();
    (
        StatusCode::OK,
        Json(json!({
            "categories": category_summaries(endpoints),
            "endpoints": endpoints,
        })),
    )
}

/// GET /api/docs — #1063 hierarchical response.
///
/// Default response is the new 8-group hierarchy:
/// ```json
/// { "groups": [ { "name": "runtime", "description": "...",
///                 "categories": ["dispatches", "sessions", ...] }, ... ] }
/// ```
///
/// When `?format=flat` is passed, returns the full flat endpoint list
/// (preserved for backward-compatible tooling and the endpoint-coverage
/// contract tests).
///
/// #1443 also surfaces a `guides` array so callers discover the
/// long-form decision-tree pages (e.g. card-lifecycle-ops) without having
/// to read source.
pub async fn api_docs(Query(query): Query<ApiDocsQuery>) -> (StatusCode, Json<Value>) {
    let endpoints = all_endpoints();
    if query
        .format
        .as_deref()
        .is_some_and(|format| format.eq_ignore_ascii_case("flat"))
    {
        return (StatusCode::OK, Json(json!({ "endpoints": endpoints })));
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
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": format!("unknown docs category: {category}") })),
            );
        }
        return (
            StatusCode::OK,
            Json(json!({
                "group": category_to_group(category),
                "category": category,
                "description": category_description(category),
                "count": matching.len(),
                "endpoints": matching,
            })),
        );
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

    (
        StatusCode::OK,
        Json(json!({
            "groups": groups,
            "guides": guide_index(),
        })),
    )
}

/// Core logic for the single-segment docs route, shared between the HTTP
/// handler and the in-process CLI helper. Returns `(status, headers, body)`.
macro_rules! __adk_probe_item_131_1 {
    ($__vis0:vis) => {
$__vis0 fn resolve_docs_segment(segment: &str, flat: bool) -> (StatusCode, HeaderMap, Value) {
    // #1443: long-form guide pages take precedence over group/category
    // resolution so callers can reach `/api/docs/card-lifecycle-ops` (etc.)
    // through the same single-segment route used by the rest of the docs
    // tree. Guides ignore the `?format=flat` switch — there is no endpoint
    // list to flatten.
    if segment == "card-lifecycle-ops" {
        let _ = flat;
        return (StatusCode::OK, HeaderMap::new(), card_lifecycle_ops_body());
    }
    if segment == "api-friction-markers" {
        let _ = flat;
        return (
            StatusCode::OK,
            HeaderMap::new(),
            api_friction_markers_body(),
        );
    }

    let endpoints = all_endpoints();

    if let Some(body) = group_response::resolve(endpoints, segment, flat) {
        return (StatusCode::OK, HeaderMap::new(), body);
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

    let Some(canonical) = canonical else {
        return (
            StatusCode::NOT_FOUND,
            HeaderMap::new(),
            json!({ "error": format!("unknown docs group or category: {segment}") }),
        );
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
        return (
            StatusCode::NOT_FOUND,
            HeaderMap::new(),
            json!({ "error": format!("unknown docs group or category: {segment}") }),
        );
    }

    // #3900: emit a *docs-route* retirement hint pointing at the new
    // /group/category route. The thing being retired is the flat
    // `/api/docs/<category>` URL *shape* — NOT the API or its endpoints, which
    // remain fully supported. The previous bare `"deprecated": true` flag was
    // routinely misread (by operators and other agents) as "this category's
    // API is deprecated", so the marker is now structured and explicitly
    // scoped: `deprecation.kind = "docs_route"` and `api_status = "active"`
    // make it unambiguous, and `replacement`/`sunset` carry the migration
    // metadata a consumer needs to act on it.
    let mut headers = HeaderMap::new();
    let group_for_category = category_to_group(segment);
    let canonical_path = format!("/api/docs/{group_for_category}/{segment}");
    if let Ok(value) = HeaderValue::from_str(&canonical_path) {
        // Standard route-migration hint header; carries the canonical docs path
        // a caller should switch to. It signals docs-URL retirement only.
        headers.insert("X-Deprecated", value);
    }

    (
        StatusCode::OK,
        headers,
        json!({
            "category": segment,
            "canonical_category": canonical,
            "description": category_description(segment),
            "count": matching.len(),
            // Flags ONLY the legacy flat docs URL shape, never the API.
            "legacy_docs_path": true,
            // Disambiguated, self-describing deprecation marker (#3900).
            "deprecation": {
                // What is deprecated: the docs URL shape, not the API surface.
                "kind": "docs_route",
                "scope": "docs_path",
                // The underlying API/category is fully supported — read this,
                // not `kind`, if all you care about is endpoint availability.
                "api_status": "active",
                // Where to go instead: the canonical group/category docs path.
                "replacement": canonical_path.clone(),
                // No scheduled removal of this docs route.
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
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_131_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_131_1!(pub);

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
pub async fn api_docs_category(Path(category): Path<String>) -> (StatusCode, Json<Value>) {
    let (status, _headers, body) = resolve_docs_segment(&category, false);
    (status, Json(body))
}

/// GET /api/docs/{group}/{category} — endpoints for one fine-grained
/// category nested under a specific group.
pub async fn api_docs_group_category(
    Path((group, category)): Path<(String, String)>,
) -> (StatusCode, Json<Value>) {
    if !GROUP_NAMES.contains(&group.as_str()) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("unknown docs group: {group}") })),
        );
    }

    if category_to_group(&category) != group.as_str() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": format!("category {category} does not belong to group {group}")
            })),
        );
    }

    let endpoints = all_endpoints();
    let mut matching: Vec<&EndpointDoc> = endpoints
        .iter()
        .filter(|endpoint| effective_category(endpoint) == category.as_str())
        .collect();

    // A canonical legacy category can be an aggregate whose endpoints all use
    // finer effective categories (for example `admin`). Preserve the normal
    // child-category result whenever it exists, and only then use the aggregate.
    if matching.is_empty() && is_canonical_category(&category) {
        matching = endpoints
            .iter()
            .filter(|endpoint| endpoint.category == category.as_str())
            .collect();
    }

    if matching.is_empty() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": format!("no endpoints documented for {group}/{category}")
            })),
        );
    }

    (
        StatusCode::OK,
        Json(json!({
            "group": group,
            "category": category,
            "description": category_description(&category),
            "count": matching.len(),
            "endpoints": matching,
        })),
    )
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", macro_export)]
macro_rules! __adk_upper_server_routes_docs_tests {
    () => {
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

    pub(super) fn docs_router() -> Router {
        Router::new()
            .route("/api/docs/{segment}", get(api_docs_group_or_category))
            .route("/api/docs/{group}/{category}", get(api_docs_group_category))
    }

    pub(super) async fn request_docs_json(router: &Router, uri: &str) -> (StatusCode, Value) {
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
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read docs response");
        let body = serde_json::from_slice(&bytes).expect("decode docs response");
        (status, body)
    }

    #[test]
    fn release_source_docs_show_observed_partial_and_unobserved_shapes() {
        let endpoints = all_endpoints();
        let endpoint = endpoints
            .iter()
            .find(|endpoint| endpoint.method == "GET" && endpoint.path == "/api/health")
            .expect("GET /api/health must be documented");
        let observed = &endpoint
            .example
            .as_ref()
            .expect("observed example")
            .response["release_source"];
        assert!(observed["generated_at"].is_string());
        assert!(observed["deployed_repo_head"].is_string());
        // #5071 T1 S8-1r2: #5262's "clean" condition is now a documented field.
        assert_eq!(observed["deployed_repo_dirty"], "false");

        let unobserved = &endpoint
            .error_example
            .as_ref()
            .expect("unobserved example")
            .response["release_source"];
        assert_eq!(unobserved["observation_status"], "unobserved");
        assert_eq!(unobserved["generated_at"], "2026-08-12T00:00:00Z");
        assert_eq!(
            unobserved["observation_failures"],
            json!([
                "repo_head_missing",
                "latest_postgres_migration_missing",
                "repo_dirty_missing"
            ])
        );
        assert!(unobserved.get("deployed_repo_head").is_none());
        assert!(
            unobserved
                .get("deployed_latest_postgres_migration")
                .is_none()
        );
        assert!(unobserved.get("deployed_repo_dirty").is_none());

        let detail = endpoints
            .iter()
            .find(|endpoint| endpoint.method == "GET" && endpoint.path == "/api/health/detail")
            .expect("GET /api/health/detail must be documented");
        let partial = &detail.example.as_ref().expect("partial example").response["release_source"];
        assert_eq!(partial["observation_status"], "partial");
        assert!(partial["deployed_repo_head"].is_string());
        assert_eq!(
            partial["observation_failures"],
            json!(["latest_postgres_migration_missing"])
        );
        assert!(partial.get("deployed_latest_postgres_migration").is_none());
        assert_eq!(partial["deployed_repo_dirty"], "false");
    }

    #[test]
    fn kanban_assign_docs_expose_assignment_and_partial_transition_results() {
        let endpoints = all_endpoints();

        for (method, path) in [
            ("POST", "/api/kanban-cards/assign-issue"),
            ("POST", "/api/kanban-cards/{id}/assign"),
        ] {
            let endpoint = endpoints
                .iter()
                .find(|endpoint| endpoint.method == method && endpoint.path == path)
                .unwrap_or_else(|| panic!("{method} {path} must be documented"));

            assert!(
                endpoint.description.contains("Assignment is guaranteed")
                    && endpoint.description.contains("response.transition"),
                "{method} {path} must describe assignment/transition partial-success semantics: {}",
                endpoint.description
            );

            let happy = endpoint
                .example
                .as_ref()
                .unwrap_or_else(|| panic!("{method} {path} must include a happy example"));
            assert_eq!(happy.response["assignment"]["ok"], true);
            assert_eq!(happy.response["transition"]["ok"], true);
            assert!(
                happy.response["transition"]["error"].is_null(),
                "{method} {path} success example must keep transition.error null"
            );

            let partial = endpoint
                .partial_success_example
                .as_ref()
                .unwrap_or_else(|| {
                    panic!("{method} {path} must include a partial-success example")
                });
            assert_eq!(partial.status, Some(200));
            assert_eq!(partial.scenario.as_deref(), Some("partial_success"));
            assert_eq!(partial.response["assignment"]["ok"], true);
            assert_eq!(partial.response["transition"]["ok"], false);
            assert_eq!(
                partial.response["transition"]["next_action"],
                "inspect_transition_error"
            );
            assert!(
                partial.response["transition"]["failed_step"].is_string(),
                "{method} {path} partial-success example must identify failed_step"
            );
            assert!(
                partial.response["transition"]["error"]
                    .as_str()
                    .is_some_and(|message| !message.is_empty()),
                "{method} {path} partial-success example must include transition.error"
            );
        }
    }

    #[test]
    fn dispatch_docs_include_patch_lifecycle_and_cancel_contract() {
        let endpoints = all_endpoints();

        let patch = endpoints
            .iter()
            .find(|endpoint| endpoint.method == "PATCH" && endpoint.path == "/api/dispatches/{id}")
            .expect("PATCH /api/dispatches/{id} must be documented");
        assert!(
            patch.description.contains("Allowed status values")
                && patch
                    .description
                    .contains("already-terminal dispatches return 409")
                && patch
                    .description
                    .contains("allowed_from is a status precondition")
                && patch.description.contains("result_summary")
                && patch.description.contains("completed_at"),
            "PATCH dispatch docs must describe lifecycle response semantics: {}",
            patch.description
        );
        let status = patch
            .params
            .get("status")
            .expect("PATCH dispatch docs must include status body param");
        assert_eq!(status.location, "body");
        assert_eq!(
            status.enum_values.as_deref().expect("status enum values"),
            ["pending", "dispatched", "completed", "cancelled", "failed"]
        );
        let response = &patch
            .example
            .as_ref()
            .expect("PATCH dispatch docs must include a response example")
            .response;
        assert_eq!(response["dispatch"]["result_summary"], "done");
        assert!(response["dispatch"]["updated_at"].is_string());
        assert!(response["dispatch"]["completed_at"].is_string());
        assert_eq!(
            patch
                .error_example
                .as_ref()
                .and_then(|example| example.status),
            Some(409)
        );
        let error_response = &patch
            .error_example
            .as_ref()
            .expect("PATCH dispatch docs must include an error response example")
            .response;
        assert_eq!(error_response["dispatch_id"], "dispatch-1");
        assert!(
            error_response["error"]
                .as_str()
                .is_some_and(|message| message.contains("cannot be completed")),
            "PATCH dispatch docs must show terminal completion conflict: {error_response}"
        );

        let cancel = endpoints
            .iter()
            .find(|endpoint| {
                endpoint.method == "POST" && endpoint.path == "/api/dispatches/{id}/cancel"
            })
            .expect("POST /api/dispatches/{id}/cancel must be documented");
        assert_eq!(effective_category(cancel), "dispatches");
        assert!(
            cancel.description.contains("pending or dispatched")
                && cancel.description.contains("active turn")
                && cancel
                    .description
                    .contains("Terminal dispatches return 409"),
            "cancel dispatch docs must describe active/terminal lifecycle semantics: {}",
            cancel.description
        );
        assert_eq!(
            cancel
                .example
                .as_ref()
                .expect("cancel dispatch docs must include example")
                .response["ok"],
            true
        );
        assert_eq!(
            cancel
                .error_example
                .as_ref()
                .and_then(|example| example.status),
            Some(409)
        );

        let delivery_events = endpoints
            .iter()
            .find(|endpoint| {
                endpoint.method == "GET" && endpoint.path == "/api/dispatches/{id}/events"
            })
            .expect("GET /api/dispatches/{id}/events must be documented");
        assert_eq!(effective_category(delivery_events), "dispatches");
        assert!(
            delivery_events.description.contains("newest-first")
                && delivery_events.description.contains("typed delivery table")
                && delivery_events.description.contains("never reads kv_meta"),
            "delivery event docs must describe typed read-only semantics: {}",
            delivery_events.description
        );
        assert_eq!(
            delivery_events
                .example
                .as_ref()
                .expect("delivery event docs must include example")
                .response["events"][0]["status"],
            "sent"
        );
    }

    #[test]
    fn api_friction_marker_guide_is_indexed_and_describes_collection() {
        let guides = guide_index();
        assert!(guides.iter().any(|guide| {
            guide["name"] == "api-friction-markers"
                && guide["path"] == "/api/docs/api-friction-markers"
        }));

        let body = api_friction_markers_body();
        assert_eq!(body["marker_prefix"], "API_FRICTION:");
        assert_eq!(
            body["schema"]["required"]["endpoint"],
            "HTTP endpoint or API surface, for example PATCH /api/dispatches/{id}"
        );
        let body_text = body.to_string();
        assert!(body_text.contains("api_friction_events"));
        assert!(body_text.contains("api_friction_issues"));
        assert!(body_text.contains("Memento"));
        assert!(body_text.contains("API_FRICTION:"));

        let (status, _headers, routed) = resolve_docs_segment("api-friction-markers", false);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(routed["path"], "/api/docs/api-friction-markers");
    }

    #[test]
    fn legacy_flat_category_marks_docs_route_retirement_not_api_deprecation() {
        // #3900: the flat /api/docs/<category> route is a *docs URL shape*
        // retirement, not an API deprecation. A consumer must be able to tell
        // the two apart from the response body alone.
        let (status, headers, body) = resolve_docs_segment("dispatches", false);
        assert_eq!(status, StatusCode::OK);

        let canonical_path = "/api/docs/runtime/dispatches";
        // Route-migration header still points at the canonical docs path.
        assert_eq!(
            headers
                .get("X-Deprecated")
                .and_then(|value| value.to_str().ok()),
            Some(canonical_path)
        );

        // The ambiguous bare `deprecated: true` flag (which read as "this
        // category's API is deprecated") is gone; the marker is now scoped to
        // the docs path only.
        assert!(
            body.get("deprecated").is_none(),
            "ambiguous bare `deprecated` flag must not be served at category level"
        );
        assert_eq!(body["legacy_docs_path"], true);

        // Structured marker lets a consumer distinguish docs-route retirement
        // from API deprecation without guessing.
        let deprecation = &body["deprecation"];
        assert_eq!(deprecation["kind"], "docs_route");
        assert_eq!(deprecation["scope"], "docs_path");
        // The underlying API is explicitly still active — endpoints are NOT
        // going away.
        assert_eq!(deprecation["api_status"], "active");
        // `replacement` (what to use instead) is present and matches the
        // canonical docs path surfaced elsewhere in the body + header.
        assert_eq!(deprecation["replacement"], canonical_path);
        assert_eq!(body["canonical_path"], canonical_path);
        // `sunset` metadata is present (null = no scheduled removal).
        assert!(
            deprecation
                .as_object()
                .is_some_and(|map| map.contains_key("sunset")),
            "sunset metadata field must be present"
        );
        assert!(deprecation["sunset"].is_null());
        assert!(
            deprecation["note"]
                .as_str()
                .is_some_and(|note| note.contains("NOT an API deprecation")),
            "note must spell out that the API itself is not deprecated"
        );

        // None of the category's actual endpoints carry an API-level
        // deprecation flag.
        for endpoint in body["endpoints"].as_array().expect("endpoints array") {
            assert!(
                endpoint.get("deprecated").is_none(),
                "no dispatches endpoint should be advertised as API-deprecated"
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
            let (status, headers, body) = resolve_docs_segment(group, false);
            assert_eq!(status, StatusCode::OK, "group {group}");
            assert!(headers.is_empty(), "group {group}");
            assert_eq!(body["group"], group, "group {group}");
            assert!(body["description"].is_string(), "group {group}");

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

            let (flat_status, flat_headers, flat_body) = resolve_docs_segment(group, true);
            assert_eq!(flat_status, StatusCode::OK, "flat group {group}");
            assert!(flat_headers.is_empty(), "flat group {group}");
            let flat = flat_body
                .as_object()
                .unwrap_or_else(|| panic!("flat group {group} body"));
            assert_eq!(flat.len(), 1, "flat group {group}");
            assert!(
                flat.get("endpoints")
                    .and_then(Value::as_array)
                    .is_some_and(|endpoints| !endpoints.is_empty()),
                "flat group {group}"
            );

            let flat_path = format!("/api/docs/{group}?format=flat");
            let (routed_flat_status, routed_flat_body) =
                request_docs_json(&docs_router, &flat_path).await;
            assert_eq!(routed_flat_status, flat_status, "routed flat group {group}");
            assert_eq!(routed_flat_body, flat_body, "routed flat group {group}");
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
        assert_eq!(dry_run.response["capabilities"]["allow_duplicate"], true);
        assert_eq!(
            dry_run.response["capabilities"]["duplicate_candidate_status"],
            409
        );
        let allow_duplicate = endpoint
            .params
            .get("allow_duplicate")
            .expect("duplicate override must be documented");
        assert!(!allow_duplicate.required);
        assert_eq!(allow_duplicate.default, Some(json!(false)));
        assert_eq!(
            dry_run.response["duplicate_check"],
            json!({"outcome": "not_run", "reason": "dry_run"})
        );
        let duplicate = endpoint
            .error_example
            .as_ref()
            .expect("duplicate candidate response must be documented");
        assert_eq!(duplicate.status, Some(409));
        assert_eq!(duplicate.response["code"], "duplicate_candidate");
        assert_eq!(duplicate.response["created"], false);
        assert_eq!(duplicate.response["candidate"]["probability"], 0.8);
        assert_eq!(duplicate.response["retry"]["allow_duplicate"], true);
        assert!(
            endpoint
                .description
                .contains("creates no issue, kanban card, or announcement")
        );
        assert!(
            endpoint
                .description
                .contains("Off or NoAnswer continues creation")
        );
        assert_eq!(
            dry_run.response["capabilities"]["unsupported_features"],
            json!(["auto_dispatch"])
        );
        assert_eq!(dry_run.response["block_on"], json!([3718]));
        assert_eq!(dry_run.response["unsupported_features"], json!([]));
    }

    #[test]
    fn auto_queue_docs_surface_slot_recovery_identifiers() {
        let endpoints = all_endpoints();
        let find = |method: &str, path: &str| {
            endpoints
                .iter()
                .find(|endpoint| endpoint.method == method && endpoint.path == path)
                .unwrap_or_else(|| panic!("{method} {path} must be documented"))
        };

        let status = find("GET", "/api/queue/status");
        assert!(
            status
                .description
                .contains("diagnostics.slot_invariant_violations"),
            "status docs must describe slot invariant recovery diagnostics"
        );
        assert!(
            status
                .description
                .contains("diagnostics.entry_dispatch_delivery_mismatches")
                && status
                    .description
                    .contains("diagnostics.run_timeout_overruns"),
            "status docs must describe delivery split-brain and timeout diagnostics"
        );
        assert!(
            status.description.contains("entry_ids")
                && status.description.contains("dispatch_ids")
                && status
                    .description
                    .contains("/api/queue/slots/{agent_id}/{slot_index}/rebind"),
            "status docs must expose actionable identifiers and repair endpoints"
        );

        let rebind = find("POST", "/api/queue/slots/{agent_id}/{slot_index}/rebind");
        assert_eq!(
            rebind
                .params
                .get("run_id")
                .expect("rebind docs must include run_id")
                .required,
            true
        );
        assert_eq!(
            rebind
                .params
                .get("thread_group")
                .expect("rebind docs must include thread_group")
                .required,
            true
        );
        assert_eq!(
            rebind
                .example
                .as_ref()
                .expect("rebind docs must include an example")
                .response["rebound"],
            true
        );

        let sessions = find("GET", "/api/dispatched-sessions");
        let session = &sessions
            .example
            .as_ref()
            .expect("dispatched-sessions docs must include an example")
            .response["sessions"][0];
        assert_eq!(session["auto_queue_entry_id"], "entry-1");
        assert_eq!(session["auto_queue_run_id"], "run-1");
        assert_eq!(session["auto_queue_slot_index"], 0);
        assert_eq!(
            session["recovery_identifiers"]["auto_queue_thread_group"],
            0
        );
    }

    #[test]
    fn prompt_manifest_retention_docs_surface_boot_snapshot_semantics() {
        let endpoints = all_endpoints();
        let retention = endpoints
            .iter()
            .find(|endpoint| {
                endpoint.method == "GET" && endpoint.path == "/api/prompt-manifest/retention"
            })
            .expect("GET /api/prompt-manifest/retention must be documented");

        assert_eq!(effective_category(retention), "monitoring");
        assert!(
            retention
                .description
                .contains("boot-time retention config snapshot")
        );
        assert!(retention.description.contains("require process restart"));
        let response = &retention
            .example
            .as_ref()
            .expect("retention docs must include an example")
            .response;
        assert_eq!(response["restart_required_for_config_changes"], true);
        assert_eq!(response["config_applied_at"], "boot");
        assert_eq!(response["config_source"], "agentdesk.yaml boot snapshot");
        assert_eq!(response["hot_reload"], false);
    }

    #[test]
    fn kanban_response_contracts_document_stable_fields() {
        let endpoints = all_endpoints();
        let find = |method: &str, path: &str| {
            endpoints
                .iter()
                .find(|endpoint| endpoint.method == method && endpoint.path == path)
                .unwrap_or_else(|| panic!("{method} {path} must be documented"))
        };

        let assign = find("POST", "/api/kanban-cards/{id}/assign");
        let assign_response = &assign
            .example
            .as_ref()
            .expect("assign docs must include a response example")
            .response;
        assert_eq!(assign_response["assignment"]["ok"], true);
        assert_eq!(assign_response["assignment"]["agent_id"], "ch-td");
        assert_eq!(assign_response["transition"]["target_status"], "requested");
        assert_eq!(
            assign_response["transition"]["next_action"],
            "none_required"
        );
        assert!(assign_response["transition"]["error"].is_null());

        for path in [
            "/api/kanban-cards/{id}/retry",
            "/api/kanban-cards/{id}/redispatch",
        ] {
            let endpoint = find("POST", path);
            let response = &endpoint
                .example
                .as_ref()
                .unwrap_or_else(|| panic!("{path} docs must include a response example"))
                .response;
            assert!(response.get("card").is_some(), "{path} must document card");
            assert!(
                response.get("new_dispatch_id").is_some(),
                "{path} must document new_dispatch_id"
            );
            assert!(
                response.get("cancelled_dispatch_id").is_some(),
                "{path} must document cancelled_dispatch_id"
            );
            assert_eq!(
                response["next_action"], "none_required",
                "{path} must document next_action"
            );
        }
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
    };
}
#[cfg(test)]
__adk_upper_server_routes_docs_tests!();

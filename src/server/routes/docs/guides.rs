use serde_json::{Value, json};

/// #1549 — marker contract guide for structured API-friction reporting.
pub(crate) const API_FRICTION_MARKERS_LAST_REFRESHED: &str =
    "Last refreshed: 2026-05-03 against main @ 91bc116a (#1549)";

/// #1443 list of long-form guide pages exposed under `/api/docs/...`.
pub(super) fn guide_index() -> Vec<Value> {
    vec![json!({
        "name": "api-friction-markers",
        "title": "API Friction Marker Guide",
        "path": "/api/docs/api-friction-markers",
        "summary": "Marker schema and collection path for API_FRICTION reports emitted when /api docs are missing or misleading.",
    })]
}

pub(super) fn api_friction_markers_body() -> Value {
    json!({
        "title": "API Friction Marker Guide",
        "path": "/api/docs/api-friction-markers",
        "last_refreshed": API_FRICTION_MARKERS_LAST_REFRESHED,
        "purpose": "Capture structured reports when an agent had to infer, trial-and-error, or bypass a missing/misleading /api docs contract. The marker is for docs/API friction only; it is not a replacement for normal task output.",
        "marker_prefix": "API_FRICTION:",
        "schema": {
            "required": {
                "endpoint": "HTTP endpoint or API surface, for example GET /api/agents",
                "friction_type": "Short category such as missing-docs, wrong-schema, or docs-bypass",
                "summary": "One-sentence friction summary"
            },
            "optional": {
                "workaround": "What the agent had to do instead",
                "suggested_fix": "Concrete docs/API improvement",
                "docs_category": "Fine-grained docs category such as agents or sessions",
                "keywords": ["Extra grouping/search terms"]
            },
            "aliases": {
                "surface": "endpoint",
                "type": "friction_type",
                "frictionType": "friction_type",
                "workaround_method": "workaround",
                "suggestedFix": "suggested_fix",
                "docsCategory": "docs_category"
            }
        },
        "example": "API_FRICTION: {\"endpoint\":\"GET /api/agents\",\"friction_type\":\"missing-docs\",\"summary\":\"agent docs omitted response fields\",\"workaround\":\"read source to check the response\",\"suggested_fix\":\"document status/result response fields in /api/docs/agents/agents\",\"docs_category\":\"agents\"}",
        "collection_flow": [
            "Turn bridge scans final and late turn output for lines beginning with API_FRICTION:.",
            "Valid JSON markers are stripped from the delivered response, normalized, fingerprinted by endpoint + friction_type, and inserted into api_friction_events.",
            "When Memento is configured, the same event is stored under topic api-friction with workspace-scoped context.",
            "Native maintenance aggregates repeated fingerprints and creates one GitHub issue per unreported pattern."
        ],
        "operator_queries": [
            "SELECT endpoint, friction_type, COUNT(*) FROM api_friction_events GROUP BY 1,2 ORDER BY COUNT(*) DESC;",
            "SELECT fingerprint, issue_url, last_error FROM api_friction_issues ORDER BY updated_at DESC;"
        ],
        "constraints": [
            "Emit at most one marker per distinct docs/API gap in a turn.",
            "Do not include secrets, tokens, private prompt content, or full transcripts.",
            "Do not use DB direct writes as the workaround unless the task explicitly required DB repair; prefer canonical /api endpoints first."
        ],
        "source_of_truth": "docs/source-of-truth.md#api_friction-markers"
    })
}

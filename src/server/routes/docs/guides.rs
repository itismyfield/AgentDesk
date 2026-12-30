use serde_json::{Value, json};

pub(crate) const API_FRICTION_MARKERS_LAST_REFRESHED: &str =
    "Last refreshed: 2026-05-03 against main @ 91bc116a (#1549)";

pub(super) fn guide_index() -> Vec<Value> {
    vec![json!({
        "name": "api-friction-markers",
        "title": "API Friction Marker Guide",
        "path": "/api/docs/api-friction-markers",
        "summary": "Marker schema and collection path for API_FRICTION reports emitted when /api docs are missing or misleading.",
    })]
}

pub(crate) fn api_friction_markers_body() -> Value {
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
            "Valid JSON markers are stored once per turn and normalized endpoint plus friction_type. Malformed markers remain visible and produce a warning.",
            "The first report triggers one public GitHub issue per pattern. Later reports share its link. Pending reports are checked again at leader startup and every five minutes."
        ],
        "constraints": [
            "Emit at most one marker per distinct docs/API gap in a turn.",
            "Do not include secrets, tokens, private prompt content, or full transcripts.",
            "Do not use DB direct writes as the workaround unless the task explicitly required DB repair; prefer canonical /api endpoints first."
        ],
        "source_of_truth": "docs/source-of-truth.md#api_friction-markers"
    })
}

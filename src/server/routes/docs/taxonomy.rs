use serde::Serialize;
use std::collections::BTreeMap;

use super::inventory::EndpointDoc;

#[derive(Debug, Clone, Serialize)]
pub(super) struct SubcategorySummary<'a> {
    pub(super) name: &'a str,
    pub(super) count: usize,
    pub(super) description: &'static str,
}

pub(super) const CANONICAL_CATEGORIES: [&str; 7] = [
    "agents",
    "dispatches",
    "queue",
    "routines",
    "ops",
    "integrations",
    "admin",
];

pub(super) fn canonical_category(category: &str) -> &'static str {
    match category {
        "agents" => "agents",
        "dispatches" | "dispatched-sessions" | "internal" | "sessions" => "dispatches",
        "campaigns" | "projects" | "queue" => "queue",
        "routines" => "routines",
        "analytics" | "auth" | "cluster" | "docs" | "health" | "monitoring" | "stats"
        | "provider-cli" | "claude-accounts" => "ops",
        "discord" | "github" | "personal" => "integrations",
        "memory" | "onboarding" | "settings" | "skills" => "admin",
        _ => "ops",
    }
}

pub(super) fn is_canonical_category(category: &str) -> bool {
    CANONICAL_CATEGORIES.contains(&category)
}

// ---------------------------------------------------------------------------
// #1063 — 8-group hierarchical docs taxonomy.
//
// The hierarchy is:
//   GET /api/docs                     -> { groups: [{name, description, categories: [names]}] }
//   GET /api/docs/{group}             -> { group, categories: [{name, description, endpoint_count, canonical_path}] }
//   GET /api/docs/{group}/{category}  -> { group, category, endpoints: [full endpoint docs] }

pub(crate) const GROUP_NAMES: [&str; 7] = [
    "runtime",
    "agents",
    "integrations",
    "automation",
    "config",
    "observability",
    "internal",
];

/// Maps a fine-grained endpoint category (the value stored on
/// `EndpointDoc.subcategory` when present, otherwise `EndpointDoc.category`)
/// to its owning top-level group.
pub(crate) fn category_to_group(category: &str) -> &'static str {
    match category {
        "dispatches" | "dispatched-sessions" | "sessions" => "runtime",
        // agents — agents, agent-setup, roles
        "agents" => "agents",
        // integrations — discord, github, provider, mcp
        "discord" | "github" | "personal" => "integrations",
        "campaigns" | "projects" | "queue" | "routines" => "automation",
        // config — settings, onboarding, knowledge, source-of-truth, skills, memory
        "settings" | "onboarding" | "skills" | "memory" => "config",
        // observability — analytics, metrics, events, slo, diagnostics,
        // monitoring, stats, health, auth
        "analytics" | "cluster" | "monitoring" | "stats" | "health" | "auth" => "observability",
        // internal — debug, testing, internal endpoints, docs discovery
        "internal" | "docs" => "internal",
        _ => "internal",
    }
}

/// Short human-readable description for one of the top-level groups.
pub(crate) fn group_description(group: &str) -> &'static str {
    match group {
        "runtime" => "Turns, sessions, and server lifecycle surfaces.",
        "agents" => "Agent registry, turn control, setup wizard, and role metadata.",
        "integrations" => "Discord, GitHub, and provider/MCP integration entrypoints.",
        "automation" => "Campaigns and routines.",
        "config" => {
            "Settings, onboarding, skill catalog, knowledge, and source-of-truth config surfaces."
        }
        "observability" => {
            "Analytics, metrics, events, SLO signals, diagnostics, health, and monitoring surfaces."
        }
        "internal" => "Internal, debug, testing, and API-docs discovery endpoints.",
        _ => "Miscellaneous API endpoints.",
    }
}

/// Returns the effective fine-grained category for an endpoint (subcategory if
/// present, otherwise canonical category).
pub(crate) fn effective_category(endpoint: &EndpointDoc) -> &str {
    endpoint
        .subcategory
        .as_deref()
        .unwrap_or(&endpoint.category)
}

pub(crate) fn endpoints_for_category<'a>(
    endpoints: &'a [EndpointDoc],
    category: &str,
) -> Vec<&'a EndpointDoc> {
    let exact: Vec<_> = endpoints
        .iter()
        .filter(|doc| effective_category(doc) == category)
        .collect();
    if exact.is_empty() && is_canonical_category(category) {
        endpoints
            .iter()
            .filter(|doc| doc.category == category)
            .collect()
    } else {
        exact
    }
}

/// For a given top-level group, return the list of distinct fine-grained
/// categories under it plus their endpoint counts, in a deterministic order.
pub(crate) fn categories_for_group<'a>(
    endpoints: &'a [EndpointDoc],
    group: &str,
) -> Vec<(&'a str, usize)> {
    let mut counts = BTreeMap::new();
    for endpoint in endpoints {
        let category = effective_category(endpoint);
        if category_to_group(category) == group {
            *counts.entry(category).or_default() += 1;
        }
    }
    counts.into_iter().collect()
}

pub(crate) fn category_description(category: &str) -> &'static str {
    match category {
        "campaigns" => "Durable campaign DAG checkpoints, evidence, and revision history.",
        "projects" => "Projects, item graphs, pipeline definitions, stage runs, and artifacts.",
        "agents" => "Agent registry, turn control, setup, and activity timelines.",
        "dispatches" => "Session lifecycle.",
        "queue" => "Campaigns, mailbox inputs and turn control.",
        "ops" => "Health, auth, docs, analytics, stats, and monitoring surfaces.",
        "integrations" => "Discord, GitHub, and calendar integration entrypoints.",
        "admin" => "Onboarding, settings, and skills.",
        "api-friction" => {
            "Structured API-friction events, repeated-pattern aggregation, and auto issue creation."
        }
        "analytics" => "Operational analytics, receipts, and rate-limit views.",
        "auth" => "Current authentication session state.",
        "cluster" => "Multinode worker-node registry, heartbeat, and role diagnostics.",
        "personal" => "Calendar entries, read-only Google Calendar and device-backed reminders.",
        "discord" => {
            "Discord delivery helpers, explicit DM notifications, and bindings. Channel creation has no HTTP endpoint; use the CLI `agentdesk discord channel-create` (idempotent by name and parent category)."
        }
        "dispatched-sessions" => "Persisted dispatched-session lifecycle and cleanup helpers.",
        "docs" => "API documentation discovery and category drill-down.",
        "github" => "GitHub repository integration, issue creation, and sync entrypoints.",
        "health" => "Health and liveness endpoints.",
        "internal" => "Internal runtime endpoints.",
        "memory" => {
            "Memory fragment CRUD (recall/remember) with auto-selected memento-or-local backend."
        }
        "monitoring" => "Channel monitoring status entries and rendered status updates.",
        "onboarding" => "Initial setup, provider validation, and prompt generation.",
        "provider-cli" => "Public provider catalog.",
        "claude-accounts" => {
            "Claude account usage listing (cswap) and operator-initiated global auth switch."
        }
        "routines" => "Durable script-backed routines, run history, and manual routine controls.",
        "sessions" => "Sessions, tmux cleanup, force-kill, and termination events.",
        "settings" => "Settings surfaces, live overrides, precedence, and onboarding contracts.",
        "skills" => "Skill catalog and usage ranking.",
        "stats" => "Aggregate system counters.",
        _ => "Miscellaneous API endpoints.",
    }
}

pub(super) fn subcategory_summaries<'a>(
    endpoints: impl Iterator<Item = &'a EndpointDoc>,
    category: &str,
) -> Vec<SubcategorySummary<'a>> {
    let mut counts = BTreeMap::new();
    for endpoint in endpoints {
        if endpoint.category == category {
            let subcategory = effective_category(endpoint);
            *counts.entry(subcategory).or_default() += 1;
        }
    }

    counts
        .into_iter()
        .map(|(name, count)| SubcategorySummary {
            name,
            count,
            description: category_description(name),
        })
        .collect()
}

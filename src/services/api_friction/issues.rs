use serde::Serialize;
use sqlx::PgPool;

use crate::github::CreatedIssue;
use crate::services::github_issue_creation::{
    GitHubIssueCreateRequest, GitHubIssueCreationResult, IssueAnnouncementSyncOutcome,
    IssueCreationMode, create_github_issue_with_side_effects,
};
use crate::utils::api::clamp_api_limit;

pub(super) const DEFAULT_API_FRICTION_REPO: &str = "itismyfield/AgentDesk";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProcessedApiFrictionIssue {
    pub fingerprint: String,
    pub endpoint: String,
    pub friction_type: String,
    pub repo_id: String,
    pub event_count: usize,
    pub issue_number: i64,
    pub issue_url: String,
    pub issue_creation_mode: IssueCreationMode,
    pub announcement_sync: IssueAnnouncementSyncOutcome,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ApiFrictionProcessSummary {
    pub processed_patterns: usize,
    pub created_issues: Vec<ProcessedApiFrictionIssue>,
    pub skipped_patterns: Vec<ApiFrictionPattern>,
    pub failed_patterns: Vec<ApiFrictionPatternFailure>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ApiFrictionPatternFailure {
    pub fingerprint: String,
    pub endpoint: String,
    pub friction_type: String,
    pub repo_id: String,
    pub error: String,
}

enum ApiFrictionPatternProcessResult {
    Created(ProcessedApiFrictionIssue),
    Skipped(ApiFrictionPattern),
    Failed(ApiFrictionPatternFailure),
}

pub async fn process_api_friction_patterns(
    pg_pool: Option<&PgPool>,
    min_events: Option<usize>,
    limit: Option<usize>,
) -> Result<ApiFrictionProcessSummary, String> {
    let pg_pool = pg_pool.ok_or_else(|| {
        "postgres pool is required for API friction processing; sqlite fallback is unavailable"
            .to_string()
    })?;
    let patterns = load_pattern_candidates_pg(
        pg_pool,
        min_events.unwrap_or(API_FRICTION_MIN_REPEAT_COUNT),
        limit.unwrap_or(DEFAULT_PATTERN_LIMIT),
    )
    .await?;

    let mut summary = ApiFrictionProcessSummary {
        processed_patterns: patterns.len(),
        ..ApiFrictionProcessSummary::default()
    };

    for pattern in patterns {
        match process_pattern_issue_pg(pg_pool, pattern).await? {
            ApiFrictionPatternProcessResult::Created(issue) => {
                summary.created_issues.push(issue);
            }
            ApiFrictionPatternProcessResult::Skipped(pattern) => {
                summary.skipped_patterns.push(pattern);
            }
            ApiFrictionPatternProcessResult::Failed(failure) => {
                summary.failed_patterns.push(failure);
            }
        }
    }

    Ok(summary)
}

async fn process_pattern_issue_pg(
    pg_pool: &PgPool,
    pattern: ApiFrictionPattern,
) -> Result<ApiFrictionPatternProcessResult, String> {
    if pattern
        .issue_url
        .as_deref()
        .is_some_and(|value| !value.is_empty())
    {
        return Ok(ApiFrictionPatternProcessResult::Skipped(pattern));
    }

    let issue_title = issue_title(&pattern);
    let issue_body = build_issue_body_pg(pg_pool, &pattern).await?;

    let issue_create_request = GitHubIssueCreateRequest::github_only(
        "api_friction_issue_processing",
        pattern.repo_id.clone(),
        issue_title.clone(),
        issue_body.clone(),
        "API-friction issue processing persists issue_url in api_friction_issues and intentionally skips announcement sync",
    );

    match create_github_issue_with_side_effects(Some(pg_pool), issue_create_request).await {
        Ok(result) => {
            upsert_issue_row_pg(
                pg_pool,
                &pattern,
                &issue_title,
                &issue_body,
                Ok(&result.issue),
            )
            .await?;
            Ok(ApiFrictionPatternProcessResult::Created(processed_issue(
                &pattern, result,
            )))
        }
        Err(error) => {
            let error = error.to_string();
            upsert_issue_row_pg(pg_pool, &pattern, &issue_title, &issue_body, Err(&error)).await?;
            Ok(ApiFrictionPatternProcessResult::Failed(pattern_failure(
                &pattern, error,
            )))
        }
    }
}

fn issue_title(pattern: &ApiFrictionPattern) -> String {
    format!(
        "api-friction: {} — {}",
        pattern.endpoint, pattern.friction_type
    )
}

async fn upsert_issue_row_pg(
    pg_pool: &PgPool,
    pattern: &ApiFrictionPattern,
    issue_title: &str,
    issue_body: &str,
    outcome: Result<&CreatedIssue, &str>,
) -> Result<(), String> {
    let (issue_number, issue_url, last_error, context) = match outcome {
        Ok(issue) => (
            Some(issue_number_i32(issue.number)?),
            Some(issue.url.as_str()),
            None,
            "upsert api_friction_issues",
        ),
        Err(error) => (
            None,
            None,
            Some(error),
            "record api_friction_issues failure",
        ),
    };
    sqlx::query(
        "INSERT INTO api_friction_issues (
                fingerprint, repo_id, endpoint, friction_type, title, body, issue_number,
                issue_url, event_count, first_event_at, last_event_at, last_error,
                created_at, updated_at
             ) VALUES (
                $1, $2, $3, $4, $5, $6, $7,
                $8, $9, $10::timestamptz, $11::timestamptz, $12,
                NOW(), NOW()
             )
             ON CONFLICT(fingerprint) DO UPDATE SET
                repo_id = excluded.repo_id,
                endpoint = excluded.endpoint,
                friction_type = excluded.friction_type,
                title = excluded.title,
                body = excluded.body,
                issue_number = COALESCE(excluded.issue_number, api_friction_issues.issue_number),
                issue_url = COALESCE(excluded.issue_url, api_friction_issues.issue_url),
                event_count = excluded.event_count,
                first_event_at = excluded.first_event_at,
                last_event_at = excluded.last_event_at,
                last_error = excluded.last_error,
                updated_at = NOW()",
    )
    .bind(&pattern.fingerprint)
    .bind(&pattern.repo_id)
    .bind(&pattern.endpoint)
    .bind(&pattern.friction_type)
    .bind(issue_title)
    .bind(issue_body)
    .bind(issue_number)
    .bind(issue_url)
    .bind(event_count_i32(pattern.event_count)?)
    .bind(&pattern.first_seen_at)
    .bind(&pattern.last_seen_at)
    .bind(last_error)
    .execute(pg_pool)
    .await
    .map(|_| ())
    .map_err(|err| format!("{context}: {err}"))
}

fn issue_number_i32(issue_number: i64) -> Result<i32, String> {
    i32::try_from(issue_number)
        .map_err(|_| format!("github issue number exceeds postgres integer: {issue_number}"))
}

fn event_count_i32(event_count: usize) -> Result<i32, String> {
    i32::try_from(event_count)
        .map_err(|_| format!("api_friction event_count exceeds postgres integer: {event_count}"))
}

fn processed_issue(
    pattern: &ApiFrictionPattern,
    result: GitHubIssueCreationResult,
) -> ProcessedApiFrictionIssue {
    let issue = result.issue;
    ProcessedApiFrictionIssue {
        fingerprint: pattern.fingerprint.clone(),
        endpoint: pattern.endpoint.clone(),
        friction_type: pattern.friction_type.clone(),
        repo_id: pattern.repo_id.clone(),
        event_count: pattern.event_count,
        issue_number: issue.number,
        issue_url: issue.url,
        issue_creation_mode: result.mode,
        announcement_sync: result.announcement,
    }
}

fn pattern_failure(pattern: &ApiFrictionPattern, error: String) -> ApiFrictionPatternFailure {
    ApiFrictionPatternFailure {
        fingerprint: pattern.fingerprint.clone(),
        endpoint: pattern.endpoint.clone(),
        friction_type: pattern.friction_type.clone(),
        repo_id: pattern.repo_id.clone(),
        error,
    }
}

const API_FRICTION_MIN_REPEAT_COUNT: usize = 2;
const DEFAULT_PATTERN_LIMIT: usize = 20;

type PatternAggregateRow = (
    String,
    i64,
    String,
    String,
    Option<i64>,
    Option<String>,
    Option<String>,
);

type LatestPatternEventRow = (
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ApiFrictionPattern {
    pub fingerprint: String,
    pub endpoint: String,
    pub friction_type: String,
    pub docs_category: Option<String>,
    pub summary: String,
    pub workaround: Option<String>,
    pub suggested_fix: Option<String>,
    pub repo_id: String,
    pub event_count: usize,
    pub first_seen_at: String,
    pub last_seen_at: String,
    pub task_summary: Option<String>,
    pub github_issue_number: Option<i64>,
    pub issue_url: Option<String>,
    pub last_error: Option<String>,
}

async fn load_pattern_candidates_pg(
    pg_pool: &PgPool,
    min_events: usize,
    limit: usize,
) -> Result<Vec<ApiFrictionPattern>, String> {
    let min_events = min_events.max(API_FRICTION_MIN_REPEAT_COUNT) as i64;
    let limit = clamp_api_limit(Some(limit)) as i64;
    let rows = sqlx::query_as::<_, PatternAggregateRow>(
        "SELECT e.fingerprint,
                COUNT(*)::BIGINT AS event_count,
                MIN(e.created_at)::TEXT AS first_seen_at,
                MAX(e.created_at)::TEXT AS last_seen_at,
                i.issue_number::BIGINT,
                i.issue_url,
                i.last_error
         FROM api_friction_events e
         LEFT JOIN api_friction_issues i
           ON i.fingerprint = e.fingerprint
         GROUP BY e.fingerprint, i.issue_number, i.issue_url, i.last_error
         HAVING COUNT(*) >= $1
         ORDER BY event_count DESC, last_seen_at DESC
         LIMIT $2",
    )
    .bind(min_events)
    .bind(limit)
    .fetch_all(pg_pool)
    .await
    .map_err(|err| format!("query api_friction pattern aggregate: {err}"))?;

    let mut patterns = Vec::with_capacity(rows.len());
    for aggregate in rows {
        let latest = load_latest_pattern_event_pg(pg_pool, &aggregate.0).await?;
        patterns.push(map_pattern_candidate_row(aggregate, latest));
    }

    Ok(patterns)
}

async fn load_latest_pattern_event_pg(
    pg_pool: &PgPool,
    fingerprint: &str,
) -> Result<LatestPatternEventRow, String> {
    sqlx::query_as::<_, LatestPatternEventRow>(
        "SELECT endpoint,
                    friction_type,
                    docs_category,
                    summary,
                    workaround,
                    suggested_fix,
                    COALESCE(repo_id, $2),
                    task_summary
             FROM api_friction_events
             WHERE fingerprint = $1
             ORDER BY created_at DESC, id DESC
             LIMIT 1",
    )
    .bind(fingerprint)
    .bind(DEFAULT_API_FRICTION_REPO)
    .fetch_one(pg_pool)
    .await
    .map_err(|err| format!("load latest api_friction pattern row: {err}"))
}

fn map_pattern_candidate_row(
    aggregate: PatternAggregateRow,
    latest: LatestPatternEventRow,
) -> ApiFrictionPattern {
    let (
        fingerprint,
        event_count,
        first_seen_at,
        last_seen_at,
        issue_number,
        issue_url,
        last_error,
    ) = aggregate;
    let (
        endpoint,
        friction_type,
        docs_category,
        summary,
        workaround,
        suggested_fix,
        repo_id,
        task_summary,
    ) = latest;

    ApiFrictionPattern {
        fingerprint,
        endpoint,
        friction_type,
        docs_category,
        summary,
        workaround,
        suggested_fix,
        repo_id,
        event_count: event_count as usize,
        first_seen_at,
        last_seen_at,
        task_summary,
        github_issue_number: issue_number,
        issue_url,
        last_error,
    }
}

const MAX_ISSUE_EVIDENCE_ITEMS: usize = 5;

async fn build_issue_body_pg(
    pg_pool: &PgPool,
    pattern: &ApiFrictionPattern,
) -> Result<String, String> {
    let evidence = load_pattern_evidence_pg(pg_pool, &pattern.fingerprint).await?;
    build_issue_body_from_evidence(pattern, evidence)
}

fn build_issue_body_from_evidence(
    pattern: &ApiFrictionPattern,
    evidence: Vec<PatternEvidence>,
) -> Result<String, String> {
    let mut lines = vec![
        "## Summary".to_string(),
        format!("- Endpoint/Surface: `{}`", pattern.endpoint),
        format!("- Friction type: `{}`", pattern.friction_type),
        format!("- Repeated count: {}", pattern.event_count),
    ];
    if let Some(docs_category) = pattern.docs_category.as_deref() {
        lines.push(format!("- Docs category: `{docs_category}`"));
    }
    if let Some(task_summary) = pattern.task_summary.as_deref() {
        lines.push(format!("- Latest task: {}", task_summary));
    }

    lines.extend([
        String::new(),
        "## Friction Pattern".to_string(),
        format!("- Summary: {}", pattern.summary),
        format!(
            "- Workaround: {}",
            pattern.workaround.as_deref().unwrap_or("not provided")
        ),
        format!(
            "- Proposed improvement: {}",
            pattern
                .suggested_fix
                .as_deref()
                .unwrap_or("Provide a clearer single API path or docs entry")
        ),
        String::new(),
        "## Evidence".to_string(),
    ]);

    if evidence.is_empty() {
        lines.push("- No card-linked evidence was captured.".to_string());
    } else {
        for item in evidence {
            let mut parts = Vec::new();
            if let Some(repo_id) = item.repo_id.as_deref() {
                if let Some(issue_number) = item.issue_number {
                    parts.push(format!("{repo_id}#{issue_number}"));
                } else {
                    parts.push(repo_id.to_string());
                }
            } else if let Some(card_id) = item.card_id.as_deref() {
                parts.push(format!("card {card_id}"));
            }
            if let Some(dispatch_id) = item.dispatch_id.as_deref() {
                parts.push(format!("dispatch {dispatch_id}"));
            }
            if parts.is_empty() {
                parts.push("runtime observation".to_string());
            }
            lines.push(format!("- {}: {}", parts.join(", "), item.summary));
        }
    }

    lines.extend([
        String::new(),
        "## Suggested Next Step".to_string(),
        "- Add or clarify the canonical `/api` endpoint/docs path so agents do not need trial-and-error or DB bypass.".to_string(),
    ]);

    Ok(lines.join("\n"))
}

#[derive(Clone, Debug)]
struct PatternEvidence {
    repo_id: Option<String>,
    issue_number: Option<i64>,
    card_id: Option<String>,
    dispatch_id: Option<String>,
    summary: String,
}

async fn load_pattern_evidence_pg(
    pg_pool: &PgPool,
    fingerprint: &str,
) -> Result<Vec<PatternEvidence>, String> {
    sqlx::query_as::<
        _,
        (
            Option<String>,
            Option<i64>,
            Option<String>,
            Option<String>,
            String,
        ),
    >(
        "SELECT repo_id, github_issue_number::BIGINT, card_id, dispatch_id, summary
         FROM api_friction_events
         WHERE fingerprint = $1
         ORDER BY created_at DESC, id DESC
         LIMIT $2",
    )
    .bind(fingerprint)
    .bind(MAX_ISSUE_EVIDENCE_ITEMS as i64)
    .fetch_all(pg_pool)
    .await
    .map(|rows| {
        rows.into_iter()
            .map(
                |(repo_id, issue_number, card_id, dispatch_id, summary)| PatternEvidence {
                    repo_id,
                    issue_number,
                    card_id,
                    dispatch_id,
                    summary,
                },
            )
            .collect()
    })
    .map_err(|err| format!("query api_friction evidence: {err}"))
}

#[cfg(test)]
mod retention_pg_tests {
    use super::*;

    async fn exec(pool: &PgPool, sql: &str) {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string()))
            .execute(pool)
            .await
            .unwrap_or_else(|err| panic!("fixture `{sql}`: {err}"));
    }

    async fn issue_url_of(pool: &PgPool, fingerprint: &str) -> Option<String> {
        load_pattern_candidates_pg(pool, API_FRICTION_MIN_REPEAT_COUNT, DEFAULT_PATTERN_LIMIT)
            .await
            .expect("pattern candidates")
            .into_iter()
            .find(|pattern| pattern.fingerprint == fingerprint)
            .and_then(|pattern| pattern.issue_url)
    }

    /// An issue row goes only when no event of its fingerprint is left and its last record is
    /// a year old, so a friction that keeps recurring is never filed as a second issue.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retention_keeps_the_issue_of_a_recurring_friction() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_api_friction_issue_retention",
            "api friction issue retention",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        // `fp-recurring` was filed 400 days ago and its friction is still being reported.
        exec(
            &pool,
            "INSERT INTO api_friction_issues (fingerprint, repo_id, endpoint, friction_type, title,
                 body, issue_url, last_event_at, updated_at, created_at) VALUES
             ('fp-gone', 'r', '/x', 't', 't', 'b', 'u-gone',
                 NOW() - INTERVAL '400 days', NOW() - INTERVAL '400 days', NOW() - INTERVAL '400 days'),
             ('fp-updated-only', 'r', '/x', 't', 't', 'b', 'u-upd',
                 NULL, NOW() - INTERVAL '400 days', NOW() - INTERVAL '10 days'),
             ('fp-recurring', 'r', '/x', 't', 't', 'b', 'u-recurring',
                 NOW() - INTERVAL '400 days', NOW() - INTERVAL '400 days', NOW() - INTERVAL '400 days'),
             ('fp-recent', 'r', '/x', 't', 't', 'b', 'u-recent',
                 NOW() - INTERVAL '100 days', NOW() - INTERVAL '100 days', NOW() - INTERVAL '100 days'),
             ('fp-last-event-new', 'r', '/x', 't', 't', 'b', 'u-new',
                 NOW() - INTERVAL '10 days', NOW() - INTERVAL '400 days', NOW() - INTERVAL '400 days'),
             ('fp-no-time', 'r', '/x', 't', 't', 'b', 'u-none', NULL, NULL, NULL);
             INSERT INTO api_friction_events (id, fingerprint, endpoint, friction_type, summary,
                 payload_json, created_at) VALUES
             ('e1', 'fp-recurring', '/x', 't', 's', '{}'::jsonb, NOW() - INTERVAL '3 days'),
             ('e2', 'fp-recurring', '/x', 't', 's', '{}'::jsonb, NOW() - INTERVAL '2 days')",
        )
        .await;
        let before = issue_url_of(&pool, "fp-recurring").await;
        assert_eq!(before.as_deref(), Some("u-recurring"));

        let report =
            crate::services::maintenance::jobs::db_retention::db_retention_job(&pool, false)
                .await
                .expect("retention pass");
        assert_eq!(
            issue_url_of(&pool, "fp-recurring").await,
            before,
            "the recurring friction's pattern still sees its issue"
        );
        // The friction recurs again; each processing pass still skips it instead of refiling.
        for (round, id) in [(1, "e3"), (2, "e4")] {
            exec(
                &pool,
                &format!(
                    "INSERT INTO api_friction_events (id, fingerprint, endpoint, friction_type,
                         summary, payload_json) VALUES ('{id}', 'fp-recurring', '/x', 't', 's',
                         '{{}}'::jsonb)"
                ),
            )
            .await;
            let pattern = load_pattern_candidates_pg(&pool, 2, DEFAULT_PATTERN_LIMIT)
                .await
                .expect("pattern candidates")
                .into_iter()
                .find(|pattern| pattern.fingerprint == "fp-recurring")
                .expect("recurring pattern");
            // Checked before processing so a regression cannot reach the real GitHub call.
            assert!(
                pattern.issue_url.is_some(),
                "pass {round}: the dedupe record is still there"
            );
            assert!(matches!(
                process_pattern_issue_pg(&pool, pattern).await,
                Ok(ApiFrictionPatternProcessResult::Skipped(_))
            ));
        }
        let left: Vec<String> =
            sqlx::query_scalar("SELECT fingerprint FROM api_friction_issues ORDER BY 1")
                .fetch_all(&pool)
                .await
                .expect("issues left");
        assert_eq!(
            left,
            [
                "fp-last-event-new",
                "fp-no-time",
                "fp-recent",
                "fp-recurring"
            ]
            .map(String::from),
            "only year-old issues with no event left go"
        );
        assert!(
            report
                .summary()
                .contains(&"api_friction_issues:delete=2".to_string()),
            "the pass actually deleted the two eligible issues"
        );

        pool.close().await;
        db.drop().await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::build_fingerprint;
    use super::*;

    fn pattern() -> ApiFrictionPattern {
        ApiFrictionPattern {
            fingerprint: "api-docs-kanban::docs-bypass".to_string(),
            endpoint: "/api/docs/kanban".to_string(),
            friction_type: "docs-bypass".to_string(),
            docs_category: Some("kanban".to_string()),
            summary: "missing kanban docs".to_string(),
            workaround: Some("read source".to_string()),
            suggested_fix: Some("document the endpoint".to_string()),
            repo_id: "itismyfield/AgentDesk".to_string(),
            event_count: 3,
            first_seen_at: "2026-05-07 00:00:00+00".to_string(),
            last_seen_at: "2026-05-07 00:03:00+00".to_string(),
            task_summary: Some("latest task".to_string()),
            github_issue_number: None,
            issue_url: None,
            last_error: None,
        }
    }

    #[test]
    fn api_friction_fingerprint_preserves_normalization() {
        let sample = pattern();
        for (endpoint, friction_type, expected) in [
            (
                sample.endpoint.as_str(),
                sample.friction_type.as_str(),
                sample.fingerprint.as_str(),
            ),
            (
                "//API__v2///Cards/",
                " Docs::BYPASS!!",
                "api-v2-cards::docs-bypass",
            ),
            ("A한글B9", "Érrör_42", "a-b9::rr-r-42"),
            ("", "Timeout", "::timeout"),
            ("/API", "", "api::"),
            ("", "", "::"),
            ("///", "한글!", "::"),
        ] {
            assert_eq!(
                build_fingerprint(endpoint, friction_type),
                expected,
                "{endpoint:?}, {friction_type:?}"
            );
        }
    }

    #[test]
    fn issue_body_fallback_copy_stays_stable_without_evidence() {
        let mut pattern = pattern();
        pattern.docs_category = None;
        pattern.task_summary = None;
        pattern.workaround = None;
        pattern.suggested_fix = None;

        let body = build_issue_body_from_evidence(&pattern, Vec::new()).unwrap();

        assert!(body.contains("- Workaround: not provided"));
        assert!(
            body.contains(
                "- Proposed improvement: Provide a clearer single API path or docs entry"
            ),
            "{body}"
        );
        assert!(body.contains("- No card-linked evidence was captured."));
        assert!(body.contains("## Suggested Next Step"));
    }

    #[test]
    fn issue_body_evidence_formatting_stays_stable() {
        let body = build_issue_body_from_evidence(
            &pattern(),
            vec![
                PatternEvidence {
                    repo_id: Some("itismyfield/AgentDesk".to_string()),
                    issue_number: Some(1835),
                    card_id: Some("card-ignored-when-repo-present".to_string()),
                    dispatch_id: Some("dispatch-1".to_string()),
                    summary: "repo issue evidence".to_string(),
                },
                PatternEvidence {
                    repo_id: None,
                    issue_number: None,
                    card_id: Some("card-1".to_string()),
                    dispatch_id: Some("dispatch-2".to_string()),
                    summary: "card evidence".to_string(),
                },
                PatternEvidence {
                    repo_id: None,
                    issue_number: None,
                    card_id: None,
                    dispatch_id: None,
                    summary: "runtime evidence".to_string(),
                },
            ],
        )
        .unwrap();

        assert!(body.contains("- Docs category: `kanban`"));
        assert!(body.contains("- Latest task: latest task"));
        assert!(
            body.contains("- itismyfield/AgentDesk#1835, dispatch dispatch-1: repo issue evidence")
        );
        assert!(body.contains("- card card-1, dispatch dispatch-2: card evidence"));
        assert!(body.contains("- runtime observation: runtime evidence"));
    }

    #[test]
    fn issue_body_evidence_query_cap_stays_stable() {
        assert_eq!(MAX_ISSUE_EVIDENCE_ITEMS, 5);
    }
}

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::AppState;
use super::respond::{self, Reply};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::github;
use crate::services::github_issue_creation::{
    GitHubIssueCreateRequest, IssueAnnouncementSync, IssueAnnouncementSyncOptions,
    IssueCreationError, create_github_issue_with_side_effects, resolve_known_agent_id_pg,
};

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum IssueDependencyInput {
    IssueNumber(i64),
    Reference(String),
    Detailed {
        issue_number: i64,
        description: Option<String>,
    },
}

#[derive(Debug, Deserialize)]
pub struct CreateIssueBody {
    pub repo: String,
    pub title: String,
    pub summary: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub dod_summaries: std::collections::BTreeMap<usize, String>,
    pub background: String,
    pub content: Vec<String>,
    pub dod: Vec<String>,
    pub agent_id: Option<String>,
    pub dependencies: Option<Vec<IssueDependencyInput>>,
    pub risks: Option<Vec<String>>,
    pub hints: Option<Vec<String>>,
    pub auto_dispatch: Option<bool>,
    pub block_on: Option<Vec<i64>>,
    pub announcement_channel_id: Option<String>,
    pub dry_run: Option<bool>,
}

const ISSUE_FORMAT_VERSION: u32 = 2;
const ISSUE_CREATE_UNSUPPORTED_FEATURES: &[&str] = &["auto_dispatch"];

fn trim_non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn normalize_string_list(values: &[String]) -> Vec<String> {
    values
        .iter()
        .filter_map(|value| trim_non_empty(value))
        .collect()
}

fn normalize_block_on_issue_numbers(body: &CreateIssueBody) -> Result<Vec<i64>, String> {
    let mut numbers = BTreeSet::new();
    for issue_number in body.block_on.iter().flatten() {
        if *issue_number <= 0 {
            return Err("block_on issue numbers must be positive".to_string());
        }
        numbers.insert(*issue_number);
    }
    Ok(numbers.into_iter().collect())
}

fn render_dependency_line(value: &IssueDependencyInput) -> Option<String> {
    match value {
        IssueDependencyInput::IssueNumber(issue_number) => {
            (*issue_number > 0).then(|| format!("- #{issue_number}"))
        }
        IssueDependencyInput::Reference(reference) => {
            trim_non_empty(reference).map(|reference| format!("- {reference}"))
        }
        IssueDependencyInput::Detailed {
            issue_number,
            description,
        } => {
            if *issue_number <= 0 {
                return None;
            }
            let suffix = description
                .as_deref()
                .and_then(trim_non_empty)
                .map(|description| format!(" ({description})"))
                .unwrap_or_default();
            Some(format!("- #{issue_number}{suffix}"))
        }
    }
}

fn issue_create_capabilities() -> Value {
    json!({
        "auto_dispatch": false,
        "block_on": true,
        "unsupported_features": ISSUE_CREATE_UNSUPPORTED_FEATURES,
    })
}

fn unsupported_issue_create_warnings(features: &[&str]) -> Vec<String> {
    features
        .iter()
        .map(|feature| {
            format!("{feature} is reserved and unsupported; non-dry-run issue creation rejects it")
        })
        .collect()
}

fn unsupported_issue_create_error(features: &[&str]) -> String {
    format!(
        "unsupported reserved issue-create field(s): {}; send dry_run=true to inspect capabilities before creating an issue",
        features.join(", ")
    )
}

pub async fn create_issue(
    State(state): State<AppState>,
    Json(body): Json<CreateIssueBody>,
) -> AppResult<Reply> {
    let dry_run = body.dry_run.unwrap_or(false);
    let unsupported_features: Vec<&str> = body
        .auto_dispatch
        .unwrap_or(false)
        .then_some("auto_dispatch")
        .into_iter()
        .collect();
    if !dry_run && !unsupported_features.is_empty() {
        return Ok(unprocessable(json!({
            "error": unsupported_issue_create_error(&unsupported_features),
            "capabilities": issue_create_capabilities(),
            "unsupported_features": unsupported_features,
        })));
    }
    let agent_id = body.agent_id.as_deref().and_then(trim_non_empty);
    let announcement_channel_id = body
        .announcement_channel_id
        .as_deref()
        .and_then(trim_non_empty);
    let mut validation_warnings = Vec::new();
    let repo = state
        .config
        .github
        .issue_repo(&body.repo)
        .map_err(|e| validation_warnings.push(e))
        .ok();
    let block_on_issue_numbers = normalize_block_on_issue_numbers(&body)
        .map_err(|e| validation_warnings.push(e))
        .unwrap_or_default();
    let mut dependencies: Vec<_> = body
        .dependencies
        .iter()
        .flatten()
        .filter_map(render_dependency_line)
        .collect();
    dependencies.extend(
        block_on_issue_numbers
            .iter()
            .map(|issue| format!("- #{issue}")),
    );
    let labels = agent_id
        .iter()
        .map(|id| format!("agent:{id}"))
        .chain(body.labels)
        .collect();
    let prepared = github::issue_format::IssueDraft {
        title: body.title,
        summary: body.summary,
        background: body.background,
        content: body.content,
        dod: body.dod,
        dod_summaries: body.dod_summaries,
        details: vec![
            ("의존성", dependencies),
            (
                "리스크",
                normalize_string_list(body.risks.as_deref().unwrap_or_default()),
            ),
            (
                "착수 힌트",
                normalize_string_list(body.hints.as_deref().unwrap_or_default()),
            ),
        ],
        labels,
    }
    .prepare()
    .map_err(|errors| validation_warnings.extend(errors))
    .ok();
    let mut reply = json!({
        "dry_run": true,
        "capabilities": issue_create_capabilities(),
        "unsupported_features": unsupported_features,
        "block_on": block_on_issue_numbers,
    });
    let (None, Some(repo), Some(issue)) = (validation_warnings.first(), repo, prepared) else {
        if !dry_run {
            return Ok(respond::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                validation_warnings.remove(0),
            ));
        }
        validation_warnings.extend(unsupported_issue_create_warnings(&unsupported_features));
        reply["error"] = json!(validation_warnings.first());
        reply["validation_warnings"] = json!(validation_warnings);
        return Ok(unprocessable(reply));
    };
    if dry_run {
        if let (Some(pool), Some(agent_id)) = (state.pg_pool_ref(), agent_id.as_deref()) {
            match resolve_known_agent_id_pg(pool, Some(agent_id)).await {
                Ok(Some(_)) => {}
                Ok(None) => validation_warnings.push(format!("unknown agent_id: {agent_id}")),
                Err(error) => {
                    validation_warnings.push(format!("agent_id validation failed: {error}"))
                }
            }
        }
        validation_warnings.extend(unsupported_issue_create_warnings(&unsupported_features));
        let extra = json!({
            "issue": {"number": null, "url": null, "repo": repo},
            "announcement_channel_id": announcement_channel_id,
            "announcement_message_id": null,
            "announcement_sync_error": null,
            "applied_labels": issue.labels(),
            "rendered_body": issue.body(),
            "validation_warnings": validation_warnings,
            "issue_format_version": ISSUE_FORMAT_VERSION,
            "pmd_format_version": ISSUE_FORMAT_VERSION,
        });
        if let (Some(reply), Value::Object(extra)) = (reply.as_object_mut(), extra) {
            reply.extend(extra);
        }
        return Ok(respond::ok(reply));
    }

    let issue_create_request =
        GitHubIssueCreateRequest::new("api_github_issues_create", repo.clone(), issue)
            .with_announcement(IssueAnnouncementSync::enabled(
                IssueAnnouncementSyncOptions {
                    agent_id,
                    announcement_channel_id,
                    complete_if_closed: true,
                },
            ));

    match create_github_issue_with_side_effects(state.pg_pool_ref(), issue_create_request).await {
        Ok(result) => Ok((
            StatusCode::CREATED,
            Json(json!({
                "issue": {
                    "number": result.issue.number,
                    "url": result.issue.url,
                    "repo": repo,
                },
                "announcement_channel_id": result.announcement.channel_id,
                "announcement_message_id": result.announcement.message_id,
                "announcement_sync_error": result.announcement.error,
                "applied_labels": result.applied_labels,
                "block_on": block_on_issue_numbers,
                "issue_creation_origin": result.origin,
                "issue_creation_mode": result.mode,
                "announcement_sync": result.announcement,
                "issue_format_version": ISSUE_FORMAT_VERSION,
                "pmd_format_version": ISSUE_FORMAT_VERSION,
            })),
        )),
        Err(IssueCreationError::GhUnavailable) => Err(gh_unavailable()),
        Err(IssueCreationError::GitHub(error)) => Err(AppError::new(
            StatusCode::BAD_GATEWAY,
            ErrorCode::Internal,
            format!("gh issue create failed: {error}"),
        )),
    }
}

fn unprocessable(body: Value) -> Reply {
    (StatusCode::UNPROCESSABLE_ENTITY, Json(body))
}

fn gh_unavailable() -> AppError {
    AppError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Config,
        "gh CLI is not available on this system",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::sync::Arc;

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let previous = std::env::var_os(key);
            unsafe { std::env::set_var(key, value) };
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => unsafe { std::env::set_var(self.key, value) },
                None => unsafe { std::env::remove_var(self.key) },
            }
        }
    }

    fn test_state() -> AppState {
        let config = crate::config::Config::default();
        let tx = crate::eventbus::new_broadcast();
        let buf = crate::eventbus::spawn_batch_flusher(tx.clone());
        AppState {
            pg_pool: None,
            config: Arc::new(config),
            broadcast_tx: tx,
            batch_buffer: buf,
            health_registry: None,
            cluster_instance_id: None,
        }
    }

    fn base_issue_body() -> CreateIssueBody {
        CreateIssueBody {
            repo: "ADK".to_string(),
            title: "Test issue".to_string(),
            labels: Vec::new(),
            summary: None,
            dod_summaries: Default::default(),
            background: "Background".to_string(),
            content: vec!["Do the thing".to_string()],
            dod: vec!["It works".to_string()],
            agent_id: None,
            dependencies: None,
            risks: None,
            hints: None,
            auto_dispatch: None,
            block_on: None,
            announcement_channel_id: None,
            dry_run: None,
        }
    }

    fn fake_gh_path(dir: &std::path::Path) -> std::path::PathBuf {
        #[cfg(windows)]
        {
            dir.join("gh.ps1")
        }
        #[cfg(not(windows))]
        {
            dir.join("gh")
        }
    }

    fn install_fake_gh(dir: &std::path::Path, fail_create: bool) -> std::path::PathBuf {
        let path = fake_gh_path(dir);
        #[cfg(windows)]
        let script = if fail_create {
            r#"
param([Parameter(ValueFromRemainingArguments=$true)][string[]]$Rest)
if ($Rest[0] -eq "--version") { Write-Output "gh version 2.0.0"; exit 0 }
if ($Rest[0] -eq "issue" -and $Rest[1] -eq "create") { Write-Error "boom"; exit 7 }
Write-Error "unexpected gh args: $Rest"; exit 2
"#
        } else {
            r#"
param([Parameter(ValueFromRemainingArguments=$true)][string[]]$Rest)
if ($Rest[0] -eq "--version") { Write-Output "gh version 2.0.0"; exit 0 }
if ($Rest[0] -eq "issue" -and $Rest[1] -eq "create") { Copy-Item $Rest[7] (Join-Path $PSScriptRoot "posted.md"); Write-Output "https://github.com/itismyfield/AgentDesk/issues/4242"; exit 0 }
Write-Error "unexpected gh args: $Rest"; exit 2
"#
        };
        #[cfg(not(windows))]
        let script = if fail_create {
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'gh version 2.0.0'; exit 0; fi\nif [ \"$1\" = \"issue\" ] && [ \"$2\" = \"create\" ]; then echo 'boom' >&2; exit 7; fi\necho \"unexpected gh args: $*\" >&2\nexit 2\n"
        } else {
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'gh version 2.0.0'; exit 0; fi\nif [ \"$1\" = \"issue\" ] && [ \"$2\" = \"create\" ]; then cp \"$8\" \"$(dirname \"$0\")/posted.md\" || exit 2; echo 'https://github.com/itismyfield/AgentDesk/issues/4242' ; exit 0; fi\necho \"unexpected gh args: $*\" >&2\nexit 2\n"
        };
        std::fs::write(&path, script).expect("write fake gh script");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&path)
                .expect("stat fake gh")
                .permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions).expect("chmod fake gh");
        }
        path
    }

    #[test]
    fn only_configured_issue_aliases_resolve_to_a_repository() {
        let settings = crate::config::GitHubConfig::default();
        assert!(settings.issue_repo("reports").is_err());
        assert_eq!(settings.issue_repo("ADK").unwrap(), "itismyfield/AgentDesk");
        assert_eq!(
            settings.issue_repo("sample/.github").unwrap(),
            "sample/.github"
        );
        let mut settings = serde_json::from_value::<crate::config::GitHubConfig>(json!({
            "repo_aliases": {"Reports": "example/reports"}
        }))
        .unwrap();
        assert!(settings.issue_repo("reports").is_err());
        settings.repos.push("example/reports".into());
        assert_eq!(settings.issue_repo("reports").unwrap(), "example/reports");
        let ambiguous = serde_json::from_value::<crate::config::GitHubConfig>(json!({
            "repos": settings.repos,
            "repo_aliases": {"Reports": "example/reports", "REPORTS": "example/other"}
        }))
        .unwrap();
        assert!(ambiguous.issue_repo("reports").is_err());
    }

    #[tokio::test]
    async fn create_issue_dry_run_reports_reserved_feature_capabilities_without_failing() {
        let mut body = base_issue_body();
        body.auto_dispatch = Some(true);
        body.block_on = Some(vec![3718]);
        body.dry_run = Some(true);

        let (status, Json(response)) = create_issue(State(test_state()), Json(body))
            .await
            .expect("create issue response");

        assert_eq!(status, StatusCode::OK);
        assert_eq!(response["dry_run"], true);
        assert_eq!(response["unsupported_features"], json!(["auto_dispatch"]));
        assert_eq!(response["block_on"], json!([3718]));
        assert_eq!(response["capabilities"]["auto_dispatch"], false);
        assert_eq!(response["capabilities"]["block_on"], true);
        assert_eq!(
            response["capabilities"]["unsupported_features"],
            json!(["auto_dispatch"])
        );
        assert!(
            response["validation_warnings"]
                .as_array()
                .expect("warnings must be an array")
                .iter()
                .any(|warning| warning
                    .as_str()
                    .is_some_and(|message| message.contains("auto_dispatch is reserved"))),
            "dry_run must expose unsupported reserved-field warnings: {response}"
        );
        assert!(response["rendered_body"].is_string());
    }

    #[tokio::test]
    async fn create_issue_rejects_reserved_fields_without_gh_side_effects() {
        let mut body = base_issue_body();
        body.auto_dispatch = Some(true);

        let (status, Json(response)) = create_issue(State(test_state()), Json(body))
            .await
            .expect("create issue response");

        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(response["unsupported_features"], json!(["auto_dispatch"]));
        assert_eq!(response["capabilities"]["auto_dispatch"], false);
        assert!(
            response["error"]
                .as_str()
                .is_some_and(|message| message.contains("unsupported reserved issue-create")),
            "non-dry-run unsupported fields must fail as a contract error: {response}"
        );
    }

    #[tokio::test]
    async fn create_issue_validation_errors_keep_their_422_bodies() {
        let cases: [(fn(&mut CreateIssueBody), &str); 5] = [
            (
                |b| b.repo = "nope".into(),
                "repo must be ADK, a configured alias, or owner/repo",
            ),
            (|b| b.title = " ".into(), "title is required"),
            (|b| b.background = String::new(), "background is required"),
            (|b| b.dod = vec![], "dod must contain at least one item"),
            (
                |b| b.block_on = Some(vec![0]),
                "block_on issue numbers must be positive",
            ),
        ];
        for (edit, error) in cases {
            let mut body = base_issue_body();
            edit(&mut body);
            let (status, Json(response)) = create_issue(State(test_state()), Json(body))
                .await
                .expect("validation reply");
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(response, json!({"error": error}));
        }

        let mut body = base_issue_body();
        body.title = String::new();
        body.block_on = Some(vec![9, 9]);
        body.dry_run = Some(true);
        let (status, Json(response)) = create_issue(State(test_state()), Json(body))
            .await
            .expect("dry-run validation reply");
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            response,
            json!({
                "dry_run": true,
                "error": "title is required",
                "validation_warnings": ["title is required"],
                "capabilities": issue_create_capabilities(),
                "unsupported_features": [],
                "block_on": [9],
            })
        );
    }

    #[tokio::test]
    async fn create_issue_non_dry_run_maps_shared_service_success_response() {
        let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let fake_gh = install_fake_gh(temp.path(), false);
        let _gh_guard = EnvVarGuard::set("AGENTDESK_GH_PATH", &fake_gh);
        let request = json!({
            "repo":"ADK", "title":"필터를 복원한다", "background":"매번 다시 설정한다",
            "content":["조건을 저장한다"], "dod":["가".repeat(95)], "dod_summaries":{"1":"저장한 조건이 표시된다."},
            "agent_id":"project-agentdesk", "labels":["내 부탁","agent:project-agentdesk"], "block_on":[42,7,7]
        });
        let posted = temp.path().join("posted.md");
        let mut invalid = request.clone();
        invalid["dod_summaries"] = json!({});
        let (status, Json(response)) = create_issue(
            State(test_state()),
            Json(serde_json::from_value(invalid).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(response["error"].as_str().unwrap().contains("dod[0]"));
        assert!(!posted.exists());
        let mut body: CreateIssueBody = serde_json::from_value(request.clone()).unwrap();
        body.dry_run = Some(true);
        let (status, Json(preview)) = create_issue(State(test_state()), Json(body)).await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert!(!posted.exists());
        let (status, Json(response)) = create_issue(
            State(test_state()),
            Json(serde_json::from_value(request).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::CREATED, "{response}");
        assert_eq!(
            std::fs::read_to_string(posted).unwrap(),
            preview["rendered_body"].as_str().unwrap()
        );
        for result in [&preview, &response] {
            assert_eq!(result["issue_format_version"], 2);
            assert_eq!(result["pmd_format_version"], 2);
            assert_eq!(
                result["applied_labels"],
                json!(["agent:project-agentdesk", "내 부탁"])
            );
        }
        assert_eq!(response["issue"]["number"], json!(4242));
        assert_eq!(
            response["issue"]["url"],
            json!("https://github.com/itismyfield/AgentDesk/issues/4242")
        );
        assert_eq!(response["block_on"], json!([7, 42]));
        assert_eq!(
            response["issue_creation_origin"],
            json!("api_github_issues_create")
        );
        assert_eq!(response["issue_creation_mode"], json!("standard"));
        assert_eq!(response["announcement_sync"]["enabled"], json!(true));
        assert_eq!(
            response["announcement_sync"]["error"],
            json!("postgres pool unavailable for issue announcement")
        );
        assert_eq!(
            response["announcement_sync_error"],
            json!("postgres pool unavailable for issue announcement")
        );
    }

    #[tokio::test]
    async fn create_issue_non_dry_run_maps_shared_service_github_failure() {
        let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let fake_gh = install_fake_gh(temp.path(), true);
        let _gh_guard = EnvVarGuard::set("AGENTDESK_GH_PATH", &fake_gh);

        let (status, Json(response)) = create_issue(State(test_state()), Json(base_issue_body()))
            .await
            .expect_err("GitHub failure must return AppError")
            .into_json_response();

        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(
            response["error"]
                .as_str()
                .is_some_and(|message| message.contains("gh issue create failed")),
            "shared service GitHub errors must map to BAD_GATEWAY: {response}"
        );
        assert!(
            response["error"]
                .as_str()
                .is_some_and(|message| message.contains("boom")),
            "fake gh stderr should be preserved in the route error: {response}"
        );
    }
}

fn database_error(error: impl std::fmt::Display) -> AppError {
    AppError::database(error.to_string())
}

pub async fn sync_repo(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
) -> AppResult<Reply> {
    let repo_id = format!("{owner}/{repo}");
    let pool = respond::require_config_pool(state.pg_pool_ref())?;
    let count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM github_repos WHERE id = $1")
        .bind(&repo_id)
        .fetch_one(pool)
        .await
        .map_err(database_error)?;
    if count == 0 {
        return Err(AppError::not_found(format!(
            "repo '{repo_id}' not registered"
        )));
    }
    if !github::gh_available() {
        return Err(gh_unavailable());
    }
    let issues = github::sync::fetch_issues(&repo_id).map_err(|e| {
        AppError::new(
            StatusCode::BAD_GATEWAY,
            ErrorCode::Internal,
            format!("gh fetch failed: {e}"),
        )
    })?;
    let sync_result = github::sync::sync_github_issues_for_repo_pg(pool, &repo_id, &issues)
        .await
        .map_err(|error| database_error(format!("sync failed: {error}")))?;
    github::sync::sync_projects(pool, Some(&repo_id)).await;

    Ok(respond::ok(json!({
        "synced": true,
        "repo": repo_id,
        "issues_fetched": issues.len(),
        "campaign_nodes": sync_result,
        "campaign_nodes_failed": sync_result.failed(),
    })))
}

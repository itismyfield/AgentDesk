use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Path as AxumPath, State};
use axum::routing::patch;
use axum::{Json, Router};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use tempfile::TempDir;

use super::{
    GhIssue, GhPullRequestReference, sync_github_issues_for_repo_pg_with_adapter_and_mainline,
};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::github::GitHubAdapter;
use crate::services::issue_announcements::{
    IssueCompletionEvent, IssueCompletionKind, complete_issue_announcement_pg,
};

const TEST_REPO: &str = "itismyfield/agentdesk-announcement-test";

#[derive(Default)]
struct NoopGitHubAdapter;

impl GitHubAdapter for NoopGitHubAdapter {
    fn is_available(&self) -> bool {
        true
    }

    fn run(&self, _args: &[&str]) -> Result<String, String> {
        Ok("[]".to_string())
    }

    fn run_async<'a>(
        &'a self,
        _args: Vec<String>,
        _timeout: std::time::Duration,
        _timeout_context: String,
    ) -> crate::github::GitHubFuture<'a, Result<String, String>> {
        Box::pin(async { Ok("[]".to_string()) })
    }
}

fn closed_issue(number: i64, title: &str, pr: Option<(i64, &str)>) -> GhIssue {
    GhIssue {
        number,
        state: "CLOSED".to_string(),
        title: title.to_string(),
        labels: Vec::new(),
        body: None,
        url: Some(format!("https://github.com/{TEST_REPO}/issues/{number}")),
        closed_at: Some(Utc::now().to_rfc3339()),
        closed_by_pull_requests_references: pr
            .into_iter()
            .map(|(pr_number, pr_url)| GhPullRequestReference {
                number: Some(pr_number),
                url: Some(pr_url.to_string()),
            })
            .collect(),
    }
}

fn create_temp_git_repo_with_issue_commits(issue_numbers: &[i64]) -> TempDir {
    let dir = TempDir::new().expect("create temp git repo dir");
    let run_git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    };

    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.name", "AgentDesk Test"]);
    run_git(&["config", "user.email", "test@agentdesk.local"]);

    for issue_number in issue_numbers {
        let subject = format!("feat: resolve issue #{issue_number}");
        run_git(&["commit", "--allow-empty", "-m", &subject]);
    }
    dir
}

async fn seed_github_repo(pool: &PgPool, repo: &str) {
    sqlx::query(
        "INSERT INTO github_repos (id, display_name, sync_enabled)
         VALUES ($1, $1, TRUE)
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(repo)
    .execute(pool)
    .await
    .expect("seed github_repos row");
}

async fn seed_open_announcement(
    pool: &PgPool,
    repo: &str,
    issue_number: i64,
    title: &str,
    channel_id: &str,
    message_id: &str,
) {
    sqlx::query(
        "INSERT INTO issue_announcements (
            repo, issue_number, issue_url, title, channel_id, message_id, created_at, updated_at
         )
         VALUES ($1, $2, $3, $4, $5, $6, NOW(), NOW())",
    )
    .bind(repo)
    .bind(issue_number)
    .bind(format!("https://github.com/{repo}/issues/{issue_number}"))
    .bind(title)
    .bind(channel_id)
    .bind(message_id)
    .execute(pool)
    .await
    .expect("seed open issue announcement");
}

#[derive(Debug, Clone, Copy)]
struct TableScanStats {
    scans: i64,
    updates: i64,
}

async fn issue_announcements_table_stats(pool: &PgPool) -> TableScanStats {
    sqlx::query("SELECT pg_stat_force_next_flush()")
        .execute(pool)
        .await
        .expect("flush pg stats");
    let row = sqlx::query(
        "SELECT COALESCE(seq_scan, 0) + COALESCE(idx_scan, 0) AS scans,
                COALESCE(n_tup_upd, 0) AS updates
         FROM pg_stat_user_tables
         WHERE relname = 'issue_announcements'",
    )
    .fetch_one(pool)
    .await
    .expect("read pg_stat_user_tables for issue_announcements");
    TableScanStats {
        scans: row.try_get("scans").expect("read scans"),
        updates: row.try_get("updates").expect("read updates"),
    }
}

struct MockDiscordHarness {
    edits: Arc<Mutex<Vec<(String, String, Value)>>>,
    server: tokio::task::JoinHandle<()>,
    _root_dir: TempDir,
    _api_env: crate::config::TestEnvVarGuard,
    _root_env: crate::config::TestEnvVarGuard,
    _env_lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

fn install_test_discord_http_port() {
    adk_runtime::services::discord_http::install(
        |_conn, _intent, _summary| {
            Box::pin(async {
                crate::domain::outbound::DeliveryResult::Skip {
                    reason: "unused in announcement sync tests".to_string(),
                }
            })
        },
        |conn, channel_id, message_id, content| {
            Box::pin(async move {
                let url = adk_runtime::services::discord_http::discord_api_url(
                    &conn.discord_api_base,
                    &format!("channels/{channel_id}/messages/{message_id}"),
                );
                let resp = conn
                    .client
                    .patch(&url)
                    .header("Authorization", format!("Bot {}", conn.token))
                    .json(&json!({ "content": content }))
                    .send()
                    .await
                    .map_err(|error| {
                        crate::domain::outbound::port::DispatchMessagePostError::new(
                            crate::domain::outbound::port::DispatchMessagePostErrorKind::Other,
                            error.to_string(),
                        )
                    })?;
                if !resp.status().is_success() {
                    return Err(
                        crate::domain::outbound::port::DispatchMessagePostError::new(
                            crate::domain::outbound::port::DispatchMessagePostErrorKind::Other,
                            format!("mock discord returned HTTP {}", resp.status()),
                        ),
                    );
                }
                Ok(message_id.to_string())
            })
        },
    );
}

impl MockDiscordHarness {
    async fn start() -> Self {
        install_test_discord_http_port();
        let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();

        let root_dir = TempDir::new().expect("create mock agentdesk root");
        let _ = crate::runtime_layout::ensure_credential_layout(root_dir.path());
        let token_path = crate::runtime_layout::credential_token_path(
            root_dir.path(),
            crate::domain::bot_role::UtilityBotRole::Notify.alias(),
        );
        fs::create_dir_all(token_path.parent().expect("token parent dir"))
            .expect("create credential dir");
        fs::write(&token_path, "test-notify-token").expect("write notify token");

        let edits = Arc::new(Mutex::new(Vec::<(String, String, Value)>::new()));
        let app = Router::new()
            .route(
                "/api/v10/channels/{channel_id}/messages/{message_id}",
                patch(
                    |State(edits): State<Arc<Mutex<Vec<(String, String, Value)>>>>,
                     AxumPath((channel_id, message_id)): AxumPath<(String, String)>,
                     Json(payload): Json<Value>| async move {
                        edits.lock().expect("edits lock").push((
                            channel_id,
                            message_id.clone(),
                            payload,
                        ));
                        Json(json!({ "id": message_id }))
                    },
                ),
            )
            .with_state(Arc::clone(&edits));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock discord server");
        let base = format!("http://{}", listener.local_addr().expect("mock addr"));
        let api_env = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_DISCORD_API_BASE_URL",
            std::ffi::OsStr::new(&base),
        );
        let root_env = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root_dir.path().as_os_str(),
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve mock discord");
        });

        Self {
            edits,
            server,
            _root_dir: root_dir,
            _api_env: api_env,
            _root_env: root_env,
            _env_lock: env_lock,
        }
    }

    fn captured_edits(&self) -> Vec<(String, String, Value)> {
        self.edits.lock().expect("edits lock").clone()
    }
}

impl Drop for MockDiscordHarness {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[tokio::test]
async fn zero_open_announcements_skips_git_scan_and_runs_single_select() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    seed_github_repo(&pool, TEST_REPO).await;

    // Seed a real temporary git repo with 120 historical #<number> commits.
    let commit_issues: Vec<i64> = (1..=120).collect();
    let repo_dir = create_temp_git_repo_with_issue_commits(&commit_issues);
    let repo_dir_str = repo_dir.path().to_str().expect("utf8 path").to_string();
    let scanned_if_run = crate::services::git::git_mainline_issue_numbers(&repo_dir_str)
        .expect("direct git scan should succeed");
    assert_eq!(scanned_if_run.len(), 120);

    let closed_issues: Vec<GhIssue> = (1..=25)
        .map(|n| closed_issue(n, &format!("Historical closed #{n}"), None))
        .collect();

    let scanner_calls = Arc::new(AtomicUsize::new(0));
    let scanner_calls_clone = Arc::clone(&scanner_calls);
    let before = issue_announcements_table_stats(&pool).await;

    sync_github_issues_for_repo_pg_with_adapter_and_mainline(
        &pool,
        TEST_REPO,
        &closed_issues,
        &NoopGitHubAdapter,
        move |_| {
            scanner_calls_clone.fetch_add(1, Ordering::SeqCst);
            crate::services::git::git_mainline_issue_numbers(&repo_dir_str)
                .expect("git mainline scan")
        },
    )
    .await
    .expect("sync should succeed");

    let after = issue_announcements_table_stats(&pool).await;
    let scan_delta = after.scans - before.scans;
    let update_delta = after.updates - before.updates;

    assert_eq!(
        scanner_calls.load(Ordering::SeqCst),
        0,
        "git_mainline_issue_numbers must be skipped when zero open announcements exist"
    );
    assert_eq!(update_delta, 0, "no announcement rows should be updated");
    assert!(
        scan_delta <= 1,
        "expected at most 1 SELECT against issue_announcements, got {scan_delta}"
    );
    assert_eq!(scan_delta, 1, "expected exactly 1 batch SELECT");

    let last_synced_at: Option<chrono::DateTime<Utc>> =
        sqlx::query_scalar("SELECT last_synced_at FROM github_repos WHERE id = $1")
            .bind(TEST_REPO)
            .fetch_one(&pool)
            .await
            .expect("query last_synced_at");
    assert!(
        last_synced_at.is_some(),
        "github_repos.last_synced_at must still be updated"
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn completes_closed_and_mainline_announcements_without_querying_non_announced_commits() {
    let harness = MockDiscordHarness::start().await;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    seed_github_repo(&pool, TEST_REPO).await;

    // Seed two open announcements:
    // - #201 will match a closed GhIssue with a linked PR
    // - #202 is only referenced in mainline git commits (not in fetched GhIssues)
    seed_open_announcement(&pool, TEST_REPO, 201, "Closed with PR", "7001", "9001").await;
    seed_open_announcement(
        &pool,
        TEST_REPO,
        202,
        "Mainline merged only",
        "7001",
        "9002",
    )
    .await;

    // Seed a temp git repo with 120 non-announced commits plus #201 and #202.
    let mut commit_issues: Vec<i64> = (1001..=1120).collect();
    commit_issues.push(201);
    commit_issues.push(202);
    let repo_dir = create_temp_git_repo_with_issue_commits(&commit_issues);
    let repo_dir_str = repo_dir.path().to_str().expect("utf8 path").to_string();

    let pr_url = format!("https://github.com/{TEST_REPO}/pull/501");
    let closed_issues = vec![
        closed_issue(201, "Closed with PR", Some((501, &pr_url))),
        closed_issue(999, "Unannounced closed issue", None),
    ];

    let scanner_calls = Arc::new(AtomicUsize::new(0));
    let scanner_calls_clone = Arc::clone(&scanner_calls);
    let before = issue_announcements_table_stats(&pool).await;

    sync_github_issues_for_repo_pg_with_adapter_and_mainline(
        &pool,
        TEST_REPO,
        &closed_issues,
        &NoopGitHubAdapter,
        move |_| {
            scanner_calls_clone.fetch_add(1, Ordering::SeqCst);
            crate::services::git::git_mainline_issue_numbers(&repo_dir_str)
                .expect("git mainline scan")
        },
    )
    .await
    .expect("sync should succeed");

    let after = issue_announcements_table_stats(&pool).await;
    let scan_delta = after.scans - before.scans;
    let update_delta = after.updates - before.updates;
    let select_scans = scan_delta - update_delta;

    assert_eq!(
        scanner_calls.load(Ordering::SeqCst),
        1,
        "git_mainline_issue_numbers should run once when an open announcement remains"
    );
    assert_eq!(update_delta, 2, "both open announcements should be updated");
    assert_eq!(
        select_scans, 1,
        "expected exactly 1 SELECT (batch preload) and 0 queries for non-announced commits; total_scans={scan_delta}, updates={update_delta}"
    );

    let row_201 = sqlx::query(
        "SELECT completed_at, completion_kind, completion_pr_number, completion_pr_url
         FROM issue_announcements
         WHERE repo = $1 AND issue_number = 201",
    )
    .bind(TEST_REPO)
    .fetch_one(&pool)
    .await
    .expect("fetch #201");
    assert!(
        row_201
            .try_get::<Option<chrono::DateTime<Utc>>, _>("completed_at")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        row_201
            .try_get::<Option<String>, _>("completion_kind")
            .unwrap()
            .as_deref(),
        Some("merged")
    );
    assert_eq!(
        row_201
            .try_get::<Option<i64>, _>("completion_pr_number")
            .unwrap(),
        Some(501)
    );
    assert_eq!(
        row_201
            .try_get::<Option<String>, _>("completion_pr_url")
            .unwrap()
            .as_deref(),
        Some(pr_url.as_str())
    );

    let row_202 = sqlx::query(
        "SELECT completed_at, completion_kind, completion_pr_number, completion_pr_url
         FROM issue_announcements
         WHERE repo = $1 AND issue_number = 202",
    )
    .bind(TEST_REPO)
    .fetch_one(&pool)
    .await
    .expect("fetch #202");
    assert!(
        row_202
            .try_get::<Option<chrono::DateTime<Utc>>, _>("completed_at")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        row_202
            .try_get::<Option<String>, _>("completion_kind")
            .unwrap()
            .as_deref(),
        Some("merged")
    );
    assert_eq!(
        row_202
            .try_get::<Option<i64>, _>("completion_pr_number")
            .unwrap(),
        None
    );
    assert_eq!(
        row_202
            .try_get::<Option<String>, _>("completion_pr_url")
            .unwrap(),
        None
    );

    let edits = harness.captured_edits();
    assert_eq!(edits.len(), 2, "expected exactly 2 Discord edit calls");
    assert_eq!(edits[0].1, "9001");
    assert_eq!(edits[1].1, "9002");

    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn all_open_announcements_closed_by_github_skips_git_scan() {
    let harness = MockDiscordHarness::start().await;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_github_repo(&pool, TEST_REPO).await;

    seed_open_announcement(&pool, TEST_REPO, 301, "Closed without PR", "7001", "9003").await;

    let scanner_calls = Arc::new(AtomicUsize::new(0));
    let scanner_calls_clone = Arc::clone(&scanner_calls);
    let closed_issues = vec![closed_issue(301, "Closed without PR", None)];

    sync_github_issues_for_repo_pg_with_adapter_and_mainline(
        &pool,
        TEST_REPO,
        &closed_issues,
        &NoopGitHubAdapter,
        move |_| {
            scanner_calls_clone.fetch_add(1, Ordering::SeqCst);
            vec![301]
        },
    )
    .await
    .expect("sync should succeed");

    assert_eq!(
        scanner_calls.load(Ordering::SeqCst),
        0,
        "git_mainline_issue_numbers must be skipped when all open announcements matched closed GitHub issues"
    );

    let row_301 = sqlx::query(
        "SELECT completed_at, completion_kind, completion_pr_number, completion_pr_url
         FROM issue_announcements
         WHERE repo = $1 AND issue_number = 301",
    )
    .bind(TEST_REPO)
    .fetch_one(&pool)
    .await
    .expect("fetch #301");
    assert!(
        row_301
            .try_get::<Option<chrono::DateTime<Utc>>, _>("completed_at")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        row_301
            .try_get::<Option<String>, _>("completion_kind")
            .unwrap()
            .as_deref(),
        Some("closed")
    );
    assert_eq!(
        row_301
            .try_get::<Option<i64>, _>("completion_pr_number")
            .unwrap(),
        None
    );
    assert_eq!(
        row_301
            .try_get::<Option<String>, _>("completion_pr_url")
            .unwrap(),
        None
    );
    assert_eq!(harness.captured_edits().len(), 1);

    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn single_issue_complete_issue_announcement_pg_still_works() {
    let harness = MockDiscordHarness::start().await;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;

    // Miss returns Ok(false).
    let missed = complete_issue_announcement_pg(
        &pool,
        IssueCompletionEvent {
            repo: TEST_REPO.to_string(),
            issue_number: 404,
            title: Some("Missing".to_string()),
            kind: IssueCompletionKind::Closed,
            pr_number: None,
            pr_url: None,
        },
    )
    .await
    .expect("miss should not error");
    assert!(!missed);

    // Hit returns Ok(true) and completes the row.
    seed_open_announcement(
        &pool,
        TEST_REPO,
        405,
        "Single issue completion",
        "7001",
        "9005",
    )
    .await;
    let completed = complete_issue_announcement_pg(
        &pool,
        IssueCompletionEvent {
            repo: TEST_REPO.to_string(),
            issue_number: 405,
            title: Some("Single issue completion".to_string()),
            kind: IssueCompletionKind::Closed,
            pr_number: None,
            pr_url: None,
        },
    )
    .await
    .expect("hit should succeed");
    assert!(completed);
    assert_eq!(harness.captured_edits().len(), 1);

    pool.close().await;
    db.drop().await;
}

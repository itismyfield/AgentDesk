fn is_card_scoped_worktree_path(path: &str, branch: Option<&str>) -> bool {
    let resolved_branch = branch
        .map(str::to_string)
        .or_else(|| crate::services::platform::shell::git_branch_name(path));
    let repo_root = crate::services::platform::resolve_repo_dir();
    let is_repo_root = repo_root.as_deref() == Some(path);
    let is_non_main_branch = resolved_branch
        .as_deref()
        .map(|value| value != "main" && value != "master")
        .unwrap_or(false);
    !is_repo_root || is_non_main_branch
}

// reason: work-dispatch classifier shared with the outbox route; lib-build
// callers are cfg/test-gated. See #3034.
#[allow(dead_code)]
fn is_work_dispatch_type(dispatch_type: Option<&str>) -> bool {
    matches!(dispatch_type, Some("implementation") | Some("rework"))
}

// reason: work-completion-evidence predicate for the dispatch-result gate;
// lib-build callers are cfg/test-gated. See #3034.
#[allow(dead_code)]
fn result_has_work_completion_evidence(result: &serde_json::Value) -> bool {
    json_string_field(result, "completed_commit").is_some()
        || json_string_field(result, "assistant_message").is_some()
        || result
            .get("agent_response_present")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        || json_string_field(result, "work_outcome").is_some()
}

async fn refresh_review_target_worktree_pg(
    pool: &PgPool,
    card_id: &str,
    context: &serde_json::Value,
    target: &DispatchExecutionTarget,
) -> Result<Option<DispatchExecutionTarget>> {
    // Codex round-4 followup: every `worktree_path: Some(...)` emission
    // below must go through the stable-clean probe. A HEAD-match alone is
    // not enough — a later rework or concurrent writer could have dirtied
    // the same checkout. Returning `Some(target.clone())` here used to
    // accept a stale dirty worktree.
    if let Some(recorded) = target.worktree_path.as_deref() {
        if let ReviewWorktreeProbe::Clean(clean_path) = stable_clean_probe_with_transient_retry(
            card_id,
            "refresh recorded",
            recorded,
            &target.reviewed_commit,
        )
        .await
        {
            return Ok(Some(DispatchExecutionTarget {
                reviewed_commit: target.reviewed_commit.clone(),
                branch: target.branch.clone(),
                worktree_path: Some(clean_path),
                target_repo: target.target_repo.clone(),
            }));
        }
        // Recorded path is missing, HEAD-mismatched, unstable, or dirty.
        // Don't accept it; let the issue-worktree / repo-dir fallbacks run
        // (they will themselves probe). If they also fail we emit a
        // commit-only target below.
    }

    if let Some(stale_path) = target.worktree_path.as_deref() {
        tracing::warn!(
            "[dispatch] Review dispatch for card {}: latest work target path '{}' no longer holds commit {} — attempting fallback",
            card_id,
            stale_path,
            &target.reviewed_commit[..8.min(target.reviewed_commit.len())]
        );
    }

    let resolve_context = if let Some(tr) = target.target_repo.as_deref() {
        let mut merged = context.clone();
        if let Some(obj) = merged.as_object_mut() {
            obj.insert("target_repo".to_string(), json!(tr));
        }
        std::borrow::Cow::Owned(merged)
    } else {
        std::borrow::Cow::Borrowed(context)
    };

    if let Some((wt_path, wt_branch, _wt_commit)) =
        resolve_card_worktree(pool, card_id, Some(resolve_context.as_ref())).await?
    {
        let active_probe = stable_clean_probe_with_transient_retry(
            card_id,
            "refresh active worktree",
            &wt_path,
            &target.reviewed_commit,
        )
        .await;
        if !matches!(active_probe, ReviewWorktreeProbe::NotMatching) {
            let branch = resolve_review_target_branch_pg(
                pool,
                card_id,
                &wt_path,
                &target.reviewed_commit,
                target.branch.as_deref().or(Some(wt_branch.as_str())),
            )
            .await
            .or(Some(wt_branch));
            let clean_wt = match active_probe {
                ReviewWorktreeProbe::Clean(path) => Some(path),
                ReviewWorktreeProbe::DirtyTransient(_) | ReviewWorktreeProbe::GitFailure(_) => None,
                ReviewWorktreeProbe::NotMatching => unreachable!("checked above"),
            };
            if clean_wt.is_some() {
                tracing::info!(
                    "[dispatch] Review dispatch for card {}: refreshed worktree path to active issue worktree '{}' for commit {}",
                    card_id,
                    wt_path,
                    &target.reviewed_commit[..8.min(target.reviewed_commit.len())]
                );
            } else {
                tracing::warn!(
                    "[dispatch] Review dispatch for card {}: active issue worktree '{}' failed stable-clean probe — emitting commit-only target for {}",
                    card_id,
                    wt_path,
                    &target.reviewed_commit[..8.min(target.reviewed_commit.len())]
                );
            }
            return Ok(Some(DispatchExecutionTarget {
                reviewed_commit: target.reviewed_commit.clone(),
                branch,
                worktree_path: clean_wt,
                target_repo: target.target_repo.clone(),
            }));
        }

        tracing::warn!(
            "[dispatch] Review dispatch for card {}: active issue worktree HEAD does not match reviewed commit {} — skipping path refresh",
            card_id,
            &target.reviewed_commit[..8.min(target.reviewed_commit.len())]
        );
    }

    let fallback_repo_dir = if let Some(value) = target.target_repo.as_deref() {
        crate::services::platform::shell::resolve_repo_dir_for_target(Some(value))
            .ok()
            .flatten()
    } else {
        None
    };
    let fallback_repo_dir = match fallback_repo_dir {
        Some(repo_dir) => Some(repo_dir),
        None => resolve_card_repo_dir_with_context_pg(
            pool,
            card_id,
            Some(context),
            "recover review target repo",
        )
        .await
        .ok()
        .flatten(),
    };

    if let Some(repo_dir) = fallback_repo_dir {
        let repo_probe = stable_clean_probe_with_transient_retry(
            card_id,
            "refresh fallback repo_dir",
            &repo_dir,
            &target.reviewed_commit,
        )
        .await;
        if !matches!(repo_probe, ReviewWorktreeProbe::NotMatching) {
            let branch = resolve_review_target_branch_pg(
                pool,
                card_id,
                &repo_dir,
                &target.reviewed_commit,
                target.branch.as_deref(),
            )
            .await;
            let clean_repo = match repo_probe {
                ReviewWorktreeProbe::Clean(path) => Some(path),
                ReviewWorktreeProbe::DirtyTransient(_) | ReviewWorktreeProbe::GitFailure(_) => None,
                ReviewWorktreeProbe::NotMatching => unreachable!("checked above"),
            };
            if clean_repo.is_some() {
                tracing::info!(
                    "[dispatch] Review dispatch for card {}: falling back to repo dir '{}' for commit {} after stale worktree cleanup",
                    card_id,
                    repo_dir,
                    &target.reviewed_commit[..8.min(target.reviewed_commit.len())]
                );
            } else {
                tracing::warn!(
                    "[dispatch] Review dispatch for card {}: fallback repo dir '{}' failed stable-clean probe — emitting commit-only target for {}",
                    card_id,
                    repo_dir,
                    &target.reviewed_commit[..8.min(target.reviewed_commit.len())]
                );
            }
            return Ok(Some(DispatchExecutionTarget {
                reviewed_commit: target.reviewed_commit.clone(),
                branch,
                worktree_path: clean_repo,
                target_repo: target.target_repo.clone(),
            }));
        }

        tracing::warn!(
            "[dispatch] Review dispatch for card {}: repo_dir '{}' HEAD does not match reviewed commit {} — emitting reviewed_commit without worktree_path",
            card_id,
            repo_dir,
            &target.reviewed_commit[..8.min(target.reviewed_commit.len())]
        );
        if git_commit_exists(&repo_dir, &target.reviewed_commit) {
            let branch = resolve_review_target_branch_pg(
                pool,
                card_id,
                &repo_dir,
                &target.reviewed_commit,
                target.branch.as_deref(),
            )
            .await;
            return Ok(Some(DispatchExecutionTarget {
                reviewed_commit: target.reviewed_commit.clone(),
                branch,
                worktree_path: None,
                target_repo: target.target_repo.clone(),
            }));
        }
    }

    tracing::warn!(
        "[dispatch] Review dispatch for card {}: no usable worktree or repo path contains commit {} after stale worktree cleanup",
        card_id,
        &target.reviewed_commit[..8.min(target.reviewed_commit.len())]
    );
    Ok(None)
}

async fn latest_completed_work_dispatch_target_pg(
    pool: &PgPool,
    kanban_card_id: &str,
) -> Option<DispatchExecutionTarget> {
    let (result_raw, context_raw): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT result::text, context::text
         FROM task_dispatches
         WHERE kanban_card_id = $1
           AND dispatch_type IN ('implementation', 'rework')
           AND status = 'completed'
         ORDER BY updated_at DESC, id DESC
         LIMIT 1",
    )
    .bind(kanban_card_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()?;

    let result_json = result_raw
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
    let context_json = context_raw
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());

    let raw_path = result_json
        .as_ref()
        .and_then(|v| json_string_field(v, "completed_worktree_path"))
        .or_else(|| {
            result_json
                .as_ref()
                .and_then(|v| json_string_field(v, "worktree_path"))
        })
        .or_else(|| {
            context_json
                .as_ref()
                .and_then(|v| json_string_field(v, "worktree_path"))
        });
    let raw_branch = result_json
        .as_ref()
        .and_then(|v| json_string_field(v, "completed_branch"))
        .or_else(|| {
            result_json
                .as_ref()
                .and_then(|v| json_string_field(v, "worktree_branch"))
        })
        .or_else(|| {
            result_json
                .as_ref()
                .and_then(|v| json_string_field(v, "branch"))
        })
        .or_else(|| {
            context_json
                .as_ref()
                .and_then(|v| json_string_field(v, "worktree_branch"))
        })
        .or_else(|| {
            context_json
                .as_ref()
                .and_then(|v| json_string_field(v, "branch"))
        })
        .map(str::to_string);

    let (path, branch) = match raw_path {
        Some(candidate) if std::path::Path::new(candidate).is_dir() => {
            (Some(candidate), raw_branch)
        }
        Some(stale) => {
            tracing::warn!(
                "[dispatch] Card {}: dropping stale completed-work worktree metadata — recorded path '{}' no longer exists; clearing branch '{}' and falling back to fresh worktree resolution",
                kanban_card_id,
                stale,
                raw_branch.as_deref().unwrap_or("<none>")
            );
            (None, None)
        }
        None => (None, raw_branch),
    };
    let reviewed_commit = result_json
        .as_ref()
        .and_then(|v| json_string_field(v, "completed_commit"))
        .or_else(|| {
            result_json
                .as_ref()
                .and_then(|v| json_string_field(v, "head_sha"))
        })
        .or_else(|| {
            result_json
                .as_ref()
                .and_then(|v| json_string_field(v, "reviewed_commit"))
        })
        .or_else(|| {
            context_json
                .as_ref()
                .and_then(|v| json_string_field(v, "completed_commit"))
        })
        .or_else(|| {
            context_json
                .as_ref()
                .and_then(|v| json_string_field(v, "head_sha"))
        })
        .or_else(|| {
            context_json
                .as_ref()
                .and_then(|v| json_string_field(v, "reviewed_commit"))
        })
        .map(str::to_string);
    let target_repo = match context_json
        .as_ref()
        .and_then(|v| json_string_field(v, "target_repo"))
        .or_else(|| {
            result_json
                .as_ref()
                .and_then(|v| json_string_field(v, "target_repo"))
        })
        .map(str::to_string)
    {
        Some(value) => Some(value),
        None => resolve_card_target_repo_ref(pool, kanban_card_id, None).await,
    };

    if let Some(reviewed_commit) = reviewed_commit {
        let fallback_repo_dir = if let Some(value) = target_repo.as_deref() {
            crate::services::platform::shell::resolve_repo_dir_for_target(Some(value))
                .ok()
                .flatten()
        } else {
            None
        };
        let fallback_repo_dir = match fallback_repo_dir {
            Some(repo_dir) => Some(repo_dir),
            None => resolve_card_repo_dir_with_context_pg(
                pool,
                kanban_card_id,
                None,
                "recover completed work repo",
            )
            .await
            .ok()
            .flatten(),
        };
        let worktree_path = path.map(str::to_string).or(fallback_repo_dir);
        let issue_branch_hint = load_card_issue_repo_pg(pool, kanban_card_id)
            .await
            .and_then(|(issue_number, _)| issue_number.map(|value| value.to_string()));
        let branch = branch
            .or_else(|| {
                worktree_path.as_deref().and_then(|path| {
                    crate::services::platform::shell::git_branch_containing_commit(
                        path,
                        &reviewed_commit,
                        None,
                        issue_branch_hint.as_deref(),
                    )
                })
            })
            .or_else(|| {
                worktree_path
                    .as_deref()
                    .and_then(crate::services::platform::shell::git_branch_name)
            });
        return Some(DispatchExecutionTarget {
            reviewed_commit,
            branch,
            worktree_path,
            target_repo,
        });
    }

    let trusted_path =
        path.filter(|candidate| is_card_scoped_worktree_path(candidate, branch.as_deref()));

    trusted_path
        .and_then(execution_target_from_dir)
        .map(|mut target| {
            target.target_repo = target_repo;
            target
        })
}

/// #1563 RC9 helper: latest completed/review commit for this card. Looks at
/// task_dispatches JSON across implementation and rework dispatches in
/// completed status. Used to skip the dirty-worktree guard in the repo-HEAD
/// fallback when we already have a stable commit pin for the card's review
/// target.
async fn latest_completed_dispatch_commit_for_card_pg(
    pool: &PgPool,
    kanban_card_id: &str,
) -> Option<String> {
    // #2237 item 5 (revised after Codex round 1): the previous CTE cast
    // `result::TEXT::jsonb` and `context::TEXT::jsonb` directly. A single
    // legacy/partial-write row with non-JSON garbage would raise a Postgres
    // cast error that aborted the entire query, and the `.ok().flatten()`
    // sink silently dropped the failure — masking the data quality issue
    // AND breaking the dirty-worktree fallback for every card the query
    // touched.
    //
    // Codex's review (high) pointed out that even a regex-prefix check
    // like `^\s*\{` lets a *truncated* object such as `{` or
    // `{"completed_commit":` through, which then still aborts the cast.
    // The robust fix is to stop doing the JSON parsing in Postgres
    // entirely: fetch the candidate rows in order and parse `result`/
    // `context` as JSON in Rust, where a per-row parse failure is local
    // and recoverable. This also keeps the implementation portable
    // across Postgres versions (no `pg_input_is_valid` dependency) and
    // makes parse failures observable via warn-level logs.
    let rows = match sqlx::query_as::<_, (Option<String>, Option<String>)>(
        "SELECT result::TEXT, context::TEXT
         FROM task_dispatches
         WHERE kanban_card_id = $1
           AND dispatch_type IN ('implementation', 'rework')
           AND status = 'completed'
         ORDER BY updated_at DESC, id DESC",
    )
    .bind(kanban_card_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(
                "[dispatch] latest_completed_dispatch_commit_for_card_pg query failed for card {}: {}. \
                 Treating as 'no completed commit' so the caller can fall through to other resolvers.",
                kanban_card_id,
                error
            );
            return None;
        }
    };

    const COMMIT_KEYS: [&str; 3] = ["completed_commit", "head_sha", "reviewed_commit"];

    fn first_commit_from_blob(
        blob: Option<&str>,
        kanban_card_id: &str,
        column: &str,
    ) -> Option<String> {
        let text = blob.map(str::trim).filter(|value| !value.is_empty())?;
        match serde_json::from_str::<serde_json::Value>(text) {
            Ok(serde_json::Value::Object(obj)) => {
                for key in COMMIT_KEYS {
                    if let Some(value) = obj.get(key).and_then(|v| v.as_str()) {
                        let trimmed = value.trim();
                        if !trimmed.is_empty() {
                            return Some(trimmed.to_string());
                        }
                    }
                }
                None
            }
            Ok(_) => None,
            Err(parse_err) => {
                tracing::warn!(
                    "[dispatch] task_dispatches.{} for card {} failed to parse as JSON ({}); \
                     skipping row for commit-pin extraction.",
                    column,
                    kanban_card_id,
                    parse_err
                );
                None
            }
        }
    }

    for (result_blob, context_blob) in rows {
        if let Some(commit) =
            first_commit_from_blob(result_blob.as_deref(), kanban_card_id, "result")
        {
            return Some(commit);
        }
        if let Some(commit) =
            first_commit_from_blob(context_blob.as_deref(), kanban_card_id, "context")
        {
            return Some(commit);
        }
    }

    None
}

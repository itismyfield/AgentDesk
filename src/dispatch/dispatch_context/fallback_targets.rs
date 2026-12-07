fn execution_target_from_dir(dir: &str) -> Option<DispatchExecutionTarget> {
    if !std::path::Path::new(dir).is_dir() {
        return None;
    }
    let reviewed_commit = crate::services::platform::git_head_commit(dir)?;
    let checked_out_branch = crate::services::platform::shell::git_branch_name(dir);
    let branch = crate::services::platform::shell::git_branch_containing_commit(
        dir,
        &reviewed_commit,
        checked_out_branch.as_deref(),
        None,
    )
    .or(checked_out_branch);
    Some(DispatchExecutionTarget {
        reviewed_commit,
        branch,
        worktree_path: Some(dir.to_string()),
        target_repo: None,
    })
}

/// Codex round-4: determine whether `worktree_path` and `repo_dir` describe
/// the same underlying git repository (same object store / common dir).
///
/// Used to refuse `pr_tracking.worktree_path` values that point at a
/// completely different checkout, even when `pr_tracking.repo_id` matches
/// the card's scope. A foreign `worktree_path` recorded against the same
/// `repo_id` would otherwise be treated as a valid review surface.
fn worktree_path_belongs_to_repo(worktree_path: &str, repo_dir: &str) -> bool {
    if worktree_path.is_empty() || repo_dir.is_empty() {
        return false;
    }
    let common_dir = |dir: &str| -> Option<std::path::PathBuf> {
        let output = GitCommand::new()
            .repo(dir)
            .args(["rev-parse", "--git-common-dir"])
            .run_output()
            .ok()?;
        let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if raw.is_empty() {
            return None;
        }
        let pb = std::path::PathBuf::from(&raw);
        let absolute = if pb.is_absolute() {
            pb
        } else {
            std::path::PathBuf::from(dir).join(pb)
        };
        // Fail-closed on canonicalize errors: a partial-FS glitch (EACCES on
        // a parent, NFS hiccup) that canonicalizes one side but not the
        // other would otherwise compare raw vs. resolved paths and produce
        // a silent false-negative. Returning None here forces the caller's
        // fail-closed branch and surfaces the failure in logs.
        match std::fs::canonicalize(&absolute) {
            Ok(canon) => Some(canon),
            Err(err) => {
                tracing::warn!(
                    target: "dispatch_context",
                    path = %absolute.display(),
                    error = %err,
                    "worktree_path_belongs_to_repo: canonicalize failed; treating as foreign"
                );
                None
            }
        }
    };
    match (common_dir(worktree_path), common_dir(repo_dir)) {
        (Some(a), Some(b)) => a == b,
        // If either side cannot answer, fail-closed.
        _ => false,
    }
}

async fn resolve_card_issue_commit_target_pg(
    pool: &PgPool,
    card_id: &str,
    context: Option<&serde_json::Value>,
) -> Result<Option<DispatchExecutionTarget>> {
    let Some((issue_number, _repo_id)) = load_card_issue_repo_pg(pool, card_id).await else {
        return Ok(None);
    };
    let Some(issue_number) = issue_number else {
        return Ok(None);
    };
    let Some(repo_dir) =
        resolve_card_repo_dir_with_context_pg(pool, card_id, context, "resolve commit target repo")
            .await?
    else {
        return Ok(None);
    };
    let Some(reviewed_commit) =
        crate::services::platform::find_latest_commit_for_issue(&repo_dir, issue_number)
    else {
        return Ok(None);
    };
    let issue_branch_hint = issue_number.to_string();
    let branch = crate::services::platform::shell::git_branch_containing_commit(
        &repo_dir,
        &reviewed_commit,
        None,
        Some(&issue_branch_hint),
    )
    .or_else(|| crate::services::platform::shell::git_branch_name(&repo_dir))
    .or(Some("main".to_string()));
    let worktree_path = probe_clean_worktree_with_transient_retry(
        card_id,
        "issue-commit fallback repo",
        &repo_dir,
        &reviewed_commit,
    )
    .await;
    Ok(Some(DispatchExecutionTarget {
        reviewed_commit,
        branch,
        worktree_path,
        target_repo: resolve_card_target_repo_ref(pool, card_id, context).await,
    }))
}

/// Recover the (`pr_tracking.repo_id`)-bound repo identifier and return the
/// pair (target_repo, repo_dir) used by review dispatch fallbacks.
///
/// Returned `target_repo` is the *pr_tracking* repo_id when present (the
/// value the PR is tracked against), falling back to the card's scope only
/// when pr_tracking has no recorded repo. The `repo_dir` is the filesystem
/// path that target_repo resolves to.
async fn pr_tracking_repo_binding(
    pool: &PgPool,
    card_id: &str,
    context: Option<&serde_json::Value>,
    pr_tracking_repo_id: Option<String>,
) -> (Option<String>, Option<String>) {
    let target_repo = match pr_tracking_repo_id {
        Some(value) => Some(value),
        None => resolve_card_target_repo_ref(pool, card_id, context).await,
    };
    let repo_dir = if let Some(value) = target_repo.as_deref() {
        crate::services::platform::shell::resolve_repo_dir_for_target(Some(value))
            .ok()
            .flatten()
    } else {
        None
    };
    let repo_dir = match repo_dir {
        Some(repo_dir) => Some(repo_dir),
        None => resolve_card_repo_dir_with_context_pg(
            pool,
            card_id,
            context,
            "recover pr_tracking review target repo",
        )
        .await
        .ok()
        .flatten(),
    };
    (target_repo, repo_dir)
}

async fn resolve_pr_tracking_review_target_pg(
    pool: &PgPool,
    card_id: &str,
    context: Option<&serde_json::Value>,
) -> Result<Option<DispatchExecutionTarget>> {
    let Some((repo_id, tracked_worktree_path, tracked_branch, head_sha)) = sqlx::query_as::<
        _,
        (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        ),
    >(
        "SELECT repo_id, worktree_path, branch, head_sha
         FROM pr_tracking
         WHERE card_id = $1
           AND head_sha IS NOT NULL
           AND length(trim(head_sha)) > 0
         ORDER BY updated_at DESC
         LIMIT 1",
    )
    .bind(card_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| anyhow::anyhow!("load postgres pr_tracking target for {card_id}: {error}"))?
    else {
        return Ok(None);
    };

    let Some(reviewed_commit) = head_sha
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };

    // #2254 item 6 — repo cross-check (Codex round-3: strict).
    //
    // `pr_tracking.head_sha` is an unauthenticated string commit pointer. If
    // the pr_tracking row is bound to a different repo than the card (e.g.
    // a mis-routed integration write, or a submodule / cherry-pick where
    // the commit hash literally exists in two repos), we must not emit that
    // head_sha as the review target — the reviewer would run on unrelated
    // code.
    //
    // Strict rule: when pr_tracking has a non-empty `repo_id`, that value
    // MUST resolve to the same local repo as the card's canonical scope
    // (the card's own `repo_id`, falling back to the per-deployment default
    // repo when the card row's column is NULL). Any of the following
    // outcomes is treated as "unprovable equivalence" and rejects the
    // pr_tracking head_sha:
    //   - pr_tracking.repo_id and card scope refer to different repos
    //   - either side cannot be resolved to a local path
    //   - the card has no recoverable canonical repo at all
    let pr_tracking_repo_id = repo_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if let Some(pr_repo) = pr_tracking_repo_id.as_deref() {
        // `resolve_card_target_repo_ref` already encodes the
        // "card.repo_id or default repo" fallback, so a NULL
        // `kanban_cards.repo_id` does not silently bypass the check.
        let card_scope_repo = resolve_card_target_repo_ref(pool, card_id, context).await;
        let mismatch = match card_scope_repo.as_deref() {
            Some(card_repo) => {
                historical_target_repo_differs_from_card(Some(pr_repo), Some(card_repo))
            }
            // No anchor to verify against — reject to fail-closed.
            None => true,
        };
        if mismatch {
            tracing::warn!(
                "[dispatch] Review dispatch for card {}: pr_tracking.repo_id '{}' cannot be proven equivalent to card scope '{:?}' — refusing pr_tracking head_sha {} (#2254 item 6)",
                card_id,
                pr_repo,
                card_scope_repo.as_deref(),
                &reviewed_commit[..8.min(reviewed_commit.len())]
            );
            return Ok(None);
        }
    }

    let (target_repo, repo_dir) =
        pr_tracking_repo_binding(pool, card_id, context, pr_tracking_repo_id).await;

    let tracked_worktree_path = tracked_worktree_path
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let mut branch = tracked_branch
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    // Codex round-4: anchor the commit in the *verified* card-scope repo
    // before trusting any other lookup. A pr_tracking row could carry a
    // matching `repo_id` (so the round-3 cross-check passes) but still
    // record a `worktree_path` pointing at an unrelated checkout. Without
    // requiring the commit to be present in the card-scope `repo_dir`, we
    // would happily use the foreign worktree as `commit_lookup_dir` and
    // emit a target that points the reviewer at unrelated code.
    let commit_lookup_dir;
    let mut worktree_path = None;

    if let Some(card_repo_dir) = repo_dir.as_deref() {
        if git_commit_exists(card_repo_dir, &reviewed_commit) {
            commit_lookup_dir = Some(card_repo_dir.to_string());
        } else {
            tracing::warn!(
                "[dispatch] Review dispatch for card {}: pr_tracking head_sha {} is not present in card-scope repo '{}' — refusing to recover from external worktree (#2254 round-4)",
                card_id,
                &reviewed_commit[..8.min(reviewed_commit.len())],
                card_repo_dir
            );
            return Ok(None);
        }
    } else {
        // No verifiable card-scope repo at all — we cannot anchor the
        // commit's repo identity.
        tracing::warn!(
            "[dispatch] Review dispatch for card {}: pr_tracking head_sha {} has no card-scope repo to verify against — refusing",
            card_id,
            &reviewed_commit[..8.min(reviewed_commit.len())]
        );
        return Ok(None);
    }

    // Now `repo_dir` is verified to contain the reviewed commit. The
    // tracked worktree (if any) may emit `worktree_path` only when (a) it
    // lies inside the verified card-scope repo (same git common dir) and
    // (b) it currently has the commit checked out with a stable-clean
    // tree.
    if let Some(path) = tracked_worktree_path.as_deref() {
        if worktree_path_belongs_to_repo(path, repo_dir.as_deref().unwrap_or(""))
            && git_commit_exists(path, &reviewed_commit)
        {
            // #2254 item 4: retry once on transient-dirty before falling back.
            worktree_path = probe_clean_worktree_with_transient_retry(
                card_id,
                "pr_tracking",
                path,
                &reviewed_commit,
            )
            .await;
        } else {
            tracing::warn!(
                "[dispatch] Review dispatch for card {}: pr_tracking worktree_path '{}' does not belong to card-scope repo '{}' — ignoring as worktree source",
                card_id,
                path,
                repo_dir.as_deref().unwrap_or("<unknown>")
            );
        }
    }

    if let Some(card_repo_dir) = repo_dir.as_deref() {
        if worktree_path.is_none() {
            worktree_path = probe_clean_worktree_with_transient_retry(
                card_id,
                "pr_tracking repo",
                card_repo_dir,
                &reviewed_commit,
            )
            .await;
        }
    }

    let Some(commit_lookup_dir) = commit_lookup_dir else {
        tracing::warn!(
            "[dispatch] Review dispatch for card {}: pr_tracking head_sha {} is not recoverable from its worktree or repo mapping",
            card_id,
            &reviewed_commit[..8.min(reviewed_commit.len())]
        );
        return Ok(None);
    };

    branch = resolve_review_target_branch_pg(
        pool,
        card_id,
        &commit_lookup_dir,
        &reviewed_commit,
        branch.as_deref(),
    )
    .await
    .or(branch);

    Ok(Some(DispatchExecutionTarget {
        reviewed_commit,
        branch,
        worktree_path,
        target_repo,
    }))
}

async fn execution_target_from_dir_blocking_async(dir: &str) -> Option<DispatchExecutionTarget> {
    let dir_owned = dir.to_string();
    match tokio::task::spawn_blocking(move || execution_target_from_dir(&dir_owned)).await {
        Ok(target) => target,
        Err(join_err) => {
            tracing::warn!(
                "[dispatch] spawn_blocking join failed while resolving repo HEAD target '{}': {}",
                dir,
                join_err
            );
            None
        }
    }
}

async fn resolve_repo_head_fallback_target_pg(
    pool: &PgPool,
    kanban_card_id: &str,
    context: Option<&serde_json::Value>,
) -> Result<Option<DispatchExecutionTarget>> {
    let Some(repo_dir) = resolve_card_repo_dir_with_context_pg(
        pool,
        kanban_card_id,
        context,
        "resolve repo-root HEAD fallback target",
    )
    .await?
    else {
        return Ok(None);
    };

    // #1563 RC9 (refined #2254 Codex round-4): when the card already has a
    // completed implementation dispatch with a recorded completed_commit,
    // prefer that commit over repo HEAD. Concurrent sub-issues can leave
    // the main worktree contaminated, but the review target is the
    // implementation commit — not whatever HEAD currently points at — so
    // dirty paths in the worktree do not threaten *commit-level* review
    // correctness when we have a stable commit pin.
    //
    // HOWEVER, emitting `worktree_path = repo_dir` without verifying that
    // HEAD actually matches the pinned commit AND the worktree is clean
    // would point the reviewer at potentially unrelated on-disk state
    // (different HEAD, dirty tracked changes). Codex round-4: gate the
    // worktree_path emission behind the stable-clean exact-HEAD probe;
    // fall back to commit-only review when the probe fails.
    if let Some(commit) = latest_completed_dispatch_commit_for_card_pg(pool, kanban_card_id).await {
        let probed = probe_clean_worktree_with_transient_retry(
            kanban_card_id,
            "repo-head completed_commit",
            &repo_dir,
            &commit,
        )
        .await;
        let mut target = DispatchExecutionTarget {
            reviewed_commit: commit,
            branch: crate::services::platform::shell::git_branch_name(&repo_dir),
            worktree_path: probed,
            target_repo: None,
        };
        target.target_repo = resolve_card_target_repo_ref(pool, kanban_card_id, context).await;
        return Ok(Some(target));
    }

    let Some(mut target) = execution_target_from_dir_blocking_async(&repo_dir).await else {
        return Ok(None);
    };
    match stable_clean_probe_with_transient_retry(
        kanban_card_id,
        "repo-head fallback",
        &repo_dir,
        &target.reviewed_commit,
    )
    .await
    {
        ReviewWorktreeProbe::Clean(path) => {
            target.worktree_path = Some(path);
        }
        ReviewWorktreeProbe::DirtyTransient(dirty_paths) => {
            anyhow::bail!(
                "Cannot create review dispatch for card {}: repo-root HEAD fallback is unsafe while tracked changes exist{}",
                kanban_card_id,
                dirty_paths_sample(&dirty_paths)
            );
        }
        ReviewWorktreeProbe::GitFailure(err) => {
            anyhow::bail!(
                "Cannot create review dispatch for card {}: repo-root HEAD fallback is unsafe — git status check failed for '{}': {}",
                kanban_card_id,
                repo_dir,
                err
            );
        }
        ReviewWorktreeProbe::NotMatching => {
            tracing::warn!(
                "[dispatch] Review dispatch for card {}: repo-root HEAD fallback changed while probing '{}' — skipping unsafe worktree_path",
                kanban_card_id,
                repo_dir
            );
            return Ok(None);
        }
    }
    target.target_repo = resolve_card_target_repo_ref(pool, kanban_card_id, context).await;
    Ok(Some(target))
}

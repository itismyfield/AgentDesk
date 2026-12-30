use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use crate::services::git::{GitCommand, GitCommandError};
use crate::utils::input_validation::validate_agent_id;

fn agent_channel_for_provider<'a>(
    agent: &'a crate::config::AgentDef,
    provider: Option<&str>,
) -> Option<&'a crate::config::AgentChannelConfig> {
    let provider = provider
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(agent.provider.as_str());

    agent
        .channels
        .get(provider)
        .or_else(|| {
            crate::services::provider::registry::supported_provider_ids()
                .into_iter()
                .find_map(|id| agent.channels.get(id))
        })
        .or_else(|| agent.channels.first_present().map(|(_, channel)| channel))
}

fn resolve_configured_path(runtime_root: &Path, raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(expanded) = crate::runtime_layout::expand_user_path(trimmed) {
        return expanded;
    }
    let path = PathBuf::from(trimmed);
    if path.is_absolute() {
        path
    } else {
        crate::runtime_layout::config_dir(runtime_root).join(path)
    }
}

fn git_command_error_detail(error: &GitCommandError) -> String {
    let stderr = error.stderr_text();
    if stderr.is_empty() {
        error.to_string()
    } else {
        stderr
    }
}

pub(crate) fn resolve_agent_prompt_path(agent_id: &str, provider: Option<&str>) -> Option<PathBuf> {
    checked_agent_prompt_path(agent_id, provider).ok()
}

fn checked_agent_prompt_path(agent_id: &str, provider: Option<&str>) -> Result<PathBuf, String> {
    validate_agent_id(agent_id)?;
    let runtime_root =
        crate::config::runtime_root().ok_or("AGENTDESK runtime root could not be resolved")?;
    let (config, _, _) = crate::config::config_path::load_agent_setup_config(&runtime_root)?;

    if let Some(agent) = config.agents.iter().find(|agent| agent.id == agent_id)
        && let Some(path) = agent_channel_for_provider(agent, provider)
            .and_then(crate::config::AgentChannelConfig::prompt_file)
    {
        return Ok(resolve_configured_path(&runtime_root, &path));
    }

    crate::services::channel_roles::config_projection::default_prompt_path(agent_id)
        .map(PathBuf::from)
        .ok_or_else(|| "Agent prompt path could not be resolved".to_owned())
}

async fn run_prompt_auto_commit(
    prompt_path: &Path,
    message: Option<&str>,
) -> Result<Value, String> {
    let repo_dir = prompt_path
        .parent()
        .ok_or_else(|| format!("prompt path '{}' has no parent", prompt_path.display()))?;
    let message = message
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("Update agent prompt from dashboard")
        .to_string();

    let git = |step: &'static str, args: Vec<String>| {
        let repo = repo_dir.to_path_buf();
        let path = prompt_path.to_path_buf();
        async move {
            tokio::task::spawn_blocking(move || {
                GitCommand::new()
                    .repo(&repo)
                    .arg("--literal-pathspecs")
                    .args(&args)
                    .arg("--")
                    .arg(&path)
                    .run_output()
            })
            .await
            .map_err(|error| format!("git {step} prompt join failed: {error}"))
            .and_then(|output| {
                output.map_err(|error| {
                    format!(
                        "git {step} prompt failed: {}",
                        git_command_error_detail(&error)
                    )
                })
            })
        }
    };
    git("add", vec!["add".into()]).await?;
    let commit = git(
        "commit",
        vec![
            "commit".into(),
            "-m".into(),
            message.clone(),
            "--only".into(),
        ],
    )
    .await?;

    Ok(json!({
        "message": message,
        "stdout": String::from_utf8_lossy(&commit.stdout).trim(),
    }))
}

pub(crate) async fn write_prompt_if_changed(
    agent_id: &str,
    content: &str,
    auto_commit: bool,
    commit_message: Option<&str>,
) -> Result<Value, String> {
    let prompt_path = checked_agent_prompt_path(agent_id, None)?;
    write_prompt_at_path_if_changed(&prompt_path, content, auto_commit, commit_message).await
}

async fn write_prompt_at_path_if_changed(
    prompt_path: &Path,
    content: &str,
    auto_commit: bool,
    commit_message: Option<&str>,
) -> Result<Value, String> {
    let existing = std::fs::read_to_string(prompt_path).ok();
    if existing.as_deref() == Some(content) {
        return Ok(json!({
            "changed": false,
            "path": prompt_path.display().to_string(),
            "auto_commit": Value::Null,
        }));
    }
    if let Some(parent) = prompt_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create prompt dir '{}': {error}", parent.display()))?;
    }
    std::fs::write(prompt_path, content)
        .map_err(|error| format!("write prompt '{}': {error}", prompt_path.display()))?;
    let auto_commit_result = if auto_commit {
        match run_prompt_auto_commit(prompt_path, commit_message).await {
            Ok(value) => value,
            Err(error) => json!({ "error": error }),
        }
    } else {
        Value::Null
    };
    Ok(json!({
        "changed": true,
        "path": prompt_path.display().to_string(),
        "auto_commit": auto_commit_result,
    }))
}

#[cfg(test)]
mod prompt_auto_commit_tests {
    use std::path::Path;

    #[tokio::test]
    async fn invalid_config_does_not_redirect_a_prompt_write() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let path = crate::runtime_layout::config_file_path(root.path());
        crate::config::test_env::assert_test_config_write_within_root(root.path(), &path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let fallback = crate::runtime_layout::managed_agents_root(root.path())
            .join("helper")
            .join("IDENTITY.md");
        let save = || super::write_prompt_if_changed("helper", "hello", false, None);
        std::fs::write(&path, "[").unwrap();
        assert!(save().await.is_err());
        assert!(!fallback.exists());
        std::fs::write(&path, "server: {}").unwrap();
        save().await.unwrap();
        assert_eq!(std::fs::read_to_string(fallback).unwrap(), "hello");
    }

    fn git(repo: &Path, args: &[&str]) -> Vec<u8> {
        let output = super::GitCommand::new()
            .repo(repo)
            .args(args)
            .run_output()
            .unwrap();
        output.stdout
    }

    fn fixture(prompt: &str, tracked: bool) -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        git(repo, &["init", "-q"]);
        git(repo, &["config", "user.name", "Prompt test"]);
        git(
            repo,
            &["config", "user.email", "prompt-test@example.invalid"],
        );
        git(repo, &["config", "commit.gpgsign", "false"]);
        git(repo, &["config", "core.hooksPath", ".git/no-hooks"]);
        std::fs::write(repo.join("unrelated.txt"), "base\n").unwrap();
        std::fs::write(repo.join("worktree.txt"), "base\n").unwrap();
        std::fs::write(repo.join("prompta.md"), "base\n").unwrap();
        if tracked {
            std::fs::write(repo.join(prompt), "old prompt\n").unwrap();
        }
        git(repo, &["add", "."]);
        git(repo, &["commit", "-qm", "Initial"]);
        std::fs::write(repo.join("unrelated.txt"), "staged\n").unwrap();
        std::fs::write(repo.join("prompta.md"), "staged\n").unwrap();
        git(repo, &["add", "unrelated.txt", "prompta.md"]);
        std::fs::write(repo.join("unrelated.txt"), "staged plus unstaged\n").unwrap();
        std::fs::write(repo.join("worktree.txt"), "unstaged\n").unwrap();
        std::fs::write(repo.join(prompt), "new prompt\n").unwrap();
        temp
    }

    fn unrelated_state(repo: &Path) -> Vec<Vec<u8>> {
        vec![
            git(
                repo,
                &[
                    "diff",
                    "--cached",
                    "--binary",
                    "--",
                    "unrelated.txt",
                    "worktree.txt",
                    "prompta.md",
                ],
            ),
            git(
                repo,
                &[
                    "diff",
                    "--binary",
                    "--",
                    "unrelated.txt",
                    "worktree.txt",
                    "prompta.md",
                ],
            ),
            git(
                repo,
                &[
                    "ls-files",
                    "--stage",
                    "--",
                    "unrelated.txt",
                    "worktree.txt",
                    "prompta.md",
                ],
            ),
            std::fs::read(repo.join("unrelated.txt")).unwrap(),
            std::fs::read(repo.join("worktree.txt")).unwrap(),
            std::fs::read(repo.join("prompta.md")).unwrap(),
        ]
    }

    #[tokio::test]
    async fn prompt_auto_commit_only_commits_requested_path_and_preserves_other_changes() {
        for (prompt, tracked) in [
            ("prompt.md", true),
            ("-prompt[ab].md", true),
            ("prompt[ab].md", true),
            ("new prompt.md", false),
        ] {
            let temp = fixture(prompt, tracked);
            let repo = temp.path();
            let before = unrelated_state(repo);
            let result = super::run_prompt_auto_commit(&repo.join(prompt), Some("Prompt only"))
                .await
                .unwrap();
            assert_eq!(result["message"], "Prompt only");
            assert_eq!(
                git(
                    repo,
                    &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]
                ),
                format!("{prompt}\n").into_bytes()
            );
            assert_eq!(
                git(repo, &["show", &format!("HEAD:{prompt}")]),
                b"new prompt\n"
            );
            assert_eq!(unrelated_state(repo), before);
        }
    }

    #[tokio::test]
    async fn prompt_auto_commit_failure_preserves_unrelated_index_and_worktree() {
        let temp = fixture("prompt.md", true);
        let repo = temp.path();
        let before = unrelated_state(repo);
        let head = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["config", "commit.gpgsign", "true"]);
        git(repo, &["config", "gpg.format", "openpgp"]);
        git(
            repo,
            &[
                "config",
                "gpg.program",
                repo.join("missing-signing-program").to_str().unwrap(),
            ],
        );
        let response = super::write_prompt_at_path_if_changed(
            &repo.join("prompt.md"),
            "api prompt\n",
            true,
            None,
        )
        .await
        .expect("a commit failure is reported in the response, not as an error");
        assert_eq!(response["changed"], true);
        let error = response["auto_commit"]["error"].as_str().unwrap();
        assert!(error.starts_with("git commit prompt failed:"), "{error}");
        assert_eq!(git(repo, &["rev-parse", "HEAD"]), head);
        assert_eq!(unrelated_state(repo), before);
        assert_eq!(
            std::fs::read(repo.join("prompt.md")).unwrap(),
            b"api prompt\n"
        );
    }
}

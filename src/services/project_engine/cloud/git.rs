use std::io::{Seek, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};
use tempfile::tempfile;

use crate::config::Config;
use crate::db::projects::runs::Open;
use crate::domain::pipeline::{Kind, Outcome, OutputKind, Part, Run};
use crate::services::git::{ProjectRepo, parse_github_repo_from_remote, project_repo};
use crate::services::platform::binary_resolver::git_command;
use crate::services::process::{GroupStop, capture_group_output, configure_child_process_group};
use crate::services::project_engine::work;

const LIMIT: usize = 4 * 1024 * 1024;
const JOB_LIMIT: Duration = Duration::from_secs(90);
const COMMAND_LIMIT: Duration = Duration::from_secs(30);

pub(super) fn branch(run: &Run) -> String {
    format!("claude/adk-{}", run.id)
}

fn oid(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn github_origin(url: &str, repo: &str) -> bool {
    [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .iter()
    .any(|&prefix| {
        url.strip_prefix(prefix).is_some_and(|name| {
            name.eq_ignore_ascii_case(repo)
                || name
                    .strip_suffix(".git")
                    .is_some_and(|name| name.eq_ignore_ascii_case(repo))
        })
    }) && parse_github_repo_from_remote(url).is_some_and(|name| name.eq_ignore_ascii_case(repo))
}

struct Git {
    repo: PathBuf,
    name: String,
    hooks: tempfile::TempDir,
    until: Instant,
}

impl Git {
    fn new(repo: ProjectRepo, name: String) -> Result<Self> {
        Ok(Self {
            repo: PathBuf::from(repo.path()),
            name,
            hooks: tempfile::tempdir()?,
            until: Instant::now() + JOB_LIMIT,
        })
    }

    fn call(&self, args: &[&str], env: &[(&str, &str)], input: Option<&[u8]>) -> Result<String> {
        let left = self.until.saturating_duration_since(Instant::now());
        ensure!(!left.is_zero(), "클라우드 Git 확인 시간이 끝났어요.");
        let mut command = git_command();
        let hooks = self
            .hooks
            .path()
            .to_str()
            .context("Git 임시 경로를 읽을 수 없어요.")?;
        let hooks = format!("core.hooksPath={hooks}");
        command
            .current_dir(&self.repo)
            .args([
                "--no-replace-objects",
                "-c",
                "protocol.ext.allow=never",
                "-c",
                "protocol.http.allow=never",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "http.followRedirects=false",
                "-c",
                "http.sslVerify=true",
                "-c",
                "maintenance.auto=false",
                "-c",
                "i18n.commitEncoding=UTF-8",
                "-c",
                "apply.ignoreWhitespace=no",
                "-c",
                &hooks,
            ])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env_remove("GIT_SSL_NO_VERIFY")
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_OBJECT_DIRECTORY")
            .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
            .env_remove("GIT_CONFIG")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_CONFIG_COUNT")
            .envs(env.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(not(any(test, all(debug_assertions, feature = "test-support"))))]
        command.env("GIT_ALLOW_PROTOCOL", "https:ssh");
        let stdin = match input {
            Some(bytes) => {
                let mut file = tempfile()?;
                file.write_all(bytes)?;
                file.rewind()?;
                Stdio::from(file)
            }
            None => Stdio::null(),
        };
        command.stdin(stdin);
        configure_child_process_group(&mut command);
        let child = command
            .spawn()
            .map_err(|_| anyhow::anyhow!("Git을 시작하지 못했어요."))?;
        let output = capture_group_output(child, left.min(COMMAND_LIMIT), LIMIT, || false)
            .map_err(|_| anyhow::anyhow!("Git 결과를 받지 못했어요."))?;
        ensure!(
            output.stop == GroupStop::Exited
                && output.status.success()
                && !output.capture_incomplete
                && output.stdout.dropped() == 0
                && output.stderr.dropped() == 0,
            "클라우드 Git 작업이 실패했거나 결과가 너무 커요."
        );
        String::from_utf8(output.stdout.bytes)
            .map_err(|_| anyhow::anyhow!("Git 결과가 UTF-8이 아니에요."))
    }

    fn read(&self, args: &[&str]) -> Result<String> {
        self.call(args, &[], None)
    }

    #[cfg(any(test, all(debug_assertions, feature = "test-support")))]
    fn fixture_origin(&self, fetch: &str, push: &str) -> bool {
        let Some(parent) = self.repo.parent() else {
            return false;
        };
        let remote = parent.join("cloud-origin.git");
        remote.canonicalize().is_ok_and(|path| path == remote)
            && remote
                .to_str()
                .is_some_and(|path| path == fetch && path == push)
    }

    fn origin(&self) -> Result<()> {
        let raw = self.read(&["config", "--get-all", "remote.origin.url"])?;
        let fetch = self.read(&["remote", "get-url", "--all", "origin"])?;
        let push = self.read(&["remote", "get-url", "--push", "--all", "origin"])?;
        let exactly_one = |value: &str| value.lines().count() == 1;
        ensure!(
            exactly_one(&raw)
                && exactly_one(&fetch)
                && exactly_one(&push)
                && github_origin(raw.trim_end(), &self.name),
            "허락한 저장소의 origin이 아니에요."
        );
        let allowed = github_origin(fetch.trim_end(), &self.name)
            && github_origin(push.trim_end(), &self.name);
        #[cfg(any(test, all(debug_assertions, feature = "test-support")))]
        let allowed = allowed || self.fixture_origin(fetch.trim_end(), push.trim_end());
        ensure!(allowed, "허락한 저장소의 원격 주소가 바뀌었어요.");
        Ok(())
    }

    fn tip(&self, reference: &str) -> Result<Option<String>> {
        self.origin()?;
        let output = self.read(&["ls-remote", "origin", reference])?;
        if output.is_empty() {
            return Ok(None);
        }
        let (commit, shown) = output
            .trim_end()
            .split_once('\t')
            .context("원격 브랜치를 읽지 못했어요.")?;
        ensure!(
            shown == reference && oid(commit),
            "원격 브랜치를 정확히 읽지 못했어요."
        );
        Ok(Some(commit.to_owned()))
    }

    fn fetch(&self, commit: &str) -> Result<()> {
        ensure!(oid(commit), "올바른 Git 커밋이 아니에요.");
        self.origin()?;
        self.read(&[
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--no-auto-gc",
            "origin",
            commit,
        ])?;
        ensure!(
            self.read(&["cat-file", "-t", commit])?.trim() == "commit",
            "원격 커밋이 없어요."
        );
        Ok(())
    }

    fn remote_base(
        &self,
        expected: Option<&str>,
        item: &str,
        retry_tips: &[String],
    ) -> Result<String> {
        let head = self.tip("HEAD")?.context("원격 기본 브랜치가 없어요.")?;
        let current = self.tip(item)?;
        if let Some(tip) = current.as_deref() {
            ensure!(
                Some(tip) == expected
                    || expected.is_none() && tip == head
                    || retry_tips.iter().any(|known| known == tip),
                "일감 브랜치의 마지막 커밋을 이전 구현에서 확인하지 못했어요."
            );
            self.fetch(tip)?;
            if let Some(base) = expected {
                ensure!(
                    oid(base)
                        && (base == tip || self.read(&["merge-base", base, tip])?.trim() == base),
                    "일감 브랜치가 구현 기준에서 이어지지 않아요."
                );
            }
            return Ok(tip.to_owned());
        }
        let base = expected.unwrap_or(&head);
        ensure!(oid(base), "올바른 기준 커밋이 아니에요.");
        self.fetch(&head)?;
        ensure!(
            base == head || self.read(&["merge-base", base, &head])?.trim() == base,
            "기준 커밋을 허락한 원격 저장소에서 확인하지 못했어요."
        );
        Ok(base.to_owned())
    }

    fn put(&self, reference: &str, expected: Option<&str>, commit: &str) -> Result<()> {
        ensure!(oid(commit), "올바른 결과 커밋이 아니에요.");
        let current = self.tip(reference)?;
        if current.as_deref() == Some(commit) {
            return Ok(());
        }
        ensure!(
            current.is_none() || current.as_deref() == expected,
            "원격 브랜치가 다른 커밋으로 바뀌었어요."
        );
        self.origin()?;
        let wanted = format!("{commit}:{reference}");
        self.read(&[
            "push",
            "--porcelain",
            "--no-follow-tags",
            "--no-recurse-submodules",
            "origin",
            &wanted,
        ])?;
        ensure!(
            self.tip(reference)?.as_deref() == Some(commit),
            "원격 브랜치 결과가 달라요."
        );
        Ok(())
    }

    fn one_commit(&self, base: &str, commit: &str) -> Result<()> {
        ensure!(
            oid(base) && oid(commit) && base != commit,
            "새 결과 커밋이 없어요."
        );
        let raw = self.read(&["cat-file", "commit", commit])?;
        let header = raw
            .split_once("\n\n")
            .context("결과 커밋을 읽지 못했어요.")?
            .0;
        let parents = header
            .lines()
            .filter_map(|line| line.strip_prefix("parent "));
        ensure!(
            parents.eq([base]),
            "기준과 다른 커밋이거나 결과가 하나가 아니에요."
        );
        Ok(())
    }

    fn validate_change(&self, base: &str, commit: &str) -> Result<()> {
        self.one_commit(base, commit)?;
        let raw = self.read(&[
            "diff",
            "--raw",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "-z",
            base,
            commit,
        ])?;
        let fields: Vec<_> = raw.split_terminator('\0').collect();
        ensure!(fields.len().is_multiple_of(2), "변경 파일을 읽지 못했어요.");
        for pair in fields.chunks_exact(2) {
            let mut meta = pair[0].split_whitespace();
            let old = meta.next().and_then(|mode| mode.strip_prefix(':'));
            let new = meta.next();
            let ordinary = |mode: &str| matches!(mode, "000000" | "100644" | "100755");
            ensure!(
                old.is_some_and(ordinary)
                    && new.is_some_and(ordinary)
                    && work::safe_cloud_text(pair[1]),
                "클라우드 결과에 허락하지 않은 파일 형식이나 내용이 있어요."
            );
        }
        let stat = self.read(&[
            "diff",
            "--numstat",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "-z",
            base,
            commit,
        ])?;
        ensure!(
            !stat
                .split_terminator('\0')
                .any(|line| line.starts_with("-\t-\t")),
            "클라우드 결과의 이진 파일은 확인할 수 없어요."
        );
        let change = self.read(&[
            "diff",
            "--unified=0",
            "--no-renames",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--text",
            base,
            commit,
        ])?;
        let changed = |marker| {
            change
                .lines()
                .filter_map(|line| line.strip_prefix(marker))
                .collect::<Vec<_>>()
                .join("\n")
        };
        ensure!(
            !change.contains('\0')
                && work::safe_cloud_text(&change)
                && work::safe_cloud_text(&changed('+'))
                && work::safe_cloud_text(&changed('-')),
            "클라우드 결과에 비밀값이 있거나 내용을 확인할 수 없어요."
        );
        let raw = self.read(&["cat-file", "commit", commit])?;
        ensure!(
            work::safe_cloud_text(&raw),
            "클라우드 결과에 비밀값이 있어요."
        );
        Ok(())
    }

    fn diff_commit(&self, base: &str, id: &str, started: i64, diff: &str) -> Result<String> {
        ensure!(
            !diff.is_empty()
                && diff.len() <= LIMIT
                && !diff.contains('\0')
                && work::safe_cloud_text(diff),
            "클라우드 diff가 비었거나 비밀값이 있어요."
        );
        let temp = tempfile::tempdir()?;
        let index = temp.path().join("index");
        let index = index
            .to_str()
            .context("임시 Git 인덱스를 만들지 못했어요.")?;
        let index_env = [("GIT_INDEX_FILE", index)];
        self.call(&["read-tree", base], &index_env, None)?;
        self.call(
            &["apply", "--cached", "--whitespace=nowarn", "-"],
            &index_env,
            Some(diff.as_bytes()),
        )?;
        let tree = self
            .call(&["write-tree"], &index_env, None)?
            .trim()
            .to_owned();
        ensure!(oid(&tree), "결과 트리를 만들지 못했어요.");
        let date = format!("@{started} +0000");
        let env = [
            ("GIT_AUTHOR_NAME", "AgentDesk Cloud Result"),
            ("GIT_AUTHOR_EMAIL", "cloud-result@agentdesk.invalid"),
            ("GIT_COMMITTER_NAME", "AgentDesk Cloud Result"),
            ("GIT_COMMITTER_EMAIL", "cloud-result@agentdesk.invalid"),
            ("GIT_AUTHOR_DATE", date.as_str()),
            ("GIT_COMMITTER_DATE", date.as_str()),
        ];
        let message = format!("Project cloud result {id}\n");
        let commit = self
            .call(
                &["commit-tree", &tree, "-p", base],
                &env,
                Some(message.as_bytes()),
            )?
            .trim()
            .to_owned();
        ensure!(oid(&commit), "결과 커밋을 만들지 못했어요.");
        Ok(commit)
    }

    fn branch_report(&self, reference: &str, id: &str, base: &str) -> Result<(String, Value)> {
        let commit = self
            .tip(reference)?
            .context("클라우드 결과 브랜치가 없어요.")?;
        self.fetch(&commit)?;
        self.one_commit(base, &commit)?;
        let message = self.read(&["show", "-s", "--format=%B", "--no-show-signature", &commit])?;
        let prefix = format!("ADK_CLOUD_RESULT {id} ");
        let line = message
            .trim_end()
            .lines()
            .last()
            .and_then(|line| line.strip_prefix(&prefix))
            .context("이 실행의 결과 표지가 없어요.")?;
        let report = serde_json::from_str(line)
            .map_err(|_| anyhow::anyhow!("클라우드 결과 표지를 읽지 못했어요."))?;
        Ok((commit, report))
    }
}

fn item_ref(open: &Open) -> String {
    format!("refs/heads/{}", work::item_branch(&open.item))
}

async fn repository(config: &Config, open: &Open) -> Result<Git> {
    let name = open.item.repo.clone().context("일감의 저장소가 없어요.")?;
    let repo = project_repo(config, name.clone())
        .await
        .map_err(|_| anyhow::anyhow!("허락한 저장소를 확인하지 못했어요."))?;
    Git::new(repo, name)
}

pub(super) async fn base(config: &Config, open: &Open, run: &Run) -> Result<String> {
    let git = repository(config, open).await?;
    let expected = work::base(&open.case, run).map(str::to_owned);
    let item = item_ref(open);
    let retry_tips = work::past(&open.case, run)
        .filter(|old| {
            old.kind == Kind::Work
                && old.item_uid == run.item_uid
                && open
                    .case
                    .definition
                    .stage(&old.stage_id)
                    .is_some_and(|stage| stage.implements())
        })
        .filter_map(|old| {
            work::commit(old).or_else(|| {
                (old.evidence["cloud_item_id"] == json!(open.item.id)
                    && old.evidence["cloud_project"] == json!(open.project.id)
                    && old.evidence["cloud_repo"] == json!(open.item.repo)
                    && old.evidence["cloud_item"] == json!(work::item_branch(&open.item)))
                .then(|| old.evidence["cloud_result"]["commit"].as_str())
                .flatten()
            })
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    tokio::task::spawn_blocking(move || git.remote_base(expected.as_deref(), &item, &retry_tips))
        .await?
}

pub(super) async fn prepare(config: &Config, open: &Open, run: &Run, base: &str) -> Result<()> {
    let git = repository(config, open).await?;
    let item = item_ref(open);
    let reference = format!("refs/heads/{}", branch(run));
    let base = base.to_owned();
    tokio::task::spawn_blocking(move || {
        git.remote_base(Some(&base), &item, &[])?;
        git.put(&reference, None, &base)
    })
    .await?
}

fn safe_report(value: &Value) -> bool {
    match value {
        Value::Object(map) => map
            .iter()
            .all(|(key, value)| work::safe_cloud_text(key) && safe_report(value)),
        Value::Array(values) => values.iter().all(safe_report),
        Value::String(text) => work::safe_cloud_text(text),
        _ => true,
    }
}

fn report(open: &Open, run: &Run, result: Value, commit: &str) -> Result<Value> {
    ensure!(
        result["status"] == "ok",
        "클라우드 결과가 성공한 구현이 아니에요."
    );
    ensure!(safe_report(&result), "클라우드 보고에 비밀값이 있어요.");
    let stage = open
        .case
        .definition
        .stage(&run.stage_id)
        .context("산출물 단계가 아니에요.")?;
    let Part::Maker(maker) = &stage.part else {
        anyhow::bail!("산출물 단계가 아니에요.");
    };
    let key = maker
        .outputs
        .first_key_value()
        .filter(|(_, kind)| **kind == OutputKind::Commit && maker.outputs.len() == 1)
        .map(|(name, _)| name)
        .context("커밋 하나를 내는 단계가 아니에요.")?;
    let mut fields = Map::new();
    for name in ["status", "reason", "measures", "criteria", "failures"] {
        if let Some(value) = result.get(name) {
            fields.insert(name.to_owned(), value.clone());
        }
    }
    fields.insert("outputs".to_owned(), json!({(key): commit}));
    let written = Value::Object(fields);
    ensure!(safe_report(&written), "클라우드 보고에 비밀값이 있어요.");
    let mut copy = open.case.clone();
    let applied = copy
        .settle(run.id, &written)
        .map_err(|_| anyhow::anyhow!("클라우드 보고 형식이 단계의 계약과 달라요."))?;
    ensure!(
        applied
            && copy
                .runs
                .iter()
                .any(|by| by.id == run.id && by.ended(Outcome::Passed)),
        "클라우드 결과가 이미 바뀐 단계의 결과예요."
    );
    Ok(written)
}

pub(super) async fn receive(
    config: &Config,
    open: &Open,
    run: &Run,
    base: &str,
    answer: &Value,
) -> Result<(String, Value)> {
    let git = repository(config, open).await?;
    let base = base.to_owned();
    let id = run.id.to_string();
    let name = branch(run);
    let reference = format!("refs/heads/{name}");
    let answer = answer.clone();
    let started = run.evidence["cloud_sent_at"]
        .as_str()
        .and_then(|value| value.parse::<chrono::DateTime<chrono::Utc>>().ok())
        .or(run.started_at)
        .unwrap_or(run.reserved_at)
        .timestamp();
    let (commit, result) = tokio::task::spawn_blocking(move || {
        ensure!(oid(&base), "올바른 기준 커밋이 아니에요.");
        git.fetch(&base)?;
        let received = match (answer.get("branch"), answer.get("diff")) {
            (Some(found), None) if found.as_str() == Some(name.as_str()) => {
                git.branch_report(&reference, &id, &base)?
            }
            (None, Some(diff)) => {
                let diff = diff.as_str().context("클라우드 diff를 읽지 못했어요.")?;
                let result = answer
                    .get("report")
                    .cloned()
                    .context("클라우드 보고가 없어요.")?;
                ensure!(
                    result["status"] == "ok",
                    "클라우드 결과가 성공한 구현이 아니에요."
                );
                (git.diff_commit(&base, &id, started, diff)?, result)
            }
            _ => anyhow::bail!("이 실행의 브랜치 또는 diff만 받을 수 있어요."),
        };
        git.validate_change(&base, &received.0)?;
        Ok::<_, anyhow::Error>(received)
    })
    .await??;
    let written = report(open, run, result, &commit)?;
    Ok((commit, written))
}

pub(super) async fn publish(
    config: &Config,
    open: &Open,
    _run: &Run,
    base: &str,
    commit: &str,
    lease: Instant,
) -> Result<()> {
    let git = repository(config, open).await?;
    let item = item_ref(open);
    let base = base.to_owned();
    let commit = commit.to_owned();
    tokio::task::spawn_blocking(move || {
        git.validate_change(&base, &commit)?;
        ensure!(
            lease.saturating_duration_since(Instant::now()) > COMMAND_LIMIT * 4,
            "클라우드 실행 임대가 끝나요."
        );
        git.put(&item, Some(&base), &commit)
    })
    .await?
}

pub(super) async fn published(
    config: &Config,
    open: &Open,
    _run: &Run,
    commit: &str,
) -> Result<bool> {
    ensure!(oid(commit), "올바른 결과 커밋이 아니에요.");
    let git = repository(config, open).await?;
    let item = item_ref(open);
    let commit = commit.to_owned();
    tokio::task::spawn_blocking(move || Ok(git.tip(&item)?.as_deref() == Some(commit.as_str())))
        .await?
}

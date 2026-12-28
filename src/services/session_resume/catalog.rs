use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

mod preview;

#[cfg(any(test, feature = "test-support"))]
pub use preview::{PreviewDelay, delay_previews_for_tests};
use preview::{codex_preview, preview, short_title};

use super::PreviousSessionCandidate;
use crate::services::claude_tui::transcript_tail::{
    claude_project_dir_candidates_for_cwd, default_claude_home,
};
use crate::services::tui_input::human_frame::history::v2::transcript_evidence;

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! { pub(super) static TEST_HOME: PathBuf; }

#[cfg(any(test, feature = "test-support"))]
pub async fn scope_claude_home_for_tests<F: std::future::Future>(
    home: PathBuf,
    future: F,
) -> F::Output {
    TEST_HOME.scope(home, future).await
}

pub fn claude_home() -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    if let Ok(home) = TEST_HOME.try_with(Clone::clone) {
        return Some(home);
    }
    default_claude_home()
}

pub(super) fn scoped_worktrees(current_cwd: &str) -> Vec<PathBuf> {
    scoped_worktree_iter(current_cwd, None).collect()
}

fn scoped_worktree_iter(
    current_cwd: &str,
    deadline: Option<Instant>,
) -> impl Iterator<Item = PathBuf> + '_ {
    let current = Path::new(current_cwd);
    let entries = std::iter::once(current.parent())
        .filter_map(|parent| fs::read_dir(parent?).ok())
        .flatten();
    std::iter::once(current.to_path_buf())
        .chain(scoped_worktree_entries(current, entries, deadline))
}

fn before_deadline<T>(
    entries: impl Iterator<Item = T>,
    deadline: Option<Instant>,
) -> impl Iterator<Item = T> {
    entries.take_while(move |_| deadline.is_none_or(|end| Instant::now() < end))
}

fn scoped_worktree_entries<'a>(
    current: &'a Path,
    entries: impl Iterator<Item = std::io::Result<fs::DirEntry>> + 'a,
    deadline: Option<Instant>,
) -> impl Iterator<Item = PathBuf> + 'a {
    before_deadline(entries, deadline).filter_map(move |entry| {
        let path = entry.ok()?.path();
        let current_name = current.file_name()?.to_str()?;
        let name = path.file_name()?.to_str()?;
        (path != current
            && worktree_lineage_stem(name) == worktree_lineage_stem(current_name)
            && path.is_dir())
        .then_some(path)
    })
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b
        || fs::canonicalize(a)
            .ok()
            .zip(fs::canonicalize(b).ok())
            .is_some_and(|(a, b)| a == b)
}

fn launch_refusal(launch: Result<Option<&Path>, &str>, active: &Path) -> Option<String> {
    match launch {
        Ok(None) => None,
        Ok(Some(launch)) if same_dir(launch, active) => None,
        Ok(Some(launch)) => Some(format!(
            "복사 대상 {}와 다음 실행 Claude home {}이 다릅니다.",
            active.display(),
            launch.display()
        )),
        Err(reason) => Some(format!("다음 실행 Claude home을 확정하지 못함({reason})")),
    }
}

pub fn transcript_homes() -> Vec<PathBuf> {
    crate::config::snapshot().map_or_else(Vec::new, |config| declared_homes(&config))
}

fn declared_homes(config: &crate::config::Config) -> Vec<PathBuf> {
    let declared = crate::config::transcript_homes::declared(config).map(|(_, home)| home);
    declared.filter(|home| home.is_absolute()).collect()
}

pub fn predicted_launch(
    others: &[PathBuf],
    channel_id: Option<u64>,
    tmux_name: &str,
) -> Result<Option<PathBuf>, String> {
    match others.is_empty() {
        true => Ok(None),
        false => crate::services::discord::org_schema::predicted_launch_home(
            crate::services::provider::ProviderKind::Claude,
            channel_id,
            tmux_name,
        ),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CodexTargetFailure {
    Expired,
    TranscriptMissing,
    Filesystem,
}

fn validate_codex_target(
    id: &str,
    cwd: &str,
    sessions: Option<&Path>,
    now: SystemTime,
) -> Result<(), CodexTargetFailure> {
    use crate::services::codex_tui::session::prove_codex_rollout_by_session_id;
    let path = prove_codex_rollout_by_session_id(Some(id), Some(cwd), sessions)
        .map_err(|_| CodexTargetFailure::TranscriptMissing)?;
    match transcript_evidence::inspect(&path, now) {
        Ok(Some((_, _, false))) => Ok(()),
        Ok(Some(_)) => Err(CodexTargetFailure::Expired),
        Ok(None) => Err(CodexTargetFailure::TranscriptMissing),
        Err(_) => Err(CodexTargetFailure::Filesystem),
    }
}

pub fn offered_homes(
    others: Vec<PathBuf>,
    home: Option<&Path>,
    launch: Result<Option<&Path>, &str>,
) -> Vec<PathBuf> {
    let active = home.map(Path::to_path_buf).or_else(default_claude_home);
    match active.is_some_and(|active| launch_refusal(launch, &active).is_none()) {
        true => others,
        false => Vec::new(),
    }
}

pub struct ResumeChoice {
    pub label: String,
    pub session_id: String,
}

pub async fn provider_choices(
    provider: crate::services::provider::ProviderKind,
    channel: u64,
    cwd: String,
    current: Option<String>,
    live: HashSet<String>,
    partial: String,
    deadline: Instant,
) -> Vec<ResumeChoice> {
    use crate::domain::provider::SessionFile;
    use crate::services::codex_tui::{
        rollout_index::cached_indexed_rollouts, rollout_tail::default_codex_home,
    };
    match provider.session_feature(|f| f.resume) {
        Ok(SessionFile::Projects) => {
            let home = claude_home();
            let others = transcript_homes();
            tokio::task::spawn_blocking(move || {
                let launch = predicted_launch(&others, Some(channel), "");
                let others = offered_homes(
                    others,
                    home.as_deref(),
                    launch
                        .as_ref()
                        .map(Option::as_deref)
                        .map_err(String::as_str),
                );
                choices(
                    &cwd,
                    current.as_deref(),
                    &live,
                    home.as_deref(),
                    &others,
                    &partial,
                    deadline,
                )
            })
        }
        Ok(SessionFile::Rollouts) => tokio::task::spawn_blocking(move || {
            let homes = crate::services::discord::org_schema::launch_homes(
                crate::services::provider::ProviderKind::Codex,
                Some(channel),
                "",
            )
            .unwrap_or_default();
            let mut seen = HashSet::new();
            let mut items = Vec::new();
            let now = SystemTime::now();
            for home in homes
                .into_iter()
                .filter_map(|h| h.or_else(default_codex_home))
            {
                let root = home.join("sessions");
                for entry in
                    before_deadline(cached_indexed_rollouts(&root).into_iter(), Some(deadline))
                {
                    let Some(meta) = entry
                        .meta
                        .filter(|m| m.is_tui_compatible() && same_dir(&m.cwd, Path::new(&cwd)))
                    else {
                        continue;
                    };
                    let Some(id) = meta.id else { continue };
                    if Some(id.as_str()) == current.as_deref() || live.contains(&id) {
                        continue;
                    }
                    items.push((entry.modified, id, entry.path, entry.len, root.clone()));
                }
            }
            items.sort_unstable_by(|a, b| b.cmp(a));
            let partial = partial.to_lowercase();
            let mut result = Vec::new();
            for (modified, id, path, len, root) in
                before_deadline(items.into_iter(), Some(deadline))
            {
                let title = codex_preview(&path, modified, len).title;
                let label = choice_label(title, &id, modified, &cwd);
                if seen.contains(&id)
                    || !label.to_lowercase().contains(&partial) && !id.contains(&partial)
                    || validate_codex_target(&id, &cwd, Some(&root), now).is_err()
                {
                    continue;
                }
                seen.insert(id.clone());
                result.push(ResumeChoice {
                    label,
                    session_id: id,
                });
            }
            result
        }),
        Ok(SessionFile::Conversations) => tokio::task::spawn_blocking(move || {
            agy_choices(&cwd, current.as_deref(), &live, &partial, deadline)
        }),
        Err(_) => return Vec::new(),
    }
    .await
    .unwrap_or_default()
}

fn agy_choices(
    cwd: &str,
    current: Option<&str>,
    live: &HashSet<String>,
    partial: &str,
    deadline: Instant,
) -> Vec<ResumeChoice> {
    use crate::services::agy_acp::session_files::{Folder, conversations, transcript_path};
    let Some(profile) = crate::services::session_selector_validity::agy_profile() else {
        return Vec::new();
    };
    let found = conversations(&profile, Folder::Own).unwrap_or_else(|error| {
        tracing::warn!(%error, "agy conversation list is unreadable");
        Vec::new()
    });
    let (now, partial) = (SystemTime::now(), partial.to_lowercase());
    let mut items: Vec<_> = before_deadline(found.into_iter(), Some(deadline))
        .filter(|item| Some(item.id.as_str()) != current && !live.contains(&item.id))
        .filter(|item| same_dir(Path::new(&item.cwd), Path::new(cwd)))
        .filter_map(|item| {
            let path = transcript_path(&profile, &item.id)?;
            let Ok(Some((_, modified, false))) = transcript_evidence::inspect(&path, now) else {
                return None;
            };
            let label = choice_label(short_title(&item.title), &item.id, modified, &item.cwd);
            (label.to_lowercase().contains(&partial) || item.id.contains(&partial)).then_some((
                modified,
                ResumeChoice {
                    label,
                    session_id: item.id,
                },
            ))
        })
        .collect();
    items.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    items.into_iter().map(|(_, choice)| choice).collect()
}

fn choice_label(title: String, session_id: &str, modified: SystemTime, cwd: &str) -> String {
    let worktree = Path::new(cwd)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let age = SystemTime::now()
        .duration_since(modified)
        .unwrap_or_default()
        .as_secs();
    let relative = if age < 60 {
        "방금".to_string()
    } else if age < 3600 {
        format!("{}분 전", age / 60)
    } else if age < 86400 {
        format!("{}시간 전", age / 3600)
    } else {
        format!("{}일 전", age / 86400)
    };
    let title = if title.is_empty() {
        session_id.chars().take(8).collect()
    } else {
        title
    };
    format!(
        "{title} · {relative} · {}",
        worktree.chars().take(35).collect::<String>()
    )
}

pub fn choices(
    cwd: &str,
    current_id: Option<&str>,
    live_bound: &HashSet<String>,
    home: Option<&Path>,
    others: &[PathBuf],
    partial: &str,
    deadline: Instant,
) -> Vec<ResumeChoice> {
    let discovery_deadline =
        Instant::now() + deadline.saturating_duration_since(Instant::now()) / 3;
    let now = SystemTime::now();
    let mut files = Vec::new();
    let mut active_ids = HashSet::new();
    let others = others
        .iter()
        .filter(|other| !home.is_some_and(|home| same_dir(home, other)));
    let homes = std::iter::once((None, home)).chain(others.map(|other| {
        let name = other
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        (name, Some(other.as_path()))
    }));
    'worktrees: for ((home_name, home), worktree) in homes.flat_map(|home| {
        scoped_worktree_iter(cwd, Some(discovery_deadline)).map(move |tree| (home.clone(), tree))
    }) {
        if Instant::now() >= discovery_deadline {
            break;
        }
        let Ok(projects) = claude_project_dir_candidates_for_cwd(&worktree, home) else {
            continue;
        };
        for project in projects {
            let Ok(entries) = fs::read_dir(project) else {
                continue;
            };
            for entry in before_deadline(entries, Some(discovery_deadline)).flatten() {
                if Instant::now() >= discovery_deadline {
                    break 'worktrees;
                }
                let path = entry.path();
                let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if path.extension().and_then(|s| s.to_str()) != Some("jsonl")
                    || uuid::Uuid::parse_str(id).is_err()
                    || Some(id) == current_id
                    || live_bound.contains(id)
                {
                    continue;
                }
                let evidence = transcript_evidence::inspect(&path, now);
                if home_name.is_none() && !matches!(&evidence, Ok(None)) {
                    active_ids.insert(id.to_string());
                }
                let Ok(Some((metadata, modified, expired))) = evidence else {
                    continue;
                };
                if expired {
                    continue;
                }
                files.push((
                    modified,
                    path.clone(),
                    metadata.len(),
                    home_name.clone(),
                    PreviousSessionCandidate {
                        cwd: worktree.to_string_lossy().into_owned(),
                        session_id: id.to_string(),
                    },
                ));
            }
        }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    files.retain(|file| file.3.is_none() || !active_ids.contains(&file.4.session_id));
    let mut seen = HashSet::new();
    let partial = partial.to_lowercase();
    let mut result = Vec::new();
    for (modified, path, len, home_name, candidate) in files {
        if Instant::now() >= deadline {
            break;
        }
        if !seen.insert(candidate.session_id.clone()) {
            continue;
        }
        let preview = preview(&path, modified, len);
        if !preview.tui {
            continue;
        }
        let mut label = choice_label(
            preview.title,
            &candidate.session_id,
            modified,
            &candidate.cwd,
        );
        if let Some(name) = home_name {
            label.push_str(&format!(
                " · home {}",
                name.chars().take(20).collect::<String>()
            ));
        }
        if !label.to_lowercase().contains(&partial) && !candidate.session_id.contains(&partial) {
            continue;
        }
        result.push(ResumeChoice {
            label,
            session_id: candidate.session_id,
        });
    }
    result
}

fn worktree_lineage_stem(dir_name: &str) -> &str {
    let bytes = dir_name.as_bytes();
    if bytes.len() > 16 {
        let tb = &bytes[bytes.len() - 16..];
        let shaped = tb[0] == b'-'
            && tb[9] == b'-'
            && tb[1..9].iter().all(u8::is_ascii_digit)
            && tb[10..16].iter().all(u8::is_ascii_digit);
        if shaped {
            return &dir_name[..dir_name.len() - 16];
        }
    }
    dir_name
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;
    use filetime::{FileTime, set_file_mtime};
    use std::time::Duration;

    pub struct Fixture {
        pub root: tempfile::TempDir,
        pub home: PathBuf,
        pub current: PathBuf,
        pub sibling: PathBuf,
        mtime_base: SystemTime,
    }
    impl Default for Fixture {
        fn default() -> Self {
            Self::new()
        }
    }
    impl Fixture {
        pub fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let home = root.path().join("home");
            let current = root.path().join("claude-adk-cc-20260101-000001");
            let sibling = root.path().join("claude-adk-cc-20260101-000002");
            fs::create_dir_all(&current).unwrap();
            fs::create_dir_all(&sibling).unwrap();
            Self {
                root,
                home,
                current,
                sibling,
                mtime_base: SystemTime::now() - Duration::from_secs(3 * 86_400),
            }
        }
        pub fn transcript(&self, cwd: &Path, id: &str, contents: &str, mtime: i64) -> PathBuf {
            self.transcript_in(&self.home, cwd, id, contents, mtime)
        }
        pub fn transcript_in(
            &self,
            home: &Path,
            cwd: &Path,
            id: &str,
            contents: &str,
            mtime: i64,
        ) -> PathBuf {
            let dir = claude_project_dir_candidates_for_cwd(cwd, Some(home))
                .unwrap()
                .remove(0);
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join(format!("{id}.jsonl"));
            fs::write(&path, contents).unwrap();
            let modified = self.mtime_base + Duration::from_secs(u64::try_from(mtime).unwrap());
            set_file_mtime(&path, FileTime::from_system_time(modified)).unwrap();
            path
        }
        pub fn choices(
            &self,
            current: Option<&str>,
            live: &HashSet<String>,
            partial: &str,
        ) -> Vec<ResumeChoice> {
            choices(
                self.current.to_str().unwrap(),
                current,
                live,
                Some(&self.home),
                &[],
                partial,
                Instant::now() + Duration::from_secs(2),
            )
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;

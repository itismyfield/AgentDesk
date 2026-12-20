use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

mod preview;

use preview::preview;
#[cfg(any(test, feature = "test-support"))]
pub use preview::{PreviewDelay, delay_previews_for_tests};

use super::{PreviousSessionCandidate, ResumeRebindError};
use crate::services::claude_tui::transcript_tail::{
    claude_project_dir_candidates_for_cwd, claude_transcript_path, default_claude_home,
};
use crate::services::session_selector_validity::Probe;
use crate::services::tui_input::human_frame::history::v2::transcript_evidence::{self, MAX_IDLE};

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

// Check raw entries before filtering can consume them without yielding a candidate.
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

type TranscriptMatch = (SystemTime, PathBuf, PathBuf);

/// Stat `<home>/projects/<cwd-key>/<id>.jsonl` for each cwd, returning (mtime, cwd, path) hits.
fn scan_home(
    cwds: &[PathBuf],
    id: &str,
    home: Option<&Path>,
) -> (Vec<TranscriptMatch>, Option<String>) {
    let mut matches = Vec::new();
    let mut lookup_error = None;
    for cwd in cwds {
        let path = match claude_transcript_path(cwd, id, home) {
            Ok(path) => path,
            Err(error) => {
                lookup_error = Some(error);
                continue;
            }
        };
        match fs::metadata(&path).and_then(|meta| meta.modified().map(|time| (meta, time))) {
            Ok((meta, modified)) if meta.is_file() => matches.push((modified, cwd.clone(), path)),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                lookup_error = Some(format!(
                    "Cannot inspect transcript {}: {error}",
                    path.display()
                ))
            }
        }
    }
    matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    (matches, lookup_error)
}

fn expired_transcript(id: &str) -> String {
    let short: String = id.chars().take(8).collect();
    format!("세션 {short}은 트랜스크립트가 7일 넘게 변경되지 않아 만료됐어요.")
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b
        || fs::canonicalize(a)
            .ok()
            .zip(fs::canonicalize(b).ok())
            .is_some_and(|(a, b)| a == b)
}

/// Copy a transcript that exists in exactly one other home into the same cwd key of the active home.
/// Returns whether a copy was made; ambiguity, an unreadable candidate or a launch reading another home refuse.
fn adopt_from_other_home(
    cwds: &[PathBuf],
    requested: Option<&str>,
    id: &str,
    home: Option<&Path>,
    others: &[PathBuf],
    launch_home: Result<Option<&Path>, &str>,
    now: SystemTime,
) -> Result<bool, String> {
    let active = home.map(Path::to_path_buf).or_else(default_claude_home);
    // The resume refuses a cwd that is gone, so nothing is copied for one.
    let existing: Vec<PathBuf> = cwds.iter().filter(|cwd| cwd.is_dir()).cloned().collect();
    let mut homes: Vec<&PathBuf> = Vec::new();
    let mut found = Vec::new();
    let mut unreadable = Vec::new();
    for other in others {
        if active
            .as_deref()
            .is_some_and(|active| same_dir(active, other))
            || homes.iter().any(|seen| same_dir(seen, other))
        {
            continue;
        }
        let (matches, error) = scan_home(&existing, id, Some(other));
        unreadable.extend(error.map(|error| (other, error)));
        if !matches.is_empty() {
            homes.push(other);
            found.extend(matches.into_iter().map(|hit| (other, hit)));
        }
    }
    let id8: String = id.chars().take(8).collect();
    if homes.len() > 1 {
        return Err(format!(
            "세션 {id8} 트랜스크립트가 Claude config home {}곳에 있어 자동으로 고르지 않습니다. 하나만 남기거나 활성 home에 직접 두세요.",
            homes.len()
        ));
    }
    let pick = match requested {
        Some(cwd) => found.iter().find(|(_, hit)| hit.1 == Path::new(cwd)),
        None => found.first(),
    };
    let Some((source_home, (modified, cwd, source))) = pick else {
        return Ok(false);
    };
    // An unreadable candidate may hold another copy, so ambiguity cannot be ruled out.
    if let Some((other, error)) = unreadable.first() {
        return Err(format!(
            "세션 {id8} 후보 Claude home {}을 확인하지 못해 복사하지 않음: {error}",
            other.display()
        ));
    }
    if transcript_evidence::expired_at(*modified, now) {
        return Err(expired_transcript(id));
    }
    let active = active.ok_or("Claude home directory is unavailable")?;
    if let Some(reason) = launch_refusal(launch_home, &active) {
        return Err(format!("세션 {id8} 트랜스크립트를 복사하지 않음: {reason}"));
    }
    let target = claude_transcript_path(cwd, id, home)?;
    copy_session(source, &target).map_err(|error| {
        format!(
            "세션 {id8} 트랜스크립트를 {}에서 활성 Claude home으로 복사하지 못함: {error}",
            source_home.display()
        )
    })?;
    tracing::info!(
        session_id = %id,
        from = %source.display(),
        to = %target.display(),
        "copied Claude transcript from another config home for /resume"
    );
    Ok(true)
}

/// Why a copy into `active` would not be read by the next launch; `Ok(None)` is the global home.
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

/// A newer transcript of another size at the same key in a declared home means the active copy fell
/// behind it, so that copy is neither resumed nor overwritten.
fn stale_copy(
    hit: &TranscriptMatch,
    id: &str,
    home: Option<&Path>,
    others: &[PathBuf],
) -> Option<String> {
    let (modified, cwd, path) = hit;
    let len = fs::metadata(path).ok()?.len();
    let active = home.map(Path::to_path_buf).or_else(default_claude_home);
    let mut others = others.iter().filter(|other| {
        !active
            .as_deref()
            .is_some_and(|active| same_dir(active, other))
    });
    others.find_map(|other| {
        let meta = fs::metadata(claude_transcript_path(cwd, id, Some(other)).ok()?).ok()?;
        let newer = meta.modified().is_ok_and(|other| other > *modified);
        (meta.is_file() && newer && meta.len() != len).then(|| {
            format!(
                "세션 {} 트랜스크립트가 {}에 더 새로운 {} bytes로 있어 활성 home의 {len} bytes 사본을 이어받거나 덮어쓰지 않습니다. 이어갈 쪽 하나만 남기세요.",
                id.chars().take(8).collect::<String>(),
                other.display(),
                meta.len()
            )
        })
    })
}

/// Publish `<id>/subagents` files before the transcript itself; a failed transcript withdraws them,
/// and only a withdrawal that also fails leaves them behind, named in a warning.
fn copy_session(source: &Path, target: &Path) -> std::io::Result<()> {
    let session_dir = |transcript: &Path| transcript.with_extension("");
    let entries = match fs::read_dir(session_dir(source).join("subagents")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        entries => entries?.collect::<std::io::Result<Vec<_>>>()?,
    };
    let mut published = None;
    if !entries.is_empty() {
        let dir = target
            .parent()
            .ok_or_else(|| std::io::Error::other("transcript path has no parent"))?;
        fs::create_dir_all(dir)?;
        let stage = tempfile::TempDir::new_in(dir)?;
        let staged = stage.path().join("subagents");
        fs::create_dir(&staged)?;
        for entry in &entries {
            if !entry.file_type()?.is_file() {
                let name = entry.path().display().to_string();
                return Err(std::io::Error::other(format!(
                    "{name} is not a regular file"
                )));
            }
            fs::copy(entry.path(), staged.join(entry.file_name()))?;
        }
        // Renaming onto a non-empty session directory fails, so nothing already there is replaced.
        fs::rename(stage.path(), session_dir(target))?;
        published = Some(stage);
    }
    let copied = File::open(source).and_then(|input| {
        let modified = input.metadata()?.modified()?;
        copy_without_partial(input, modified, target)
    });
    // A published transcript keeps the subagent files; a failed one withdraws them.
    match (published, &copied) {
        (Some(stage), Err(_)) => withdraw(&session_dir(target), stage),
        (Some(stage), Ok(())) => drop(stage.keep()),
        (None, _) => {}
    }
    copied
}

/// Move published subagent files back under their temp owner, whose drop removes them.
fn withdraw(published: &Path, stage: tempfile::TempDir) {
    if let Err(error) = fs::rename(published, stage.path()) {
        tracing::warn!(
            left = %published.display(),
            %error,
            "copied Claude subagent files were not withdrawn after the transcript copy failed"
        );
    }
}

/// Write through a sibling temp file and publish without clobbering, so a failure leaves no partial transcript.
fn copy_without_partial(
    mut input: impl Read,
    modified: SystemTime,
    target: &Path,
) -> std::io::Result<()> {
    let dir = target
        .parent()
        .ok_or_else(|| std::io::Error::other("transcript path has no parent"))?;
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    std::io::copy(&mut input, temp.as_file_mut())?;
    temp.as_file().set_modified(modified)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(target)
        .map_err(|error| error.error)?;
    Ok(())
}

pub(super) fn resolve_cwd(
    current: Option<&str>,
    requested: Option<&str>,
    id: &str,
    home: Option<&Path>,
    others: &[PathBuf],
    launch_home: Result<Option<&Path>, &str>,
) -> Result<String, ResumeRebindError> {
    if uuid::Uuid::parse_str(id).is_err() {
        return Err(ResumeRebindError::TargetTranscriptMissing(
            "Invalid Claude session_id UUID; choose a /resume session or enter a valid UUID."
                .to_string(),
        ));
    }
    if current.is_none() && requested.is_none() {
        return Err(ResumeRebindError::TargetTranscriptMissing(
            "Target cwd is unknown; supply cwd with session_id to locate its transcript."
                .to_string(),
        ));
    }
    let mut cwds = current.map(scoped_worktrees).unwrap_or_default();
    if let Some(cwd) = requested {
        cwds.retain(|path| path != Path::new(cwd));
        cwds.insert(0, PathBuf::from(cwd));
    }
    let searched = cwds.len();
    let now = SystemTime::now();
    let (mut matches, mut lookup_error) = scan_home(&cwds, id, home);
    // Other homes are consulted only when the active home provably holds no copy anywhere in scope.
    if matches.is_empty() && lookup_error.is_none() {
        match adopt_from_other_home(&cwds, requested, id, home, others, launch_home, now) {
            Ok(true) => (matches, lookup_error) = scan_home(&cwds, id, home),
            Ok(false) => {}
            Err(refusal) => lookup_error = Some(refusal),
        }
    }
    let chosen = match requested {
        Some(cwd) => matches.iter().find(|hit| hit.1 == Path::new(cwd)),
        None => matches.first(),
    };
    let reason = match (chosen, matches.first(), lookup_error) {
        (Some(hit), _, _) if transcript_evidence::expired_at(hit.0, now) => expired_transcript(id),
        (Some(hit), _, _) => match stale_copy(hit, id, home, others) {
            Some(refusal) => refusal,
            None => return Ok(hit.1.to_string_lossy().into_owned()),
        },
        // Nothing found anywhere: name the session and how many worktrees were searched.
        (None, None, None) => {
            let short: String = id.chars().take(8).collect();
            format!(
                "세션 {short}은 검색한 작업 나무 {searched}곳에 트랜스크립트가 없어 만료됐어요. session_id와 Claude config home을 확인하세요."
            )
        }
        (None, found, error) => {
            let hint = found.map_or_else(
                || error.unwrap_or_default(),
                |(_, cwd, _)| {
                    format!(
                        "Transcript is available at cwd={}; retry with that cwd or omit cwd.",
                        cwd.display()
                    )
                },
            );
            format!(
                "Claude transcript unavailable for session_id={id}{}: {hint}",
                requested.map_or(String::new(), |cwd| format!(" at cwd={cwd}")),
            )
        }
    };
    Err(ResumeRebindError::TargetTranscriptMissing(reason))
}

/// Extra Claude homes declared in `providers.claude.transcript_homes`; relative entries are ignored.
pub fn transcript_homes() -> Vec<PathBuf> {
    crate::config::snapshot().map_or_else(Vec::new, |config| declared_homes(&config))
}

fn declared_homes(config: &crate::config::Config) -> Vec<PathBuf> {
    let declared = crate::config::transcript_homes::declared(config).map(|(_, home)| home);
    declared.filter(|home| home.is_absolute()).collect()
}

/// The home the channel's next Claude launch reads, predicted only when a declared home could be copied from.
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

#[derive(Debug)]
pub(super) enum CodexTargetError {
    TranscriptMissing(String),
    Filesystem(String),
}

#[derive(Debug)]
enum CodexTargetFailure {
    Expired,
    Other(CodexTargetError),
}

pub(super) async fn validate_codex_target_off_runtime(
    id: String,
    cwd: String,
    channel_id: Option<u64>,
    logical: String,
) -> Result<(), CodexTargetError> {
    tokio::task::spawn_blocking(move || {
        let homes = crate::services::discord::org_schema::launch_homes(
            crate::services::provider::ProviderKind::Codex,
            channel_id,
            &logical,
        )
        .map_err(CodexTargetError::TranscriptMissing)?;
        let now = SystemTime::now();
        let mut failure = None;
        for home in homes {
            let sessions = home.map(|home| home.join("sessions"));
            match validate_codex_target(&id, &cwd, sessions.as_deref(), now) {
                Ok(()) => return Ok(()),
                Err(CodexTargetFailure::Expired) => {
                    failure = Some(CodexTargetError::TranscriptMissing(expired_transcript(&id)));
                }
                Err(CodexTargetFailure::Other(error)) => {
                    failure.get_or_insert(error);
                }
            }
        }
        Err(failure.unwrap_or_else(|| {
            CodexTargetError::TranscriptMissing(
                "Codex 트랜스크립트를 찾지 못해 이어받지 않았어요.".into(),
            )
        }))
    })
    .await
    .map_err(|error| CodexTargetError::Filesystem(format!("transcript lookup failed: {error}")))?
}

fn validate_codex_target(
    id: &str,
    cwd: &str,
    sessions: Option<&Path>,
    now: SystemTime,
) -> Result<(), CodexTargetFailure> {
    use crate::services::codex_tui::session::prove_codex_rollout_by_session_id;
    let path =
        prove_codex_rollout_by_session_id(Some(id), Some(cwd), sessions).map_err(|reason| {
            let proof = (reason["missing"] == "rollout_for_session_id")
                .then(|| {
                    Probe::in_home(
                        "codex",
                        PathBuf::from(cwd),
                        id.to_owned(),
                        sessions.and_then(Path::parent).map(Path::to_path_buf),
                        prove_codex_rollout_by_session_id,
                    )?
                    .expired(now)
                })
                .flatten();
            if proof.is_some() {
                CodexTargetFailure::Expired
            } else {
                CodexTargetFailure::Other(CodexTargetError::TranscriptMissing(
                    "요청한 Codex 트랜스크립트를 하나로 확인하지 못해 이어받지 않았어요.".into(),
                ))
            }
        })?;
    match transcript_evidence::inspect(&path, now) {
        Ok(Some((_, _, false))) => Ok(()),
        Ok(Some(_)) => Err(CodexTargetFailure::Expired),
        Ok(None) => Err(CodexTargetFailure::Other(
            CodexTargetError::TranscriptMissing(
                "Codex 트랜스크립트를 찾지 못해 이어받지 않았어요.".into(),
            ),
        )),
        Err(error) => Err(CodexTargetFailure::Other(CodexTargetError::Filesystem(
            error.to_string(),
        ))),
    }
}

pub(super) async fn resolve_cwd_off_runtime(
    current: Option<String>,
    requested: Option<String>,
    id: String,
    channel_id: Option<u64>,
    tmux_name: String,
) -> Result<String, ResumeRebindError> {
    let home = claude_home();
    let others = transcript_homes();
    tokio::task::spawn_blocking(move || {
        let launch = predicted_launch(&others, channel_id, &tmux_name);
        resolve_cwd(
            current.as_deref(),
            requested.as_deref(),
            &id,
            home.as_deref(),
            &others,
            launch
                .as_ref()
                .map(Option::as_deref)
                .map_err(String::as_str),
        )
    })
    .await
    .map_err(|e| ResumeRebindError::Filesystem(format!("transcript lookup failed: {e}")))?
}

/// Declared homes the dropdown may offer: none unless a copy would land in the home the next launch reads.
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
    kind: crate::services::agent_protocol::RuntimeHandoffKind,
    channel: u64,
    cwd: String,
    current: Option<String>,
    live: HashSet<String>,
    partial: String,
    deadline: Instant,
) -> Vec<ResumeChoice> {
    use crate::services::{
        agent_protocol::RuntimeHandoffKind,
        codex_tui::{rollout_index::cached_indexed_rollouts, rollout_tail::default_codex_home},
    };
    match kind {
        RuntimeHandoffKind::ClaudeTui => {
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
        RuntimeHandoffKind::CodexTui => tokio::task::spawn_blocking(move || {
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
                    if Some(id.as_str()) == current.as_deref()
                        || live.contains(&id)
                        || !id.contains(&partial)
                        || seen.contains(&id)
                        || validate_codex_target(&id, &cwd, Some(&root), now).is_err()
                    {
                        continue;
                    }
                    seen.insert(id.clone());
                    items.push((entry.modified, id));
                }
            }
            items.sort_unstable_by(|a, b| b.cmp(a));
            items
                .into_iter()
                .take(25)
                .map(|(_, id)| ResumeChoice {
                    label: id.clone(),
                    session_id: id,
                })
                .collect()
        }),
        _ => return Vec::new(),
    }
    .await
    .unwrap_or_default()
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
    // Reserve preview time even when directory discovery consumes its share of the budget.
    let discovery_deadline =
        Instant::now() + deadline.saturating_duration_since(Instant::now()) / 3;
    let now = SystemTime::now();
    let mut files = Vec::new();
    let mut active_ids = HashSet::new();
    // Entries from a non-active home carry its directory name so the label shows where they live.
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
    // The resume reads the active home whenever it holds the id, so a declared home's copy is not offered.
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
        let worktree = Path::new(&candidate.cwd)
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
        let title = if preview.title.is_empty() {
            candidate.session_id.chars().take(8).collect()
        } else {
            preview.title
        };
        let mut label = format!(
            "{title} · {relative} · {}",
            worktree.chars().take(35).collect::<String>()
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

/// Strip a managed worktree timestamp so sibling discovery stays within the same channel lineage.
fn worktree_lineage_stem(dir_name: &str) -> &str {
    let bytes = dir_name.as_bytes();
    // Only a shaped ASCII suffix can be removed from a UTF-8 directory name.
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

/// Discover on a blocking worker while preserving the channel lineage and live-binding exclusions.
pub(super) async fn discover_previous_claude_session_off_runtime(
    current_cwd: Option<String>,
    current_session_id: Option<String>,
    live_bound: std::collections::HashSet<String>,
    claude_home: Option<std::path::PathBuf>,
) -> Result<Option<PreviousSessionCandidate>, ResumeRebindError> {
    tokio::task::spawn_blocking(move || {
        discover_previous_claude_session_scoped(
            current_cwd.as_deref(),
            current_session_id.as_deref(),
            &live_bound,
            claude_home.as_deref(),
        )
    })
    .await
    .map_err(|error| {
        ResumeRebindError::Filesystem(format!("previous-session discovery task failed: {error}"))
    })
}

pub(super) fn discover_previous_claude_session_scoped(
    current_cwd: Option<&str>,
    current_session_id: Option<&str>,
    live_bound: &std::collections::HashSet<String>,
    claude_home: Option<&std::path::Path>,
) -> Option<PreviousSessionCandidate> {
    let worktrees = scoped_worktrees(current_cwd?);
    let now = SystemTime::now();
    let cutoff = now.checked_sub(MAX_IDLE).unwrap_or(SystemTime::UNIX_EPOCH);
    let empty_exclude = std::collections::HashSet::new();
    let mut best: Option<(std::time::SystemTime, PreviousSessionCandidate)> = None;

    for worktree in worktrees {
        let transcripts =
            crate::services::claude_tui::transcript_tail::claude_transcripts_for_cwd_since(
                &worktree,
                cutoff,
                claude_home,
                &empty_exclude,
            );
        for transcript in transcripts {
            let Some(session_id) = transcript
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            // Skip the channel's own current binding and any live-bound session.
            if Some(session_id.as_str()) == current_session_id || live_bound.contains(&session_id) {
                continue;
            }
            let Ok(Some((_, modified, expired))) = transcript_evidence::inspect(&transcript, now)
            else {
                continue;
            };
            if expired {
                continue;
            }
            let candidate = PreviousSessionCandidate {
                cwd: worktree.to_string_lossy().to_string(),
                session_id,
            };
            match &best {
                Some((best_mtime, _)) if *best_mtime >= modified => {}
                _ => best = Some((modified, candidate)),
            }
        }
    }

    best.map(|(_, candidate)| candidate)
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;
    use filetime::{FileTime, set_file_mtime};

    pub fn start_critical_section_watchdog(
        channel_id: poise::serenity_prelude::ChannelId,
        provider: &crate::services::provider::ProviderKind,
    ) -> (Duration, impl Drop) {
        let warn_after = super::super::RESUME_CRITICAL_SECTION_WARN_AFTER;
        let watchdog =
            super::super::start_resume_critical_section_watchdog(channel_id, provider, warn_after);
        (warn_after, watchdog)
    }

    pub async fn discover_previous_claude_session_off_runtime(
        current_cwd: Option<String>,
        current_session_id: Option<String>,
        live_bound: HashSet<String>,
        claude_home: Option<PathBuf>,
    ) -> Result<Option<(String, String)>, ResumeRebindError> {
        let candidate = super::discover_previous_claude_session_off_runtime(
            current_cwd,
            current_session_id,
            live_bound,
            claude_home,
        )
        .await?;
        Ok(candidate.map(|selected| (selected.session_id, selected.cwd)))
    }

    pub fn discover_previous_claude_session_scoped(
        current_cwd: Option<&str>,
        current_session_id: Option<&str>,
        live_bound: &HashSet<String>,
        claude_home: Option<&Path>,
    ) -> Option<(String, String)> {
        super::discover_previous_claude_session_scoped(
            current_cwd,
            current_session_id,
            live_bound,
            claude_home,
        )
        .map(|selected| (selected.session_id, selected.cwd))
    }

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

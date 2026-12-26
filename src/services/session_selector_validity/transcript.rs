use super::SelectorFileActivity;
use crate::db::dispatched_sessions::ProviderSessionIds;
use crate::domain::provider::{SessionFile, provider_catalog};
use crate::services::agy_acp::session_files;
use crate::services::tui_input::human_frame::history::v2::transcript_evidence;
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

pub fn selected_provider_session<'a>(
    provider_name: Option<&str>,
    ids: &'a ProviderSessionIds,
    claude_home: Option<&std::path::Path>,
) -> Option<&'a str> {
    if provider_is_claude(provider_name) {
        selected_provider_resume_selector_with_claude_home(ids, claude_home)
    } else if provider_name.is_some_and(|name| name.eq_ignore_ascii_case("antigravity")) {
        raw_provider_resume_selector(ids)
    } else {
        selected_provider_resume_selector(ids)
    }
}

fn selected_provider_resume_selector(ids: &ProviderSessionIds) -> Option<&str> {
    ids.claude_session_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| raw_provider_resume_selector(ids))
}

pub(crate) fn raw_provider_resume_selector(ids: &ProviderSessionIds) -> Option<&str> {
    ids.raw_provider_session_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn selected_provider_resume_selector_with_claude_home<'a>(
    ids: &'a ProviderSessionIds,
    claude_home: Option<&std::path::Path>,
) -> Option<&'a str> {
    let cached = ids
        .claude_session_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let raw = raw_provider_resume_selector(ids);
    let cwd = ids
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let cached_activity = cwd.zip(cached).and_then(|(cwd, selector)| {
        claude_selector_file_activity(cwd, selector, claude_home, None, false)
    });
    let raw_activity = cwd.zip(raw).and_then(|(cwd, selector)| {
        let evidence = raw_transcript_persisted_growth_evidence(ids, selector);
        claude_selector_file_activity(
            cwd,
            selector,
            claude_home,
            evidence.len_watermark,
            evidence.growth_proven,
        )
    });

    super::choose_provider_session_selector(
        cached,
        raw,
        cached_activity,
        raw_activity,
        ids.cache_entry_age_secs,
        crate::services::tui_turn_state::STALE_USER_SUBMITTED_RECLAIM_SECS,
    )
}

fn claude_selector_file_activity(
    cwd: &str,
    selector: &str,
    claude_home: Option<&std::path::Path>,
    persisted_len_watermark: Option<u64>,
    persisted_growth_proven: bool,
) -> Option<SelectorFileActivity> {
    claude_selector_file_activity_sample(cwd, selector, claude_home).map(|activity| {
        super::activity_with_observed_growth(
            selector,
            activity,
            persisted_len_watermark,
            persisted_growth_proven,
        )
    })
}

pub(crate) fn claude_selector_file_activity_sample(
    cwd: &str,
    selector: &str,
    claude_home: Option<&std::path::Path>,
) -> Option<SelectorFileActivity> {
    let path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        std::path::Path::new(cwd),
        selector,
        claude_home,
    )
    .ok()?;
    let Ok(metadata) = std::fs::metadata(&path) else {
        return Some(SelectorFileActivity {
            exists: false,
            len: 0,
            mtime_age_secs: None,
            observed_growth_since_previous_sample: false,
        });
    };
    Some(SelectorFileActivity {
        exists: true,
        len: metadata.len(),
        mtime_age_secs: file_mtime_age_secs(&metadata),
        observed_growth_since_previous_sample: false,
    })
}

fn positive_raw_transcript_len_watermark(ids: &ProviderSessionIds) -> Option<u64> {
    ids.raw_provider_transcript_len_watermark
        .and_then(|value| u64::try_from(value).ok())
        .filter(|value| *value > 0)
}

struct RawTranscriptPersistedGrowthEvidence {
    len_watermark: Option<u64>,
    growth_proven: bool,
}

fn raw_transcript_persisted_growth_evidence(
    ids: &ProviderSessionIds,
    raw_provider_session_id: &str,
) -> RawTranscriptPersistedGrowthEvidence {
    let raw_provider_session_id = raw_provider_session_id.trim();
    let watermark_matches_raw_id = !raw_provider_session_id.is_empty()
        && ids
            .raw_provider_transcript_watermark_session_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|watermark_session_id| watermark_session_id == raw_provider_session_id);
    if !watermark_matches_raw_id {
        return RawTranscriptPersistedGrowthEvidence {
            len_watermark: None,
            growth_proven: false,
        };
    }
    RawTranscriptPersistedGrowthEvidence {
        len_watermark: positive_raw_transcript_len_watermark(ids),
        growth_proven: ids.raw_provider_transcript_growth_proven,
    }
}

fn file_mtime_age_secs(metadata: &std::fs::Metadata) -> Option<i64> {
    let modified = metadata.modified().ok()?;
    let age = std::time::SystemTime::now()
        .duration_since(modified)
        .unwrap_or_default();
    i64::try_from(age.as_secs()).ok()
}

pub(crate) fn provider_is_claude(provider_name: Option<&str>) -> bool {
    provider_name.is_some_and(|provider| provider.eq_ignore_ascii_case("claude"))
}

pub async fn idle_cleanup_session_is_unoccupied(pool: &sqlx::PgPool, session_key: &str) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT status IN ('idle', 'disconnected', 'aborted')
             AND COALESCE(active_children, 0) = 0
             AND NOT EXISTS (
                 SELECT 1 FROM sessions child
                 WHERE child.parent_session_id = sessions.id AND child.closed_at IS NULL
             )
         FROM sessions WHERE session_key = $1",
    )
    .bind(session_key)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .unwrap_or(false)
}

pub fn agy_profile() -> Option<PathBuf> {
    let login = crate::config::test_instance::environment::provider_home("antigravity").ok()?;
    session_files::profile_dir(|key| match &login {
        Some(home) => (key == session_files::HOME_KEY).then(|| home.into()),
        None => std::env::var_os(key),
    })
}

pub fn agy_transcript(id: &str) -> std::io::Result<Option<(PathBuf, bool)>> {
    let Some(path) = agy_profile().and_then(|root| session_files::transcript_path(&root, id))
    else {
        return Ok(None);
    };
    let evidence = transcript_evidence::inspect(&path, SystemTime::now())?;
    Ok(evidence.map(|(_, _, expired)| (path, expired)))
}

type CodexProof =
    fn(Option<&str>, Option<&str>, Option<&Path>) -> Result<PathBuf, serde_json::Value>;

#[derive(Clone)]
pub struct Probe {
    provider: SessionFile,
    cwd: PathBuf,
    fallback_cwds: Vec<PathBuf>,
    id: String,
    home: Option<PathBuf>,
    codex_proof: CodexProof,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expired {
    path: PathBuf,
    stamp: ((u64, u64), u64, SystemTime),
}

#[derive(Debug, PartialEq, Eq)]
pub enum AgeEvidence {
    Missing,
    NotOldOrUnknown,
    Old(Expired),
}

impl Expired {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Probe {
    pub fn in_home(
        provider: &str,
        cwd: PathBuf,
        id: String,
        home: Option<PathBuf>,
        codex_proof: CodexProof,
    ) -> Option<Self> {
        uuid::Uuid::parse_str(&id).ok()?;
        if !cwd.is_absolute() || !cwd.is_dir() {
            return None;
        }
        Some(Self {
            provider: provider_catalog()
                .iter()
                .find(|entry| entry.id == provider)?
                .session_features
                .transcript
                .ok()?,
            cwd,
            fallback_cwds: Vec::new(),
            id,
            home,
            codex_proof,
        })
    }

    pub fn with_fallback_cwd(mut self, cwd: PathBuf) -> Self {
        if cwd.is_absolute() && !self.cwds().any(|known| known == cwd) {
            self.fallback_cwds.push(cwd);
        }
        self
    }

    fn cwds(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.cwd.as_path()).chain(self.fallback_cwds.iter().map(PathBuf::as_path))
    }

    pub fn expired(&self, now: SystemTime) -> Option<Expired> {
        match self.age_evidence(now) {
            AgeEvidence::Old(expired) => Some(expired),
            _ => None,
        }
    }

    pub fn age_evidence(&self, now: SystemTime) -> AgeEvidence {
        match self.read_age_evidence(now) {
            Ok(Some(expired)) => AgeEvidence::Old(expired),
            Ok(None) => AgeEvidence::Missing,
            Err(()) => AgeEvidence::NotOldOrUnknown,
        }
    }

    fn read_age_evidence(&self, now: SystemTime) -> Result<Option<Expired>, ()> {
        let threshold = crate::config::SessionIdleConfig::current().auto_clear_after();
        match self.provider {
            SessionFile::Projects | SessionFile::Conversations => {
                use crate::services::claude_tui::transcript_tail::claude_transcript_path_candidates;
                let mut paths = BTreeSet::new();
                if matches!(self.provider, SessionFile::Conversations) {
                    let profile = agy_profile().ok_or(())?;
                    paths.insert(session_files::transcript_path(&profile, &self.id).ok_or(())?);
                } else {
                    for cwd in self.cwds() {
                        paths.extend(
                            claude_transcript_path_candidates(cwd, &self.id, self.home.as_deref())
                                .map_err(|_| ())?,
                        );
                    }
                }
                let mut found = None;
                for path in paths {
                    if let Some((metadata, modified, expired)) =
                        transcript_evidence::inspect_auto_clear(&path, now, threshold)
                            .map_err(|_| ())?
                    {
                        if !expired || found.is_some() {
                            return Err(());
                        }
                        found = Some(stamped(path, metadata, modified).ok_or(())?);
                    }
                }
                Ok(found)
            }
            SessionFile::Rollouts => self.codex(now, threshold),
        }
    }

    fn codex_roots(&self) -> Option<[PathBuf; 2]> {
        use crate::services::codex_tui::rollout_tail::default_codex_home;
        let home = self.home.clone().or_else(default_codex_home)?;
        Some([home.join("sessions"), home.join("archived_sessions")])
    }

    fn codex(&self, now: SystemTime, threshold: Duration) -> Result<Option<Expired>, ()> {
        let [sessions, archive] = self.codex_roots().ok_or(())?;
        let missing = |reason: &serde_json::Value| reason["missing"] == "rollout_for_session_id";
        let mut active = Vec::new();
        for cwd in self.cwds() {
            let cwd = cwd.to_str().ok_or(())?;
            let proven = (self.codex_proof)(Some(&self.id), Some(cwd), Some(&sessions));
            if let Ok(path) = &proven
                && let Some((_, _, false)) =
                    transcript_evidence::inspect_auto_clear(path, now, threshold).map_err(|_| ())?
            {
                return Err(());
            }
            active.push((cwd, proven));
        }
        let suffix = format!("-{}.jsonl", self.id);
        let named = named_rollout(&[&sessions, &archive], &suffix).map_err(|_| ())?;
        for (cwd, proven) in active {
            let proven = proven.or_else(|reason| {
                if named
                    .as_ref()
                    .is_some_and(|(root, _)| *root == archive.as_path())
                    && missing(&reason)
                {
                    (self.codex_proof)(Some(&self.id), Some(cwd), Some(&archive))
                } else {
                    Err(reason)
                }
            });
            match (&named, proven) {
                (Some((_, path)), Ok(proven)) if proven == *path => {
                    let (metadata, modified, expired) =
                        transcript_evidence::inspect_auto_clear(path, now, threshold)
                            .map_err(|_| ())?
                            .ok_or(())?;
                    if !expired {
                        return Err(());
                    }
                    return stamped(path.clone(), metadata, modified)
                        .map(Some)
                        .ok_or(());
                }
                (_, Err(reason)) if missing(&reason) => {}
                _ => return Err(()),
            }
        }
        if named.is_none() { Ok(None) } else { Err(()) }
    }

    #[cfg(unix)]
    pub fn names_source(
        &self,
        source: &crate::services::tui_o::shadow::SourceId,
        expired: &Expired,
    ) -> bool {
        source.session_id == self.id
            && source.path.as_path() == expired.path()
            && expired.stamp.0 == (source.dev, source.ino)
    }

    pub fn still_expired(&self, old: &Expired) -> bool {
        self.expired(SystemTime::now()).as_ref() == Some(old)
    }
}

fn stamped(
    path: PathBuf,
    metadata: crate::services::tui_o::shadow::capture::stat::Metadata,
    modified: SystemTime,
) -> Option<Expired> {
    let identity = crate::services::tui_o::shadow::capture::file_identity(&metadata);
    #[cfg(unix)]
    if identity.1 == 0 {
        return None;
    }
    Some(Expired {
        path,
        stamp: (identity, metadata.len(), modified),
    })
}

fn named_rollout<'a>(roots: &[&'a Path], suffix: &str) -> io::Result<Option<(&'a Path, PathBuf)>> {
    let uncertain = || io::Error::other("rollout inventory ambiguous or unreadable");
    let mut found = None;
    let mut remaining = 65_536_u32;
    for &root in roots {
        let mut dirs = vec![root.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            match fs::symlink_metadata(&dir) {
                Ok(meta) if meta.is_dir() => {}
                Err(error) if dir == root && error.kind() == io::ErrorKind::NotFound => continue,
                Ok(_) => return Err(uncertain()),
                Err(error) => return Err(error),
            }
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let name = entry.file_name();
                let kind = entry.file_type()?;
                remaining = remaining.checked_sub(1).ok_or_else(uncertain)?;
                if kind.is_symlink() {
                    return Err(uncertain());
                }
                if name.to_str().ok_or_else(uncertain)?.ends_with(suffix) {
                    if !kind.is_file() || found.is_some() {
                        return Err(uncertain());
                    }
                    found = Some((root, entry.path()));
                }
                if kind.is_dir() {
                    dirs.push(entry.path());
                }
            }
        }
    }
    Ok(found)
}

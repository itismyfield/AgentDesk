use super::SelectorFileActivity;
use crate::db::dispatched_sessions::ProviderSessionIds;
use crate::services::tui_input::human_frame::history::v2::transcript_evidence;
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Inspect the same selector evidence used by resume, without changing the watermark.
pub fn selected_provider_session<'a>(
    provider_name: Option<&str>,
    ids: &'a ProviderSessionIds,
    claude_home: Option<&std::path::Path>,
) -> Option<&'a str> {
    if provider_is_claude(provider_name) {
        selected_provider_resume_selector_with_claude_home(ids, claude_home)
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

pub(crate) fn selected_provider_resume_selector_with_claude_home<'a>(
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
             AND active_dispatch_id IS NULL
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

#[derive(Clone, Copy)]
enum ExpiryProvider {
    Claude,
    Codex,
}

type CodexProof =
    fn(Option<&str>, Option<&str>, Option<&Path>) -> Result<PathBuf, serde_json::Value>;

#[derive(Clone)]
pub struct Probe {
    provider: ExpiryProvider,
    cwd: PathBuf,
    id: String,
    home: Option<PathBuf>,
    codex_proof: CodexProof,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expired {
    path: Option<PathBuf>,
    stamp: Option<((u64, u64), u64, SystemTime)>,
}

impl Expired {
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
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
            provider: match provider {
                "claude" => ExpiryProvider::Claude,
                "codex" => ExpiryProvider::Codex,
                _ => return None,
            },
            cwd,
            id,
            home,
            codex_proof,
        })
    }

    pub fn expired(&self, now: SystemTime) -> Option<Expired> {
        match self.provider {
            ExpiryProvider::Claude => {
                use crate::services::claude_tui::transcript_tail::claude_transcript_path_candidates;
                let paths =
                    claude_transcript_path_candidates(&self.cwd, &self.id, self.home.as_deref())
                        .ok()?;
                let mut found = None;
                for path in paths {
                    if let Some((metadata, modified, expired)) =
                        transcript_evidence::inspect(&path, now).ok()?
                    {
                        if !expired || found.is_some() {
                            return None;
                        }
                        found = Some(stamped(path, metadata, modified)?);
                    }
                }
                Some(found.unwrap_or(Expired {
                    path: None,
                    stamp: None,
                }))
            }
            ExpiryProvider::Codex => self.codex(now),
        }
    }

    fn codex_roots(&self) -> Option<[PathBuf; 2]> {
        use crate::services::codex_tui::rollout_tail::default_codex_home;
        let home = self.home.clone().or_else(default_codex_home)?;
        Some([home.join("sessions"), home.join("archived_sessions")])
    }

    fn codex(&self, now: SystemTime) -> Option<Expired> {
        let [sessions, archive] = self.codex_roots()?;
        let cwd = self.cwd.to_str()?;
        let prove = |root: &Path| (self.codex_proof)(Some(&self.id), Some(cwd), Some(root));
        let active = prove(&sessions);
        if let Ok(path) = &active
            && let (_, _, false) = transcript_evidence::inspect(path, now).ok()??
        {
            return None;
        }
        let suffix = format!("-{}.jsonl", self.id);
        let Some((root, path)) = named_rollout(&[&sessions, &archive], &suffix).ok()? else {
            return active
                .err()
                .filter(|reason| reason["missing"] == "rollout_for_session_id")
                .map(|_| Expired {
                    path: None,
                    stamp: None,
                });
        };
        if active
            .or_else(|reason| {
                if root == archive.as_path() && reason["missing"] == "rollout_for_session_id" {
                    prove(&archive)
                } else {
                    Err(reason)
                }
            })
            .ok()?
            != path
        {
            return None;
        }
        let (metadata, modified, expired) = transcript_evidence::inspect(&path, now).ok()??;
        if !expired {
            return None;
        }
        stamped(path, metadata, modified)
    }

    #[cfg(unix)]
    pub(crate) fn names(&self, output_path: &str, expired: &Expired) -> bool {
        let path = Path::new(output_path);
        if let Some(known) = &expired.path {
            return path == known.as_path();
        }
        match self.provider {
            ExpiryProvider::Claude => {
                use crate::services::claude_tui::transcript_tail::claude_transcript_path_candidates;
                claude_transcript_path_candidates(&self.cwd, &self.id, self.home.as_deref())
                    .is_ok_and(|paths| paths.iter().any(|known| path == known.as_path()))
            }
            ExpiryProvider::Codex => self.codex_roots().is_some_and(|roots| {
                roots.iter().any(|root| path.starts_with(root))
                    && path
                        .components()
                        .all(|part| !matches!(part, std::path::Component::ParentDir))
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| {
                            name.starts_with("rollout-")
                                && name.ends_with(&format!("-{}.jsonl", self.id))
                        })
            }),
        }
    }

    #[cfg(unix)]
    pub fn names_source(
        &self,
        source: &crate::services::tui_o::shadow::SourceId,
        expired: &Expired,
    ) -> bool {
        source.session_id == self.id
            && source
                .path
                .to_str()
                .is_some_and(|path| self.names(path, expired))
            && expired
                .stamp
                .is_none_or(|(identity, _, _)| identity == (source.dev, source.ino))
    }

    pub fn still_expired(&self, old: &Expired) -> bool {
        self.expired(SystemTime::now()).as_ref() == Some(old)
    }
}

fn stamped(path: PathBuf, metadata: fs::Metadata, modified: SystemTime) -> Option<Expired> {
    let identity = crate::services::tui_o::shadow::capture::file_identity(&metadata);
    #[cfg(unix)]
    if identity.1 == 0 {
        return None;
    }
    Some(Expired {
        path: Some(path),
        stamp: Some((identity, metadata.len(), modified)),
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

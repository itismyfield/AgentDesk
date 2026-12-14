use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::services::provider::ProviderKind;
use crate::services::tui_input::human_frame::history::v2::transcript_evidence;

#[derive(Clone)]
pub struct Probe {
    provider: ProviderKind,
    cwd: PathBuf,
    id: String,
    home: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expired {
    path: Option<PathBuf>,
    stamp: Option<((u64, u64), u64, SystemTime)>,
}

impl Expired {
    pub(in crate::services::session_resume) fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

impl Probe {
    pub fn for_channel(
        provider: ProviderKind,
        cwd: PathBuf,
        id: String,
        channel: u64,
        logical: &str,
    ) -> Option<Self> {
        let home = crate::services::discord::org_schema::predicted_launch_home(
            provider.clone(),
            Some(channel),
            logical,
        )
        .ok()?;
        Self::in_home(provider, cwd, id, home)
    }

    pub(super) fn in_home(
        provider: ProviderKind,
        cwd: PathBuf,
        id: String,
        home: Option<PathBuf>,
    ) -> Option<Self> {
        uuid::Uuid::parse_str(&id).ok()?;
        if !cwd.is_absolute()
            || !cwd.is_dir()
            || !matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
        {
            return None;
        }
        Some(Self {
            provider,
            cwd,
            id,
            home,
        })
    }

    pub fn expired(&self, now: SystemTime) -> Option<Expired> {
        match self.provider {
            ProviderKind::Claude => {
                use crate::services::claude_tui::transcript_tail::claude_transcript_path_candidates;
                let paths =
                    claude_transcript_path_candidates(&self.cwd, &self.id, self.home.as_deref())
                        .ok()?;
                let mut found = None;
                for path in paths {
                    if let Some(file) = transcript_evidence::inspect(&path, now).ok()? {
                        if !file.expired || found.is_some() {
                            return None;
                        }
                        found = Some(stamped(path, file)?);
                    }
                }
                Some(found.unwrap_or(Expired {
                    path: None,
                    stamp: None,
                }))
            }
            ProviderKind::Codex => self.codex(now),
            _ => None,
        }
    }

    fn codex_roots(&self) -> Option<[PathBuf; 2]> {
        use crate::services::codex_tui::rollout_tail::default_codex_home;
        let home = self.home.clone().or_else(default_codex_home)?;
        Some([home.join("sessions"), home.join("archived_sessions")])
    }

    fn codex(&self, now: SystemTime) -> Option<Expired> {
        use crate::services::codex_tui::session::prove_codex_rollout_by_session_id;
        let [sessions, archive] = self.codex_roots()?;
        let cwd = self.cwd.to_str()?;
        let prove =
            |root: &Path| prove_codex_rollout_by_session_id(Some(&self.id), Some(cwd), Some(root));
        let active = prove(&sessions);
        if let Ok(path) = &active
            && !transcript_evidence::inspect(path, now).ok()??.expired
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
        let file = transcript_evidence::inspect(&path, now).ok()??;
        if !file.expired {
            return None;
        }
        stamped(path, file)
    }

    #[cfg(unix)]
    pub fn names(&self, output_path: &str, expired: &Expired) -> bool {
        let path = Path::new(output_path);
        if let Some(known) = &expired.path {
            return path == known.as_path();
        }
        match self.provider {
            ProviderKind::Claude => {
                use crate::services::claude_tui::transcript_tail::claude_transcript_path_candidates;
                claude_transcript_path_candidates(&self.cwd, &self.id, self.home.as_deref())
                    .is_ok_and(|paths| paths.iter().any(|known| path == known.as_path()))
            }
            ProviderKind::Codex => self.codex_roots().is_some_and(|roots| {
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
            _ => false,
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

fn stamped(path: PathBuf, file: transcript_evidence::Transcript) -> Option<Expired> {
    let identity = crate::services::tui_o::shadow::capture::file_identity(&file.metadata);
    #[cfg(unix)]
    if identity.1 == 0 {
        return None;
    }
    Some(Expired {
        path: Some(path),
        stamp: Some((identity, file.metadata.len(), file.modified)),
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

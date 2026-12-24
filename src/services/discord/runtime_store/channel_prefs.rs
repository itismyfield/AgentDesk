use std::collections::HashMap;
use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::domain::host_observation::EffortResume;
use crate::services::claude_tui::transcript_tail::claude_transcript_path_candidates;
use crate::services::codex_tui::rollout_tail::{default_codex_home, find_rollout_by_session_id};
use crate::services::provider::ProviderKind;

pub(super) async fn load(pool: &PgPool, key: &str) -> Result<Option<String>, String> {
    sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())
}

pub(super) async fn change(
    pool: &PgPool,
    key: &str,
    next: impl FnOnce(Option<String>) -> Result<Option<String>, String>,
) -> Result<(), String> {
    let text = |error: sqlx::Error| error.to_string();
    let mut tx = pool.begin().await.map_err(text)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(key)
        .execute(&mut *tx)
        .await
        .map_err(text)?;
    let saved = sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1 FOR UPDATE")
        .bind(key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(text)?;
    if let Some(value) = next(saved)? {
        put(&mut *tx, key.to_owned(), &value).await.map_err(text)?;
    }
    tx.commit().await.map_err(text)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Tui,
    Stream,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range {
    pub conversation: String,
    pub from: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Surface {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(default)]
    pub applied: Mode,
    #[serde(default)]
    pub ranges: Vec<Range>,
}

impl Surface {
    pub fn open_range(&mut self, conversation: &str, from: u64) {
        if !self.has_open_range(conversation) {
            self.ranges.push(Range {
                conversation: conversation.into(),
                from,
                to: None,
            });
        }
    }

    pub fn has_open_range(&self, conversation: &str) -> bool {
        self.ranges
            .iter()
            .any(|range| range.conversation == conversation && range.to.is_none())
    }

    fn close_range(&mut self, conversation: &str, extent: Extent) {
        self.ranges.retain_mut(|range| {
            if range.conversation != conversation || range.to.is_some() {
                return true;
            }
            match extent {
                Extent::Length(end) if end > range.from => range.to = Some(end),
                Extent::Unreadable => {}
                Extent::Length(_) | Extent::Absent => return false,
            }
            true
        });
    }
}

const TERMINAL: &str = "channel_pref:terminal:";
const MOVE: &str = "channel_pref:terminal_move:";

async fn by_channel(pool: &PgPool, prefix: &str) -> Result<HashMap<u64, String>, String> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT key, value FROM kv_meta WHERE starts_with(key, $1)")
            .bind(prefix)
            .fetch_all(pool)
            .await
            .map_err(|error| error.to_string())?;
    let saved = rows.iter().filter_map(|(key, value)| {
        let channel = key.strip_prefix(prefix)?.parse().ok()?;
        Some((channel, value.clone()))
    });
    Ok(saved.collect())
}

async fn put(db: impl sqlx::PgExecutor<'_>, key: String, value: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO kv_meta (key, value) VALUES ($1, $2)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(key)
    .bind(value)
    .execute(db)
    .await
    .map(drop)
}

pub async fn terminals(pool: &PgPool) -> Result<HashMap<u64, String>, String> {
    by_channel(pool, TERMINAL).await
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalMove {
    pub host: String,
    pub resume: Option<EffortResume>,
}

pub async fn terminal_moves(pool: &PgPool) -> Result<Vec<(u64, TerminalMove)>, String> {
    let saved = by_channel(pool, MOVE).await?.into_iter();
    let read = |(channel, value): (u64, String)| {
        let read = serde_json::from_str(&value).map_err(|error| error.to_string());
        Ok((channel, read?))
    };
    saved.map(read).collect()
}

pub async fn begin_terminal_move(
    pool: &PgPool,
    channel: u64,
    moved: &TerminalMove,
) -> Result<(), String> {
    let value = serde_json::to_string(moved).map_err(|error| error.to_string())?;
    let put = put(pool, format!("{MOVE}{channel}"), &value).await;
    put.map_err(|error| error.to_string())
}

pub async fn end_terminal_move(
    pool: &PgPool,
    channel: u64,
    saved: Option<&str>,
) -> Result<(), String> {
    let ended = async {
        let mut tx = pool.begin().await?;
        if let Some(host) = saved {
            put(&mut *tx, format!("{TERMINAL}{channel}"), host).await?;
        }
        sqlx::query("DELETE FROM kv_meta WHERE key = $1")
            .bind(format!("{MOVE}{channel}"))
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    };
    ended.await.map_err(|error: sqlx::Error| error.to_string())
}

fn surface_key(channel: u64) -> String {
    format!("channel_pref:tuimode:{channel}")
}

fn decode(saved: Option<String>) -> Result<Surface, String> {
    saved.map_or_else(
        || Ok(Surface::default()),
        |value| serde_json::from_str(&value).map_err(|error| error.to_string()),
    )
}

pub async fn surface(pool: &PgPool, channel: u64) -> Result<Surface, String> {
    decode(load(pool, &surface_key(channel)).await?)
}

pub async fn change_surface(
    pool: &PgPool,
    channel: u64,
    update: impl FnOnce(&mut Surface),
) -> Result<(), String> {
    change(pool, &surface_key(channel), |saved| {
        let before = decode(saved)?;
        let mut after = before.clone();
        update(&mut after);
        (after != before)
            .then(|| serde_json::to_string(&after).map_err(|error| error.to_string()))
            .transpose()
    })
    .await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extent {
    Length(u64),
    Absent,
    Unreadable,
}

fn length(path: &Path) -> io::Result<u64> {
    Ok(File::open(path)?.metadata()?.len())
}

pub fn measure(provider: &ProviderKind, cwd: &Path, conversation: &str) -> Extent {
    let measured = match provider {
        ProviderKind::Claude => claude_length(cwd, conversation),
        ProviderKind::Codex => codex_length(conversation),
        _ => Err(ErrorKind::Unsupported.into()),
    };
    match measured {
        Ok(Some(end)) => Extent::Length(end),
        Ok(None) => Extent::Absent,
        Err(error) => {
            tracing::warn!(provider = provider.as_str(), %error, "conversation file unreadable");
            Extent::Unreadable
        }
    }
}

fn claude_length(cwd: &Path, conversation: &str) -> io::Result<Option<u64>> {
    let candidates =
        claude_transcript_path_candidates(cwd, conversation, None).map_err(io::Error::other)?;
    for path in candidates {
        match length(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            measured => return measured.map(Some),
        }
    }
    Ok(None)
}

fn codex_length(conversation: &str) -> io::Result<Option<u64>> {
    uuid::Uuid::parse_str(conversation).map_err(io::Error::other)?;
    if let Some(path) = find_rollout_by_session_id(conversation) {
        return length(&path).map(Some);
    }
    let home = default_codex_home().ok_or(ErrorKind::NotFound)?;
    std::fs::read_dir(&home)?;
    let suffix = format!("-{conversation}.jsonl");
    let mut folders: Vec<PathBuf> = vec![home.join("sessions")];
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            entries => entries?,
        };
        for entry in entries {
            let path = entry?.path();
            if path.is_dir() {
                folders.push(path);
            } else if path.to_string_lossy().ends_with(&suffix) {
                return Err(io::Error::other("rollout appeared while it was measured"));
            }
        }
    }
    Ok(None)
}

pub async fn close_range(
    pool: &PgPool,
    channel: u64,
    (provider, cwd): (&ProviderKind, &Path),
    conversation: &str,
) -> Result<Extent, String> {
    let (provider, cwd, id) = (provider.clone(), cwd.to_owned(), conversation.to_owned());
    let extent = tokio::task::spawn_blocking(move || measure(&provider, &cwd, &id))
        .await
        .map_err(|error| error.to_string())?;
    change_surface(pool, channel, |surface| {
        surface.close_range(conversation, extent)
    })
    .await?;
    Ok(extent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TestEnvVarGuard;

    const CLAUDE: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
    const CODEX: &str = "019b0a2c-7a3e-7c11-8b52-3f1e0d9c4a77";

    #[test]
    fn a_range_closes_only_on_a_measured_end() {
        for (extent, left) in [
            (Extent::Length(40), Some(Some(40))),
            (Extent::Length(10), None),
            (Extent::Length(4), None),
            (Extent::Absent, None),
            (Extent::Unreadable, Some(None)),
        ] {
            let mut surface = Surface::default();
            surface.open_range(CLAUDE, 10);
            surface.open_range(CLAUDE, 90);
            surface.open_range(CODEX, 0);
            surface.close_range(CLAUDE, extent);
            let kept = surface
                .ranges
                .iter()
                .find(|range| range.conversation == CLAUDE);
            assert_eq!(
                kept.map(|range| (range.from, range.to)),
                left.map(|to| (10, to))
            );
            assert!(surface.has_open_range(CODEX));
        }
    }

    #[tokio::test]
    async fn saved_ranges_follow_the_conversation_file_pg() {
        let home = tempfile::tempdir().unwrap();
        let _home = TestEnvVarGuard::set_path("CLAUDE_CONFIG_DIR", home.path());
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let cwd = Path::new("/work/tree");
        let owner = (&ProviderKind::Claude, cwd);
        assert_eq!(surface(&pool, 7).await.unwrap(), Surface::default());
        let open = |from| change_surface(&pool, 7, move |surface| surface.open_range(CLAUDE, from));
        let ranges = async || surface(&pool, 7).await.unwrap().ranges;

        open(0).await.unwrap();
        let absent = close_range(&pool, 7, owner, CLAUDE).await.unwrap();
        assert_eq!((absent, ranges().await), (Extent::Absent, Vec::new()));

        let path = claude_transcript_path_candidates(cwd, CLAUDE, None)
            .unwrap()
            .remove(0);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "12345678").unwrap();
        open(3).await.unwrap();
        let measured = close_range(&pool, 7, owner, CLAUDE).await.unwrap();
        assert_eq!(measured, Extent::Length(8));
        let closed = Range {
            conversation: CLAUDE.into(),
            from: 3,
            to: Some(8),
        };
        assert_eq!(ranges().await, [closed.clone()]);

        open(8).await.unwrap();
        close_range(&pool, 7, owner, CLAUDE).await.unwrap();
        assert_eq!(ranges().await, [closed.clone()]);
        assert!(!surface(&pool, 8).await.unwrap().has_open_range(CLAUDE));

        change_surface(&pool, 7, |surface| surface.mode = Some(Mode::Stream))
            .await
            .unwrap();
        let saved = surface(&pool, 7).await.unwrap();
        assert_eq!((saved.mode, saved.applied), (Some(Mode::Stream), Mode::Tui));
        assert_eq!(saved.ranges, [closed]);
    }

    #[test]
    fn codex_file_that_cannot_be_read_is_not_absent() {
        let home = tempfile::tempdir().unwrap();
        let _home = TestEnvVarGuard::set_path("CODEX_HOME", home.path());
        let extent = || measure(&ProviderKind::Codex, home.path(), CODEX);
        assert_eq!(extent(), Extent::Absent);
        let day = home.path().join("sessions/2026/12/24");
        std::fs::create_dir_all(&day).unwrap();
        assert_eq!(extent(), Extent::Absent);
        let rollout = day.join(format!("rollout-2026-12-24T10-00-00-{CODEX}.jsonl"));
        std::fs::write(&rollout, "1234").unwrap();
        assert_eq!(extent(), Extent::Length(4));
        std::fs::remove_file(&rollout).unwrap();
        std::fs::create_dir(home.path().join("blocked")).unwrap();
        std::fs::remove_dir_all(home.path().join("sessions")).unwrap();
        std::fs::write(home.path().join("sessions"), "not a folder").unwrap();
        assert_eq!(extent(), Extent::Unreadable);
    }
}

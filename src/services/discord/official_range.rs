use std::path::{Path, PathBuf};
use std::sync::Arc;

use sqlx::PgPool;

use super::runtime_store::channel_prefs::{change_surface, settle_move};
use super::session_termination::restart_recovery::{Selected, select};
use super::{ChannelId, SharedData};
use crate::services::claude_tui::transcript_tail::claude_transcript_path;
use crate::services::codex_tui::rollout_tail::{
    default_codex_home, find_rollout_by_session_id_under,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host::terminal_choice::{
    Mode, Range, open_ranges, switch_mode, switch_resume,
};
use crate::services::session_host::thread_host::switching;
use crate::services::tui_o::writer::agy_delivery::{Entry, replace_quiet};
use crate::services::tui_prompt_dedupe::binding_context::execution_context;

type Extent = Option<(PathBuf, u64)>;

const MISSING: &str =
    "이어 갈 대화 파일이 없어요. /clear로 새로 시작하거나 /tuimode on으로 돌아가 주세요.";

fn candidate(
    provider: &ProviderKind,
    id: &str,
    home: Option<&Path>,
    cwd: &Path,
) -> Result<Option<PathBuf>, String> {
    if *provider == ProviderKind::Claude {
        return claude_transcript_path(cwd, id, home).map(Some);
    }
    let Some(home) = home.map(Path::to_owned).or_else(default_codex_home) else {
        return Ok(None);
    };
    let root = home.join("sessions");
    match std::fs::read_dir(&root) {
        Ok(_) => Ok(find_rollout_by_session_id_under(&root, id)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", root.display())),
    }
}

fn measure(
    provider: &ProviderKind,
    (id, file): (&str, Option<&Path>),
    (cwd, homes): (&Path, &[Option<PathBuf>]),
) -> Result<Extent, String> {
    let mut paths: Vec<_> = file.map(Path::to_owned).into_iter().collect();
    if paths.is_empty() {
        for home in homes {
            paths.extend(candidate(provider, id, home.as_deref(), cwd)?);
        }
    }
    for path in paths {
        let read = path
            .canonicalize()
            .and_then(|path| Ok((path.metadata()?.len(), path)));
        match read {
            Ok((length, path)) => return Ok(Some((path, length))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{}: {error}", path.display())),
        }
    }
    Ok(None)
}

fn close(ranges: &mut Vec<Range>, ended: &[(String, Extent)]) {
    ranges.retain_mut(|range| {
        let ended = ended.iter().find(|(id, _)| *id == range.conversation);
        let Some((_, extent)) = ended.filter(|_| range.to.is_none()) else {
            return true;
        };
        let Some((file, length)) = extent.clone().filter(|(_, length)| *length > range.from) else {
            return false;
        };
        (range.file, range.to) = (Some(file), Some(length));
        true
    });
}

pub async fn enter(
    pool: &PgPool,
    (provider, channel): (&ProviderKind, u64),
    conversation: &str,
    (cwd, home): (&Path, Option<&Path>),
    entry: Entry,
) -> Result<(), String> {
    let (open, others): (Vec<_>, Vec<_>) = open_ranges(channel)
        .into_iter()
        .partition(|range| range.conversation == conversation);
    if !open.is_empty() {
        return Ok(());
    }
    let (provider, id, cwd) = (provider.clone(), conversation.to_owned(), cwd.to_owned());
    let homes = [home.map(Path::to_owned)];
    let measured = tokio::task::spawn_blocking(move || {
        let place = (cwd.as_path(), homes.as_slice());
        let start = match entry {
            Entry::Fresh => Some((None, 0)),
            Entry::Resuming | Entry::Resumed => {
                measure(&provider, (&id, None), place)?.map(|(file, length)| (Some(file), length))
            }
        };
        let ended = others.into_iter().filter_map(|range| {
            let known = (range.conversation.as_str(), range.file.as_deref());
            let extent = measure(&provider, known, place).ok()?;
            Some((range.conversation, extent))
        });
        Ok::<_, String>((start, ended.collect::<Vec<_>>()))
    });
    let (start, ended) = measured.await.map_err(|error| error.to_string())??;
    let Some((file, from)) = start else {
        return match entry {
            Entry::Resumed => Err(MISSING.into()),
            Entry::Resuming | Entry::Fresh => Ok(()),
        };
    };
    change_surface(pool, channel, |surface| {
        close(&mut surface.ranges, &ended);
        surface.applied = Mode::Stream;
        let kept = |range: &Range| {
            range.to.is_none() || range.file.as_ref().is_none_or(|file| file.exists())
        };
        surface.ranges.retain(kept);
        let same =
            |range: &&mut Range| range.conversation == conversation && range.to == Some(from);
        match surface.ranges.last_mut().filter(same) {
            Some(range) => range.to = None,
            None => surface.ranges.push(Range {
                conversation: conversation.to_owned(),
                file,
                from,
                to: None,
            }),
        }
    })
    .await
}

pub async fn leave(
    pool: &PgPool,
    (provider, channel): (&ProviderKind, u64),
    cwd: &Path,
) -> Result<(), String> {
    let open = open_ranges(channel);
    if open.is_empty() {
        return Ok(());
    }
    let (provider, cwd) = (provider.clone(), cwd.to_owned());
    let measured = tokio::task::spawn_blocking(move || {
        let homes = super::org_schema::launch_homes(provider.clone(), Some(channel), "")?;
        let ended = open.into_iter().map(|range| {
            let known = (range.conversation.as_str(), range.file.as_deref());
            let extent = measure(&provider, known, (&cwd, &homes))?;
            Ok::<_, String>((range.conversation, extent))
        });
        ended.collect::<Result<Vec<_>, _>>()
    });
    let ended = measured.await.map_err(|error| error.to_string())??;
    change_surface(pool, channel, |surface| {
        close(&mut surface.ranges, &ended);
        surface.applied = Mode::Tui;
    })
    .await
}

pub async fn conversation(shared: &Arc<SharedData>, channel: ChannelId) -> Option<String> {
    let moved = switch_resume(channel.get()).map(|moved| moved.native_session);
    let Selected::Target(target) = select(shared, &shared.provider, channel).await else {
        return moved;
    };
    if target.live() && !target.record.is_recorded() {
        let (provider, nonce) = (
            &target.record.owner.provider,
            &target.record.execution_nonce,
        );
        let launched = execution_context(provider, nonce).ok();
        return launched
            .and_then(|launched| launched.expected_native_session_id)
            .or(moved);
    }
    if !target.live() && moved.is_some() {
        return moved;
    }
    let ids = target.row.provider_session_ids(&target.pool).await.ok()??;
    ids.raw_provider_session_id
}

pub async fn opened(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    before: Option<String>,
) -> Result<bool, String> {
    let now = conversation(shared, channel).await;
    if switch_mode(channel.get()) == Some(Mode::Stream)
        && let (Some(pool), Some(host)) = (shared.pg_pool.as_ref(), switching(channel.get()))
    {
        settle_move(pool, channel.get(), Some(host.as_str())).await?;
    }
    Ok(before.is_some() && now != before)
}

pub async fn abandon(shared: &Arc<SharedData>, channel: ChannelId) {
    let (Some(Mode::Stream), Some(pool)) = (switch_mode(channel.get()), shared.pg_pool.as_ref())
    else {
        return;
    };
    let ended = match select(shared, &shared.provider, channel).await {
        Selected::Vacant => true,
        Selected::Target(target) if !target.live() => true,
        Selected::Target(target) if target.record.is_recorded() => {
            replace_quiet(pool, &target.row).await.is_ok()
        }
        _ => false,
    };
    if ended && let Err(error) = settle_move(pool, channel.get(), None).await {
        tracing::warn!(channel = channel.get(), error, "an unopened mode is kept");
    }
}

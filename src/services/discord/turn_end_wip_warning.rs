use std::path::Path;

use crate::db::postgres::shared_config::Setting;
use crate::domain::provider::ProviderKind;
use crate::utils::wip_detect::{WipWarning, check_wip_uncommitted_files};

const WIP_WARNING_MARKER: &str = "⚠️ **턴을 완료하기 전에 커밋되지 않은 변경사항을 확인하세요.**";

pub fn stash_scope(provider: &ProviderKind, channel: u64) -> String {
    format!("{}:{channel}", provider.as_str())
}

pub async fn store(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    channel: u64,
    warning: &str,
) -> Result<(), String> {
    let pool = pool.ok_or("WIP warning stash requires PostgreSQL")?;
    Setting("turn_end_wip_warning", &stash_scope(provider, channel))
        .put(pool, warning.trim(), true)
        .await
        .map_err(|error| error.to_string())
}

pub async fn consume(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    channel: u64,
    warning: &str,
) -> Result<(), String> {
    let pool = pool.ok_or("WIP warning settlement requires PostgreSQL")?;
    Setting("turn_end_wip_warning", &stash_scope(provider, channel))
        .delete_value(pool, warning)
        .await
        .map(drop)
        .map_err(|error| error.to_string())
}

pub(in crate::services::discord) fn turn_end_wip_warning_text(
    worktree_path: &str,
) -> Option<String> {
    let worktree_path = worktree_path.trim();
    if worktree_path.is_empty() {
        return None;
    }
    let workspace = Path::new(worktree_path);
    if !workspace.is_dir() {
        return None;
    }
    let warning = check_wip_uncommitted_files(workspace)?;
    Some(format_turn_end_wip_warning(&warning))
}

fn format_turn_end_wip_warning(warning: &WipWarning) -> String {
    format!(
        "{WIP_WARNING_MARKER}\n\
         작업공간: `{}`\n\
         파일 수: 스테이징됨 {}개 · 스테이징 안 됨 {}개 · 추적되지 않음 {}개\n\
         턴을 끝내기 전에 변경사항을 커밋하거나 명시적으로 폐기하세요.",
        warning.workspace.display().to_string().replace('`', "\\`"),
        warning.staged.len(),
        warning.unstaged.len(),
        warning.untracked.len()
    )
}

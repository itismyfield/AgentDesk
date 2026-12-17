//! A Claude turn that cannot continue its requested session tells the channel once.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};
use tracing::Instrument;

/// The lifecycle session-notice class this notice posts under, as a failed resume does.
const REASON: &str = "lifecycle.session_resume_failed";

/// Lost sessions this process already announced, by channel; the outbox key covers a restart.
static ANNOUNCED: LazyLock<Mutex<HashSet<(u64, String)>>> = LazyLock::new(Default::default);

pub(super) enum Lost<'a> {
    Missing(&'a Path),
    Unresumable,
    OtherAccount,
    Replaced,
}

pub(super) fn cold_instructions<'a>(
    system: Option<&'a str>,
    token: Option<&crate::services::provider::CancelToken>,
    channel: Option<u64>,
    previous: Option<&str>,
    substitution: Option<&super::tui_session_launch::prepared::FreshSubstitution>,
) -> Option<std::borrow::Cow<'a, str>> {
    if let Some(lost) = substitution.filter(|lost| previous == Some(lost.requested.as_str())) {
        announce(
            crate::db::cancel_tombstones::global_pool(),
            channel,
            &lost.requested,
            Lost::Missing(&lost.missing_transcript),
        );
    }
    launch_prompt(system, token, channel, previous.map(|id| (id, None)))
}

pub(super) fn launch_prompt<'a>(
    system: Option<&'a str>,
    token: Option<&crate::services::provider::CancelToken>,
    channel: Option<u64>,
    previous: Option<(&str, Option<&Path>)>,
) -> Option<std::borrow::Cow<'a, str>> {
    let unchanged = system.map(std::borrow::Cow::Borrowed);
    let (Some(token), Some(channel), Some((id, path))) = (token, channel, previous) else {
        return unchanged;
    };
    let previous = crate::db::session_transcripts::PreviousProviderSession {
        provider: "claude".into(),
        session_id: id.to_owned(),
        path: path.map(Path::to_owned),
    };
    let Some(reference) =
        crate::services::provider::session_prompt::fallback_instructions(token, channel, previous)
    else {
        return unchanged;
    };
    if reference.is_empty() {
        return unchanged;
    }
    let mut prompt = system.unwrap_or_default().to_owned();
    if !prompt.is_empty() {
        prompt.push_str("\n\n");
    }
    prompt.push_str(&reference);
    Some(std::borrow::Cow::Owned(prompt))
}

struct Notice {
    target: String,
    session_key: String,
    content: String,
}

fn prepare(channel: Option<u64>, requested: &str, lost: Lost<'_>) -> Option<Notice> {
    let (reason, missing, why, next) = match lost {
        Lost::Missing(missing) => (
            "transcript_missing",
            Some(missing.display().to_string()),
            " 기록을 찾지 못해",
            "시작했습니다",
        ),
        Lost::Unresumable => (
            "resume_never_started",
            None,
            "을 이어받지 못해",
            "전환합니다",
        ),
        Lost::OtherAccount => (
            "other_account",
            None,
            "은 이 계정에서 이어받을 수 없어",
            "시작했습니다",
        ),
        Lost::Replaced => (
            "transcript_replaced",
            None,
            "의 기록 파일이 바뀌어",
            "시작했습니다",
        ),
    };
    tracing::warn!(
        channel_id = channel,
        requested_session_id = requested,
        missing_transcript = ?missing,
        resumed = false,
        reason,
        "Claude resume unavailable; launching a fresh session instead"
    );
    let channel = channel?;
    let short = claim(channel, requested)?;
    Some(Notice {
        target: format!("channel:{channel}"),
        session_key: format!("claude_resume_lost:{requested}"),
        content: format!(
            "♻️ 이전 세션 {short}{why} 새 세션으로 {next}. 이전 대화 맥락은 이어지지 않습니다."
        ),
    })
}

pub(super) fn announce(
    pool: Option<&sqlx::PgPool>,
    channel: Option<u64>,
    requested: &str,
    lost: Lost<'_>,
) {
    let Some(notice) = prepare(channel, requested, lost) else {
        return;
    };
    let (Some(pool), Ok(runtime)) = (pool, tokio::runtime::Handle::try_current()) else {
        return;
    };
    enqueue_before_launch(&runtime, pool, notice);
}

pub(super) fn announce_herdr(
    runtime: &tokio::runtime::Handle,
    (pool, channel): (&sqlx::PgPool, u64),
    requested: &str,
    lost: Lost<'_>,
) {
    if let Some(notice) = prepare(Some(channel), requested, lost) {
        enqueue_before_launch(runtime, pool, notice);
    }
}

fn enqueue_before_launch(runtime: &tokio::runtime::Handle, pool: &sqlx::PgPool, notice: Notice) {
    let pool = pool.clone();
    let deadline = crate::utils::bridge_deadline::current();
    let (done, settled) = std::sync::mpsc::sync_channel(1);
    runtime.spawn(
        async move {
            let result = crate::services::message_outbox::enqueue_lifecycle_notification_before(
                Some(&pool),
                &notice.target,
                Some(&notice.session_key),
                REASON,
                &notice.content,
                deadline,
            )
            .await;
            let _ = done.send(result);
        }
        .instrument(crate::logging::intake_timing::carry()),
    );
    let _ = settled.recv();
}

/// Logs that the thread's stored session `requested` has no hook-verified binding to resume under,
/// and posts the channel one notice that the turn starts fresh with the thread's recent messages.
pub async fn announce_unverified(pool: Option<&sqlx::PgPool>, channel: u64, requested: &str) {
    tracing::warn!(
        channel_id = channel,
        requested_session_id = requested,
        resumed = false,
        reason = %"thread_unverified_provider_session",
        "Claude thread session has no verified binding; launching a fresh session instead"
    );
    let (Some(short), Some(pool)) = (claim(channel, requested), pool) else {
        return;
    };
    let content = format!(
        "♻️ 이전 세션({short})은 이 스레드에서 이어받을 수 없어 새 세션으로 시작했습니다. 스레드의 최근 대화만 전달됩니다."
    );
    let (target, session_key) = (
        format!("channel:{channel}"),
        format!("claude_resume_unverified:{requested}"),
    );
    let queued = crate::services::message_outbox::enqueue_lifecycle_notification_pg(
        pool,
        &target,
        Some(&session_key),
        REASON,
        &content,
    );
    if let Err(error) = queued.await {
        tracing::warn!(channel_id = channel, %error, "unverified thread resume notice was not queued");
    }
}

/// Claims the one notice of `requested` in this channel; its short id when this call won it.
fn claim(channel: u64, requested: &str) -> Option<String> {
    let claimed = (ANNOUNCED.lock().unwrap_or_else(PoisonError::into_inner))
        .insert((channel, requested.to_string()));
    if !claimed {
        return None;
    }
    #[cfg(any(test, feature = "test-support"))]
    (POSTED.lock().unwrap_or_else(PoisonError::into_inner)).push(requested.to_string());
    Some(requested.chars().take(8).collect())
}

#[cfg(any(test, feature = "test-support"))]
static POSTED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// How many notices this process posted for the lost session `requested`.
#[cfg(any(test, feature = "test-support"))]
pub fn posted_for_tests(requested: &str) -> usize {
    let posted = POSTED.lock().unwrap_or_else(PoisonError::into_inner);
    posted.iter().filter(|posted| *posted == requested).count()
}

/// Forgets the in-process claim on `requested`, as a restart does.
#[cfg(any(test, feature = "test-support"))]
pub fn forget_for_tests(requested: &str) {
    let mut announced = ANNOUNCED.lock().unwrap_or_else(PoisonError::into_inner);
    announced.retain(|(_, lost)| lost != requested);
}

#[cfg(test)]
#[path = "fresh_notice_tests.rs"]
mod tests;

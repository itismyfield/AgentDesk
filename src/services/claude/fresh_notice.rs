use std::collections::HashSet;
use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};
use tracing::Instrument;

const REASON: &str = "lifecycle.session_resume_failed";

static ANNOUNCED: LazyLock<Mutex<HashSet<(u64, String)>>> = LazyLock::new(Default::default);

pub(super) enum Lost<'a> {
    Missing(&'a Path),
    Unresumable,
    OtherAccount,
    Replaced,
}

pub(super) fn announce_hosted(
    runtime: &tokio::runtime::Handle,
    (pool, channel): (&sqlx::PgPool, u64),
    requested: &str,
    lost: Lost<'_>,
) {
    const LOST: &str = "이전 대화를 이어 가지 못했어요.";
    const OTHER: &str = "이 계정에서 이전 대화를 이어 가지 못했어요.";
    let (reason, missing, why) = match lost {
        Lost::Missing(missing) => (
            "transcript_missing",
            Some(missing.display().to_string()),
            "이전 대화 기록을 찾지 못해",
        ),
        Lost::Unresumable => ("resume_never_started", None, LOST),
        Lost::OtherAccount => ("other_account", None, OTHER),
        Lost::Replaced => ("transcript_replaced", None, "이전 대화 기록이 바뀌어"),
    };
    tracing::warn!(
        channel_id = channel,
        requested_session_id = requested,
        missing_transcript = ?missing,
        resumed = false,
        reason,
        "Claude resume unavailable; launching a fresh session instead"
    );
    if !claim(channel, requested) {
        return;
    };
    let target = format!("channel:{channel}");
    let session_key = format!("claude_resume_lost:{requested}");
    let content = format!("{why} 새 대화를 시작했어요. 필요한 내용을 다시 알려 주세요.");
    let pool = pool.clone();
    let deadline = crate::utils::bridge_deadline::current();
    let (done, settled) = std::sync::mpsc::sync_channel(1);
    runtime.spawn(
        async move {
            let result = crate::services::message_outbox::enqueue_lifecycle_notification_before(
                Some(&pool),
                &target,
                Some(&session_key),
                REASON,
                &content,
                deadline,
            )
            .await;
            let _ = done.send(result);
        }
        .instrument(crate::logging::intake_timing::carry()),
    );
    let _ = settled.recv();
}

pub async fn announce_unverified(pool: Option<&sqlx::PgPool>, channel: u64, requested: &str) {
    tracing::warn!(
        channel_id = channel,
        requested_session_id = requested,
        resumed = false,
        reason = %"thread_unverified_provider_session",
        "Claude thread session has no verified binding; launching a fresh session instead"
    );
    let (true, Some(pool)) = (claim(channel, requested), pool) else {
        return;
    };
    let content = "이전 대화를 이어 가지 못했어요. 이 글타래의 최근 대화만 전달해요. 필요한 내용을 다시 알려 주세요.";
    let (target, session_key) = (
        format!("channel:{channel}"),
        format!("claude_resume_unverified:{requested}"),
    );
    let queued = crate::services::message_outbox::enqueue_lifecycle_notification_pg(
        pool,
        &target,
        Some(&session_key),
        REASON,
        content,
    );
    if let Err(error) = queued.await {
        tracing::warn!(channel_id = channel, %error, "unverified thread resume notice was not queued");
    }
}

fn claim(channel: u64, requested: &str) -> bool {
    let claimed = (ANNOUNCED.lock().unwrap_or_else(PoisonError::into_inner))
        .insert((channel, requested.to_string()));
    #[cfg(any(test, feature = "test-support"))]
    if claimed {
        (POSTED.lock().unwrap_or_else(PoisonError::into_inner)).push(requested.to_string());
    }
    claimed
}

#[cfg(any(test, feature = "test-support"))]
static POSTED: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[cfg(any(test, feature = "test-support"))]
pub fn posted_for_tests(requested: &str) -> usize {
    let posted = POSTED.lock().unwrap_or_else(PoisonError::into_inner);
    posted.iter().filter(|posted| *posted == requested).count()
}

#[cfg(any(test, feature = "test-support"))]
pub fn forget_for_tests(requested: &str) {
    let mut announced = ANNOUNCED.lock().unwrap_or_else(PoisonError::into_inner);
    announced.retain(|(_, lost)| lost != requested);
}

#[cfg(test)]
#[path = "fresh_notice_tests.rs"]
mod tests;

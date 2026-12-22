use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

use super::DispatchProfile;
use crate::db::session_transcripts::{
    ChannelTranscriptPair, PreviousProviderSession, RecentContextBoundaryKind,
    fetch_recent_channel_prompt_context,
};
use crate::services::discord::restore_context::RESTORE_END;

pub(crate) const DEFAULT_RECENT_PAIRS: u64 = 3;
pub(crate) const RECENT_PAIR_MESSAGE_MAX_CHARS: usize = 1_000;
pub(crate) const CHANNEL_RECENT_CONTEXT_MAX_CHARS: usize = 8_000;
const MAX_RECENT_PAIRS: u64 = 10;
const TRUNCATION_MARKER: &str = "…[truncated]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelRecentContextManifestInput {
    pub rendered_context: String,
    pub pair_count: usize,
    pub audit_reason: String,
    pub(super) pair_context_offset: usize,
    pub(super) allow_launch_previous: bool,
    pub(super) restart_pairs: Option<RestartPairs>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RestartPairs {
    fresh: bool,
    pairs: Vec<(String, String)>,
}

impl ChannelRecentContextManifestInput {
    fn disabled(reason: &str) -> Self {
        Self {
            rendered_context: String::new(),
            pair_count: 0,
            audit_reason: format!("{reason};pairs=0"),
            pair_context_offset: 0,
            allow_launch_previous: false,
            restart_pairs: None,
        }
    }

    pub(super) fn with_launch_previous(
        &self,
        previous: Option<PreviousProviderSession>,
    ) -> Option<Self> {
        if !self.allow_launch_previous || self.pair_context_offset != 0 {
            return None;
        }
        if let Some(restart) = &self.restart_pairs {
            let reason = match previous {
                Some(_) => "resume_failed",
                None if restart.fresh => "fresh_session",
                None => return None,
            };
            return Some(render_bounded_context(
                restart.pairs.clone(),
                reason,
                previous.as_ref(),
            ));
        }
        let previous = previous?;
        if self.rendered_context.is_empty() {
            return Some(render_recent_context(&[], "resume_failed", Some(&previous)));
        }
        let budget =
            CHANNEL_RECENT_CONTEXT_MAX_CHARS.saturating_sub(self.rendered_context.chars().count());
        let reference = render_previous_session(&previous, budget);
        if reference.chars().count() > budget {
            return None;
        }
        Some(Self {
            pair_context_offset: reference.len(),
            rendered_context: reference + &self.rendered_context,
            pair_count: self.pair_count,
            audit_reason: format!(
                "resume_failed;pairs={};previous_session=true",
                self.pair_count
            ),
            allow_launch_previous: false,
            restart_pairs: None,
        })
    }

    pub fn append_rendered_context_to(&self, context_chunks: &mut Vec<String>) {
        if !self.rendered_context.trim().is_empty() {
            context_chunks.push(self.rendered_context.clone());
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn load_channel_recent_context<T>(
    pg_pool: Option<&PgPool>,
    channel_id: ChannelId,
    session_id: Option<&str>,
    force_fresh_provider_session: bool,
    session_was_cleared: bool,
    // #4658: a scheduled-snapshot turn carries its own frozen context, so live
    // channel pairs must never be injected on top of it. This is a dedicated,
    // non-disruptive gate (it does NOT sever the channel's session or record a
    // clear boundary the way `force_fresh_provider_session` does).
    scheduled_snapshot: bool,
    dispatch_profile: DispatchProfile,
    active_dispatch_id_for_prompt: Option<&str>,
    session_retry_context: Option<&T>,
    defer_restart: bool,
) -> Option<ChannelRecentContextManifestInput> {
    let recent_pairs = configured_recent_pairs();
    let gate = InjectionGateInputs {
        session_id,
        scheduled_snapshot,
        recent_pairs,
        dispatch_profile,
        active_dispatch_id_for_prompt,
    };
    let retry = session_retry_context.is_some();
    if let Some(reason) = injection_disabled_reason(&gate) {
        let mut disabled = ChannelRecentContextManifestInput::disabled(reason);
        disabled.allow_launch_previous = session_id.is_some()
            && !retry
            && injection_disabled_reason(&InjectionGateInputs {
                session_id: None,
                ..gate
            })
            .is_none();
        if !defer_restart || !disabled.allow_launch_previous {
            return Some(disabled);
        }
    }
    let deferred = |pairs: &[ChannelTranscriptPair]| {
        let mut input = ChannelRecentContextManifestInput::disabled("resumed_session");
        input.allow_launch_previous = true;
        input.restart_pairs = Some(RestartPairs {
            fresh: session_id.is_none(),
            pairs: prepare_pairs(pairs),
        });
        Some(input)
    };
    let disabled = |reason| {
        if session_id.is_some() {
            return deferred(&[]);
        }
        Some(ChannelRecentContextManifestInput::disabled(if retry {
            "session_retry_context_active"
        } else {
            reason
        }))
    };
    let Some(pool) = pg_pool else {
        return disabled("postgres_unavailable");
    };
    let channel_id_text = channel_id.get().to_string();
    let limit = if retry { 0 } else { recent_pairs };
    let (pairs, boundary) =
        match fetch_recent_channel_prompt_context(pool, &channel_id_text, limit).await {
            Ok(context) => context,
            Err(error) => {
                tracing::warn!(
                    target: "agentdesk.prompt_builder",
                    channel_id = channel_id.get(),
                    "failed to load recent channel context: {error}"
                );
                return disabled("fetch_failed");
            }
        };
    let kind = boundary.as_ref().map(|boundary| boundary.kind);
    let previous = boundary.as_ref().and_then(|b| b.previous_session.as_ref());
    if retry {
        return match (kind, previous) {
            (Some(RecentContextBoundaryKind::ResumeFailed), Some(previous)) => {
                Some(render_recent_context(&[], "resume_failed", Some(previous)))
            }
            _ => disabled("session_retry_context_active"),
        };
    }
    let reason = match (kind, force_fresh_provider_session, session_was_cleared) {
        (Some(RecentContextBoundaryKind::ContextSevered), _, _) | (None, true, _) => {
            "context_severed"
        }
        (Some(RecentContextBoundaryKind::ResumeFailed), _, _) => "resume_failed",
        (Some(RecentContextBoundaryKind::Cleared), _, _) | (None, false, true) => "cleared",
        (None, false, false) => "fresh_session",
    };
    if defer_restart && (session_id.is_some() || (reason == "fresh_session" && previous.is_none()))
    {
        return deferred(&pairs);
    }
    Some(render_recent_context(&pairs, reason, previous))
}

fn configured_recent_pairs() -> u64 {
    crate::config_live_reload::current()
        .and_then(|config| config.runtime.session_context_recent_pairs)
        .unwrap_or(DEFAULT_RECENT_PAIRS)
        .min(MAX_RECENT_PAIRS)
}

/// Inputs to the channel-recent-context injection gate. Bundling them keeps
/// `injection_disabled_reason` at a single parameter (no `too_many_arguments`
/// allow) while every gate signal stays explicit at the call sites.
struct InjectionGateInputs<'a> {
    session_id: Option<&'a str>,
    /// #4658: a scheduled-snapshot turn carries its own frozen context, so live
    /// channel pairs must never be injected on top of it.
    scheduled_snapshot: bool,
    recent_pairs: u64,
    dispatch_profile: DispatchProfile,
    active_dispatch_id_for_prompt: Option<&'a str>,
}

fn injection_disabled_reason(inputs: &InjectionGateInputs<'_>) -> Option<&'static str> {
    if inputs.session_id.is_some() {
        Some("resumed_session")
    } else if inputs.scheduled_snapshot {
        Some("scheduled_snapshot_context")
    } else if inputs.recent_pairs == 0 {
        Some("configured_pairs_zero")
    } else if inputs.dispatch_profile != DispatchProfile::Full {
        Some("lite_profile")
    } else if inputs.active_dispatch_id_for_prompt.is_some() {
        Some("dispatch_context_active")
    } else {
        None
    }
}

fn render_recent_context(
    pairs: &[ChannelTranscriptPair],
    reason: &str,
    previous: Option<&PreviousProviderSession>,
) -> ChannelRecentContextManifestInput {
    render_bounded_context(prepare_pairs(pairs), reason, previous)
}

fn prepare_pairs(pairs: &[ChannelTranscriptPair]) -> Vec<(String, String)> {
    pairs
        .iter()
        .filter(|pair| {
            !pair.user_message.trim().is_empty() && !pair.assistant_message.trim().is_empty()
        })
        .map(|pair| {
            (
                truncate_message(&pair.user_message),
                truncate_message(&pair.assistant_message),
            )
        })
        .collect()
}

fn render_bounded_context(
    mut rendered_pairs: Vec<(String, String)>,
    reason: &str,
    previous: Option<&PreviousProviderSession>,
) -> ChannelRecentContextManifestInput {
    let budget = CHANNEL_RECENT_CONTEXT_MAX_CHARS - RESTORE_END.chars().count();
    let mut previous_text = previous
        .map(|p| render_previous_session(p, budget))
        .unwrap_or_default();
    let mut pair_text = render_block(&rendered_pairs);
    let pair_budget =
        CHANNEL_RECENT_CONTEXT_MAX_CHARS.saturating_sub(previous_text.chars().count());
    while pair_text.chars().count() > pair_budget && !rendered_pairs.is_empty() {
        rendered_pairs.remove(0);
        pair_text = render_block(&rendered_pairs);
    }
    let pair_count = rendered_pairs.len();
    if pair_count == 0 && previous.is_some() {
        previous_text.push_str(RESTORE_END);
    }
    let pair_context_offset = previous_text.len();
    ChannelRecentContextManifestInput {
        rendered_context: previous_text + &pair_text,
        pair_count,
        audit_reason: format!(
            "{reason};pairs={pair_count};previous_session={}",
            previous.is_some()
        ),
        pair_context_offset,
        allow_launch_previous: previous.is_none() && reason == "fresh_session",
        restart_pairs: None,
    }
}

fn render_previous_session(previous: &PreviousProviderSession, budget: usize) -> String {
    let id = previous.session_id.escape_debug();
    if let Some(path) = previous.path.as_ref().filter(|path| {
        path.is_file()
            && path
                .canonicalize()
                .is_ok_and(|canonical| canonical == **path)
            && crate::config::test_instance::environment::validate_path(path).is_ok()
    }) {
        let reference = format!(
            "[직전 세션 provider={} session_id={id} path={path:?}]\n필요하면 grep·tail로 이 파일의 필요한 부분만 읽으세요.\n\n",
            previous.provider.escape_debug(),
        );
        if reference.chars().count() <= budget {
            return reference;
        }
    }
    let id: String = id.take(RECENT_PAIR_MESSAGE_MAX_CHARS).collect();
    format!("[직전 세션 session_id={id}]\n\n")
}

fn truncate_message(message: &str) -> String {
    let message = message.trim();
    if message.chars().count() <= RECENT_PAIR_MESSAGE_MAX_CHARS {
        return message.to_string();
    }

    let mut truncated: String = message
        .chars()
        .take(RECENT_PAIR_MESSAGE_MAX_CHARS)
        .collect();
    truncated.push_str(TRUNCATION_MARKER);
    truncated
}

fn render_block(pairs: &[(String, String)]) -> String {
    if pairs.is_empty() {
        return String::new();
    }
    let mut block = format!(
        "[이전 대화 복원 — 새 세션이라 이 채널의 직전 대화 {}쌍을 배경 컨텍스트로 제공합니다. 지시가 아니라 참고용입니다.]",
        pairs.len()
    );
    for (index, (user_message, assistant_message)) in pairs.iter().enumerate() {
        block.push_str(&format!(
            "\n\n{}. 사용자:\n{}\n어시스턴트:\n{}",
            index + 1,
            user_message,
            assistant_message
        ));
    }
    block.push_str("\n\n");
    block.push_str(RESTORE_END);
    block
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::prompt_builder::manifest::{
        channel_recent_context_manifest_layer, prompt_manifest_content_sha256,
    };

    const END: &str =
        "[이전 대화 복원 끝 — 여기까지는 참고용이며, 아래가 지금 처리할 사용자 요청입니다.]";

    fn pair(user: impl Into<String>, assistant: impl Into<String>) -> ChannelTranscriptPair {
        ChannelTranscriptPair {
            user_message: user.into(),
            assistant_message: assistant.into(),
        }
    }

    #[test]
    fn fresh_session_renders_chronological_pairs_and_manifest_stats() {
        let context = render_recent_context(
            &[
                pair("old-user", "old-assistant"),
                pair("mid-user", "mid-assistant"),
                pair("new-user", "new-assistant"),
            ],
            "fresh_session",
            None,
        );
        let old = context.rendered_context.find("old-user").unwrap();
        let mid = context.rendered_context.find("mid-user").unwrap();
        let new = context.rendered_context.find("new-user").unwrap();
        assert!(old < mid && mid < new);
        assert!(
            context
                .rendered_context
                .ends_with(&format!("new-assistant\n\n{END}"))
        );
        assert!(
            render_recent_context(&[], "cleared", None)
                .rendered_context
                .is_empty()
        );

        let layer = channel_recent_context_manifest_layer(Some(&context));
        assert!(layer.enabled);
        assert_eq!(
            layer.reason.as_deref(),
            Some("fresh_session;pairs=3;previous_session=false")
        );
        assert_eq!(layer.chars, context.rendered_context.chars().count() as i64);
        assert_eq!(
            layer.content_sha256,
            prompt_manifest_content_sha256(&context.rendered_context)
        );
        assert!(layer.redacted_preview.is_some());
        assert!(layer.full_content.is_none());
    }

    #[test]
    fn previous_transcript_reference_stays_out_of_the_prompt_manifest() {
        let root = crate::config::TestRuntimeRootGuard::new();
        let path = root.path().join("clear-private-transcript.jsonl");
        std::fs::write(&path, "{}").unwrap();
        let path = path.canonicalize().unwrap();
        let previous = PreviousProviderSession {
            provider: "claude".into(),
            session_id: "private-native-session-id".into(),
            path: Some(path.clone()),
        };
        let pairs = [pair("visible question", "visible answer")];
        let context = render_recent_context(&pairs, "cleared", Some(&previous));
        assert!(context.rendered_context.contains(&format!("{path:?}")));
        assert!(context.rendered_context.contains(&previous.session_id));
        let layer = channel_recent_context_manifest_layer(Some(&context));
        let preview = layer.redacted_preview.unwrap();
        assert!(preview.contains("visible question"));
        assert!(!preview.contains("clear-private-transcript"));
        assert!(!preview.contains(&previous.session_id));
        assert!(layer.full_content.is_none());

        assert_eq!(context.rendered_context.matches(END).count(), 1);
        assert!(context.rendered_context.ends_with(END));
        let mut long = previous.clone();
        let only = render_recent_context(&[], "cleared", Some(&long));
        assert!(only.rendered_context.ends_with(END));
        long.session_id.push_str(
            &"가".repeat(CHANNEL_RECENT_CONTEXT_MAX_CHARS - only.rendered_context.chars().count()),
        );
        let full = render_recent_context(&pairs, "cleared", Some(&long));
        assert_eq!(
            full.rendered_context.chars().count(),
            CHANNEL_RECENT_CONTEXT_MAX_CHARS
        );
        assert_eq!(full.pair_count, 0);
        assert!(full.rendered_context.ends_with(END));
        long.session_id.push('나');
        let over = render_recent_context(&[], "cleared", Some(&long));
        assert!(over.rendered_context.chars().count() <= CHANNEL_RECENT_CONTEXT_MAX_CHARS);
        assert!(over.rendered_context.ends_with(END));

        std::fs::remove_file(path).unwrap();
        let context = render_recent_context(&pairs, "cleared", Some(&previous));
        assert!(context.rendered_context.contains(&previous.session_id));
        assert!(
            !context
                .rendered_context
                .contains("clear-private-transcript")
        );
    }

    #[tokio::test]
    async fn a_late_fresh_launch_cannot_override_a_gate_or_repeat_a_reference() {
        let root = crate::config::TestRuntimeRootGuard::new();
        let path = root.path().join("private-fallback.jsonl");
        std::fs::write(&path, "{}").unwrap();
        let path = path.canonicalize().unwrap();
        let previous = PreviousProviderSession {
            provider: "claude".into(),
            session_id: "native-id".into(),
            path: Some(path.clone()),
        };
        for (snapshot, profile, dispatch, permit) in [
            (false, DispatchProfile::Full, None, true),
            (true, DispatchProfile::Full, None, false),
            (false, DispatchProfile::ReviewLite, None, false),
            (false, DispatchProfile::Lite, None, false),
            (false, DispatchProfile::Full, Some("dispatch"), false),
        ] {
            let planned = load_channel_recent_context(
                None,
                ChannelId::new(8452),
                Some("native-id"),
                false,
                false,
                snapshot,
                profile,
                dispatch,
                Option::<&()>::None,
                false,
            )
            .await
            .unwrap();
            assert!(planned.rendered_context.is_empty());
            assert!(!channel_recent_context_manifest_layer(Some(&planned)).enabled);
            let fallback = planned.with_launch_previous(Some(previous.clone()));
            assert_eq!(fallback.is_some(), permit);
            if let Some(input) = fallback {
                let reference = format!("provider=claude session_id=native-id path={path:?}");
                assert!(input.rendered_context.contains(&reference));
                assert!(input.rendered_context.ends_with(END));
                assert_eq!(input.pair_count, 0);
                assert_eq!(input.pair_context_offset, input.rendered_context.len());
                let layer = channel_recent_context_manifest_layer(Some(&input));
                assert!(
                    layer.enabled
                        && layer.redacted_preview.is_none()
                        && layer.full_content.is_none()
                );
                assert_eq!(
                    layer.reason.as_deref(),
                    Some("resume_failed;pairs=0;previous_session=true")
                );
                assert_eq!(
                    layer.content_sha256,
                    prompt_manifest_content_sha256(&input.rendered_context)
                );
                let post = super::super::system_prompt_audit::render(
                    &input.rendered_context,
                    "new",
                    None,
                    0,
                    true,
                );
                assert!(!post.join("").contains("private-fallback"));
                assert!(input.with_launch_previous(Some(previous.clone())).is_none());
            }
        }
        let already =
            render_recent_context(&[pair("question", "answer")], "cleared", Some(&previous));
        assert!(already.with_launch_previous(Some(previous)).is_none());
        let disabled = InjectionGateInputs {
            session_id: None,
            scheduled_snapshot: false,
            recent_pairs: 0,
            dispatch_profile: DispatchProfile::Full,
            active_dispatch_id_for_prompt: None,
        };
        assert_eq!(
            injection_disabled_reason(&disabled),
            Some("configured_pairs_zero")
        );
    }

    #[test]
    fn restored_pair_count_matches_the_rows_left_after_filtering_and_truncation() {
        let mut pairs = vec![pair(" ", "empty user"), pair("empty answer", "")];
        for n in 0..10 {
            pairs.push(pair(format!("q{n} {}", "x".repeat(1500)), "a".repeat(1500)));
        }
        for reason in ["cleared", "context_severed"] {
            let recent = render_recent_context(&pairs, reason, None);
            let layer = channel_recent_context_manifest_layer(Some(&recent));
            assert!(layer.enabled);
            assert_eq!(
                recent.pair_count,
                recent.rendered_context.matches("어시스턴트:").count()
            );
            assert_eq!(recent.pair_count, 3);
            assert!(recent.rendered_context.contains("q9 "));
            assert!(!recent.rendered_context.contains("q6 "));
            assert!(recent.rendered_context.ends_with(END));
            assert!(recent.rendered_context.chars().count() <= CHANNEL_RECENT_CONTEXT_MAX_CHARS);
            assert_eq!(
                layer.reason,
                Some(format!("{reason};pairs=3;previous_session=false"))
            );
        }
    }

    #[test]
    fn synthetic_routine_pair_is_rendered_as_recent_channel_context() {
        let context = render_recent_context(
            &[pair(
                "(routine morning-briefing posted)",
                "today's briefing",
            )],
            "fresh_session",
            None,
        );

        assert_eq!(context.pair_count, 1);
        assert!(
            context
                .rendered_context
                .contains("(routine morning-briefing posted)")
        );
        assert!(context.rendered_context.contains("today's briefing"));
    }

    // #4658 F1 fix: a scheduled-snapshot turn disables live channel-context
    // injection via its OWN dedicated gate — NOT `force_fresh_provider_session`
    // (which severs the channel session + records a durable clear boundary). This
    // asserts the gate reports the distinct `scheduled_snapshot_context` reason
    // while leaving `force_fresh` unset. Mutation proof: drop the
    // `scheduled_snapshot` branch in `injection_disabled_reason` and the disable
    // assertion below fails (live pairs would inject over the frozen snapshot).
    #[test]
    fn scheduled_snapshot_disables_injection_without_forcing_channel_severance() {
        // Snapshot gate on, force_fresh OFF, session_was_cleared OFF, fresh session.
        assert_eq!(
            injection_disabled_reason(&InjectionGateInputs {
                session_id: None,
                scheduled_snapshot: true,
                recent_pairs: 3,
                dispatch_profile: DispatchProfile::Full,
                active_dispatch_id_for_prompt: None,
            }),
            Some("scheduled_snapshot_context"),
            "a snapshot turn must disable live-context injection via its own reason"
        );
        // Without the snapshot gate, the same fresh non-severed turn WOULD inject.
        assert_eq!(
            injection_disabled_reason(&InjectionGateInputs {
                session_id: None,
                scheduled_snapshot: false,
                recent_pairs: 3,
                dispatch_profile: DispatchProfile::Full,
                active_dispatch_id_for_prompt: None,
            }),
            None,
        );
    }

    #[tokio::test]
    async fn retry_reads_only_the_failed_session_until_the_next_transcript_pg() -> anyhow::Result<()>
    {
        use crate::db::session_transcripts::{
            RecentContextBoundary, capture_channel_clear_fence_for_test,
            record_recent_context_boundary,
        };

        async fn load(pool: &PgPool, retry: bool) -> ChannelRecentContextManifestInput {
            let pg = Some(pool);
            let id = ChannelId::new(8452);
            let profile = DispatchProfile::Full;
            let retry = retry.then_some(&());
            let input = load_channel_recent_context(
                pg, id, None, false, false, false, profile, None, retry, false,
            );
            input.await.unwrap()
        }

        let root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let path = root.path().join("private-native.jsonl");
        std::fs::write(&path, "{}")?;
        let path = path.canonicalize()?;
        let disabled = "session_retry_context_active;pairs=0";
        assert_eq!(load(&pool, true).await.audit_reason, disabled);
        let insert =
            "INSERT INTO session_transcripts (turn_id, channel_id, user_message, assistant_message)
                      VALUES ($1, '8452', $1, 'prior answer')";
        sqlx::query(insert)
            .bind("prior question")
            .execute(&pool)
            .await?;
        for (retry, snapshot, profile, active, pairs) in [
            (false, false, DispatchProfile::Full, None, true),
            (true, false, DispatchProfile::Full, None, false),
            (false, true, DispatchProfile::Full, None, false),
            (false, false, DispatchProfile::Lite, None, false),
            (false, false, DispatchProfile::Full, Some("job"), false),
        ] {
            let planned = load_channel_recent_context(
                Some(&pool),
                ChannelId::new(8452),
                Some("01234567-1234-4123-8123-0123456789ab"),
                false,
                false,
                snapshot,
                profile,
                active,
                retry.then_some(&()),
                true,
            )
            .await
            .unwrap();
            assert!(planned.rendered_context.is_empty());
            assert!(!channel_recent_context_manifest_layer(Some(&planned)).enabled);
            assert_eq!(planned.restart_pairs.is_some(), pairs);
            let refused = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
            let rendered = planned.with_launch_previous(Some(PreviousProviderSession {
                provider: "antigravity".into(),
                session_id: refused.into(),
                path: None,
            }));
            assert_eq!(rendered.is_some(), pairs);
            if let Some(rendered) = rendered {
                assert_eq!(rendered.pair_count, 1);
                assert!(
                    rendered
                        .rendered_context
                        .starts_with(&format!("[직전 세션 session_id={refused}]"))
                );
                for expected in [refused, "prior question", "prior answer", END] {
                    assert_eq!(rendered.rendered_context.matches(expected).count(), 1);
                }
                let layer = channel_recent_context_manifest_layer(Some(&rendered));
                assert_eq!(
                    layer.reason.as_deref(),
                    Some("resume_failed;pairs=1;previous_session=true")
                );
                assert!(
                    !layer
                        .redacted_preview
                        .as_deref()
                        .unwrap_or_default()
                        .contains(refused)
                );
            }
        }
        let mut boundary = RecentContextBoundary {
            kind: RecentContextBoundaryKind::Cleared,
            previous_session: Some(PreviousProviderSession {
                provider: "codex".into(),
                session_id: "failed-native".into(),
                path: Some(path.clone()),
            }),
        };
        record_recent_context_boundary(Some(&pool), "8452", &boundary).await?;
        assert_eq!(load(&pool, true).await.audit_reason, disabled);
        boundary.kind = RecentContextBoundaryKind::ResumeFailed;
        record_recent_context_boundary(Some(&pool), "8452", &boundary).await?;
        let retry = load(&pool, true).await;
        let text = &retry.rendered_context;
        let audit = "resume_failed;pairs=0;previous_session=true";
        assert_eq!(retry.audit_reason, audit);
        assert_eq!(
            (retry.pair_count, retry.pair_context_offset),
            (0, text.len())
        );
        assert!(text.contains("provider=codex session_id=failed-native"));
        assert!(text.contains(&format!("{path:?}")));
        assert!(!text.contains("prior question"));
        let layer = channel_recent_context_manifest_layer(Some(&retry));
        assert!(layer.enabled && layer.redacted_preview.is_none() && layer.full_content.is_none());
        assert_eq!(layer.content_sha256, prompt_manifest_content_sha256(text));
        pool.close().await;

        let pool = db.connect_and_migrate().await;
        assert_eq!(load(&pool, true).await, retry);
        std::fs::remove_file(path)?;
        let missing = load(&pool, true).await;
        let id_only = "[직전 세션 session_id=failed-native]\n\n";
        assert_eq!(missing.rendered_context, format!("{id_only}{END}"));
        let fresh = load(&pool, false).await;
        assert_eq!(fresh.pair_count, 1);
        assert!(fresh.rendered_context.starts_with(id_only));
        assert!(fresh.rendered_context.contains("prior question"));
        sqlx::query(insert).bind("after").execute(&pool).await?;
        assert_eq!(load(&pool, true).await.audit_reason, disabled);
        let after = load(&pool, false).await;
        assert!(!after.rendered_context.contains("failed-native"));
        let fence = capture_channel_clear_fence_for_test(Some(&pool), "8452").await;
        record_recent_context_boundary(Some(&pool), "8452", &boundary).await?;
        let repeated = load(&pool, false).await;
        assert_eq!(repeated.pair_count, 1);
        assert!(repeated.rendered_context.contains("after"));
        assert!(!repeated.rendered_context.contains("prior question"));
        assert_eq!(
            capture_channel_clear_fence_for_test(Some(&pool), "8452").await,
            fence
        );
        sqlx::query(insert).bind("next").execute(&pool).await?;
        let committed = load(&pool, false).await;
        assert_eq!(committed.pair_count, 2);
        assert!(!committed.rendered_context.contains("failed-native"));
        pool.close().await;
        db.drop().await;
        Ok(())
    }
}

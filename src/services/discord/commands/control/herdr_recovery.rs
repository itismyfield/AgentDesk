//! A replaced-root clear discards waiting input independently of execution retirement.
use std::collections::BTreeSet;
use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, MessageId};
use tokio::sync::OwnedMutexGuard;

use super::super::super::{SharedData, inflight};
use super::clear_audit::ClearAudit;
use super::clear_report::ExecutionCleanup;
use super::{ClearReport, native};
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    self, HostedLookup, HostedLookupKey, HostedRecord, HostedState,
};
use crate::services::discord::herdr_terminate::root_replaced::{self, Recovery};
use crate::services::discord::session_transition::SessionTransitionLease;
use crate::services::provider::ProviderKind;

pub(super) async fn clear(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    guard: &mut Option<OwnedMutexGuard<()>>,
    report: &mut ClearReport,
    audit: Option<&mut ClearAudit<'_>>,
) -> bool {
    // A thread's execution runs on its parent's endpoint.
    use crate::services::session_host::thread_host::{PolicyHost, parent_policy};
    let PolicyHost::Herdr { via_parent, .. } = parent_policy(channel.get()) else {
        return false;
    };
    let Some(pool) = shared.pg_pool.as_ref() else {
        return false;
    };
    let key = channel.get().to_string();
    let lookup = hosted_execution::load_hosted_execution_pg(
        pool,
        HostedLookupKey::Canonical {
            provider: provider.as_str(),
            identity: CanonicalSessionIdentity {
                kind: SessionIdentityKind::DiscordChannel,
                discord_token_hash: &shared.token_hash,
                channel_id: &key,
            },
        },
    )
    .await;
    let row = match lookup {
        HostedLookup::Found(row) if matches!(&row.record, HostedRecord::Known(_)) => row,
        _ => return false,
    };
    let HostedRecord::Known(record) = &row.record else {
        unreachable!()
    };
    if record.state == HostedState::Pending {
        return false;
    }
    let logical = record.owner.logical_key.clone();
    let candidate = if record.state == HostedState::Retired {
        None
    } else {
        let prepared = crate::services::discord::recovery_engine::herdr_reader::prepare_root_replaced_candidate(&row);
        let observed = match prepared {
            Ok(probe) => tokio::task::spawn_blocking(move || probe.observe()).await,
            Err(_) => return false,
        };
        match observed {
            Ok(Ok(Some(candidate))) => Some(candidate),
            _ => return false,
        }
    };
    if let Some(audit) = audit {
        audit
            .checkpoint_hosted(row.session_id(), row.session_key())
            .await;
    }
    if let Some(candidate) = candidate.as_ref() {
        root_replaced::remember_candidate(candidate);
    }
    let previous = super::super::super::previous_provider_session::for_hosted_execution(
        pool, provider, channel, &row,
    )
    .await;
    let (original, excluded) = original_execution(shared, provider, channel).await;
    let reason = original.err();
    discard_waiting(shared, provider, channel, Some(&logical), &excluded, report).await;
    if via_parent.is_some() && record.state == HostedState::Retired {
        use super::clear_teardown::{HerdrEnd, end_herdr};
        if reason.is_some() || guard.is_none() {
            report.end_unconfirmed = true;
        } else if end_herdr(
            shared,
            provider,
            (channel.get(), row.session_key()),
            guard,
            report,
            Some(&row),
        )
        .await
            == HerdrEnd::Ended
        {
            commit_conversation_reset(shared, channel, previous, report).await;
        }
        return true;
    }
    let lease = guard
        .as_ref()
        .and_then(|guard| SessionTransitionLease::borrow(shared.as_ref(), channel, guard).ok());
    let result = if let Some(reason) = reason {
        Recovery::Held(reason)
    } else if let Some(lease) = lease.as_ref() {
        match candidate {
            Some(candidate) => root_replaced::recover(shared, pool, &candidate, Some(lease)).await,
            None => root_replaced::recover_retired(shared, pool, &row, Some(lease)).await,
        }
    } else {
        Recovery::Held("transition busy".into())
    };
    if result == Recovery::Retired {
        // A successor must not inherit a predecessor clear's selector or memory writes.
        let mut expected = record.clone();
        expected.state = HostedState::Retired;
        let retired = hosted_execution::load_hosted_execution_pg(
            pool,
            HostedLookupKey::Canonical {
                provider: provider.as_str(),
                identity: CanonicalSessionIdentity {
                    kind: SessionIdentityKind::DiscordChannel,
                    discord_token_hash: &shared.token_hash,
                    channel_id: &key,
                },
            },
        )
        .await;
        let same = match retired {
            HostedLookup::Found(ref retired)
                if retired.session_id() == row.session_id()
                    && matches!(&retired.record, HostedRecord::Known(current) if current == &expected) =>
            {
                root_replaced::current(pool, retired).await.is_ok()
            }
            _ => false,
        };
        if same {
            if let Err(error) = super::clear_teardown::close_agy_journal(
                shared,
                provider,
                channel.get(),
                Some(&expected.execution_nonce),
            )
            .await
            {
                report.fail("agy_delivery_clear", &error);
            }
            super::clear_teardown::record_herdr_clear(channel.get(), &expected);
            // `current` already proved the exact key names this row; the keyed clear skips it.
            let cleared = hosted_execution::http_force::clear_retired_selector_pg(
                pool,
                row.session_id(),
                record,
            )
            .await;
            if super::clear_teardown::note_retired_selector(cleared, report) {
                commit_conversation_reset(shared, channel, previous, report).await;
            }
        } else {
            report.execution = Some(ExecutionCleanup::Pending(
                "execution changed after cleanup".into(),
            ));
            return true;
        }
    } else {
        // Recovery may have retired this execution without finishing cleanup; never fence a successor.
        let current = hosted_execution::load_hosted_execution_pg(
            pool,
            HostedLookupKey::Canonical {
                provider: provider.as_str(),
                identity: CanonicalSessionIdentity {
                    kind: SessionIdentityKind::DiscordChannel,
                    discord_token_hash: &shared.token_hash,
                    channel_id: &key,
                },
            },
        )
        .await;
        let exact = match current {
            HostedLookup::Found(current) if current.session_id() == row.session_id() => {
                match current.record {
                    HostedRecord::Known(current)
                        if current.execution_nonce == record.execution_nonce
                            && current.owner == record.owner =>
                    {
                        Some(current)
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        let fenced = match exact {
            Some(current) => {
                crate::db::dispatched_sessions::provider_resume_fence::set_for_execution_pg(
                    pool,
                    row.session_id(),
                    &current,
                )
                .await
            }
            None => Ok(false),
        };
        match fenced {
            Ok(true) => {
                report.conversation_reset = true;
                commit_conversation_reset(shared, channel, previous, report).await;
            }
            Ok(false) => report.fail("provider_resume_fence", "clear execution row moved on"),
            Err(error) => report.fail("provider_resume_fence", &error),
        }
    }
    report.execution = Some(match result {
        Recovery::Held(e) => ExecutionCleanup::Held(e),
        Recovery::RetiredCleanupPending(e) => ExecutionCleanup::Pending(e),
        Recovery::Retired => ExecutionCleanup::Retired,
    });
    true
}

async fn commit_conversation_reset(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    previous: Result<Option<crate::db::session_transcripts::PreviousProviderSession>, String>,
    report: &mut ClearReport,
) {
    super::clear_teardown::write_boundary(shared, channel, previous, report).await;
    native::clear_session_memory(shared, channel).await;
    native::clear_process_reset_pending(shared, channel).await;
}

async fn original_execution(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> (Result<(), String>, BTreeSet<MessageId>) {
    let mut excluded = BTreeSet::new();
    let mut reason = None;
    if let Some(mailbox) = shared.mailbox_peek(channel) {
        match mailbox.try_snapshot().await {
            Ok(s) => {
                excluded.extend(s.active_user_message_id);
                excluded.extend(s.active_absorbed_source_ids.iter().copied());
                if s.cancel_token.is_some()
                    || s.active_user_message_id.is_some()
                    || s.active_turn_nonce.is_some()
                    || s.active_request_owner.is_some()
                    || !s.active_absorbed_source_ids.is_empty()
                {
                    reason = Some("original actor is active".into());
                }
            }
            Err(_) => reason = Some("original mailbox unreadable".into()),
        }
    }
    match inflight::legacy_channel_state_result(provider, channel.get()) {
        Ok(Some(row)) => {
            if row.user_msg_id != 0 {
                excluded.insert(MessageId::new(row.user_msg_id));
            }
            reason = Some("original inflight execution exists".into());
        }
        Err(e) => reason = Some(format!("original inflight unreadable: {e}")),
        Ok(None) => {}
    }
    (reason.map_or(Ok(()), Err), excluded)
}

async fn discard_waiting(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    logical: Option<&str>,
    excluded: &BTreeSet<MessageId>,
    report: &mut ClearReport,
) {
    use crate::services::turn_orchestrator::QueuePersistenceContext;
    let persistence = QueuePersistenceContext::new(provider, &shared.token_hash, None);
    let mailbox = shared.mailbox(channel);
    let discarded = mailbox.discard_waiting_or_refused(persistence).await;
    crate::services::discord::receipt_settle::settle_v2_drops(
        shared.pg_pool.as_ref(),
        &mailbox,
        provider.as_str(),
        channel,
    )
    .await;
    match discarded {
        Ok(mut cleared) => {
            super::super::super::queue_io::clear_discarded_early(
                shared,
                channel,
                &cleared.discarded_message_ids,
            )
            .await;
            let mut excluded = excluded.clone();
            excluded.extend(cleared.persistence.not_waiting.iter().copied());
            let readable = match inflight::legacy_channel_state_result(provider, channel.get()) {
                Ok(Some(row)) => {
                    if row.user_msg_id == 0 {
                        false
                    } else {
                        excluded.insert(MessageId::new(row.user_msg_id));
                        true
                    }
                }
                Ok(None) => true,
                Err(_) => false,
            };
            if !readable {
                cleared.persistence.count_unknown = true;
                report.fail(
                    "legacy_pending_discard",
                    "original inflight identity unavailable",
                );
            }
            if logical.is_none() {
                cleared.persistence.count_unknown = true;
                report.fail(
                    "legacy_pending_identity",
                    "original logical target unavailable",
                );
            }
            if let Some(logical) = logical.filter(|_| readable) {
                match super::super::super::tui_direct_pending_start::discard_legacy_waiting(
                    provider.as_str(),
                    channel.get(),
                    logical,
                    &excluded,
                ) {
                    Ok(ids) => cleared.discarded_message_ids.extend(ids),
                    Err(error) => {
                        cleared.persistence.count_unknown = true;
                        report.fail("legacy_pending_discard", &error);
                    }
                }
            }
            super::super::super::catch_up::retry_state::discard_cleared_backlog(
                shared,
                provider,
                channel,
                cleared.discarded_message_ids.iter().map(|id| id.get()),
            );
            report.absorb(&cleared);
            if !cleared.persistence.failed.is_empty() {
                report.discarded = None;
            }
            report
                .settle_consents(shared, provider, channel, &cleared)
                .await;
            tracing::info!(channel_id = channel.get(), discarded_ids = ?cleared.discarded_message_ids, failed = ?report.failed, "herdr_clear_waiting_discard");
        }
        Err(_) => {
            report.discarded = None;
            report.fail("mailbox_discard", "mailbox unavailable");
        }
    }
    let mut core = shared.core.lock().await;
    if let Some(session) = core.sessions.get_mut(&channel) {
        session.history.clear();
        session.pending_uploads.clear();
    }
    shared.dispatch.role_overrides.remove(&channel);
}

#[cfg(all(test, unix))]
#[path = "herdr_recovery_tests.rs"]
mod tests;

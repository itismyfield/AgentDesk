use poise::serenity_prelude::{ChannelId, MessageId};
use std::path::Path;

struct RuntimeRootEnvGuard {
    previous: Option<std::ffi::OsString>,
}

impl RuntimeRootEnvGuard {
    fn new(path: &Path) -> Self {
        let previous = std::env::var_os("AGENTDESK_ROOT_DIR");
        unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", path) };
        Self { previous }
    }
}

impl Drop for RuntimeRootEnvGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
            None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
        }
    }
}

// #5071 T1 S2 §7 T8. Runtime semantic assertions on the edit branch's transport
// receipt recovery: the out-param is read back after driving the real async
// function, so a mutation that keeps compiling but stops recovering (or starts
// fabricating) the receipt fails here.
mod sink_direct_edit_receipt_tests {
    use super::*;

    const REQUESTED: u64 = 5_071_101;
    const RETURNED: u64 = 5_071_102;
    const PLACEHOLDER: u64 = 5_071_103;
    const EDITED: u64 = 5_071_104;
    const FALLBACK: u64 = 5_071_105;

    fn test_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
    }

    /// T8a: a successful chunk-0 PATCH hands back Discord's own identity for the
    /// message the completion-footer anchor names (D4.3, `EditedOriginal` row).
    #[test]
    fn t8_edited_original_recovers_the_real_edit_receipt() {
        let tempdir = tempfile::tempdir().expect("temp runtime root");
        let _env = crate::config::set_agentdesk_root_for_test(tempdir.path());
        test_runtime().block_on(async {
            let channel = ChannelId::new(REQUESTED);
            let _hook = crate::services::discord::formatting::chunk_transport_test_hook::install(
                Box::new(move |seen_channel, _message_id, _content| {
                    (seen_channel == channel)
                        .then_some(Ok((ChannelId::new(RETURNED), MessageId::new(EDITED))))
                }),
            );
            let http = poise::serenity_prelude::Http::new("test-token");
            let shared = crate::services::discord::make_shared_data_for_tests();
            let mut anchor_receipt = None;

            let outcome = super::super::replace_long_message_raw_deferred_returning_receipt(
                &http,
                channel,
                MessageId::new(PLACEHOLDER),
                "short single-chunk answer",
                &shared,
                &mut None,
                &mut anchor_receipt,
            )
            .await
            .expect("edit path succeeds");

            assert_eq!(
                outcome,
                super::super::DeferredReplaceLongMessageOutcome::Edited(
                    super::super::ReplaceLongMessageOutcome::EditedOriginal
                )
            );
            let receipt = anchor_receipt.expect("EditedOriginal must recover its transport receipt");
            assert_eq!(
                receipt.message_id,
                EDITED.to_string(),
                "the receipt must name the edited message, not the placeholder id"
            );
            assert_eq!(receipt.requested_channel_id, REQUESTED.to_string());
            assert_eq!(
                receipt.returned_channel_id,
                RETURNED.to_string(),
                "the returned channel must come from Discord's answer, not be synthesised from the request"
            );
            assert_ne!(
                receipt.requested_channel_id, receipt.returned_channel_id,
                "synthesising both fields would make the journal's channel_mismatch branch unreachable"
            );
        });
    }

    /// T8c: the fallback send after an edit failure is a real POST, and its
    /// receipt must be the one journalled (D4.3,
    /// `SentFallbackAfterEditFailure` row) — the same message
    /// `replacement_anchor` names.
    #[test]
    fn t8_fallback_after_edit_failure_recovers_the_send_receipt() {
        let tempdir = tempfile::tempdir().expect("temp runtime root");
        let _env = crate::config::set_agentdesk_root_for_test(tempdir.path());
        test_runtime().block_on(async {
            let channel = ChannelId::new(REQUESTED);
            let _edit_hook =
                crate::services::discord::formatting::chunk_transport_test_hook::install(Box::new(
                    move |seen_channel, _message_id, _content| {
                        (seen_channel == channel).then_some(Err("edit rejected".to_string()))
                    },
                ));
            let _send_hook =
                crate::services::discord::formatting::rollback_transport_test_hook::install(
                Box::new(move |seen_channel, _content, _reference, _nonce, _enforce| {
                    (seen_channel == channel)
                        .then_some(Ok((ChannelId::new(RETURNED), MessageId::new(FALLBACK))))
                }),
                Box::new(|_, _| Some(Ok(()))),
            );
            let http = poise::serenity_prelude::Http::new("test-token");
            let shared = crate::services::discord::make_shared_data_for_tests();
            let mut anchor_receipt = None;

            let outcome = super::super::replace_long_message_raw_with_outcome_returning_receipt(
                &http,
                channel,
                MessageId::new(PLACEHOLDER),
                "short single-chunk answer",
                &shared,
                &mut None,
                &mut anchor_receipt,
            )
            .await
            .expect("fallback send succeeds");

            let super::super::ReplaceLongMessageOutcome::SentFallbackAfterEditFailure {
                replacement_anchor,
                ..
            } = outcome
            else {
                panic!("a rejected edit with a successful fallback send is SentFallbackAfterEditFailure");
            };
            assert_eq!(replacement_anchor, Some(MessageId::new(FALLBACK)));
            let receipt = anchor_receipt.expect("the fallback POST must produce a receipt");
            assert_eq!(
                receipt.message_id,
                FALLBACK.to_string(),
                "the journalled receipt must name the same message as replacement_anchor"
            );
            assert_eq!(receipt.returned_channel_id, RETURNED.to_string());
        });
    }
}

#[test]
fn required_reference_failure_never_retries_as_plain_message() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let tempdir = tempfile::tempdir().expect("temp runtime root");
    let _env = RuntimeRootEnvGuard::new(tempdir.path());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    runtime.block_on(async {
        let channel = ChannelId::new(4_055_771);
        let card = MessageId::new(4_055_772);
        let attempts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = attempts.clone();
        let _hook = super::rollback_transport_test_hook::install(
            Box::new(
                move |seen_channel, _content, reference, _nonce, _enforce_nonce| {
                    if seen_channel != channel {
                        return None;
                    }
                    seen.lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .push(reference);
                    Some(Err("referenced send rejected".to_string()))
                },
            ),
            Box::new(|_, _| Some(Ok(()))),
        );
        let http = poise::serenity_prelude::Http::new("test-token");
        let shared = crate::services::discord::make_shared_data_for_tests();
        super::long_send_rollback::send_long_message_raw_with_required_reference_rollback(
            &http,
            channel,
            card,
            "task answer",
            &shared,
            (channel, card),
            &"a".repeat(64),
        )
        .await
        .expect_err("a rejected required reference must fail delivery");
        assert_eq!(
            *attempts.lock().unwrap_or_else(|error| error.into_inner()),
            vec![Some((channel, card))],
            "the sender must not make a second unreferenced POST"
        );
    });
}

// #3805 P1: a multi-chunk answer must re-anchor the completion footer onto the
// TAIL continuation chunk (highest snowflake, #3717 latest-wins) carrying the
// tail chunk's OWN text — NOT chunk 0, and NOT the full body (which would
// clobber the tail chunk once the footer edit rewrites it, §4 regression).
#[test]
fn completion_footer_anchor_reanchors_to_last_chunk_with_tail_text() {
    let chunk0 = MessageId::new(1000);
    let full_body = "chunk-0 body ... continuation tail body";
    let tail = super::ReplaceLastChunkAnchor {
        msg_id: 2000,
        text: "continuation tail body".to_string(),
    };

    let (target_id, target_text) =
        super::watcher_completion_footer_anchor(Some(&tail), chunk0, full_body);

    // Re-anchored to the tail chunk id (2000 > 1000: never re-anchors DOWN).
    assert_eq!(target_id, MessageId::new(2000));
    assert!(target_id > chunk0, "must re-anchor to the higher snowflake");
    // Registered text is the tail chunk's OWN text, never the full body.
    assert_eq!(target_text, "continuation tail body");
    assert_ne!(target_text, full_body);
}

#[test]
fn continuation_rollback_carries_failed_cleanup_ids() {
    let _guard = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let tempdir = tempfile::tempdir().expect("temp runtime root");
    let _env = RuntimeRootEnvGuard::new(tempdir.path());
    let key = super::replace_continuation_rollback_key(ChannelId::new(7), MessageId::new(11));

    super::clear_replace_continuation_rollback(&key).expect("clear rollback");
    assert_eq!(
        super::claim_replace_continuation_rollback(&key),
        super::ReplaceContinuationRollbackClaim::None
    );

    super::record_replace_continuation_rollback(&key, vec![101, 202]).expect("record rollback");
    assert_eq!(
        super::claim_replace_continuation_rollback(&key),
        super::ReplaceContinuationRollbackClaim::Owner(vec![101, 202])
    );
    assert_eq!(
        super::claim_replace_continuation_rollback(&key),
        super::ReplaceContinuationRollbackClaim::InProgress(vec![101, 202])
    );

    super::record_replace_continuation_rollback(&key, Vec::new()).expect("clear by record");
    assert_eq!(
        super::claim_replace_continuation_rollback(&key),
        super::ReplaceContinuationRollbackClaim::None
    );
}

#[test]
fn continuation_rollback_clear_remove_failure_writes_cleared_marker_4154() {
    let _guard = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let tempdir = tempfile::tempdir().expect("temp runtime root");
    let _env = RuntimeRootEnvGuard::new(tempdir.path());
    for (anchor, explicit_clear) in [(41, true), (42, false)] {
        let key =
            super::replace_continuation_rollback_key(ChannelId::new(35), MessageId::new(anchor));
        super::clear_replace_continuation_rollback(&key).expect("clear rollback");
        super::record_replace_continuation_rollback(&key, vec![721, 722]).expect("record rollback");
        let rollback_path = super::replace_continuation_rollback_path(&key).expect("rollback path");
        let sidecar = || {
            serde_json::from_slice::<serde_json::Value>(
                &std::fs::read(&rollback_path).expect("sidecar"),
            )
            .expect("valid rollback JSON")
        };
        assert_eq!(sidecar()["message_ids"], serde_json::json!([721, 722]));

        super::force_next_replace_continuation_rollback_remove_failure(&key);
        if explicit_clear {
            super::clear_replace_continuation_rollback(&key)
        } else {
            super::record_replace_continuation_rollback(&key, Vec::new())
        }
        .expect("clear should write a cleared marker after remove failure");
        assert_eq!(sidecar()["message_ids"], serde_json::json!([]));
        assert_eq!(
            super::claim_replace_continuation_rollback(&key),
            super::ReplaceContinuationRollbackClaim::None
        );
        assert!(
            rollback_path.exists(),
            "memory claim must leave the marker on disk"
        );

        assert!(
            super::REPLACE_CONTINUATION_ROLLBACKS
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&key)
                .is_some()
        );
        assert_eq!(
            super::claim_replace_continuation_rollback(&key),
            super::ReplaceContinuationRollbackClaim::None
        );
        assert!(
            !rollback_path.exists(),
            "claiming a cleared marker should best-effort remove it"
        );
    }
}

#[test]
fn continuation_rollback_non_utf8_sidecar_warns_open_and_removes_4154() {
    let _guard = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let tempdir = tempfile::tempdir().expect("temp runtime root");
    let _env = RuntimeRootEnvGuard::new(tempdir.path());
    let key = super::replace_continuation_rollback_key(ChannelId::new(40), MessageId::new(46));
    let rollback_path = super::replace_continuation_rollback_path(&key).expect("rollback path");
    std::fs::create_dir_all(rollback_path.parent().expect("rollback parent"))
        .expect("create rollback parent");
    std::fs::write(&rollback_path, [0xff, 0xfe, 0xfd]).expect("write non-UTF8 sidecar");

    assert_eq!(
        super::claim_replace_continuation_rollback(&key),
        super::ReplaceContinuationRollbackClaim::None
    );
    assert!(
        !rollback_path.exists(),
        "non-UTF8 rollback sidecar should be removed after fail-open"
    );
}

#[test]
fn continuation_rollback_survives_memory_loss_until_cleared() {
    let _guard = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let tempdir = tempfile::tempdir().expect("temp runtime root");
    let _env = RuntimeRootEnvGuard::new(tempdir.path());
    let key = super::replace_continuation_rollback_key(ChannelId::new(17), MessageId::new(23));

    super::clear_replace_continuation_rollback(&key).expect("clear rollback");
    super::record_replace_continuation_rollback(&key, vec![301, 302]).expect("record rollback");
    let rollback_path = super::replace_continuation_rollback_path(&key).expect("rollback path");
    assert!(rollback_path.exists(), "rollback sidecar must be persisted");

    super::REPLACE_CONTINUATION_ROLLBACKS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&key);
    assert_eq!(
        super::claim_replace_continuation_rollback(&key),
        super::ReplaceContinuationRollbackClaim::Owner(vec![301, 302])
    );
    assert_eq!(
        super::claim_replace_continuation_rollback(&key),
        super::ReplaceContinuationRollbackClaim::InProgress(vec![301, 302])
    );

    super::clear_replace_continuation_rollback(&key).expect("clear rollback");
    super::REPLACE_CONTINUATION_ROLLBACKS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&key);
    assert_eq!(
        super::claim_replace_continuation_rollback(&key),
        super::ReplaceContinuationRollbackClaim::None
    );
    assert!(
        !rollback_path.exists(),
        "clearing rollback must remove persisted sidecar"
    );
}

#[test]
fn task_response_rollback_journal_is_turn_scoped_across_restart() {
    let _guard = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let tempdir = tempfile::tempdir().expect("temp runtime root");
    let _env = RuntimeRootEnvGuard::new(tempdir.path());
    let channel = ChannelId::new(47);
    let card = MessageId::new(53);
    let turn_one = "1".repeat(64);
    let turn_two = "2".repeat(64);
    let key_one = super::task_response_continuation_rollback_key(channel, card, &turn_one);
    let key_two = super::task_response_continuation_rollback_key(channel, card, &turn_two);

    super::record_replace_continuation_rollback(&key_one, vec![901, 902])
        .expect("persist turn-one rollback debt");
    super::REPLACE_CONTINUATION_ROLLBACKS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();

    assert_eq!(
        super::claim_replace_continuation_rollback(&key_two),
        super::ReplaceContinuationRollbackClaim::None,
        "a new response turn on the same card must not claim stale turn-one debt"
    );
    assert_eq!(
        super::claim_replace_continuation_rollback(&key_one),
        super::ReplaceContinuationRollbackClaim::Owner(vec![901, 902]),
        "the original turn must retain its own restart-recoverable rollback debt"
    );
    super::clear_replace_continuation_rollback(&key_one).expect("clear turn-one debt");
}

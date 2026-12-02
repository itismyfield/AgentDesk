use super::authority::{
    VisibleMutationAuthority, reconcile_tool_arm_locals_after_guarded_save,
    stream_tool_outcome_after_restart_authority, terminal_tool_result_transition_permission,
};
use super::*;
use crate::services::discord::turn_bridge::stream_tick::guarded_persist::visible_mutation_authority_after_guarded_save;

fn bridge_state(channel_id: u64) -> InflightTurnState {
    InflightTurnState::new(
        ProviderKind::Codex,
        channel_id,
        Some("adk-4259-r8".to_string()),
        343_742_347_365_974_026,
        77_010,
        18,
        "queued restart".to_string(),
        Some("session".to_string()),
        Some("AgentDesk-codex-r8-restart".to_string()),
        Some("/tmp/AgentDesk-codex-r8-restart.jsonl".to_string()),
        None,
        512,
    )
}

/// The tool arms consume `current_msg_id` and `full_response` as loop locals and
/// write both back — `edit_bound_current_message` puts the anchor back into
/// `inflight_state`, and the ToolUse arm assigns `inflight_state.full_response`.
/// When a guarded save reports `Saved` after resolving against a durable row the
/// loop never staged, those locals are stale, and writing them back makes the
/// NEXT merge flush push a rewound epoch and body onto the durable row.
/// `stream_tick` avoids this with `reconcile_tick_runtime_from_inflight!`; these
/// arms had no equivalent until this reconcile was added.
#[test]
fn tool_arm_locals_follow_the_durable_row_after_a_guarded_save() {
    let mut durable = bridge_state(42_593_122);
    durable.current_msg_id = 1_534_511_625_615_311_000;
    durable.current_msg_len = 21;
    durable.full_response = "base plus shared plus watcher tail".to_string();
    durable.response_sent_offset = durable.full_response.len();
    durable.any_tool_used = true;
    durable.has_post_tool_text = true;

    // What the loop still holds: the epoch and body it staged before the save.
    let stale_anchor = MessageId::new(1_534_511_598_012_600_371);
    let mut current_msg_id = stale_anchor;
    let mut full_response = "base plus shared".to_string();
    let mut expected_current_message = (1_534_511_598_012_600_371_u64, 21_usize);
    let stale_offset = "base plus shared".len();
    let mut response_sent_offset = stale_offset;
    let mut bridge_confirmed_response_sent_offset = stale_offset;
    let mut any_tool_used = false;
    let mut has_post_tool_text = false;

    reconcile_tool_arm_locals_after_guarded_save(
        &durable,
        &mut expected_current_message,
        &mut current_msg_id,
        &mut full_response,
        &mut response_sent_offset,
        &mut bridge_confirmed_response_sent_offset,
        &mut any_tool_used,
        &mut has_post_tool_text,
    );

    assert_eq!(
        expected_current_message,
        (durable.current_msg_id, durable.current_msg_len),
        "the fence baseline must follow the durable epoch",
    );
    assert_ne!(
        current_msg_id, stale_anchor,
        "the arm must not keep editing the pre-save anchor",
    );
    assert_eq!(
        crate::services::discord::turn_bridge::current_message_anchor::durable_current_msg_id_from_detached(
            current_msg_id,
        ),
        durable.current_msg_id,
        "the arm's anchor must resolve to the durable current message",
    );
    assert_eq!(
        full_response, durable.full_response,
        "the arm must not write a rewound body back into inflight_state",
    );
    // `response_sent_offset` is one stream-loop local shared with `stream_tick`,
    // which stages it back on the next tick. Leaving it behind lets
    // `merge_stream_response_progress`'s `durable == before => return local` arm
    // rewind the durable offset and resend already-delivered text.
    assert_ne!(
        response_sent_offset, stale_offset,
        "the arm must not keep the pre-save delivery watermark",
    );
    assert_eq!(
        response_sent_offset, durable.response_sent_offset,
        "the delivery watermark must follow the durable row",
    );
    assert_eq!(
        bridge_confirmed_response_sent_offset,
        crate::services::discord::turn_bridge::retry_state::bridge_confirmed_response_sent_offset_seed(
            durable.effective_relay_owner_kind(),
            durable.response_sent_offset,
        ),
        "the bridge-confirmed watermark must be re-seeded exactly as stream_tick re-seeds it",
    );
    assert!(
        any_tool_used && has_post_tool_text,
        "the two behaviour flags must follow the durable row too, or the next \
         tick stages the pre-save value and rewinds it",
    );
}

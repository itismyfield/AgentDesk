use crate::services::discord::catch_up::classification_order_tests::i7441_tests::assert_aged_delivery_settled;
use crate::services::discord::outbound::completed_turn_ledger;
use crate::services::discord::make_shared_data_for_tests;
use crate::services::discord::turn_bridge::terminal_outcome_delivery::delivery_epilogue_test_support::{
    DRIVER_CHANNEL_ID, DRIVER_TIMEOUT, DRIVER_USER_MSG_ID, DriverGateway, ReplaceBehaviour,
    TerminalDeliveryDriver,
};
use crate::services::discord::turn_bridge::terminal_outcome_delivery::run_terminal_outcome_delivery;
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::{ChannelId, MessageId};
use std::sync::{Arc, atomic::Ordering};

#[tokio::test]
async fn i7441_no_range_completion_uses_captured_input_when_current_row_changes() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let driver =
        TerminalDeliveryDriver::new_on(make_shared_data_for_tests, ReplaceBehaviour::Edited, 2);
    let (ctx, state) = driver.parts();
    let mut running = Box::pin(run_terminal_outcome_delivery(ctx, state));
    let mut entered = false;
    for _ in 0..64 {
        assert!(
            futures::poll!(running.as_mut()).is_pending(),
            "publish must suspend before completion"
        );
        if !driver.publish_entries().is_empty() {
            entered = true;
            break;
        }
    }
    assert!(
        entered,
        "actual replace must be entered before the row changes"
    );
    let mut newer = driver.inflight.clone();
    newer.user_msg_id = DRIVER_USER_MSG_ID + 10;
    newer.turn_nonce = Some("newer-input-episode".into());
    crate::services::discord::inflight::save_inflight_state(&newer).unwrap();
    let output = running.await;
    assert!(output.terminal_delivery_committed);
    let settled =
        completed_turn_ledger::settled_user_msg_ids(&ProviderKind::Claude, DRIVER_CHANNEL_ID);
    assert!(settled.contains(&DRIVER_USER_MSG_ID));
    assert!(
        !settled.contains(&newer.user_msg_id),
        "current row is not proof of the captured answer's input"
    );
}

fn use_headless_gateway(driver: &mut TerminalDeliveryDriver) {
    driver.gateway = Arc::new(DriverGateway {
        #[cfg(unix)]
        published_census: driver.published_census.clone(),
        chain_locally: true,
        direct: false,
        marker: driver.marker.clone(),
        observations: driver.observations.clone(),
        completed_publications: driver.completed_publications.clone(),
        published_bodies: driver.published_bodies.clone(),
        replace: ReplaceBehaviour::Edited,
        yields_per_call: 0,
        check: driver.body_check.clone(),
    });
}

#[tokio::test]
async fn i7441_no_range_actual_response_is_settled_by_next_sweep() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    for replace in [
        ReplaceBehaviour::Edited,
        ReplaceBehaviour::FallbackAfterEditFailure,
        ReplaceBehaviour::Failed,
    ] {
        let mut driver = TerminalDeliveryDriver::new_on(make_shared_data_for_tests, replace, 0);
        driver.inflight.turn_nonce = Some("no-range-captured-episode".into());
        crate::services::discord::inflight::save_inflight_state(&driver.inflight).unwrap();
        completed_turn_ledger::record_merged_alias(
            &ProviderKind::Claude,
            DRIVER_CHANNEL_ID,
            DRIVER_USER_MSG_ID,
            "no-range-captured-episode",
            &[DRIVER_USER_MSG_ID - 1],
        );
        let (ctx, state) = driver.parts();
        let output = run_terminal_outcome_delivery(ctx, state).await;
        if replace != ReplaceBehaviour::Failed {
            assert_eq!(
                output.terminal_delivery_committed,
                replace == ReplaceBehaviour::Edited
            );
            assert_aged_delivery_settled(
                driver._temp.path(),
                &driver.shared,
                &ProviderKind::Claude,
                ChannelId::new(DRIVER_CHANNEL_ID),
                MessageId::new(DRIVER_USER_MSG_ID),
            )
            .await;
            assert!(
                completed_turn_ledger::settled_user_msg_ids(
                    &ProviderKind::Claude,
                    DRIVER_CHANNEL_ID
                )
                .contains(&(DRIVER_USER_MSG_ID - 1))
            );
        } else {
            assert!(!output.terminal_delivery_committed);
            assert!(
                completed_turn_ledger::settled_user_msg_ids(
                    &ProviderKind::Claude,
                    DRIVER_CHANNEL_ID
                )
                .is_empty()
            );
        }
    }
}

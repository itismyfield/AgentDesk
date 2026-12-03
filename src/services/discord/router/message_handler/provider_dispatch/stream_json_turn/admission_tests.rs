use super::*;
use crate::services::discord::inflight::InflightTurnState;

const DESTINATION: u64 = 41;
const PARENT: u64 = 42;
const MESSAGE: u64 = 43;

fn inflight(cancel: &CancelToken) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Antigravity,
        DESTINATION,
        None,
        7,
        MESSAGE,
        0,
        "hello".into(),
        None,
        None,
        None,
        None,
        0,
    );
    state.logical_channel_id = Some(PARENT);
    state.turn_nonce = cancel.turn_nonce().map(str::to_owned);
    state.session_key = Some("discord:41".into());
    state
}

#[test]
fn only_the_exact_saved_discord_mailbox_claim_can_supply_the_input() {
    let cancel = CancelToken::new();
    let state = inflight(&cancel);
    let source = Some(MessageId::new(MESSAGE));
    assert!(
        AgyForeground::from_claim(source, TurnKind::Foreground, true, &state, &cancel, true)
            .is_some()
    );
    assert!(
        AgyForeground::from_claim(None, TurnKind::Foreground, true, &state, &cancel, true)
            .is_none()
    );
    assert!(
        AgyForeground::from_claim(
            source,
            TurnKind::BackgroundTrigger,
            true,
            &state,
            &cancel,
            true
        )
        .is_none()
    );
    assert!(
        AgyForeground::from_claim(source, TurnKind::Foreground, false, &state, &cancel, true)
            .is_none()
    );
    assert!(
        AgyForeground::from_claim(
            source,
            TurnKind::Foreground,
            true,
            &state,
            &CancelToken::new(),
            true,
        )
        .is_none()
    );
}


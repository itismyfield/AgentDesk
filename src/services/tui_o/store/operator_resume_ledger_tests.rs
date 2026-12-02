use super::*;
use crate::services::tui_o::shadow::{ShadowProvider, UnitKind};

fn key() -> UnitKey {
    UnitKey {
        channel_id: 7,
        provider: ShadowProvider::Claude,
        native_key: "original".into(),
        kind: UnitKind::Body,
    }
}

fn prepared(serial: u64) -> LedgerEntry {
    LedgerEntry::Prepared {
        reply_to: None,
        notice_origin: None,
        local_retry: None,
        serial,
        unit_key: key(),
        piece_index: 0,
        payload: "original".into(),
        anchor_id: 100,
        epoch: 1,
    }
}

fn approval(serial: u64) -> LedgerEntry {
    LedgerEntry::OperatorResume {
        rejected_serial: serial,
        approval_id: uuid::Uuid::new_v4(),
        operator: "operator".into(),
        reason: "restored".into(),
        at: Utc::now(),
    }
}

fn rejected() -> LedgerState {
    let mut state = LedgerState {
        anchor: 100,
        ..LedgerState::default()
    };
    state.apply(Utc::now(), prepared(0));
    state.apply(
        Utc::now(),
        LedgerEntry::Rejected {
            serial: 0,
            status: 403,
        },
    );
    state
}

#[test]
fn operator_resume_invalid_and_duplicate_records_neither_grant_nor_violate() {
    for serial in [0, 9] {
        let mut state = rejected();
        if serial == 0 {
            state.apply(Utc::now(), LedgerEntry::NotFound { serial: 0 });
        }
        let before = state.clone();
        state.apply(Utc::now(), approval(serial));
        assert_eq!(state, before);
    }
    let mut state = rejected();
    state.apply(Utc::now(), approval(0));
    let before = state.clone();
    state.apply(Utc::now(), approval(0));
    assert_eq!(state, before);
}

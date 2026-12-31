pub use crate::services::tui_input::input_key::is_synthetic_headless_message_id_raw;

pub const INTERNAL_MESSAGE_ID_START: u64 = 9_000_000_000_000_000_000;

pub fn is_internal_message_id(msg_id: crate::domain::ids::MessageId) -> bool {
    msg_id.get() >= INTERNAL_MESSAGE_ID_START
}

#[cfg(test)]
#[path = "synthetic_id/tests"]
mod tests {
    use super::*;

    #[test]
    fn predicate_preserves_floor_boundary() {
        assert!(!is_synthetic_headless_message_id_raw(
            crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE - 1
        ));
        assert!(is_synthetic_headless_message_id_raw(
            crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE
        ));
        assert!(is_synthetic_headless_message_id_raw(u64::MAX));
    }
}

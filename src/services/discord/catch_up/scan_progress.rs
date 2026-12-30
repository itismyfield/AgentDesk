#[cfg(any(test, feature = "test-support"))]
pub(super) use super::super::shared_state::catch_up_retry::scan::clear_channel_discarding_catch_up_backlog;
pub(super) use super::super::shared_state::catch_up_retry::scan::{
    Origin, advance, has_local_file, read, read_with_origin, remove_deleted_channel,
};

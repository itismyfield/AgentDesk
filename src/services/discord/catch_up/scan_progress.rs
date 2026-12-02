//! Discord catch-up uses the same progress store as durable queue clear.

pub(super) use super::super::runtime_store::catch_up_progress::{
    Origin, advance, has_file, read, remove,
};

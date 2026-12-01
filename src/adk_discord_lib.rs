//! Discord delivery and session relay crate.
#![recursion_limit = "256"]
#![deny(clippy::drop_non_drop)]
#![deny(clippy::await_holding_lock)]
#![deny(clippy::mistyped_literal_suffixes)]
#![deny(clippy::correctness)]

pub use adk_runtime::runtime_layout;

pub mod services {
    pub mod discord {}
}

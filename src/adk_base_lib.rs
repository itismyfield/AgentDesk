#![deny(clippy::drop_non_drop)]
#![deny(clippy::await_holding_lock)]
#![deny(clippy::mistyped_literal_suffixes)]
#![deny(clippy::correctness)]

#[macro_use]
mod enum_label_macros;

pub mod domain {
    pub mod conversation;
    pub mod fix_safety;
    pub mod host_observation;
    pub mod lifecycle;
    pub mod memory;
}

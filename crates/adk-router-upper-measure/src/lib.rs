#![recursion_limit = "256"]

#[cfg(test)]
extern crate self as serenity;
#[cfg(test)]
pub use poise::serenity_prelude::*;
#[cfg(test)]
pub use serenity_upstream::{all, client, gateway, http, model, prelude};

#[cfg(test)]
include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../target/mem-upper-router/upper.rs"
));

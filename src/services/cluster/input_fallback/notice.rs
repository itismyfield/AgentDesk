//! Existing notice fixtures share the production identity and renderer.
use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
pub(crate) use crate::services::cluster::intake_router_hook::owner_record::fallback::notice::{
    Labels, Transition, prepare,
};
#[cfg(test)]
mod pg_tests;

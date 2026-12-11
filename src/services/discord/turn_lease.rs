//! Operator inspect and release of one mailbox episode, resolved through the health registry.
//! The release itself and its lease types live in `turn_finalizer`'s `operator_release`.
use std::sync::Arc;

use serenity::model::id::ChannelId;

use super::SharedData;
pub(crate) use super::turn_finalizer::operator_release::{
    LeaseError, LeaseIdentity, ReleaseRequest,
};
use super::turn_finalizer::operator_release::{identity, matching_inflight, release_on};
use crate::services::provider::ProviderKind;

#[cfg(unix)]
pub(in crate::services::discord) use super::turn_finalizer::operator_release::{
    identity_for_hold_bound, matching_inflight_for_hold_bound, release_for_hold_bound,
};

mod registry;
pub(crate) use registry::{inspect, release};

#[cfg(test)]
#[path = "turn_lease_tests.rs"]
mod tests;

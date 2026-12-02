//! A2 owners admit the real O intake and preserve its suspended-source FIFO contract.

use crate::services::discord::commands::control::codex_clear_relaunch_tests::CanaryFixture;
use crate::services::discord::commands::control::codex_clear_relaunch_tests::absent_launch_tests::auxiliary_tests::joint_owner_tests::{
    OwnerScope, install_positive,
};

pub(super) async fn install(fixture: &mut CanaryFixture) -> OwnerScope {
    install_positive(fixture, false).await
}

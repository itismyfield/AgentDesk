//! A start whose pane's native Claude turn runs or cannot be read waits unclaimed, or unsent once
//! claimed, with a watch of that pane; when the pane reads idle it runs once as its own turn.
use super::*;

#[path = "owner_input_codex_native_tests.rs"]
pub(super) mod codex;

const START_WAITS: &str = "NotSent(\"synthetic_waits_idle\")";


use crate::services::discord::{inflight, turn_finalizer::native_prepare};
use crate::services::tui_input::human_frame::history::v2::native_support::Fixture as NativeFixture;



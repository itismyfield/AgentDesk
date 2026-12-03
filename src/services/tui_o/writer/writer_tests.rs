#![cfg(unix)]

use std::collections::VecDeque;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use chrono::Utc;

use super::confirm::{self, Verdict};
use super::deliver::{self, ChannelWriter, Step};
use super::pieces::{self, Derived, PieceWork, UnitDeriver};
use super::test_support::*;
use super::*;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider, UnitKey, UnitKind};
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome};
use crate::services::tui_o::store::{ChannelStore, InitSource, Initialized, OStore, StoreConfig};

/// A writer opened after a restart learns O's newest post from the recovered ledger.
#[tokio::test(start_paused = true)]
async fn a_restarted_writer_recovers_the_newest_post_from_its_ledger() {
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    assert_eq!(writer.deliver(&piece("m1", "hello")).await, Step::Done);
    let Some(PieceOutcome::Posted(posted)) = outcome(&mut writer, "m1") else {
        panic!("piece not posted");
    };
    drop(writer);
    let _restart = deliver::forget_posted_for_tests(CHANNEL);
    let _restarted = harness.writer();
    assert!(deliver::last_posted(CHANNEL) >= Some(posted));
}
#[path = "notice_retry_tests.rs"]
mod notice_retry_tests;
#[path = "tool_card_replay_tests.rs"]
mod tool_card_replay;

#[path = "actor_tests.rs"]
pub(crate) mod actor;
#[path = "operator_resume_tests.rs"]
mod operator_resume;
#[path = "tool_result_tests.rs"]
mod tool_result_tests;
#[path = "turn_summary_replay_tests.rs"]
mod turn_summary_replay;

#[path = "boundary_pending_health_tests.rs"]
mod boundary_pending_health_tests;
#[path = "codex_launch_cause_tests.rs"]
mod codex_launch_cause;
#[path = "restart_notice_tests.rs"]
mod restart_notice_tests;

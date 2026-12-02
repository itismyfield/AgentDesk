//! Host fixtures shared with receipt projection tests.

pub(crate) use super::host_start_support::*;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::tui_o::cutover::{self, test_override};
use crate::services::tui_o::repost::admission::OriginalGate;
use crate::services::tui_o::repost::runner::{RepostHook, Turned};
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome, PieceRecord};
use crate::services::tui_o::writer::activation::ActivationFacts;
use crate::services::tui_o::writer::adoption::LegacyView;
use crate::services::tui_o::writer::binding::ChannelBindingLog;
use crate::services::tui_o::writer::deliver::ChannelWriter;
use crate::services::tui_o::writer::host::{
    Custody, HostIo, HostParts, Readiness, RepostTurn, start,
};
use crate::services::tui_o::writer::test_support::*;
use crate::services::tui_o::writer::{WriterAlarm, WriterConfig};
use crate::services::tui_prompt_dedupe::binding_events as p5;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::watch;

#[cfg(unix)]
#[path = "../repost/projection_tests.rs"]
mod receipt_projection;

fn abort(tasks: Vec<tokio::task::JoinHandle<()>>) {
    tasks.iter().for_each(tokio::task::JoinHandle::abort);
}

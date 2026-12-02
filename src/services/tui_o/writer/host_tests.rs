pub(crate) use super::host_start_support::*;
use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
use crate::services::tui_o::channel_policy::Adoption;
use crate::services::tui_o::cutover::{self, test_override};
use crate::services::tui_o::repost::admission::OriginalGate;
use crate::services::tui_o::repost::runner::{RepostHook, Turned};
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider, SourceId};
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome, PieceRecord};
use crate::services::tui_o::writer::activation::ActivationFacts;
use crate::services::tui_o::writer::adoption::LegacyView;
use crate::services::tui_o::writer::binding::ChannelBindingLog;
use crate::services::tui_o::writer::deliver::ChannelWriter;
use crate::services::tui_o::writer::host::{
    Custody, HostIo, HostParts, Readiness, RepostTurn, start,
};
use crate::services::tui_o::writer::pieces::{Derived, PieceWork, UnitDeriver};
use crate::services::tui_o::writer::test_support::*;
use crate::services::tui_o::writer::{WriterAlarm, WriterConfig};
use crate::services::tui_prompt_dedupe::binding_events as p5;
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

#[path = "host_first_init_tests.rs"]
mod first_init;
#[path = "host_managed_tests.rs"]
mod managed;
#[cfg(unix)]
#[path = "../repost/projection_tests.rs"]
mod receipt_projection;

fn abort(tasks: Vec<tokio::task::JoinHandle<()>>) {
    tasks.iter().for_each(tokio::task::JoinHandle::abort);
}

#[path = "deferred_tests.rs"]
pub(crate) mod deferred;
#[path = "herdr_resume_tests.rs"]
mod herdr_resume;
#[path = "readers_host_tests.rs"]
mod readers_host;
#[path = "reclaim_tests.rs"]
mod reclaim;
#[path = "host_renumber_tests.rs"]
mod renumber;
#[path = "resume_tests.rs"]
mod resume;
#[path = "s2a_actor_tests.rs"]
mod s2a;

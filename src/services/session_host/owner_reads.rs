use futures::future::BoxFuture;
use std::{path::Path, time::Duration};

use super::HostKind;
use crate::services::cluster::intake_router_hook::owner_record::native::NativeRecord;
use crate::services::tui_o::writer::host::Readiness;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeEnd {
    Ended,
    Live,
    Unknown,
}

type HerdrEndRead<'a> = Box<dyn FnOnce(&'a NativeRecord) -> BoxFuture<'a, NativeEnd> + Send + 'a>;

/// Supplies the caller's local identity and its Discord-layer hosted execution reader.
pub struct NativeEndReader<'a> {
    local: &'a str,
    herdr: Option<HerdrEndRead<'a>>,
}

impl<'a> NativeEndReader<'a> {
    pub fn local(local: &'a str) -> Self {
        Self { local, herdr: None }
    }

    pub fn with_herdr(
        local: &'a str,
        herdr: impl FnOnce(&'a NativeRecord) -> BoxFuture<'a, NativeEnd> + Send + 'a,
    ) -> Self {
        Self {
            local,
            herdr: Some(Box::new(herdr)),
        }
    }

    pub(super) fn names(&self, native: &NativeRecord, kind: HostKind) -> bool {
        native.executor == self.local && native.kind == kind
    }

    pub(super) fn read_herdr(self, native: &'a NativeRecord) -> BoxFuture<'a, NativeEnd> {
        if self.names(native, HostKind::Herdr)
            && let Some(read) = self.herdr
        {
            read(native)
        } else {
            Box::pin(std::future::ready(NativeEnd::Unknown))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwedKind {
    Owed,
    NoticeOwed,
    Prepared,
    Unsealed,
    Uncaptured,
    BindingPending,
    VerifiedWork,
    Posting,
}

#[derive(Debug, PartialEq, Eq)]
pub enum OwedOutput {
    Zero,
    Draining(Vec<OwedKind>),
    Terminal,
    Unknown,
}

/// Reads the owner generation's writer and uses its native verdict to classify unsealed output.
#[derive(Clone, Copy)]
pub struct OwedOutputRead<'a> {
    pub channel: u64,
    pub generation: i64,
    pub readiness: &'a Readiness,
    pub runtime_root: &'a Path,
    pub native_end: NativeEnd,
    pub limit: Duration,
}

#[derive(Debug)]
pub enum RunConsent {
    Proceed,
    Held(ConsentHold),
}

/// A lazy assessment of a locally selected execution, scoped to its verified policy channel.
pub struct LocalRunConsent<'a> {
    pub read: BoxFuture<'a, RunConsent>,
}

#[derive(Debug)]
pub enum ConsentHold {
    Owner(Box<ConsentAssessment>),
    Unverified {
        code: &'static str,
        observation: Option<(String, String)>,
        detail: String,
    },
}

#[derive(Debug)]
pub struct ConsentAssessment {
    pub key: super::policy::consent::ConsentKey,
    pub preview: super::policy::consent::Preview,
    pub owner: u64,
    pub bot: u64,
    pub unreleased: Vec<super::policy::consent::IntentRef>,
}

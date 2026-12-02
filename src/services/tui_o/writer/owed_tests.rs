//! Shared fixture for verified Codex source recovery.

use std::sync::Arc;

use super::test_support::{Bindings, Writer};
use super::{OwedLog, ShadowProvider};
use crate::services::tui_o::writer::WriterAlarm;
use crate::services::tui_o::writer::{pieces::UnitDeriver, rotation::Sources};

pub(crate) struct Collector {
    pub log: OwedLog,
}

impl Collector {
    pub(crate) fn resumed(
        writer: &mut Writer,
        bindings: &Arc<Bindings>,
    ) -> Result<Self, WriterAlarm> {
        let (channel, codex) = (writer.channel(), ShadowProvider::Codex);
        let mut sources = Sources::new(channel, codex, Arc::clone(bindings));
        let mut deriver = UnitDeriver::new(channel, codex);
        let mut log = OwedLog::new(channel, codex);
        sources.resume(writer, &mut deriver, &mut log)?;
        Ok(Self { log })
    }
}

/// A step the contract requires to complete without a writer halt.
pub(crate) fn kept<T>(result: Result<T, WriterAlarm>, step: &str) -> T {
    result.unwrap_or_else(|alarm| panic!("{step} halted the writer: {alarm:?}"))
}

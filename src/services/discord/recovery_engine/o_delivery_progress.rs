//! A fresh O writer poll confirms delivery through a source boundary.

use poise::serenity_prelude::ChannelId;
use std::{path::Path, time::Duration};

const OWED_READ_LIMIT: Duration = Duration::from_secs(3);

pub enum ODeliveryError {
    Pending(String),
    Unknown(String),
}

/// O, asked after the native end was read, owes nothing and captured that source through it.
pub async fn o_delivered_through(
    channel: ChannelId,
    path: &Path,
    end: u64,
) -> Result<(), ODeliveryError> {
    o_delivered_through_source(channel, path, None, end).await
}

#[cfg(unix)]
pub(super) async fn o_delivered_through_file(
    channel: ChannelId,
    path: &Path,
    file: (u64, u64),
    end: u64,
) -> Result<(), ODeliveryError> {
    o_delivered_through_source(channel, path, Some(file), end).await
}

async fn o_delivered_through_source(
    channel: ChannelId,
    path: &Path,
    file: Option<(u64, u64)>,
    end: u64,
) -> Result<(), ODeliveryError> {
    let readiness = crate::services::tui_o::writer::host::process_readiness();
    let Some(owed) = readiness
        .undelivered_after(channel.get(), OWED_READ_LIMIT)
        .await
    else {
        let hosted = readiness.undelivered(channel.get()).is_some();
        return Err(ODeliveryError::Unknown(format!(
            "o_unanswered:hosted={hosted}"
        )));
    };
    check_delivery(&owed, path, file, end)
}

fn check_delivery(
    owed: &crate::services::tui_o::writer::actor::Undelivered,
    path: &Path,
    file: Option<(u64, u64)>,
    end: u64,
) -> Result<(), ODeliveryError> {
    let source = owed.captured.iter().find(|(captured, identity, _)| {
        file.is_none_or(|expected| expected == *identity) && same_source(captured, path)
    });
    if file.is_some() && source.is_none() {
        return Err(ODeliveryError::Unknown(format!(
            "o_source_incarnation_unbound:sources={}",
            owed.captured.len()
        )));
    }
    let drained = owed.owed == owed.notice_owed
        && owed.prepared == 0
        && owed.unsealed == 0
        && owed.uncaptured == 0
        && owed.binding_pending == 0
        && owed.verified_work == 0
        && owed.posting == 0;
    if !drained {
        return Err(ODeliveryError::Pending(format!(
            "o_owes:owed={} prepared={} unsealed={} uncaptured={} binding_pending={} \
             verified_work={} posting={} notice_owed={}",
            owed.owed,
            owed.prepared,
            owed.unsealed,
            owed.uncaptured,
            owed.binding_pending,
            owed.verified_work,
            owed.posting,
            owed.notice_owed
        )));
    }
    match source {
        Some((_, _, through)) if *through >= end => Ok(()),
        Some((_, _, through)) => Err(ODeliveryError::Pending(format!(
            "o_capture_behind:{through}<{end}"
        ))),
        None => Err(ODeliveryError::Unknown(format!(
            "o_source_unbound:sources={}",
            owed.captured.len()
        ))),
    }
}

fn same_source(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (left.canonicalize(), right.canonicalize()),
            (Ok(left), Ok(right)) if left == right
        )
}

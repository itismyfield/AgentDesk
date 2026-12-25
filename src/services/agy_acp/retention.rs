use std::collections::HashSet;
use std::io;
use std::path::Path;

use crate::services::tui_o::store::agy_delivery::{State, journal_channels, survey};
use uuid::Uuid;

pub fn protected_conversation_ids(
    busy: &mut HashSet<u64>,
    root: &Path,
    group_gone: impl Fn(u32, u32, Option<u128>, Option<u128>) -> bool,
) -> io::Result<HashSet<Uuid>> {
    let gone = |record: &super::child_record::Record| {
        group_gone(
            record.pid,
            record.pgid,
            record.starttime,
            record.macos_lstart_hash,
        )
    };
    for channel in journal_channels(root).map_err(|error| io::Error::other(format!("{error:?}")))? {
        let delivered =
            survey(root, channel).is_ok_and(|states| states.iter().all(State::delivered));
        if !delivered {
            busy.insert(channel);
        }
    }
    super::child_record::live_conversation_ids(root, gone, busy)
}

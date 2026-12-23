use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::{fs, io};

use crate::services::tui_o::shadow::capture::file_identity;
use crate::services::tui_o::store::agy_delivery::{Stage, State, Terminal};
use crate::services::tui_o::store::agy_spool::replay::{
    AgyOutcome, AgyReplay, checked_dir, for_each_channel, open_regular, protect_conversations,
};
use uuid::Uuid;

#[derive(Clone, Default)]
pub struct Channels {
    pub busy: HashSet<u64>,
    pub exited: HashSet<u64>,
}

pub fn protected_conversation_ids(
    channels: &mut Channels,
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
    let mut ids = super::child_record::live_conversation_ids(root, gone, |channel, live| {
        if live {
            channels.busy.insert(channel);
        } else {
            channels.exited.insert(channel);
        }
    })?;
    ids.extend(unsettled(root, &mut channels.busy)?);
    Ok(ids)
}

fn unsettled(root: &Path, busy: &mut HashSet<u64>) -> io::Result<HashSet<Uuid>> {
    let mut ids = HashSet::new();
    for_each_channel(root, |channel| {
        let mut pending = HashSet::new();
        protect_conversations(root, channel, &mut pending, |version, replay| {
            delivery_complete(version, channel, replay)
        })?;
        if !pending.is_empty() {
            busy.insert(channel);
            ids.extend(pending);
        }
        Ok(())
    })?;
    Ok(ids)
}

fn delivery_complete(version: &Path, destination: u64, replay: &AgyReplay) -> bool {
    let journal = || -> Option<State> {
        let dir = checked_dir(version.parent()?.parent()?.join("agy-delivery")).ok()?;
        let path = dir.join(format!("{}.json", replay.key.id));
        let file = open_regular(&path).ok()?;
        let before = file.metadata().ok()?;
        if before.len() > 64 * 1024 * 1024 {
            return None;
        }
        let state = serde_json::from_reader(file.take(before.len().checked_add(1)?)).ok()?;
        let after = fs::symlink_metadata(&path).ok()?;
        (after.is_file()
            && file_identity(&before) == file_identity(&after)
            && before.modified().ok()? == after.modified().ok()?
            && before.len() == after.len())
        .then_some(state)
    };
    let Some(state) = journal() else {
        return false;
    };
    if state.cleared() {
        let key = state.lease().key;
        return key.destination.get() == destination
            && key.id.get() == replay.key.id
            && key.nonce == replay.key.nonce;
    }
    let AgyOutcome::Sealed(spool) = &replay.outcome else {
        return false;
    };
    if state.ended != Some(Stage::Complete) || state.restore_plan().is_err() {
        return false;
    }
    let Ok((seal, _)) = state.recorded_source() else {
        return false;
    };
    seal.key.destination.get() == destination
        && seal.key.id.get() == replay.key.id
        && seal.key.nonce == replay.key.nonce
        && seal.last_seq == replay.frontier.last_seq
        && matches!(seal.terminal, Terminal::Done { conversation, body, split_version, .. }
            if conversation == spool.conversation_id && split_version == spool.split_version
                && body == spool.body)
}

#[cfg(all(test, unix))]
mod retention_tests {
    use super::*;
    use crate::services::tui_o::store::STORE_DIR_NAME;

    #[cfg(unix)]
    #[test]
    fn pins_verified_unsettled_discord_and_imessage_conversation_ids() {
        use crate::services::tui_o::store::agy_spool::{AgyReservation, AgySpool, ImessageSource};

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let reservation = |message| AgyReservation {
            destination: 17,
            logical_channel: 16,
            message,
            nonce: Uuid::new_v4(),
            session_key: "agy:17",
            writer_generation: std::num::NonZeroU64::MIN,
            resume: None,
        };
        let first = Uuid::new_v4();
        let mut discord = AgySpool::reserve(root, reservation(100_000_000_000_000_000)).unwrap();
        assert!(unsettled(root, &mut Default::default()).is_err());
        discord.init(first).unwrap();
        let second = Uuid::new_v4();
        let source = ImessageSource::from_guid("fixture-remote-turn").unwrap();
        let mut imessage = AgySpool::reserve_imessage(root, reservation(2), &source).unwrap();
        imessage.init(second).unwrap();
        imessage
            .done(second, "completed without publication evidence")
            .unwrap();
        assert_eq!(
            unsettled(root, &mut Default::default()).unwrap(),
            HashSet::from([first, second])
        );

        use crate::services::tui_o::store::agy_delivery::{Seal, Terminal, TurnKey};
        use crate::services::tui_o::store::agy_spool::replay::{AgyTarget, replay};
        use crate::services::tui_o::writer::agy_delivery::{Plan, hash};
        let message = 100_000_000_000_000_000;
        let answer = "posted answer";
        discord.done(first, answer).unwrap();
        let target = AgyTarget {
            destination: 17,
            logical_channel: 16,
        };
        let recorded = replay(root, target, message, None).unwrap();
        let key = TurnKey {
            destination: std::num::NonZeroU64::new(17).unwrap(),
            id: std::num::NonZeroU64::new(message).unwrap(),
            nonce: recorded.key.nonce,
        };
        let terminal = Terminal::Done {
            conversation: first,
            body: answer.into(),
            sha256: hash(answer),
            split_version: 1,
        };
        let last_seq = recorded.frontier.last_seq;
        let plan = Plan::derive(
            Seal {
                steered: Vec::new(),
                key,
                last_seq,
                terminal: terminal.clone(),
            },
            None,
        )
        .unwrap();
        let journal = root.join(STORE_DIR_NAME).join("17/agy-delivery");
        fs::create_dir(&journal).unwrap();
        let path = journal.join(format!("{message}.json"));
        let mut ledger = serde_json::json!({
            "version": 3, "key": key, "revision": 1, "fingerprint": plan.fingerprint,
            "last_seq": last_seq, "recorded": {"terminal": terminal, "output_origin": null},
            "receipts": [{"message": 21, "bot": 22}], "footer": {"message": 23, "bot": 22},
            "attempt": null, "ended": "Queue",
        });
        fs::write(&path, serde_json::to_vec(&ledger).unwrap()).unwrap();
        assert_eq!(
            unsettled(root, &mut Default::default()).unwrap(),
            HashSet::from([first, second])
        );
        ledger["ended"] = serde_json::json!("Complete");
        fs::write(&path, serde_json::to_vec(&ledger).unwrap()).unwrap();
        assert_eq!(
            unsettled(root, &mut Default::default()).unwrap(),
            HashSet::from([second])
        );
        ledger["key"]["nonce"] = serde_json::json!(Uuid::new_v4());
        fs::write(&path, serde_json::to_vec(&ledger).unwrap()).unwrap();
        assert_eq!(
            unsettled(root, &mut Default::default()).unwrap(),
            HashSet::from([first, second])
        );
        use crate::services::tui_o::store::agy_spool::Failure;
        let resumed = Uuid::new_v4();
        for (offset, reason) in [
            Failure::Spawn,
            Failure::Cancelled,
            Failure::Child,
            Failure::Protocol,
        ]
        .into_iter()
        .enumerate()
        {
            let mut input = reservation(message + 1 + offset as u64);
            input.resume = (offset == 1).then_some(resumed);
            AgySpool::reserve(root, input)
                .unwrap()
                .fail(reason)
                .unwrap();
        }
        assert_eq!(
            unsettled(root, &mut Default::default()).unwrap(),
            HashSet::from([first, second, resumed])
        );
    }
}

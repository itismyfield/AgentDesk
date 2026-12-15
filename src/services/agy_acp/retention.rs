use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::{fs, io};

use crate::services::tui_o::shadow::capture::file_identity;
use crate::services::tui_o::store::STORE_DIR_NAME;
use crate::services::tui_o::store::agy_delivery::{Stage, State, Terminal};
use crate::services::tui_o::store::agy_spool::replay::{
    AgyOutcome, AgyReplay, checked_dir, open_regular, protect_conversations,
};
use uuid::Uuid;

pub fn protected_conversation_ids(root: &Path) -> io::Result<HashSet<Uuid>> {
    let mut ids = super::child::live_conversation_ids(root)?;
    ids.extend(unsettled_conversation_ids(root)?);
    Ok(ids)
}

fn unsettled_conversation_ids(root: &Path) -> io::Result<HashSet<Uuid>> {
    let store = checked_dir(root.to_owned())?.join(STORE_DIR_NAME);
    let store = match checked_dir(store) {
        Ok(store) => store,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(error) => return Err(error),
    };
    let mut ids = HashSet::new();
    for entry in fs::read_dir(store)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(channel) = name.to_str().and_then(|name| name.parse::<u64>().ok()) {
            if !entry.file_type()?.is_dir() {
                return Err(io::Error::from(io::ErrorKind::InvalidData));
            }
            protect_conversations(root, channel, &mut ids, |version, replay| {
                delivery_complete(version, channel, replay)
            })?;
        }
    }
    Ok(ids)
}

fn delivery_complete(version: &Path, destination: u64, replay: &AgyReplay) -> bool {
    let AgyOutcome::Sealed(spool) = &replay.outcome else {
        return false;
    };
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
        assert!(unsettled_conversation_ids(root).is_err());
        discord.init(first).unwrap();
        let second = Uuid::new_v4();
        let source = ImessageSource::from_guid("fixture-remote-turn").unwrap();
        let mut imessage = AgySpool::reserve_imessage(root, reservation(2), &source).unwrap();
        imessage.init(second).unwrap();
        imessage
            .done(second, "completed without publication evidence")
            .unwrap();
        assert_eq!(
            unsettled_conversation_ids(root).unwrap(),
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
            unsettled_conversation_ids(root).unwrap(),
            HashSet::from([first, second])
        );
        ledger["ended"] = serde_json::json!("Complete");
        fs::write(&path, serde_json::to_vec(&ledger).unwrap()).unwrap();
        assert_eq!(
            unsettled_conversation_ids(root).unwrap(),
            HashSet::from([second])
        );
        ledger["key"]["nonce"] = serde_json::json!(Uuid::new_v4());
        fs::write(&path, serde_json::to_vec(&ledger).unwrap()).unwrap();
        assert_eq!(
            unsettled_conversation_ids(root).unwrap(),
            HashSet::from([first, second])
        );
    }
}

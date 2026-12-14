use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;

use uuid::Uuid;

use crate::services::tui_o::store::{STORE_DIR_NAME, agy_spool::replay::protect_conversations};

fn optional_directory(path: &Path) -> io::Result<Option<fs::ReadDir>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::read_dir(path).map(Some),
        Ok(_) => Err(io::Error::from(io::ErrorKind::InvalidData)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn channel_dirs(
    path: &Path,
    mut check: impl FnMut(u64, &Path) -> io::Result<()>,
) -> io::Result<()> {
    for entry in optional_directory(path)?.into_iter().flatten() {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(channel) = name.to_str().and_then(|name| name.parse::<u64>().ok()) {
            if !entry.file_type()?.is_dir() {
                return Err(io::Error::from(io::ErrorKind::InvalidData));
            }
            check(channel, &entry.path())?;
        }
    }
    Ok(())
}

pub fn protected_conversation_ids(runtime_root: &Path) -> io::Result<HashSet<Uuid>> {
    if optional_directory(runtime_root)?.is_none() {
        return Err(io::Error::from(io::ErrorKind::NotFound));
    }
    let mut ids = HashSet::new();
    channel_dirs(&runtime_root.join("agy_acp"), |_, dir| {
        let path = dir.join(super::child::RECORD);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {
                ids.extend(super::child::recorded_conversation(&path)?);
                Ok(())
            }
            Ok(_) => Err(io::Error::from(io::ErrorKind::InvalidData)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    })?;
    channel_dirs(&runtime_root.join(STORE_DIR_NAME), |channel, _| {
        protect_conversations(runtime_root, channel, &mut ids)
    })?;
    Ok(ids)
}

#[cfg(test)]
mod tests {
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
        assert!(protected_conversation_ids(root).is_err());
        discord.init(first).unwrap();
        let second = Uuid::new_v4();
        let source = ImessageSource::from_guid("fixture-remote-turn").unwrap();
        let mut imessage = AgySpool::reserve_imessage(root, reservation(2), &source).unwrap();
        imessage.init(second).unwrap();
        imessage
            .done(second, "completed without publication evidence")
            .unwrap();
        assert_eq!(
            protected_conversation_ids(root).unwrap(),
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
            protected_conversation_ids(root).unwrap(),
            HashSet::from([first, second])
        );
        ledger["ended"] = serde_json::json!("Complete");
        fs::write(&path, serde_json::to_vec(&ledger).unwrap()).unwrap();
        assert_eq!(
            protected_conversation_ids(root).unwrap(),
            HashSet::from([second])
        );
        ledger["key"]["nonce"] = serde_json::json!(Uuid::new_v4());
        fs::write(&path, serde_json::to_vec(&ledger).unwrap()).unwrap();
        assert_eq!(
            protected_conversation_ids(root).unwrap(),
            HashSet::from([first, second])
        );
    }

    #[test]
    fn unknown_agy_conversation_custody_holds_local_cleanup() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(protected_conversation_ids(root).unwrap().is_empty());
        let actor = root.join("agy_acp/1");
        fs::create_dir_all(&actor).unwrap();
        let record = actor.join(super::super::child::RECORD);
        fs::write(&record, "{}").unwrap();
        assert!(protected_conversation_ids(root).is_err());
        let active = Uuid::from_u128(15);
        let pid = std::process::id();
        fs::write(
            &record,
            format!(r#"{{"pid":{pid},"pgid":{pid},"conversation":"{active}"}}"#),
        )
        .unwrap();
        assert_eq!(
            protected_conversation_ids(root).unwrap(),
            HashSet::from([active])
        );
        fs::remove_file(record).unwrap();
        let spool = root.join(STORE_DIR_NAME).join("1/agy/v1/2");
        fs::create_dir_all(spool).unwrap();
        assert!(protected_conversation_ids(root).is_err());
    }
}

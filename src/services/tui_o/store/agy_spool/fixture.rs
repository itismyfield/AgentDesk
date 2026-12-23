use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    CHECKPOINT, Failure, ImessageSource, SEGMENT, durable, ensure_version_dir, private_dir,
};
use crate::domain::file_sync::{PARENT_DIR_FSYNC_FLUSHES, fsync_parent_dir};

const TEXT_BYTES: usize = 4096;

pub struct AgyReservation<'a> {
    pub destination: u64,
    pub logical_channel: u64,
    pub message: u64,
    pub nonce: Uuid,
    pub session_key: &'a str,
    pub writer_generation: std::num::NonZeroU64,
    pub resume: Option<Uuid>,
}

pub struct AgySpool {
    reservation: Value,
    turn_dir: PathBuf,
    segment: File,
    seq: u64,
    bytes: u64,
    prefix: Sha256,
    terminal: bool,
}

impl AgySpool {
    pub fn reserve(root: &Path, input: AgyReservation<'_>) -> io::Result<Self> {
        Self::reserve_source(root, input, None)
    }

    pub fn reserve_imessage(
        root: &Path,
        input: AgyReservation<'_>,
        source: &ImessageSource,
    ) -> io::Result<Self> {
        Self::reserve_source(root, input, Some(source))
    }

    fn reserve_source(
        root: &Path,
        input: AgyReservation<'_>,
        source: Option<&ImessageSource>,
    ) -> io::Result<Self> {
        if !PARENT_DIR_FSYNC_FLUSHES {
            return Err(io::Error::other("agy spool requires directory sync"));
        }
        if input.destination == 0
            || input.logical_channel == 0
            || input.message == 0
            || input.nonce.is_nil()
            || input.session_key.is_empty()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid agy spool identity",
            ));
        }
        let version = ensure_version_dir(root, input.destination)?;

        // One create-once directory per source. A new mailbox nonce cannot replace its obligation.
        let turn_dir =
            version.join(source.map_or_else(|| input.message.to_string(), slot));
        private_dir(&turn_dir, false)?;
        let path = turn_dir.join(SEGMENT);
        let mut options = OpenOptions::new();
        options.append(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let segment = options.open(&path)?;
        fsync_parent_dir(&path)?;
        let mut spool = Self {
            reservation: json!({
                "v": 1, "provider": "antigravity", "destination": input.destination,
                "session_key": input.session_key, "attempt": 1,
                "turn_key": {"id": input.message, "nonce": input.nonce},
            }),
            turn_dir,
            segment,
            seq: 0,
            bytes: 0,
            prefix: Sha256::new(),
            terminal: false,
        };
        let mut open = json!({
            "ingress": "discord_foreground", "message_id": input.message,
            "logical_channel": input.logical_channel, "writer_generation": input.writer_generation,
            "resume": input.resume,
        });
        if let Some(source) = source {
            open["ingress"] = json!(if source.1 {
                "a2ui_card"
            } else {
                "imessage_http"
            });
            open["original_input_sha256"] = json!(source.0);
        }
        spool.append("open", open)?;
        Ok(spool)
    }

    pub(crate) fn init(&mut self, conversation: Uuid) -> io::Result<()> {
        self.append("init", json!({"conversation_id": conversation}))
    }

    pub(crate) fn delta(&mut self, text: &str) -> io::Result<()> {
        for (_, part) in text_parts(text) {
            self.append("delta", json!({"text": part}))?;
        }
        Ok(())
    }

    pub(crate) fn done(&mut self, conversation: Uuid, body: &str) -> io::Result<()> {
        let first = self.seq;
        for (start, text) in text_parts(body) {
            self.append(
                "body_part",
                json!({"start": start, "end": start + text.len(), "text": text}),
            )?;
        }
        self.append("done", json!({
            "conversation_id": conversation,
            "body_first_seq": first, "body_end_seq": self.seq,
            "body_bytes": body.len(), "body_sha256": format!("{:x}", Sha256::digest(body.as_bytes())),
            "exit_code": 0, "split_version": 1,
        }))?;
        self.terminal = true;
        Ok(())
    }

    pub(crate) fn fail(&mut self, reason: Failure) -> io::Result<()> {
        if !self.terminal {
            self.append("failed", json!({"reason": reason}))?;
            self.terminal = true;
        }
        Ok(())
    }

    fn append(&mut self, kind: &str, data: Value) -> io::Result<()> {
        assert!(!self.terminal, "a sealed spool never grows");
        let mut record = self.reservation.clone();
        record["seq"] = json!(self.seq);
        record["kind"] = json!(kind);
        record["data"] = data;
        let mut line = serde_json::to_vec(&record)?;
        line.push(b'\n');
        self.segment.write_all(&line)?;
        self.segment.sync_data()?;

        let mut prefix = self.prefix.clone();
        prefix.update(&line);
        let bytes = self.bytes + line.len() as u64;
        let checkpoint = serde_json::to_vec(&json!({
            "segment": SEGMENT, "committed_bytes": bytes, "last_seq": self.seq,
            "prefix_hash": format!("{:x}", prefix.clone().finalize()),
        }))?;
        durable::replace(&self.turn_dir.join(CHECKPOINT), &checkpoint)?;
        self.prefix = prefix;
        self.bytes = bytes;
        self.seq += 1;
        Ok(())
    }
}

fn slot(source: &ImessageSource) -> String {
    format!("{}-{}", if source.1 { "card" } else { "imsg" }, source.0)
}

fn text_parts(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut start = 0;
    std::iter::from_fn(move || {
        if start == text.len() {
            return None;
        }
        let end = text.floor_char_boundary((start + TEXT_BYTES).min(text.len()));
        let part = (start, &text[start..end]);
        start = end;
        Some(part)
    })
}

use std::io::{Seek, SeekFrom};
use std::time::Instant;

use serde::de::Visitor;

use super::super::durable;
use super::*;
use crate::services::tui_o::shadow::THINKING_LABEL;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputOrigin<'a> {
    r#type: &'a str,
    serial: u64,
    artifact: Artifact,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum PreparedTag {
    Prepared,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreparedSummary {
    #[serde(default)]
    tool_card_members: Vec<String>,
    #[serde(rename = "type")]
    _tag: PreparedTag,
    serial: u64,
    unit_key: UnitKey,
    piece_index: u32,
    payload: PayloadSummary,
    anchor_id: u64,
    epoch: u64,
    nonce: Option<String>,
    local_retry: Option<LocalRetryMark>,
    notice_origin: Option<Box<NoticeOrigin>>,
    summary: Option<crate::services::turn_summary_line::Outcome>,
    #[serde(default, deserialize_with = "reply_to::present")]
    reply_to: Option<Option<u64>>,
}

#[derive(Clone, Copy)]
struct PayloadSummary {
    bytes: usize,
    nonblank: bool,
    thinking: bool,
}

impl<'de> Deserialize<'de> for PayloadSummary {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Summarize;

        impl Visitor<'_> for Summarize {
            type Value = PayloadSummary;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a ledger payload string")
            }

            fn visit_str<E: serde::de::Error>(self, body: &str) -> Result<Self::Value, E> {
                Ok(PayloadSummary {
                    bytes: body.len(),
                    nonblank: !body.trim().is_empty(),
                    thinking: body.starts_with(THINKING_LABEL),
                })
            }
        }

        de.deserialize_str(Summarize)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplayLine<E> {
    at: DateTime<Utc>,
    entry: E,
}

struct Held {
    start: u64,
    line: LedgerLine,
    payload: Option<PayloadSummary>,
}

fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8], start: u64) -> Result<T, StoreError> {
    serde_json::from_slice(bytes).map_err(|error| damage(format!("ledger byte {start}: {error}")))
}

impl Held {
    fn read(bytes: &[u8], start: u64) -> Result<Self, StoreError> {
        let tag = entry_tag(bytes);
        if tag.is_some_and(|tag| tag.starts_with(br#""output_origin""#))
            && let Ok(ReplayLine { at, entry }) =
                serde_json::from_slice::<ReplayLine<OutputOrigin<'_>>>(bytes)
            && entry.r#type == "output_origin"
        {
            return Ok(Self {
                start,
                line: LedgerLine {
                    at,
                    entry: LedgerEntry::OutputOrigin {
                        serial: entry.serial,
                        artifact: entry.artifact,
                    },
                },
                payload: None,
            });
        }
        if tag.is_none_or(|tag| tag.starts_with(br#""prepared""#))
            && let Ok(ReplayLine { at, entry }) =
                serde_json::from_slice::<ReplayLine<PreparedSummary>>(bytes)
            && !matches!(entry.local_retry, Some(LocalRetryMark::Attempt { .. }))
        {
            return Ok(Self {
                start,
                line: LedgerLine {
                    at,
                    entry: LedgerEntry::Prepared {
                        tool_card_members: entry.tool_card_members,
                        serial: entry.serial,
                        unit_key: entry.unit_key,
                        piece_index: entry.piece_index,
                        payload: String::new(),
                        anchor_id: entry.anchor_id,
                        epoch: entry.epoch,
                        nonce: entry.nonce,
                        local_retry: entry.local_retry,
                        summary: entry.summary,
                        notice_origin: entry.notice_origin,
                        reply_to: entry.reply_to,
                    },
                },
                payload: Some(entry.payload),
            });
        }
        Ok(Self {
            start,
            line: decode(bytes, start)?,
            payload: None,
        })
    }
}

fn entry_tag(bytes: &[u8]) -> Option<&[u8]> {
    let rest = bytes.strip_prefix(br#"{"at":""#)?;
    let end = rest.iter().position(|&byte| byte == b'"')?;
    rest[end + 1..].strip_prefix(br#","entry":{"type":"#)
}

#[derive(Default)]
struct Bodies {
    pending: HashMap<u64, (u64, PayloadSummary)>,
    read_buffer: Vec<u8>,
    avoided_owned_bytes: u64,
}

impl Bodies {
    fn load(&mut self, reader: &mut BufReader<&File>, start: u64) -> Result<String, StoreError> {
        #[derive(Deserialize)]
        struct Body {
            payload: String,
        }

        reader.seek(SeekFrom::Start(start))?;
        self.read_buffer.clear();
        reader.read_until(b'\n', &mut self.read_buffer)?;
        Ok(decode::<ReplayLine<Body>>(&self.read_buffer, start)?
            .entry
            .payload)
    }

    fn apply(
        &mut self,
        state: &mut LedgerState,
        reader: &mut BufReader<&File>,
        held: Held,
        resume_at: u64,
    ) -> Result<(), StoreError> {
        match &held.line.entry {
            LedgerEntry::Prepared {
                serial,
                local_retry,
                ..
            } => {
                if let Some(LocalRetryMark::Attempt { root_serial }) = local_retry
                    && *root_serial < *serial
                    && let Some((start, _)) = self.pending.remove(root_serial)
                {
                    let payload = self.load(reader, start)?;
                    state.pieces.get_mut(root_serial).unwrap().payload = payload;
                    reader.seek(SeekFrom::Start(resume_at))?;
                }
                if let Some(payload) = held.payload {
                    self.pending.insert(*serial, (held.start, payload));
                } else {
                    self.pending.remove(serial);
                }
            }
            LedgerEntry::Posted { serial, .. } => {
                if let Some((_, summary)) = self.pending.remove(serial) {
                    let piece = state.pieces.get_mut(serial).unwrap();
                    piece.posted_payload_nonblank = summary.nonblank;
                    piece.posted_payload_thinking = summary.thinking;
                    self.avoided_owned_bytes += summary.bytes as u64;
                }
            }
            _ => {}
        }
        state.apply(held.line.at, held.line.entry);
        Ok(())
    }

    fn finish(
        &mut self,
        state: &mut LedgerState,
        reader: &mut BufReader<&File>,
    ) -> Result<(), StoreError> {
        let mut pending: Vec<_> = self.pending.drain().collect();
        pending.sort_unstable_by_key(|(_, (start, _))| *start);
        for (serial, (start, _)) in pending {
            state.pieces.get_mut(&serial).unwrap().payload = self.load(reader, start)?;
        }
        Ok(())
    }
}

pub(super) fn run(
    path: &Path,
    initial_anchor: u64,
    unsent: Option<&Unsent>,
    mut before_truncate: impl FnMut(),
) -> Result<(LedgerState, bool), StoreError> {
    let started = Instant::now();
    let mut state = LedgerState::starting_at(initial_anchor);
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    let file = durable::LockedFile::try_lock(file)?;
    let mut reader = BufReader::new(&*file);
    let (mut offset, mut line) = (0u64, Vec::new());
    let mut bodies = Bodies::default();
    let mut held: Option<Held> = None;
    let mut records = 0u64;
    let withdrew = loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        let end = offset + read as u64;
        if read == 0 {
            if let Some(mut last) = held {
                if unsent.is_some()
                    && last.payload.take().is_some()
                    && let LedgerEntry::Prepared { payload, .. } = &mut last.line.entry
                {
                    *payload = bodies.load(&mut reader, last.start)?;
                }
                if withdrawable(&state, &last.line.entry, unsent) {
                    #[cfg(any(test, feature = "test-support"))]
                    durable::fault::strike(path, durable::fault::Step::Cut)?;
                    reader.get_ref().set_len(last.start)?;
                    #[cfg(any(test, feature = "test-support"))]
                    durable::fault::strike(path, durable::fault::Step::CutSync)?;
                    reader.get_ref().sync_all()?;
                    #[cfg(any(test, feature = "test-support"))]
                    durable::fault::note_withdrawn(path);
                    break true;
                }
                bodies.apply(&mut state, &mut reader, last, end)?;
            }
            break false;
        }
        if line.last() != Some(&b'\n') {
            if let Some(last) = held {
                bodies.apply(&mut state, &mut reader, last, end)?;
            }
            before_truncate();
            reader.get_ref().set_len(offset)?;
            reader.get_ref().sync_all()?;
            break false;
        }
        let parsed = Held::read(&line, offset)?;
        if let Some(last) = held {
            if let Some(summary) = last.payload
                && let LedgerEntry::Prepared { serial, .. } = &last.line.entry
                && *serial == state.next_serial
                && *serial != u64::MAX
                && matches!(&parsed.line.entry, LedgerEntry::Posted { serial: posted, .. } if serial == posted)
            {
                state.apply_with_posted_payload(
                    last.line.at,
                    last.line.entry,
                    summary.nonblank,
                    summary.thinking,
                );
                bodies.avoided_owned_bytes += summary.bytes as u64;
            } else {
                bodies.apply(&mut state, &mut reader, last, end)?;
            }
        }
        held = Some(parsed);
        records += 1;
        offset = end;
    };
    bodies.finish(&mut state, &mut reader)?;
    tracing::info!(
        ledger = %path.display(),
        records,
        elapsed_ms = started.elapsed().as_millis() as u64,
        posted_payload_owned_bytes_avoided = bodies.avoided_owned_bytes,
        "[tui_o] ledger replay timing"
    );
    Ok((state, withdrew))
}

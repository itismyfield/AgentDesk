use crate::services::cluster::stream_relay::{SourceFileIdentity, SourceStamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadIdentity {
    pub source_file: SourceFileIdentity,
    pub generation_mtime_ns: i64,
    pub reset_incarnation: u64,
    pub source_stamp: Option<SourceStamp>,
}

#[derive(Debug, Default, Clone)]
pub struct Utf8ChunkDecoder {
    pending: Vec<u8>,
    pending_start_offset: Option<u64>,
    pending_source: Option<ReadIdentity>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct DecodedUtf8Chunk {
    pub start_offset: Option<u64>,
    pub text: String,
    pub mixed_read_provenance: bool,
}

impl Utf8ChunkDecoder {
    pub fn decode_source(
        &mut self,
        chunk: &[u8],
        offset: u64,
        source: ReadIdentity,
    ) -> DecodedUtf8Chunk {
        let had_pending = !self.pending.is_empty();
        let contiguous = self.pending_end_offset() == Some(offset);
        let same_source = contiguous
            && source.generation_mtime_ns != 0
            && source.source_file != SourceFileIdentity::Unavailable
            && self.pending_source == Some(source);
        let mut decoded = self.decode(chunk, offset);
        decoded.mixed_read_provenance &= !same_source;
        if !chunk.is_empty() {
            self.pending_source =
                (!self.pending.is_empty() && (!had_pending || same_source)).then_some(source);
        }
        decoded
    }

    pub fn decode_source_for_buffer(
        &mut self,
        chunk: &[u8],
        offset: u64,
        source: ReadIdentity,
        buffer: &str,
    ) -> DecodedUtf8Chunk {
        if buffer.is_empty() && !chunk.is_empty() && self.pending_end_offset() != Some(offset) {
            self.clear_pending();
        }
        self.decode_source(chunk, offset, source)
    }

    fn pending_end_offset(&self) -> Option<u64> {
        self.pending_start_offset
            .and_then(|start| start.checked_add(self.pending.len() as u64))
    }

    fn decode(&mut self, chunk: &[u8], chunk_start_offset: u64) -> DecodedUtf8Chunk {
        if chunk.is_empty() {
            return DecodedUtf8Chunk {
                start_offset: None,
                text: String::new(),
                mixed_read_provenance: false,
            };
        }
        let had_pending = !self.pending.is_empty();
        if self.pending.is_empty() {
            self.pending_start_offset = Some(chunk_start_offset);
        }
        self.pending.extend_from_slice(chunk);

        let start_offset = self.pending_start_offset.unwrap_or(chunk_start_offset);
        match std::str::from_utf8(&self.pending) {
            Ok(text) => {
                let text = text.to_string();
                self.pending.clear();
                self.pending_start_offset = None;
                DecodedUtf8Chunk {
                    start_offset: Some(start_offset),
                    mixed_read_provenance: had_pending && !text.is_empty(),
                    text,
                }
            }
            Err(err) if err.error_len().is_none() => {
                let valid_up_to = err.valid_up_to();
                if valid_up_to == 0 {
                    return DecodedUtf8Chunk {
                        start_offset: None,
                        text: String::new(),
                        mixed_read_provenance: false,
                    };
                }
                let text = std::str::from_utf8(&self.pending[..valid_up_to])
                    .expect("valid UTF-8 prefix")
                    .to_string();
                self.pending.drain(..valid_up_to);
                self.pending_start_offset = Some(start_offset.saturating_add(valid_up_to as u64));
                DecodedUtf8Chunk {
                    start_offset: Some(start_offset),
                    mixed_read_provenance: had_pending && !text.is_empty(),
                    text,
                }
            }
            Err(_) => {
                let text = String::from_utf8_lossy(&self.pending).into_owned();
                self.pending.clear();
                self.pending_start_offset = None;
                DecodedUtf8Chunk {
                    start_offset: Some(start_offset),
                    mixed_read_provenance: had_pending && !text.is_empty(),
                    text,
                }
            }
        }
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn clear_pending(&mut self) {
        self.pending_source = None;
        self.pending.clear();
        self.pending_start_offset = None;
    }
}

#[cfg(test)]
#[path = "utf8_chunk_decoder_tests.rs"]
mod tests;

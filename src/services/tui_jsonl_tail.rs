use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// Lines in a bounded tail window. `window_covers_file` indicates whether the
/// window reached the start of the file as it was measured for this read.
pub(super) struct JsonlTailWindow {
    pub(super) lines: Vec<String>,
    pub(super) window_covers_file: bool,
}

pub(super) fn read_recent_jsonl_window(
    path: &Path,
    window_bytes: u64,
) -> io::Result<JsonlTailWindow> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(JsonlTailWindow {
                lines: Vec::new(),
                window_covers_file: true,
            });
        }
        Err(error) => return Err(error),
    };
    let len = file.metadata()?.len();
    read_jsonl_window_at_len(file, len, window_bytes)
}

pub(super) fn read_jsonl_window_at_len(
    mut file: File,
    len: u64,
    window_bytes: u64,
) -> io::Result<JsonlTailWindow> {
    let start = len.saturating_sub(window_bytes);
    if start > 0 {
        file.seek(SeekFrom::Start(start))?;
    }
    let mut buf = Vec::new();
    file.take(len - start).read_to_end(&mut buf)?;
    // Discard the partial first line before decoding because seeking may split UTF-8.
    let retained = if start > 0 && !buf.starts_with(b"\n") {
        &buf[buf
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(buf.len(), |i| i + 1)..]
    } else {
        &buf[..]
    };
    let text = std::str::from_utf8(retained)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let lines = text.lines().map(ToString::to_string).collect();
    Ok(JsonlTailWindow {
        lines,
        window_covers_file: start == 0,
    })
}

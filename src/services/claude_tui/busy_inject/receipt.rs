use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const OPEN: &str = "<pasted_content id=\"";
const CLOSE: &str = "</pasted_content id=\"";
const TOKEN_LEN: usize = 4;

pub fn exact(body: &str, expected: &str) -> bool {
    body == expected || pasted_inner(body) == Some(expected)
}

pub fn pasted_inner(body: &str) -> Option<&str> {
    unwrap_paste(body).or_else(|| {
        body.strip_prefix("\n\n")
            .and_then(|inner| inner.strip_suffix('\n'))
            .and_then(unwrap_paste)
    })
}

fn unwrap_paste(body: &str) -> Option<&str> {
    let (token, rest) = body.strip_prefix(OPEN)?.split_at_checked(TOKEN_LEN)?;
    if !token
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let inner = rest.strip_prefix("\">\n")?;
    inner.strip_suffix(&format!("\n{CLOSE}{token}\">"))
}

pub(crate) fn question_answer(record: &serde_json::Value) -> Option<&str> {
    let answers = record["toolUseResult"]["answers"].as_object()?;
    let mut texts = answers.values().filter_map(serde_json::Value::as_str);
    texts.find(|text| text.starts_with("[User: "))
}

static MIXED: Mutex<VecDeque<(PathBuf, String, String)>> = Mutex::new(VecDeque::new());
const MIXED_CAP: usize = 256;

pub(super) fn take_mixed(path: &Path, nonce: &str, text: &str) -> bool {
    use sha2::Digest;
    let digest = format!("{:x}", sha2::Sha256::digest(text.as_bytes()));
    let mut taken = MIXED.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some((_, owner, _)) = taken.iter().find(|(p, _, d)| p == path && *d == digest) {
        return owner == nonce;
    }
    if taken.len() >= MIXED_CAP {
        taken.pop_front();
    }
    taken.push_back((path.to_path_buf(), nonce.to_string(), digest));
    true
}

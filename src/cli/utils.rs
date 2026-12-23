pub(super) fn reply_error(value: &serde_json::Value, action: &str, status: u16) -> String {
    ["error", "message"]
        .iter()
        .find_map(|key| {
            value[*key]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map_or_else(|| format!("{action} failed ({status})"), str::to_owned)
}

pub(super) fn read_json(path: &str, action: &str) -> Result<serde_json::Value, String> {
    let text = match path {
        "-" => std::io::read_to_string(std::io::stdin()),
        path => std::fs::read_to_string(path),
    };
    let text = text.map_err(|error| format!("{action}: cannot read {path}: {error}"))?;
    serde_json::from_str(&text).map_err(|error| format!("{action}: {path} is not JSON: {error}"))
}

pub(super) fn encode_url_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[(byte >> 4) as usize]));
            encoded.push(char::from(HEX[(byte & 0x0f) as usize]));
        }
    }
    encoded
}

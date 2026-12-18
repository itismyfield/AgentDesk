#![no_main]

use adk_discord::services::discord::adk_session::parse_dispatch_id;
use libfuzzer_sys::fuzz_target;

fn observe(message: &str) {
    if let Some(id) = parse_dispatch_id(message) {
        assert!(
            !id.is_empty() && !id.chars().any(char::is_whitespace) && message.contains(id.as_str())
        );
    }
}

fuzz_target!(|input: &[u8]| {
    let message = String::from_utf8_lossy(input);
    observe(&message);
    let tag = "DISPATCH:";
    let prefix = &tag[..usize::from(input.first().copied().unwrap_or(0)) % (tag.len() + 1)];
    observe(&format!("합성 메시지\n\u{2003}{prefix}\t{message}\r\n"));
});

//! Terminal delivery custody reads for callers below Discord, through readers the runtime installs.

use std::sync::OnceLock;

/// The custody store's two read-only questions, supplied by `discord::terminal_delivery_custody`.
pub struct TerminalCustody {
    pub retains_channel: fn(u64) -> Result<bool, String>,
}

static READERS: OnceLock<TerminalCustody> = OnceLock::new();

/// Installs the custody store's readers beside the health registry; the first install wins.
pub fn install(readers: TerminalCustody) {
    let _ = READERS.set(readers);
}

/// Whether a retained episode may belong to `channel`; an uninstalled reader reads as an error.
pub(crate) fn retains_channel(channel: u64) -> Result<bool, String> {
    retains_channel_with(channel, READERS.get())
}

pub(crate) fn retains_channel_with(
    channel: u64,
    readers: Option<&TerminalCustody>,
) -> Result<bool, String> {
    let readers = readers.ok_or("terminal delivery custody reader not installed")?;
    (readers.retains_channel)(channel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_reader_does_not_clear_retained_delivery_custody() {
        assert_eq!(
            retains_channel_with(41, None),
            Err("terminal delivery custody reader not installed".into()),
        );
        let reader = TerminalCustody {
            retains_channel: |channel| Ok(channel == 41),
        };
        assert_eq!(retains_channel_with(41, Some(&reader)), Ok(true));
        assert_eq!(retains_channel_with(42, Some(&reader)), Ok(false));
    }
}

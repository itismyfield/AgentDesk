//! Boot custody leaves out a refused native attempt once another attempt executed its message.
use super::*;

/// The boot records custody preserves; a refused attempt whose message another attempt executed
/// has no input left to report.
pub fn boot_custody_records(path: &Path, provider: &str) -> Result<Vec<Value>, String> {
    native::boot_records(path, provider)
}

use std::path::Path;

pub(in crate::services::turn_orchestrator) fn read<T>(
    path: &Path,
    decode: impl FnOnce(&str) -> Result<T, String>,
) -> Result<Option<T>, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => decode(&raw)
            .map(Some)
            .map_err(|error| format!("parse {}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("read {}: {error}", path.display())),
    }
}

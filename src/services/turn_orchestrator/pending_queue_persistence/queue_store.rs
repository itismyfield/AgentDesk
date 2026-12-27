use std::path::Path;

pub(in crate::services::turn_orchestrator) fn read<T>(
    path: &Path,
    decode: impl FnOnce(&str) -> Result<T, String>,
) -> Result<Option<T>, String> {
    match crate::services::discord::runtime_store::durable_publish::read_queue(path) {
        Ok(raw) => decode(&raw)
            .map(Some)
            .map_err(|error| format!("parse {}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("read {}: {error}", path.display())),
    }
}

pub(in crate::services::turn_orchestrator) fn refuse_dispatch_marker(
    path: &std::path::Path,
) -> Result<(), String> {
    let marker = path.with_extension("dispatch");
    match std::fs::symlink_metadata(&marker) {
        Ok(_) => Err(format!("unsupported dispatch marker {}", marker.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("read {}: {error}", marker.display())),
    }
}

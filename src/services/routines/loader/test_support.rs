use anyhow::{Result, anyhow};
use std::path::Path;

use super::{
    LoadedRoutineScript, RoutineScriptLoader, load_single_routine_script_from_source, lock,
};

impl RoutineScriptLoader {
    pub fn load_script(&self, root: &Path, path: &Path) -> Result<String> {
        self.state
            .evaluation_attempts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let script = load_single_routine_script(root, path)?;
        tracing::debug!(
            routine_script = %script.script_ref,
            name = %script.name,
            file = %script.file.display(),
            version = %script.script_version,
            "loaded routine script"
        );
        let script_ref = script.script_ref.clone();
        lock(&self.state.scripts).insert(script_ref.clone(), script);
        Ok(script_ref)
    }

    pub fn load_dir(&self, root: &Path) -> Result<usize> {
        self.load_dirs(&[root.to_path_buf()])
    }
}

pub(super) fn load_single_routine_script(root: &Path, path: &Path) -> Result<LoadedRoutineScript> {
    let source = std::fs::read_to_string(path)
        .map_err(|e| anyhow!("read routine script {}: {e}", path.display()))?;
    load_single_routine_script_from_source(root, path, source)
}

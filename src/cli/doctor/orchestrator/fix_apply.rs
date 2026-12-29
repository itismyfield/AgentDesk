use super::FixAction;
use crate::config;
use std::path::Path;

fn ensure_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))
}

fn ensure_runtime_dirs() -> Result<String, String> {
    let root = config::runtime_root().ok_or("unable to determine runtime root")?;
    for dir in [
        &root,
        &root.join("config"),
        &root.join("logs"),
        &root.join("releases"),
        &crate::runtime_layout::credential_dir(&root),
    ] {
        ensure_dir(dir)?;
    }
    Ok(format!(
        "ensured runtime directories under {}",
        root.display()
    ))
}

pub(super) fn apply_safe_fixes(cfg: &config::Config) -> Vec<FixAction> {
    let layout = FixAction::from_result("runtime_layout", "Runtime Layout", ensure_runtime_dirs());
    let data = ensure_dir(&cfg.data.dir).map(|()| format!("ensured {}", cfg.data.dir.display()));
    vec![
        layout,
        FixAction::from_result("data_directory", "Data Directory", data),
    ]
}

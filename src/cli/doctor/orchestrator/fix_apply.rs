use std::fs;

use super::FixAction;
use crate::config;

pub(super) fn apply_safe_fixes(cfg: &config::Config) -> Vec<FixAction> {
    let mut actions = Vec::new();

    match crate::config::runtime_root() {
        Some(root) => {
            let dirs = [
                root.clone(),
                root.join("config"),
                root.join("logs"),
                root.join("releases"),
                crate::runtime_layout::credential_dir(&root),
            ];
            let mut failed = None;
            for dir in dirs {
                if let Err(e) = fs::create_dir_all(&dir) {
                    failed = Some(dir.display().to_string() + ": " + &e.to_string());
                    break;
                }
            }
            match failed {
                Some(detail) => {
                    actions.push(FixAction::fail("runtime_layout", "Runtime Layout", detail))
                }
                None => actions.push(FixAction::ok(
                    "runtime_layout",
                    "Runtime Layout",
                    "ensured runtime directories under ".to_string() + &root.display().to_string(),
                )),
            }
        }
        None => actions.push(FixAction::fail(
            "runtime_layout",
            "Runtime Layout",
            "unable to determine runtime root",
        )),
    }

    match fs::create_dir_all(&cfg.data.dir) {
        Ok(()) => actions.push(FixAction::ok(
            "data_directory",
            "Data Directory",
            "ensured ".to_string() + &cfg.data.dir.display().to_string(),
        )),
        Err(e) => actions.push(FixAction::fail(
            "data_directory",
            "Data Directory",
            cfg.data.dir.display().to_string() + ": " + &e.to_string(),
        )),
    }

    actions
}

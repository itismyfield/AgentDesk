use std::fs;

use super::{DoctorOptions, FixAction, stale_zero_byte_db_candidates};
use crate::config;
use crate::domain::fix_safety::FixSafety;

pub(super) fn apply_safe_fixes(cfg: &config::Config, options: &DoctorOptions) -> Vec<FixAction> {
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

    let db_path = cfg.data.dir.join(&cfg.data.db_name);
    if !options.repair_sqlite_cache {
        actions.push(FixAction::skipped(
            "db_schema",
            "DB Schema",
            "skipped SQLite schema repair at ".to_string() + &db_path.display().to_string(),
            FixSafety::ExplicitDbRepairRequired,
            "rerun with --fix --repair-sqlite-cache to allow SQLite schema mutation",
        ));
    } else {
        actions.push(
            FixAction::skipped(
                "db_schema",
                "DB Schema",
                "legacy SQLite schema repair retired at ".to_string()
                    + &db_path.display().to_string()
                    + "; Postgres is source-of-truth",
                FixSafety::ExplicitDbRepairRequired,
                "restore the retired cutover tooling from history only for an approved emergency re-cutover",
            )
            .with_safety_gate("explicit_db_repair_allowed"),
        );
    }

    if !options.repair_sqlite_cache {
        actions.push(FixAction::skipped(
            "stale_db_files",
            "Stale DB Files",
            "skipped stale SQLite cache cleanup",
            FixSafety::ExplicitDbRepairRequired,
            "rerun with --fix --repair-sqlite-cache to remove stale SQLite files",
        ));
        return actions;
    }

    match crate::config::runtime_root() {
        Some(root) => {
            let stale_paths = stale_zero_byte_db_candidates(&root, &db_path);
            if stale_paths.is_empty() {
                actions.push(
                    FixAction::ok(
                        "stale_db_files",
                        "Stale DB Files",
                        "no stale zero-byte DB files found".to_string(),
                    )
                    .with_safety_gate("explicit_db_repair_allowed"),
                );
            } else {
                let mut removed = Vec::new();
                let mut failed = None;
                for path in stale_paths {
                    match fs::remove_file(&path) {
                        Ok(()) => removed.push(path.display().to_string()),
                        Err(error) => {
                            failed = Some(path.display().to_string() + ": " + &error.to_string());
                            break;
                        }
                    }
                }
                match failed {
                    Some(detail) => {
                        actions.push(FixAction::fail("stale_db_files", "Stale DB Files", detail))
                    }
                    None => actions.push(
                        FixAction::ok(
                            "stale_db_files",
                            "Stale DB Files",
                            "removed ".to_string() + &removed.join(", "),
                        )
                        .with_safety_gate("explicit_db_repair_allowed"),
                    ),
                }
            }
        }
        None => actions.push(FixAction::fail(
            "stale_db_files",
            "Stale DB Files",
            "unable to determine runtime root",
        )),
    }

    actions
}

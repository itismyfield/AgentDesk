use std::path::PathBuf;

use super::{Check, CheckGroup, CheckTemplate};
use crate::config;
use serde_json::json;

const ROUTINE_SCRIPT_REGISTRATION_CHECK_ID: &str = "routine_scripts_registered";
const ROUTINE_SCRIPT_REGISTRATION_CHECK_NAME: &str = "Routine Scripts";

fn routine_script_registration_check(
    dirs: &[PathBuf],
    discovered_count: usize,
    unregistered: &[String],
) -> Check {
    let dirs_display = dirs
        .iter()
        .map(|dir| dir.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let registered_count = discovered_count.saturating_sub(unregistered.len());
    let tmpl = CheckTemplate::new(
        ROUTINE_SCRIPT_REGISTRATION_CHECK_ID,
        CheckGroup::Core,
        ROUTINE_SCRIPT_REGISTRATION_CHECK_NAME,
    )
    .with_subsystem("routines")
    .with_path(&dirs_display);
    if unregistered.is_empty() {
        return tmpl
            .ok(format!(
                "{dirs_display} — 스크립트 {discovered_count}개 모두 routines 테이블에 등록됨"
            ))
            .with_expected_actual(
                "every *.js under routines.dir has a routines row",
                format!("discovered={discovered_count} unregistered=0"),
            )
            .with_evidence(json!({
                "discovered": discovered_count,
                "registered": registered_count,
                "unregistered": [],
            }));
    }
    tmpl.warn(
        format!(
            "폴더에 있으나 미등록 {}개: {}",
            unregistered.len(),
            unregistered.join(", ")
        ),
        "routines.dir 의 *.js 가 routines 테이블에 attach 되지 않았습니다. POST /api/routines 로 등록하거나 파일을 제거하세요.",
    )
    .with_expected_actual(
        "every *.js under routines.dir has a routines row",
        format!(
            "discovered={discovered_count} unregistered={}",
            unregistered.len()
        ),
    )
    .with_evidence(json!({
        "discovered": discovered_count,
        "registered": registered_count,
        "unregistered": unregistered,
    }))
    .with_next_steps(vec![
        "curl -X POST http://127.0.0.1:<port>/api/routines -d '{\"script_ref\":\"<file.js>\", ...}'"
            .to_string(),
    ])
}

pub(super) fn check_routine_script_registration(cfg: &config::Config) -> Check {
    use crate::services::routines::{
        discover_routine_script_refs, registered_routine_script_refs,
        unregistered_routine_script_refs,
    };

    let dirs = cfg.routines.script_dirs();
    let dirs_display = dirs
        .iter()
        .map(|dir| dir.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let tmpl = CheckTemplate::new(
        ROUTINE_SCRIPT_REGISTRATION_CHECK_ID,
        CheckGroup::Core,
        ROUTINE_SCRIPT_REGISTRATION_CHECK_NAME,
    )
    .with_subsystem("routines")
    .with_path(&dirs_display);
    if !cfg.routines.enabled {
        return tmpl.ok("routines disabled").with_expected_actual(
            "routine registration check applies",
            "routines.enabled=false",
        );
    }
    if !crate::services::settings::startup::database_enabled(cfg) {
        return tmpl
            .ok("postgres disabled — registration check skipped")
            .with_expected_actual("routine registration check applies", "postgres disabled");
    }

    let discovered = discover_routine_script_refs(&dirs);
    if discovered.is_empty() {
        return routine_script_registration_check(&dirs, 0, &[]);
    }

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            return tmpl
                .warn(
                    format!("{dirs_display} — runtime init failed"),
                    "routines 테이블 조회용 async runtime 생성에 실패했습니다.",
                )
                .with_expected_actual(
                    "routine registration check runtime initializes",
                    format!("runtime build failed: {error}"),
                );
        }
    };
    let registered = runtime.block_on(async {
        match crate::services::settings::startup::connect(cfg).await {
            Ok(Some(pool)) => {
                let registered = registered_routine_script_refs(&pool).await;
                drop(pool);
                registered.map_err(|error| error.to_string())
            }
            Ok(None) => Err("postgres pool unavailable".to_string()),
            Err(error) => Err(error.to_string()),
        }
    });
    match registered {
        Ok(registered) => {
            let unregistered = unregistered_routine_script_refs(&discovered, &registered);
            routine_script_registration_check(&dirs, discovered.len(), &unregistered)
        }
        Err(error) => tmpl
            .warn(
                format!("{dirs_display} — routines 테이블 조회 실패"),
                "Postgres 연결 또는 routines 테이블 조회에 실패해 미등록 스크립트를 판정하지 못했습니다.",
            )
            .with_expected_actual("SELECT script_ref FROM routines succeeds", error),
    }
}

pub(super) fn check_data_dir(cfg: &config::Config) -> Check {
    let dir_display = cfg.data.dir.display().to_string();
    let tmpl = CheckTemplate::new("data_directory", CheckGroup::Core, "Data Directory")
        .with_path(&dir_display);
    if cfg.data.dir.exists() && cfg.data.dir.is_dir() {
        tmpl.ok(dir_display)
            .with_expected_actual("data directory exists", "data directory exists")
    } else {
        tmpl.fail(
            format!("{dir_display} — missing"),
            "agentdesk doctor --fix 로 data 디렉터리를 생성할 수 있습니다.",
        )
        .with_expected_actual("data directory exists", "data directory missing")
        .with_next_steps(vec!["agentdesk doctor --fix".to_string()])
    }
}

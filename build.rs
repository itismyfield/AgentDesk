use std::{env, fs, path::Path};

const ROOT_LIBTEST_GROUP_ENV: &str = "ADK_ROOT_LIBTEST_GROUP";

fn main() {
    configure_root_libtest_group();
    rerun_if_changed_recursively(Path::new("migrations/postgres"));
}

fn configure_root_libtest_group() {
    println!("cargo:rerun-if-env-changed={ROOT_LIBTEST_GROUP_ENV}");
    println!("cargo:rerun-if-changed=scripts/ci/root_libtest_groups.txt");

    let groups: Vec<_> = include_str!("scripts/ci/root_libtest_groups.txt")
        .lines()
        .collect();
    let selected = match env::var(ROOT_LIBTEST_GROUP_ENV) {
        Err(env::VarError::NotPresent) => None,
        Ok(group) if groups.contains(&group.as_str()) => Some(group),
        _ => panic!(
            "{ROOT_LIBTEST_GROUP_ENV} must be one of {}",
            groups.join(", ")
        ),
    };

    for group in groups {
        let cfg = format!("adk_omit_root_libtest_{group}");
        println!("cargo:rustc-check-cfg=cfg({cfg})");
        if selected
            .as_deref()
            .is_some_and(|selected| selected != group)
        {
            println!("cargo:rustc-cfg={cfg}");
        }
    }
}

fn rerun_if_changed_recursively(path: &Path) {
    println!("cargo:rerun-if-changed={}", path.display());

    let Ok(entries) = fs::read_dir(path) else {
        return;
    };

    for entry in entries.flatten() {
        let child_path = entry.path();
        if child_path.is_dir() {
            rerun_if_changed_recursively(&child_path);
        } else {
            println!("cargo:rerun-if-changed={}", child_path.display());
        }
    }
}

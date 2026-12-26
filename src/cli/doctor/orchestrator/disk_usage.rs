use super::{Check, CheckGroup, CheckTemplate};
use serde_json::json;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

const DISK_WARN_BYTES: u64 = 30 * 1024 * 1024 * 1024;
const DISK_FAIL_BYTES: u64 = 80 * 1024 * 1024 * 1024;
const DISK_USAGE_EXCLUDED_ROOT_CHILDREN: &[&str] = &["workspaces", "worktrees"];
const DISK_SCAN_WORKERS: usize = 8;

fn list_dir(path: &Path) -> io::Result<(u64, Vec<PathBuf>)> {
    let (mut bytes, mut dirs) = (0u64, Vec::new());
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => dirs.push(entry.path()),
            Ok(kind) if kind.is_file() => {
                bytes = bytes.saturating_add(entry.metadata().map_or(0, |m| m.len()))
            }
            _ => {}
        }
    }
    Ok((bytes, dirs))
}

type Children = Vec<(String, u64)>;

fn scan_root(path: &Path) -> io::Result<(u64, Children)> {
    let (mut children, mut pending) = (Vec::new(), Vec::new());
    let root = fs::symlink_metadata(path)?;
    if !root.is_dir() {
        let bytes = if root.is_file() { root.len() } else { 0 };
        return Ok((bytes, children));
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        match entry.metadata() {
            Ok(metadata) if metadata.is_dir() => {
                pending.push((children.len(), entry.path()));
                children.push((name, 0));
            }
            Ok(metadata) if metadata.is_file() => children.push((name, metadata.len())),
            _ => {}
        }
    }
    while !pending.is_empty() {
        let next = AtomicUsize::new(0);
        let scan = || {
            let mut found = Vec::new();
            while let Some((child, dir)) = pending.get(next.fetch_add(1, Ordering::Relaxed)) {
                let (bytes, dirs) = list_dir(dir).unwrap_or_default();
                found.push((*child, bytes, dirs));
            }
            found
        };
        let found = std::thread::scope(|scope| {
            let workers = [(); DISK_SCAN_WORKERS].map(|()| scope.spawn(scan));
            workers.map(|worker| worker.join().expect("disk scan worker"))
        });
        pending = Vec::new();
        for (child, bytes, dirs) in found.into_iter().flatten() {
            children[child].1 = children[child].1.saturating_add(bytes);
            pending.extend(dirs.into_iter().map(|dir| (child, dir)));
        }
    }
    let raw = children
        .iter()
        .fold(0u64, |n, (_, size)| n.saturating_add(*size));
    Ok((raw, children))
}

pub(super) fn check_disk_usage() -> Check {
    let base = CheckTemplate::new("disk_usage", CheckGroup::Core, "Disk Usage");
    match crate::config::runtime_root() {
        Some(path) if !path.exists() => base
            .with_path(path.display().to_string())
            .warn(
                format!("{} — runtime root missing", path.display()),
                "you can create the default runtime directory with agentdesk doctor --fix.",
            )
            .with_expected_actual(
                "runtime root exists for disk usage scan",
                "runtime root missing",
            )
            .with_next_steps(vec!["agentdesk doctor --fix".to_string()]),
        Some(path) => {
            let tmpl = base.with_path(path.display().to_string());
            match scan_root(&path) {
                Ok((raw, mut children)) => {
                    let excluded = |name: &str| DISK_USAGE_EXCLUDED_ROOT_CHILDREN.contains(&name);
                    let excluded_bytes = children
                        .iter()
                        .filter(|(name, _)| excluded(name))
                        .fold(0u64, |n, (_, size)| n.saturating_add(*size));
                    let total = raw.saturating_sub(excluded_bytes);
                    let mb = |bytes: u64| bytes as f64 / 1_048_576.0;
                    let actual = format!("{:.1} MB", mb(total));
                    children.sort_by(|left, right| right.1.cmp(&left.1));
                    let top_children = children
                        .into_iter()
                        .take(5)
                        .map(|(name, size)| {
                            json!({
                                "name": name,
                                "mb": mb(size),
                                "excluded_from_threshold": excluded(&name)
                            })
                        })
                        .collect::<Vec<_>>();
                    let measured = tmpl.with_evidence(json!({
                        "runtime_root": path.display().to_string(),
                        "total_bytes": total,
                        "raw_total_bytes": raw,
                        "excluded_bytes": excluded_bytes,
                        "excluded_root_children": DISK_USAGE_EXCLUDED_ROOT_CHILDREN,
                        "warn_threshold_bytes": DISK_WARN_BYTES,
                        "fail_threshold_bytes": DISK_FAIL_BYTES,
                        "top_children": top_children
                    }));
                    let root = path.display();
                    let detail = if excluded_bytes > 0 {
                        let excluded_mb = mb(excluded_bytes);
                        format!(
                            "{actual} operational usage in {root} ({excluded_mb:.1} MB excluded: workspaces/worktrees)"
                        )
                    } else {
                        format!("{actual} recursively in {root}")
                    };
                    let over_limit = |check: Check, limit: u64| {
                        check
                            .with_expected_actual(format!("< {:.1} MB", mb(limit)), &actual)
                            .with_next_steps(vec![format!("du -sh {root}/*")])
                    };
                    if total >= DISK_FAIL_BYTES {
                        let guidance = "runtime root disk usage exceeded failure threshold; inspect large child directories before deleting anything.";
                        over_limit(measured.fail(detail, guidance), DISK_FAIL_BYTES)
                    } else if total >= DISK_WARN_BYTES {
                        let guidance = "runtime root disk usage is above warning threshold; review generated logs/artifacts.";
                        over_limit(measured.warn(detail, guidance), DISK_WARN_BYTES)
                    } else {
                        measured
                            .ok(detail)
                            .with_expected_actual("disk usage below threshold", actual)
                    }
                }
                Err(e) => tmpl
                    .warn(
                        format!("{} — unreadable ({e})", path.display()),
                        "runtime root 권한을 확인하세요.",
                    )
                    .with_expected_actual(
                        "runtime root readable",
                        format!("runtime root unreadable: {e}"),
                    )
                    .with_next_steps(vec![format!("ls -la {}", path.display())]),
            }
        }
        None => base
            .fail(
                "cannot determine runtime root",
                "check AGENTDESK_ROOT_DIR or the default ~/.adk/release path.",
            )
            .with_expected_actual(
                "runtime root path resolvable",
                "runtime root path unresolved",
            ),
    }
}

#[cfg(test)]
mod tests {
    use super::super::CheckStatus;
    use super::*;

    #[test]
    fn disk_usage_excludes_workspaces_only_from_thresholds() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
        for (dir, size) in [("runtime", 1), ("runtime/a/b", 3), ("workspaces", 7)] {
            let path = temp.path().join(dir);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("data"), vec![0; size]).unwrap();
        }

        let check = check_disk_usage();
        let evidence = check.evidence.unwrap();
        assert_eq!(evidence["total_bytes"], 4);
        assert_eq!(evidence["raw_total_bytes"], 11);
        assert_eq!(evidence["excluded_bytes"], 7);
        let children = evidence["top_children"].as_array().unwrap();
        assert_eq!(children.len(), 2);
        assert_eq!(children[0]["name"], "workspaces");
        assert_eq!(children[0]["excluded_from_threshold"], true);
        assert_eq!(children[1]["name"], "runtime");
        assert_eq!(children[1]["excluded_from_threshold"], false);
        assert!(check.detail.contains("MB excluded"));
    }

    #[test]
    fn disk_usage_warns_for_large_regular_file_root() {
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len(DISK_WARN_BYTES).unwrap();
        let _guard = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", file.path());
        let check = check_disk_usage();
        assert_eq!(check.status, CheckStatus::Warn);
        let evidence = check.evidence.unwrap();
        assert_eq!(evidence["total_bytes"], DISK_WARN_BYTES);
        assert_eq!(evidence["raw_total_bytes"], DISK_WARN_BYTES);
        assert_eq!(evidence["top_children"], json!([]));
    }
}

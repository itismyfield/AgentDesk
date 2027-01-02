use crate::services::session_host::{
    TmuxSourceAuthority, resolve_session_temp_path, session_temp_path, with_tmux_source_authority,
};
use std::io::Write;

pub fn read_generation_file_mtime_ns(tmux_session_name: &str) -> i64 {
    let Some(path) = resolve_session_temp_path(tmux_session_name, "generation") else {
        return 0;
    };
    let Ok(meta) = std::fs::metadata(&path) else {
        return 0;
    };
    let Ok(modified) = meta.modified() else {
        return 0;
    };
    modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_nanos()).ok())
        .unwrap_or(0)
}

pub const SPAWN_NONCE_SUFFIX: &str = "spawn_nonce";

const GENERATION_MTIME_BUMP_STEPS_NS: &[i64] = &[
    1,
    1_000,
    1_000_000,
    1_000_000_000,
    2_000_000_000,
    4_000_000_000,
    8_000_000_000,
];

fn generation_marker_mtime_ns(file: &std::fs::File) -> std::io::Result<i64> {
    let modified = file.metadata()?.modified()?;
    modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
        .ok_or_else(|| std::io::Error::other("generation marker mtime is out of range"))
}

fn bump_generation_mtime_past_previous(
    file: &std::fs::File,
    previous_ns: i64,
    observed_ns: i64,
    tmux_session_name: &str,
) -> i64 {
    let mut current_ns = observed_ns;
    let mut failure = None;

    for step_ns in GENERATION_MTIME_BUMP_STEPS_NS.iter().copied() {
        let Some(target_ns) = previous_ns
            .checked_add(step_ns)
            .and_then(|target_ns| u64::try_from(target_ns).ok())
        else {
            failure = Some(format!("bump target for +{step_ns}ns is out of range"));
            break;
        };
        let target = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(target_ns);
        if let Err(error) = file.set_times(std::fs::FileTimes::new().set_modified(target)) {
            failure = Some(format!("set_times(+{step_ns}ns) failed: {error}"));
            break;
        }
        match generation_marker_mtime_ns(file) {
            Ok(mtime_ns) => {
                current_ns = mtime_ns;
                if mtime_ns > previous_ns {
                    return mtime_ns;
                }
            }
            Err(error) => {
                failure = Some(format!("re-reading the +{step_ns}ns bump failed: {error}"));
                break;
            }
        }
    }

    let detail = failure.unwrap_or_else(|| {
        format!(
            "every bump step up to +{}ns was truncated back onto the previous mtime",
            GENERATION_MTIME_BUMP_STEPS_NS.last().copied().unwrap_or(0)
        )
    });
    tracing::warn!(
        "generation marker mtime uniqueness unproven for {tmux_session_name} \
         (previous={previous_ns}, publishing={current_ns}, {detail}); spawn continues"
    );
    current_ns
}

fn stamp_session_generation_marker_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    tmux_session_name: &str,
) -> Option<i64> {
    let generation = crate::services::runtime_store::process_generation();
    let path = session_temp_path(tmux_session_name, "generation");
    let tmp_path = format!(
        "{path}.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let previous_mtime_ns = read_generation_file_mtime_ns(tmux_session_name);

    let stamp = || -> std::io::Result<i64> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(generation.to_string().as_bytes())?;
        let mut modified_ns = generation_marker_mtime_ns(&file)?;
        if previous_mtime_ns != 0 && modified_ns <= previous_mtime_ns {
            modified_ns = bump_generation_mtime_past_previous(
                &file,
                previous_mtime_ns,
                modified_ns,
                tmux_session_name,
            );
        }
        drop(file);
        authority.invalidate();
        std::fs::rename(&tmp_path, &path)?;
        Ok(modified_ns)
    };

    match stamp() {
        Ok(modified_ns) => Some(modified_ns),
        Err(error) => {
            let _ = std::fs::remove_file(&tmp_path);
            tracing::warn!("failed to stamp generation marker for {tmux_session_name}: {error}");
            None
        }
    }
}

pub fn stamp_spawn_markers(
    tmux_session_name: &str,
    prepared: Option<&crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation>,
) -> std::io::Result<String> {
    with_tmux_source_authority(tmux_session_name, |authority| {
        if let Some(prepared) = prepared {
            prepared.validate(tmux_session_name)?;
        }
        let _ =
            stamp_session_generation_marker_under_source_authority(authority, tmux_session_name);
        let nonce = prepared
            .map(|p| p.context.execution_nonce.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
        write_spawn_nonce_value(authority, tmux_session_name, nonce)
    })
}

#[cfg(any(test, feature = "test-support"))]
pub fn write_spawn_nonce(tmux_session_name: &str) -> std::io::Result<String> {
    with_tmux_source_authority(tmux_session_name, |authority| {
        write_spawn_nonce_value(
            authority,
            tmux_session_name,
            uuid::Uuid::new_v4().simple().to_string(),
        )
    })
}

fn write_spawn_nonce_value(
    authority: &TmuxSourceAuthority<'_>,
    tmux_session_name: &str,
    nonce: String,
) -> std::io::Result<String> {
    let path = session_temp_path(tmux_session_name, SPAWN_NONCE_SUFFIX);
    let tmp_path = format!("{path}.tmp.{}", std::process::id());

    let changed = std::fs::read(&path).ok().as_deref() != Some(nonce.as_bytes());
    let write_then_rename = || -> std::io::Result<()> {
        std::fs::write(&tmp_path, nonce.as_bytes())?;
        if changed {
            authority.invalidate();
        }
        std::fs::rename(&tmp_path, &path)
    };

    if let Err(e) = write_then_rename() {
        let _ = std::fs::remove_file(&tmp_path);
        if std::fs::symlink_metadata(&path).is_ok() {
            authority.invalidate();
        }
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(nonce)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn spawn_markers_use_common_atomic_write_and_fail_closed_on_rename_fault() {
        let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let session = format!("AgentDesk-spawn-marker-{}", uuid::Uuid::new_v4().simple());
        let nonce_path = PathBuf::from(session_temp_path(&session, SPAWN_NONCE_SUFFIX));
        let gen_path = PathBuf::from(session_temp_path(&session, "generation"));

        let first = stamp_spawn_markers(&session, None).unwrap();
        assert_eq!(std::fs::read_to_string(&nonce_path).unwrap(), first);
        let first_mtime = read_generation_file_mtime_ns(&session);
        assert_ne!(first_mtime, 0);

        let second = stamp_spawn_markers(&session, None).unwrap();
        assert_ne!(second, first);
        assert!(read_generation_file_mtime_ns(&session) > first_mtime);

        let fault = crate::domain::atomic_write::rename_fault::Armed::new(&nonce_path);
        let err = write_spawn_nonce(&session);
        assert!(err.is_err(), "rename fault must fail spawn nonce write");
        assert_eq!(fault.evidence().0, 1);
        drop(fault);

        assert!(
            !nonce_path.exists(),
            "failed spawn nonce write must fail closed by removing stale nonce"
        );
        let parent = nonce_path.parent().unwrap();
        let leftover_tmp = std::fs::read_dir(parent)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().contains(".tmp"));
        assert!(
            !leftover_tmp,
            "no temp files should remain after rename fault"
        );

        let gen_fault = crate::domain::atomic_write::rename_fault::Armed::new(&gen_path);
        let _ = stamp_spawn_markers(&session, None).unwrap();
        assert_eq!(gen_fault.evidence().0, 1);
        drop(gen_fault);
    }
}

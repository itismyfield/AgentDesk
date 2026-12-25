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

#[cfg(any(test, feature = "test-support"))]
pub type GenerationStampBeforeCreateHook = std::sync::Arc<dyn Fn() + Send + Sync + 'static>;
#[cfg(any(test, feature = "test-support"))]
static GENERATION_STAMP_BEFORE_CREATE_HOOK: std::sync::LazyLock<
    std::sync::Mutex<Option<GenerationStampBeforeCreateHook>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

#[cfg(any(test, feature = "test-support"))]
fn run_generation_stamp_before_create_hook_for_tests() {
    let hook = GENERATION_STAMP_BEFORE_CREATE_HOOK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(any(test, feature = "test-support"))]
pub type GenerationStampAfterCreateHook = std::sync::Arc<dyn Fn(&str) + Send + Sync + 'static>;
#[cfg(any(test, feature = "test-support"))]
static GENERATION_STAMP_AFTER_CREATE_HOOK: std::sync::LazyLock<
    std::sync::Mutex<Option<GenerationStampAfterCreateHook>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

#[cfg(any(test, feature = "test-support"))]
fn run_generation_stamp_after_create_hook_for_tests(tmp_path: &str) {
    let hook = GENERATION_STAMP_AFTER_CREATE_HOOK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    if let Some(hook) = hook {
        hook(tmp_path);
    }
}

const GENERATION_MTIME_BUMP_STEPS_NS: &[i64] = &[
    1,
    1_000,
    1_000_000,
    1_000_000_000,
    2_000_000_000,
    4_000_000_000,
    8_000_000_000,
];

#[cfg(any(test, feature = "test-support"))]
static GENERATION_MTIME_BUMP_STEPS_OVERRIDE: std::sync::LazyLock<
    std::sync::Mutex<Option<Vec<i64>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

fn generation_mtime_bump_steps_ns() -> Vec<i64> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(steps) = GENERATION_MTIME_BUMP_STEPS_OVERRIDE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
    {
        return steps;
    }
    GENERATION_MTIME_BUMP_STEPS_NS.to_vec()
}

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
    let steps_ns = generation_mtime_bump_steps_ns();
    let mut current_ns = observed_ns;
    let mut failure = None;

    for step_ns in steps_ns.iter().copied() {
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
            steps_ns.last().copied().unwrap_or(0)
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
    let generation = crate::services::discord::runtime_store::process_generation();
    let path = session_temp_path(tmux_session_name, "generation");
    let tmp_path = format!(
        "{path}.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let previous_mtime_ns = read_generation_file_mtime_ns(tmux_session_name);

    #[cfg(any(test, feature = "test-support"))]
    run_generation_stamp_before_create_hook_for_tests();

    let stamp = || -> std::io::Result<i64> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(generation.to_string().as_bytes())?;
        #[cfg(any(test, feature = "test-support"))]
        run_generation_stamp_after_create_hook_for_tests(&tmp_path);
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

#[cfg(any(test, feature = "test-support"))]
pub type SpawnMarkersAfterGenerationHook = std::sync::Arc<dyn Fn() + Send + Sync + 'static>;
#[cfg(any(test, feature = "test-support"))]
static SPAWN_MARKERS_AFTER_GENERATION_HOOK: std::sync::LazyLock<
    std::sync::Mutex<Option<SpawnMarkersAfterGenerationHook>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

#[cfg(any(test, feature = "test-support"))]
fn run_spawn_markers_after_generation_hook_for_tests() {
    let hook = SPAWN_MARKERS_AFTER_GENERATION_HOOK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    if let Some(hook) = hook {
        hook();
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
        #[cfg(any(test, feature = "test-support"))]
        run_spawn_markers_after_generation_hook_for_tests();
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

#[cfg(any(test, feature = "test-support"))]
pub fn set_generation_before_create_hook(hook: Option<GenerationStampBeforeCreateHook>) {
    *GENERATION_STAMP_BEFORE_CREATE_HOOK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = hook;
}

#[cfg(any(test, feature = "test-support"))]
pub fn set_generation_after_create_hook(hook: Option<GenerationStampAfterCreateHook>) {
    *GENERATION_STAMP_AFTER_CREATE_HOOK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = hook;
}

#[cfg(any(test, feature = "test-support"))]
pub fn set_generation_mtime_bump_steps(steps_ns: Option<Vec<i64>>) {
    *GENERATION_MTIME_BUMP_STEPS_OVERRIDE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = steps_ns;
}

#[cfg(any(test, feature = "test-support"))]
pub fn set_spawn_after_generation_hook(hook: Option<SpawnMarkersAfterGenerationHook>) {
    *SPAWN_MARKERS_AFTER_GENERATION_HOOK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = hook;
}

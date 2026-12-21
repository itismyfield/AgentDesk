//! Final provider executable selection and provenance.
use super::*;

pub(super) fn finalize_resolution(
    requested_binary: String,
    resolved_path: PathBuf,
    source: String,
    attempts: Vec<String>,
) -> BinaryResolution {
    // The stock npm batch shim adds cmd.exe's 8191-character limit to every
    // prompt. Resolve the executable from that same installation on Windows;
    // explicit registry/env launchers retain their operator-defined semantics.
    #[cfg(windows)]
    let resolved_path = if requested_binary == "codex"
        && matches!(
            source.as_str(),
            "current_path" | "login_shell_path" | "fallback_path"
        ) {
        windows_codex::native_from_npm_shim(&resolved_path, std::env::consts::ARCH)
            .unwrap_or(resolved_path)
    } else {
        resolved_path
    };
    // Launches pair this program with current_dir, so a relative PATH hit is anchored to our cwd.
    let resolved_path = if resolved_path.is_relative() {
        match std::path::absolute(&resolved_path) {
            Ok(path) => path,
            Err(error) => {
                return unresolved_provider_binary(
                    requested_binary,
                    attempts,
                    &format!("cwd_unavailable:{error}"),
                );
            }
        }
    } else {
        resolved_path
    };
    let canonical_path = std::fs::canonicalize(&resolved_path).ok();
    BinaryResolution {
        requested_binary,
        resolved_path: Some(resolved_path.to_string_lossy().to_string()),
        canonical_path: canonical_path
            .as_ref()
            .map(|path| path.to_string_lossy().to_string()),
        source: Some(source),
        attempts,
        failure_kind: None,
        exec_path: build_exec_path(&resolved_path, canonical_path.as_deref()),
    }
}

/// Finalize a provider-specific fallback hit exactly like a PATH or override hit.
pub(crate) fn finalize_fallback_resolution(
    unresolved: BinaryResolution,
    path: PathBuf,
    source: &str,
) -> BinaryResolution {
    let mut attempts = unresolved.attempts;
    attempts.push(format!("{source}=found:{}", path.display()));
    finalize_resolution(
        unresolved.requested_binary,
        path,
        source.to_string(),
        attempts,
    )
}

/// Launch candidates in preference order, never empty: an unresolved provider is one entry
/// carrying its failure kind.
pub(super) fn resolve_provider_binary_set(provider: &str) -> Vec<BinaryResolution> {
    if !crate::config::test_instance::environment::provider_resolution_allowed(provider)
        .unwrap_or(false)
    {
        return vec![unresolved_provider_binary(
            normalize_name(provider),
            Vec::new(),
            "test_instance_provider_disabled",
        )];
    }
    match active_provider_context(provider).and_then(|ctx| registry_resolution(&ctx)) {
        Some(resolution) => vec![resolution],
        None => scan_provider_binaries(provider),
    }
}

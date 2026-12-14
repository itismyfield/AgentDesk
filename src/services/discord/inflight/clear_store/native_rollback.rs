use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

use crate::services::discord::{
    inflight::{self, InflightEpisodePin, InflightTurnState, PersistedHostLocator},
    runtime_store::durable_publish::{FlushStatus, flush_chain_before_publish},
};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::native_settlement::EffectConfirmation;

fn with_paths<T>(
    base: &Path,
    row: &InflightTurnState,
    effect: blake3::Hash,
    body: impl FnOnce(&ProviderKind, &Path, &Path) -> Result<T, String>,
) -> Result<T, String> {
    let provider = row
        .provider_kind()
        .ok_or("native projection provider missing")?;
    let path = inflight::inflight_state_path(
        &base.join("runtime/discord_inflight"),
        &provider,
        row.channel_id,
    );
    if !path
        .parent()
        .is_some_and(|parent| parent.canonicalize().as_deref().ok() == Some(parent))
    {
        return Err("unverified_directory".into());
    }
    let _lock = inflight::lock_inflight_state_path(&path)?;
    let retired = path.with_extension(format!("json.{}.retiring", effect.to_hex()));
    body(&provider, &path, &retired)
}

fn read(path: &Path) -> io::Result<(InflightTurnState, File)> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "projection is not a regular file",
        ));
    }
    let mut raw = String::new();
    file.read_to_string(&mut raw)?;
    if inflight::raw_before_start_receipt(&raw) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "start_receipt"));
    }
    let row = inflight::finalizer_identity::parse_inflight_state_content(&raw)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok((row, file))
}

fn ordered(row: &InflightTurnState) -> Option<(u64, i64, u64, u64)> {
    if row.rebind_origin
        || row.channel_id == 0
        || row.effective_finalizer_turn_id() == 0
        || row.born_generation == 0
        || row.save_generation == 0
        || row.updated_at.is_empty()
        || row.runtime_kind_unknown_on_disk
        || matches!(row.host_locator, Some(PersistedHostLocator::Unknown(_)))
        || [&row.turn_nonce, &row.hosted_execution_nonce]
            .into_iter()
            .any(|nonce| nonce.as_ref().is_none_or(|nonce| nonce.trim().is_empty()))
    {
        return None;
    }
    Some((
        row.born_generation,
        inflight::parse_started_at_unix(&row.started_at)?,
        row.user_msg_id,
        row.save_generation,
    ))
}

fn same_row(expected: &InflightTurnState, current: &InflightTurnState) -> bool {
    !current.runtime_kind_unknown_on_disk
        && serde_json::to_value(expected).is_ok_and(|expected| {
            serde_json::to_value(current).is_ok_and(|current| current == expected)
        })
}

fn flush(base: &Path, path: &Path) -> Result<(), String> {
    match flush_chain_before_publish(base, path) {
        FlushStatus::Flushed => Ok(()),
        status => Err(format!("native projection parent durability: {status:?}")),
    }
}

pub(in crate::services::discord) fn stage(
    base: &Path,
    expected: &InflightTurnState,
    effect: blake3::Hash,
) -> Result<EffectConfirmation, String> {
    with_paths(base, expected, effect, |provider, path, retired| {
        let ((row, file), staged) = match read(path) {
            Ok(row) => (row, false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                (read(retired).map_err(|error| error.to_string())?, true)
            }
            Err(error) => return Err(error.to_string()),
        };
        let (Some(prior), Some(current)) = (ordered(expected), ordered(&row)) else {
            return Err("unverified_identity".into());
        };
        if row.provider != expected.provider || row.channel_id != expected.channel_id {
            return Err("unverified_identity".into());
        }
        if row.turn_nonce != expected.turn_nonce {
            if staged || current <= prior {
                return Err("unproven_successor".into());
            }
            file.sync_all().map_err(|error| error.to_string())?;
            flush(base, path)?;
            return Ok(EffectConfirmation::ProjectionSuperseded);
        }
        if row.restart_mode.is_some()
            && !row.drain_before(crate::services::discord::runtime_store::process_generation())
        {
            return Err("planned_restart".into());
        }
        if row.hosted_execution_nonce != expected.hosted_execution_nonce
            || row.session_key != expected.session_key
            || row.hosted_record_id != expected.hosted_record_id
            || row.host_locator != expected.host_locator
            || !row.pending_circuit_evidence.is_empty()
        {
            return Err("native_runtime_changed".into());
        }
        if !same_row(expected, &row) {
            return Err("retired_projection_changed".into());
        }
        file.sync_all().map_err(|error| error.to_string())?;
        if !staged {
            if !matches!(fs::symlink_metadata(retired), Err(error) if error.kind() == io::ErrorKind::NotFound)
            {
                return Err("native projection retirement name already exists".into());
            }
            inflight::log_inflight_remove(
                provider,
                row.channel_id,
                row.user_msg_id,
                "native_projection_retirement",
                path,
            );
            super::rename_locked_row(path, retired).map_err(|error| error.to_string())?;
        }
        flush(base, path)?;
        inflight::row_removed::removed(path, Some(InflightEpisodePin::from_state(&row)));
        Ok(EffectConfirmation::ProjectionRetired)
    })
}

pub(in crate::services::discord) fn discard(
    base: &Path,
    expected: &InflightTurnState,
    effect: blake3::Hash,
) -> Result<(), String> {
    with_paths(base, expected, effect, |_, path, retired| {
        match read(retired) {
            Ok((row, _)) if same_row(expected, &row) => {
                super::unlink_locked_row(retired).map_err(|error| error.to_string())?;
            }
            Ok(_) => return Err("retired projection does not match its committed effect".into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        flush(base, path)
    })
}

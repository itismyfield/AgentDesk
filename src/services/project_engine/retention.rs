use std::collections::BTreeMap;
use std::time::Duration;

use sqlx::PgPool;

use crate::db::projects::artifacts;
use crate::runtime_layout::remove_file_if_present;

const KEPT_DAYS: u32 = 14;

pub async fn sweep(pool: PgPool) -> anyhow::Result<()> {
    let Some(root) = crate::config::runtime_root() else {
        return Ok(());
    };
    artifacts::forget(&pool, KEPT_DAYS as i32).await?;
    let mut old = BTreeMap::new();
    for dir in ["artifacts", "project-runs"] {
        let listed = std::fs::read_dir(root.join(dir)).into_iter().flatten();
        for file in listed.flatten() {
            let changed = file.metadata().and_then(|by| by.modified());
            let age = changed.ok().and_then(|at| at.elapsed().ok());
            if age.is_some_and(|age| age > Duration::from_secs(86_400) * KEPT_DAYS) {
                let name = file.file_name().to_string_lossy().into_owned();
                old.insert(format!("sha256:{name}"), file.path());
            }
        }
    }
    let hashes: Vec<_> = old.keys().cloned().collect();
    for hash in artifacts::known(&pool, &hashes).await? {
        old.remove(&hash);
    }
    for path in old.values() {
        remove_file_if_present(path)?;
    }
    Ok(())
}

use super::store::ReadError;
use super::uploads::Upload;

#[derive(Debug)]
pub struct MaterializedUploads {
    pub records: Vec<String>,
    files: Vec<MaterializedFile>,
    _directory: Option<super::temporary::Directory>,
}

#[derive(Debug)]
struct MaterializedFile {
    record: usize,
    path: std::path::PathBuf,
    filename: String,
    len: usize,
}

impl MaterializedFile {
    fn upload_record(&self, path: &std::path::Path) -> String {
        format!(
            "[File uploaded] {} → {} ({} bytes)",
            serde_json::json!(self.filename),
            path.display(),
            self.len
        )
    }
}

impl MaterializedUploads {
    pub fn has_materialized_files(&self) -> bool {
        !self.files.is_empty()
    }

    pub fn copy_into(mut self, directory: &std::path::Path) -> Result<Vec<String>, String> {
        if self.files.is_empty() {
            return Ok(self.records);
        }
        std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        for file in self.files {
            let name = file.path.file_name().ok_or("attachment filename missing")?;
            let target = directory.join(format!(
                "{}_{}",
                uuid::Uuid::new_v4().simple(),
                name.to_string_lossy()
            ));
            let copied = std::fs::copy(&file.path, &target).map_err(|error| error.to_string())?;
            if copied != file.len as u64 {
                return Err("attachment copy length mismatch".into());
            }
            self.records[file.record] = file.upload_record(&target);
        }
        Ok(self.records)
    }

    #[cfg(test)]
    pub(crate) fn test_bundle(filename: &str, bytes: &[u8]) -> Self {
        let directory = super::temporary::Directory::new().expect("temporary bundle directory");
        let path = directory.path().join("0-fixture.txt");
        std::fs::write(&path, bytes).expect("temporary bundle bytes");
        let file = MaterializedFile {
            record: 0,
            path,
            filename: filename.into(),
            len: bytes.len(),
        };
        Self {
            records: vec![file.upload_record(&file.path)],
            files: vec![file],
            _directory: Some(directory),
        }
    }
}

pub(crate) fn is_channel_upload(channel: u64, path: &std::path::Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let named = |path: &std::path::Path, prefix: &str| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(prefix))
    };
    crate::services::runtime_store::discord_uploads_root()
        .is_some_and(|root| parent == root.join(channel.to_string()))
        || super::temporary::root().is_ok_and(|root| parent.parent() == Some(root.as_path()))
            && named(parent, "bundle-")
            && named(path, &format!("{channel}-"))
}

pub async fn prepare(
    uploads: &[Upload],
    pool: Option<&sqlx::PgPool>,
) -> Result<MaterializedUploads, ReadError> {
    use ReadError::{Rejected, Temporary};
    if uploads.len() > super::store::MAX_FILES {
        return Err(Rejected("too many upload references".into()));
    }
    let mut bundles = Vec::new();
    let mut total = 0;
    for upload in uploads {
        let bundle = match upload {
            Upload::Local(_) => continue,
            Upload::Bundle(reference) => {
                let pool =
                    pool.ok_or_else(|| Temporary("attachment storage unavailable".into()))?;
                super::store::load(pool, reference).await?
            }
            Upload::Staged(reference) => super::staged::load(reference.clone()).await?,
        };
        total += bundle.as_bundle().byte_len();
        if total > super::store::MAX_BUNDLE_BYTES {
            return Err(Rejected("merged attachments exceed 24 MiB".into()));
        }
        bundles.push(bundle);
    }
    let uploads = uploads.to_vec();
    tokio::task::spawn_blocking(move || {
        let directory = if bundles.is_empty() {
            None
        } else {
            Some(super::temporary::Directory::new().map_err(|e| Temporary(e.to_string()))?)
        };
        let mut records = Vec::new();
        let mut files = Vec::new();
        let mut bundles = bundles.into_iter();
        for upload in uploads {
            match upload {
                Upload::Local(record) => records.push(record),
                Upload::Bundle(_) | Upload::Staged(_) => {
                    let bundle = bundles
                        .next()
                        .ok_or_else(|| Rejected("attachment preparation mismatch".into()))?;
                    let root = directory
                        .as_ref()
                        .ok_or_else(|| Temporary("attachment directory missing".into()))?
                        .path();
                    let bundle = bundle.as_bundle();
                    let channel = bundle
                        .identity
                        .channel_id
                        .parse::<u64>()
                        .map_err(|_| Rejected("invalid attachment channel".into()))?;
                    for entry in &bundle.entries {
                        let (stem, extension) = match entry.filename.rsplit_once('.') {
                            Some((stem, s))
                                if s.len() <= 10
                                    && s.bytes().all(|b| b.is_ascii_alphanumeric()) =>
                            {
                                (stem, format!(".{s}"))
                            }
                            _ => (entry.filename.as_str(), String::new()),
                        };
                        let stem = if stem.len() > 120 {
                            entry.sha256.clone()
                        } else {
                            stem.replace(
                                |c: char| !c.is_alphanumeric() && !matches!(c, '-' | '_' | '.'),
                                "_",
                            )
                        };
                        let ordinal = files.len();
                        let dest = root.join(format!("{channel}-{ordinal}.{stem}{extension}"));
                        std::fs::write(&dest, &entry.bytes)
                            .map_err(|e| Temporary(e.to_string()))?;
                        let file = MaterializedFile {
                            record: records.len(),
                            path: dest,
                            filename: entry.filename.clone(),
                            len: entry.bytes.len(),
                        };
                        records.push(file.upload_record(&file.path));
                        files.push(file);
                    }
                }
            }
        }
        Ok(MaterializedUploads {
            records,
            files,
            _directory: directory,
        })
    })
    .await
    .map_err(|e| Temporary(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_bundle_files_outlive_temporary_materialization() {
        let mut prepared = MaterializedUploads::test_bundle("../quoted\".txt", b"bundle bytes");
        let original = prepared.files[0].path.clone();
        let local = "[File uploaded] local → /tmp/existing (1 bytes)".to_string();
        prepared.records.insert(0, local.clone());
        prepared.files[0].record = 1;
        let stable = tempfile::tempdir().expect("stable uploads directory");
        let records = prepared
            .copy_into(stable.path())
            .expect("copy completed bundle");
        assert!(
            !original.exists(),
            "private temporary directory is released"
        );
        let copied = std::fs::read_dir(stable.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(std::fs::read(&copied).unwrap(), b"bundle bytes");
        assert_eq!(
            records[0], local,
            "local upload record stays byte identical"
        );
        assert_eq!(
            records[1],
            format!(
                "[File uploaded] {} → {} (12 bytes)",
                serde_json::json!("../quoted\".txt"),
                copied.display()
            )
        );
    }
}

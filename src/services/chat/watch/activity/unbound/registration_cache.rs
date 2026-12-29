use adk_runtime::services::org_catalog::RegistrationDocument;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use super::{Config, ProviderKind, RegisteredChannelBinding};

type Bindings = Arc<[RegisteredChannelBinding]>;
type ChannelBindings = BTreeMap<u64, RegisteredChannelBinding>;

#[derive(Default)]
pub(super) struct Cache(Mutex<Option<Entry>>);

pub(super) static LIVE: Cache = Cache(Mutex::new(None));

struct Entry {
    root: PathBuf,
    path: PathBuf,
    digest: Option<[u8; 32]>,
    config: Weak<Config>,
    document: Option<Arc<RegistrationDocument>>,
    bindings: Option<Bindings>,
}

impl Cache {
    pub(super) fn collect(
        &self,
        root: &Path,
        path: &Path,
        bytes: Option<&[u8]>,
        config: &Arc<Config>,
        decode: impl FnOnce(&[u8]) -> Result<RegistrationDocument, String>,
    ) -> Result<Bindings, String> {
        let real_path = (if bytes.is_some() { path } else { root }).canonicalize();
        let Ok(real_path) = real_path else {
            let document = bytes.map(decode).transpose()?;
            return Ok(merge(
                org_bindings(document.as_ref())?,
                Some(config.as_ref()),
            ));
        };
        let digest = bytes.map(|bytes| Sha256::digest(bytes).into());
        let identity = Arc::downgrade(config);
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = if slot.as_ref().is_some_and(|entry| {
            entry.root == root
                && entry.path == real_path
                && entry.digest == digest
                && entry.config.ptr_eq(&identity)
        }) {
            slot.as_mut().expect("matched registration entry")
        } else {
            slot.insert(Entry {
                root: root.to_path_buf(),
                path: real_path,
                digest,
                config: identity,
                document: bytes.map(decode).transpose()?.map(Arc::new),
                bindings: None,
            })
        };
        if let Some(bindings) = entry.bindings.clone() {
            let document = entry.document.clone();
            drop(slot);
            if let Some(document) = document {
                document.validate()?;
            }
            return Ok(bindings);
        }
        let bindings = merge(
            org_bindings(entry.document.as_deref())?,
            Some(config.as_ref()),
        );
        entry.bindings = Some(Arc::clone(&bindings));
        Ok(bindings)
    }
}

pub(super) fn decode(bytes: &[u8]) -> Result<RegistrationDocument, String> {
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    RegistrationDocument::decode(text)
}

pub(super) fn org_bindings(
    document: Option<&RegistrationDocument>,
) -> Result<ChannelBindings, String> {
    let mut bindings = BTreeMap::new();
    if let Some(document) = document {
        for (channel_id, owner_provider) in document.validated_channels()? {
            bindings.insert(
                channel_id,
                RegisteredChannelBinding {
                    channel_id,
                    owner_provider,
                    fallback_name: None,
                },
            );
        }
    }
    Ok(bindings)
}

pub(super) fn merge(mut bindings: ChannelBindings, config: Option<&Config>) -> Bindings {
    if let Some(config) = config {
        for agent in &config.agents {
            for (key, channel) in agent.channels.iter() {
                if !crate::config::retired_providers::binding_runs(key, channel) {
                    continue;
                }
                let Some(id) = channel.channel_id().and_then(|id| id.parse::<u64>().ok()) else {
                    continue;
                };
                let provider = channel.provider().unwrap_or_else(|| agent.provider.clone());
                let Some(owner_provider) =
                    ProviderKind::from_str(&provider).filter(ProviderKind::is_supported)
                else {
                    continue;
                };
                let fallback_name = channel
                    .channel_name()
                    .or_else(|| channel.aliases().into_iter().next());
                bindings.insert(
                    id,
                    RegisteredChannelBinding {
                        channel_id: id,
                        owner_provider,
                        fallback_name,
                    },
                );
            }
        }
    }
    bindings.into_values().collect()
}

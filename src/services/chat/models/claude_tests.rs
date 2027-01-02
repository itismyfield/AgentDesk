use super::*;
#[cfg(test)]
use tempfile::tempdir;

struct TestSources {
    gateway: PathBuf,
    observations: PathBuf,
    cache: RwLock<Vec<ModelCatalogEntry>>,
}

thread_local! {
    static SOURCES: std::cell::RefCell<Option<TestSources>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn resolve_test_sources(
    curated: &[CuratedModelAlias],
) -> Option<Vec<ModelCatalogEntry>> {
    SOURCES.with(|slot| {
        slot.borrow().as_ref().map(|sources| {
            resolve_models(
                curated,
                &sources.cache,
                Some(&sources.gateway),
                Some(&sources.observations),
                now_ms(),
            )
        })
    })
}

pub fn with_test_claude_catalog_sources<T>(
    gateway: PathBuf,
    observations: PathBuf,
    operation: impl FnOnce() -> T,
) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            SOURCES.with(|slot| slot.take());
        }
    }
    SOURCES.with(|slot| {
        assert!(slot.borrow().is_none());
        slot.replace(Some(TestSources {
            gateway,
            observations,
            cache: RwLock::new(Vec::new()),
        }));
    });
    let reset = Reset;
    let result = operation();
    drop(reset);
    result
}

#[test]
fn invariant_claude_model_catalog_invalid_and_stale_caches_fall_back_safely() {
    let curated = default_curated_aliases();
    let stale = serde_json::json!({"fetchedAt":1,"models":[{"id":"gateway-only"}]}).to_string();
    let gateway = gateway_entries_from_raw(
        stale.as_bytes(),
        GATEWAY_CACHE_TTL.as_millis() as u64 + 10_000,
    );
    let entries = merge_entries(curated, gateway, observations_from_raw(curated, b"{"));
    assert_eq!(entries.len(), curated.len());
    assert_eq!(entries[0].label, "Fable");
}

#[test]
fn invariant_claude_model_catalog_gateway_base_url_and_unknown_fields_never_surface() {
    let curated = default_curated_aliases();
    let secret = "https://user:password@example.invalid/private?token=secret";
    let raw = serde_json::json!({"baseUrl":secret,"credentials":{"token":"credential-secret"},
        "fetchedAt":10_000,"models":[{"id":"claude-safe","display_name":"Safe label"}]})
    .to_string();
    let entries = merge_entries(
        curated,
        gateway_entries_from_raw(raw.as_bytes(), 10_000),
        Observations::new(),
    );
    let rendered = format!("{entries:?}");
    assert!(rendered.contains("claude-safe"));
    assert!(!rendered.contains(secret));
    assert!(!rendered.contains("credential-secret"));
}

#[test]
fn model_catalog_observation_concurrent_writes_preserve_aliases_and_complete_json() {
    let curated = default_curated_aliases();
    let directory = tempdir().unwrap();
    let path = directory.path().join("observations.json");
    std::thread::scope(|scope| {
        for alias in curated.iter().filter(|alias| alias.selector != "opusplan") {
            let path = &path;
            scope.spawn(move || {
                let response =
                    serde_json::json!({"type":"assistant", "message":{"model":"claude-observed"}});
                record_observation(path, alias.selector, &response).unwrap();
            });
        }
    });
    assert_eq!(
        read_observations(curated, Some(&path)).len(),
        curated.len() - 1
    );
    assert!(serde_json::from_slice::<Observations>(&std::fs::read(path).unwrap()).is_ok());
}

#[test]
fn model_catalog_observation_rejects_oversized_files_and_untrusted_pairs() {
    let curated = default_curated_aliases();
    let directory = tempdir().unwrap();
    let path = directory.path().join("observations.json");
    std::fs::write(&path, vec![b' '; MAX_CACHE_BODY_BYTES + 1]).unwrap();
    assert!(read_observations(curated, Some(&path)).is_empty());
    let raw = br#"{"opusplan":"claude-model","not-alias":"claude-model","fable":"<synthetic>","opus":"unsafe/model"}"#;
    std::fs::write(&path, raw).unwrap();
    assert!(read_observations(curated, Some(&path)).is_empty());
    let response = serde_json::json!({"type":"assistant","message":{"model":"claude-observed"}});
    record_observation(&path, "fable", &response).unwrap();
    assert_eq!(
        read_observations(curated, Some(&path))
            .get("fable")
            .unwrap(),
        "claude-observed"
    );
    assert!(std::fs::read_dir(directory.path()).unwrap().all(|file| {
        !file
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")
    }));
}

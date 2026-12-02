use super::*;

pub struct ScopedExecutionProbe(Option<ExecutionProbe>);

impl ScopedExecutionProbe {
    pub fn install(providers: &[(&str, bool)]) -> Self {
        let now = chrono::Utc::now().timestamp_millis();
        let probe = ExecutionProbe {
            schema: 1,
            boot_id: boot_id(),
            observed_at_ms: now,
            expires_at_ms: now + PROBE_TTL_MS,
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            runtime_profile: crate::config::RuntimeProfile::Full,
            release: json!({}),
            providers: providers
                .iter()
                .map(|(provider, credentials)| {
                    (
                        provider.to_string(),
                        ProviderEvidence {
                            cli_installed: true,
                            cli_usable: true,
                            version: Some("1.0".into()),
                            failure: None,
                            credential_profiles: BTreeMap::from([("default".into(), *credentials)]),
                            authentication_verified: false,
                            quota_verified: false,
                        },
                    )
                })
                .collect(),
            tools: BTreeMap::new(),
            repositories: BTreeMap::new(),
            backends: vec![],
            disk_free_bytes: None,
        };
        Self(SNAPSHOT.write().unwrap().replace(probe))
    }
}

/// Capabilities a node heartbeat would publish from the installed probe.
pub fn published_capabilities() -> Value {
    local_node()["capabilities"].clone()
}

impl Drop for ScopedExecutionProbe {
    fn drop(&mut self) {
        *SNAPSHOT.write().unwrap() = self.0.take();
    }
}

use serde::{Deserialize, Serialize};

use super::{BootSessionHosts, SessionHostsConfig, configured_assignments};
use crate::domain::host_observation::HostKind;

pub(super) const SCHEMA: u64 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Projection {
    pub hosts: SessionHostsConfig,
    pub local_node: Option<String>,
}

impl Projection {
    pub(crate) fn of(boot: &BootSessionHosts) -> Self {
        let mut hosts = boot.config.clone();
        for endpoint in hosts.herdr.endpoints.values_mut() {
            endpoint.execution_node = endpoint.execution_node.trim().to_owned();
        }
        hosts.herdr.default_endpoint = None;
        for (host, section) in [
            (HostKind::HerdrCore, &mut hosts.herdr_core),
            (HostKind::Rex, &mut hosts.rex),
        ] {
            section.default_endpoint = None;
            let assigned = boot.cores.iter().filter(|(_, core)| core.host == host);
            section.channels = assigned
                .map(|(id, core)| (id.to_string(), core.key.clone()))
                .collect();
        }
        hosts.tmux_channels.clear();
        hosts.herdr.channels = boot
            .channels
            .iter()
            .map(|(id, endpoint)| (id.to_string(), endpoint.key.clone()))
            .collect();
        Self {
            hosts,
            local_node: boot.local_node.clone(),
        }
    }

    pub(super) fn into_hosts(self) -> anyhow::Result<BootSessionHosts> {
        let assigned = configured_assignments(&self.hosts)?;
        anyhow::ensure!(
            assigned.default.is_none() && self.hosts.tmux_channels.is_empty(),
            "approval snapshot must contain resolved host assignments"
        );
        anyhow::ensure!(
            self.local_node
                .as_deref()
                .is_none_or(|id| !id.trim().is_empty()),
            "empty local node"
        );
        Ok(BootSessionHosts {
            config: self.hosts,
            channels: assigned.herdr,
            cores: assigned.cores,
            local_node: self.local_node.map(|node| node.trim().to_owned()),
        })
    }
}

pub(super) enum Decoded {
    Known(BootSessionHosts),
    Newer,
}

pub(super) fn decode(bytes: &[u8]) -> anyhow::Result<Decoded> {
    let value: serde_json::Value = serde_json::from_slice(bytes)?;
    let schema = value
        .get("schema")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| anyhow::anyhow!("approval snapshot has no schema"))?;
    if schema > SCHEMA {
        return Ok(Decoded::Newer);
    }
    let mut projection = value
        .get("projection")
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("approval snapshot has no projection"))?;
    if let Some(hosts) = projection
        .get_mut("hosts")
        .and_then(serde_json::Value::as_object_mut)
    {
        hosts.remove("claude_guard_channels");
        if let Some(old) = hosts
            .get_mut("herdr")
            .and_then(serde_json::Value::as_object_mut)
            .and_then(|herdr| herdr.remove("idle_workspace_minutes"))
        {
            anyhow::ensure!(
                old.is_null() || old.as_u64().is_some(),
                "invalid old idle threshold in approval snapshot"
            );
        }
    }
    let projection: Projection = serde_json::from_value(projection)?;
    Ok(Decoded::Known(projection.into_hosts()?))
}

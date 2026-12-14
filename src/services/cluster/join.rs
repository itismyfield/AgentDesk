use std::net::IpAddr;

use serde::Serialize;
use serde_json::Value;
use sqlx::postgres::PgConnectOptions;
use url::{Host, Url};

use crate::config::{
    ClusterIntakeRoutingMode, ClusterNodeConfig, ClusterRole, Config, RuntimeProfile,
};

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub fn is_tailnet_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            a == 100 && (64..=127).contains(&b)
        }
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

pub fn tailnet_origin(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let tailnet = match url.host()? {
        Host::Domain(name) => {
            let (device, tailnet) = name.strip_suffix(".ts.net")?.split_once('.')?;
            [device, tailnet].into_iter().all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        }
        Host::Ipv4(ip) => is_tailnet_ip(ip.into()),
        Host::Ipv6(ip) => is_tailnet_ip(ip.into()),
    };
    tailnet.then(|| url.origin().ascii_serialization())
}

pub fn online_hub(nodes: &[Value]) -> Option<&Value> {
    let mut hubs = nodes.iter().filter(|node| {
        node["status"] == "online"
            && node["effective_role"]
                .as_str()
                .and_then(|role| role.parse::<ClusterRole>().ok())
                == Some(ClusterRole::Hub)
    });
    hubs.next().filter(|_| hubs.next().is_none())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PostgresTarget {
    pub host: String,
    pub port: u16,
    pub database: String,
}

impl PostgresTarget {
    pub fn new(host: &str, port: u16, database: &str) -> Option<Self> {
        let host = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host);
        if !(valid_id(host) || host.parse::<IpAddr>().is_ok()) || port == 0 || !valid_id(database) {
            return None;
        }
        Some(Self {
            host: host.to_ascii_lowercase(),
            port,
            database: database.to_owned(),
        })
    }

    pub fn from_options(options: &PgConnectOptions) -> Option<Self> {
        if options.get_socket().is_some() {
            return None;
        }
        Self::new(
            options.get_host(),
            options.get_port(),
            options.get_database()?,
        )
    }
}

pub struct RunnerJoin {
    pub hub_id: String,
    pub hub_origin: String,
    pub runner_id: String,
    pub runner_origin: String,
    pub postgres: PostgresTarget,
}

impl RunnerJoin {
    pub fn prepare(&self) -> Result<Config, &'static str> {
        if !valid_id(&self.hub_id) || !valid_id(&self.runner_id) || self.hub_id == self.runner_id {
            return Err("runner requires a valid node ID distinct from the hub");
        }
        let hub = tailnet_origin(&self.hub_origin).ok_or("hub requires a Tailnet origin")?;
        let runner = tailnet_origin(&self.runner_origin)
            .filter(|url| url.starts_with("https://") && *url != hub)
            .ok_or("runner requires its own Tailnet HTTPS origin")?;
        let mut config = Config::default();
        config.database.enabled = true;
        config.database.host.clone_from(&self.postgres.host);
        config.database.port = self.postgres.port;
        config.database.dbname.clone_from(&self.postgres.database);
        config.cluster.enabled = true;
        config.cluster.instance_id = Some(self.runner_id.clone());
        config.cluster.api_base_url = Some(runner);
        config.cluster.role = ClusterRole::Runner;
        config.cluster.runtime_profile = RuntimeProfile::Runner;
        config.cluster.intake_routing.enabled = true;
        config.cluster.intake_routing.mode = ClusterIntakeRoutingMode::Enforce;
        config.cluster.nodes.insert(
            self.hub_id.clone(),
            ClusterNodeConfig {
                trusted_forward_origin: Some(hub),
                allow_private_forwarding: true,
                ..Default::default()
            },
        );
        Ok(config)
    }

    pub fn verify_registry(&self, nodes: &[Value]) -> Result<(), &'static str> {
        if !online_hub(nodes).is_some_and(|hub| {
            hub["instance_id"].as_str() == Some(self.hub_id.as_str())
                && hub["api_base_url"]
                    .as_str()
                    .and_then(tailnet_origin)
                    .is_some_and(|origin| {
                        tailnet_origin(&self.hub_origin).as_ref() == Some(&origin)
                    })
        }) {
            return Err("the shared database does not confirm the requested online hub");
        }
        if nodes
            .iter()
            .any(|node| node["instance_id"].as_str() == Some(self.runner_id.as_str()))
        {
            return Err("the runner ID is already registered; choose a new ID");
        }
        Ok(())
    }
}

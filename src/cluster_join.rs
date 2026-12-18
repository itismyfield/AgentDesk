use std::net::IpAddr;

use serde::Serialize;
use sqlx::postgres::PgConnectOptions;
use url::{Host, Url};

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub(crate) fn is_tailnet_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            a == 100 && (64..=127).contains(&b)
        }
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

pub(crate) fn tailnet_origin(raw: &str) -> Option<String> {
    Some(tailnet_url(raw)?.origin().ascii_serialization())
}

pub(crate) fn tailnet_url(raw: &str) -> Option<Url> {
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
    tailnet.then_some(url)
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct PostgresTarget {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) database: String,
}

impl PostgresTarget {
    pub(crate) fn new(host: &str, port: u16, database: &str) -> Option<Self> {
        let host = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host)
            .to_ascii_lowercase();
        let valid_host = match host.parse::<IpAddr>() {
            Ok(ip) => {
                let ip = ip.to_canonical();
                !ip.is_loopback() && !ip.is_unspecified()
            }
            Err(_) => valid_id(&host) && !matches!(host.as_str(), "localhost" | "localhost."),
        };
        if !valid_host || port == 0 || !valid_id(database) {
            return None;
        }
        Some(Self {
            host,
            port,
            database: database.to_owned(),
        })
    }

    pub(crate) fn from_options(options: &PgConnectOptions) -> Option<Self> {
        Self::from_options_at_host(options, options.get_host())
    }

    pub(crate) fn from_options_at_host(options: &PgConnectOptions, host: &str) -> Option<Self> {
        if options.get_socket().is_some() || options.get_host().starts_with('/') {
            return None;
        }
        Self::new(host, options.get_port(), options.get_database()?)
    }
}

pub(crate) struct RunnerJoin {
    pub(crate) hub_id: String,
    pub(crate) hub_origin: String,
    pub(crate) runner_id: String,
    pub(crate) runner_origin: String,
    pub(crate) postgres: PostgresTarget,
}

#[test]
fn postgres_target_rejects_loopback_and_unspecified_hosts() {
    for host in [
        "localhost",
        "LOCALHOST.",
        "127.0.0.1",
        "127.0.0.2",
        "::1",
        "[::1]",
        "0.0.0.0",
        "::",
        "::ffff:127.0.0.1",
        "::ffff:0.0.0.0",
    ] {
        assert!(
            PostgresTarget::new(host, 5432, "agentdesk").is_none(),
            "{host}"
        );
    }
}

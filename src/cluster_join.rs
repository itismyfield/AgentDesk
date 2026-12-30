use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, TcpListener};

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

fn is_tailnet_name(name: &str) -> bool {
    name.strip_suffix(".ts.net")
        .and_then(|name| name.split_once('.'))
        .is_some_and(|(device, tailnet)| {
            [device, tailnet].into_iter().all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        })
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
        Host::Domain(name) => is_tailnet_name(name),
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

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct PostgresTunnel {
    pub(crate) open_command: String,
    pub(crate) autostart_command: String,
}

pub(crate) type SharedPostgres = (PostgresTarget, Option<PostgresTunnel>);

fn is_loopback(host: &str) -> bool {
    match host.parse::<IpAddr>() {
        Ok(ip) => ip.to_canonical().is_loopback(),
        Err(_) => matches!(host, "localhost" | "localhost."),
    }
}

impl PostgresTarget {
    pub(crate) fn new(host: &str, port: u16, database: &str, tunnel: bool) -> Option<Self> {
        let host = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host)
            .to_ascii_lowercase();
        let valid_host = host.parse::<IpAddr>().map_or_else(
            |_| valid_id(&host),
            |ip| !ip.to_canonical().is_unspecified(),
        );
        if !valid_host || is_loopback(&host) != tunnel || port == 0 || !valid_id(database) {
            return None;
        }
        Some(Self {
            host,
            port,
            database: database.to_owned(),
        })
    }

    pub(crate) fn from_options(options: &PgConnectOptions, tunnel: bool) -> Option<Self> {
        if options.get_socket().is_some() || options.get_host().starts_with('/') {
            return None;
        }
        Self::new(
            options.get_host(),
            options.get_port(),
            options.get_database()?,
            tunnel,
        )
    }

    pub(crate) fn shared(
        options: &PgConnectOptions,
        listen_addresses: &str,
        port: i32,
    ) -> Option<SharedPostgres> {
        if let Some(target) = Self::from_options(options, false) {
            return Some((target, None));
        }
        let port = u16::try_from(port).ok()?;
        let database = options.get_database()?;
        let listen_addresses = listen_addresses.to_ascii_lowercase();
        let hosts = listen_addresses.split(',').map(str::trim);
        if let Some(host) = hosts.clone().find(|host| {
            host.parse()
                .map_or_else(|_| is_tailnet_name(host), is_tailnet_ip)
        }) {
            return Some((Self::new(host, port, database, false)?, None));
        }
        let hub = options.get_host().trim_matches(['[', ']']);
        let remote = hosts
            .filter(|host| is_loopback(host) || matches!(*host, "*" | "0.0.0.0"))
            .min_by_key(|host| (*host != hub, host.contains(':') != hub.contains(':')))?;
        let remote = match remote {
            "*" | "0.0.0.0" => "127.0.0.1".to_owned(),
            host if host.contains(':') => format!("[{host}]"),
            host => host.to_owned(),
        };
        let mut local_port: u16 = 15433;
        while let Err(error) = TcpListener::bind((Ipv4Addr::LOCALHOST, local_port)) {
            match error.kind() {
                ErrorKind::AddrInUse | ErrorKind::PermissionDenied => {
                    local_port = local_port.checked_add(1)?;
                }
                _ => return None,
            }
        }
        let tunnel = PostgresTunnel {
            open_command: format!(
                "ssh -N -T -o BatchMode=yes -o StrictHostKeyChecking=yes -o ExitOnForwardFailure=yes -L '127.0.0.1:{local_port}:{remote}:{port}' <database-ssh-alias>"
            ),
            autostart_command: format!(
                ".\\scripts\\install-windows-runtime-task.ps1 -DatabaseSshAlias <database-ssh-alias> -DatabaseLocalPort {local_port} -DatabaseRemoteHost '{remote}' -DatabaseRemotePort {port} -Start"
            ),
        };
        Self::new("127.0.0.1", local_port, database, true).map(|target| (target, Some(tunnel)))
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
fn postgres_target_accepts_loopback_only_for_a_declared_tunnel() {
    for (host, tunnel) in [
        ("localhost", true),
        ("LOCALHOST.", true),
        ("127.0.0.1", true),
        ("127.0.0.2", true),
        ("::1", true),
        ("[::1]", true),
        ("::ffff:127.0.0.1", true),
        ("0.0.0.0", false),
        ("::", false),
        ("::ffff:0.0.0.0", false),
    ] {
        assert!(
            PostgresTarget::new(host, 5432, "agentdesk", false).is_none(),
            "{host}"
        );
        assert_eq!(
            PostgresTarget::new(host, 5432, "agentdesk", true).is_some(),
            tunnel,
            "{host}"
        );
    }
    for (listen, remote) in [
        ("127.0.0.1", "127.0.0.1"),
        ("*", "127.0.0.1"),
        ("127.0.0.2", "127.0.0.2"),
        ("::1", "[::1]"),
        ("::1,127.0.0.2,127.0.0.1", "127.0.0.1"),
        ("::1,localhost", "localhost"),
    ] {
        let options = PgConnectOptions::new()
            .host("127.0.0.1")
            .database("agentdesk");
        let (_, tunnel) = PostgresTarget::shared(&options, listen, 5432).expect(listen);
        let tunnel = tunnel.expect(listen);
        let script = tunnel.autostart_command.split_whitespace().next().unwrap();
        let script = script.trim_start_matches(".\\").replace('\\', "/");
        let shipped = include_str!("../scripts/runtime-assets.txt");
        assert!(shipped.lines().any(|path| path == script), "{script}");
        assert!(tunnel.open_command.contains(&format!(":{remote}:5432")));
        assert!(tunnel.autostart_command.contains(&format!("'{remote}'")));
    }
}

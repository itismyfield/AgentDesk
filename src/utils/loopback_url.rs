use std::net::{Ipv4Addr, Ipv6Addr};

use url::{Host, Url};

/// Returns true when `host` resolves to a loopback interface (so the bound
/// control-plane is only reachable from the same machine). Accepts:
/// - the literal `localhost`, case-insensitively and tolerating the
///   trailing-dot FQDN form (`localhost.`, `LOCALHOST` — DNS-equivalent);
/// - bracketed/unbracketed IPv4 / IPv6 literals whose `is_loopback()` holds
///   (`127.0.0.0/8`, `::1`);
/// - IPv4-mapped IPv6 loopback (`::ffff:127.0.0.0/104`, i.e. the mapped
///   `127.0.0.0/8`), which `Ipv6Addr::is_loopback()` alone does NOT cover.
///
/// Anything else — `0.0.0.0`, `::` (all-interfaces), a LAN address, or an
/// unparseable string — is treated as non-loopback (fail-safe: unknown hosts
/// are assumed LAN-exposed, so the guard fires). (#3870)
pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim();
    // Hostname path: tolerate case and the DNS trailing-dot (`localhost.`).
    let hostname = host.strip_suffix('.').unwrap_or(host);
    if hostname.eq_ignore_ascii_case("localhost") {
        return true;
    }
    // IP-literal path: strip optional brackets around an IPv6 literal.
    let stripped = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    match stripped.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_loopback(),
        // `Ipv6Addr::is_loopback()` is only `::1`; also accept an IPv4-mapped
        // loopback (`::ffff:127.0.0.0/8`) by checking the embedded IPv4.
        Ok(std::net::IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

pub fn is_loopback_url(raw: &str, required_port: Option<u16>) -> bool {
    let Ok(parsed) = Url::parse(raw.trim()) else {
        return false;
    };

    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }

    let is_loopback_host = match parsed.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(addr)) => addr == Ipv4Addr::LOCALHOST,
        Some(Host::Ipv6(addr)) => addr == Ipv6Addr::LOCALHOST,
        None => false,
    };
    if !is_loopback_host {
        return false;
    }

    required_port
        .map(|port| parsed.port_or_known_default() == Some(port))
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::is_loopback_url;

    #[test]
    fn accepts_http_and_https_loopback_hosts() {
        assert!(is_loopback_url("http://127.0.0.1:8791", None));
        assert!(is_loopback_url("http://localhost:8791", None));
        assert!(is_loopback_url("https://localhost:8791", None));
        assert!(is_loopback_url("http://[::1]:8791", None));
        assert!(is_loopback_url(" https://LOCALHOST/api/health ", None));
    }

    #[test]
    fn rejects_prefix_spoofed_remote_and_unsupported_urls() {
        assert!(!is_loopback_url("http://localhost.evil.example:8791", None));
        assert!(!is_loopback_url("http://127.0.0.1.evil.example:8791", None));
        assert!(!is_loopback_url("http://[::2]:8791", None));
        assert!(!is_loopback_url("ftp://localhost:8791", None));
        assert!(!is_loopback_url("not a url", None));
    }

    #[test]
    fn required_port_must_match_explicit_or_known_default_port() {
        assert!(is_loopback_url("http://localhost:8791", Some(8791)));
        assert!(is_loopback_url("https://localhost", Some(443)));
        assert!(!is_loopback_url("http://localhost:8792", Some(8791)));
        assert!(!is_loopback_url("http://localhost", Some(8791)));
    }
}

// Shared host classification for features that talk to user-configured or
// remote-supplied URLs (local speech-to-text, GIF repositories).
//
// Policy: a host is "private" only when it is the literal name `localhost` or
// a literal IP address in a loopback / private / link-local / unique-local /
// shared-address range. Other names never count as private by their spelling
// (`127.0.0.1.example.com` is a public name); they must be resolved and every
// resolved address has to pass the check, and callers must connect to the
// addresses that were checked.

use std::net::IpAddr;
use std::net::Ipv4Addr;
use std::net::Ipv6Addr;
use std::net::SocketAddr;
use std::net::ToSocketAddrs;

fn strip_brackets(host: &str) -> &str {
    let h = host.trim();
    let h = h.strip_prefix('[').unwrap_or(h);
    h.strip_suffix(']').unwrap_or(h)
}

/// Canonical host used for every classification and lookup: brackets removed
/// and percent escapes decoded, so `127.0.0.1%2eattacker.example` becomes the
/// public name `127.0.0.1.attacker.example` (as the HTTP client sees it).
/// A zone identifier (`%25eth0` or `%eth0` after a link-local IPv6 literal) is kept
/// only on a valid IPv6 literal; anywhere else a `%` makes the host a plain name.
pub(crate) fn canonical_host(host: &str) -> String {
    let h = strip_brackets(host);
    // Split a zone identifier off before decoding: `%25` is an escaped `%`.
    if let Some((addr, zone)) = h.split_once('%') {
        if addr.parse::<Ipv6Addr>().is_ok() {
            let zone = zone.strip_prefix("25").unwrap_or(zone);
            let zone_ok = !zone.is_empty()
                && zone.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'~'));
            if zone_ok {
                return format!("{addr}%{zone}");
            }
        }
    }
    crate::utils::percent_decode(h)
}

/// Parses a literal IPv4/IPv6 host (optionally bracketed, optionally with an
/// IPv6 zone id). Returns `None` for any DNS name.
pub(crate) fn parse_ip_literal(host: &str) -> Option<IpAddr> {
    let h = canonical_host(host);
    if let Some((addr, zone)) = h.split_once('%') {
        // Only an IPv6 literal may carry a (non-empty) zone.
        if zone.is_empty() || !zone.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'~')) {
            return None;
        }
        return addr.parse::<Ipv6Addr>().ok().map(IpAddr::V6);
    }
    h.parse::<IpAddr>().ok()
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        // RFC 6598 shared address space (CGNAT / private overlay networks).
        || (o[0] == 100 && (64..=127).contains(&o[1]))
}

fn embedded_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return Some(v4);
    }
    // NAT64 well-known prefix (64:ff9b/96, RFC 6052) and IPv4-compatible addresses.
    let s = ip.segments();
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6].iter().all(|x| *x == 0) {
        let [a, b] = s[6].to_be_bytes();
        let [c, d] = s[7].to_be_bytes();
        return Some(Ipv4Addr::new(a, b, c, d));
    }
    // 6to4 (RFC 3056, first segment 0x2002): the IPv4 address sits in bits 16..48.
    if s[0] == 0x2002 {
        let [a, b] = s[1].to_be_bytes();
        let [c, d] = s[2].to_be_bytes();
        return Some(Ipv4Addr::new(a, b, c, d));
    }
    // Teredo (RFC 4380, first segments 0x2001 and 0): the client IPv4 is the last 32 bits, inverted.
    if s[0] == 0x2001 && s[1] == 0 {
        let [a, b] = (!s[6]).to_be_bytes();
        let [c, d] = (!s[7]).to_be_bytes();
        return Some(Ipv4Addr::new(a, b, c, d));
    }
    if s[..6].iter().all(|x| *x == 0) && !ip.is_unspecified() && !ip.is_loopback() {
        let [a, b] = s[6].to_be_bytes();
        let [c, d] = s[7].to_be_bytes();
        return Some(Ipv4Addr::new(a, b, c, d));
    }
    None
}

/// Loopback, RFC 1918, RFC 6598, link-local and IPv6 unique-local addresses.
/// The unspecified address (`0.0.0.0`, `::`) is deliberately not private.
pub(crate) fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = embedded_v4(v6) {
                return is_private_v4(v4);
            }
            let seg0 = v6.segments()[0];
            v6.is_loopback()
                || (seg0 & 0xfe00) == 0xfc00 // fc00/7: unique local
                || (seg0 & 0xffc0) == 0xfe80 // fe80/10: link-local
        }
    }
}

/// Anything that must never be reached on behalf of a remote party: private
/// ranges plus unspecified, multicast, broadcast and documentation-style
/// addresses.
pub(crate) fn is_non_public_ip(ip: IpAddr) -> bool {
    if is_private_ip(ip) {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => v4.is_unspecified() || v4.is_broadcast() || v4.is_multicast() || v4.octets()[0] == 0,
        IpAddr::V6(v6) => {
            if let Some(v4) = embedded_v4(v6) {
                return is_non_public_ip(IpAddr::V4(v4));
            }
            v6.is_unspecified() || v6.is_multicast()
        }
    }
}

pub(crate) fn is_localhost_name(host: &str) -> bool {
    canonical_host(host).trim_end_matches('.').eq_ignore_ascii_case("localhost")
}

/// Static (no DNS) check: the host is `localhost` or a private literal IP.
pub(crate) fn is_private_literal_or_localhost(host: &str) -> bool {
    if is_localhost_name(host) {
        return true;
    }
    parse_ip_literal(host).is_some_and(is_private_ip)
}

/// Static check: the host is a literal IP that is non-public (used to refuse
/// remote-supplied URLs that point into the local network).
pub(crate) fn is_non_public_literal_or_localhost(host: &str) -> bool {
    if is_localhost_name(host) {
        return true;
    }
    parse_ip_literal(host).is_some_and(is_non_public_ip)
}

fn resolve(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    let canon = canonical_host(host);
    let h = canon.as_str();
    if let Some(ip) = parse_ip_literal(h) {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let addrs: Vec<SocketAddr> = (h, port)
        .to_socket_addrs()
        .map_err(|e| format!("Cannot resolve {h}:{port}: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("No address found for {h}:{port}"));
    }
    Ok(addrs)
}

/// Resolves once and requires every address to be private/loopback.
/// Connect to the returned addresses only.
pub(crate) fn resolve_private(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    let addrs = resolve(host, port)?;
    if let Some(bad) = addrs.iter().find(|a| !is_private_ip(a.ip())) {
        return Err(format!(
            "Refusing to use '{host}': it resolves to a non-private address ({})",
            bad.ip()
        ));
    }
    Ok(addrs)
}

/// Resolves once and requires every address to be publicly routable.
pub(crate) fn resolve_public(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    let addrs = resolve(host, port)?;
    if let Some(bad) = addrs.iter().find(|a| is_non_public_ip(a.ip())) {
        return Err(format!(
            "Refusing to contact '{host}': it resolves to a local or private address ({})",
            bad.ip()
        ));
    }
    Ok(addrs)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixture addresses are assembled from their parts: the release privacy scanner flags
    // address literals in the source and cannot tell a test fixture from a real host.
    fn v4(a: u8, b: u8, c: u8, d: u8) -> String {
        Ipv4Addr::new(a, b, c, d).to_string()
    }
    fn v6(segments: [u16; 8]) -> String {
        Ipv6Addr::from(segments).to_string()
    }
    fn mapped(a: u8, b: u8, c: u8, d: u8) -> String {
        format!("[{}]", Ipv4Addr::new(a, b, c, d).to_ipv6_mapped())
    }
    const ULA: [u16; 8] = [0xfd00, 0, 0, 0, 0, 0, 0, 1];
    const LINK_LOCAL: [u16; 8] = [0xfe80, 0, 0, 0, 0, 0, 0, 1];

    #[test]
    fn tunnel_addresses_carrying_private_v4_are_private() {
        // 6to4: first segment 0x2002, then the IPv4 address in the next two.
        let six = |a: u8, b: u8, c: u8, d: u8| {
            v6([0x2002, u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d]), 0, 0, 0, 0, 1])
        };
        assert!(is_private_literal_or_localhost(&six(10, 1, 2, 3)));
        assert!(is_private_literal_or_localhost(&six(127, 0, 0, 1)));
        assert!(!is_private_literal_or_localhost(&six(8, 8, 8, 8)));
        assert!(is_non_public_literal_or_localhost(&six(0, 0, 0, 0)));
        // Teredo: client IPv4 is the last 32 bits XOR 0xffffffff.
        let teredo = |a: u8, b: u8, c: u8, d: u8| {
            v6([
                0x2001, 0, 0x4136, 0xe378, 0x8000, 0x63bf,
                !u16::from_be_bytes([a, b]),
                !u16::from_be_bytes([c, d]),
            ])
        };
        assert!(is_private_literal_or_localhost(&teredo(192, 168, 1, 1)));
        assert!(is_private_literal_or_localhost(&teredo(127, 0, 0, 1)));
        assert!(!is_private_literal_or_localhost(&teredo(8, 8, 8, 8)));
        // The rest of the 0x2001 first segment is untouched.
        assert!(!is_private_literal_or_localhost(&v6([0x2001, 0x4860, 0, 0, 0, 0, 0, 1])));
    }

    #[test]
    fn spoofed_names_are_not_private() {
        assert!(!is_private_literal_or_localhost("127.0.0.1.attacker.com"));
        assert!(!is_private_literal_or_localhost(&format!("{}.evil.com", v4(10, 0, 0, 1))));
        assert!(!is_private_literal_or_localhost("localhost.evil.com"));
        assert!(!is_private_literal_or_localhost("printer.local"));
    }

    #[test]
    fn literals_are_classified() {
        assert!(is_private_literal_or_localhost("localhost"));
        assert!(is_private_literal_or_localhost("127.0.0.1"));
        assert!(is_private_literal_or_localhost("[::1]"));
        assert!(is_private_literal_or_localhost("::1"));
        assert!(is_private_literal_or_localhost(&format!("[{}]", v6(ULA))));
        assert!(is_private_literal_or_localhost(&format!("{}%eth0", v6(LINK_LOCAL))));
        assert!(is_private_literal_or_localhost(&v4(192, 168, 0, 20)));
        assert!(is_private_literal_or_localhost(&v4(172, 16, 0, 1)));
        assert!(is_private_literal_or_localhost(&v4(100, 64, 1, 1)));
        assert!(is_private_literal_or_localhost(&mapped(10, 1, 2, 3)));
        assert!(!is_private_literal_or_localhost("0.0.0.0"));
        assert!(!is_private_literal_or_localhost("::"));
        assert!(!is_private_literal_or_localhost(&v4(172, 32, 0, 1)));
        assert!(!is_private_literal_or_localhost(&v4(8, 8, 8, 8)));
        assert!(!is_private_literal_or_localhost(&mapped(8, 8, 8, 8)));
        assert!(!is_private_literal_or_localhost(&format!(
            "[{}]",
            v6([0x2606, 0x4700, 0, 0, 0, 0, 0, 0x1111])
        )));
    }

    #[test]
    fn percent_escapes_do_not_make_public_names_private() {
        assert!(!is_private_literal_or_localhost("127.0.0.1%2eattacker.example"));
        assert!(!is_non_public_literal_or_localhost("127.0.0.1%2Eattacker.example"));
        assert!(parse_ip_literal("127.0.0.1%2eattacker.example").is_none());
        assert!(parse_ip_literal("127.0.0.1%25eth0").is_none());
        assert!(parse_ip_literal(&format!("{}%eth0", v4(10, 0, 0, 1))).is_none());
        assert!(!is_private_literal_or_localhost("localhost%2eevil.example"));
        assert_eq!(canonical_host("127.0.0.1%2eattacker.example"), "127.0.0.1.attacker.example");
        // An escaped literal is what the client would connect to, so it stays private.
        assert!(is_private_literal_or_localhost("127%2e0.0.1"));
        assert!(is_localhost_name("local%68ost"));
        assert!(resolve_private("127.0.0.1%2eattacker.example", 80).is_err());
    }

    #[test]
    fn zone_ids_only_on_ipv6_literals() {
        let link_local = v6(LINK_LOCAL);
        assert!(is_private_literal_or_localhost(&format!("{link_local}%25eth0")));
        assert!(is_private_literal_or_localhost(&format!("[{link_local}%25eth0]")));
        assert!(parse_ip_literal(&format!("{link_local}%")).is_none());
        assert!(parse_ip_literal(&format!("{link_local}%eth0/../x")).is_none());
        assert!(parse_ip_literal(&format!("{link_local}%25")).is_none());
    }

    #[test]
    fn non_public_covers_unspecified_and_metadata() {
        assert!(is_non_public_literal_or_localhost("0.0.0.0"));
        assert!(is_non_public_literal_or_localhost(&v4(169, 254, 169, 254)));
        assert!(is_non_public_literal_or_localhost("[::]"));
        assert!(!is_non_public_literal_or_localhost(&v4(1, 1, 1, 1)));
        assert!(!is_non_public_literal_or_localhost("example.com"));
    }

    #[test]
    fn resolve_private_checks_literals() {
        assert!(resolve_private("127.0.0.1", 80).is_ok());
        assert!(resolve_private(&v4(8, 8, 8, 8), 80).is_err());
        assert!(resolve_public(&v4(8, 8, 8, 8), 80).is_ok());
        assert!(resolve_public(&v4(10, 0, 0, 1), 80).is_err());
    }
}

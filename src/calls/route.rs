//! How a call's media may leave this machine.
//!
//! A call connects the two ends through ICE. With the default policy that
//! exposes this machine's addresses to the peer (host and server-reflexive
//! candidates) and talks to Telegram's relays directly, which ignores a proxy,
//! Tor or "never connect directly" the user has chosen for the rest of the
//! app. This module decides, from the app's route and from Telegram's
//! peer-to-peer privacy result, what a call may do:
//!
//! * peer-to-peer not allowed, or any proxy in use: relayed candidates only;
//! * a proxy the media library can use (SOCKS5 or HTTP, TCP relays only):
//!   the relay connections go through it;
//! * a proxy that cannot carry call media: the call does not start unless the
//!   user explicitly chooses a direct connection, and never when "never
//!   connect directly" is on.

use std::net::IpAddr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProxyScheme {
    Socks5,
    Http,
}

/// A proxy the relay connections of one call go through.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RelayProxy {
    pub(crate) scheme: ProxyScheme,
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) username: Option<String>,
    pub(crate) password: Option<String>,
}

impl std::fmt::Debug for RelayProxy {
    // Credentials never reach a log line.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayProxy").field("scheme", &self.scheme).finish_non_exhaustive()
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Byte-wise percent decoding (a multi-byte character after `%` never slices a string).
fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let high = bytes.get(i + 1).copied().and_then(hex_value)?;
            let low = bytes.get(i + 2).copied().and_then(hex_value)?;
            out.push(high << 4 | low);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

impl RelayProxy {
    /// Parses the app's internal proxy URI (`socks5h://user:pass@host:port`,
    /// `socks5://...` or `http://...`).
    pub(crate) fn parse(uri: &str) -> Option<Self> {
        let (scheme, rest) = uri.split_once("://")?;
        let scheme = match scheme.to_ascii_lowercase().as_str() {
            "socks5" | "socks5h" => ProxyScheme::Socks5,
            "http" => ProxyScheme::Http,
            _ => return None,
        };
        let authority = rest.split(['/', '?', '#']).next()?;
        let (userinfo, hostport) = match authority.rsplit_once('@') {
            Some((userinfo, hostport)) => (Some(userinfo), hostport),
            None => (None, authority),
        };
        let (host, port) = if let Some(bracketed) = hostport.strip_prefix('[') {
            let (host, tail) = bracketed.split_once(']')?;
            (host, tail.strip_prefix(':')?)
        } else {
            hostport.rsplit_once(':')?
        };
        if host.is_empty() {
            return None;
        }
        let port: u16 = port.parse().ok().filter(|port| *port != 0)?;
        let (username, password) = match userinfo {
            None => (None, None),
            Some(info) => {
                let (user, pass) = info.split_once(':').unwrap_or((info, ""));
                (Some(percent_decode(user)?), Some(percent_decode(pass)?))
            }
        };
        Some(Self { scheme, host: host.to_string(), port, username, password })
    }

    /// `host` as an address, which is what the media library takes.
    pub(crate) fn ip(&self) -> Option<IpAddr> {
        self.host.parse().ok()
    }
}

/// Reads the app's route now: whether TDLib is behind a proxy, which proxy
/// the rest of the app uses, and whether "never connect directly" is on.
pub(crate) async fn current_inputs(client_id: i32) -> RouteInputs {
    use gtk::gio::prelude::InetAddressExt;
    use gtk::gio::prelude::ResolverExt;

    let kill_switch = crate::connection::kill_switch_enabled();
    let td_proxy = match tdlib::functions::get_proxies(client_id).await {
        Ok(tdlib::enums::AddedProxies::AddedProxies(data)) => {
            data.proxies.iter().any(|proxy| proxy.is_enabled)
        }
        Err(_) => false,
    };
    let egress = crate::proxy_bridge::active_egress_proxy();
    let mut proxy = egress
        .as_ref()
        .and_then(|egress| RelayProxy::parse(&egress.internal_proxy_uri));
    if let Some(proxy) = proxy.as_mut().filter(|proxy| proxy.ip().is_none()) {
        // The proxy is named, and the media library wants its address. The app
        // resolves the same name to reach the proxy at all.
        if let Ok(addresses) = gtk::gio::Resolver::default().lookup_by_name_future(&proxy.host).await {
            if let Some(address) = addresses.first() {
                proxy.host = address.to_str().to_string();
            }
        }
    }
    RouteInputs {
        proxy,
        proxied: td_proxy || egress.is_some(),
        kill_switch,
        library_supports_proxy: super::engine::library_supports_proxy(),
    }
}

/// What the app currently knows about its route to Telegram.
#[derive(Clone, Debug, Default)]
pub(crate) struct RouteInputs {
    /// The proxy the rest of the app uses (a SOCKS5/HTTP proxy or the local Tor/bridge listener).
    pub(crate) proxy: Option<RelayProxy>,
    /// Telegram's network is routed through some proxy, whether or not it can carry calls.
    pub(crate) proxied: bool,
    /// "Never connect directly" is on.
    pub(crate) kill_switch: bool,
    /// The media library can send its relay connections through a proxy.
    pub(crate) library_supports_proxy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RouteDecision {
    /// No proxy: connect as normal (the privacy result may still force relays).
    Direct,
    /// Relayed candidates only, the relay connections through this proxy.
    ViaProxy(RelayProxy),
    /// The route cannot carry the call; going direct is the user's call.
    ConfirmDirect,
    /// The call must not be made.
    Refuse,
}

pub(crate) fn decide(inputs: &RouteInputs, wants_proxy_tunnel: bool) -> RouteDecision {
    if !inputs.proxied && inputs.proxy.is_none() {
        return if inputs.kill_switch { RouteDecision::Refuse } else { RouteDecision::Direct };
    }
    if wants_proxy_tunnel && inputs.library_supports_proxy {
        if let Some(proxy) = inputs.proxy.clone().filter(|proxy| proxy.ip().is_some()) {
            return RouteDecision::ViaProxy(proxy);
        }
    }
    if inputs.kill_switch {
        RouteDecision::Refuse
    } else {
        RouteDecision::ConfirmDirect
    }
}

/// The route for a call whose window did not settle one beforehand, from what
/// the app knows without asking Telegram: only when that is unambiguous.
pub(crate) fn fallback_route() -> Result<CallRoute, ()> {
    if !crate::proxy_bridge::web_route_known() {
        return Err(());
    }
    let kill_switch = crate::connection::kill_switch_enabled();
    let egress = crate::proxy_bridge::active_egress_proxy();
    let proxy = egress
        .as_ref()
        .and_then(|egress| RelayProxy::parse(&egress.internal_proxy_uri));
    let inputs = RouteInputs {
        // An MTProto or web proxy routes Telegram too, even though it cannot carry media.
        proxied: egress.is_some() || crate::proxy_bridge::telegram_only_proxy_active(),
        proxy,
        kill_switch,
        library_supports_proxy: super::engine::library_supports_proxy(),
    };
    match decide(&inputs, true) {
        RouteDecision::Direct => Ok(CallRoute::default()),
        RouteDecision::ViaProxy(proxy) => Ok(CallRoute { proxy: Some(proxy), direct_confirmed: false }),
        RouteDecision::ConfirmDirect | RouteDecision::Refuse => Err(()),
    }
}

/// The route one call was started with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CallRoute {
    pub(crate) proxy: Option<RelayProxy>,
    /// Set after an explicit choice to bypass a proxy that cannot carry the call.
    pub(crate) direct_confirmed: bool,
}

impl CallRoute {
    /// Only relayed candidates may be offered or used.
    pub(crate) fn relay_only(&self, allow_p2p: bool) -> bool {
        !allow_p2p || self.proxy.is_some()
    }

    /// A fixed word for the log.
    pub(crate) fn describe(&self) -> &'static str {
        if self.proxy.is_some() {
            "relays through the proxy"
        } else if self.direct_confirmed {
            "direct, chosen by the user"
        } else {
            "direct"
        }
    }

    /// Whether the protocol offered to the peer may include peer-to-peer.
    pub(crate) fn offers_p2p(&self) -> bool {
        self.proxy.is_none()
    }
}

/// Whether an ICE candidate line is a relayed one.
pub(crate) fn is_relay_candidate(candidate: &str) -> bool {
    let mut words = candidate.split_whitespace();
    words.by_ref().any(|word| word == "typ");
    words.next() == Some("relay")
}

/// Replaces the related address and port (`raddr`/`rport`) of a candidate line
/// with the unspecified address and port 0, so a relayed candidate does not
/// disclose the local address it was allocated from.
pub(crate) fn anonymize_related_address(candidate: &str) -> String {
    let mut words: Vec<String> = candidate.split_whitespace().map(str::to_string).collect();
    let mut index = 0;
    while index + 1 < words.len() {
        match words[index].as_str() {
            "raddr" => {
                words[index + 1] = if words[index + 1].contains(':') {
                    "::".to_string()
                } else {
                    "0.0.0.0".to_string()
                };
                index += 2;
            }
            "rport" => {
                words[index + 1] = "0".to_string();
                index += 2;
            }
            _ => index += 1,
        }
    }
    words.join(" ")
}

/// TURN URIs that go through a proxy: the TCP and TLS ones only (a UDP
/// allocation cannot be tunnelled).
pub(crate) fn keep_tunnelable(uris: Vec<String>) -> Vec<String> {
    uris.into_iter()
        .filter(|uri| uri.starts_with("turns:") || uri.contains("transport=tcp"))
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn related_address_is_anonymized() {
        let line = "candidate:1 1 UDP 41 203.0.113.5 50000 typ relay raddr 198.51.100.7 rport 43210 generation 0";
        let out = super::anonymize_related_address(line);
        assert_eq!(
            out,
            "candidate:1 1 UDP 41 203.0.113.5 50000 typ relay raddr 0.0.0.0 rport 0 generation 0"
        );
        assert!(!out.contains("198.51"));
        let v6 = "candidate:2 1 TCP 9 203.0.113.5 443 typ relay raddr 2001:db8::7 rport 5 tcptype active";
        assert!(super::anonymize_related_address(v6).contains("raddr :: rport 0 tcptype"));
        assert_eq!(super::anonymize_related_address("candidate:3 1 UDP 1 192.0.2.4 5 typ relay"),
            "candidate:3 1 UDP 1 192.0.2.4 5 typ relay");
    }

    use super::*;

    fn socks() -> RelayProxy {
        RelayProxy::parse("socks5h://user:p%40ss@127.0.0.1:9050").unwrap()
    }

    fn inputs(proxy: Option<RelayProxy>, proxied: bool, kill_switch: bool) -> RouteInputs {
        RouteInputs { proxy, proxied, kill_switch, library_supports_proxy: true }
    }

    #[test]
    fn proxy_uris_are_parsed_without_panicking() {
        let proxy = socks();
        assert_eq!(proxy.scheme, ProxyScheme::Socks5);
        assert_eq!(proxy.port, 9050);
        assert_eq!(proxy.password.as_deref(), Some("p@ss"));
        assert_eq!(RelayProxy::parse("http://[::1]:8080").unwrap().host, "::1");
        assert!(RelayProxy::parse("socks5h://u:%é1@127.0.0.1:9050").is_none());
        assert!(RelayProxy::parse("socks5h://127.0.0.1:0").is_none());
        assert!(RelayProxy::parse("ftp://127.0.0.1:21").is_none());
        assert!(RelayProxy::parse("socks5h://127.0.0.1").is_none());
        assert!(!format!("{:?}", socks()).contains("ss"));
    }

    #[test]
    fn no_proxy_means_direct_unless_the_kill_switch_forbids_it() {
        assert_eq!(decide(&inputs(None, false, false), true), RouteDecision::Direct);
        assert_eq!(decide(&inputs(None, false, true), true), RouteDecision::Refuse);
    }

    #[test]
    fn a_usable_proxy_carries_the_relays() {
        assert_eq!(decide(&inputs(Some(socks()), true, true), true), RouteDecision::ViaProxy(socks()));
    }

    #[test]
    fn a_proxy_that_cannot_carry_calls_needs_a_choice_never_a_silent_direct() {
        // MTProto or web proxy: proxied, but nothing to tunnel through.
        assert_eq!(decide(&inputs(None, true, false), true), RouteDecision::ConfirmDirect);
        assert_eq!(decide(&inputs(None, true, true), true), RouteDecision::Refuse);
        // A group call has no TCP relay to tunnel.
        assert_eq!(decide(&inputs(Some(socks()), true, false), false), RouteDecision::ConfirmDirect);
        // An old media library without proxy support.
        let mut old = inputs(Some(socks()), true, false);
        old.library_supports_proxy = false;
        assert_eq!(decide(&old, true), RouteDecision::ConfirmDirect);
        // A proxy host that is not an address.
        let mut named = socks();
        named.host = "proxy.example".into();
        assert_eq!(decide(&inputs(Some(named), true, false), true), RouteDecision::ConfirmDirect);
    }

    #[test]
    fn relay_only_follows_privacy_and_proxy() {
        let direct = CallRoute::default();
        assert!(!direct.relay_only(true));
        assert!(direct.relay_only(false));
        assert!(direct.offers_p2p());
        let proxied = CallRoute { proxy: Some(socks()), direct_confirmed: false };
        assert!(proxied.relay_only(true));
        assert!(!proxied.offers_p2p());
    }

    #[test]
    fn candidate_types_and_turn_filtering() {
        assert!(is_relay_candidate("candidate:1 1 udp 1 192.0.2.5 5000 typ relay raddr 0.0.0.0 rport 0"));
        assert!(!is_relay_candidate("candidate:1 1 udp 1 192.0.2.5 5000 typ srflx raddr 198.51.100.2 rport 7"));
        assert!(!is_relay_candidate("candidate:1 1 udp 1 192.0.2.5 5000 typ host"));
        let kept = keep_tunnelable(vec![
            "turn://u:p@192.0.2.1:3478".into(),
            "turn://u:p@192.0.2.1:3478?transport=tcp".into(),
            "turns://u:p@192.0.2.1:443".into(),
        ]);
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().all(|uri| !uri.starts_with("turn://u:p@192.0.2.1:3478") || uri.contains("tcp")));
    }
}

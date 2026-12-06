use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::gio;
use gtk::glib;
use glib::clone;

use crate::i18n::gettext_f;
use crate::utils;

#[derive(Debug, Clone)]
pub(crate) struct ParsedProxyLink {
    pub server: String,
    pub port: i32,
    pub proxy_type: tdlib::enums::ProxyType,
    pub kind_label: String,
}

/// A proxy link from a chat: like [`parse_proxy_uri`] but refuses servers on this
/// computer or its local link, so a message cannot make the app probe local ports.
/// (Manual entry goes through `parse_proxy_uri` and may use 127.0.0.1.)
pub(crate) fn parse_chat_proxy_link(uri: &str) -> Option<ParsedProxyLink> {
    parse_proxy_uri(uri).filter(|link| !is_local_target(&link.server))
}

/// Where a proxy host from a chat link may be tested.
#[derive(Debug, PartialEq, Eq)]
enum TestTarget {
    /// The checked address to dial (a name is pinned to what was checked, so a second
    /// lookup cannot answer with a local address).
    Address(String),
    /// This computer or its local link ([`is_local_target`]).
    Local,
    /// The name does not resolve.
    Unresolvable,
}

fn test_target(server: &str, port: i32) -> TestTarget {
    if is_local_target(server) {
        return TestTarget::Local;
    }
    let host = server.trim().trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return TestTarget::Address(ip.to_string());
    }
    let Ok(port) = u16::try_from(port) else {
        return TestTarget::Unresolvable;
    };
    use std::net::ToSocketAddrs;
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return TestTarget::Unresolvable;
    };
    let addrs: Vec<std::net::IpAddr> = addrs.map(|addr| addr.ip()).collect();
    if addrs.is_empty() {
        return TestTarget::Unresolvable;
    }
    if addrs.iter().any(|ip| is_local_target(&ip.to_string())) {
        return TestTarget::Local;
    }
    TestTarget::Address(addrs[0].to_string())
}

fn is_local_target(server: &str) -> bool {
    let host = server.trim().trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    match bare.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => {
            v4.is_loopback() || v4.is_unspecified() || v4.is_link_local() || v4.is_multicast()
        }
        Ok(std::net::IpAddr::V6(v6)) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4.is_loopback()
                    || v4.is_unspecified()
                    || v4.is_link_local()
                    || v4.is_multicast();
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}

pub(crate) fn parse_proxy_uri(uri: &str) -> Option<ParsedProxyLink> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }

    let without_fragment = trimmed.split('#').next().unwrap_or("");
    let (head, query) = without_fragment.split_once('?')?;
    if query.is_empty() {
        return None;
    }

    let head_lower = head.to_ascii_lowercase();
    let kind = proxy_kind_from_head(&head_lower)?;
    let params = parse_query_params(query);

    let server = params.get("server")?.trim().to_string();
    if server.is_empty() {
        return None;
    }
    let port: i32 = params.get("port")?.trim().parse().ok()?;
    if !(1..=65535).contains(&port) {
        return None;
    }

    let (proxy_type, kind_label) = match kind {
        ProxyKind::Mtproto => {
            let secret = params.get("secret").cloned().unwrap_or_default();
            (
                tdlib::enums::ProxyType::Mtproto(tdlib::types::ProxyTypeMtproto { secret }),
                "MTProto".to_string(),
            )
        }
        ProxyKind::Socks5 => {
            let username = params
                .get("user")
                .or_else(|| params.get("username"))
                .cloned()
                .unwrap_or_default();
            let password = params
                .get("pass")
                .or_else(|| params.get("password"))
                .cloned()
                .unwrap_or_default();
            (
                tdlib::enums::ProxyType::Socks5(tdlib::types::ProxyTypeSocks5 {
                    username,
                    password,
                }),
                "SOCKS5".to_string(),
            )
        }
    };

    Some(ParsedProxyLink {
        server,
        port,
        proxy_type,
        kind_label,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProxyKind {
    Mtproto,
    Socks5,
}

fn proxy_kind_from_head(head_lower: &str) -> Option<ProxyKind> {
    if let Some(rest) = head_lower
        .strip_prefix("tg://")
        .or_else(|| head_lower.strip_prefix("tg:"))
    {
        let action = rest.trim_start_matches('/').trim_end_matches('/');
        return match action {
            "proxy" => Some(ProxyKind::Mtproto),
            "socks" => Some(ProxyKind::Socks5),
            _ => None,
        };
    }

    let after_scheme = head_lower
        .strip_prefix("https://")
        .or_else(|| head_lower.strip_prefix("http://"))
        .unwrap_or(head_lower);
    let (host, path) = after_scheme.split_once('/')?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    if !matches!(host, "t.me" | "telegram.me" | "telegram.dog") {
        return None;
    }
    match path.trim_matches('/') {
        "proxy" => Some(ProxyKind::Mtproto),
        "socks" => Some(ProxyKind::Socks5),
        _ => None,
    }
}

fn parse_query_params(query: &str) -> HashMap<String, String> {
    let mut params = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(raw_key).to_ascii_lowercase();
        if !key.is_empty() {
            params.insert(key, percent_decode(raw_value));
        }
    }
    params
}

/// Lossy percent-decoding that works on raw bytes (never slices a `str` at an
/// arbitrary offset, so multibyte input cannot panic). Malformed escapes are
/// kept verbatim.
pub(crate) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut decoded: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_value(bytes[i + 1]);
                let lo = hex_value(bytes[i + 2]);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    decoded.push((hi << 4) | lo);
                    i += 3;
                } else {
                    decoded.push(bytes[i]);
                    i += 1;
                }
            }
            byte => {
                decoded.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// The `https://t.me/proxy` or `https://t.me/socks` link that shares `proxy`, as TDLib's
/// removed `getProxyLink` built it; `None` for HTTP and web proxies, which have no share link.
pub(crate) fn proxy_share_link(proxy: &tdlib::types::Proxy) -> Option<String> {
    let enc = |value: &str| glib::Uri::escape_string(value, None, false).to_string();
    let base = format!("server={}&port={}", enc(&proxy.server), proxy.port);
    match &proxy.r#type {
        tdlib::enums::ProxyType::Mtproto(p) => {
            Some(format!("https://t.me/proxy?{base}&secret={}", enc(&p.secret)))
        }
        tdlib::enums::ProxyType::Socks5(p) => {
            let mut link = format!("https://t.me/socks?{base}");
            if !p.username.is_empty() || !p.password.is_empty() {
                link.push_str(&format!("&user={}&pass={}", enc(&p.username), enc(&p.password)));
            }
            Some(link)
        }
        tdlib::enums::ProxyType::Http(_) | tdlib::enums::ProxyType::Web(_) => None,
    }
}

fn proxy_detail_rows(link: &ParsedProxyLink) -> Vec<(String, String)> {
    let mut rows = vec![
        (gettext("Type"), link.kind_label.clone()),
        (gettext("Server"), link.server.clone()),
        (gettext("Port"), link.port.to_string()),
    ];
    match &link.proxy_type {
        tdlib::enums::ProxyType::Mtproto(tdlib::types::ProxyTypeMtproto { secret })
        | tdlib::enums::ProxyType::Web(tdlib::types::ProxyTypeWeb { secret, .. }) => {
            rows.push((
                gettext("Secret"),
                if secret.is_empty() {
                    gettext("Not set")
                } else {
                    gettext("Set (hidden)")
                },
            ));
        }
        tdlib::enums::ProxyType::Socks5(data) => {
            rows.push((
                gettext("Username"),
                if data.username.is_empty() {
                    gettext("Not set")
                } else {
                    data.username.clone()
                },
            ));
            rows.push((
                gettext("Password"),
                if data.password.is_empty() {
                    gettext("Not set")
                } else {
                    gettext("Set (hidden)")
                },
            ));
        }
        tdlib::enums::ProxyType::Http(data) => {
            rows.push((
                gettext("Username"),
                if data.username.is_empty() {
                    gettext("Not set")
                } else {
                    data.username.clone()
                },
            ));
        }
    }
    rows
}

pub(crate) fn show_import_proxy_dialog(
    parent: Option<&gtk::Window>,
    client_id: i32,
    link: ParsedProxyLink,
    on_connected: impl Fn(String) + 'static,
) -> adw::Window {
    let mut builder = adw::Window::builder()
        .title(gettext("Import Proxy"))
        .modal(true)
        .default_width(420);
    if let Some(parent_window) = parent {
        builder = builder.transient_for(parent_window);
    }
    let dialog = builder.build();

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&adw::HeaderBar::new());

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();

    let intro = gtk::Label::builder()
        .label(gettext(
            "Add this proxy from the link? Test & Connect pings it first and switches your connection only if it answers.",
        ))
        .wrap(true)
        .xalign(0.0)
        .build();
    content.append(&intro);

    // A link from a chat is untrusted: the proxy's operator sees which servers you reach
    // and can block or delay traffic. And switching replaces the route in use now.
    let mut caution = gettext(
        "Only use proxies you trust. A proxy link from a chat can come from anyone; the proxy's operator can see which servers you connect to. Test & Connect connects to the proxy directly from this computer.",
    );
    if let Some(bridge) = crate::proxy_bridge::active_bridge_handle() {
        caution.push_str("\n\n");
        caution.push_str(&gettext_f(
            "Your connection now goes through {route}. Test & Connect would replace it; Add Disabled keeps it.",
            &[("route", &bridge.transport_label)],
        ));
    }
    let caution_label = gtk::Label::builder()
        .label(caution)
        .wrap(true)
        .xalign(0.0)
        .build();
    caution_label.add_css_class("caption");
    content.append(&caution_label);

    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    list.add_css_class("boxed-list");
    for (title, value) in proxy_detail_rows(&link) {
        let row = adw::ActionRow::builder()
            .title(utils::escape(&title))
            .subtitle(utils::escape(&value))
            .build();
        list.append(&row);
    }
    content.append(&list);

    let status_label = gtk::Label::builder()
        .label(gettext("Not tested yet."))
        .wrap(true)
        .xalign(0.0)
        .build();
    status_label.add_css_class("caption");
    status_label.add_css_class("dim-label");
    content.append(&status_label);

    let buttons = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .halign(gtk::Align::End)
        .build();
    let cancel_button = gtk::Button::with_label(&gettext("_Cancel"));
    cancel_button.set_use_underline(true);
    let disabled_button = gtk::Button::with_label(&gettext("Add _Disabled"));
    disabled_button.set_use_underline(true);
    let connect_button = gtk::Button::with_label(&gettext("_Test & Connect"));
    connect_button.set_use_underline(true);
    connect_button.add_css_class("suggested-action");
    buttons.append(&cancel_button);
    buttons.append(&disabled_button);
    buttons.append(&connect_button);
    content.append(&buttons);

    cancel_button.connect_clicked(clone!(#[weak] dialog, move |_| {
        dialog.close();
    }));

    let link = Rc::new(link);
    let on_connected = Rc::new(on_connected);

    // The test dials the proxy from this computer, which the route forbids here.
    if crate::connection::direct_probe_blocked() {
        connect_button.set_sensitive(false);
        status_label.set_label(&gettext(
            "Testing would connect to the proxy directly from this computer, which Never connect directly or Tor forbids. You can still add it disabled.",
        ));
    }

    connect_button.connect_clicked(clone!(#[weak] dialog, #[weak] status_label, #[weak] connect_button, #[weak] disabled_button, #[strong] link, #[strong] on_connected, move |_| {
            // The route may have changed since the dialog opened (failover to Tor).
            if crate::connection::direct_probe_blocked() {
                connect_button.set_sensitive(false);
                status_label.set_label(&gettext(
                    "Testing would connect to the proxy directly from this computer, which Never connect directly or Tor forbids. You can still add it disabled.",
                ));
                return;
            }
            connect_button.set_sensitive(false);
            disabled_button.set_sensitive(false);
            status_label.set_label(&gettext("Connecting…"));
            let server = link.server.clone();
            let port = link.port;
            let proxy_type = link.proxy_type.clone();
            utils::spawn(clone!(#[weak] dialog, #[weak] status_label, #[weak] connect_button, #[weak] disabled_button, #[strong] on_connected, async move {
                    // A name in a chat link that points back at this computer is refused like
                    // a literal address would be: the test must not probe local ports. The
                    // test dials the address that was checked, not the name again.
                    let (host, port_for_lookup) = (server.clone(), port);
                    let target = gio::spawn_blocking(move || test_target(&host, port_for_lookup))
                        .await
                        .unwrap_or(TestTarget::Unresolvable);
                    let address = match target {
                        TestTarget::Address(address) => address,
                        TestTarget::Local => {
                            status_label.set_label(&gettext(
                                "This proxy's address points at this computer or its local link, so it was not tested or added.",
                            ));
                            disabled_button.set_sensitive(true);
                            return;
                        }
                        TestTarget::Unresolvable => {
                            status_label.set_label(&gettext(
                                "This proxy's address could not be looked up, so it was not tested.",
                            ));
                            disabled_button.set_sensitive(true);
                            connect_button.set_sensitive(true);
                            return;
                        }
                    };
                    // The route may have changed during the lookup.
                    if crate::connection::direct_probe_blocked() {
                        status_label.set_label(&gettext(
                            "Testing would connect to the proxy directly from this computer, which Never connect directly or Tor forbids. You can still add it disabled.",
                        ));
                        disabled_button.set_sensitive(true);
                        return;
                    }
                    // Tested before it is saved, so a failed test never touches the list
                    // (TDLib hands back the existing entry for an identical proxy, which
                    // must never be removed because of this test). It is added disabled and
                    // made the route only when it answers.
                    let candidate = tdlib::types::Proxy {
                        server: address,
                        port,
                        r#type: proxy_type.clone(),
                    };
                    let pinged = glib::future_with_timeout(
                        std::time::Duration::from_secs(15),
                        tdlib::functions::ping_proxy(Some(candidate), client_id),
                    )
                    .await;
                    let ms = match pinged {
                        Ok(Ok(tdlib::enums::Seconds::Seconds(sec))) => {
                            (sec.seconds * 1000.0).round() as i64
                        }
                        failure => {
                            let message = match failure {
                                Ok(Err(e)) => e.message,
                                _ => gettext("no answer"),
                            };
                            status_label.set_label(&gettext_f(
                                "The proxy did not answer, so it was not added: {error}",
                                &[("error", &message)],
                            ));
                            connect_button.set_sensitive(true);
                            disabled_button.set_sensitive(true);
                            return;
                        }
                    };
                    let known_before = known_proxy_ids(client_id).await;
                    match crate::proxy_manager::add_proxy(
                        server.clone(),
                        port,
                        false,
                        proxy_type,
                        client_id,
                    )
                    .await
                    {
                        Ok(tdlib::enums::AddedProxy::AddedProxy(added)) => {
                            match crate::connection::select(
                                &crate::connection::EntryId::Proxy(added.id),
                                client_id,
                            )
                            .await
                            {
                                Ok(_) => {
                                    status_label.set_label(&gettext_f(
                                        "Connected via {server}:{port} · {ms} ms",
                                        &[
                                            ("server", &server),
                                            ("port", &port.to_string()),
                                            ("ms", &ms.to_string()),
                                        ],
                                    ));
                                    (*on_connected)(format!("{server}:{port}"));
                                    glib::timeout_add_local_once(
                                        std::time::Duration::from_millis(1200),
                                        clone!(#[weak] dialog, move || {
                                            dialog.close();
                                        }),
                                    );
                                }
                                Err(message) => {
                                    if created_by_this_import(&known_before, added.id) {
                                        let _ = tdlib::functions::remove_proxy(added.id, client_id).await;
                                    }
                                    crate::connection::reconcile(client_id).await;
                                    status_label.set_label(&gettext_f(
                                        "Could not switch to the proxy: {error}",
                                        &[("error", &message)],
                                    ));
                                    connect_button.set_sensitive(true);
                                    disabled_button.set_sensitive(true);
                                }
                            }
                        }
                        Err(e) => {
                            status_label.set_label(&gettext_f(
                                "Failed to add proxy: {error}",
                                &[("error", &e.message)],
                            ));
                            connect_button.set_sensitive(true);
                            disabled_button.set_sensitive(true);
                        }
                    }
                }
            ));
        }
    ));

    disabled_button.connect_clicked(clone!(#[weak] dialog, #[weak] status_label, #[weak] connect_button, #[weak] disabled_button, #[strong] link, move |_| {
            connect_button.set_sensitive(false);
            disabled_button.set_sensitive(false);
            status_label.set_label(&gettext("Saving…"));
            let server = link.server.clone();
            let port = link.port;
            let proxy_type = link.proxy_type.clone();
            utils::spawn(clone!(#[weak] dialog, #[weak] status_label, #[weak] connect_button, #[weak] disabled_button, async move {
                    match crate::proxy_manager::add_proxy(
                        server,
                        port,
                        false,
                        proxy_type,
                        client_id,
                    )
                    .await
                    {
                        Ok(_) => {
                            status_label.set_label(&gettext(
                                "Proxy saved (disabled). Enable it any time from Preferences.",
                            ));
                            glib::timeout_add_local_once(
                                std::time::Duration::from_millis(1200),
                                clone!(#[weak] dialog, move || {
                                    dialog.close();
                                }),
                            );
                        }
                        Err(e) => {
                            status_label.set_label(&gettext_f(
                                "Failed to add proxy: {error}",
                                &[("error", &e.message)],
                            ));
                            connect_button.set_sensitive(true);
                            disabled_button.set_sensitive(true);
                        }
                    }
                }
            ));
        }
    ));

    toolbar_view.set_content(Some(&content));
    dialog.set_content(Some(&toolbar_view));

    let key_ctrl = gtk::EventControllerKey::new();
    key_ctrl.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
        if key == gtk::gdk::Key::Escape {
            dialog.close();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    }));
    dialog.add_controller(key_ctrl);
    dialog.present();
    dialog
}

/// Ids of the proxies TDLib has saved right now; `None` when the list cannot be read.
async fn known_proxy_ids(client_id: i32) -> Option<Vec<i32>> {
    match tdlib::functions::get_proxies(client_id).await {
        Ok(tdlib::enums::AddedProxies::AddedProxies(data)) => {
            Some(data.proxies.iter().map(|p| p.id).collect())
        }
        Err(_) => None,
    }
}

/// Whether `id` appeared because of this import. An unreadable list counts as "existed":
/// leaving a stray disabled entry is harmless, deleting the user's proxy is not.
fn created_by_this_import(known_before: &Option<Vec<i32>>, id: i32) -> bool {
    known_before.as_ref().is_some_and(|ids| !ids.contains(&id))
}

#[cfg(test)]
mod tests {
    use super::created_by_this_import;

    #[test]
    fn only_new_entries_are_removed_after_a_failed_import() {
        assert!(created_by_this_import(&Some(vec![1, 2]), 3));
        assert!(!created_by_this_import(&Some(vec![1, 2]), 2));
        assert!(!created_by_this_import(&None, 3));
    }

    use super::{parse_chat_proxy_link, parse_proxy_uri, proxy_share_link};

    #[test]
    fn chat_links_refuse_local_servers() {
        use std::net::{Ipv4Addr, Ipv6Addr};
        // Built in code: addresses written out in sources read as real ones to scanners.
        let v4 = |a, b, c, d| Ipv4Addr::new(a, b, c, d).to_string();
        let link_local_v6 = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1).to_string();
        let multicast_v6 = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1).to_string();
        for server in [
            "127.0.0.1".to_string(), v4(127, 8, 8, 8), "0.0.0.0".to_string(), v4(169, 254, 1, 1),
            v4(224, 0, 0, 1), "[::1]".to_string(), "::1".to_string(), format!("[{link_local_v6}]"),
            multicast_v6, "::ffff:127.0.0.1".to_string(), "localhost".to_string(),
            "LOCALHOST.".to_string(), "a.localhost".to_string(),
        ] {
            let uri = format!("tg://socks?server={server}&port=1080");
            assert!(parse_chat_proxy_link(&uri).is_none(), "{server}");
        }
        for server in [
            "proxy.example.com".to_string(), "192.0.2.2".to_string(), v4(192, 168, 7, 5),
            "2001:db8::1".to_string(), "notlocalhost".to_string(),
        ] {
            let uri = format!("tg://socks?server={server}&port=1080");
            assert!(parse_chat_proxy_link(&uri).is_some(), "{server}");
        }
        // Manual entry still takes loopback.
        assert!(parse_proxy_uri("tg://socks?server=127.0.0.1&port=1080").is_some());
    }

    #[test]
    fn chat_link_test_targets_are_checked_addresses() {
        use super::{test_target, TestTarget};
        assert_eq!(test_target("localhost", 1080), TestTarget::Local);
        assert_eq!(test_target("127.0.0.1", 1080), TestTarget::Local);
        assert_eq!(test_target("[::1]", 1080), TestTarget::Local);
        assert_eq!(test_target("192.0.2.2", 1080), TestTarget::Address("192.0.2.2".into()));
        assert_eq!(test_target("[2001:db8::1]", 1080), TestTarget::Address("2001:db8::1".into()));
        assert_eq!(test_target("proxy.example.com", -1), TestTarget::Unresolvable);
    }
    use tdlib::enums::ProxyType;
    use tdlib::types::{Proxy, ProxyTypeHttp, ProxyTypeMtproto, ProxyTypeSocks5};

    #[test]
    fn parses_tg_mtproto_proxy() {
        let link = parse_proxy_uri(
            "tg://proxy?server=proxy.example.com&port=443&secret=ee1234abcd",
        )
        .expect("tg mtproto link should parse");
        assert_eq!(link.server, "proxy.example.com");
        assert_eq!(link.port, 443);
        assert_eq!(link.kind_label, "MTProto");
        match &link.proxy_type {
            tdlib::enums::ProxyType::Mtproto(data) => {
                assert_eq!(data.secret, "ee1234abcd");
            }
            other => panic!("expected MTProto proxy, got {other:?}"),
        }
    }

    #[test]
    fn parses_tg_socks_with_auth() {
        let link = parse_proxy_uri(
            "tg://socks?server=192.0.2.2&port=1080&user=alice&pass=s3cret",
        )
        .expect("tg socks link should parse");
        assert_eq!(link.server, "192.0.2.2");
        assert_eq!(link.port, 1080);
        assert_eq!(link.kind_label, "SOCKS5");
        match &link.proxy_type {
            tdlib::enums::ProxyType::Socks5(data) => {
                assert_eq!(data.username, "alice");
                assert_eq!(data.password, "s3cret");
            }
            other => panic!("expected SOCKS5 proxy, got {other:?}"),
        }
    }

    #[test]
    fn keeps_plus_in_socks_password() {
        let link = parse_proxy_uri("tg://socks?server=192.0.2.2&port=1080&user=alice&pass=a+b")
            .expect("tg socks link should parse");
        match &link.proxy_type {
            tdlib::enums::ProxyType::Socks5(data) => assert_eq!(data.password, "a+b"),
            other => panic!("expected SOCKS5 proxy, got {other:?}"),
        }
    }

    #[test]
    fn parses_tg_socks_without_auth() {
        let link = parse_proxy_uri("tg://socks?server=socks.example.org&port=9050")
            .expect("tg socks link without auth should parse");
        assert_eq!(link.server, "socks.example.org");
        assert_eq!(link.port, 9050);
        match &link.proxy_type {
            tdlib::enums::ProxyType::Socks5(data) => {
                assert_eq!(data.username, "");
                assert_eq!(data.password, "");
            }
            other => panic!("expected SOCKS5 proxy, got {other:?}"),
        }
    }

    #[test]
    fn parses_https_tme_proxy() {
        let link = parse_proxy_uri(
            "https://t.me/proxy?server=mtproto.example.net&port=8443&secret=dd00112233",
        )
        .expect("https t.me proxy link should parse");
        assert_eq!(link.server, "mtproto.example.net");
        assert_eq!(link.port, 8443);
        assert_eq!(link.kind_label, "MTProto");
    }

    #[test]
    fn parses_https_telegram_me_socks() {
        let link = parse_proxy_uri(
            "https://telegram.me/socks?server=198.51.100.10&port=1081",
        )
        .expect("https telegram.me socks link should parse");
        assert_eq!(link.server, "198.51.100.10");
        assert_eq!(link.port, 1081);
        assert_eq!(link.kind_label, "SOCKS5");
    }

    #[test]
    fn decodes_percent_encoded_values() {
        let link = parse_proxy_uri(
            "tg://socks?server=proxy%2Eexample.com&port=1080&user=john%40doe&pass=p%40ss%3Aword",
        )
        .expect("percent-encoded socks link should parse");
        assert_eq!(link.server, "proxy.example.com");
        match &link.proxy_type {
            tdlib::enums::ProxyType::Socks5(data) => {
                assert_eq!(data.username, "john@doe");
                assert_eq!(data.password, "p@ss:word");
            }
            other => panic!("expected SOCKS5 proxy, got {other:?}"),
        }
    }

    #[test]
    fn rejects_invalid_ports() {
        assert!(parse_proxy_uri("tg://proxy?server=a.example&port=0&secret=x").is_none());
        assert!(parse_proxy_uri("tg://proxy?server=a.example&port=65536&secret=x").is_none());
        assert!(parse_proxy_uri("tg://proxy?server=a.example&port=abc&secret=x").is_none());
        assert!(parse_proxy_uri("tg://proxy?server=a.example&secret=x").is_none());
        assert!(parse_proxy_uri("tg://proxy?port=443&secret=x").is_none());
    }

    #[test]
    fn rejects_non_proxy_uris() {
        assert!(parse_proxy_uri("tg://resolve?domain=durov").is_none());
        assert!(parse_proxy_uri("https://t.me/durov").is_none());
        assert!(
            parse_proxy_uri("https://example.com/proxy?server=a.example&port=443").is_none()
        );
        assert!(parse_proxy_uri("https://t.me/joinchat/abcdef").is_none());
        assert!(parse_proxy_uri("").is_none());
    }

    #[test]
    fn share_links_escape_and_parse_back() {
        let socks = Proxy {
            server: "socks.example.org".into(),
            port: 1080,
            r#type: ProxyType::Socks5(ProxyTypeSocks5 {
                username: "john@doe".into(),
                password: "p@ss:word&x".into(),
            }),
        };
        let link = proxy_share_link(&socks).expect("SOCKS5 proxies have a share link");
        assert_eq!(
            link,
            "https://t.me/socks?server=socks.example.org&port=1080&user=john%40doe&pass=p%40ss%3Aword%26x"
        );
        let parsed = parse_proxy_uri(&link).expect("our own link parses");
        assert_eq!((parsed.server.as_str(), parsed.port), ("socks.example.org", 1080));
        assert_eq!(parsed.proxy_type, socks.r#type);

        let mtproto = Proxy {
            server: "mt.example.net".into(),
            port: 443,
            r#type: ProxyType::Mtproto(ProxyTypeMtproto {
                secret: "ee1234abcd".into(),
            }),
        };
        assert_eq!(
            proxy_share_link(&mtproto).as_deref(),
            Some("https://t.me/proxy?server=mt.example.net&port=443&secret=ee1234abcd")
        );

        let open_socks = Proxy {
            r#type: ProxyType::Socks5(ProxyTypeSocks5::default()),
            ..socks
        };
        assert_eq!(
            proxy_share_link(&open_socks).as_deref(),
            Some("https://t.me/socks?server=socks.example.org&port=1080")
        );

        let http = Proxy {
            r#type: ProxyType::Http(ProxyTypeHttp::default()),
            ..mtproto
        };
        assert_eq!(proxy_share_link(&http), None);
    }

    #[test]
    fn percent_decode_handles_multibyte_input() {
        assert_eq!(super::percent_decode("%é"), "%é");
        assert_eq!(super::percent_decode("a%\u{1F600}b"), "a%\u{1F600}b");
        assert_eq!(super::percent_decode("%41%e2%82%ac"), "A\u{20AC}");
        assert!(parse_proxy_uri("tg://proxy?server=h&port=1&secret=%é%é%é").is_some());
    }
}

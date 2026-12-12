//! Add connection / Edit connection: one dialog for every proxy type.
//!
//! The paste field at the top reads Telegram proxy links and bridge addresses
//! and fills in the form. Check connection asks Telegram through the entry
//! before it is saved (a bridge is started for the check and stopped after).
//! Save adds the connection and switches to it.

use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use adw::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gio;
use gtk::glib;

use crate::connection;
use crate::connection::Detected;
use crate::connection::Entry;
use crate::connection::EntryId;
use crate::connection::EntrySource;
use crate::i18n::gettext_f;
use crate::proxy_bridge;
use crate::proxy_bridge::BridgeTransport;
use crate::proxy_manager;
use crate::singbox_sidecar;
use crate::singbox_sidecar::Hysteria2Params;
use crate::singbox_sidecar::SingBoxOutbound;
use crate::singbox_sidecar::VlessParams;
use crate::singbox_sidecar::VlessSecurity;
use crate::singbox_sidecar::VlessTransport;
use crate::utils;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Mtproto,
    Socks5,
    Http,
    Shadowsocks,
    Socks5Tls,
    HttpsTls,
    Ssh,
    Vless,
    Hysteria2,
}

const KINDS: [Kind; 9] = [
    Kind::Mtproto,
    Kind::Socks5,
    Kind::Http,
    Kind::Shadowsocks,
    Kind::Socks5Tls,
    Kind::HttpsTls,
    Kind::Ssh,
    Kind::Vless,
    Kind::Hysteria2,
];

const SS_CIPHERS: [&str; 2] = ["chacha20-ietf-poly1305", "aes-256-gcm"];
const VLESS_SECURITIES: [&str; 2] = ["Reality", "TLS"];

impl Kind {
    fn index(self) -> u32 {
        KINDS.iter().position(|k| *k == self).unwrap_or(0) as u32
    }

    fn from_index(i: u32) -> Self {
        KINDS.get(i as usize).copied().unwrap_or(Kind::Mtproto)
    }

    pub(crate) fn name(self) -> String {
        match self {
            Kind::Mtproto => "MTProto".to_string(),
            Kind::Socks5 => "SOCKS5".to_string(),
            Kind::Http => "HTTP".to_string(),
            Kind::Shadowsocks => gettext("Shadowsocks"),
            Kind::Socks5Tls => gettext("SOCKS5 over TLS"),
            Kind::HttpsTls => gettext("HTTPS proxy"),
            Kind::Ssh => gettext("SSH server"),
            Kind::Vless => "VLESS".to_string(),
            Kind::Hysteria2 => "Hysteria2".to_string(),
        }
    }

    pub(crate) fn description(self) -> String {
        match self {
            Kind::Mtproto => {
                gettext("Telegram's own proxy type. Most shared proxy links are this.")
            }
            Kind::Socks5 => gettext("An ordinary proxy server"),
            Kind::Http => gettext("An ordinary web proxy"),
            Kind::Shadowsocks => gettext("Encrypted, and hard for a network to recognise"),
            Kind::Socks5Tls => {
                gettext("SOCKS5 inside an encrypted connection, with an optional certificate pin")
            }
            Kind::HttpsTls => gettext(
                "A web proxy inside an encrypted connection, with an optional certificate pin",
            ),
            Kind::Ssh => {
                gettext("Any server you can sign in to with an SSH key becomes your proxy")
            }
            Kind::Vless => gettext(
                "VLESS over Reality or TLS (via sing-box), designed to look like normal HTTPS traffic",
            ),
            Kind::Hysteria2 => gettext(
                "QUIC/UDP proxy (via sing-box) built for fast recovery on lossy or filtered networks",
            ),
        }
    }

    fn default_port(self) -> u16 {
        match self {
            Kind::Mtproto | Kind::HttpsTls | Kind::Vless | Kind::Hysteria2 => 443,
            Kind::Socks5 | Kind::Socks5Tls => 1080,
            Kind::Http => 8080,
            Kind::Shadowsocks => 8388,
            Kind::Ssh => 22,
        }
    }
}

/// Widgets of an open dialog (the QA sandbox drives them).
#[derive(Clone)]
pub(crate) struct ConnectionDialog {
    pub window: adw::Window,
    #[cfg_attr(not(feature = "qa"), allow(dead_code))] // read by the QA sandbox only
    pub link_row: adw::EntryRow,
    pub detected_label: gtk::Label,
    pub type_row: adw::ComboRow,
    pub server_row: adw::EntryRow,
    pub port_row: adw::EntryRow,
    pub user_row: adw::EntryRow,
    pub pass_row: adw::PasswordEntryRow,
    pub secret_row: adw::PasswordEntryRow,
    pub cipher_row: adw::ComboRow,
    pub sni_row: adw::EntryRow,
    pub pin_row: adw::EntryRow,
    pub http_only_row: adw::SwitchRow,
    pub key_row: adw::ActionRow,
    pub jump_row: adw::EntryRow,
    pub uuid_row: adw::PasswordEntryRow,
    pub vless_security_row: adw::ComboRow,
    pub reality_pbk_row: adw::EntryRow,
    pub reality_sid_row: adw::EntryRow,
    pub vless_flow_row: adw::SwitchRow,
    pub obfs_pass_row: adw::PasswordEntryRow,
    pub name_row: adw::EntryRow,
    pub result_label: gtk::Label,
    key_path: Rc<RefCell<String>>,
    alpn: Rc<RefCell<Vec<String>>>,
    vless_transport: Rc<RefCell<VlessTransport>>,
    vless_fp: Rc<RefCell<Option<String>>>,
    hy2_bandwidth: Rc<RefCell<(Option<u32>, Option<u32>)>>,
    applying_profile: Rc<Cell<bool>>,
    last_port_default: Rc<Cell<u16>>,
}

/// What the form describes, ready to save or check.
#[derive(Clone, Debug)]
pub(crate) enum Collected {
    Telegram {
        proxy: tdlib::types::Proxy,
        name: String,
    },
    Bridge {
        uri: String,
        name: String,
        kind: Kind,
    },
}

impl ConnectionDialog {
    fn kind(&self) -> Kind {
        Kind::from_index(self.type_row.selected())
    }

    /// Clears hidden imported protocol options so switching types or pasting a different
    /// profile never carries invisible transport/ALPN/fingerprint/bandwidth state over.
    fn reset_hidden_state(&self) {
        self.alpn.borrow_mut().clear();
        *self.vless_transport.borrow_mut() = VlessTransport::Tcp;
        *self.vless_fp.borrow_mut() = None;
        *self.hy2_bandwidth.borrow_mut() = (None, None);
    }

    fn update_visibility(&self) {
        let kind = self.kind();
        let tls = matches!(kind, Kind::Socks5Tls | Kind::HttpsTls);
        let vless = kind == Kind::Vless;
        let vless_reality = vless && self.vless_security_row.selected() == 0;
        let vless_tls = vless && self.vless_security_row.selected() == 1;
        let hy2 = kind == Kind::Hysteria2;
        self.type_row.set_subtitle(&kind.description());
        self.server_row.set_title(&if kind == Kind::Ssh {
            gettext("Sign in as (you@server)")
        } else {
            gettext("Server")
        });
        self.user_row
            .set_visible(matches!(kind, Kind::Socks5 | Kind::Http) || tls);
        self.pass_row.set_visible(
            matches!(kind, Kind::Socks5 | Kind::Http | Kind::Shadowsocks) || tls || hy2,
        );
        self.pass_row
            .set_title(&if matches!(kind, Kind::Shadowsocks | Kind::Hysteria2) {
                gettext("Password")
            } else {
                gettext("Password (optional)")
            });
        self.secret_row.set_visible(kind == Kind::Mtproto);
        self.cipher_row.set_visible(kind == Kind::Shadowsocks);
        self.uuid_row.set_visible(vless);
        self.vless_security_row.set_visible(vless);
        self.sni_row.set_visible(tls || vless || hy2);
        self.sni_row.set_title(&if vless_reality {
            gettext("Server name (SNI)")
        } else {
            gettext("Server name for TLS (optional)")
        });
        self.reality_pbk_row.set_visible(vless_reality);
        self.reality_sid_row.set_visible(vless_reality);
        self.vless_flow_row
            .set_visible(vless && matches!(*self.vless_transport.borrow(), VlessTransport::Tcp));
        self.obfs_pass_row.set_visible(hy2);
        self.pin_row.set_visible(tls || vless_tls || hy2);
        self.http_only_row.set_visible(kind == Kind::Http);
        self.key_row.set_visible(kind == Kind::Ssh);
        self.jump_row.set_visible(kind == Kind::Ssh);
        // Follow the type's default port unless the user typed their own.
        let port = self.port_row.text();
        let default = kind.default_port();
        if port.trim().is_empty() || port.trim() == self.last_port_default.get().to_string() {
            self.port_row.set_text(&default.to_string());
        }
        self.last_port_default.set(default);
    }

    fn set_key_path(&self, path: &str) {
        *self.key_path.borrow_mut() = path.to_string();
        self.key_row.set_subtitle(&if path.is_empty() {
            gettext("Your default SSH key")
        } else {
            utils::escape(path)
        });
    }

    fn set_result(&self, ok: Option<bool>, text: &str) {
        self.result_label.set_label(text);
        self.result_label.remove_css_class("success");
        self.result_label.remove_css_class("error");
        match ok {
            Some(true) => self.result_label.add_css_class("success"),
            Some(false) => self.result_label.add_css_class("error"),
            None => {}
        }
    }

    /// Fills the form from a pasted link or address.
    pub(crate) fn apply_detected(&self, detected: &Detected) {
        let was_applying = self.applying_profile.replace(true);
        self.reset_hidden_state();
        match detected {
            Detected::Telegram(link) => {
                let kind = match link.proxy_type {
                    tdlib::enums::ProxyType::Mtproto(_) => Kind::Mtproto,
                    tdlib::enums::ProxyType::Socks5(_) => Kind::Socks5,
                    tdlib::enums::ProxyType::Http(_) => Kind::Http,
                    tdlib::enums::ProxyType::Web(_) => {
                        self.detected_label.set_label(&gettext(
                            "Telegram Web proxies cannot be edited here",
                        ));
                        self.detected_label.add_css_class("error");
                        self.applying_profile.set(was_applying);
                        return;
                    }
                };
                self.type_row.set_selected(kind.index());
                self.server_row.set_text(&link.server);
                self.port_row.set_text(&link.port.to_string());
                match &link.proxy_type {
                    tdlib::enums::ProxyType::Mtproto(m) => self.secret_row.set_text(&m.secret),
                    tdlib::enums::ProxyType::Socks5(s) => {
                        self.user_row.set_text(&s.username);
                        self.pass_row.set_text(&s.password);
                    }
                    tdlib::enums::ProxyType::Http(h) => {
                        self.user_row.set_text(&h.username);
                        self.pass_row.set_text(&h.password);
                        self.http_only_row.set_active(h.http_only);
                    }
                    tdlib::enums::ProxyType::Web(_) => {}
                }
                self.detected_label.set_label(&gettext_f(
                    "Recognised: Telegram {kind} proxy",
                    &[("kind", &link.kind_label)],
                ));
            }
            Detected::Bridge(transport) => {
                self.apply_transport(transport);
                self.detected_label.set_label(&gettext_f(
                    "Recognised: {kind}",
                    &[("kind", &connection::bridge_kind_label(transport))],
                ));
            }
        }
        self.applying_profile.set(was_applying);
        self.detected_label.remove_css_class("error");
        self.set_result(None, "");
    }

    fn apply_transport(&self, transport: &BridgeTransport) {
        let was_applying = self.applying_profile.replace(true);
        self.reset_hidden_state();
        match transport {
            BridgeTransport::Socks5Tls(p) | BridgeTransport::HttpsConnectTls(p) => {
                let kind = if matches!(transport, BridgeTransport::Socks5Tls(_)) {
                    Kind::Socks5Tls
                } else {
                    Kind::HttpsTls
                };
                self.type_row.set_selected(kind.index());
                self.server_row.set_text(&p.host);
                self.port_row.set_text(&p.port.to_string());
                self.user_row.set_text(&p.username);
                self.pass_row.set_text(&p.password);
                self.sni_row.set_text(p.sni.as_deref().unwrap_or(""));
                self.pin_row.set_text(
                    &p.spki_pin_sha256
                        .as_ref()
                        .map(proxy_bridge::format_spki_pin_b64)
                        .unwrap_or_default(),
                );
                *self.alpn.borrow_mut() = p.alpn.clone();
            }
            BridgeTransport::ShadowsocksAead {
                host,
                port,
                cipher,
                password,
            } => {
                self.type_row.set_selected(Kind::Shadowsocks.index());
                self.server_row.set_text(host);
                self.port_row.set_text(&port.to_string());
                self.pass_row.set_text(password);
                let idx = SS_CIPHERS
                    .iter()
                    .position(|c| *c == cipher.as_str())
                    .unwrap_or(0);
                self.cipher_row.set_selected(idx as u32);
            }
            BridgeTransport::SshDynamic {
                user,
                host,
                port,
                identity_file,
                proxy_jump,
            } => {
                self.type_row.set_selected(Kind::Ssh.index());
                self.server_row.set_text(&format!("{user}@{host}"));
                self.port_row.set_text(&port.to_string());
                self.set_key_path(identity_file.as_deref().unwrap_or(""));
                self.jump_row.set_text(proxy_jump.as_deref().unwrap_or(""));
            }
            BridgeTransport::SingBox(SingBoxOutbound::Vless(v)) => {
                *self.vless_transport.borrow_mut() = v.transport.clone();
                self.type_row.set_selected(Kind::Vless.index());
                self.server_row.set_text(&v.host);
                self.port_row.set_text(&v.port.to_string());
                self.uuid_row.set_text(&v.uuid);
                self.vless_flow_row.set_active(v.flow.is_some());
                match &v.security {
                    VlessSecurity::Reality {
                        sni,
                        public_key,
                        short_id,
                        fingerprint,
                    } => {
                        self.vless_security_row.set_selected(0);
                        self.sni_row.set_text(sni);
                        self.reality_pbk_row.set_text(public_key);
                        self.reality_sid_row.set_text(short_id);
                        self.pin_row.set_text("");
                        *self.vless_fp.borrow_mut() = Some(fingerprint.clone());
                        self.alpn.borrow_mut().clear();
                    }
                    VlessSecurity::Tls {
                        sni,
                        alpn,
                        fingerprint,
                        spki_pin_sha256,
                    } => {
                        self.vless_security_row.set_selected(1);
                        self.sni_row.set_text(sni.as_deref().unwrap_or(""));
                        self.reality_pbk_row.set_text("");
                        self.reality_sid_row.set_text("");
                        self.pin_row.set_text(
                            &spki_pin_sha256
                                .as_ref()
                                .map(proxy_bridge::format_spki_pin_b64)
                                .unwrap_or_default(),
                        );
                        *self.vless_fp.borrow_mut() = fingerprint.clone();
                        *self.alpn.borrow_mut() = alpn.clone();
                    }
                }
                self.update_visibility();
            }
            BridgeTransport::SingBox(SingBoxOutbound::Hysteria2(h)) => {
                self.type_row.set_selected(Kind::Hysteria2.index());
                self.server_row.set_text(&h.host);
                self.port_row.set_text(&h.port.to_string());
                self.pass_row.set_text(&h.password);
                self.sni_row.set_text(h.sni.as_deref().unwrap_or(""));
                self.obfs_pass_row
                    .set_text(h.obfs_salamander_password.as_deref().unwrap_or(""));
                self.pin_row.set_text(
                    &h.spki_pin_sha256
                        .as_ref()
                        .map(proxy_bridge::format_spki_pin_b64)
                        .unwrap_or_default(),
                );
                *self.hy2_bandwidth.borrow_mut() = (h.up_mbps, h.down_mbps);
                self.update_visibility();
            }
            BridgeTransport::TorSocks { .. } | BridgeTransport::TorManaged { .. } => {}
        }
        self.applying_profile.set(was_applying);
    }

    /// Reads and checks the form.
    pub(crate) fn collect(&self) -> Result<Collected, String> {
        let kind = self.kind();
        let server_text = self.server_row.text().trim().to_string();
        if server_text.is_empty() {
            return Err(if kind == Kind::Ssh {
                gettext("Enter who to sign in as, like you@server")
            } else {
                gettext("Enter the server's address")
            });
        }
        let port: u16 = self
            .port_row
            .text()
            .trim()
            .parse()
            .ok()
            .filter(|p| *p != 0)
            .ok_or_else(|| gettext("Enter a port from 1 to 65535"))?;
        let name = self.name_row.text().trim().to_string();
        let user = self.user_row.text().trim().to_string();
        let pass = self.pass_row.text().to_string();
        let collected = match kind {
            Kind::Mtproto | Kind::Socks5 | Kind::Http => {
                let r#type = match kind {
                    Kind::Mtproto => {
                        let secret = self.secret_row.text().trim().to_string();
                        proxy_manager::validate_mtproto_secret(&secret)?;
                        tdlib::enums::ProxyType::Mtproto(tdlib::types::ProxyTypeMtproto { secret })
                    }
                    Kind::Http => tdlib::enums::ProxyType::Http(tdlib::types::ProxyTypeHttp {
                        username: user,
                        password: pass,
                        http_only: self.http_only_row.is_active(),
                    }),
                    _ => tdlib::enums::ProxyType::Socks5(tdlib::types::ProxyTypeSocks5 {
                        username: user,
                        password: pass,
                    }),
                };
                Collected::Telegram {
                    proxy: tdlib::types::Proxy {
                        server: server_text,
                        port: i32::from(port),
                        r#type,
                    },
                    name,
                }
            }
            Kind::Shadowsocks => {
                if pass.is_empty() {
                    return Err(gettext("Shadowsocks needs its password"));
                }
                let cipher = SS_CIPHERS[self.cipher_row.selected().min(1) as usize];
                Collected::Bridge {
                    uri: connection::build::shadowsocks(&server_text, port, cipher, &pass),
                    name,
                    kind,
                }
            }
            Kind::Socks5Tls | Kind::HttpsTls => Collected::Bridge {
                uri: connection::build::tls(
                    kind == Kind::HttpsTls,
                    &server_text,
                    port,
                    &user,
                    &pass,
                    &self.sni_row.text(),
                    &self.pin_row.text(),
                    &self.alpn.borrow(),
                ),
                name,
                kind,
            },
            Kind::Ssh => {
                let (login, host) = server_text
                    .rsplit_once('@')
                    .filter(|(u, h)| !u.is_empty() && !h.is_empty())
                    .ok_or_else(|| gettext("Enter who to sign in as, like you@server"))?;
                Collected::Bridge {
                    uri: connection::build::ssh(
                        login,
                        host,
                        port,
                        &self.key_path.borrow(),
                        &self.jump_row.text(),
                    ),
                    name,
                    kind,
                }
            }
            Kind::Vless => {
                let host = singbox_sidecar::validate_host(&server_text)?;
                let uuid_raw = self.uuid_row.text().trim().to_string();
                if uuid_raw.is_empty() {
                    return Err(gettext("VLESS needs a UUID"));
                }
                let uuid = singbox_sidecar::validate_uuid(&uuid_raw)?;
                let sni = self.sni_row.text().trim().to_string();
                let security = if self.vless_security_row.selected() == 0 {
                    if sni.is_empty() {
                        return Err(gettext("VLESS Reality needs a server name (SNI)"));
                    }
                    let pbk = self.reality_pbk_row.text().trim().to_string();
                    if pbk.is_empty() {
                        return Err(gettext("VLESS Reality needs its public key"));
                    }
                    let sid = self.reality_sid_row.text().trim().to_string();
                    let fp = self
                        .vless_fp
                        .borrow()
                        .clone()
                        .unwrap_or_else(|| "chrome".to_string());
                    VlessSecurity::Reality {
                        sni,
                        public_key: pbk,
                        short_id: sid,
                        fingerprint: fp,
                    }
                } else {
                    let pin_raw = self.pin_row.text().trim().to_string();
                    let spki_pin_sha256 = if pin_raw.is_empty() {
                        None
                    } else {
                        Some(proxy_bridge::parse_spki_pin(&pin_raw).ok_or_else(|| {
                            gettext("Certificate pin must be sha256/<base64> or 64 hex characters")
                        })?)
                    };
                    VlessSecurity::Tls {
                        sni: (!sni.is_empty()).then_some(sni),
                        alpn: self.alpn.borrow().clone(),
                        fingerprint: self.vless_fp.borrow().clone(),
                        spki_pin_sha256,
                    }
                };
                let transport = self.vless_transport.borrow().clone();
                let flow = (matches!(transport, VlessTransport::Tcp)
                    && self.vless_flow_row.is_active())
                .then(|| "xtls-rprx-vision".to_string());
                let outbound = SingBoxOutbound::Vless(VlessParams {
                    host,
                    port,
                    uuid,
                    flow,
                    security,
                    transport,
                });
                Collected::Bridge {
                    uri: connection::build::singbox(&outbound)?,
                    name,
                    kind,
                }
            }
            Kind::Hysteria2 => {
                let host = singbox_sidecar::validate_host(&server_text)?;
                if pass.is_empty() {
                    return Err(gettext("Hysteria2 needs its password"));
                }
                let sni = self.sni_row.text().trim().to_string();
                let obfs_pw = self.obfs_pass_row.text().to_string();
                let pin_raw = self.pin_row.text().trim().to_string();
                let spki_pin_sha256 = if pin_raw.is_empty() {
                    None
                } else {
                    Some(proxy_bridge::parse_spki_pin(&pin_raw).ok_or_else(|| {
                        gettext("Certificate pin must be sha256/<base64> or 64 hex characters")
                    })?)
                };
                let (up_mbps, down_mbps) = *self.hy2_bandwidth.borrow();
                let outbound = SingBoxOutbound::Hysteria2(Hysteria2Params {
                    host,
                    port,
                    password: pass,
                    sni: (!sni.is_empty()).then_some(sni),
                    obfs_salamander_password: (!obfs_pw.is_empty()).then_some(obfs_pw),
                    spki_pin_sha256,
                    up_mbps,
                    down_mbps,
                });
                Collected::Bridge {
                    uri: connection::build::singbox(&outbound)?,
                    name,
                    kind,
                }
            }
        };
        if let Collected::Bridge { uri, .. } = &collected {
            proxy_bridge::parse_bridge_uri(uri)?;
        }
        Ok(collected)
    }
}

fn friendly_bridge_error(kind: Kind, error: &str) -> String {
    if kind == Kind::Ssh && (error.contains("SSH tunnel exited") || error.contains("SSH dynamic")) {
        return gettext(
            "SSH couldn't sign in. Check the address and your key, and that the server is already in your known hosts.",
        );
    }
    if matches!(kind, Kind::Vless | Kind::Hysteria2) && error.contains("not installed") {
        return gettext(
            "sing-box is not installed. Install the sing-box package (deb.sagernet.org) to use VLESS or Hysteria2 connections.",
        );
    }
    error.to_string()
}

/// Starts the bridge, asks Telegram through it, and stops it again.
async fn check_bridge(uri: String, kind: Kind, client_id: i32) -> Result<u128, String> {
    // The test bridge connects to its server from this computer.
    if crate::connection::direct_probe_blocked() {
        return Err(gettext("Not checked: Never connect directly or Tor forbids connecting from this computer"));
    }
    let transport = proxy_bridge::parse_bridge_uri(&uri)?;
    let handle = gio::spawn_blocking(move || proxy_bridge::start_local_bridge(transport))
        .await
        .map_err(|_| gettext("Starting the connection was interrupted"))?
        .map_err(|e| friendly_bridge_error(kind, &e))?;
    let started = Instant::now();
    let result =
        tdlib::functions::test_proxy(proxy_manager::bridge_proxy(&handle), 2, 10.0, client_id)
            .await;
    let elapsed = started.elapsed().as_millis();
    handle.stop();
    result.map(|()| elapsed).map_err(|e| e.message)
}

/// Opens the dialog. `existing` edits a saved connection; `on_done` gets the
/// connection that was saved.
pub(crate) fn show(
    parent: Option<&gtk::Window>,
    client_id: Option<i32>,
    existing: Option<Entry>,
    on_done: impl Fn(EntryId) + 'static,
) -> Rc<ConnectionDialog> {
    let editing = existing.is_some();
    let window = adw::Window::builder()
        .title(if editing {
            gettext("Edit connection")
        } else {
            gettext("Add connection")
        })
        .modal(true)
        .default_width(460)
        .build();
    crate::theme::mark_reading_surface(&window);
    if let Some(parent) = parent {
        window.set_transient_for(Some(parent));
    }

    let header = adw::HeaderBar::new();
    header.set_show_end_title_buttons(false);
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    let save = gtk::Button::with_label(&gettext("Save"));
    save.add_css_class("suggested-action");
    header.pack_start(&cancel);
    header.pack_end(&save);

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .margin_top(8)
        .margin_bottom(18)
        .margin_start(16)
        .margin_end(16)
        .build();

    let link_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    link_list.add_css_class("boxed-list");
    let link_row = adw::EntryRow::builder()
        .title(gettext("Paste a link or address"))
        .build();
    let paste = gtk::Button::builder()
        .icon_name("edit-paste-symbolic")
        .tooltip_text(gettext("Paste"))
        .valign(gtk::Align::Center)
        .build();
    paste.add_css_class("flat");
    link_row.add_suffix(&paste);
    link_list.append(&link_row);
    body.append(&link_list);

    let detected_label = gtk::Label::builder()
        .label(gettext("Telegram proxy links, vless://, hysteria2://, ss://, socks5s://, https-proxy:// and ssh:// addresses fill in the form."))
        .wrap(true)
        .xalign(0.0)
        .margin_start(4)
        .margin_end(4)
        .build();
    detected_label.add_css_class("caption");
    detected_label.add_css_class("dim-label");
    body.append(&detected_label);

    let form = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    form.add_css_class("boxed-list");
    form.set_margin_top(6);

    let names: Vec<String> = KINDS.iter().map(|k| k.name()).collect();
    let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let type_row = adw::ComboRow::builder()
        .title(gettext("Type"))
        .model(&gtk::StringList::new(&name_refs))
        .build();
    // The type list shows what each type is.
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().expect("list item");
        let b = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .margin_top(4)
            .margin_bottom(4)
            .build();
        let title = gtk::Label::builder().xalign(0.0).build();
        title.add_css_class("heading");
        let desc = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .max_width_chars(42)
            .build();
        desc.add_css_class("caption");
        desc.add_css_class("dim-label");
        b.append(&title);
        b.append(&desc);
        item.set_child(Some(&b));
    });
    factory.connect_bind(|_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().expect("list item");
        let (Some(b), Some(_)) = (item.child().and_downcast::<gtk::Box>(), item.item()) else {
            return;
        };
        let kind = Kind::from_index(item.position());
        if let Some(title) = b.first_child().and_downcast::<gtk::Label>() {
            title.set_label(&kind.name());
            if let Some(desc) = title.next_sibling().and_downcast::<gtk::Label>() {
                desc.set_label(&kind.description());
            }
        }
    });
    type_row.set_list_factory(Some(&factory));

    let server_row = adw::EntryRow::builder().title(gettext("Server")).build();
    let port_row = adw::EntryRow::builder()
        .title(gettext("Port"))
        .input_purpose(gtk::InputPurpose::Digits)
        .build();
    let user_row = adw::EntryRow::builder()
        .title(gettext("User name (optional)"))
        .build();
    let pass_row = adw::PasswordEntryRow::builder()
        .title(gettext("Password (optional)"))
        .build();
    let secret_row = adw::PasswordEntryRow::builder()
        .title(gettext("Secret"))
        .build();
    let cipher_row = adw::ComboRow::builder()
        .title(gettext("Encryption"))
        .model(&gtk::StringList::new(&SS_CIPHERS))
        .build();
    let sni_row = adw::EntryRow::builder()
        .title(gettext("Server name for TLS (optional)"))
        .build();
    let pin_row = adw::EntryRow::builder()
        .title(gettext("Certificate pin (optional, sha256/…)"))
        .build();
    let http_only_row = adw::SwitchRow::builder()
        .title(gettext("HTTP only"))
        .subtitle(gettext("For proxies that don't allow CONNECT"))
        .build();
    let key_row = adw::ActionRow::builder().title(gettext("Key")).build();
    let choose_key = gtk::Button::builder()
        .label(gettext("Choose…"))
        .valign(gtk::Align::Center)
        .build();
    let clear_key = gtk::Button::builder()
        .icon_name("edit-clear-symbolic")
        .tooltip_text(gettext("Use your default SSH key"))
        .valign(gtk::Align::Center)
        .build();
    clear_key.add_css_class("flat");
    key_row.add_suffix(&clear_key);
    key_row.add_suffix(&choose_key);
    let jump_row = adw::EntryRow::builder()
        .title(gettext("Through another server (optional)"))
        .build();
    let uuid_row = adw::PasswordEntryRow::builder()
        .title(gettext("UUID"))
        .build();
    let vless_security_row = adw::ComboRow::builder()
        .title(gettext("Security"))
        .model(&gtk::StringList::new(&VLESS_SECURITIES))
        .build();
    let reality_pbk_row = adw::EntryRow::builder()
        .title(gettext("Reality public key"))
        .build();
    let reality_sid_row = adw::EntryRow::builder()
        .title(gettext("Reality short ID (optional)"))
        .build();
    let vless_flow_row = adw::SwitchRow::builder()
        .title(gettext("XTLS Vision flow"))
        .subtitle(gettext("Recommended for Reality over TCP"))
        .active(true)
        .build();
    let obfs_pass_row = adw::PasswordEntryRow::builder()
        .title(gettext("Salamander obfuscation password (optional)"))
        .build();
    let name_row = adw::EntryRow::builder()
        .title(gettext("Name (optional)"))
        .build();

    for row in [
        type_row.upcast_ref::<gtk::Widget>(),
        server_row.upcast_ref(),
        port_row.upcast_ref(),
        user_row.upcast_ref(),
        pass_row.upcast_ref(),
        secret_row.upcast_ref(),
        cipher_row.upcast_ref(),
        uuid_row.upcast_ref(),
        vless_security_row.upcast_ref(),
        sni_row.upcast_ref(),
        reality_pbk_row.upcast_ref(),
        reality_sid_row.upcast_ref(),
        vless_flow_row.upcast_ref(),
        obfs_pass_row.upcast_ref(),
        pin_row.upcast_ref(),
        http_only_row.upcast_ref(),
        key_row.upcast_ref(),
        jump_row.upcast_ref(),
        name_row.upcast_ref(),
    ] {
        form.append(row);
    }
    body.append(&form);

    let check_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(10)
        .margin_top(6)
        .build();
    let check_button = gtk::Button::with_label(&gettext("Check connection"));
    let result_label = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .hexpand(true)
        .build();
    check_box.append(&check_button);
    check_box.append(&result_label);
    body.append(&check_box);

    let ssh_hint = gtk::Label::builder()
        .label(gettext(
            "SSH uses your key and never accepts a server it doesn't already know, so the server must be in your known hosts. Messenger runs the tunnel while this connection is in use.",
        ))
        .wrap(true)
        .xalign(0.0)
        .margin_start(4)
        .build();
    ssh_hint.add_css_class("caption");
    ssh_hint.add_css_class("dim-label");
    body.append(&ssh_hint);

    let singbox_hint = gtk::Label::builder()
        .label(if singbox_sidecar::is_installed() {
            gettext("Apsis Messenger runs sing-box in the background while this connection is in use.")
        } else {
            gettext("Requires the sing-box package (deb.sagernet.org). Install sing-box before activating this connection.")
        })
        .wrap(true)
        .xalign(0.0)
        .margin_start(4)
        .build();
    singbox_hint.add_css_class("caption");
    singbox_hint.add_css_class("dim-label");
    body.append(&singbox_hint);

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(640)
        .child(&adw::Clamp::builder().maximum_size(520).child(&body).build())
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&scroller));
    window.set_content(Some(&toolbar));

    let dialog = Rc::new(ConnectionDialog {
        window: window.clone(),
        link_row: link_row.clone(),
        detected_label: detected_label.clone(),
        type_row: type_row.clone(),
        server_row,
        port_row,
        user_row,
        pass_row,
        secret_row,
        cipher_row,
        sni_row,
        pin_row,
        http_only_row,
        key_row,
        jump_row,
        uuid_row,
        vless_security_row: vless_security_row.clone(),
        reality_pbk_row,
        reality_sid_row,
        vless_flow_row,
        obfs_pass_row,
        name_row,
        result_label,
        key_path: Rc::new(RefCell::new(String::new())),
        alpn: Rc::new(RefCell::new(Vec::new())),
        vless_transport: Rc::new(RefCell::new(VlessTransport::Tcp)),
        vless_fp: Rc::new(RefCell::new(None)),
        hy2_bandwidth: Rc::new(RefCell::new((None, None))),
        applying_profile: Rc::new(Cell::new(false)),
        last_port_default: Rc::new(Cell::new(Kind::Mtproto.default_port())),
    });
    // The dialog state holds the window, so the window may hold the state
    // only until it closes; every other handler holds it weakly. Dropping it
    // then breaks the cycle and frees both. GTK 4's window close does not emit
    // "hide", so both close-request (Cancel, Escape, Save) and unmap (a
    // destroy that skips close-request) release it.
    let keep: Rc<RefCell<Option<Rc<ConnectionDialog>>>> =
        Rc::new(RefCell::new(Some(dialog.clone())));
    {
        let keep = keep.clone();
        window.connect_close_request(move |_| {
            keep.borrow_mut().take();
            glib::Propagation::Proceed
        });
    }
    window.connect_unmap(move |_| {
        keep.borrow_mut().take();
    });
    dialog.set_key_path("");
    dialog.update_visibility();
    ssh_hint.set_visible(dialog.kind() == Kind::Ssh);
    singbox_hint.set_visible(matches!(dialog.kind(), Kind::Vless | Kind::Hysteria2));

    {
        let weak = Rc::downgrade(&dialog);
        type_row.connect_selected_notify(clone!(#[weak] ssh_hint, #[weak] singbox_hint, move |_| {
            let Some(d) = weak.upgrade() else { return };
            if !d.applying_profile.get() {
                d.reset_hidden_state();
            }
            d.update_visibility();
            ssh_hint.set_visible(d.kind() == Kind::Ssh);
            singbox_hint.set_visible(matches!(d.kind(), Kind::Vless | Kind::Hysteria2));
        }));
    }
    {
        let weak = Rc::downgrade(&dialog);
        vless_security_row.connect_selected_notify(move |_| {
            if let Some(d) = weak.upgrade() {
                d.update_visibility();
            }
        });
    }

    // Prefill when editing.
    let editing_unsupported_web = matches!(
        existing.as_ref().map(|e| &e.source),
        Some(EntrySource::Proxy(added)) if matches!(added.proxy.r#type, tdlib::enums::ProxyType::Web(_))
    );
    let editing_id: Option<EntryId> = existing.as_ref().map(|e| e.id.clone());
    let editing_comment: Option<(i32, bool)> = match existing.as_ref().map(|e| &e.source) {
        Some(EntrySource::Proxy(added)) => {
            let kind = match &added.proxy.r#type {
                tdlib::enums::ProxyType::Mtproto(_) => "MTProto",
                tdlib::enums::ProxyType::Socks5(_) => "SOCKS5",
                tdlib::enums::ProxyType::Http(_) => "HTTP",
                tdlib::enums::ProxyType::Web(_) => "Web",
            };
            dialog.apply_detected(&Detected::Telegram(crate::proxy_links::ParsedProxyLink {
                server: added.proxy.server.clone(),
                port: added.proxy.port,
                proxy_type: added.proxy.r#type.clone(),
                kind_label: kind.to_string(),
            }));
            dialog.name_row.set_text(added.comment.trim());
            Some((added.id, added.is_enabled))
        }
        Some(EntrySource::Bridge(profile)) => {
            if let Ok(transport) = proxy_bridge::parse_bridge_uri(&profile.uri) {
                dialog.apply_transport(&transport);
            }
            dialog.name_row.set_text(&profile.name);
            None
        }
        _ => None,
    };
    if editing {
        link_list.set_visible(false);
        detected_label.set_visible(false);
        type_row.set_sensitive(false);
    }
    if editing_unsupported_web {
        save.set_sensitive(false);
        check_button.set_sensitive(false);
        dialog.set_result(
            Some(false),
            &gettext("Telegram Web proxies cannot be edited here"),
        );
    }

    // Pasting or typing a link fills the form.
    {
        let weak = Rc::downgrade(&dialog);
        link_row.connect_changed(move |row| {
            let Some(d) = weak.upgrade() else { return };
            let text = row.text();
            let text = text.trim();
            if text.is_empty() {
                d.detected_label.set_label(&gettext(
                    "Telegram proxy links, vless://, hysteria2://, ss://, socks5s://, https-proxy:// and ssh:// addresses fill in the form.",
                ));
                d.detected_label.remove_css_class("error");
                return;
            }
            match connection::detect_link(text) {
                Ok(detected) => d.apply_detected(&detected),
                Err(e) => {
                    d.detected_label.set_label(&e);
                    d.detected_label.add_css_class("error");
                }
            }
        });
    }
    paste.connect_clicked(clone!(#[weak] link_row, move |button| {
        let clipboard = button.clipboard();
        clipboard.read_text_async(gio::Cancellable::NONE, clone!(#[weak] link_row, move |result| {
            if let Ok(Some(text)) = result {
                link_row.set_text(text.trim());
            }
        }));
    }));

    {
        let weak = Rc::downgrade(&dialog);
        choose_key.connect_clicked(clone!(#[weak] window, move |_| {
        let weak = weak.clone();
        let file_dialog = gtk::FileDialog::builder().title(gettext("Choose your SSH key")).modal(true).build();
        if let Some(home) = glib::home_dir().to_str() {
            file_dialog.set_initial_folder(Some(&gio::File::for_path(format!("{home}/.ssh"))));
        }
        file_dialog.open(Some(&window), gio::Cancellable::NONE, move |result| {
            if let Ok(file) = result {
                if let (Some(path), Some(d)) = (file.path(), weak.upgrade()) {
                    d.set_key_path(path.to_string_lossy().as_ref());
                }
            }
        });
    }));
    }
    {
        let weak = Rc::downgrade(&dialog);
        clear_key.connect_clicked(move |_| {
            if let Some(d) = weak.upgrade() {
                d.set_key_path("");
            }
        });
    }

    // Check connection.
    {
        let weak = Rc::downgrade(&dialog);
        check_button.connect_clicked(move |button| {
            let Some(d) = weak.upgrade() else { return };
            let collected = match d.collect() {
                Ok(c) => c,
                Err(e) => {
                    d.set_result(Some(false), &e);
                    return;
                }
            };
            let Some(cid) = client_id else {
                d.set_result(
                    Some(false),
                    &gettext("Sign in to Telegram first to check a connection"),
                );
                return;
            };
            // Both kinds of check dial a server from this computer (a bridge test starts its
            // own transport): neither runs while the route forbids direct connections.
            if crate::connection::direct_probe_blocked() {
                d.set_result(
                    Some(false),
                    &gettext("Not checked: testing connects to the proxy directly from this computer, which Never connect directly or Tor forbids"),
                );
                return;
            }
            button.set_sensitive(false);
            d.set_result(None, &gettext("Checking…"));
            let d = d.clone();
            let button = button.clone();
            utils::spawn(async move {
                let result = match collected {
                    Collected::Telegram { proxy, .. } => {
                        let started = Instant::now();
                        tdlib::functions::test_proxy(proxy, 2, 10.0, cid)
                            .await
                            .map(|()| started.elapsed().as_millis())
                            .map_err(|e| e.message)
                    }
                    Collected::Bridge { uri, kind, .. } => check_bridge(uri, kind, cid).await,
                };
                match result {
                    Ok(ms) => d.set_result(
                        Some(true),
                        &gettext_f("Telegram answered in {ms} ms", &[("ms", &ms.to_string())]),
                    ),
                    Err(e) => d.set_result(
                        Some(false),
                        &gettext_f("Telegram didn't answer: {error}", &[("error", &e)]),
                    ),
                }
                button.set_sensitive(true);
            });
        });
    }

    cancel.connect_clicked(clone!(#[weak] window, move |_| window.close()));

    // Save: add (and switch to it) or edit.
    let on_done = Rc::new(on_done);
    {
        let weak = Rc::downgrade(&dialog);
        save.connect_clicked(move |save| {
            let Some(d) = weak.upgrade() else { return };
            let collected = match d.collect() {
                Ok(c) => c,
                Err(e) => {
                    d.set_result(Some(false), &e);
                    return;
                }
            };
            let Some(cid) = client_id else {
                d.set_result(
                    Some(false),
                    &gettext("Sign in to Telegram first to save a connection"),
                );
                return;
            };
            save.set_sensitive(false);
            d.set_result(None, &gettext("Saving…"));
            let d = d.clone();
            let save = save.clone();
            let on_done = on_done.clone();
            let editing_id = editing_id.clone();
            utils::spawn(async move {
                let saved = save_collected(collected, editing_id, editing_comment, cid).await;
                match saved {
                    Ok(id) => {
                        on_done(id);
                        d.window.close();
                    }
                    Err(e) => {
                        d.set_result(Some(false), &e);
                        save.set_sensitive(true);
                    }
                }
            });
        });
    }

    let key = gtk::EventControllerKey::new();
    key.connect_key_pressed(
        clone!(#[weak] window, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape {
                window.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }),
    );
    window.add_controller(key);
    window.present();
    dialog
}

/// Saves the form: a new connection is added and becomes the route; an
/// edited one keeps its place (and is restarted when it is the route).
async fn save_collected(
    collected: Collected,
    editing: Option<EntryId>,
    editing_proxy: Option<(i32, bool)>,
    client_id: i32,
) -> Result<EntryId, String> {
    match collected {
        Collected::Telegram { proxy, name } => {
            if let Some((proxy_id, _)) = editing_proxy {
                // Keep whatever it is now (failover may have switched to or
                // away from it while the dialog was open): a stale flag
                // would drop the route to Direct, or take it back.
                let current = match tdlib::functions::get_proxies(client_id).await {
                    Ok(tdlib::enums::AddedProxies::AddedProxies(now)) => now
                        .proxies
                        .into_iter()
                        .find(|p| p.id == proxy_id)
                        .ok_or_else(|| gettext("This connection is no longer saved"))?,
                    Err(e) => return Err(e.message),
                };
                if matches!(current.proxy.r#type, tdlib::enums::ProxyType::Web(_)) {
                    return Err(gettext("Telegram Web proxies cannot be edited here"));
                }
                let enabled = current.is_enabled;
                if enabled {
                    proxy_manager::note_proxy_selection();
                }
                tdlib::functions::edit_proxy(proxy_id, proxy, enabled, name, client_id)
                    .await
                    .map_err(|e| e.message)?;
                connection::reconcile(client_id).await;
                return Ok(EntryId::Proxy(proxy_id));
            }
            let tdlib::enums::AddedProxy::AddedProxy(added) =
                tdlib::functions::add_proxy(proxy, false, name, client_id)
                    .await
                    .map_err(|e| e.message)?;
            let id = EntryId::Proxy(added.id);
            connection::select(&id, client_id).await?;
            Ok(id)
        }
        Collected::Bridge { uri, name, kind } => {
            let profile_id = match &editing {
                Some(EntryId::Bridge(id)) => id.clone(),
                _ => String::new(),
            };
            let display = if name.is_empty() {
                let host = proxy_bridge::parse_bridge_uri(&uri)
                    .ok()
                    .and_then(|t| t.display_host().map(ToOwned::to_owned))
                    .unwrap_or_default();
                format!("{} {}", kind.name(), host).trim().to_string()
            } else {
                name
            };
            let profiles = proxy_bridge::upsert_bridge_profile(proxy_bridge::BridgeProfile {
                id: profile_id.clone(),
                name: display.clone(),
                uri: uri.clone(),
                enabled: true,
            })?;
            let saved_id = if profile_id.is_empty() {
                profiles
                    .iter()
                    .rev()
                    .find(|p| p.uri == uri && p.name == display)
                    .map(|p| p.id.clone())
                    .ok_or_else(|| gettext("The connection could not be saved"))?
            } else {
                profile_id
            };
            let id = EntryId::Bridge(saved_id);
            let was_active = connection::snapshot(client_id)
                .await
                .map(|s| s.active == id)
                .unwrap_or(false);
            if editing.is_none() || was_active {
                connection::select(&id, client_id).await?;
            } else {
                connection::reconcile(client_id).await;
            }
            Ok(id)
        }
    }
}

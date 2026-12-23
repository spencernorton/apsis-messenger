//! One list of the ways Messenger reaches Telegram.
//!
//! The list joins what used to be two: the proxies saved in TDLib (SOCKS5,
//! HTTP, MTProto) and Messenger's own bridges (Shadowsocks, SOCKS5 or HTTP
//! over TLS, SSH, Tor). It always starts with Direct and Tor; exactly one
//! entry is the route in use.
//!
//! - **Tor** is the bridge profile with the reserved id [`TOR_PROFILE_ID`]
//!   (`tor://`, optionally with bridges), so the existing bridge restore brings
//!   it back after a restart.
//! - **Never connect directly** (`proxy-kill-switch`) puts TDLib's network type
//!   to "none" whenever Direct is the route, so Telegram stays offline instead
//!   of connecting from the user's own address.
//! - A bridge that stopped (its program ended, or another account replaced it) is started
//!   again once the route has been stuck for [`FAILOVER_AFTER`].
//! - **Switch to the next fastest** (`proxy-auto-failover`) watches TDLib's
//!   connection state and, when that did not help, moves to the fastest other
//!   saved connection (Tor last). It never moves to Direct.
//!
//! Tor's own progress ("Bootstrapped 45%") and every change of route or
//! connection state are announced to the main thread through [`subscribe`].

use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

use gettextrs::gettext;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use crate::proxy_bridge;
use crate::proxy_links::percent_decode;
use crate::proxy_bridge::BridgeProfile;
use crate::proxy_bridge::BridgeTransport;
use crate::proxy_manager;
use crate::tor_sidecar;
use crate::utils;

/// Id of the bridge profile that holds the built-in Tor's settings.
pub(crate) const TOR_PROFILE_ID: &str = "tor";
/// What Install puts on the system for Tor and its two bridge types.
pub(crate) const TOR_PACKAGES: &[&str] = &["tor", "obfs4proxy", "snowflake-client"];
/// How long the route may stay "connecting" before failover tries another.
pub(crate) const FAILOVER_AFTER: Duration = Duration::from_secs(25);
/// Minimum time between two automatic switches, so a bad network does not
/// make Messenger hop around its list.
const FAILOVER_COOLDOWN: Duration = Duration::from_secs(90);
/// Longest wait between two tries of a bridge that does not start.
const RESTART_WAIT_MAX: Duration = Duration::from_secs(10 * 60);
/// Longest wait for a TDLib request made inside the gate lane.
const LANE_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait for one ping.
const PING_TIMEOUT: Duration = Duration::from_secs(12);
/// Longest wait for a TCP probe of a bridge that is not running.
const PROBE_TIMEOUT: Duration = Duration::from_millis(2500);

const KILL_SWITCH_KEY: &str = "proxy-kill-switch";
const FAILOVER_KEY: &str = "proxy-auto-failover";
const MIGRATED_KEY: &str = "connection-settings-migrated";

// Entries

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum EntryId {
    Direct,
    Tor,
    /// A proxy saved in TDLib, by its TDLib id.
    Proxy(i32),
    /// A bridge profile, by its profile id.
    Bridge(String),
}

#[derive(Clone, Debug)]
pub(crate) enum EntrySource {
    Direct,
    Tor,
    Proxy(tdlib::types::AddedProxy),
    Bridge(BridgeProfile),
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub id: EntryId,
    /// The name, or the address when the connection has no name.
    pub title: String,
    /// "MTProto", "Shadowsocks", "SSH server", …
    pub kind_label: String,
    /// The address, when `title` is a name (empty otherwise).
    pub address: String,
    pub source: EntrySource,
}

impl Entry {
    pub(crate) fn is_saved(&self) -> bool {
        matches!(self.id, EntryId::Proxy(_) | EntryId::Bridge(_))
    }

    /// The `tg://` share link, for the proxy types Telegram can share.
    pub(crate) fn share_link(&self) -> Option<String> {
        match &self.source {
            EntrySource::Proxy(added) => crate::proxy_links::proxy_share_link(&added.proxy),
            _ => None,
        }
    }
}

pub(crate) fn td_kind_label(proxy_type: &tdlib::enums::ProxyType) -> &'static str {
    match proxy_type {
        tdlib::enums::ProxyType::Socks5(_) => "SOCKS5",
        tdlib::enums::ProxyType::Http(_) => "HTTP",
        tdlib::enums::ProxyType::Mtproto(_) => "MTProto",
        tdlib::enums::ProxyType::Web(_) => "Web",
    }
}

pub(crate) fn bridge_kind_label(transport: &BridgeTransport) -> String {
    match transport {
        BridgeTransport::Socks5Tls(_) => gettext("SOCKS5 over TLS"),
        BridgeTransport::HttpsConnectTls(_) => gettext("HTTPS proxy"),
        BridgeTransport::ShadowsocksAead { .. } => gettext("Shadowsocks"),
        BridgeTransport::SshDynamic { .. } => gettext("SSH server"),
        BridgeTransport::TorSocks { .. } => gettext("Tor, running elsewhere"),
        BridgeTransport::TorManaged { .. } => gettext("Tor"),
        BridgeTransport::SingBox(ob) => ob.kind_label().to_string(),
    }
}

/// Address of a bridge as shown in the list (no secrets).
fn bridge_address(transport: &BridgeTransport) -> String {
    match transport {
        BridgeTransport::Socks5Tls(p) | BridgeTransport::HttpsConnectTls(p) => {
            format!("{}:{}", p.host, p.port)
        }
        BridgeTransport::ShadowsocksAead { host, port, .. }
        | BridgeTransport::TorSocks { host, port } => format!("{host}:{port}"),
        BridgeTransport::SshDynamic {
            user, host, port, ..
        } => format!("{user}@{host}:{port}"),
        BridgeTransport::SingBox(ob) => ob.address(),
        BridgeTransport::TorManaged { .. } => String::new(),
    }
}

/// Every way to connect, in list order: Direct, Tor, then the saved ones
/// (TDLib's proxies in TDLib's order, then the bridges in saved order).
///
/// Left out: TDLib entries Messenger wrote for its own loopback bridge (they
/// are that bridge, not a proxy of their own) and the Tor profile (it is the
/// Tor row).
pub(crate) fn collect_entries(
    td_proxies: &[tdlib::types::AddedProxy],
    profiles: &[BridgeProfile],
) -> Vec<Entry> {
    let mut entries = vec![
        Entry {
            id: EntryId::Direct,
            title: gettext("Direct"),
            kind_label: String::new(),
            address: String::new(),
            source: EntrySource::Direct,
        },
        Entry {
            id: EntryId::Tor,
            title: gettext("Tor"),
            kind_label: String::new(),
            address: String::new(),
            source: EntrySource::Tor,
        },
    ];
    for added in td_proxies {
        if proxy_manager::bridge_entry_profile(added).is_some() {
            continue;
        }
        let address = format!("{}:{}", added.proxy.server, added.proxy.port);
        let name = added.comment.trim();
        let (title, address) =
            if name.is_empty() || proxy_manager::bridge_profile_from_comment(name).is_some() {
                (address, String::new())
            } else {
                (name.to_string(), address)
            };
        entries.push(Entry {
            id: EntryId::Proxy(added.id),
            title,
            kind_label: td_kind_label(&added.proxy.r#type).to_string(),
            address,
            source: EntrySource::Proxy(added.clone()),
        });
    }
    for profile in profiles {
        if profile.id == TOR_PROFILE_ID {
            continue;
        }
        let Ok(transport) = proxy_bridge::parse_bridge_uri(&profile.uri) else {
            continue;
        };
        let address = bridge_address(&transport);
        let (title, address) = if profile.name.trim().is_empty() {
            (address, String::new())
        } else {
            (profile.name.clone(), address)
        };
        entries.push(Entry {
            id: EntryId::Bridge(profile.id.clone()),
            title,
            kind_label: bridge_kind_label(&transport),
            address,
            source: EntrySource::Bridge(profile.clone()),
        });
    }
    entries
}

/// The route TDLib uses now, read from its enabled proxy.
pub(crate) fn active_id(td_proxies: &[tdlib::types::AddedProxy]) -> EntryId {
    match td_proxies.iter().find(|p| p.is_enabled) {
        None => EntryId::Direct,
        Some(enabled) => match proxy_manager::bridge_entry_profile(enabled) {
            Some(TOR_PROFILE_ID) => EntryId::Tor,
            Some(profile_id) => EntryId::Bridge(profile_id.to_string()),
            None => EntryId::Proxy(enabled.id),
        },
    }
}

// Tor

/// The bridge Messenger's own Tor uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TorBridge {
    None,
    Obfs4,
    Snowflake,
    /// Bridge lines from bridges.torproject.org.
    Custom(Vec<String>),
}

impl TorBridge {
    pub(crate) fn uri(&self) -> String {
        match self {
            Self::None => "tor://".to_string(),
            Self::Obfs4 => "tor://?transport=obfs4".to_string(),
            Self::Snowflake => "tor://?transport=snowflake".to_string(),
            Self::Custom(lines) if lines.is_empty() => "tor://".to_string(),
            Self::Custom(lines) => format!(
                "tor://?{}",
                lines
                    .iter()
                    .map(|l| format!("bridge={}", utils::percent_encode(l)))
                    .collect::<Vec<_>>()
                    .join("&")
            ),
        }
    }

    /// The choice stored in a `tor://` URI without a host.
    pub(crate) fn from_uri(uri: &str) -> Option<Self> {
        let rest = uri.trim().strip_prefix("tor://")?;
        let (authority, query) = rest.split_once('?').unwrap_or((rest, ""));
        if !authority.trim_matches('/').is_empty() {
            return None;
        }
        let mut lines = Vec::new();
        let mut transport = None;
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let value = percent_decode(value);
            match key.to_ascii_lowercase().as_str() {
                "transport" => transport = Some(value.trim().to_ascii_lowercase()),
                "bridge" if !value.trim().is_empty() => lines.push(value.trim().to_string()),
                _ => {}
            }
        }
        if !lines.is_empty() {
            return Some(Self::Custom(lines));
        }
        Some(match transport.as_deref() {
            Some("obfs4") => Self::Obfs4,
            Some("snowflake") => Self::Snowflake,
            _ => Self::None,
        })
    }

    /// Position in the bridge choice (None, obfs4, Snowflake, Your own).
    pub(crate) fn index(&self) -> u32 {
        match self {
            Self::None => 0,
            Self::Obfs4 => 1,
            Self::Snowflake => 2,
            Self::Custom(_) => 3,
        }
    }

    /// Short words for the Tor row ("no bridge", "Snowflake", …).
    pub(crate) fn short_label(&self) -> String {
        match self {
            Self::None => gettext("no bridge"),
            Self::Obfs4 => gettext("obfs4 bridge"),
            Self::Snowflake => gettext("Snowflake bridge"),
            Self::Custom(lines) => {
                if lines.len() == 1 {
                    gettext("1 bridge of your own")
                } else {
                    crate::i18n::gettext_f(
                        "{n} bridges of your own",
                        &[("n", &lines.len().to_string())],
                    )
                }
            }
        }
    }

    /// The package that provides this choice's transport, when it is missing.
    pub(crate) fn missing_package(&self) -> Option<&'static str> {
        let transports: Vec<tor_sidecar::PluggableTransport> = match self {
            Self::None => Vec::new(),
            Self::Obfs4 => vec![tor_sidecar::PluggableTransport::Obfs4],
            Self::Snowflake => vec![tor_sidecar::PluggableTransport::Snowflake],
            Self::Custom(lines) => lines
                .iter()
                .filter_map(|l| tor_sidecar::PluggableTransport::of_bridge_line(l))
                .collect(),
        };
        transports
            .into_iter()
            .find(|t| tor_sidecar::find_plugin(*t).is_none())
            .map(tor_sidecar::PluggableTransport::package_hint)
    }
}

pub(crate) fn tor_installed() -> bool {
    tor_sidecar::find_tor_binary().is_some()
}

/// The saved Tor settings (none saved: Tor without a bridge).
pub(crate) fn tor_profile(profiles: &[BridgeProfile]) -> BridgeProfile {
    profiles
        .iter()
        .find(|p| p.id == TOR_PROFILE_ID)
        .cloned()
        .unwrap_or_else(|| BridgeProfile {
            id: TOR_PROFILE_ID.to_string(),
            name: "Tor".to_string(),
            uri: TorBridge::None.uri(),
            enabled: true,
        })
}

pub(crate) fn tor_bridge(profiles: &[BridgeProfile]) -> TorBridge {
    TorBridge::from_uri(&tor_profile(profiles).uri).unwrap_or(TorBridge::None)
}

/// Saves the Tor bridge choice. When Tor is the route, it is started again
/// with the new bridge (the caller does that through [`select`]).
pub(crate) fn save_tor_bridge(choice: &TorBridge) -> Result<(), String> {
    let mut profile = tor_profile(&proxy_bridge::list_bridge_profiles());
    profile.uri = choice.uri();
    proxy_bridge::upsert_bridge_profile(profile).map(|_| ())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TorStatus {
    Idle,
    Starting { percent: u8, summary: String },
    Running,
    Failed(String),
}

static TOR_STATUS: Mutex<TorStatus> = Mutex::new(TorStatus::Idle);

/// Tor's state; a Tor that runs as the bridge counts as running even when
/// it was brought back by the restore rather than chosen in this run.
pub(crate) fn tor_status() -> TorStatus {
    let status = TOR_STATUS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    if status == TorStatus::Idle && tor_running() {
        return TorStatus::Running;
    }
    status
}

/// Messenger's own Tor is the running bridge.
pub(crate) fn tor_running() -> bool {
    proxy_bridge::active_bridge_handle().is_some_and(|b| b.managed_tor)
}

fn set_tor_status(status: TorStatus) {
    *TOR_STATUS.lock().unwrap_or_else(|p| p.into_inner()) = status;
    post(Event::Changed);
}

/// Called by Messenger's Tor (on its own thread) for each "Bootstrapped N%".
pub(crate) fn report_tor_progress(percent: u8, summary: &str) {
    log::info!("Messenger's Tor: {percent}% {summary}");
    {
        let mut status = TOR_STATUS.lock().unwrap_or_else(|p| p.into_inner());
        if !matches!(*status, TorStatus::Starting { .. }) {
            return;
        }
        *status = TorStatus::Starting {
            percent,
            summary: summary.to_string(),
        };
    }
    post(Event::Changed);
}

/// Tor's progress words in plain language.
pub(crate) fn tor_progress_words(summary: &str) -> String {
    let s = summary.to_ascii_lowercase();
    if s.contains("done") {
        gettext("connected")
    } else if s.contains("descriptor") || s.contains("consensus") || s.contains("directory") {
        gettext("loading relay information")
    } else if s.contains("circuit") {
        gettext("building a route")
    } else if s.contains("handshak") || s.contains("connecting") || s.contains("connected to") {
        gettext("reaching the Tor network")
    } else {
        gettext("starting")
    }
}

// Events to the main thread

#[derive(Clone, Debug)]
pub(crate) enum Event {
    /// The route, Tor's progress, or the connection state changed.
    Changed,
    /// Something the user should be told (shown as a toast), for one
    /// account or (None) for all.
    Notice(Option<i32>, String),
}

type Listener = Rc<dyn Fn(&Event)>;

thread_local! {
    static LISTENERS: RefCell<Vec<(u64, Listener)>> = const { RefCell::new(Vec::new()) };
    static NEXT_LISTENER: Cell<u64> = const { Cell::new(1) };
}

/// Calls `f` on the main thread for every [`Event`]; keep the id to
/// [`unsubscribe`].
pub(crate) fn subscribe(f: impl Fn(&Event) + 'static) -> u64 {
    let id = NEXT_LISTENER.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    });
    LISTENERS.with(|l| l.borrow_mut().push((id, Rc::new(f))));
    id
}

pub(crate) fn unsubscribe(id: u64) {
    LISTENERS.with(|l| l.borrow_mut().retain(|(i, _)| *i != id));
}

fn emit(event: &Event) {
    let listeners: Vec<Listener> =
        LISTENERS.with(|l| l.borrow().iter().map(|(_, f)| f.clone()).collect());
    for listener in listeners {
        listener(event);
    }
}

/// Sends `event` to the main thread's listeners from any thread.
fn post(event: Event) {
    glib::MainContext::default().invoke(move || emit(&event));
}

// TDLib connection state, the network gate and failover

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnState {
    WaitingForNetwork,
    ConnectingToProxy,
    Connecting,
    Updating,
    Ready,
}

impl From<&tdlib::enums::ConnectionState> for ConnState {
    fn from(state: &tdlib::enums::ConnectionState) -> Self {
        use tdlib::enums::ConnectionState as S;
        match state {
            S::WaitingForNetwork => Self::WaitingForNetwork,
            S::ConnectingToProxy => Self::ConnectingToProxy,
            S::Connecting => Self::Connecting,
            S::Updating => Self::Updating,
            S::Ready => Self::Ready,
        }
    }
}

impl ConnState {
    pub(crate) fn is_connected(self) -> bool {
        matches!(self, Self::Ready | Self::Updating)
    }

    fn is_stuck(self) -> bool {
        matches!(self, Self::ConnectingToProxy | Self::Connecting)
    }
}

#[derive(Default)]
struct ClientConn {
    state: Option<ConnState>,
    /// Bumped when the account gets stuck, gets through or changes its route; a
    /// pending failover check gives up when it moved.
    generation: u64,
    /// Whether TDLib's network type is "none" (Never connect directly).
    gated: Option<bool>,
    /// The route [`reconcile`] last read.
    route: Option<EntryId>,
    last_failover: Option<Instant>,
}

impl ClientConn {
    /// Takes over a new state. Returns `None` when nothing changed, else the generation
    /// for a failover check when the account has just got stuck.
    ///
    /// Behind a proxy that answers but forwards nothing, "connecting" and "connecting to
    /// the proxy" take turns with every try: that is one wait, not many.
    fn enter(&mut self, state: ConnState) -> Option<Option<u64>> {
        let before = self.state.replace(state);
        if before == Some(state) {
            return None;
        }
        if before.is_some_and(ConnState::is_stuck) == state.is_stuck() {
            return Some(None);
        }
        self.generation += 1;
        Some(state.is_stuck().then_some(self.generation))
    }

    /// Takes over the route. A stuck account that has changed it gets the whole wait again
    /// for the new one: returns the generation for that check.
    fn follow(&mut self, route: EntryId) -> Option<u64> {
        let changed = self.route.as_ref().is_some_and(|old| *old != route);
        self.route = Some(route);
        if !changed || !self.state.is_some_and(ConnState::is_stuck) {
            return None;
        }
        self.generation += 1;
        Some(self.generation)
    }
}

thread_local! {
    static CLIENTS: RefCell<HashMap<i32, ClientConn>> = RefCell::new(HashMap::new());
    /// The account on screen. Mini Apps, maps and GIF sources follow its route.
    static SHOWN: Cell<Option<i32>> = const { Cell::new(None) };
    /// The account that failover is switching right now.
    static FAILING_OVER: Cell<Option<i32>> = const { Cell::new(None) };
}

/// Selections in progress (user choices and failover). Failover waits while
/// one runs: it would abort a Tor that is still connecting.
static SELECTING: AtomicU32 = AtomicU32::new(0);

struct SelectingGuard;

impl SelectingGuard {
    fn new() -> Self {
        SELECTING.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for SelectingGuard {
    fn drop(&mut self) {
        SELECTING.fetch_sub(1, Ordering::SeqCst);
        post(Event::Changed);
    }
}

pub(crate) fn connection_state(client_id: i32) -> Option<ConnState> {
    CLIENTS.with(|c| c.borrow().get(&client_id).and_then(|s| s.state))
}

pub(crate) fn is_gated(client_id: i32) -> bool {
    CLIENTS.with(|c| c.borrow().get(&client_id).and_then(|s| s.gated)) == Some(true)
}

/// QA: each known account and whether its network is closed.
#[cfg(feature = "qa")]
pub(crate) fn qa_gate_states() -> Vec<(i32, Option<bool>)> {
    CLIENTS.with(|c| c.borrow().iter().map(|(id, s)| (*id, s.gated)).collect())
}

pub(crate) fn forget_client(client_id: i32) {
    let client = CLIENTS.with(|c| c.borrow_mut().remove(&client_id));
    if client.is_some_and(|c| matches!(c.route, Some(EntryId::Tor | EntryId::Bridge(_)))) {
        // Left running, it would keep the other accounts from starting theirs.
        release_bridge(client_id);
    }
}

/// TDLib's `updateConnectionState`.
pub(crate) fn on_connection_state(client_id: i32, state: &tdlib::enums::ConnectionState) {
    let state = ConnState::from(state);
    let Some(newly_stuck) = CLIENTS.with(|c| c.borrow_mut().entry(client_id).or_default().enter(state))
    else {
        return;
    };
    emit(&Event::Changed);
    if let Some(generation) = newly_stuck {
        arm_failover(client_id, generation, FAILOVER_AFTER);
    } else if state.is_connected() && FAILING_OVER.get() == Some(client_id) {
        // The old route came back while failover was still starting another one: keep it.
        proxy_manager::note_proxy_selection();
    }
}

fn still_stuck(client_id: i32, generation: u64) -> bool {
    CLIENTS.with(|c| {
        c.borrow()
            .get(&client_id)
            .is_some_and(|s| s.generation == generation && s.state.is_some_and(ConnState::is_stuck))
    })
}

/// Checks after `wait`, and then again for as long as the route stays stuck: a
/// check that could not repair or switch (failover off, Tor connecting,
/// cooldown, nothing answered) is retried, not dropped. When a bridge did
/// not start, the wait doubles: a server that refuses the login would block
/// this computer after too many tries.
fn arm_failover(client_id: i32, generation: u64, wait: Duration) {
    glib::timeout_add_local_once(wait, move || {
        if !still_stuck(client_id, generation) {
            return;
        }
        utils::spawn(async move {
            let mut next = wait;
            // Without a network no route can work: leave it as it is and wait.
            if gio::NetworkMonitor::default().is_network_available() && !route_work_in_progress() {
                match restore_after_restart(client_id).await {
                    // It runs again: give Telegram time to connect through it.
                    Some(Ok(_)) => next = FAILOVER_AFTER,
                    own => {
                        let other_failed = failover(client_id).await;
                        if own.is_some() || other_failed {
                            next = (wait * 2).min(RESTART_WAIT_MAX);
                        }
                    }
                }
            }
            if still_stuck(client_id, generation) {
                arm_failover(client_id, generation, next);
            }
        });
    });
}

/// A choice, failover or the start of a bridge is under way.
fn route_work_in_progress() -> bool {
    SELECTING.load(Ordering::SeqCst) > 0
        || matches!(tor_status(), TorStatus::Starting { .. })
        || proxy_manager::bridge_work_in_progress()
}

pub(crate) fn kill_switch_enabled() -> bool {
    proxy_bridge::is_kill_switch_enabled()
}

pub(crate) fn failover_enabled() -> bool {
    utils::setting_bool(FAILOVER_KEY, true)
}

/// Whether TDLib must be kept offline: Never connect directly is on and
/// Direct is the route.
pub(crate) fn should_gate(kill_switch: bool, active: &EntryId) -> bool {
    kill_switch && *active == EntryId::Direct
}

/// Every change of TDLib's network type goes through this lane, one at a
/// time, and is decided from state read inside it: two quick toggles can
/// never leave an older "open" landing after a newer "closed".
fn gate_lane() -> &'static (async_channel::Sender<()>, async_channel::Receiver<()>) {
    static LANE: std::sync::OnceLock<(async_channel::Sender<()>, async_channel::Receiver<()>)> =
        std::sync::OnceLock::new();
    LANE.get_or_init(|| async_channel::bounded(1))
}

struct GateTurn;

impl Drop for GateTurn {
    fn drop(&mut self) {
        let _ = gate_lane().1.try_recv();
    }
}

async fn enter_gate_lane() -> GateTurn {
    let _ = gate_lane().0.send(()).await;
    GateTurn
}

/// Closes TDLib's network (call inside the gate lane).
async fn close_network(client_id: i32) {
    let _turn = enter_gate_lane().await;
    set_gate(client_id, true).await;
}

/// Sends the network type; call only inside the gate lane.
async fn set_gate(client_id: i32, gated: bool) {
    let known = CLIENTS.with(|c| c.borrow().get(&client_id).and_then(|s| s.gated));
    if known == Some(gated) {
        return;
    }
    let network = if gated {
        tdlib::enums::NetworkType::None
    } else {
        tdlib::enums::NetworkType::Other
    };
    let sent = glib::future_with_timeout(
        LANE_REQUEST_TIMEOUT,
        tdlib::functions::set_network_type(Some(network), client_id),
    )
    .await
    .unwrap_or_else(|_| {
        Err(tdlib::types::Error {
            code: 408,
            message: "no answer".to_string(),
        })
    });
    match sent {
        Ok(()) => {
            CLIENTS.with(|c| c.borrow_mut().entry(client_id).or_default().gated = Some(gated));
            if gated {
                log::info!(
                    "Never connect directly: client {client_id} kept offline (Direct is the route)"
                );
            }
        }
        Err(e) => {
            log::warn!(
                "Could not set the network type for client {client_id}: {}",
                e.message
            );
            // Unknown now: send it again until it lands (only for an account
            // that is still known).
            let known = CLIENTS.with(|c| {
                c.borrow_mut()
                    .get_mut(&client_id)
                    .map(|s| s.gated = None)
                    .is_some()
            });
            if known {
                schedule_reconcile_retry(client_id);
            }
        }
    }
}

thread_local! {
    /// Accounts with a retry already waiting, so failures cannot multiply timers.
    static RETRY_PENDING: RefCell<std::collections::HashSet<i32>> =
        RefCell::new(std::collections::HashSet::new());
}

/// Runs [`reconcile`] again in a few seconds, once per account at a time, for as
/// long as the account is known.
fn schedule_reconcile_retry(client_id: i32) {
    if !RETRY_PENDING.with(|p| p.borrow_mut().insert(client_id)) {
        return;
    }
    glib::timeout_add_local_once(Duration::from_secs(3), move || {
        RETRY_PENDING.with(|p| p.borrow_mut().remove(&client_id));
        if CLIENTS.with(|c| c.borrow().contains_key(&client_id)) {
            utils::spawn(async move { reconcile(client_id).await });
        }
    });
}

/// Sent together with TDLib's parameters (same main-loop turn), so a client
/// with Never connect directly on is asked to stay offline before it has
/// had a chance to connect. TDLib may refuse it that early; the gate in
/// [`on_client_starting`] follows either way.
pub(crate) async fn gate_with_parameters(client_id: i32) {
    if kill_switch_enabled() {
        let _ =
            tdlib::functions::set_network_type(Some(tdlib::enums::NetworkType::None), client_id)
                .await;
    }
}

/// Called right after TDLib's parameters are sent: with Never connect
/// directly on, the client starts offline until [`reconcile`] has seen its
/// route.
pub(crate) async fn on_client_starting(client_id: i32) {
    watch_settings();
    // Register the account first: a gate request that fails is retried only for
    // accounts that are registered.
    CLIENTS.with(|c| {
        c.borrow_mut().entry(client_id).or_default();
    });
    if kill_switch_enabled() {
        close_network(client_id).await;
    }
    reconcile(client_id).await;
}

/// Makes TDLib drop the connections of the network that is gone. It wants to hear of every
/// change of network, also to one of the same type, and otherwise waits for its own timeouts.
async fn reopen_connections(client_id: i32) {
    let _turn = enter_gate_lane().await;
    // Only an account whose network is known to be open; the gate decides about the others.
    if CLIENTS.with(|c| c.borrow().get(&client_id).and_then(|s| s.gated)) == Some(false) {
        let _ = glib::future_with_timeout(
            LANE_REQUEST_TIMEOUT,
            tdlib::functions::set_network_type(Some(tdlib::enums::NetworkType::Other), client_id),
        )
        .await;
    }
}

/// Reads the route, applies the network gate and, for the account on screen, the unified
/// egress proxy, and tells the listeners. Call after any change of route or setting.
pub(crate) async fn reconcile(client_id: i32) {
    let turn = enter_gate_lane().await;
    // Bounded: a client that never answers must not hold the lane for every
    // other account.
    let Ok(Ok(tdlib::enums::AddedProxies::AddedProxies(data))) = glib::future_with_timeout(
        LANE_REQUEST_TIMEOUT,
        tdlib::functions::get_proxies(client_id),
    )
    .await
    else {
        // The route is unknown. With Never connect directly on, fail closed (keep
        // TDLib offline) rather than leave it free to connect, and ask again soon.
        if kill_switch_enabled() {
            set_gate(client_id, true).await;
        }
        drop(turn);
        schedule_reconcile_retry(client_id);
        return;
    };
    let active = active_id(&data.proxies);
    migrate_once(&active);
    let new_route = CLIENTS.with(|c| c.borrow_mut().get_mut(&client_id)?.follow(active.clone()));
    if let Some(generation) = new_route {
        arm_failover(client_id, generation, FAILOVER_AFTER);
    }
    set_gate(client_id, should_gate(kill_switch_enabled(), &active)).await;
    if SHOWN.get() == Some(client_id) {
        proxy_bridge::sync_active_tdlib_proxy(data.proxies.iter().find(|p| p.is_enabled));
    }
    drop(turn);
    emit(&Event::Changed);
}

/// Before 0.15, Never connect directly did not stop Telegram itself. Someone
/// who turned it on with no proxy was still online; now they would be
/// offline at once. Turn it off for them, once, and say why.
fn migrate_once(active: &EntryId) {
    let settings = gio::Settings::new(crate::config::APP_ID);
    if !utils::has_setting_key(&settings, MIGRATED_KEY) || settings.boolean(MIGRATED_KEY) {
        return;
    }
    let _ = settings.set_boolean(MIGRATED_KEY, true);
    if *active == EntryId::Direct
        && utils::has_setting_key(&settings, KILL_SWITCH_KEY)
        && settings.boolean(KILL_SWITCH_KEY)
    {
        let _ = settings.set_boolean(KILL_SWITCH_KEY, false);
        emit(&Event::Notice(None, gettext(
            "Never connect directly is now off. It didn't apply to chats before, and Direct is your only connection, so it would have left you offline.",
        )));
    }
}

// Choosing a route

/// Makes `id` the route. Returns a short message for a toast.
pub(crate) async fn select(id: &EntryId, client_id: i32) -> Result<String, String> {
    let _guard = SelectingGuard::new();
    post(Event::Changed);
    let result = match id {
        EntryId::Direct => {
            if kill_switch_enabled() {
                Err(gettext(
                    "Direct isn't allowed while Never connect directly is on",
                ))
            } else {
                proxy_manager::note_proxy_selection();
                release_bridge(client_id);
                tdlib::functions::disable_proxy(client_id)
                    .await
                    .map(|()| gettext("Connected directly"))
                    .map_err(|e| e.message)
            }
        }
        EntryId::Proxy(proxy_id) => {
            proxy_manager::note_proxy_selection();
            let result = tdlib::functions::enable_proxy(*proxy_id, client_id)
                .await
                .map_err(|e| e.message);
            if result.is_ok() {
                release_bridge(client_id);
            }
            result.map(|()| gettext("Switched proxy"))
        }
        EntryId::Tor => select_tor(client_id).await,
        EntryId::Bridge(profile_id) => {
            let Some(profile) = proxy_bridge::list_bridge_profiles()
                .into_iter()
                .find(|p| &p.id == profile_id)
            else {
                return Err(gettext("This connection is no longer saved"));
            };
            let result = proxy_manager::activate_bridge_for_tdlib(
                &profile.uri,
                Some(&profile.id),
                client_id,
            )
            .await;
            if result.is_ok() {
                set_tor_status(TorStatus::Idle);
            }
            result.map(|_| {
                crate::i18n::gettext_f("Connected through {name}", &[("name", &profile.name)])
            })
        }
    };
    reconcile(client_id).await;
    result
}

/// Stops the bridge (Tor, SSH, …) that was the route of `client_id`, unless another account is
/// online through it.
pub(crate) fn release_bridge(client_id: i32) {
    if !bridge_carries_another_account(client_id) {
        proxy_bridge::shutdown_active_bridge();
        set_tor_status(TorStatus::Idle);
    }
}

/// Bumped by each Tor start; an older start that ends never touches the
/// status a newer one set.
static TOR_ATTEMPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

async fn select_tor(client_id: i32) -> Result<String, String> {
    if !tor_installed() {
        return Err(gettext("Tor isn't installed"));
    }
    let profiles = proxy_bridge::list_bridge_profiles();
    let profile = tor_profile(&profiles);
    if !profiles.iter().any(|p| p.id == TOR_PROFILE_ID) {
        proxy_bridge::upsert_bridge_profile(profile.clone())?;
    }
    if let Some(package) = tor_bridge(&profiles).missing_package() {
        return Err(crate::i18n::gettext_f(
            "This bridge needs the package {package}. Install it from Tor's row, or choose another bridge.",
            &[("package", package)],
        ));
    }
    let attempt = TOR_ATTEMPT.fetch_add(1, Ordering::SeqCst) + 1;
    set_tor_status(TorStatus::Starting {
        percent: 0,
        summary: String::new(),
    });
    let result =
        proxy_manager::activate_bridge_for_tdlib(&profile.uri, Some(TOR_PROFILE_ID), client_id)
            .await;
    let current = TOR_ATTEMPT.load(Ordering::SeqCst) == attempt;
    match result {
        Ok(_) => {
            if current {
                set_tor_status(TorStatus::Running);
            }
            Ok(gettext("Connected through Tor"))
        }
        Err(e) if proxy_manager::is_superseded(&e) => {
            // A newer choice stopped this start; that choice sets the status.
            if current {
                let mut status = TOR_STATUS.lock().unwrap_or_else(|p| p.into_inner());
                if matches!(*status, TorStatus::Starting { .. }) {
                    *status = TorStatus::Idle;
                }
            }
            post(Event::Changed);
            Err(e)
        }
        Err(e) => {
            if current {
                set_tor_status(TorStatus::Failed(e.clone()));
            }
            Err(e)
        }
    }
}

/// Call when `client_id` comes on screen: from now on Mini Apps, maps and GIF sources follow
/// its route, which is applied at once and, when it is a bridge that is gone, started again.
pub(crate) async fn show_account(client_id: i32) {
    watch_settings();
    if SHOWN.replace(Some(client_id)) != Some(client_id) {
        proxy_bridge::forget_web_route();
        emit(&Event::Changed);
    }
    reconcile(client_id).await;
    restore_after_restart(client_id).await;
}

/// Starts the bridge (Tor included) that is the route but does not run, showing
/// Tor's progress, then applies the route. Returns `None` when there was nothing to start.
async fn restore_after_restart(client_id: i32) -> Option<Result<String, String>> {
    let Ok(tdlib::enums::AddedProxies::AddedProxies(data)) =
        tdlib::functions::get_proxies(client_id).await
    else {
        return None;
    };
    let tor = active_id(&data.proxies) == EntryId::Tor;
    if tor && proxy_bridge::active_bridge_handle().is_none() {
        set_tor_status(TorStatus::Starting {
            percent: 0,
            summary: String::new(),
        });
    }
    let result = proxy_manager::restore_bridge_after_restart(&data.proxies, client_id).await;
    match &result {
        Some(Ok(message)) => log::info!("{message}"),
        Some(Err(e)) => log::warn!("Could not restore the proxy bridge: {e}"),
        None => {}
    }
    if tor {
        let status = match &result {
            _ if tor_running() => TorStatus::Running,
            Some(Err(e)) if !proxy_manager::is_superseded(e) => TorStatus::Failed(e.clone()),
            _ => TorStatus::Idle,
        };
        set_tor_status(status);
    }
    reconcile(client_id).await;
    result
}

thread_local! {
    static WATCHED_SETTINGS: std::cell::OnceCell<gio::Settings> = const { std::cell::OnceCell::new() };
}

/// Re-applies every account's route when Never connect directly or
/// failover is switched, and tells TDLib when the computer changes networks.
fn watch_settings() {
    WATCHED_SETTINGS.with(|cell| {
        cell.get_or_init(|| {
            let settings = gio::Settings::new(crate::config::APP_ID);
            settings.connect_changed(None, |_, key| {
                if key != KILL_SWITCH_KEY && key != FAILOVER_KEY {
                    return;
                }
                let clients: Vec<i32> = CLIENTS.with(|c| c.borrow().keys().copied().collect());
                for client_id in clients {
                    utils::spawn(async move { reconcile(client_id).await });
                }
                emit(&Event::Changed);
            });
            let changes = Rc::new(Cell::new(0u64));
            gio::NetworkMonitor::default().connect_network_changed(move |_, available| {
                // One change arrives as several signals: act when they have settled.
                let change = changes.get() + 1;
                changes.set(change);
                if !available {
                    return;
                }
                let changes = changes.clone();
                glib::timeout_add_local_once(Duration::from_secs(1), move || {
                    if changes.get() != change {
                        return;
                    }
                    let clients: Vec<i32> = CLIENTS.with(|c| c.borrow().keys().copied().collect());
                    for client_id in clients {
                        utils::spawn(reopen_connections(client_id));
                    }
                });
            });
            settings
        });
    });
}

/// Stops a Tor that is still connecting; the previous route stays.
pub(crate) fn cancel_tor_start() {
    proxy_manager::note_proxy_selection();
    set_tor_status(TorStatus::Idle);
}

/// Removes a saved connection. When it is the route, TDLib falls back to
/// Direct, so with Never connect directly on the network is closed first.
pub(crate) async fn remove(entry: &Entry, client_id: i32) -> Result<(), String> {
    let td = match tdlib::functions::get_proxies(client_id).await {
        Ok(tdlib::enums::AddedProxies::AddedProxies(data)) => data.proxies,
        Err(e) => return Err(e.message),
    };
    let was_active = active_id(&td) == entry.id;
    // It may become the route meanwhile (failover, another window): with
    // Never connect directly on, close the network before any removal; the
    // reconcile below opens it again when another route is in use.
    if kill_switch_enabled() {
        close_network(client_id).await;
    }
    let result = match &entry.id {
        EntryId::Proxy(proxy_id) => {
            proxy_manager::note_proxy_selection();
            tdlib::functions::remove_proxy(*proxy_id, client_id)
                .await
                .map_err(|e| e.message)
        }
        EntryId::Bridge(profile_id) => {
            if was_active {
                proxy_manager::note_proxy_selection();
                proxy_bridge::shutdown_active_bridge();
                // Messenger's loopback entry for it goes too.
                for p in td
                    .iter()
                    .filter(|p| proxy_manager::bridge_entry_profile(p) == Some(profile_id.as_str()))
                {
                    let _ = tdlib::functions::remove_proxy(p.id, client_id).await;
                }
            }
            proxy_bridge::delete_bridge_profile(profile_id).map(|_| ())
        }
        EntryId::Direct | EntryId::Tor => Err(gettext("Direct and Tor are built in")),
    };
    reconcile(client_id).await;
    result
}

// Pings

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Ping {
    Ms(i64),
    Unreachable,
    /// Tor, or a bridge, that is not running and cannot be pinged.
    NotRunning,
    /// Direct while Never connect directly is on: not even pinged.
    Blocked,
}

fn ms_of(seconds: f64) -> i64 {
    (seconds * 1000.0).round().max(1.0) as i64
}

/// True when a test or probe that dials a server from this computer would
/// leave the user's route: Never connect directly is on, or Messenger's own
/// Tor is the route of an account (also while it starts or when it failed).
pub(crate) fn direct_probe_blocked() -> bool {
    CLIENTS.with(|c| c.borrow().values().any(|s| s.route == Some(EntryId::Tor)))
        || tor_running()
        || kill_switch_enabled()
}

async fn ping_td(proxy: Option<tdlib::types::Proxy>, client_id: i32) -> Ping {
    match glib::future_with_timeout(PING_TIMEOUT, tdlib::functions::ping_proxy(proxy, client_id))
        .await
    {
        Ok(Ok(tdlib::enums::Seconds::Seconds(s))) => Ping::Ms(ms_of(s.seconds)),
        _ => Ping::Unreachable,
    }
}

async fn probe_bridge(profile: &BridgeProfile) -> Ping {
    // A TCP probe is a direct connection to the bridge server: never make one while
    // Never connect directly is on, or while Messenger's own Tor is the route.
    if direct_probe_blocked() {
        return Ping::Blocked;
    }
    let Ok(transport) = proxy_bridge::parse_bridge_uri(&profile.uri) else {
        return Ping::Unreachable;
    };
    let Some((host, port)) = transport.probe_target() else {
        return Ping::NotRunning;
    };
    let candidate = proxy_bridge::PoolCandidate {
        id: profile.id.clone(),
        host,
        port,
    };
    let result = gio::spawn_blocking(move || {
        proxy_bridge::probe_pool_candidates(&[candidate], PROBE_TIMEOUT)
    })
    .await
    .ok()
    .and_then(|r| r.into_iter().next())
    .and_then(|r| r.rtt_ms);
    match result {
        Some(ms) => Ping::Ms(i64::from(ms)),
        None => Ping::Unreachable,
    }
}

/// Measures one entry. A running bridge (Tor included) is pinged through
/// Telegram like a proxy; a bridge that is not running gets a TCP check of
/// its server instead (Tor cannot be checked without starting it).
pub(crate) async fn ping(
    entry: &Entry,
    td_proxies: &[tdlib::types::AddedProxy],
    client_id: i32,
) -> Ping {
    let running_entry = |profile_id: &str| {
        td_proxies
            .iter()
            .find(|p| p.is_enabled && proxy_manager::bridge_entry_profile(p) == Some(profile_id))
            .map(|p| p.proxy.clone())
    };
    match &entry.source {
        // A direct ping reaches Telegram from this computer's own address: not under
        // Never connect directly, and not while Tor is the route.
        EntrySource::Direct => {
            if direct_probe_blocked() {
                Ping::Blocked
            } else {
                ping_td(None, client_id).await
            }
        }
        // The ping dials the proxy from this computer, so it is a direct connection too.
        EntrySource::Proxy(added) => {
            if direct_probe_blocked() {
                Ping::Blocked
            } else {
                ping_td(Some(added.proxy.clone()), client_id).await
            }
        }
        EntrySource::Tor => match running_entry(TOR_PROFILE_ID) {
            Some(proxy) if tor_running() => ping_td(Some(proxy), client_id).await,
            _ => Ping::NotRunning,
        },
        EntrySource::Bridge(profile) => match running_entry(&profile.id) {
            Some(proxy) => ping_td(Some(proxy), client_id).await,
            None => probe_bridge(profile).await,
        },
    }
}

thread_local! {
    /// Most recent measured latency per connection entry, shared so the sidebar
    /// quick-switcher immediately ranks the 5 lowest-ping proxies/bridges on open.
    static LAST_PINGS: RefCell<HashMap<EntryId, Ping>> = RefCell::new(HashMap::new());
}

pub(crate) const QUICK_SWITCHER_MAX_SAVED: usize = 5;

pub(crate) fn cached_pings() -> HashMap<EntryId, Ping> {
    LAST_PINGS.with(|m| m.borrow().clone())
}

fn record_ping(id: &EntryId, ping: &Ping) {
    LAST_PINGS.with(|m| {
        m.borrow_mut().insert(id.clone(), ping.clone());
    });
}

/// Selects the compact set of connections for the sidebar quick-switcher popover:
/// built-in routes (`Direct`, and `Tor` when installed) plus at most `max_saved`
/// saved proxies/bridges ordered by lowest measured ping (always keeping the
/// currently active saved route visible inside the cap).
/// Returns `(selected_entries, total_saved_count)`.
pub(crate) fn select_quick_switcher_entries(
    snap: &Snapshot,
    pings: &HashMap<EntryId, Ping>,
    max_saved: usize,
) -> (Vec<Entry>, usize) {
    let mut builtins = Vec::new();
    let mut saved: Vec<(usize, &Entry)> = Vec::new();

    for (idx, entry) in snap.entries.iter().enumerate() {
        if entry.id == EntryId::Tor && !snap.tor_installed {
            continue;
        }
        if entry.is_saved() {
            saved.push((idx, entry));
        } else {
            builtins.push(entry.clone());
        }
    }

    let total_saved = saved.len();
    saved.sort_by_key(|(idx, entry)| {
        let (tier, ms) = match pings.get(&entry.id) {
            Some(Ping::Ms(ms)) => (0u8, *ms),
            None => (1u8, i64::MAX),
            Some(Ping::NotRunning | Ping::Blocked) => (2u8, i64::MAX),
            Some(Ping::Unreachable) => (3u8, i64::MAX),
        };
        (tier, ms, *idx)
    });

    let chosen = snap.chosen(None);
    let mut picked: Vec<Entry> = saved
        .iter()
        .take(max_saved)
        .map(|(_, e)| (*e).clone())
        .collect();

    if max_saved > 0 && !picked.iter().any(|e| e.id == chosen) {
        if let Some((_, active_entry)) = saved.iter().find(|(_, e)| e.id == chosen) {
            if picked.len() >= max_saved {
                picked.pop();
            }
            picked.push((*active_entry).clone());
        }
    }

    builtins.extend(picked);
    (builtins, total_saved)
}

/// Pings every entry at once; results arrive in `on_result` as they come.
pub(crate) fn ping_all(
    entries: Vec<Entry>,
    td_proxies: Vec<tdlib::types::AddedProxy>,
    client_id: i32,
    on_result: impl Fn(EntryId, Ping) + 'static,
) {
    let on_result = Rc::new(on_result);
    let td_proxies = Rc::new(td_proxies);
    for entry in entries {
        let on_result = on_result.clone();
        let td_proxies = td_proxies.clone();
        utils::spawn(async move {
            let result = ping(&entry, &td_proxies, client_id).await;
            record_ping(&entry.id, &result);
            on_result(entry.id.clone(), result);
        });
    }
}

/// A ping as the views show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PingView {
    Pending,
    Done(Ping),
}

/// Tor's Install button as the views show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InstallView {
    Idle,
    Running(Option<u32>),
    Failed(String),
}

// Failover

/// Whether failover may move to `candidate`. A route that is encrypted (Tor or a bridge)
/// never falls back to a plain proxy on its own: that would quietly weaken the user's
/// choice. A plain proxy may still fail over to anything saved.
pub(crate) fn failover_allowed(active: &EntryId, candidate: &Entry) -> bool {
    let from_encrypted = matches!(active, EntryId::Tor | EntryId::Bridge(_));
    !(from_encrypted && matches!(candidate.source, EntrySource::Proxy(_)))
}

/// Whether another account is online through the bridge that runs now. Only one can run, so
/// failover must not put another (Tor included) in its place.
fn bridge_carries_another_account(client_id: i32) -> bool {
    CLIENTS.with(|c| {
        c.borrow().iter().any(|(id, s)| {
            *id != client_id
                && matches!(s.route, Some(EntryId::Tor | EntryId::Bridge(_)))
                && s.state.is_some_and(ConnState::is_connected)
        })
    })
}

/// The order failover tries: saved connections that answered, fastest first; then those that
/// could not be measured (pings are off under Never connect directly and next to Tor), from
/// the current route onwards so that two dead ones do not take turns; Tor (when installed)
/// where that list starts over. Never Direct, never the current route.
pub(crate) fn failover_order(
    entries: &[Entry],
    active: &EntryId,
    pings: &HashMap<EntryId, Ping>,
    tor_available: bool,
) -> Vec<EntryId> {
    let others = |part: &[Entry]| -> Vec<EntryId> {
        part.iter()
            .filter(|e| e.is_saved() && e.id != *active)
            .map(|e| e.id.clone())
            .collect()
    };
    let unmeasured = |part: &[Entry]| {
        let mut ids = others(part);
        ids.retain(|id| matches!(pings.get(id), Some(Ping::Blocked | Ping::NotRunning)));
        ids
    };
    let mut answered: Vec<(i64, EntryId)> = others(entries)
        .into_iter()
        .filter_map(|id| match pings.get(&id) {
            Some(Ping::Ms(ms)) => Some((*ms, id)),
            _ => None,
        })
        .collect();
    answered.sort_by_key(|(ms, _)| *ms);
    let mut order: Vec<EntryId> = answered.into_iter().map(|(_, id)| id).collect();
    let current = entries.iter().position(|e| e.id == *active).unwrap_or(0);
    order.extend(unmeasured(&entries[current..]));
    if tor_available && *active != EntryId::Tor {
        order.push(EntryId::Tor);
    }
    order.extend(unmeasured(&entries[..current]));
    order
}

/// Moves a stuck account to another saved connection. Returns whether a bridge did not start.
async fn failover(client_id: i32) -> bool {
    if !failover_enabled() || route_work_in_progress() {
        return false;
    }
    let recent = CLIENTS.with(|c| {
        c.borrow()
            .get(&client_id)
            .and_then(|s| s.last_failover)
            .is_some_and(|t| t.elapsed() < FAILOVER_COOLDOWN)
    });
    if recent || is_gated(client_id) {
        return false;
    }
    let Ok(tdlib::enums::AddedProxies::AddedProxies(data)) =
        tdlib::functions::get_proxies(client_id).await
    else {
        return false;
    };
    let entries = collect_entries(&data.proxies, &proxy_bridge::list_bridge_profiles());
    let active = active_id(&data.proxies);
    let from = entries
        .iter()
        .find(|e| e.id == active)
        .map(|e| e.title.clone())
        .unwrap_or_else(|| gettext("The connection"));

    let bridge_taken = bridge_carries_another_account(client_id);
    let candidates = entries.iter().filter(|e| {
        e.is_saved()
            && e.id != active
            && failover_allowed(&active, e)
            && !(bridge_taken && matches!(e.id, EntryId::Bridge(_)))
    });
    let td_proxies = &data.proxies;
    let pings: HashMap<EntryId, Ping> = futures::future::join_all(candidates.map(|entry| async move {
        (entry.id.clone(), ping(entry, td_proxies, client_id).await)
    }))
    .await
    .into_iter()
    .collect();
    // Still the same route, still stuck, still wanted, nobody choosing? The
    // checks follow the last await, right before switching.
    match tdlib::functions::get_proxies(client_id).await {
        Ok(tdlib::enums::AddedProxies::AddedProxies(now)) if active_id(&now.proxies) == active => {}
        _ => return false,
    }
    let connected = || connection_state(client_id).is_some_and(ConnState::is_connected);
    if connected() || !failover_enabled() || route_work_in_progress() {
        return false;
    }
    CLIENTS.with(|c| {
        c.borrow_mut().entry(client_id).or_default().last_failover = Some(Instant::now())
    });
    FAILING_OVER.set(Some(client_id));
    let mut switched_to = None;
    let mut start_failed = false;
    for id in failover_order(&entries, &active, &pings, tor_installed() && !bridge_taken) {
        if connected() {
            break; // The old route came back.
        }
        let to = entries
            .iter()
            .find(|e| e.id == id)
            .map(|e| e.title.clone())
            .unwrap_or_default();
        log::info!("Failover: {from} is stuck, trying {to}");
        if select(&id, client_id).await.is_ok() {
            switched_to = Some(to);
            break;
        }
        start_failed |= matches!(id, EntryId::Tor | EntryId::Bridge(_));
    }
    FAILING_OVER.set(None);
    match switched_to {
        Some(to) => emit(&Event::Notice(
            Some(client_id),
            crate::i18n::gettext_f(
                "{from} stopped working, so Messenger switched to {to}",
                &[("from", &from), ("to", &to)],
            ),
        )),
        None => log::info!("Failover: {from} is stuck and no other connection answered"),
    }
    start_failed
}

// Snapshot for the views

#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    pub entries: Vec<Entry>,
    pub td_proxies: Vec<tdlib::types::AddedProxy>,
    pub active: EntryId,
    pub kill_switch: bool,
    pub tor_installed: bool,
    pub tor_bridge: TorBridge,
    pub tor_status: TorStatus,
    pub state: Option<ConnState>,
    pub gated: bool,
}

impl Snapshot {
    pub(crate) fn from_parts(
        td_proxies: Vec<tdlib::types::AddedProxy>,
        profiles: &[BridgeProfile],
        state: Option<ConnState>,
        gated: bool,
    ) -> Self {
        Self {
            entries: collect_entries(&td_proxies, profiles),
            active: active_id(&td_proxies),
            td_proxies,
            kill_switch: kill_switch_enabled(),
            tor_installed: tor_installed(),
            tor_bridge: tor_bridge(profiles),
            tor_status: tor_status(),
            state,
            gated,
        }
    }

    /// The route the views mark as chosen: the one being switched to, or Tor
    /// while it connects (the previous route stays in use until it is done),
    /// otherwise the route in use. Exactly one entry is ever marked.
    pub(crate) fn chosen(&self, switching: Option<&EntryId>) -> EntryId {
        if let Some(id) = switching {
            return id.clone();
        }
        if matches!(self.tor_status, TorStatus::Starting { .. }) {
            return EntryId::Tor;
        }
        self.active.clone()
    }

    pub(crate) fn active_entry(&self) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == self.active)
    }

    pub(crate) fn saved(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| e.is_saved())
    }
}

pub(crate) async fn snapshot(client_id: i32) -> Result<Snapshot, String> {
    let td = match tdlib::functions::get_proxies(client_id).await {
        Ok(tdlib::enums::AddedProxies::AddedProxies(data)) => data.proxies,
        Err(e) => return Err(e.message),
    };
    Ok(Snapshot::from_parts(
        td,
        &proxy_bridge::list_bridge_profiles(),
        connection_state(client_id),
        is_gated(client_id),
    ))
}

/// How the route is doing, in words: "Connected", "Connecting…", …
pub(crate) fn status_words(snap: &Snapshot) -> String {
    if snap.gated {
        return gettext("Offline: Never connect directly is on");
    }
    if snap.active == EntryId::Tor {
        if let TorStatus::Starting { percent, summary } = &snap.tor_status {
            return crate::i18n::gettext_f(
                "Connecting · {percent}% · {words}",
                &[
                    ("percent", &percent.to_string()),
                    ("words", &tor_progress_words(summary)),
                ],
            );
        }
    }
    match snap.state {
        Some(s) if s.is_connected() => gettext("Connected"),
        Some(ConnState::WaitingForNetwork) => gettext("Waiting for the network"),
        Some(_) => gettext("Connecting…"),
        None => String::new(),
    }
}

/// One line for the Privacy page and the sidebar badge: the route's name
/// and how it is doing.
pub(crate) fn summary(snap: &Snapshot) -> (String, String) {
    let title = snap
        .active_entry()
        .map(|e| e.title.clone())
        .unwrap_or_else(|| gettext("Proxy"));
    let mut parts = vec![status_words(snap)];
    let saved = snap.saved().count();
    if saved > 0 {
        parts.push(if saved == 1 {
            gettext("1 saved")
        } else {
            crate::i18n::gettext_f("{n} saved", &[("n", &saved.to_string())])
        });
    }
    if snap.active != EntryId::Tor {
        parts.push(if snap.tor_installed {
            gettext("Tor ready")
        } else {
            gettext("Tor not installed")
        });
    }
    let subtitle = parts
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    (title, subtitle)
}

// Links and addresses for Add connection

/// What a pasted link or address is.
#[derive(Clone, Debug)]
pub(crate) enum Detected {
    /// A proxy TDLib runs itself.
    Telegram(crate::proxy_links::ParsedProxyLink),
    /// A bridge Messenger runs.
    Bridge(BridgeTransport),
}

/// Reads a pasted link: Telegram proxy links (`tg://proxy`, `t.me/socks`,
/// `socks5://`, `http://`) and bridge addresses (`ss://`, `socks5s://`,
/// `https-proxy://`, `ssh://`, `tor://host:port`).
pub(crate) fn detect_link(raw: &str) -> Result<Detected, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(gettext("Paste a link or address"));
    }
    let lower = text.to_ascii_lowercase();
    if let Some(link) = proxy_manager::parse_proxy_spec(text) {
        return Ok(Detected::Telegram(link));
    }
    if lower.starts_with("tor://") {
        // A Tor SOCKS listener that already runs is an ordinary SOCKS5 proxy
        // to TDLib; Messenger's own Tor is the built-in row.
        return match proxy_bridge::parse_bridge_uri(text)? {
            BridgeTransport::TorSocks { host, port } => {
                Ok(Detected::Telegram(crate::proxy_links::ParsedProxyLink {
                    server: host,
                    port: i32::from(port),
                    proxy_type: tdlib::enums::ProxyType::Socks5(tdlib::types::ProxyTypeSocks5 {
                        username: String::new(),
                        password: String::new(),
                    }),
                    kind_label: "SOCKS5".to_string(),
                }))
            }
            _ => Err(gettext(
                "Messenger's own Tor is the Tor row; its bridges are chosen there",
            )),
        };
    }
    match proxy_bridge::parse_bridge_uri(text) {
        Ok(transport @ (BridgeTransport::Socks5Tls(_)
        | BridgeTransport::HttpsConnectTls(_)
        | BridgeTransport::ShadowsocksAead { .. }
        | BridgeTransport::SshDynamic { .. }
        | BridgeTransport::SingBox(_))) => Ok(Detected::Bridge(transport)),
        Ok(_) => Err(gettext("That kind of link isn't supported")),
        Err(e) if text.contains("://") => Err(e),
        Err(_) => Err(gettext(
            "That isn't a proxy link. Telegram proxy links, vless://, hysteria2://, ss://, socks5s://, https-proxy:// and ssh:// addresses work.",
        )),
    }
}

/// Bridge URI builders for the Add connection form. Each result parses back
/// with [`proxy_bridge::parse_bridge_uri`].
pub(crate) mod build {
    use crate::utils::percent_encode as enc;

    fn host(h: &str) -> String {
        let h = h.trim();
        if h.contains(':') && !h.starts_with('[') {
            format!("[{h}]")
        } else {
            h.to_string()
        }
    }

    fn userinfo(user: &str, pass: &str) -> String {
        if user.is_empty() && pass.is_empty() {
            String::new()
        } else {
            format!("{}:{}@", enc(user), enc(pass))
        }
    }

    pub(crate) fn shadowsocks(server: &str, port: u16, cipher: &str, password: &str) -> String {
        format!(
            "ss://{}:{}@{}:{port}",
            enc(cipher),
            enc(password),
            host(server)
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tls(
        https: bool,
        server: &str,
        port: u16,
        user: &str,
        pass: &str,
        sni: &str,
        pin: &str,
        alpn: &[String],
    ) -> String {
        let scheme = if https { "https-proxy" } else { "socks5s" };
        let mut query = Vec::new();
        if !sni.trim().is_empty() {
            query.push(format!("sni={}", enc(sni.trim())));
        }
        if !alpn.is_empty() {
            query.push(format!("alpn={}", enc(&alpn.join(","))));
        }
        if !pin.trim().is_empty() {
            query.push(format!("pin={}", enc(pin.trim())));
        }
        let q = if query.is_empty() {
            String::new()
        } else {
            format!("?{}", query.join("&"))
        };
        format!(
            "{scheme}://{}{}:{port}{q}",
            userinfo(user, pass),
            host(server)
        )
    }

    pub(crate) fn ssh(user: &str, server: &str, port: u16, key: &str, jump: &str) -> String {
        let mut query = Vec::new();
        if !key.trim().is_empty() {
            query.push(format!("key={}", enc(key.trim())));
        }
        if !jump.trim().is_empty() {
            query.push(format!("jump={}", enc(jump.trim())));
        }
        let q = if query.is_empty() {
            String::new()
        } else {
            format!("?{}", query.join("&"))
        };
        format!("ssh://{}@{}:{port}{q}", enc(user.trim()), host(server))
    }

    pub(crate) fn singbox(
        outbound: &crate::singbox_sidecar::SingBoxOutbound,
    ) -> Result<String, String> {
        outbound.to_uri()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn added(
        id: i32,
        server: &str,
        enabled: bool,
        comment: &str,
        t: tdlib::enums::ProxyType,
    ) -> tdlib::types::AddedProxy {
        tdlib::types::AddedProxy {
            id,
            comment: comment.to_string(),
            last_used_date: 0,
            is_enabled: enabled,
            proxy: tdlib::types::Proxy {
                server: server.to_string(),
                port: 1080,
                r#type: t,
            },
        }
    }

    fn socks(user: &str, pass: &str) -> tdlib::enums::ProxyType {
        tdlib::enums::ProxyType::Socks5(tdlib::types::ProxyTypeSocks5 {
            username: user.to_string(),
            password: pass.to_string(),
        })
    }

    fn mtproto() -> tdlib::enums::ProxyType {
        tdlib::enums::ProxyType::Mtproto(tdlib::types::ProxyTypeMtproto {
            // A well-formed "dd" secret (fixture): dd + 16 bytes of hex.
            secret: format!("dd{}", "0a".repeat(16)),
        })
    }

    fn profile(id: &str, name: &str, uri: &str) -> BridgeProfile {
        BridgeProfile {
            id: id.to_string(),
            name: name.to_string(),
            uri: uri.to_string(),
            enabled: true,
        }
    }

    const BRIDGE_USER: &str = "0123456789abcdef";
    const BRIDGE_PASS: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn list_starts_with_direct_and_tor_and_hides_bridge_entries() {
        let td = vec![
            added(1, "192.0.2.4", false, "", mtproto()),
            added(
                2,
                "127.0.0.1",
                true,
                "messenger-bridge:tor",
                socks(BRIDGE_USER, BRIDGE_PASS),
            ),
            added(3, "198.51.100.8", false, "Work", socks("", "")),
        ];
        let profiles = vec![
            profile("tor", "Tor", "tor://?transport=snowflake"),
            profile(
                "bridge-1",
                "VPS",
                "ss://chacha20-ietf-poly1305:pw@203.0.113.9:8388",
            ),
            profile(
                "bridge-2",
                "Reality",
                "vless://11111111-2222-3333-4444-555555555555@host:443?security=reality&sni=www.cloudflare.com&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            ),
        ];
        let entries = collect_entries(&td, &profiles);
        let ids: Vec<EntryId> = entries.iter().map(|e| e.id.clone()).collect();
        assert_eq!(
            ids,
            vec![
                EntryId::Direct,
                EntryId::Tor,
                EntryId::Proxy(1),
                EntryId::Proxy(3),
                EntryId::Bridge("bridge-1".to_string()),
                EntryId::Bridge("bridge-2".to_string()),
            ]
        );
        assert_eq!(entries[5].kind_label, "VLESS");
        assert_eq!(entries[5].address, "host:443");
        let work = &entries[3];
        assert_eq!(work.title, "Work");
        assert_eq!(work.address, "198.51.100.8:1080");
        assert_eq!(work.kind_label, "SOCKS5");
        let unnamed = &entries[2];
        assert_eq!(unnamed.title, "192.0.2.4:1080");
        assert!(unnamed.address.is_empty());
        assert_eq!(entries[4].kind_label, "Shadowsocks");
        assert_eq!(entries[4].address, "203.0.113.9:8388");
    }

    #[test]
    fn active_route_is_read_from_the_enabled_entry() {
        let tor = added(
            2,
            "127.0.0.1",
            true,
            "messenger-bridge:tor",
            socks(BRIDGE_USER, BRIDGE_PASS),
        );
        assert_eq!(active_id(&[tor]), EntryId::Tor);
        let ssh = added(
            4,
            "127.0.0.1",
            true,
            "messenger-bridge:bridge-9",
            socks(BRIDGE_USER, BRIDGE_PASS),
        );
        assert_eq!(active_id(&[ssh]), EntryId::Bridge("bridge-9".to_string()));
        let own = added(5, "192.0.2.4", true, "", mtproto());
        assert_eq!(active_id(&[own]), EntryId::Proxy(5));
        let off = added(6, "192.0.2.4", false, "", mtproto());
        assert_eq!(active_id(&[off]), EntryId::Direct);
        assert_eq!(active_id(&[]), EntryId::Direct);
        // A marked entry the user edited is theirs, not a bridge.
        let edited = added(
            7,
            "192.0.2.4",
            true,
            "messenger-bridge:tor",
            socks("me", "pw"),
        );
        assert_eq!(active_id(&[edited]), EntryId::Proxy(7));
    }

    #[test]
    fn tor_bridge_choice_round_trips_through_its_uri() {
        for choice in [
            TorBridge::None,
            TorBridge::Obfs4,
            TorBridge::Snowflake,
            TorBridge::Custom(vec![
                "obfs4 192.0.2.4:443 0123456789ABCDEF0123456789ABCDEF01234567 cert=a+b/c== iat-mode=0".to_string(),
                "webtunnel [2001:db8::1]:443 0123456789ABCDEF0123456789ABCDEF01234567 url=https://x.example/p ver=0.0.1".to_string(),
            ]),
        ] {
            let uri = choice.uri();
            assert_eq!(TorBridge::from_uri(&uri), Some(choice.clone()), "{uri}");
            // And Messenger's Tor accepts it.
            match proxy_bridge::parse_bridge_uri(&uri).expect("tor uri parses") {
                BridgeTransport::TorManaged { bridges } => match &choice {
                    TorBridge::None => assert!(bridges.is_empty()),
                    TorBridge::Custom(lines) => assert_eq!(bridges.len(), lines.len()),
                    _ => assert!(!bridges.is_empty()),
                },
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(TorBridge::from_uri("tor://127.0.0.1:9050"), None);
        assert_eq!(TorBridge::from_uri("ss://x"), None);
    }

    #[test]
    fn never_direct_gates_only_the_direct_route() {
        assert!(should_gate(true, &EntryId::Direct));
        assert!(!should_gate(true, &EntryId::Tor));
        assert!(!should_gate(true, &EntryId::Proxy(1)));
        assert!(!should_gate(false, &EntryId::Direct));
    }

    #[test]
    fn failover_tries_answering_connections_fastest_first_then_tor_never_direct() {
        let td = vec![
            added(1, "192.0.2.1", true, "", mtproto()),
            added(2, "192.0.2.2", false, "", mtproto()),
            added(3, "192.0.2.3", false, "", socks("", "")),
            added(4, "192.0.2.4", false, "", socks("", "")),
        ];
        let entries = collect_entries(&td, &[]);
        let mut pings = HashMap::new();
        pings.insert(EntryId::Direct, Ping::Ms(5));
        pings.insert(EntryId::Proxy(1), Ping::Ms(1));
        pings.insert(EntryId::Proxy(2), Ping::Ms(300));
        pings.insert(EntryId::Proxy(3), Ping::Ms(40));
        pings.insert(EntryId::Proxy(4), Ping::Unreachable);
        let order = failover_order(&entries, &EntryId::Proxy(1), &pings, true);
        assert_eq!(
            order,
            vec![EntryId::Proxy(3), EntryId::Proxy(2), EntryId::Tor]
        );
        let without_tor = failover_order(&entries, &EntryId::Proxy(1), &pings, false);
        assert_eq!(without_tor, vec![EntryId::Proxy(3), EntryId::Proxy(2)]);
        let from_tor = failover_order(&entries, &EntryId::Tor, &pings, true);
        assert!(!from_tor.contains(&EntryId::Tor));
        assert!(!from_tor.contains(&EntryId::Direct));
    }

    /// Under Never connect directly, and next to Tor, nothing is pinged.
    #[test]
    fn failover_tries_saved_connections_that_could_not_be_measured() {
        let td = vec![
            added(1, "192.0.2.1", false, "", socks("", "")),
            added(2, "192.0.2.2", true, "", socks("", "")),
            added(3, "192.0.2.3", false, "", socks("", "")),
        ];
        let entries = collect_entries(&td, &[]);
        let mut pings: HashMap<EntryId, Ping> =
            entries.iter().map(|e| (e.id.clone(), Ping::Blocked)).collect();
        // Onwards from the route in use, and Tor before the list starts over: two dead
        // proxies must not take turns forever.
        assert_eq!(
            failover_order(&entries, &EntryId::Proxy(2), &pings, true),
            vec![EntryId::Proxy(3), EntryId::Tor, EntryId::Proxy(1)]
        );
        // One that answered goes first.
        pings.insert(EntryId::Proxy(1), Ping::Ms(80));
        assert_eq!(
            failover_order(&entries, &EntryId::Proxy(2), &pings, false),
            vec![EntryId::Proxy(1), EntryId::Proxy(3)]
        );
    }

    /// Tor as the route forbids direct probes from the start, not only once it runs.
    #[test]
    fn an_account_on_tor_blocks_direct_probes() {
        let account_on = |route: EntryId| {
            let conn = ClientConn { route: Some(route), ..Default::default() };
            CLIENTS.with(|c| c.borrow_mut().insert(7, conn));
        };
        let on_tor = || CLIENTS.with(|c| c.borrow().values().any(|s| s.route == Some(EntryId::Tor)));
        account_on(EntryId::Direct);
        assert!(!on_tor());
        account_on(EntryId::Tor);
        assert!(direct_probe_blocked());
        forget_client(7);
        assert!(!on_tor());
    }

    /// Each try behind a proxy that answers but forwards nothing passes through both
    /// connecting states; the wait for failover must not start over with it.
    #[test]
    fn a_stuck_account_waits_once_per_route() {
        let mut account = ClientConn::default();
        assert_eq!(account.follow(EntryId::Proxy(1)), None);
        let Some(Some(first)) = account.enter(ConnState::ConnectingToProxy) else {
            panic!("no check armed");
        };
        assert_eq!(account.enter(ConnState::Connecting), Some(None));
        assert_eq!(account.enter(ConnState::ConnectingToProxy), Some(None));
        assert_eq!(account.enter(ConnState::ConnectingToProxy), None);
        assert_eq!(account.follow(EntryId::Proxy(1)), None);
        assert_eq!(account.generation, first);
        // Another route gets the whole wait, and so does the next time it gets stuck.
        let second = account.follow(EntryId::Proxy(2)).unwrap();
        assert_ne!(second, first);
        assert_eq!(account.enter(ConnState::Ready), Some(None));
        assert_ne!(account.generation, second);
        assert_eq!(account.follow(EntryId::Proxy(1)), None);
        assert!(matches!(account.enter(ConnState::Connecting), Some(Some(_))));
    }

    #[test]
    fn failover_leaves_the_bridge_of_another_online_account_alone() {
        let conn = |route: EntryId, state: ConnState| ClientConn {
            route: Some(route),
            state: Some(state),
            ..Default::default()
        };
        CLIENTS.with(|c| {
            let mut clients = c.borrow_mut();
            clients.insert(1, conn(EntryId::Tor, ConnState::Ready));
            clients.insert(2, conn(EntryId::Proxy(4), ConnState::Connecting));
        });
        assert!(bridge_carries_another_account(2));
        assert!(!bridge_carries_another_account(1));
        CLIENTS.with(|c| c.borrow_mut().insert(1, conn(EntryId::Tor, ConnState::ConnectingToProxy)));
        assert!(!bridge_carries_another_account(2));
        CLIENTS.with(|c| c.borrow_mut().clear());
    }

    #[test]
    fn an_encrypted_route_never_fails_over_to_a_plain_proxy() {
        let td = vec![
            added(1, "192.0.2.1", true, "", socks("", "")),
            added(2, "192.0.2.2", false, "", socks("", "")),
        ];
        let entries = collect_entries(&td, &[]);
        let plain = entries.iter().find(|e| e.id == EntryId::Proxy(2)).unwrap();
        assert!(failover_allowed(&EntryId::Proxy(1), plain));
        assert!(!failover_allowed(&EntryId::Tor, plain));
        assert!(!failover_allowed(&EntryId::Bridge("b".into()), plain));
    }

    #[test]
    fn pasted_links_are_sorted_into_telegram_proxies_and_bridges() {
        assert!(matches!(
            detect_link(&format!(
                "tg://proxy?server=192.0.2.4&port=443&secret=dd{}",
                "0a".repeat(16)
            )),
            Ok(Detected::Telegram(_))
        ));
        assert!(matches!(
            detect_link("https://t.me/socks?server=192.0.2.4&port=1080&user=u&pass=p"),
            Ok(Detected::Telegram(_))
        ));
        assert!(matches!(
            detect_link("ss://chacha20-ietf-poly1305:pw@203.0.113.9:8388"),
            Ok(Detected::Bridge(BridgeTransport::ShadowsocksAead { .. }))
        ));
        assert!(matches!(
            detect_link("ssh://me@vps.example:2222?key=/home/user/.ssh/id_ed25519"),
            Ok(Detected::Bridge(BridgeTransport::SshDynamic {
                port: 2222,
                ..
            }))
        ));
        match detect_link("tor://127.0.0.1:9150") {
            Ok(Detected::Telegram(link)) => {
                assert_eq!(link.server, "127.0.0.1");
                assert_eq!(link.port, 9150);
                assert_eq!(link.kind_label, "SOCKS5");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(detect_link("tor://?transport=snowflake").is_err());
        // Malformed VLESS (bad UUID / missing Reality pbk & sni) still rejected cleanly:
        assert!(detect_link("vless://uuid@host:443?security=reality").is_err());
        // Valid VLESS Reality & Hysteria2 links are recognised as bridges:
        assert!(matches!(
            detect_link("vless://11111111-2222-3333-4444-555555555555@edge.example:443?security=reality&sni=www.cloudflare.com&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&flow=xtls-rprx-vision"),
            Ok(Detected::Bridge(BridgeTransport::SingBox(
                crate::singbox_sidecar::SingBoxOutbound::Vless(_)
            )))
        ));
        assert!(matches!(
            detect_link("hy2://pw@hy2.example:8443?sni=hy2.example&obfs=salamander&obfs-password=opw"),
            Ok(Detected::Bridge(BridgeTransport::SingBox(
                crate::singbox_sidecar::SingBoxOutbound::Hysteria2(_)
            )))
        ));
        assert!(detect_link("hello there").is_err());
        assert!(detect_link("").is_err());
    }

    #[test]
    fn built_bridge_addresses_parse_back() {
        let ss = build::shadowsocks("203.0.113.9", 8388, "aes-256-gcm", "p@ss:w/rd");
        match proxy_bridge::parse_bridge_uri(&ss).unwrap() {
            BridgeTransport::ShadowsocksAead {
                host,
                port,
                password,
                ..
            } => {
                assert_eq!(
                    (host.as_str(), port, password.as_str()),
                    ("203.0.113.9", 8388, "p@ss:w/rd")
                );
            }
            other => panic!("unexpected {other:?}"),
        }
        let pin = "sha256/47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
        let tls = build::tls(
            false,
            "proxy.example",
            1443,
            "u s",
            "p&w",
            "front.example",
            pin,
            &[],
        );
        match proxy_bridge::parse_bridge_uri(&tls).unwrap() {
            BridgeTransport::Socks5Tls(p) => {
                assert_eq!(p.host, "proxy.example");
                assert_eq!(p.port, 1443);
                assert_eq!(p.username, "u s");
                assert_eq!(p.password, "p&w");
                assert_eq!(p.sni.as_deref(), Some("front.example"));
                assert!(p.spki_pin_sha256.is_some());
            }
            other => panic!("unexpected {other:?}"),
        }
        let https = build::tls(
            true,
            "2001:db8::5",
            443,
            "",
            "",
            "",
            "",
            &["h2".to_string()],
        );
        match proxy_bridge::parse_bridge_uri(&https).unwrap() {
            BridgeTransport::HttpsConnectTls(p) => {
                assert_eq!(p.host, "2001:db8::5");
                assert_eq!(p.alpn, vec!["h2".to_string()]);
            }
            other => panic!("unexpected {other:?}"),
        }
        let ssh = build::ssh(
            "me",
            "vps.example",
            2222,
            "/home/user/.ssh/id_ed25519",
            "bastion.example",
        );
        match proxy_bridge::parse_bridge_uri(&ssh).unwrap() {
            BridgeTransport::SshDynamic {
                user,
                host,
                port,
                identity_file,
                proxy_jump,
            } => {
                assert_eq!(
                    (user.as_str(), host.as_str(), port),
                    ("me", "vps.example", 2222)
                );
                assert_eq!(identity_file.as_deref(), Some("/home/user/.ssh/id_ed25519"));
                assert_eq!(proxy_jump.as_deref(), Some("bastion.example"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Live: Messenger's own Tor (no bridge) started through the bridge code,
    /// with its progress reaching the status hub, then a SOCKS5 CONNECT to
    /// Telegram's DC 2 through the bridge. Uses a temporary data directory.
    /// Run with `cargo test -- --ignored tor_live`.
    #[test]
    #[ignore]
    fn tor_live_progress_and_telegram_through_the_bridge() {
        use std::io::Read as _;
        use std::io::Write as _;
        let dir = std::env::temp_dir().join(format!("connux-tor-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("XDG_DATA_HOME", &dir);
        assert!(
            glib::user_data_dir().starts_with(&dir),
            "Tor must not use the real data directory"
        );
        set_tor_status(TorStatus::Starting {
            percent: 0,
            summary: String::new(),
        });
        let started = Instant::now();
        let handle =
            proxy_bridge::start_local_bridge(proxy_bridge::parse_bridge_uri("tor://").unwrap())
                .expect("Messenger's Tor starts");
        let boot = started.elapsed();
        match tor_status() {
            TorStatus::Starting { percent, summary } => {
                assert_eq!(
                    percent, 100,
                    "progress reached the hub: {percent} {summary}"
                );
                assert_eq!(tor_progress_words(&summary), "connected");
            }
            other => panic!("unexpected status {other:?}"),
        }
        let mut s = std::net::TcpStream::connect(handle.listen_addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        s.write_all(&[5, 1, 2]).unwrap();
        let mut reply = [0u8; 2];
        s.read_exact(&mut reply).unwrap();
        assert_eq!(reply, [5, 2]);
        let (u, p) = (
            handle.session_user.as_bytes(),
            handle.session_pass.as_bytes(),
        );
        let mut auth = vec![1, u.len() as u8];
        auth.extend_from_slice(u);
        auth.push(p.len() as u8);
        auth.extend_from_slice(p);
        s.write_all(&auth).unwrap();
        s.read_exact(&mut reply).unwrap();
        assert_eq!(reply, [1, 0], "bridge login");
        let connect_started = Instant::now();
        s.write_all(&[5, 1, 0, 1, 149, 154, 167, 50, 0x01, 0xBB])
            .unwrap();
        let mut head = [0u8; 10];
        s.read_exact(&mut head).unwrap();
        assert_eq!(
            head[1], 0,
            "CONNECT to Telegram DC 2 through Tor: reply {}",
            head[1]
        );
        eprintln!(
            "Tor bootstrapped in {:.1} s; Telegram DC 2 reached through it in {} ms",
            boot.as_secs_f64(),
            connect_started.elapsed().as_millis()
        );
        handle.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quick_switcher_caps_to_five_lowest_ping_and_keeps_active() {
        let mut entries = vec![Entry {
            id: EntryId::Direct,
            title: "Direct".into(),
            kind_label: String::new(),
            address: String::new(),
            source: EntrySource::Direct,
        }];
        let mut pings = HashMap::new();
        for i in 1..=10i32 {
            let id = EntryId::Proxy(i);
            entries.push(Entry {
                id: id.clone(),
                title: format!("Proxy {i}"),
                kind_label: "SOCKS5".into(),
                address: format!("10.0.0.{i}:1080"),
                source: EntrySource::Direct,
            });
            // Make proxies 9, 7, 5, 3, 1 the five fastest, while proxy 10 is active & slow.
            let p = match i {
                9 => Ping::Ms(18),
                7 => Ping::Ms(24),
                5 => Ping::Ms(31),
                3 => Ping::Ms(42),
                1 => Ping::Ms(55),
                2 => Ping::Ms(120),
                4 => Ping::Unreachable,
                10 => Ping::Ms(450),
                _ => Ping::Ms(200),
            };
            pings.insert(id, p);
        }
        let snap = Snapshot {
            entries,
            td_proxies: vec![],
            active: EntryId::Proxy(10),
            kill_switch: false,
            tor_installed: false,
            tor_bridge: TorBridge::None,
            tor_status: TorStatus::Idle,
            state: Some(ConnState::Ready),
            gated: false,
        };
        let (picked, total_saved) = select_quick_switcher_entries(&snap, &pings, 5);
        assert_eq!(total_saved, 10);
        // 1 built-in (Direct) + 5 saved = 6 total rows.
        assert_eq!(picked.len(), 6);
        let saved_ids: Vec<_> = picked
            .iter()
            .filter(|e| e.is_saved())
            .map(|e| e.id.clone())
            .collect();
        // Top 4 fastest + active proxy 10 swapped into slot 5 (never exceeds 5).
        assert_eq!(
            saved_ids,
            vec![
                EntryId::Proxy(9),
                EntryId::Proxy(7),
                EntryId::Proxy(5),
                EntryId::Proxy(3),
                EntryId::Proxy(10),
            ]
        );
    }

    #[test]
    fn tor_progress_reads_in_plain_words() {
        assert_eq!(
            tor_progress_words("Loading relay descriptors"),
            "loading relay information"
        );
        assert_eq!(tor_progress_words("Done"), "connected");
        assert_eq!(
            tor_progress_words("Establishing a Tor circuit"),
            "building a route"
        );
        assert_eq!(tor_progress_words(""), "starting");
    }
}

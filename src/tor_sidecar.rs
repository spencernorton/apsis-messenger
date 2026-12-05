//! Messenger's own Tor, started when a `tor://` bridge is chosen.
//!
//! `tor://` with no host starts the host's `tor` (package `tor`, installed in
//! `/usr/sbin`) as a child of Messenger: its own data directory under the user
//! data directory, a SOCKS port Tor picks itself (`auto`), and
//! `__OwningControllerProcess` set to Messenger's PID so it exits with the app
//! even after a crash. The system `tor.service` is not needed and not used.
//! `tor://host:port` still points at a Tor SOCKS listener that already runs.
//!
//! Bridges: `tor://?transport=snowflake` or `?transport=obfs4` use the Tor
//! Project's built-in bridges; `tor://?bridge=<line>` (repeatable) takes lines
//! from bridges.torproject.org. Each transport needs its client program
//! (`obfs4proxy`/`lyrebird`, `snowflake-client`).

use std::io::BufRead;
use std::io::BufReader;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use gtk::glib;

use crate::utils;

/// How long Tor may take to reach "Bootstrapped 100%".
pub(crate) const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(90);
/// Bridges (Snowflake in particular) bootstrap much more slowly.
pub(crate) const BOOTSTRAP_TIMEOUT_BRIDGES: Duration = Duration::from_secs(240);
const MAX_BRIDGE_LINE: usize = 1024;
const MAX_BRIDGES: usize = 16;

// The Tor Project's built-in bridges, as Tor Browser gets them
// (POST https://bridges.torproject.org/moat/circumvention/builtin, fetched
// 2026-11-25, duplicates removed).
pub(crate) const BUILTIN_OBFS4: &[&str] = &[
    "obfs4 146.57.248.225:22 10A6CD36A537FCE513A322361547444B393989F0 cert=K1gDtDAIcUfeLqbstggjIw2rtgIKqdIhUlHp82XRqNSq/mtAjp1BIC9vHKJ2FAEpGssTPw iat-mode=0",
    "obfs4 37.218.245.14:38224 D9A82D2F9C2F65A18407B1D2B764F130847F8B5D cert=bjRaMrr1BRiAW8IE9U5z27fQaYgOhX1UCmOpg2pFpoMvo6ZgQMzLsaTzzQNTlm7hNcb+Sg iat-mode=0",
    "obfs4 51.222.13.177:80 5EDAC3B810E12B01F6FD8050D2FD3E277B289A08 cert=2uplIpLQ0q9+0qMFrK5pkaYRDOe460LL9WHBvatgkuRr/SL31wBOEupaMMJ6koRE6Ld0ew iat-mode=0",
];
pub(crate) const BUILTIN_SNOWFLAKE: &[&str] = &[
    "snowflake 192.0.2.3:80 2B280B23E1107BB62ABFC40DDCC8824814F80A72 fingerprint=2B280B23E1107BB62ABFC40DDCC8824814F80A72 url=https://1098762253.rsc.cdn77.org/ fronts=app.datapacket.com,www.datapacket.com ice=stun:stun.epygi.com:3478,stun:stun.uls.co.za:3478,stun:stun.voipgate.com:3478,stun:stun.mixvoip.com:3478,stun:stun.telnyx.com:3478,stun:stun.hot-chilli.net:3478,stun:stun.fitauto.ru:3478,stun:stun.m-online.net:3478 utls-imitate=hellorandomizedalpn",
    "snowflake 192.0.2.4:80 8838024498816A039FCBBAB14E6F40A0843051FA fingerprint=8838024498816A039FCBBAB14E6F40A0843051FA url=https://1098762253.rsc.cdn77.org/ fronts=app.datapacket.com,www.datapacket.com ice=stun:stun.epygi.com:3478,stun:stun.uls.co.za:3478,stun:stun.voipgate.com:3478,stun:stun.mixvoip.com:3478,stun:stun.telnyx.com:3478,stun:stun.hot-chilli.net:3478,stun:stun.fitauto.ru:3478,stun:stun.m-online.net:3478 utls-imitate=hellorandomizedalpn",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PluggableTransport {
    Obfs4,
    Snowflake,
    Webtunnel,
    Meek,
}

impl PluggableTransport {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "obfs4" => Some(Self::Obfs4),
            "snowflake" => Some(Self::Snowflake),
            "webtunnel" => Some(Self::Webtunnel),
            "meek_lite" | "meek" => Some(Self::Meek),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Obfs4 => "obfs4",
            Self::Snowflake => "snowflake",
            Self::Webtunnel => "webtunnel",
            Self::Meek => "meek_lite",
        }
    }

    /// Programs that provide this transport, best first.
    fn plugin_candidates(self) -> &'static [&'static str] {
        match self {
            Self::Obfs4 | Self::Meek => &["lyrebird", "obfs4proxy"],
            Self::Snowflake => &["snowflake-client"],
            Self::Webtunnel => &["lyrebird", "webtunnel-client"],
        }
    }

    pub(crate) fn package_hint(self) -> &'static str {
        match self {
            Self::Obfs4 | Self::Meek => "obfs4proxy",
            Self::Snowflake => "snowflake-client",
            Self::Webtunnel => "lyrebird",
        }
    }

    /// The transport a bridge line uses, `None` for a plain relay bridge.
    pub(crate) fn of_bridge_line(line: &str) -> Option<Self> {
        line.split_ascii_whitespace()
            .next()
            .and_then(Self::from_name)
    }
}

/// Checks one bridge line and returns it with its spaces normalised.
///
/// The line ends up in a torrc, which is line based, so anything that could
/// end the line or start a comment is refused: no control characters, no
/// `#`, ASCII only. A leading `Bridge ` (as copied from a torrc) is dropped.
pub(crate) fn validate_bridge_line(raw: &str) -> Result<String, String> {
    let line = raw.trim();
    let line = line
        .strip_prefix("Bridge ")
        .or_else(|| line.strip_prefix("bridge "))
        .unwrap_or(line)
        .trim();
    if line.is_empty() {
        return Err("The bridge line is empty".to_string());
    }
    if line.len() > MAX_BRIDGE_LINE {
        return Err("The bridge line is too long".to_string());
    }
    if line
        .chars()
        .any(|c| c.is_control() || !c.is_ascii() || matches!(c, '#' | '"' | '\\'))
    {
        return Err("The bridge line contains characters a bridge line cannot have".to_string());
    }
    let mut tokens = line.split_ascii_whitespace();
    let first = tokens.next().unwrap_or_default();
    let addr = if PluggableTransport::from_name(first).is_some() {
        tokens.next().unwrap_or_default()
    } else {
        first
    };
    if !is_host_port(addr) {
        return Err(format!(
            "The bridge line has no address:port (found '{addr}')"
        ));
    }
    Ok(line.split_ascii_whitespace().collect::<Vec<_>>().join(" "))
}

fn is_host_port(raw: &str) -> bool {
    let (host, port) = if let Some(rest) = raw.strip_prefix('[') {
        match rest.split_once("]:") {
            Some((h, p)) => (h, p),
            None => return false,
        }
    } else {
        match raw.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') => (h, p),
            _ => return false,
        }
    };
    !host.is_empty() && port.parse::<u16>().is_ok_and(|p| p != 0)
}

/// Bridge lines for a `transport=` name in a `tor://` URI.
pub(crate) fn builtin_bridges(transport: &str) -> Option<Vec<String>> {
    let lines: &[&str] = match transport.trim().to_ascii_lowercase().as_str() {
        "snowflake" => BUILTIN_SNOWFLAKE,
        "obfs4" => BUILTIN_OBFS4,
        _ => return None,
    };
    Some(lines.iter().map(|l| (*l).to_string()).collect())
}

/// Finds an executable in the sbin and bin directories, then on `PATH`.
/// (`tor` is in `/usr/sbin`, which a desktop session's `PATH` may lack.)
pub(crate) fn find_executable(name: &str) -> Option<PathBuf> {
    for dir in ["/usr/sbin", "/usr/bin", "/usr/local/sbin", "/usr/local/bin"] {
        let candidate = Path::new(dir).join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    })
}

pub(crate) fn find_tor_binary() -> Option<PathBuf> {
    find_executable("tor")
}

/// The program that provides `transport`, if one is installed.
pub(crate) fn find_plugin(transport: PluggableTransport) -> Option<PathBuf> {
    transport
        .plugin_candidates()
        .iter()
        .find_map(|name| find_executable(name))
}

fn data_dir() -> PathBuf {
    glib::user_data_dir().join("apsis-messenger").join("tor")
}

fn torrc_quote(path: &Path) -> Result<String, String> {
    let s = path.to_string_lossy();
    if s.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
        return Err("The Tor data directory path cannot be written to a torrc".to_string());
    }
    Ok(format!("\"{s}\""))
}

/// The torrc Messenger writes for its own Tor.
pub(crate) fn torrc_text(
    data_dir: &Path,
    owner_pid: u32,
    bridges: &[String],
    plugins: &[(PluggableTransport, PathBuf)],
) -> Result<String, String> {
    let mut out = String::from("# Written by Messenger on every start; edits are lost.\n");
    out.push_str(&format!("DataDirectory {}\n", torrc_quote(data_dir)?));
    out.push_str("SocksPort 127.0.0.1:auto IsolateSOCKSAuth\n");
    out.push_str("ClientOnly 1\n");
    out.push_str("AvoidDiskWrites 1\n");
    out.push_str("Log notice stdout\n");
    out.push_str(&format!("__OwningControllerProcess {owner_pid}\n"));
    if !bridges.is_empty() {
        out.push_str("UseBridges 1\n");
        for (transport, program) in plugins {
            // Tor splits `exec` on spaces and keeps quotes literally, so the
            // path is written bare and must not contain spaces.
            let path = program.to_string_lossy();
            if path
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == '"')
            {
                return Err(format!(
                    "The {} program path cannot be used by Tor",
                    transport.name()
                ));
            }
            out.push_str(&format!(
                "ClientTransportPlugin {} exec {path}\n",
                transport.name()
            ));
        }
        for line in bridges {
            out.push_str(&format!("Bridge {}\n", validate_bridge_line(line)?));
        }
    }
    Ok(out)
}

/// A child process shared between its starter and its owner, so either can
/// stop it (`None` once stopped).
pub(crate) type SharedChild = Arc<Mutex<Option<Child>>>;

/// Kills and reaps a shared child, if it still runs. The lock is held until
/// the process has exited, so a concurrent stopper returns only once the
/// process (and Tor's data-directory lock) is gone.
pub(crate) fn stop_child(child: &SharedChild) {
    let mut guard = child.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(mut c) = guard.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

#[derive(Clone)]
struct SlotEntry {
    child: SharedChild,
    /// Bootstrapped and handed to its bridge.
    ready: Arc<AtomicBool>,
    /// Set by [`abort_bootstrapping`]; also stops a start whose process is
    /// not installed yet (checked under the child's lock before installing).
    cancelled: Arc<AtomicBool>,
}

/// Bumped by every [`abort_bootstrapping`]. A start told the epoch it was
/// asked under gives up if it moved, which covers a choice made before the
/// start was registered in [`SLOT`].
static EPOCH: AtomicU64 = AtomicU64::new(0);

pub(crate) fn epoch() -> u64 {
    EPOCH.load(Ordering::SeqCst)
}

#[cfg(test)]
static BEFORE_SPAWN: Mutex<Option<fn()>> = Mutex::new(None);

/// The one managed Tor (every instance uses the same data directory, which
/// Tor locks). Held from spawn on, including while it bootstraps.
static SLOT: Mutex<Option<SlotEntry>> = Mutex::new(None);

/// Stops a managed Tor that is still bootstrapping (its start then fails);
/// a Tor that finished and belongs to a bridge is left alone. Called on
/// every user proxy choice, so nobody waits for an obsolete Tor to connect.
pub(crate) fn abort_bootstrapping() {
    EPOCH.fetch_add(1, Ordering::SeqCst);
    let pending = SLOT
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .filter(|e| !e.ready.load(Ordering::SeqCst));
    if let Some(entry) = pending {
        entry.cancelled.store(true, Ordering::SeqCst);
        stop_child(&entry.child);
    }
}

/// What a start returns when a newer start or proxy choice stopped its Tor.
pub(crate) const STOPPED_FOR_NEWER: &str = "Tor was stopped for a newer proxy choice";

/// Serialises "stop the previous Tor, spawn the next" so two starts cannot
/// both spawn against the locked data directory.
static SPAWN: Mutex<()> = Mutex::new(());

/// Messenger's own running Tor: the child process and its SOCKS port.
pub(crate) struct ManagedTor {
    pub child: SharedChild,
    pub socks_port: u16,
}

enum TorEvent {
    SocksPort(u16),
    Progress(u8, String),
    Problem(String),
}

/// Tor's own message is what follows the first "] " of `<date> [notice] <message>`.
/// Anchoring there keeps text that a pluggable transport or a relay name carries
/// inside its own message (`[notice] Managed proxy "x": ... Opened Socks ...`)
/// from being read as Tor's status.
fn notice_message(line: &str) -> Option<&str> {
    let (head, message) = line.split_once("] ")?;
    head.ends_with("[notice").then_some(message)
}

fn parse_log_line(line: &str) -> Option<TorEvent> {
    if let Some(message) = notice_message(line) {
        if let Some(rest) = message.strip_prefix("Opened Socks listener connection (ready) on ") {
            let port = rest.trim().rsplit(':').next()?.parse::<u16>().ok()?;
            return Some(TorEvent::SocksPort(port));
        }
        if let Some(rest) = message.strip_prefix("Bootstrapped ") {
            let (pct, tail) = rest.split_once('%')?;
            let pct = pct.trim().parse::<u8>().ok()?;
            let summary = tail.split_once("): ").map(|(_, s)| s).unwrap_or(tail);
            return Some(TorEvent::Progress(pct.min(100), summary.trim().to_string()));
        }
        return None;
    }
    if line.contains("[err]") || line.contains("[warn]") {
        let msg = line
            .split_once("] ")
            .map(|(_, m)| m)
            .unwrap_or(line)
            .trim()
            .to_string();
        return Some(TorEvent::Problem(msg));
    }
    None
}

/// Starts Messenger's own Tor and waits until it has fully connected.
///
/// Blocks for up to [`BOOTSTRAP_TIMEOUT`] (or [`BOOTSTRAP_TIMEOUT_BRIDGES`]);
/// call it off the GTK main thread. `progress` gets each "Bootstrapped N%".
/// With `asked_at` (an [`epoch`] read when the start was asked for) it gives
/// up as soon as a newer choice is noticed, even before Tor is spawned.
pub(crate) fn start(
    bridges: &[String],
    progress: &dyn Fn(u8, &str),
    asked_at: Option<u64>,
) -> Result<ManagedTor, String> {
    let tor = find_tor_binary()
        .ok_or_else(|| "Tor is not installed (Ubuntu package `tor`)".to_string())?;
    if bridges.len() > MAX_BRIDGES {
        return Err(format!("At most {MAX_BRIDGES} bridges can be used at once"));
    }
    let mut plugins: Vec<(PluggableTransport, PathBuf)> = Vec::new();
    for line in bridges {
        if let Some(transport) = PluggableTransport::of_bridge_line(line) {
            if plugins.iter().any(|(t, _)| *t == transport) {
                continue;
            }
            let program = find_plugin(transport).ok_or_else(|| {
                format!(
                    "{} bridges need the package `{}`, which is not installed",
                    transport.name(),
                    transport.package_hint()
                )
            })?;
            plugins.push((transport, program));
        }
    }

    let dir = data_dir();
    let torrc = dir.join("torrc");
    let text = torrc_text(&dir, std::process::id(), bridges, &plugins)?;

    // A newer start replaces an older one, even one still bootstrapping:
    // its process is killed and reaped (releasing the data-directory lock)
    // before this one spawns, and its start returns "replaced".
    let shared: SharedChild = Arc::new(Mutex::new(None));
    let ready = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::new(AtomicBool::new(false));
    let stdout = {
        let _spawn = SPAWN.lock().unwrap_or_else(|p| p.into_inner());
        let previous = SLOT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replace(SlotEntry {
                child: shared.clone(),
                ready: ready.clone(),
                cancelled: cancelled.clone(),
            });
        if let Some(previous) = previous {
            stop_child(&previous.child);
        }
        // Registered: a later abort finds this entry. One that came before
        // moved the epoch.
        if asked_at.is_some_and(|e| e != epoch()) {
            return Err(STOPPED_FOR_NEWER.to_string());
        }
        // Written under SPAWN so a concurrent start cannot swap the torrc
        // between this write and this spawn.
        utils::ensure_private_dir(&dir)?;
        utils::write_private_file_atomic(&torrc, text.as_bytes())?;
        #[cfg(test)]
        if let Some(hook) = *BEFORE_SPAWN.lock().unwrap_or_else(|p| p.into_inner()) {
            hook();
        }
        let mut cmd = Command::new(&tor);
        cmd.arg("-f")
            .arg(&torrc)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Spawned from the application-lifetime supervisor so Tor dies with us.
        let mut child = crate::singbox_sidecar::spawn_with_pdeathsig(cmd)
            .map_err(|e| format!("Could not start {}: {e}", tor.display()))?;
        let stdout = child.stdout.take();
        let mut slot_child = shared.lock().unwrap_or_else(|p| p.into_inner());
        if cancelled.load(Ordering::SeqCst) {
            // Aborted while spawning: the abort saw no process to stop.
            let _ = child.kill();
            let _ = child.wait();
            return Err(STOPPED_FOR_NEWER.to_string());
        }
        *slot_child = Some(child);
        stdout
    };
    let Some(stdout) = stdout else {
        stop_child(&shared);
        return Err("Tor started without an output pipe".to_string());
    };

    // Tor keeps logging after it is ready; this thread drains the pipe for
    // the life of the process so Tor never blocks on a full pipe.
    let (tx, rx) = mpsc::channel::<TorEvent>();
    let spawned = thread::Builder::new()
        .name("messenger-tor-log".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Some(event) = parse_log_line(&line) {
                    let _ = tx.send(event);
                }
            }
        });
    if let Err(e) = spawned {
        // Without a reader Tor would block on a full pipe; do not leave it running.
        stop_child(&shared);
        return Err(format!("Could not watch Tor's log: {e}"));
    }

    let timeout = if bridges.is_empty() {
        BOOTSTRAP_TIMEOUT
    } else {
        BOOTSTRAP_TIMEOUT_BRIDGES
    };
    let deadline = Instant::now() + timeout;
    let mut port: Option<u16> = None;
    let mut last_pct = 0u8;
    let mut last_summary = String::from("starting");
    let mut last_problem: Option<String> = None;
    let fail = |msg: String| -> Result<ManagedTor, String> {
        stop_child(&shared);
        Err(msg)
    };

    loop {
        {
            let mut guard = shared.lock().unwrap_or_else(|p| p.into_inner());
            match guard.as_mut() {
                None => return Err(STOPPED_FOR_NEWER.to_string()),
                Some(child) => {
                    if let Ok(Some(status)) = child.try_wait() {
                        guard.take();
                        let why = last_problem.unwrap_or_else(|| format!("exit status {status}"));
                        return Err(format!("Tor stopped while connecting: {why}"));
                    }
                }
            }
        }
        let now = Instant::now();
        if now >= deadline {
            let why = last_problem
                .map(|p| format!("; last warning: {p}"))
                .unwrap_or_default();
            return fail(format!(
                "Tor did not connect within {} s (reached {last_pct}%: {last_summary}{why})",
                timeout.as_secs()
            ));
        }
        match rx.recv_timeout((deadline - now).min(Duration::from_millis(250))) {
            // Only the first listener line counts; later ones could be spoofed.
            Ok(TorEvent::SocksPort(p)) => {
                port.get_or_insert(p);
            }
            Ok(TorEvent::Progress(pct, summary)) => {
                last_pct = pct;
                last_summary = summary;
                progress(pct, &last_summary);
            }
            Ok(TorEvent::Problem(p)) => {
                // A bridge transport that exits will not come back on its own.
                if p.starts_with("Managed proxy") && p.contains("terminated") {
                    return fail(format!("A Tor bridge transport stopped: {p}"));
                }
                last_problem = Some(p);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // Pipe closed: the process is exiting; try_wait reports why.
                thread::sleep(Duration::from_millis(100));
            }
        }
        if last_pct >= 100 {
            if let Some(socks_port) = port {
                ready.store(true, Ordering::SeqCst);
                return Ok(ManagedTor {
                    child: shared,
                    socks_port,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_lines_are_checked_and_normalised() {
        let ok = validate_bridge_line(
            "Bridge obfs4  192.0.2.225:22 10A6CD36A537FCE513A322361547444B393989F0 cert=abc+/= iat-mode=0 ",
        )
        .unwrap();
        assert_eq!(
            ok,
            "obfs4 192.0.2.225:22 10A6CD36A537FCE513A322361547444B393989F0 cert=abc+/= iat-mode=0"
        );
        assert!(validate_bridge_line("192.0.2.1:443 FINGERPRINT").is_ok());
        assert!(
            validate_bridge_line("webtunnel [2001:db8::1]:443 FP url=https://x.example/p").is_ok()
        );
        // A newline would let a URI add its own torrc directives.
        assert!(validate_bridge_line("obfs4 192.0.2.4:5 FP\nControlPort 0.0.0.0:9051").is_err());
        assert!(validate_bridge_line("obfs4 192.0.2.4:5 FP # comment").is_err());
        assert!(validate_bridge_line("obfs4 no-port FP").is_err());
        assert!(validate_bridge_line("obfs4 192.0.2.4:0 FP").is_err());
        assert!(validate_bridge_line("").is_err());
    }

    #[test]
    fn builtin_bridges_are_valid_lines() {
        for name in ["snowflake", "obfs4"] {
            let lines = builtin_bridges(name).unwrap();
            assert!(!lines.is_empty());
            for line in &lines {
                assert_eq!(validate_bridge_line(line).as_deref(), Ok(line.as_str()));
                assert_eq!(
                    PluggableTransport::of_bridge_line(line).map(PluggableTransport::name),
                    Some(if name == "obfs4" {
                        "obfs4"
                    } else {
                        "snowflake"
                    })
                );
            }
        }
        assert!(builtin_bridges("meek-azure").is_none());
    }

    #[test]
    fn torrc_has_owner_pid_and_bridges() {
        let text = torrc_text(
            Path::new("/tmp/data dir"),
            4242,
            &["snowflake 192.0.2.3:80 FP url=https://x.example/".to_string()],
            &[(
                PluggableTransport::Snowflake,
                PathBuf::from("/usr/bin/snowflake-client"),
            )],
        )
        .unwrap();
        assert!(text.contains("DataDirectory \"/tmp/data dir\"\n"));
        assert!(text.contains("SocksPort 127.0.0.1:auto IsolateSOCKSAuth\n"));
        assert!(text.contains("__OwningControllerProcess 4242\n"));
        assert!(text.contains("UseBridges 1\n"));
        assert!(text.contains("ClientTransportPlugin snowflake exec /usr/bin/snowflake-client\n"));
        assert!(torrc_text(
            Path::new("/d"),
            1,
            &["snowflake 192.0.2.3:80 FP".to_string()],
            &[(
                PluggableTransport::Snowflake,
                PathBuf::from("/opt/my tools/snowflake-client")
            )],
        )
        .is_err());
        assert!(text.contains("Bridge snowflake 192.0.2.3:80 FP url=https://x.example/\n"));
        let plain = torrc_text(Path::new("/d"), 1, &[], &[]).unwrap();
        assert!(!plain.contains("UseBridges"));
    }

    #[test]
    fn log_lines_give_port_progress_and_problems() {
        match parse_log_line(
            "Nov 25 04:30:30.371 [notice] Opened Socks listener connection (ready) on 127.0.0.1:41234",
        ) {
            Some(TorEvent::SocksPort(41234)) => {}
            _ => panic!("socks port not parsed"),
        }
        match parse_log_line("Nov 25 04:30:38.000 [notice] Bootstrapped 100% (done): Done") {
            Some(TorEvent::Progress(100, s)) => assert_eq!(s, "Done"),
            _ => panic!("progress not parsed"),
        }
        match parse_log_line("Nov 25 04:30:38.000 [warn] Problem bootstrapping. Stuck at 10%") {
            Some(TorEvent::Problem(p)) => assert!(p.starts_with("Problem bootstrapping")),
            _ => panic!("warning not parsed"),
        }
        assert!(parse_log_line("Nov 25 [notice] Tor 0.4.9 running on Linux").is_none());
    }

    #[test]
    fn log_lines_are_anchored_to_tors_own_message() {
        // Transport chatter and spoofed text carry the phrases inside another message.
        for line in [
            r#"Dec 05 15:21:00.000 [notice] Managed proxy "x": Opened Socks listener connection (ready) on 127.0.0.1:1"#,
            r#"Dec 05 15:21:00.000 [notice] Managed proxy "x": Bootstrapped 100% (done): Done"#,
            "Dec 05 15:21:00.000 [notice] Heard: Bootstrapped 100% (done): Done",
            "Opened Socks listener connection (ready) on 127.0.0.1:1",
            "Bootstrapped 100% (done): Done",
            "Dec 05 15:21:00.000 [info] Opened Socks listener connection (ready) on 127.0.0.1:1",
            "Dec 05 15:21:00.000 [notice] x [notice] Bootstrapped 100% (done): Done",
        ] {
            assert!(parse_log_line(line).is_none(), "{line}");
        }
        assert!(matches!(
            parse_log_line("Dec 05 15:21:00.000 [notice] Opened Socks listener connection (ready) on 127.0.0.1:41235"),
            Some(TorEvent::SocksPort(41235))
        ));
        assert!(matches!(
            parse_log_line("Dec 05 15:21:00.000 [notice] Bootstrapped 100% (done): Done"),
            Some(TorEvent::Progress(100, _))
        ));
        assert!(matches!(
            parse_log_line(r#"Dec 05 15:21:00.000 [warn] Managed proxy "x" terminated"#),
            Some(TorEvent::Problem(_))
        ));
    }

    /// Live, run by hand: a second start while the first Tor is still
    /// bootstrapping replaces it (first returns "replaced", second runs);
    /// exactly one Tor process is left, then none.
    #[test]
    #[ignore = "needs tor and the network"]
    fn live_overlapping_starts_leave_one_tor() {
        if std::env::var_os("MESSENGER_TOR_OVERLAP_TEST").is_none() {
            return;
        }
        let first = thread::spawn(|| start(&[], &|_, _| {}, None).map(|t| t.socks_port));
        // Let the first spawn and start bootstrapping, then start again.
        thread::sleep(Duration::from_millis(400));
        let second = start(&[], &|_, _| {}, None).expect("second start");
        let first = first.join().unwrap();
        assert_eq!(
            first.as_ref().err().map(String::as_str),
            Some(STOPPED_FOR_NEWER)
        );
        let running = |child: &SharedChild| child.lock().unwrap().is_some();
        assert!(running(&second.child));
        // A finished Tor is not aborted by a later proxy choice.
        abort_bootstrapping();
        assert!(running(&second.child));
        // One still bootstrapping is (it replaced the second when it spawned).
        let third = thread::spawn(|| start(&[], &|_, _| {}, None).map(|t| t.socks_port));
        thread::sleep(Duration::from_millis(400));
        abort_bootstrapping();
        assert_eq!(
            third.join().unwrap().err().as_deref(),
            Some(STOPPED_FOR_NEWER)
        );
        assert!(!running(&second.child));
    }

    /// Run by hand (spawns tor, no network): a choice made at the worst
    /// moment, after the start is registered but before its process is
    /// installed, or before it is registered at all, still stops it at once.
    #[test]
    #[ignore = "spawns tor"]
    fn cancel_around_spawn_stops_promptly() {
        if std::env::var_os("MESSENGER_TOR_CANCEL_TEST").is_none() {
            return;
        }
        *BEFORE_SPAWN.lock().unwrap() = Some(abort_bootstrapping as fn());
        let t0 = Instant::now();
        let paused = start(&[], &|_, _| {}, None);
        *BEFORE_SPAWN.lock().unwrap() = None;
        assert_eq!(paused.err().as_deref(), Some(STOPPED_FOR_NEWER));
        assert!(t0.elapsed() < Duration::from_secs(5));

        let asked = epoch();
        abort_bootstrapping();
        let t1 = Instant::now();
        let late = start(&[], &|_, _| {}, Some(asked));
        assert_eq!(late.err().as_deref(), Some(STOPPED_FOR_NEWER));
        assert!(t1.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn tor_is_found_in_sbin() {
        // `tor` lives in /usr/sbin on Ubuntu; a bin-only search missed it.
        if Path::new("/usr/sbin/tor").is_file() {
            assert_eq!(find_tor_binary(), Some(PathBuf::from("/usr/sbin/tor")));
        }
    }
}

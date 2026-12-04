//! Installs Ubuntu packages through PackageKit, the installer behind GNOME
//! Software, over the system D-Bus. Used by Tor's Install button.
//!
//! Two transactions: `Resolve` (which of the names are not installed yet, as
//! package ids for this architecture) and `InstallPackages` (only trusted
//! packages). PackageKit asks polkit, so GNOME shows its password prompt; a
//! refusal arrives as an error code. `simulate` asks PackageKit what it would
//! install without installing anything (no password needed), for tests.

use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

const BUS_NAME: &str = "org.freedesktop.PackageKit";
const MANAGER_PATH: &str = "/org/freedesktop/PackageKit";
const MANAGER_IFACE: &str = "org.freedesktop.PackageKit";
const TX_IFACE: &str = "org.freedesktop.PackageKit.Transaction";

// PkFilterEnum / PkTransactionFlagEnum / PkInfoEnum / PkExitEnum values from
// PackageKit's pk-enum.h; a bitfield value is `1 << enum`.
const FILTER_INSTALLED: u64 = 1 << 2;
const FILTER_NOT_INSTALLED: u64 = 1 << 3;
const FILTER_NEWEST: u64 = 1 << 16;
const FILTER_ARCH: u64 = 1 << 18;
const FLAG_ONLY_TRUSTED: u64 = 1 << 1;
const FLAG_SIMULATE: u64 = 1 << 2;
const INFO_INSTALLED: u32 = 1;
const EXIT_SUCCESS: u32 = 1;
const EXIT_CANCELLED: u32 = 3;
/// PackageKit reports 101 when it cannot tell the percentage.
const PERCENT_UNKNOWN: u32 = 101;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Every package was installed already.
    AlreadyInstalled,
    /// These package ids were installed.
    Installed(Vec<String>),
    /// Simulation: these package ids would be installed or changed.
    WouldInstall(Vec<String>),
}

/// One install at a time; [`Installer::cancel`] stops the running step.
#[derive(Clone, Default)]
pub(crate) struct Installer {
    current: Rc<RefCell<Option<(gio::DBusConnection, String)>>>,
    cancelled: Rc<Cell<bool>>,
}

/// The package name in a PackageKit id (`name;version;arch;data`).
pub(crate) fn package_name(package_id: &str) -> &str {
    package_id.split(';').next().unwrap_or(package_id)
}

/// One id per requested name, in request order, from what `Resolve` found;
/// names already installed are left out.
pub(crate) fn pick_ids(names: &[&str], found: &[(u32, String)]) -> Vec<String> {
    names
        .iter()
        .filter_map(|name| {
            found
                .iter()
                .find(|(info, id)| *info != INFO_INSTALLED && package_name(id) == *name)
                .map(|(_, id)| id.clone())
        })
        .collect()
}

/// Names that appear in neither the "to install" ids nor the installed list:
/// the package does not exist (for this architecture) in the enabled sources.
pub(crate) fn unresolved_names<'a>(
    names: &[&'a str],
    ids: &[String],
    installed: &[(u32, String)],
) -> Vec<&'a str> {
    names
        .iter()
        .copied()
        .filter(|name| {
            !ids.iter().any(|id| package_name(id) == *name)
                && !installed.iter().any(|(_, id)| package_name(id) == *name)
        })
        .collect()
}

struct TxResult {
    packages: Vec<(u32, String)>,
}

impl Installer {
    pub(crate) fn cancel(&self) {
        self.cancelled.set(true);
        if let Some((conn, path)) = self.current.borrow().clone() {
            conn.call(
                Some(BUS_NAME),
                &path,
                TX_IFACE,
                "Cancel",
                None,
                None,
                gio::DBusCallFlags::NONE,
                5000,
                gio::Cancellable::NONE,
                |_| {},
            );
        }
    }

    /// Installs the packages in `names` that are missing. `progress` gets the
    /// percentage of the install step (`None` while PackageKit cannot tell).
    pub(crate) async fn install(
        &self,
        names: &[&str],
        simulate: bool,
        progress: impl Fn(Option<u32>) + 'static,
    ) -> Result<Outcome, String> {
        self.cancelled.set(false);
        let conn = gio::bus_get_future(gio::BusType::System)
            .await
            .map_err(|e| format!("The system bus isn't available: {e}"))?;

        let names_owned: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
        let resolve_args = (
            FILTER_NOT_INSTALLED | FILTER_ARCH | FILTER_NEWEST,
            names_owned,
        )
            .to_variant();
        let resolved = self
            .run(&conn, "Resolve", &resolve_args, false, &|_| {})
            .await?;
        let ids = pick_ids(names, &resolved.packages);
        // A name missing from the "not installed" answer is either installed
        // already or unknown to PackageKit. Ask for the installed packages to
        // tell the two apart instead of reporting success for a typo or a
        // source that is not enabled.
        let missing: Vec<&str> = names
            .iter()
            .copied()
            .filter(|n| !ids.iter().any(|id| package_name(id) == *n))
            .collect();
        if !missing.is_empty() {
            let installed_args = (
                FILTER_INSTALLED | FILTER_ARCH,
                missing.iter().map(|n| (*n).to_string()).collect::<Vec<_>>(),
            )
                .to_variant();
            let installed = self
                .run(&conn, "Resolve", &installed_args, false, &|_| {})
                .await?;
            let unknown = unresolved_names(&missing, &ids, &installed.packages);
            if !unknown.is_empty() {
                return Err(gettextrs::gettext("Package not found in the enabled software sources: ")
                    + &unknown.join(", "));
            }
        }
        if ids.is_empty() {
            return Ok(Outcome::AlreadyInstalled);
        }
        if self.cancelled.get() {
            return Err(gettextrs::gettext("Install cancelled"));
        }
        let flags = if simulate {
            FLAG_SIMULATE
        } else {
            FLAG_ONLY_TRUSTED
        };
        let install_args = (flags, ids.clone()).to_variant();
        let installed = self
            .run(&conn, "InstallPackages", &install_args, true, &progress)
            .await?;
        if simulate {
            let mut would: Vec<String> = installed.packages.into_iter().map(|(_, id)| id).collect();
            would.dedup();
            Ok(Outcome::WouldInstall(would))
        } else {
            Ok(Outcome::Installed(ids))
        }
    }

    /// Runs one method in a new transaction and waits for `Finished`.
    async fn run(
        &self,
        conn: &gio::DBusConnection,
        method: &str,
        args: &glib::Variant,
        interactive: bool,
        progress: &dyn Fn(Option<u32>),
    ) -> Result<TxResult, String> {
        let reply = conn
            .call_future(
                Some(BUS_NAME),
                MANAGER_PATH,
                MANAGER_IFACE,
                "CreateTransaction",
                None,
                Some(glib::VariantTy::new("(o)").expect("static type")),
                gio::DBusCallFlags::NONE,
                10_000,
            )
            .await
            .map_err(|e| format!("PackageKit isn't available: {e}"))?;
        let path = reply
            .child_value(0)
            .str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| "PackageKit returned no transaction".to_string())?;

        enum Signal {
            Package(u32, String),
            Error(String),
            Percent(u32),
            Finished(u32),
        }
        let (tx, rx) = async_channel::unbounded::<Signal>();
        let tx_signals = tx.clone();
        let sub = conn.signal_subscribe(
            Some(BUS_NAME),
            Some(TX_IFACE),
            None,
            Some(&path),
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, member, params| {
                let signal = match member {
                    "Package" => params
                        .get::<(u32, String, String)>()
                        .map(|(info, id, _)| Signal::Package(info, id)),
                    "ErrorCode" => params
                        .get::<(u32, String)>()
                        .map(|(_, details)| Signal::Error(details)),
                    "Finished" => params
                        .get::<(u32, u32)>()
                        .map(|(exit, _)| Signal::Finished(exit)),
                    _ => None,
                };
                if let Some(signal) = signal {
                    let _ = tx_signals.try_send(signal);
                }
            },
        );
        let tx_props = tx.clone();
        // Only the signal closures keep senders: once they are unsubscribed the
        // receiver ends instead of waiting forever.
        drop(tx);
        let props_sub = conn.signal_subscribe(
            Some(BUS_NAME),
            Some("org.freedesktop.DBus.Properties"),
            Some("PropertiesChanged"),
            Some(&path),
            Some(TX_IFACE),
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, params| {
                let changed = glib::VariantDict::new(Some(&params.child_value(1)));
                if let Some(percent) = changed
                    .lookup_value("Percentage", Some(glib::VariantTy::UINT32))
                    .and_then(|v| v.get::<u32>())
                {
                    let _ = tx_props.try_send(Signal::Percent(percent));
                }
            },
        );
        let unsubscribe = || {
            conn.signal_unsubscribe(sub);
            conn.signal_unsubscribe(props_sub);
        };
        *self.current.borrow_mut() = Some((conn.clone(), path.clone()));
        if self.cancelled.get() {
            unsubscribe();
            self.current.borrow_mut().take();
            return Err(gettextrs::gettext("Install cancelled"));
        }

        if interactive {
            let hints = (vec![
                "interactive=true".to_string(),
                "background=false".to_string(),
            ],)
                .to_variant();
            let _ = conn
                .call_future(
                    Some(BUS_NAME),
                    &path,
                    TX_IFACE,
                    "SetHints",
                    Some(&hints),
                    None,
                    gio::DBusCallFlags::NONE,
                    10_000,
                )
                .await;
        }
        let flags = if interactive {
            gio::DBusCallFlags::ALLOW_INTERACTIVE_AUTHORIZATION
        } else {
            gio::DBusCallFlags::NONE
        };
        // The call returns only after the user answered the authentication
        // prompt, so an interactive call must not time out.
        let call_timeout = if interactive { i32::MAX } else { 60_000 };
        if let Err(e) = conn
            .call_future(
                Some(BUS_NAME),
                &path,
                TX_IFACE,
                method,
                Some(args),
                None,
                flags,
                call_timeout,
            )
            .await
        {
            unsubscribe();
            self.current.borrow_mut().take();
            return Err(format!("PackageKit refused: {e}"));
        }

        let mut packages = Vec::new();
        let mut error: Option<String> = None;
        // Overall deadline for the transaction after the call was accepted.
        let deadline_secs: u32 = if interactive { 3600 } else { 120 };
        let deadline = glib::timeout_future_seconds(deadline_secs);
        let mut deadline = std::pin::pin!(deadline);
        let exit = loop {
            let next = rx.recv();
            let mut next = std::pin::pin!(next);
            match futures::future::select(next.as_mut(), deadline.as_mut()).await {
                futures::future::Either::Left((Ok(Signal::Package(info, id)), _)) => packages.push((info, id)),
                futures::future::Either::Left((Ok(Signal::Error(details)), _)) => error = Some(details),
                futures::future::Either::Left((Ok(Signal::Percent(p)), _)) => {
                    progress((p != PERCENT_UNKNOWN).then_some(p.min(100)))
                }
                futures::future::Either::Left((Ok(Signal::Finished(exit)), _)) => break exit,
                futures::future::Either::Left((Err(_), _)) => {
                    error.get_or_insert_with(|| gettextrs::gettext("PackageKit stopped responding"));
                    break 0;
                }
                futures::future::Either::Right(_) => {
                    error.get_or_insert_with(|| gettextrs::gettext("PackageKit took too long"));
                    break 0;
                }
            }
        };
        unsubscribe();
        self.current.borrow_mut().take();
        match exit {
            EXIT_SUCCESS => Ok(TxResult { packages }),
            EXIT_CANCELLED => Err(gettextrs::gettext("Install cancelled")),
            _ => Err(error.unwrap_or_else(|| format!("PackageKit could not finish ({method})"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_ids_are_picked_per_name_skipping_installed_ones() {
        let tor_ver = ["0", "4", "9", "11"].join(".");
        let found = vec![
            (2, "snowflake-client;2.10.1-1;amd64;ubuntu".to_string()),
            (1, format!("tor;{tor_ver};amd64;installed")),
            (2, "obfs4proxy;0.0.14-2;amd64;ubuntu".to_string()),
        ];
        assert_eq!(
            pick_ids(&["tor", "obfs4proxy", "snowflake-client"], &found),
            vec![
                "obfs4proxy;0.0.14-2;amd64;ubuntu".to_string(),
                "snowflake-client;2.10.1-1;amd64;ubuntu".to_string(),
            ]
        );
        assert!(pick_ids(&["tor"], &found).is_empty());
        assert_eq!(package_name("tor;1;amd64;x"), "tor");
    }

    #[test]
    fn unknown_names_are_not_reported_as_installed() {
        let installed = vec![(1, "tor;1;amd64;installed".to_string())];
        let ids = vec!["obfs4proxy;1;amd64;ubuntu".to_string()];
        assert!(unresolved_names(&["tor", "obfs4proxy"], &ids, &installed).is_empty());
        assert_eq!(
            unresolved_names(&["tor", "snowflake-clinet"], &ids, &installed),
            vec!["snowflake-clinet"]
        );
    }

    /// Live: asks the system's PackageKit what installing `sl` (a small
    /// package usually not installed) would do, and that `tor` is installed.
    /// Nothing is installed. Run with `cargo test -- --ignored packagekit`.
    #[test]
    #[ignore]
    fn packagekit_live_resolve_and_simulate() {
        let ctx = glib::MainContext::new();
        ctx.block_on(async {
            let installer = Installer::default();
            let already = installer.install(&["tor"], true, |_| {}).await;
            assert_eq!(
                already,
                Ok(Outcome::AlreadyInstalled),
                "tor should be installed"
            );
            let percents = Rc::new(RefCell::new(Vec::new()));
            let seen = percents.clone();
            let would = installer
                .install(&["sl"], true, move |p| seen.borrow_mut().push(p))
                .await
                .expect("simulate sl");
            match would {
                Outcome::WouldInstall(ids) => {
                    assert!(ids.iter().any(|id| package_name(id) == "sl"), "{ids:?}");
                    eprintln!(
                        "would install: {ids:?}; progress reports: {}",
                        percents.borrow().len()
                    );
                }
                other => panic!("unexpected {other:?}"),
            }
        });
    }
}

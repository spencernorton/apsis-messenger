//! The desktop portal (`xdg-desktop-portal`): asks the user on the app's behalf for things that an
//! app cannot, or in its Flatpak must not, simply take: the screen (see `calls::screencast`), the
//! camera and a login item.

use std::os::fd::FromRawFd;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gtk::gio;
use gtk::glib;
use gtk::glib::prelude::*;
use gtk::prelude::UnixFDListExtManual;

use crate::calls::engine::v4l2_cameras;

pub(crate) const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
pub(crate) const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
const CAMERA_IFACE: &str = "org.freedesktop.portal.Camera";
const BACKGROUND_IFACE: &str = "org.freedesktop.portal.Background";

/// How long the user may take to answer what the desktop asks.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(180);

/// What [`request`] fails with when the user said no.
pub(crate) const CANCELLED: &str = "cancelled";

/// Whether the app runs from its Flatpak.
pub(crate) fn in_flatpak() -> bool {
    Path::new("/.flatpak-info").exists()
}

/// Settles whether the app may use the camera, before it opens one. Only for the Flatpak does the
/// desktop ask, and it remembers the answer: after a "no" this fails without asking again.
pub(crate) async fn ask_for_camera() -> Result<(), String> {
    // A Flatpak that was given all devices finds the cameras in `/dev` like any other program.
    if !in_flatpak() || !v4l2_cameras().is_empty() {
        return Ok(());
    }
    let connection = session_bus().await?;
    let present = connection
        .call_future(
            Some(PORTAL_NAME),
            PORTAL_PATH,
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&(CAMERA_IFACE, "IsCameraPresent").to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            3000,
        )
        .await
        .map_err(|_| "this desktop does not share cameras with Flatpak apps".to_string())?;
    if present.child_value(0).as_variant().and_then(|value| value.get()) == Some(false) {
        return Err("no camera was found".to_string());
    }
    let answer = request(&connection, CAMERA_IFACE, "AccessCamera", Vec::new(), Vec::new()).await;
    answer.map(|_| ()).map_err(|error| {
        log::info!("camera: not allowed by the desktop: {error}");
        "it is not allowed: see Settings › Privacy & Security › Cameras".to_string()
    })
}

/// A PipeWire connection that shows the cameras and nothing else. It never asks: it fails while
/// the user has not allowed the camera. Blocking.
pub(crate) fn open_camera() -> Result<OwnedFd, String> {
    let connection = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .map_err(|e| format!("no session bus: {}", e.message()))?;
    let (reply, fds) = connection
        .call_with_unix_fd_list_sync(
            Some(PORTAL_NAME),
            PORTAL_PATH,
            CAMERA_IFACE,
            "OpenPipeWireRemote",
            Some(&glib::Variant::tuple_from_iter([options(&[])])),
            None,
            gio::DBusCallFlags::NONE,
            3000,
            gio::UnixFDList::NONE,
            gio::Cancellable::NONE,
        )
        .map_err(|e| e.message().to_string())?;
    take_fd(&reply, fds)
}

/// Has the desktop start the app hidden at login, or no longer. In the Flatpak only the desktop
/// can write that login item.
pub(crate) async fn set_autostart(enabled: bool) -> Result<(), String> {
    let connection = session_bus().await?;
    let answer = request(
        &connection,
        BACKGROUND_IFACE,
        "RequestBackground",
        vec!["".to_variant()],
        vec![
            ("autostart", enabled.to_variant()),
            ("commandline", ["apsis-messenger", "--background"].to_variant()),
        ],
    )
    .await;
    match answer {
        Ok(results) => {
            let done = glib::VariantDict::new(Some(&results)).lookup::<bool>("autostart");
            match done.ok().flatten() == Some(enabled) {
                true => Ok(()),
                false => Err("the desktop did not change the login item".to_string()),
            }
        }
        // The user keeps the app from running in the background. The desktop has then removed the
        // login item, too.
        Err(error) if error == CANCELLED && !enabled => Ok(()),
        Err(error) => Err(error),
    }
}

pub(crate) async fn session_bus() -> Result<gio::DBusConnection, String> {
    gio::bus_get_future(gio::BusType::Session)
        .await
        .map_err(|e| format!("no session bus: {}", e.message()))
}

static REQUEST_COUNTER: AtomicU32 = AtomicU32::new(0);

pub(crate) fn next_token() -> String {
    format!("apsis{}_{}", std::process::id(), REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// The object path the portal answers a request on, which is known before the
/// call is made: `/org/freedesktop/portal/desktop/request/<sender>/<token>`
/// with the sender's unique name minus its colon and with `_` for each dot.
fn request_path(unique_name: &str, token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("{PORTAL_PATH}/request/{sender}/{token}")
}

pub(crate) fn options(entries: &[(&str, glib::Variant)]) -> glib::Variant {
    let dict = glib::VariantDict::new(None);
    for (key, value) in entries {
        dict.insert_value(key, value);
    }
    dict.end()
}

/// Calls a portal method that answers on a request object and returns its
/// results once the user (or the portal) has responded; [`CANCELLED`] after a "no".
pub(crate) async fn request(
    connection: &gio::DBusConnection,
    interface: &str,
    method: &str,
    leading: Vec<glib::Variant>,
    mut extra: Vec<(&str, glib::Variant)>,
) -> Result<glib::Variant, String> {
    let token = next_token();
    let unique = connection
        .unique_name()
        .ok_or_else(|| "no D-Bus connection name".to_string())?;
    let path = request_path(&unique, &token);

    let (tx, rx) = async_channel::bounded::<(u32, glib::Variant)>(1);
    let subscription = connection.signal_subscribe(
        Some(PORTAL_NAME),
        Some(REQUEST_IFACE),
        Some("Response"),
        Some(&path),
        None,
        gio::DBusSignalFlags::NONE,
        move |_connection, _sender, _path, _iface, _signal, parameters| {
            if let Some((code, results)) = parse_response(parameters) {
                let _ = tx.try_send((code, results));
            }
        },
    );

    extra.push(("handle_token", token.to_variant()));
    let mut arguments = leading;
    arguments.push(options(&extra));
    let call = connection
        .call_future(
            Some(PORTAL_NAME),
            PORTAL_PATH,
            interface,
            method,
            Some(&glib::Variant::tuple_from_iter(arguments)),
            None,
            gio::DBusCallFlags::NONE,
            -1,
        )
        .await;
    if let Err(error) = call {
        connection.signal_unsubscribe(subscription);
        return Err(error.message().to_string());
    }
    let answer = glib::future_with_timeout(ANSWER_TIMEOUT, rx.recv()).await;
    connection.signal_unsubscribe(subscription);
    match answer {
        Ok(Ok((0, results))) => Ok(results),
        Ok(Ok((1, _))) => Err(CANCELLED.to_string()),
        Ok(Ok(_)) => Err("the desktop refused".to_string()),
        Ok(Err(_)) => Err("the desktop portal did not answer".to_string()),
        Err(_) => Err("timed out waiting for an answer".to_string()),
    }
}

/// Splits a `Request.Response` signal's parameters, whose signature is
/// `(ua{sv})`: the response code and the results dictionary. The dictionary is
/// a plain `a{sv}`, not a boxed variant, so it is taken as the second child.
fn parse_response(parameters: &glib::Variant) -> Option<(u32, glib::Variant)> {
    if !parameters.is_container() || parameters.n_children() != 2 {
        return None;
    }
    let code = parameters.child_value(0).get::<u32>()?;
    let results = parameters.child_value(1);
    if !results.type_().is_subtype_of(glib::VariantTy::VARDICT) {
        return None;
    }
    Some((code, results))
}

/// The file descriptor in a portal's answer, which the caller owns from here on.
pub(crate) fn take_fd(
    reply: &glib::Variant,
    fds: Option<gio::UnixFDList>,
) -> Result<OwnedFd, String> {
    let index = reply
        .child_value(0)
        .get::<glib::variant::Handle>()
        .map(|handle| handle.0)
        .ok_or_else(|| "the portal returned no PipeWire connection".to_string())?;
    let fds = fds.ok_or_else(|| "the portal returned no file descriptors".to_string())?;
    let raw = fds
        .get(index)
        .map_err(|e| e.message().to_string())?;
    // SAFETY: `UnixFDList::get` hands over a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_paths_follow_the_portal_convention() {
        assert_eq!(
            request_path(":1.42", "tok"),
            "/org/freedesktop/portal/desktop/request/1_42/tok"
        );
    }

    #[test]
    fn a_response_signal_is_decoded_as_code_and_dictionary() {
        let results = options(&[("session_handle", "/x/y".to_variant())]);
        let parameters = glib::Variant::tuple_from_iter([0u32.to_variant(), results]);
        assert_eq!(parameters.type_().as_str(), "(ua{sv})");
        // The old decoding expected a boxed second field and rejected this.
        assert!(parameters.get::<(u32, glib::Variant)>().is_none());
        let (code, dict) = parse_response(&parameters).expect("decodes");
        assert_eq!(code, 0);
        assert_eq!(
            glib::VariantDict::new(Some(&dict)).lookup::<String>("session_handle").unwrap(),
            Some("/x/y".to_string())
        );
        let cancelled = glib::Variant::tuple_from_iter([1u32.to_variant(), options(&[])]);
        assert_eq!(parse_response(&cancelled).map(|(code, _)| code), Some(1));
        assert!(parse_response(&"nope".to_variant()).is_none());
    }

    #[test]
    fn tokens_are_unique() {
        assert_ne!(next_token(), next_token());
    }
}

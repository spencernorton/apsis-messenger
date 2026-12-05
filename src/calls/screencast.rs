//! Screen capture on Wayland through `xdg-desktop-portal`'s ScreenCast
//! interface. A Wayland client cannot read the screen itself (an X11 grab
//! returns black), so the compositor's portal asks the user what to share and
//! hands back a PipeWire connection and a stream to read it from.
//!
//! The sequence is the portal's: `CreateSession`, `SelectSources`, `Start`,
//! `OpenPipeWireRemote`. The first three answer through a `Response` signal on
//! a request object, the last returns a file descriptor.

use std::os::fd::FromRawFd;
use std::os::fd::OwnedFd;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gtk::gio;
use gtk::glib;
use gtk::glib::prelude::*;
use gtk::prelude::UnixFDListExtManual;

const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SCREENCAST_IFACE: &str = "org.freedesktop.portal.ScreenCast";
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
const SESSION_IFACE: &str = "org.freedesktop.portal.Session";

/// How long the user may take at the portal's "what to share" picker.
const PICKER_TIMEOUT: Duration = Duration::from_secs(180);

/// Whether this session shows its windows through Wayland.
pub(crate) fn is_wayland_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty())
}

/// A running portal screen capture: the PipeWire connection and the stream to
/// read. Dropping it ends the portal session (the capture indicator goes away).
pub(crate) struct ScreenCastSession {
    connection: gio::DBusConnection,
    session_handle: String,
    fd: OwnedFd,
    node_id: u32,
}

impl ScreenCastSession {
    /// The file descriptor of the PipeWire connection (still owned here).
    pub(crate) fn raw_fd(&self) -> i32 {
        use std::os::fd::AsRawFd;
        self.fd.as_raw_fd()
    }

    pub(crate) fn node_id(&self) -> u32 {
        self.node_id
    }
}

impl Drop for ScreenCastSession {
    fn drop(&mut self) {
        self.connection.call(
            Some(PORTAL_NAME),
            &self.session_handle,
            SESSION_IFACE,
            "Close",
            None,
            None,
            gio::DBusCallFlags::NONE,
            -1,
            gio::Cancellable::NONE,
            |_| {},
        );
    }
}

static REQUEST_COUNTER: AtomicU32 = AtomicU32::new(0);

fn next_token() -> String {
    format!("apsis{}_{}", std::process::id(), REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// The object path the portal answers a request on, which is known before the
/// call is made: `/org/freedesktop/portal/desktop/request/<sender>/<token>`
/// with the sender's unique name minus its colon and with `_` for each dot.
fn request_path(unique_name: &str, token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("{PORTAL_PATH}/request/{sender}/{token}")
}

fn options(entries: &[(&str, glib::Variant)]) -> glib::Variant {
    let dict = glib::VariantDict::new(None);
    for (key, value) in entries {
        dict.insert_value(key, value);
    }
    dict.end()
}

/// Calls a portal method that answers on a request object and returns its
/// results once the user (or the portal) has responded.
async fn request(
    connection: &gio::DBusConnection,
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
            SCREENCAST_IFACE,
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
    let answer = glib::future_with_timeout(PICKER_TIMEOUT, rx.recv()).await;
    connection.signal_unsubscribe(subscription);
    match answer {
        Ok(Ok((0, results))) => Ok(results),
        Ok(Ok((1, _))) => Err("cancelled".to_string()),
        Ok(Ok(_)) => Err("the desktop refused screen sharing".to_string()),
        Ok(Err(_)) => Err("the desktop portal did not answer".to_string()),
        Err(_) => Err("timed out waiting for the screen choice".to_string()),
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

/// The node id of the first stream in a `Start` response.
fn first_stream_node(results: &glib::Variant) -> Option<u32> {
    let dict = glib::VariantDict::new(Some(results));
    let streams = dict
        .lookup_value("streams", None)?;
    let first = streams.iter().next()?;
    first.child_value(0).get::<u32>()
}

/// Asks the portal for a screen to share (the desktop shows its own picker)
/// and opens the PipeWire connection for it.
pub(crate) async fn start() -> Result<ScreenCastSession, String> {
    let connection = gio::bus_get_future(gio::BusType::Session)
        .await
        .map_err(|e| format!("no session bus: {}", e.message()))?;

    let created = request(
        &connection,
        "CreateSession",
        Vec::new(),
        vec![("session_handle_token", next_token().to_variant())],
    )
    .await?;
    let session_handle = glib::VariantDict::new(Some(&created))
        .lookup::<String>("session_handle")
        .ok()
        .flatten()
        .ok_or_else(|| "the portal returned no session".to_string())?;
    let session_path = glib::variant::ObjectPath::try_from(session_handle.clone())
        .map_err(|_| "the portal returned an invalid session".to_string())?;

    // From here on the session is closed again if anything fails.
    let mut guard = PendingSession {
        connection: connection.clone(),
        session_handle: session_handle.clone(),
        armed: true,
    };

    request(
        &connection,
        "SelectSources",
        vec![session_path.to_variant()],
        vec![
            // Monitors and windows.
            ("types", 3u32.to_variant()),
            ("multiple", false.to_variant()),
            // The pointer is drawn into the picture.
            ("cursor_mode", 2u32.to_variant()),
        ],
    )
    .await?;
    let started = request(
        &connection,
        "Start",
        vec![session_path.to_variant(), "".to_variant()],
        Vec::new(),
    )
    .await?;
    let node_id = first_stream_node(&started)
        .ok_or_else(|| "the portal shared no screen".to_string())?;

    let (reply, fds) = connection
        .call_with_unix_fd_list_future(
            Some(PORTAL_NAME),
            PORTAL_PATH,
            SCREENCAST_IFACE,
            "OpenPipeWireRemote",
            Some(&glib::Variant::tuple_from_iter([
                session_path.to_variant(),
                options(&[]),
            ])),
            None,
            gio::DBusCallFlags::NONE,
            -1,
            gio::UnixFDList::NONE,
        )
        .await
        .map_err(|e| e.message().to_string())?;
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
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };

    // The session now belongs to the returned `ScreenCastSession`, which closes it.
    guard.armed = false;
    Ok(ScreenCastSession { connection, session_handle, fd, node_id })
}

/// Closes a half-made portal session when `start` fails after creating it.
struct PendingSession {
    connection: gio::DBusConnection,
    session_handle: String,
    /// Cleared once the session has been handed on.
    armed: bool,
}

impl Drop for PendingSession {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.connection.call(
            Some(PORTAL_NAME),
            &self.session_handle,
            SESSION_IFACE,
            "Close",
            None,
            None,
            gio::DBusCallFlags::NONE,
            -1,
            gio::Cancellable::NONE,
            |_| {},
        );
    }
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
    fn the_first_stream_node_is_read_from_a_start_response() {
        let streams = vec![(57u32, std::collections::HashMap::<String, glib::Variant>::new())]
            .to_variant();
        let results = options(&[("streams", streams)]);
        assert_eq!(first_stream_node(&results), Some(57));
        assert_eq!(first_stream_node(&options(&[])), None);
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

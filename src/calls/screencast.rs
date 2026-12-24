//! Screen capture on Wayland through `xdg-desktop-portal`'s ScreenCast
//! interface. A Wayland client cannot read the screen itself (an X11 grab
//! returns black), so the compositor's portal asks the user what to share and
//! hands back a PipeWire connection and a stream to read it from.
//!
//! The sequence is the portal's: `CreateSession`, `SelectSources`, `Start`,
//! `OpenPipeWireRemote`. The first three answer through a `Response` signal on
//! a request object, the last returns a file descriptor.

use std::os::fd::OwnedFd;

use gtk::gio;
use gtk::glib;
use gtk::glib::prelude::*;

use crate::portal;
use crate::portal::PORTAL_NAME;
use crate::portal::PORTAL_PATH;

const SCREENCAST_IFACE: &str = "org.freedesktop.portal.ScreenCast";
const SESSION_IFACE: &str = "org.freedesktop.portal.Session";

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
    let connection = portal::session_bus().await?;

    let created = portal::request(
        &connection,
        SCREENCAST_IFACE,
        "CreateSession",
        Vec::new(),
        vec![("session_handle_token", portal::next_token().to_variant())],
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

    portal::request(
        &connection,
        SCREENCAST_IFACE,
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
    let started = portal::request(
        &connection,
        SCREENCAST_IFACE,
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
                portal::options(&[]),
            ])),
            None,
            gio::DBusCallFlags::NONE,
            -1,
            gio::UnixFDList::NONE,
        )
        .await
        .map_err(|e| e.message().to_string())?;
    let fd = portal::take_fd(&reply, fds)?;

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
    fn the_first_stream_node_is_read_from_a_start_response() {
        let streams = vec![(57u32, std::collections::HashMap::<String, glib::Variant>::new())]
            .to_variant();
        let results = portal::options(&[("streams", streams)]);
        assert_eq!(first_stream_node(&results), Some(57));
        assert_eq!(first_stream_node(&portal::options(&[])), None);
    }
}

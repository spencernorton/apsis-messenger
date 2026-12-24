//! Shared GTK4 / Libadwaita widget, dialog, and QR modal helpers.
//! Centralizes boilerplate previously duplicated across monolith UI modules.

use std::cell::RefCell;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::gdk;
use gtk::gio;
use gtk::glib;

use crate::calls::engine;
use crate::utils;

pub(crate) fn icon_only_button(icon_name: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::new();
    button.set_child(Some(&gtk::Image::from_icon_name(icon_name)));
    button.add_css_class("flat");
    button.add_css_class("circular");
    button.set_valign(gtk::Align::Center);
    button.set_tooltip_text(Some(tooltip));
    button
}

/// Whether the app may use the microphone ("audio-record") or the "camera", whichever `plugs` name.
/// When the Snap may not, this says where to allow it and returns once that was read.
pub(crate) async fn allowed_by_snap(
    parent: &impl IsA<gtk::Widget>,
    plugs: &'static [&'static str],
) -> bool {
    let denied = gio::spawn_blocking(|| plugs.iter().any(|plug| engine::snap_denies(plug))).await;
    if !denied.unwrap_or(false) {
        return true;
    }
    if !parent.is_mapped() {
        return false; // Closed meanwhile: a hint in it would never be answered.
    }
    let dialog = adw::AlertDialog::new(
        Some(&gettext("Microphone or Camera Not Allowed")),
        Some(&gettext(
            "Ubuntu keeps apps from the Snap Store away from your microphone and camera until you \
             allow them. Turn on “Record audio” and “Use your camera” in Settings › Apps › Apsis \
             Messenger, then try again.",
        )),
    );
    dialog.add_response("ok", &gettext("_OK"));
    dialog.set_close_response("ok");
    dialog.choose_future(parent).await;
    false
}

/// Presents a destructive or standard confirmation `adw::MessageDialog`.
pub(crate) fn show_confirm_dialog<F>(
    parent: Option<&impl IsA<gtk::Window>>,
    heading: &str,
    body: &str,
    confirm_label: &str,
    destructive: bool,
    on_confirm: F,
) where
    F: FnOnce() + 'static,
{
    let dialog = adw::MessageDialog::new(parent, Some(heading), Some(body));
    dialog.add_response("cancel", &gettext("_Cancel"));
    dialog.add_response("confirm", confirm_label);
    dialog.set_response_appearance(
        "confirm",
        if destructive {
            adw::ResponseAppearance::Destructive
        } else {
            adw::ResponseAppearance::Suggested
        },
    );
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let cb = RefCell::new(Some(on_confirm));
    dialog.connect_response(None, move |dlg, response| {
        if response == "confirm" && !crate::ui::app_is_locked() {
            if let Some(f) = cb.borrow_mut().take() {
                f();
            }
        }
        dlg.close();
    });
    dialog.present();
}

/// Renders a PNG QR code modal with Copy Link and Save PNG (`0o600` off-main-thread write).
pub(crate) fn show_qr_modal(
    parent: Option<&gtk::Window>,
    title: &str,
    payload: &str,
    suggested_filename: &str,
) -> Option<adw::Window> {
    let qr_size: usize = 280;
    let luma = qrcode_generator::to_image_from_str(
        payload,
        qrcode_generator::QrCodeEcc::Medium,
        qr_size,
    )
    .ok()?;
    let gray = image::GrayImage::from_raw(qr_size as u32, qr_size as u32, luma)?;
    let mut png_bytes = Vec::new();
    image::DynamicImage::ImageLuma8(gray)
        .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .ok()?;
    let texture = gdk::Texture::from_bytes(&glib::Bytes::from(&png_bytes)).ok();

    let win = adw::Window::builder()
        .title(title)
        .modal(true)
        .default_width(360)
        .default_height(430)
        .build();
    crate::theme::mark_reading_surface(&win);
    if let Some(p) = parent {
        win.set_transient_for(Some(p));
    }

    let header = adw::HeaderBar::new();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .halign(gtk::Align::Center)
        .build();

    if let Some(tex) = texture {
        let pic = gtk::Picture::for_paintable(&tex);
        pic.set_size_request(240, 240);
        pic.add_css_class("card");
        content.append(&pic);
    }

    let url_label = gtk::Label::builder()
        .label(payload)
        .selectable(true)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::Char)
        .max_width_chars(38)
        .justify(gtk::Justification::Center)
        .build();
    url_label.add_css_class("monospace");
    url_label.add_css_class("caption");
    url_label.add_css_class("dim-label");
    content.append(&url_label);

    let actions = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .halign(gtk::Align::Center)
        .build();
    let copy_btn = gtk::Button::builder().label(gettext("Copy Link")).build();
    copy_btn.add_css_class("pill");
    copy_btn.add_css_class("suggested-action");
    let save_btn = gtk::Button::builder().label(gettext("Save PNG…")).build();
    save_btn.add_css_class("pill");
    actions.append(&copy_btn);
    actions.append(&save_btn);
    content.append(&actions);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&content));
    let toast_overlay = adw::ToastOverlay::new();
    toast_overlay.set_child(Some(&toolbar));
    win.set_content(Some(&toast_overlay));

    let payload_copy = payload.to_string();
    let overlay_copy = toast_overlay.clone();
    copy_btn.connect_clicked(move |btn| {
        btn.clipboard().set_text(&payload_copy);
        overlay_copy.add_toast(utils::toast(&gettext("Copied to clipboard")));
    });

    let fname = suggested_filename.to_string();
    let win_weak = win.downgrade();
    let overlay_save = toast_overlay.clone();
    save_btn.connect_clicked(move |_| {
        let Some(w) = win_weak.upgrade() else { return };
        let dialog = gtk::FileDialog::builder()
            .title(gettext("Save QR Code"))
            .initial_name(&fname)
            .build();
        let bytes = png_bytes.clone();
        let overlay = overlay_save.clone();
        dialog.save(Some(&w), gio::Cancellable::NONE, move |res| {
            if let Ok(file) = res {
                // The portal dialog outlives the lock screen; don't act on its result.
                if crate::ui::app_is_locked() {
                    return;
                }
                if let Some(path) = file.path() {
                    let bytes = bytes.clone();
                    let overlay = overlay.clone();
                    utils::spawn(async move {
                        let res = gio::spawn_blocking(move || {
                            utils::write_private_file(&path, &bytes)
                        })
                        .await;
                        match res {
                            Ok(Ok(())) => overlay.add_toast(utils::toast(&gettext("QR code saved (0600)"))),
                            _ => overlay.add_toast(utils::toast(&gettext("Could not save QR code"))),
                        }
                    });
                }
            }
        });
    });

    win.present();
    Some(win)
}

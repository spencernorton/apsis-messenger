//! Privacy → Connection: the summary row on the Privacy page and the
//! Connection page it opens (Direct, Tor, saved connections, failover).

use std::cell::RefCell;
use std::collections::HashMap;

use super::*;
use crate::connection;
use crate::connection::Entry;
use crate::connection::EntryId;
use crate::connection::Ping;
use crate::connection::Snapshot;
use crate::connection::TorBridge;
use crate::connection::TorStatus;
use crate::package_install;

use crate::connection::InstallView;
use crate::connection::PingView;

/// Theme colours for the few words that carry a state.
fn tint(text: &str, good: bool) -> String {
    let dark = adw::StyleManager::default().is_dark();
    let color = match (good, dark) {
        (true, true) => "#8ff0a4",
        (true, false) => "#1b8553",
        (false, true) => "#ff7b63",
        (false, false) => "#c01c28",
    };
    format!(
        "<span foreground=\"{color}\">{}</span>",
        utils::escape(text)
    )
}

fn install_words(percent: Option<u32>) -> String {
    match percent {
        Some(p) => crate::i18n::gettext_f(
            "Installing Tor and its bridge helpers · {percent}%",
            &[("percent", &p.to_string())],
        ),
        None => gettext("Installing Tor and its bridge helpers"),
    }
}

/// "Connecting · 45% · loading relay information" for Tor's row.
fn tor_connecting_words(snap: &Snapshot) -> String {
    connection::status_words(&Snapshot {
        active: EntryId::Tor,
        gated: false,
        ..snap.clone()
    })
}

fn join(parts: &[String]) -> String {
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ")
}

pub(crate) struct ConnectionPage {
    pub(crate) nav: adw::NavigationPage,
    window: glib::WeakRef<PreferencesWindow>,
    client_id: Option<i32>,
    built_in: gtk::ListBox,
    saved: gtk::ListBox,
    snapshot: RefCell<Option<Snapshot>>,
    pings: RefCell<HashMap<EntryId, PingView>>,
    ping_labels: RefCell<HashMap<EntryId, gtk::Label>>,
    install: RefCell<InstallView>,
    installer: package_install::Installer,
    switching: RefCell<Option<EntryId>>,
    rendering: Cell<bool>,
    /// What the lists were last built from; a snapshot with the same key
    /// only updates text and progress in place (no rebuild: an open menu
    /// or dropdown stays open, hover and focus stay where they are).
    layout_key: RefCell<String>,
    /// Radios built by the last render, so exactly one can be marked.
    radios: RefCell<Vec<(EntryId, gtk::CheckButton)>>,
    /// Tor's row and progress bar while it connects or installs.
    tor_progress: RefCell<Option<(adw::ActionRow, gtk::ProgressBar)>>,
    refresh_seq: Cell<u64>,
    /// QA: render fixtures only, never ask TDLib.
    fixture: Cell<bool>,
}

impl std::fmt::Debug for ConnectionPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionPage")
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

impl ConnectionPage {
    pub(crate) fn new(window: &PreferencesWindow, client_id: Option<i32>) -> Rc<Self> {
        let page = adw::PreferencesPage::new();

        let built_in_group = adw::PreferencesGroup::builder()
            .title(gettext("Built in"))
            .build();
        let refresh = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text(gettext("Ping again"))
            .valign(gtk::Align::Center)
            .build();
        refresh.add_css_class("flat");
        built_in_group.set_header_suffix(Some(&refresh));
        let built_in = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        built_in.add_css_class("boxed-list");
        built_in_group.add(&built_in);

        let saved_group = adw::PreferencesGroup::builder()
            .title(gettext("Your connections"))
            .build();
        let saved = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        saved.add_css_class("boxed-list");
        saved_group.add(&saved);

        let drops_group = adw::PreferencesGroup::builder()
            .title(gettext("If the connection drops"))
            .build();
        let failover_row = adw::SwitchRow::builder()
            .title(gettext("Switch to the next fastest"))
            .subtitle(gettext(
                "When stuck for 25 seconds, use the fastest other connection",
            ))
            .build();
        let settings = gio::Settings::new(config::APP_ID);
        if utils::has_setting_key(&settings, "proxy-auto-failover") {
            settings
                .bind("proxy-auto-failover", &failover_row, "active")
                .build();
        }
        drops_group.add(&failover_row);

        page.add(&built_in_group);
        page.add(&saved_group);
        page.add(&drops_group);

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.set_content(Some(&page));
        let nav = adw::NavigationPage::builder()
            .title(gettext("Connection"))
            .tag("connection")
            .child(&toolbar)
            .build();

        let this = Rc::new(Self {
            nav,
            window: window.downgrade(),
            client_id,
            built_in,
            saved,
            snapshot: RefCell::new(None),
            pings: RefCell::new(HashMap::new()),
            ping_labels: RefCell::new(HashMap::new()),
            install: RefCell::new(InstallView::Idle),
            installer: package_install::Installer::default(),
            switching: RefCell::new(None),
            rendering: Cell::new(false),
            layout_key: RefCell::new(String::new()),
            radios: RefCell::new(Vec::new()),
            tor_progress: RefCell::new(None),
            refresh_seq: Cell::new(0),
            fixture: Cell::new(false),
        });
        let weak = Rc::downgrade(&this);
        refresh.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.ping_all();
            }
        });
        this
    }

    fn toast(&self, text: &str) {
        if let Some(window) = self.window.upgrade() {
            window.add_toast(adw::Toast::new(text));
        }
    }

    /// Reads the route again and redraws (no new pings).
    pub(crate) fn refresh(self: &Rc<Self>) {
        if self.fixture.get() {
            return;
        }
        let Some(client_id) = self.client_id else {
            self.render();
            return;
        };
        let seq = self.refresh_seq.get() + 1;
        self.refresh_seq.set(seq);
        let weak = Rc::downgrade(self);
        utils::spawn(async move {
            let snap = connection::snapshot(client_id).await;
            let Some(page) = weak.upgrade() else { return };
            if page.refresh_seq.get() != seq {
                return;
            }
            match snap {
                Ok(snap) => {
                    *page.snapshot.borrow_mut() = Some(snap);
                    page.render();
                }
                Err(e) => log::warn!("Could not read the connections: {e}"),
            }
        });
    }

    /// Reads the route and pings everything.
    pub(crate) fn refresh_and_ping(self: &Rc<Self>) {
        let Some(client_id) = self.client_id else {
            self.render();
            return;
        };
        let weak = Rc::downgrade(self);
        utils::spawn(async move {
            let snap = connection::snapshot(client_id).await;
            let Some(page) = weak.upgrade() else { return };
            if let Ok(snap) = snap {
                *page.snapshot.borrow_mut() = Some(snap);
                page.ping_all();
            }
        });
    }

    fn ping_all(self: &Rc<Self>) {
        let Some(client_id) = self.client_id else {
            return;
        };
        let Some(snap) = self.snapshot.borrow().clone() else {
            return;
        };
        {
            let mut pings = self.pings.borrow_mut();
            for entry in &snap.entries {
                pings.insert(entry.id.clone(), PingView::Pending);
            }
        }
        self.render();
        // The lists may not have been rebuilt: show "…" on the labels directly.
        for entry in &snap.entries {
            self.update_ping_label(&entry.id);
        }
        let weak = Rc::downgrade(self);
        connection::ping_all(
            snap.entries.clone(),
            snap.td_proxies.clone(),
            client_id,
            move |id, ping| {
                if let Some(page) = weak.upgrade() {
                    page.pings
                        .borrow_mut()
                        .insert(id.clone(), PingView::Done(ping));
                    page.update_ping_label(&id);
                }
            },
        );
    }

    fn ping_one(self: &Rc<Self>, id: &EntryId) {
        let Some(client_id) = self.client_id else {
            return;
        };
        let weak = Rc::downgrade(self);
        let id = id.clone();
        utils::spawn(async move {
            let Ok(snap) = connection::snapshot(client_id).await else {
                return;
            };
            let Some(entry) = snap.entries.iter().find(|e| e.id == id).cloned() else {
                return;
            };
            if let Some(page) = weak.upgrade() {
                page.pings
                    .borrow_mut()
                    .insert(id.clone(), PingView::Pending);
                page.update_ping_label(&id);
            }
            let ping = connection::ping(&entry, &snap.td_proxies, client_id).await;
            if let Some(page) = weak.upgrade() {
                page.pings
                    .borrow_mut()
                    .insert(id.clone(), PingView::Done(ping));
                page.update_ping_label(&id);
            }
        });
    }

    fn ping_text(view: Option<&PingView>) -> (String, bool) {
        match view {
            Some(PingView::Pending) => ("…".to_string(), false),
            Some(PingView::Done(Ping::Ms(ms))) => (format!("{ms} ms"), false),
            Some(PingView::Done(Ping::Unreachable)) => (gettext("Unreachable"), true),
            _ => (String::new(), false),
        }
    }

    fn update_ping_label(&self, id: &EntryId) {
        if let Some(label) = self.ping_labels.borrow().get(id) {
            let (text, bad) = Self::ping_text(self.pings.borrow().get(id));
            label.set_label(&text);
            if bad {
                label.add_css_class("error");
                label.remove_css_class("dim-label");
            } else {
                label.remove_css_class("error");
                label.add_css_class("dim-label");
            }
        }
    }

    fn ping_label(&self, id: &EntryId) -> gtk::Label {
        let label = gtk::Label::builder().valign(gtk::Align::Center).build();
        label.add_css_class("numeric");
        label.add_css_class("dim-label");
        self.ping_labels
            .borrow_mut()
            .insert(id.clone(), label.clone());
        self.update_ping_label(id);
        label
    }

    /// A radio for `id`, unmarked: [`Self::render`] marks the chosen one
    /// after every radio has joined the group, so only one is ever on.
    fn radio(&self, group: &gtk::CheckButton, id: &EntryId) -> gtk::CheckButton {
        let radio = gtk::CheckButton::builder()
            .can_target(false)
            .can_focus(false)
            .valign(gtk::Align::Center)
            .build();
        radio.set_group(Some(group));
        self.radios.borrow_mut().push((id.clone(), radio.clone()));
        radio
    }

    /// Everything that changes which rows exist or what they say, except
    /// Tor's and the installer's progress (those update in place).
    fn layout_key(snap: &Snapshot, switching: Option<&EntryId>, install: &InstallView) -> String {
        // Each entry's full settings count too (an edited secret or key must
        // reach the row's Edit and Share handlers), hashed so no secret
        // sits in the key.
        let entries: Vec<String> = snap
            .entries
            .iter()
            .map(|e| {
                use std::hash::Hash;
                use std::hash::Hasher;
                let mut h = std::collections::hash_map::DefaultHasher::new();
                // Settings only: TDLib's last-used time changes while a proxy is
                // in use and must not force rebuilds.
                match &e.source {
                    connection::EntrySource::Proxy(added) => {
                        format!("{:?}|{}", added.proxy, added.comment).hash(&mut h)
                    }
                    connection::EntrySource::Bridge(profile) => format!("{profile:?}").hash(&mut h),
                    connection::EntrySource::Direct | connection::EntrySource::Tor => {}
                }
                format!(
                    "{:?}/{}/{}/{}/{:x}",
                    e.id,
                    e.title,
                    e.kind_label,
                    e.address,
                    h.finish()
                )
            })
            .collect();
        let tor = match &snap.tor_status {
            TorStatus::Starting { .. } => "starting".to_string(),
            other => format!("{other:?}"),
        };
        let install = match install {
            InstallView::Running(_) => "running".to_string(),
            other => format!("{other:?}"),
        };
        format!(
            "{entries:?}|{:?}|{}|{:?}/{:?}|{tor}|{install}|{}|{}|{:?}|{switching:?}|{}",
            snap.active,
            snap.tor_installed,
            snap.tor_bridge,
            snap.tor_bridge.missing_package(),
            snap.kill_switch,
            snap.gated,
            snap.state,
            adw::StyleManager::default().is_dark(),
        )
    }

    /// Updates Tor's (or the installer's) progress text and bar in place.
    fn update_progress(&self, snap: &Snapshot) {
        let Some((row, bar)) = self.tor_progress.borrow().clone() else {
            return;
        };
        if !snap.tor_installed {
            if let InstallView::Running(percent) = self.install.borrow().clone() {
                row.set_subtitle(&utils::escape(&install_words(percent)));
                match percent {
                    Some(p) => bar.set_fraction(f64::from(p) / 100.0),
                    None => bar.pulse(),
                }
            }
            return;
        }
        if let TorStatus::Starting { percent, .. } = &snap.tor_status {
            row.set_subtitle(&utils::escape(&tor_connecting_words(snap)));
            bar.set_fraction(f64::from(*percent) / 100.0);
            row.queue_draw();
        }
    }

    /// Rebuilds the lists even when the snapshot did not change, to reset
    /// widgets the user changed without a saved result (a cancelled bridge
    /// choice).
    fn force_render(self: &Rc<Self>) {
        self.layout_key.borrow_mut().clear();
        self.render();
    }

    /// Redraws both lists from the snapshot, or only the progress when
    /// nothing else changed.
    pub(crate) fn render(self: &Rc<Self>) {
        let switching = self.switching.borrow().clone();
        if let Some(snap) = self.snapshot.borrow().clone() {
            let key = Self::layout_key(&snap, switching.as_ref(), &self.install.borrow());
            if *self.layout_key.borrow() == key {
                self.update_progress(&snap);
                return;
            }
            *self.layout_key.borrow_mut() = key;
        } else {
            self.layout_key.borrow_mut().clear();
        }
        self.rendering.set(true);
        for list in [&self.built_in, &self.saved] {
            while let Some(child) = list.first_child() {
                list.remove(&child);
            }
        }
        self.ping_labels.borrow_mut().clear();
        self.radios.borrow_mut().clear();
        self.tor_progress.borrow_mut().take();
        let Some(snap) = self.snapshot.borrow().clone() else {
            let row = adw::ActionRow::builder()
                .title(gettext("Sign in to Telegram to choose a connection"))
                .sensitive(false)
                .build();
            self.built_in.append(&row);
            self.rendering.set(false);
            return;
        };
        let group = gtk::CheckButton::new();

        for entry in snap.entries.iter().filter(|e| !e.is_saved()) {
            match entry.id {
                EntryId::Direct => {
                    self.built_in
                        .append(&self.direct_row(&snap, entry, &group, switching.as_ref()))
                }
                EntryId::Tor => {
                    self.built_in
                        .append(&self.tor_row(&snap, &group, switching.as_ref()));
                    if snap.tor_installed {
                        self.built_in.append(&self.tor_bridge_row(&snap));
                    }
                }
                _ => {}
            }
        }
        for entry in snap.saved() {
            self.saved
                .append(&self.saved_row(&snap, entry, &group, switching.as_ref()));
        }
        self.saved.append(&self.add_row());
        let chosen = snap.chosen(switching.as_ref());
        for (id, radio) in self.radios.borrow().iter() {
            if *id == chosen {
                radio.set_active(true);
            }
        }
        self.built_in.queue_draw();
        self.rendering.set(false);
    }

    fn activate_on(self: &Rc<Self>, row: &adw::ActionRow, id: EntryId) {
        row.set_activatable(true);
        let weak = Rc::downgrade(self);
        row.connect_activated(move |_| {
            if let Some(page) = weak.upgrade() {
                page.choose(id.clone());
            }
        });
    }

    fn route_subtitle(
        &self,
        snap: &Snapshot,
        id: &EntryId,
        switching: Option<&EntryId>,
        rest: &[String],
    ) -> String {
        if switching == Some(id) {
            let mut parts = vec![utils::escape(&gettext("Switching…"))];
            parts.extend(rest.iter().map(|r| utils::escape(r)));
            return join(&parts);
        }
        if snap.active == *id {
            let chosen = snap.chosen(switching);
            if chosen != *id {
                // Still in use while the chosen one connects.
                let name = snap
                    .entries
                    .iter()
                    .find(|e| e.id == chosen)
                    .map(|e| e.title.clone())
                    .unwrap_or_default();
                let mut parts = vec![utils::escape(&crate::i18n::gettext_f(
                    "In use until {name} connects",
                    &[("name", &name)],
                ))];
                parts.extend(rest.iter().map(|r| utils::escape(r)));
                return join(&parts);
            }
            let words = connection::status_words(snap);
            let good = snap.state.is_some_and(connection::ConnState::is_connected) && !snap.gated;
            let mut parts = vec![if good {
                tint(&words, true)
            } else if snap.gated {
                tint(&words, false)
            } else {
                utils::escape(&words)
            }];
            parts.extend(rest.iter().map(|r| utils::escape(r)));
            return join(&parts);
        }
        join(&rest.iter().map(|r| utils::escape(r)).collect::<Vec<_>>())
    }

    fn direct_row(
        self: &Rc<Self>,
        snap: &Snapshot,
        entry: &Entry,
        group: &gtk::CheckButton,
        switching: Option<&EntryId>,
    ) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(utils::escape(&entry.title))
            .build();
        row.add_prefix(&self.radio(group, &EntryId::Direct));
        let subtitle = if snap.kill_switch && snap.active != EntryId::Direct {
            utils::escape(&gettext("Not allowed while Never connect directly is on"))
        } else {
            self.route_subtitle(
                snap,
                &entry.id,
                switching,
                &[gettext("Your own internet connection")],
            )
        };
        row.set_subtitle(&subtitle);
        if snap.kill_switch {
            if snap.active != EntryId::Direct {
                row.set_sensitive(false);
            }
        } else {
            row.add_suffix(&self.ping_label(&entry.id));
            self.activate_on(&row, EntryId::Direct);
        }
        row
    }

    fn tor_row(
        self: &Rc<Self>,
        snap: &Snapshot,
        group: &gtk::CheckButton,
        switching: Option<&EntryId>,
    ) -> adw::ActionRow {
        let row = adw::ActionRow::builder().title(gettext("Tor")).build();
        row.add_css_class("connection-tor-row");
        let hides = gettext("Hides your IP address from Telegram");
        let radio = self.radio(group, &EntryId::Tor);
        row.add_prefix(&radio);

        if !snap.tor_installed {
            radio.set_sensitive(false);
            match self.install.borrow().clone() {
                InstallView::Running(percent) => {
                    row.set_subtitle(&utils::escape(&install_words(percent)));
                    let bar = gtk::ProgressBar::builder()
                        .fraction(f64::from(percent.unwrap_or(0)) / 100.0)
                        .valign(gtk::Align::Center)
                        .width_request(90)
                        .build();
                    if percent.is_none() {
                        bar.pulse();
                    }
                    row.add_suffix(&bar);
                    self.tor_progress.replace(Some((row.clone(), bar.clone())));
                    let cancel = gtk::Button::builder()
                        .label(gettext("Cancel"))
                        .valign(gtk::Align::Center)
                        .build();
                    let installer = self.installer.clone();
                    cancel.connect_clicked(move |_| installer.cancel());
                    row.add_suffix(&cancel);
                }
                InstallView::Failed(error) => {
                    row.set_subtitle(&tint(&error, false));
                    row.add_suffix(&self.install_button());
                }
                InstallView::Idle => {
                    row.set_subtitle(&utils::escape(&join(&[hides, gettext("not installed")])));
                    row.add_suffix(&self.install_button());
                }
            }
            return row;
        }

        let bridge_words = snap.tor_bridge.short_label();
        // Tor connecting (for a new choice, or brought back after a restart):
        // the previous route stays until it is done.
        if let TorStatus::Starting { percent, .. } = &snap.tor_status {
            row.set_subtitle(&utils::escape(&tor_connecting_words(snap)));
            let bar = gtk::ProgressBar::builder()
                .fraction(f64::from(*percent) / 100.0)
                .valign(gtk::Align::Center)
                .width_request(90)
                .build();
            row.add_suffix(&bar);
            self.tor_progress.replace(Some((row.clone(), bar.clone())));
            let stop = gtk::Button::builder()
                .label(gettext("Stop"))
                .tooltip_text(gettext("Stop connecting and keep the previous connection"))
                .valign(gtk::Align::Center)
                .build();
            let weak = Rc::downgrade(self);
            stop.connect_clicked(move |_| {
                connection::cancel_tor_start();
                if let Some(page) = weak.upgrade() {
                    page.refresh();
                }
            });
            row.add_suffix(&stop);
            return row;
        }
        if let TorStatus::Failed(error) = &snap.tor_status {
            if snap.active != EntryId::Tor {
                row.set_subtitle(&join(&[
                    tint(&gettext("Couldn't connect"), false),
                    utils::escape(error),
                ]));
                self.activate_on(&row, EntryId::Tor);
                return row;
            }
        }
        let rest = if snap.active == EntryId::Tor {
            vec![bridge_words]
        } else {
            vec![hides, bridge_words]
        };
        row.set_subtitle(&self.route_subtitle(snap, &EntryId::Tor, switching, &rest));
        row.add_suffix(&self.ping_label(&EntryId::Tor));
        self.activate_on(&row, EntryId::Tor);
        row
    }

    fn install_button(self: &Rc<Self>) -> gtk::Button {
        let button = gtk::Button::builder()
            .label(gettext("Install"))
            .valign(gtk::Align::Center)
            .build();
        button.add_css_class("suggested-action");
        let weak = Rc::downgrade(self);
        button.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.install_tor();
            }
        });
        button
    }

    fn install_tor(self: &Rc<Self>) {
        if matches!(*self.install.borrow(), InstallView::Running(_)) {
            return;
        }
        *self.install.borrow_mut() = InstallView::Running(None);
        self.render();
        let simulate = std::env::var_os("MESSENGER_PACKAGEKIT_SIMULATE").is_some();
        let installer = self.installer.clone();
        let weak = Rc::downgrade(self);
        utils::spawn(async move {
            let progress_weak = weak.clone();
            let result = installer
                .install(connection::TOR_PACKAGES, simulate, move |percent| {
                    if let Some(page) = progress_weak.upgrade() {
                        *page.install.borrow_mut() = InstallView::Running(percent);
                        page.render();
                    }
                })
                .await;
            let Some(page) = weak.upgrade() else { return };
            match result {
                Ok(outcome) => {
                    *page.install.borrow_mut() = InstallView::Idle;
                    page.toast(&match outcome {
                        package_install::Outcome::WouldInstall(ids) => crate::i18n::gettext_f(
                            "Simulated: would install {packages}",
                            &[(
                                "packages",
                                &ids.iter()
                                    .map(|i| package_install::package_name(i))
                                    .collect::<Vec<_>>()
                                    .join(", "),
                            )],
                        ),
                        _ => gettext("Tor is installed. Choose it to connect."),
                    });
                }
                Err(e) => {
                    log::warn!("Installing Tor failed: {e}");
                    *page.install.borrow_mut() = InstallView::Failed(e);
                }
            }
            page.refresh();
        });
    }

    fn tor_bridge_row(self: &Rc<Self>, snap: &Snapshot) -> adw::ComboRow {
        let choices = [
            gettext("None"),
            "obfs4".to_string(),
            "Snowflake".to_string(),
            gettext("Your own bridges…"),
        ];
        let refs: Vec<&str> = choices.iter().map(String::as_str).collect();
        let row = adw::ComboRow::builder()
            .title(gettext("Bridge for Tor"))
            .model(&gtk::StringList::new(&refs))
            .selected(snap.tor_bridge.index())
            .build();
        row.add_css_class("connection-bridge-row");
        match snap.tor_bridge.missing_package() {
            Some(package) => {
                row.set_subtitle(&tint(
                    &crate::i18n::gettext_f("Needs the package {package}", &[("package", package)]),
                    false,
                ));
                row.add_suffix(&self.install_button());
            }
            None => row.set_subtitle(&gettext(
                "Only needed where Tor is blocked; bridges take about 2 minutes",
            )),
        }
        let weak = Rc::downgrade(self);
        row.connect_selected_notify(move |row| {
            let Some(page) = weak.upgrade() else { return };
            if page.rendering.get() {
                return;
            }
            let choice = match row.selected() {
                0 => TorBridge::None,
                1 => TorBridge::Obfs4,
                2 => TorBridge::Snowflake,
                _ => {
                    page.ask_custom_bridges();
                    return;
                }
            };
            page.set_tor_bridge(choice);
        });
        row
    }

    fn set_tor_bridge(self: &Rc<Self>, choice: TorBridge) {
        if let Err(e) = connection::save_tor_bridge(&choice) {
            self.toast(&e);
        }
        let tor_is_route = self
            .snapshot
            .borrow()
            .as_ref()
            .is_some_and(|s| s.active == EntryId::Tor);
        if tor_is_route {
            // Start Tor again with the new bridge.
            self.choose(EntryId::Tor);
        } else {
            self.refresh();
        }
    }

    fn ask_custom_bridges(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let dialog = adw::MessageDialog::builder()
            .transient_for(&window)
            .modal(true)
            .heading(gettext("Your own bridges"))
            .body(gettext(
                "Paste bridge lines from bridges.torproject.org, one per line. Use these when the built-in bridges are blocked too.",
            ))
            .build();
        crate::theme::mark_reading_surface(&dialog);
        let view = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::Char)
            .monospace(true)
            .top_margin(8)
            .bottom_margin(8)
            .left_margin(8)
            .right_margin(8)
            .build();
        if let Some(TorBridge::Custom(lines)) = self
            .snapshot
            .borrow()
            .as_ref()
            .map(|s| s.tor_bridge.clone())
        {
            view.buffer().set_text(&lines.join("\n"));
        }
        let scroller = gtk::ScrolledWindow::builder()
            .min_content_height(140)
            .min_content_width(420)
            .child(&view)
            .build();
        scroller.add_css_class("card");
        dialog.set_extra_child(Some(&scroller));
        dialog.add_responses(&[
            ("cancel", &gettext("Cancel")),
            ("save", &gettext("Use these bridges")),
        ]);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            let Some(page) = weak.upgrade() else { return };
            if response != "save" {
                page.force_render();
                return;
            }
            let buffer = view.buffer();
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            let mut lines = Vec::new();
            for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
                match crate::tor_sidecar::validate_bridge_line(line) {
                    Ok(line) => lines.push(line),
                    Err(e) => {
                        page.toast(&e);
                        page.force_render();
                        return;
                    }
                }
            }
            if lines.is_empty() {
                page.toast(&gettext("No bridge lines were pasted"));
                page.force_render();
                return;
            }
            page.set_tor_bridge(TorBridge::Custom(lines));
        });
        dialog.present();
    }

    fn saved_row(
        self: &Rc<Self>,
        snap: &Snapshot,
        entry: &Entry,
        group: &gtk::CheckButton,
        switching: Option<&EntryId>,
    ) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(utils::escape(&entry.title))
            .build();
        row.add_prefix(&self.radio(group, &entry.id));
        let rest = vec![entry.kind_label.clone(), entry.address.clone()];
        row.set_subtitle(&self.route_subtitle(snap, &entry.id, switching, &rest));
        row.add_suffix(&self.ping_label(&entry.id));

        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(gettext("More"))
            .valign(gtk::Align::Center)
            .build();
        menu.add_css_class("flat");
        let popover = gtk::Popover::new();
        let items = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        let item = |label: &str| {
            let b = gtk::Button::builder().label(label).build();
            b.add_css_class("flat");
            if let Some(l) = b.child().and_downcast::<gtk::Label>() {
                l.set_xalign(0.0);
            }
            b
        };
        let is_web_proxy = matches!(
            &entry.source,
            connection::EntrySource::Proxy(p) if matches!(p.proxy.r#type, tdlib::enums::ProxyType::Web(_))
        );
        if !is_web_proxy {
            let edit = item(&gettext("Edit…"));
            let weak = Rc::downgrade(self);
            let entry_c = entry.clone();
            edit.connect_clicked(clone!(#[weak] popover, move |_| {
                popover.popdown();
                if let Some(page) = weak.upgrade() {
                    page.open_dialog(Some(entry_c.clone()));
                }
            }));
            items.append(&edit);
        }
        if let Some(link) = entry.share_link() {
            let share = item(&gettext("Share link and QR code"));
            let window = self.window.clone();
            share.connect_clicked(clone!(#[weak] popover, move |_| {
                popover.popdown();
                if let Some(window) = window.upgrade() {
                    let _ = window.show_proxy_share_dialog(&link);
                }
            }));
            items.append(&share);
        }
        let remove = item(&gettext("Remove"));
        remove.add_css_class("error");
        let weak = Rc::downgrade(self);
        let entry_c = entry.clone();
        remove.connect_clicked(clone!(#[weak] popover, move |_| {
            popover.popdown();
            let Some(page) = weak.upgrade() else { return };
            let Some(client_id) = page.client_id else { return };
            let entry = entry_c.clone();
            let weak = Rc::downgrade(&page);
            utils::spawn(async move {
                let result = connection::remove(&entry, client_id).await;
                if let Some(page) = weak.upgrade() {
                    match result {
                        Ok(()) => page.toast(&crate::i18n::gettext_f("Removed {name}", &[("name", &entry.title)])),
                        Err(e) => page.toast(&e),
                    }
                    page.refresh();
                }
            });
        }));
        items.append(&remove);
        popover.set_child(Some(&items));
        menu.set_popover(Some(&popover));
        row.add_suffix(&menu);

        self.activate_on(&row, entry.id.clone());
        row
    }

    fn add_row(self: &Rc<Self>) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(gettext("Add connection…"))
            .activatable(true)
            .build();
        row.add_css_class("connection-add-row");
        row.add_prefix(&gtk::Image::from_icon_name("list-add-symbolic"));
        let weak = Rc::downgrade(self);
        row.connect_activated(move |_| {
            if let Some(page) = weak.upgrade() {
                page.open_dialog(None);
            }
        });
        row
    }

    pub(crate) fn open_dialog(
        self: &Rc<Self>,
        existing: Option<Entry>,
    ) -> Option<Rc<crate::connection_dialog::ConnectionDialog>> {
        let window = self.window.upgrade()?;
        let weak = Rc::downgrade(self);
        let editing = existing.is_some();
        Some(crate::connection_dialog::show(
            Some(window.upcast_ref()),
            self.client_id,
            existing,
            move |id| {
                if let Some(page) = weak.upgrade() {
                    page.toast(&if editing {
                        gettext("Connection saved")
                    } else {
                        gettext("Connection added")
                    });
                    page.refresh();
                    page.ping_one(&id);
                }
            },
        ))
    }

    /// Makes `id` the route.
    pub(crate) fn choose(self: &Rc<Self>, id: EntryId) {
        let Some(client_id) = self.client_id else {
            return;
        };
        if self.switching.borrow().is_some() {
            return;
        }
        let same = self
            .snapshot
            .borrow()
            .as_ref()
            .is_some_and(|s| s.active == id)
            && !matches!(connection::tor_status(), TorStatus::Failed(_));
        // Choosing the route again re-pings it (and restarts Tor after a bridge change).
        if same && id != EntryId::Tor {
            self.ping_one(&id);
            return;
        }
        *self.switching.borrow_mut() = Some(id.clone());
        self.render();
        let weak = Rc::downgrade(self);
        utils::spawn(async move {
            let result = connection::select(&id, client_id).await;
            let Some(page) = weak.upgrade() else { return };
            page.switching.borrow_mut().take();
            match result {
                Ok(message) => page.toast(&message),
                Err(e) if crate::proxy_manager::is_superseded(&e) => {}
                Err(e) => page.toast(&e),
            }
            page.refresh();
            page.ping_one(&id);
        });
    }

    /// QA: draws a fixed snapshot instead of asking TDLib.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_show(
        self: &Rc<Self>,
        snap: Snapshot,
        pings: HashMap<EntryId, PingView>,
        install: InstallView,
    ) {
        self.fixture.set(true);
        *self.snapshot.borrow_mut() = Some(snap);
        *self.pings.borrow_mut() = pings;
        *self.install.borrow_mut() = install;
        self.render();
    }
}

impl PreferencesWindow {
    /// The summary row and the Never connect directly switch on the Privacy page.
    pub(super) fn setup_connection(&self) {
        let imp = self.imp();
        let settings = gio::Settings::new(config::APP_ID);
        if utils::has_setting_key(&settings, "proxy-kill-switch") {
            settings
                .bind("proxy-kill-switch", &*imp.proxy_kill_switch_row, "active")
                .build();
        }
        imp.connection_summary_row
            .connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
                obj.show_connection_page();
            }));
        let weak = self.downgrade();
        let id = connection::subscribe(move |event| {
            let Some(obj) = weak.upgrade() else { return };
            if let connection::Event::Changed = event {
                obj.refresh_connection_summary();
                let page = obj.imp().connection_page.borrow().clone();
                if let Some(page) = page {
                    page.refresh();
                }
            }
        });
        imp.connection_listener.set(Some(id));
        self.connect_destroy(|obj| {
            if let Some(id) = obj.imp().connection_listener.take() {
                connection::unsubscribe(id);
            }
        });
        self.refresh_connection_summary();
    }

    pub(crate) fn refresh_connection_summary(&self) {
        let Some(client_id) = self.client_id() else {
            self.imp()
                .connection_summary_row
                .set_subtitle(&gettext("Sign in to Telegram to choose a connection"));
            return;
        };
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            if let Ok(snap) = connection::snapshot(client_id).await {
                obj.apply_connection_summary(&snap);
            }
        }));
    }

    pub(crate) fn apply_connection_summary(&self, snap: &Snapshot) {
        let row = &self.imp().connection_summary_row;
        let (title, subtitle) = connection::summary(snap);
        row.set_title(&utils::escape(&title));
        row.set_subtitle(&utils::escape(&subtitle));
        let icon = if snap.gated {
            "network-offline-symbolic"
        } else if snap.chosen(None) == EntryId::Direct {
            "network-wired-symbolic"
        } else {
            "security-high-symbolic"
        };
        self.imp().connection_summary_icon.set_icon_name(Some(icon));
    }

    /// Opens Privacy → Connection.
    pub(crate) fn show_connection_page(&self) -> Rc<ConnectionPage> {
        let page = ConnectionPage::new(self, self.client_id());
        self.imp().connection_page.replace(Some(page.clone()));
        let weak = self.downgrade();
        page.nav.connect_hidden(move |_| {
            if let Some(obj) = weak.upgrade() {
                obj.imp().connection_page.replace(None);
            }
        });
        self.set_visible_page_name("privacy");
        self.push_subpage(&page.nav);
        page.render();
        page.refresh_and_ping();
        page
    }
}

// ---------------------------------------------------------------------------
// QA sandbox fixtures
// ---------------------------------------------------------------------------

#[cfg(feature = "qa")]
fn qa_proxy(
    id: i32,
    port: i32,
    enabled: bool,
    comment: &str,
    r#type: tdlib::enums::ProxyType,
) -> tdlib::types::AddedProxy {
    tdlib::types::AddedProxy {
        id,
        comment: comment.to_string(),
        last_used_date: 0,
        is_enabled: enabled,
        proxy: tdlib::types::Proxy {
            server: "127.0.0.1".to_string(),
            port,
            r#type,
        },
    }
}

impl PreferencesWindow {
    /// QA: shows Privacy → Connection drawn from a fixed state: `list`,
    /// `tor-connecting`, `tor-missing`, `tor-installing` or `never-direct`.
    /// The saved rows are the two test proxies from the 25 Nov Tor proof.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_show_connection_fixture(&self, which: &str) -> bool {
        let open = self.imp().connection_page.borrow().clone();
        let page = match open {
            Some(page) => page,
            None => self.show_connection_page(),
        };
        let mut td = vec![
            qa_proxy(
                1,
                19443,
                false,
                "",
                tdlib::enums::ProxyType::Mtproto(tdlib::types::ProxyTypeMtproto {
                    secret: "ee000102030405060708090a0b0c0d0e0f".to_string(),
                }),
            ),
            qa_proxy(
                2,
                1,
                false,
                "",
                tdlib::enums::ProxyType::Socks5(tdlib::types::ProxyTypeSocks5 {
                    username: String::new(),
                    password: String::new(),
                }),
            ),
        ];
        let mut pings: HashMap<EntryId, PingView> = HashMap::new();
        pings.insert(EntryId::Direct, PingView::Done(Ping::Ms(49)));
        pings.insert(EntryId::Proxy(1), PingView::Done(Ping::Ms(49)));
        pings.insert(EntryId::Proxy(2), PingView::Done(Ping::Unreachable));
        pings.insert(EntryId::Tor, PingView::Done(Ping::NotRunning));
        let mut tor_installed = true;
        let mut tor_bridge = TorBridge::None;
        let mut tor_status = TorStatus::Idle;
        let mut kill_switch = false;
        let mut install = InstallView::Idle;
        match which {
            "list" => {}
            "tor-connecting" => {
                tor_bridge = TorBridge::Snowflake;
                tor_status = TorStatus::Starting {
                    percent: 45,
                    summary: "Loading relay descriptors".to_string(),
                };
            }
            "tor-missing" => tor_installed = false,
            "tor-installing" => {
                tor_installed = false;
                install = InstallView::Running(Some(60));
            }
            "never-direct" => {
                kill_switch = true;
                tor_status = TorStatus::Running;
                td.push(qa_proxy(
                    3,
                    43210,
                    true,
                    "messenger-bridge:tor",
                    tdlib::enums::ProxyType::Socks5(tdlib::types::ProxyTypeSocks5 {
                        // The shape of the login Messenger generates for its
                        // bridge (16 and 32 hex digits); fixture values.
                        username: "ab".repeat(8),
                        password: "cd".repeat(16),
                    }),
                ));
                pings.insert(EntryId::Tor, PingView::Done(Ping::Ms(538)));
            }
            _ => return false,
        }
        let snap = Snapshot {
            entries: connection::collect_entries(&td, &[]),
            active: connection::active_id(&td),
            td_proxies: td,
            kill_switch,
            tor_installed,
            tor_bridge,
            tor_status,
            state: Some(connection::ConnState::Ready),
            gated: false,
        };
        self.apply_connection_summary(&snap);
        page.qa_show(snap, pings, install);
        true
    }

    /// QA: rows in the Built in and Your connections lists.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_connection_row_counts(&self) -> (u32, u32) {
        let page = self.imp().connection_page.borrow().clone();
        let Some(page) = page else {
            return (0, 0);
        };
        let count = |list: &gtk::ListBox| {
            let mut n = 0;
            let mut child = list.first_child();
            while let Some(c) = child {
                n += 1;
                child = c.next_sibling();
            }
            n
        };
        (count(&page.built_in), count(&page.saved))
    }

    /// QA: the entries whose radio is on (exactly one is expected).
    #[cfg(feature = "qa")]
    pub(crate) fn qa_connection_marked(&self) -> Vec<EntryId> {
        let page = self.imp().connection_page.borrow().clone();
        let Some(page) = page else {
            return Vec::new();
        };
        let marked = page
            .radios
            .borrow()
            .iter()
            .filter(|(_, r)| r.is_active())
            .map(|(id, _)| id.clone())
            .collect();
        marked
    }

    /// QA: with Tor connecting, a new percentage updates Tor's row in place
    /// (same row widget, new text) instead of rebuilding the lists.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_connection_progress_in_place(&self) -> bool {
        let page = self.imp().connection_page.borrow().clone();
        let Some(page) = page else {
            return false;
        };
        let Some(mut snap) = page.snapshot.borrow().clone() else {
            return false;
        };
        let pings = page.pings.borrow().clone();
        let install = page.install.borrow().clone();
        let before = page
            .tor_progress
            .borrow()
            .as_ref()
            .map(|(row, _)| row.clone());
        snap.tor_status = TorStatus::Starting {
            percent: 80,
            summary: "Establishing a Tor circuit".to_string(),
        };
        page.qa_show(snap, pings, install);
        let after = page.tor_progress.borrow().clone();
        match (before, after) {
            (Some(before), Some((row, bar))) => {
                before == row
                    && row.subtitle().is_some_and(|s| s.contains("80%"))
                    && (bar.fraction() - 0.8).abs() < 1e-6
            }
            _ => false,
        }
    }
}

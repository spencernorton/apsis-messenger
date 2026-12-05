use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use gio::subclass::prelude::*;
use glib::subclass::Signal;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use indexmap::IndexMap;

use crate::model;
use crate::types::ClientId;
use crate::utils;
use crate::APPLICATION_OPTS;

mod imp {
    use super::*;

    #[derive(Debug, Default)]
    pub(crate) struct ClientManager {
        pub(super) clients: RefCell<IndexMap<i32, model::Client>>,
        pub(super) started: Cell<bool>,
        pub(super) shutting_down: Cell<bool>,
        pub(super) shutdown_done: Cell<bool>,
        pub(super) shutdown_waiters: RefCell<Vec<async_channel::Sender<()>>>,
        pub(super) closed_clients: RefCell<HashSet<ClientId>>,
        pub(super) tdlib_stopping: Arc<AtomicBool>,
        pub(super) tdlib_stopped: RefCell<Option<async_channel::Receiver<()>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ClientManager {
        const NAME: &'static str = "ClientManager";
        type Type = super::ClientManager;
        type Interfaces = (gio::ListModel,);
    }

    impl ObjectImpl for ClientManager {
        fn signals() -> &'static [Signal] {
            static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    Signal::builder("client-removed")
                        .param_types([model::Client::static_type()])
                        .build(),
                    Signal::builder("client-logged-in")
                        .param_types([model::Client::static_type()])
                        .build(),
                    Signal::builder("update-notification-group")
                        .param_types([
                            model::BoxedUpdateNotificationGroup::static_type(),
                            model::ClientStateSession::static_type(),
                        ])
                        .build(),
                    // The ids of the notifications TDLib still counts as active from an
                    // earlier run: they may still be on the desktop.
                    Signal::builder("active-notifications")
                        .param_types([
                            glib::StrV::static_type(),
                            model::ClientStateSession::static_type(),
                        ])
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();

            if crate::api_credentials::is_configured() {
                self.obj().ensure_started();
            }
        }
    }

    impl ListModelImpl for ClientManager {
        fn item_type(&self) -> glib::Type {
            model::Client::static_type()
        }

        fn n_items(&self) -> u32 {
            self.clients.borrow().len() as u32
        }

        fn item(&self, position: u32) -> Option<glib::Object> {
            self.clients
                .borrow()
                .get_index(position as usize)
                .map(|(_, client)| client.to_owned().upcast())
        }
    }
}

glib::wrapper! {
    pub(crate) struct ClientManager(ObjectSubclass<imp::ClientManager>) @implements gio::ListModel;
}

impl Default for ClientManager {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl ClientManager {
    pub(crate) fn is_started(&self) -> bool {
        self.imp().started.get()
    }

    /// Starts the TDLib receive loop and loads existing sessions (or creates the
    /// initial login client). Safe to call multiple times; runs once.
    pub(crate) fn ensure_started(&self) {
        if self.imp().started.replace(true) {
            return;
        }
        self.start_tdlib_thread();

        match analyze_data_dir() {
            Err(e) => panic!("Could not initialize data directory: {e}"),
            Ok(database_infos) => {
                if database_infos.is_empty() {
                    self.add_new_client(APPLICATION_OPTS.get().unwrap().test_dc);
                } else {
                    let remove_if_auth = database_infos.len() > 1;
                    database_infos.into_iter().for_each(|database_info| {
                        self.add_client(tdlib::create_client(), database_info, remove_if_auth);
                    });
                }
            }
        }
    }

    /// Function that returns all currently logged in users.
    pub(crate) fn sessions(&self) -> Vec<model::ClientStateSession> {
        self.imp()
            .clients
            .borrow()
            .values()
            .cloned()
            .filter_map(|client| client.state())
            .filter_map(|client_state| client_state.downcast::<model::ClientStateSession>().ok())
            .collect()
    }

    /// Function that returns all currently logged in users.
    pub(crate) fn logged_in_users(&self) -> Vec<model::User> {
        self.sessions()
            .iter()
            .map(model::ClientStateSession::me_)
            .collect()
    }

    pub(crate) fn first_client(&self) -> Option<model::Client> {
        self.imp().clients.borrow().values().next().cloned()
    }

    pub(crate) fn client(&self, id: ClientId) -> Option<model::Client> {
        self.imp().clients.borrow().get(&id).cloned()
    }

    pub(crate) fn client_by_directory_base_name(
        &self,
        directory_base_name: &str,
    ) -> Option<model::Client> {
        self.imp()
            .clients
            .borrow()
            .values()
            .find(|client| directory_base_name == client.database_info().0.directory_base_name)
            .cloned()
    }

    /// This function is used to add a new session for a so far unknown account. This means it will
    /// go through the login process.
    pub(crate) fn add_new_client(&self, use_test_dc: bool) -> model::Client {
        self.add_client(
            tdlib::create_client(),
            model::DatabaseInfo {
                directory_base_name: generate_database_dir_base_name(),
                use_test_dc,
            },
            false,
        )
    }

    fn add_client(
        &self,
        id: ClientId,
        database_info: model::DatabaseInfo,
        remove_if_auth: bool,
    ) -> model::Client {
        let client = model::Client::new(self, remove_if_auth, id, database_info);
        let (position, _) = self.imp().clients.borrow_mut().insert_full(
            id,
            // Important: Here, we basically say that we just want to wait for
            // `AuthorizationState::Ready` and skip the login process.
            client.clone(),
        );
        self.items_changed(position as u32, 0, 1);

        client
    }

    pub(super) fn on_client_logged_in(&self, client: &model::Client) {
        self.emit_by_name::<()>("client-logged-in", &[&client]);
    }

    pub(crate) fn connect_client_removed<F: Fn(&Self, &model::Client) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("client-removed", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let client = values[1].get::<model::Client>().unwrap();
            f(&obj, &client);

            None
        })
    }

    pub(crate) fn connect_client_logged_in<F: Fn(&Self, &model::Client) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("client-logged-in", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let client = values[1].get::<model::Client>().unwrap();
            f(&obj, &client);

            None
        })
    }

    pub(crate) fn connect_update_notification_group<
        F: Fn(&Self, model::BoxedUpdateNotificationGroup, &model::ClientStateSession) + 'static,
    >(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("update-notification-group", true, move |values| {
            let obj: &Self = values[0].get().unwrap();
            let notification_group: model::BoxedUpdateNotificationGroup = values[1].get().unwrap();
            let session: &model::ClientStateSession = values[2].get().unwrap();

            f(obj, notification_group, session);

            None
        })
    }

    pub(crate) fn connect_active_notifications<
        F: Fn(&Self, Vec<String>, &model::ClientStateSession) + 'static,
    >(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("active-notifications", true, move |values| {
            let obj: &Self = values[0].get().unwrap();
            let ids: glib::StrV = values[1].get().unwrap();
            let session: &model::ClientStateSession = values[2].get().unwrap();

            f(
                obj,
                ids.iter().map(|id| id.to_string()).collect(),
                session,
            );

            None
        })
    }

    pub(crate) fn remove_client(&self, client: &model::Client) {
        // `shift_remove_full` keeps the other clients in order: the account switcher
        // lists them by position.
        let removed = self.imp().clients.borrow_mut().shift_remove_full(&client.id());
        if let Some((position, _, _)) = removed {
            crate::connection::forget_client(client.id());
            self.items_changed(position as u32, 1, 0);
            self.emit_by_name::<()>("client-removed", &[&client]);
        }
    }

    pub(crate) async fn shutdown(&self) {
        if !self.imp().started.get() {
            self.imp().shutdown_done.set(true);
            return;
        }
        if self.imp().shutting_down.replace(true) {
            if self.imp().shutdown_done.get() {
                return;
            }
            let (tx, rx) = async_channel::bounded::<()>(1);
            self.imp().shutdown_waiters.borrow_mut().push(tx);
            let _ = rx.recv().await;
            return;
        }
        let client_ids: Vec<ClientId> = self.imp().clients.borrow().keys().copied().collect();
        // Ask every client to close at once: closing them one after the other would
        // multiply the waiting time by the number of accounts.
        futures::future::join_all(client_ids.iter().map(|id| {
            let id = *id;
            async move {
                let close_fut = std::pin::pin!(tdlib::functions::close(id));
                let timeout_fut = std::pin::pin!(glib::timeout_future(CLOSE_REQUEST_TIMEOUT));
                let _ = futures::future::select(close_fut, timeout_fut).await;
            }
        }))
        .await;
        let closed_deadline = Instant::now() + closed_wait(client_ids.len());
        while Instant::now() < closed_deadline {
            if client_ids
                .iter()
                .all(|id| self.imp().closed_clients.borrow().contains(id))
            {
                break;
            }
            glib::timeout_future(Duration::from_millis(10)).await;
        }

        self.imp().tdlib_stopping.store(true, Ordering::Release);
        let wake_id = client_ids.first().copied().unwrap_or(0);
        glib::spawn_future_local(async move {
            let _ = tdlib::functions::set_log_verbosity_level(0, wake_id).await;
        });
        if let Some(stopped_rx) = self.imp().tdlib_stopped.take() {
            let recv_fut = std::pin::pin!(stopped_rx.recv());
            let timeout_fut = std::pin::pin!(glib::timeout_future(RECEIVER_STOP_TIMEOUT));
            let _ = futures::future::select(recv_fut, timeout_fut).await;
        }
        glib::timeout_future(SHUTDOWN_SETTLE).await;
        self.imp().shutdown_done.set(true);
        self.imp().shutdown_waiters.borrow_mut().clear();
    }

    pub(crate) fn handle_update(&self, update: tdlib::enums::Update, id: ClientId) {
        // No borrow of the client list is held past this line: the handlers below emit
        // signals and may look clients up again.
        let Some(client) = self.client(id) else {
            return;
        };

        match update {
            tdlib::enums::Update::NotificationGroup(_)
            | tdlib::enums::Update::ActiveNotifications(_) => {
                match client.state().and_downcast::<model::ClientStateSession>() {
                    Some(session) => self.dispatch_notification_update(update, &session),
                    // The session does not exist yet: keep it for when it does.
                    None => client.handle_update(update),
                }
            }
            tdlib::enums::Update::AuthorizationState(ref state)
                if state.authorization_state == tdlib::enums::AuthorizationState::Closed =>
            {
                if self.imp().shutting_down.get() {
                    self.imp().closed_clients.borrow_mut().insert(client.id());
                    client.delete_database_if_logged_out();
                } else {
                    client.on_closed();
                }
            }
            update => client.handle_update(update),
        }
    }

    /// Turns a notification update of a logged in client into the manager's signals.
    pub(super) fn dispatch_notification_update(
        &self,
        update: tdlib::enums::Update,
        session: &model::ClientStateSession,
    ) {
        match update {
            tdlib::enums::Update::NotificationGroup(group) => {
                self.emit_by_name::<()>(
                    "update-notification-group",
                    &[&model::BoxedUpdateNotificationGroup(group), session],
                );
            }
            tdlib::enums::Update::ActiveNotifications(active) => {
                let ids = glib::StrV::from(
                    active
                        .groups
                        .iter()
                        .flat_map(|group| group.notifications.iter())
                        .map(|notification| notification.id.to_string())
                        .collect::<Vec<_>>(),
                );
                self.emit_by_name::<()>("active-notifications", &[&ids, session]);
            }
            _ => {}
        }
    }

    fn start_tdlib_thread(&self) {
        let (sender, receiver) = async_channel::unbounded();
        let (stopped_tx, stopped_rx) = async_channel::bounded::<()>(1);
        let stopping = self.imp().tdlib_stopping.clone();
        self.imp().tdlib_stopped.replace(Some(stopped_rx));

        let obj = self.downgrade();
        glib::spawn_future_local(deliver_in_order(receiver, move |update, client_id| {
            if let Some(obj) = obj.upgrade() {
                obj.handle_update(update, client_id);
            }
        }));
        spawn_receive_thread(sender, stopping, stopped_tx);
    }
}

/// How long `shutdown` waits for TDLib to answer a `close` request.
const CLOSE_REQUEST_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long `shutdown` waits for the receive thread to stop.
const RECEIVER_STOP_TIMEOUT: Duration = Duration::from_millis(2500);
/// The pause at the very end of `shutdown`.
const SHUTDOWN_SETTLE: Duration = Duration::from_millis(50);

/// How long `shutdown` waits for `clients` clients to report themselves closed: TDLib
/// flushes each account's database, so allow a little longer for every extra account.
fn closed_wait(clients: usize) -> Duration {
    Duration::from_millis(2500 + 500 * clients.saturating_sub(1).min(7) as u64)
}

/// The longest `shutdown` can take for `clients` clients; whatever waits for it (the
/// quit watchdog) must allow at least this.
pub(crate) fn shutdown_budget(clients: usize) -> Duration {
    CLOSE_REQUEST_TIMEOUT + closed_wait(clients) + RECEIVER_STOP_TIMEOUT + SHUTDOWN_SETTLE
}

/// Reads TDLib's output on its own thread and queues it, updates and answers alike,
/// in the order TDLib produced it (see [`deliver_in_order`]).
fn spawn_receive_thread(
    sender: async_channel::Sender<tdlib::Received>,
    stopping: Arc<AtomicBool>,
    stopped_tx: async_channel::Sender<()>,
) {
    thread::spawn(move || {
        let _stopped_tx = stopped_tx;
        while !stopping.load(Ordering::Acquire) {
            let Some(received) = tdlib::receive_in_order() else {
                continue;
            };
            if stopping.load(Ordering::Acquire) {
                if let tdlib::Received::Response(response) = received {
                    response.deliver();
                }
                break;
            }
            if let Err(e) = sender.try_send(received) {
                // Nothing reads the queue any more: answers still reach their requests.
                if let tdlib::Received::Response(response) = e.into_inner() {
                    response.deliver();
                }
            }
        }
    });
}

/// Handles TDLib's output on the main thread in TDLib's order: an answer reaches its
/// request only after every update TDLib sent before it was handled.
///
/// TDLib describes users, chats and messages in updates before an answer refers to
/// them by id (`getContacts` sends `updateUser` for each contact first), and the
/// session's lookups (`ClientStateSession::user` and friends) rely on that. Up to
/// 0.24.1 each update reached the main thread through a task of its own while an
/// answer woke its request directly, so the contact picker could get its answer
/// before the users it names and abort the app (New Secret Chat).
///
/// Answers are handed over here, so an update handler must never wait for one in a
/// nested main loop (`utils::block_on`): that answer would never arrive.
async fn deliver_in_order(
    receiver: async_channel::Receiver<tdlib::Received>,
    mut handle_update: impl FnMut(tdlib::enums::Update, ClientId),
) {
    let mut slice = Instant::now();
    while let Ok(received) = receiver.recv().await {
        match received {
            tdlib::Received::Update(update, client_id) => handle_update(update, client_id),
            tdlib::Received::Response(response) => response.deliver(),
        }
        // A burst (thousands of updates at login) still lets input, layout and painting
        // in between: resume at idle priority, below GTK's resize and redraw sources.
        if slice.elapsed() >= DELIVERY_SLICE {
            glib::timeout_future_with_priority(glib::Priority::DEFAULT_IDLE, Duration::ZERO)
                .await;
            slice = Instant::now();
        }
    }
}

/// How long [`deliver_in_order`] works through a burst before it lets the rest of the
/// main loop (input, layout, painting) run.
const DELIVERY_SLICE: Duration = Duration::from_millis(8);

/// This function analyzes the data directory.
///
/// First, it checks whether the directory exists. It will create it and return immediately if
/// it doesn't.
///
/// If the data directory exists, information about the sessions is gathered. This is reading the
/// recently used sessions file and checking the individual session's database directory.
fn analyze_data_dir() -> Result<Vec<model::DatabaseInfo>, anyhow::Error> {
    // The account databases live here: only the owner may enter (this also tightens a
    // directory an older version created with the default umask).
    utils::ensure_private_dir(utils::data_dir()).map_err(anyhow::Error::msg)?;

    // All directories with the result of reading the session info file.
    let database_infos = fs::read_dir(utils::data_dir())?
        // Remove entries with error
        .filter_map(|res| res.ok())
        // Only consider directories.
        .filter(|entry| entry.path().is_dir())
        // Only consider directories with a "*.binlog" file
        .filter_map(|entry| {
            if entry.path().join("td.binlog").is_file() {
                return Some((entry, false));
            } else if entry.path().join("td_test.binlog").is_file() {
                return Some((entry, true));
            }
            None
        })
        .filter_map(|(entry, use_test_dc)| {
            // A directory name that is not valid unicode cannot be an account of ours.
            Some(model::DatabaseInfo {
                directory_base_name: entry.file_name().to_str()?.to_owned(),
                use_test_dc,
            })
        })
        .collect::<Vec<_>>();

    Ok(database_infos)
}

/// This function generates a new database directory name based on the current UNIX system time
/// (e.g. db1638487692420). In the very unlikely case that a name is already taken it tries to
/// append a number at the end.
fn generate_database_dir_base_name() -> String {
    let database_dir_base_name = format!(
        "db{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    );

    // Just to be sure!
    if utils::data_dir().join(&database_dir_base_name).exists() {
        (2..)
            .map(|count| format!("{database_dir_base_name}_{count}"))
            .find(|alternative_base_name| !utils::data_dir().join(alternative_base_name).exists())
            .unwrap_or_default()
    } else {
        database_dir_base_name
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    /// A new TDLib client sends updateOption (version, commit_hash) and
    /// updateAuthorizationState before it answers its first request; the answer must
    /// reach the request only after those updates were handled.
    #[test]
    fn an_answer_waits_for_the_updates_sent_before_it() {
        let ctx = glib::MainContext::new();
        ctx.block_on(async {
            let (sender, receiver) = async_channel::unbounded();
            let (stopped_tx, stopped_rx) = async_channel::bounded::<()>(1);
            let stopping = Arc::new(AtomicBool::new(false));
            let seen = Rc::new(RefCell::new(Vec::<String>::new()));
            let log = seen.clone();
            glib::spawn_future_local(deliver_in_order(receiver, move |update, _| {
                log.borrow_mut().push(match update {
                    tdlib::enums::Update::AuthorizationState(state)
                        if state.authorization_state == tdlib::enums::AuthorizationState::Closed =>
                    {
                        "authorization closed".into()
                    }
                    tdlib::enums::Update::AuthorizationState(_) => "authorization state".into(),
                    tdlib::enums::Update::Option(option) => format!("option {}", option.name),
                    _ => "other".into(),
                });
            }));
            spawn_receive_thread(sender, stopping.clone(), stopped_tx);

            let client_id = tdlib::create_client();
            let version = tdlib::functions::get_option("version".into(), client_id).await;
            let seen_at_answer = seen.borrow().clone();
            assert!(version.is_ok(), "getOption failed: {version:?}");
            for expected in ["option version", "authorization state"] {
                assert!(
                    seen_at_answer.iter().any(|s| s == expected),
                    "the answer arrived before \"{expected}\": {seen_at_answer:?}"
                );
            }

            let _ = tdlib::functions::close(client_id).await;
            // TDLib frees a client only after authorizationStateClosed: a process that exits
            // while its threads still close the client can abort after every test passed.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !seen.borrow().iter().any(|s| s == "authorization closed")
                && std::time::Instant::now() < deadline
            {
                glib::timeout_future(std::time::Duration::from_millis(20)).await;
            }
            assert!(
                seen.borrow().iter().any(|s| s == "authorization closed"),
                "TDLib never reported the client closed: {:?}",
                seen.borrow()
            );
            stopping.store(true, Ordering::Release);
            // The thread notices within one receive timeout (2 s).
            let _ = stopped_rx.recv().await;
        });
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;

    #[test]
    fn the_budget_covers_every_stage_and_grows_with_accounts() {
        assert!(shutdown_budget(1) >= CLOSE_REQUEST_TIMEOUT + closed_wait(1) + RECEIVER_STOP_TIMEOUT);
        assert!(shutdown_budget(4) > shutdown_budget(1));
        // Many accounts are capped, never unbounded.
        assert_eq!(shutdown_budget(50), shutdown_budget(8));
        assert_eq!(closed_wait(0), closed_wait(1));
    }
}

mod search_and_topics;
mod selection_and_export;

use std::cell::Cell;
use std::cell::OnceCell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::OnceLock;

use adw::prelude::*;
use adw::subclass::prelude::*;
use futures::Future;
use gettextrs::gettext;
use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::CompositeTemplate;


use crate::ai_local;
use crate::expressions;
use crate::i18n::gettext_f;
use crate::model;
use crate::strings;
use crate::ui;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/chat_history.ui")]
    pub(crate) struct ChatHistory {
        pub(super) chat: glib::WeakRef<model::Chat>,
        pub(super) chat_handlers: RefCell<Vec<glib::SignalHandlerId>>,
        pub(super) supergroup_forum_handler:
            RefCell<Option<(glib::WeakRef<model::Supergroup>, glib::SignalHandlerId)>>,
        pub(super) model: RefCell<Option<model::ChatHistoryModel>>,
        pub(super) message_menu: OnceCell<(gtk::PopoverMenu, gtk::Box)>,
        pub(super) is_auto_scrolling: Cell<bool>,
        pub(super) auto_scroll_seq: Cell<u64>,
        pub(super) last_scroll_value: Cell<f64>,
        pub(super) smooth_scroll_active: Cell<bool>,
        pub(super) smooth_scroll_target: Cell<f64>,
        pub(super) smooth_scroll_last_val: Cell<f64>,
        pub(super) smooth_scroll_last_upper: Cell<f64>,
        pub(super) smooth_scroll_last_time_us: Cell<i64>,
        pub(super) smooth_scroll_tick_id: RefCell<Option<gtk::TickCallbackId>>,
        pub(super) is_loading_messages: Cell<bool>,
        pub(super) sticky: Cell<bool>,
        pub(super) wide_layout: Cell<bool>,
        pub(super) last_allocated_width: Cell<i32>,
        pub(super) bubble_max_width: Cell<i32>,
        pub(super) viewed_message_ids: RefCell<HashSet<i64>>,
        pub(super) viewed_message_ids_changed: Cell<bool>,
        pub(super) view_messages_scheduled: Cell<bool>,
        pub(super) window_active_handler:
            RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>,
        pub(super) pinned_message_id: Cell<i64>,
        pub(super) pinned_seq: Cell<u64>,
        pub(super) search_seq: Cell<u64>,
        pub(super) jump_seq: Cell<u64>,
        pub(super) pending_jump_message_id: Cell<i64>,
        pub(super) pending_highlight_id: Cell<i64>,
        pub(super) settings: OnceCell<utils::PaperPlaneSettings>,
        pub(super) search_query: RefCell<String>,
        pub(super) search_results: RefCell<Vec<i64>>,
        pub(super) search_index: Cell<usize>,
        pub(super) search_total_count: Cell<i32>,
        pub(super) search_next_from_id: Cell<i64>,
        pub(super) search_loading_more: Cell<bool>,
        pub(super) selection_mode: Cell<bool>,
        pub(super) selected_message_ids: RefCell<HashSet<i64>>,
        pub(super) topics_seq: Cell<u64>,
        pub(super) active_thread_id: Cell<i64>,
        pub(super) active_topic_name: RefCell<String>,
        pub(super) active_topic_is_closed: Cell<bool>,
        pub(super) active_topic_is_pinned: Cell<bool>,
        /// Listed forum topics: thread id, its button and its unread badge.
        pub(super) topic_buttons: RefCell<Vec<(i64, gtk::ToggleButton, gtk::Label)>>,
        /// Active cursor-anchored right-click context menu for the topics pane.
        pub(super) topic_context_popover: RefCell<Option<gtk::Popover>>,
        /// The topic last selected in each forum during this run (chat id -> thread id).
        pub(super) last_topics: RefCell<HashMap<i64, i64>>,
        pub(super) topics_narrow: Cell<bool>,
        /// Message IDs whose Option 1 inline thread spine is currently expanded.
        pub(super) expanded_threads: RefCell<HashSet<i64>>,
        /// Monotonic counter bumped when a reply arrives or a thread expands/collapses.
        pub(super) thread_state_rev: Cell<u64>,
        #[template_child]
        pub(super) chat_toolbar_view: TemplateChild<adw::ToolbarView>,
        #[template_child]
        pub(super) window_title: TemplateChild<adw::WindowTitle>,
        #[template_child]
        pub(super) voice_call_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) video_call_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) group_call_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) secret_e2ee_badge: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) secret_ttl_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) forum_topics_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub(super) forum_topics_panel: TemplateChild<gtk::Box>,
        /// Frosts the topic list over a chat's own background; it is what
        /// moves between the bar and the side.
        #[template_child]
        pub(super) forum_topics_frost: TemplateChild<ui::FrostBin>,
        #[template_child]
        pub(super) forum_topics_scroller: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub(super) forum_topics_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) selection_bar_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub(super) selection_count_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) selection_forward_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) selection_copy_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) selection_export_md_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) selection_delete_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) selection_cancel_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) search_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) topics_toggle_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) search_bar: TemplateChild<gtk::SearchBar>,
        #[template_child]
        pub(super) search_entry: TemplateChild<gtk::SearchEntry>,
        #[template_child]
        pub(super) search_filter_dropdown: TemplateChild<gtk::DropDown>,
        #[template_child]
        pub(super) search_status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) search_prev_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) search_next_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) pinned_banner_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub(super) pinned_banner_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) pinned_message_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) unpin_banner_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) topics_split: TemplateChild<adw::OverlaySplitView>,
        #[template_child]
        pub(super) effect_overlay_layer: TemplateChild<gtk::Fixed>,
        #[template_child]
        pub(super) scroll_to_bottom_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub(super) background: TemplateChild<ui::Background>,
        #[template_child]
        pub(super) scrolled_window: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub(super) list_view: TemplateChild<gtk::ListView>,
        #[template_child]
        pub(super) search_clamp: TemplateChild<adw::Clamp>,
        #[template_child]
        pub(super) history_clamp: TemplateChild<adw::ClampScrollable>,
        #[template_child]
        pub(super) composer_clamp: TemplateChild<adw::Clamp>,
        #[template_child]
        pub(super) chat_action_bar: TemplateChild<ui::ChatActionBar>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ChatHistory {
        const NAME: &'static str = "PaplChatHistory";
        type Type = super::ChatHistory;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();

            klass.install_action("chat-history.view-info", None, move |widget, _, _| {
                widget.open_info_dialog();
            });
            klass.install_action("chat-history.new-topic", None, move |widget, _, _| {
                widget.show_new_topic_dialog();
            });
            klass.install_action("chat-history.toggle-topics-panel", None, move |widget, _, _| {
                widget.toggle_forum_topics_panel();
            });
            klass.install_action("chat-history.enable-topics", None, move |widget, _, _| {
                widget.confirm_enable_group_topics();
            });
            klass.install_action("chat-history.toggle-auto-translate", None, move |widget, _, _| {
                widget.toggle_auto_translate_chat();
            });
            klass.install_action("chat-history.set-wallpaper", None, move |widget, _, _| {
                widget.open_chat_wallpaper_dialog();
            });
            klass.add_binding_action(
                gdk::Key::f,
                gdk::ModifierType::CONTROL_MASK,
                "chat-history.toggle-search",
            );
            klass.install_action("chat-history.toggle-search", None, move |widget, _, _| {
                widget.toggle_search();
            });
            klass.add_binding_action(
                gdk::Key::g,
                gdk::ModifierType::CONTROL_MASK,
                "chat-history.jump-to-date",
            );
            klass.install_action("chat-history.jump-to-date", None, move |widget, _, _| {
                widget.show_jump_to_date_dialog();
            });
            klass.install_action("chat-history.jump-first-unread", None, move |widget, _, _| {
                widget.jump_to_first_unread();
            });
            klass.install_action("chat-history.toggle-selection", None, move |widget, _, _| {
                if widget.is_selection_mode() {
                    widget.exit_selection_mode();
                } else {
                    widget.enter_selection_with(&[]);
                }
            });
            klass.install_action("chat-history.thread-digest", None, move |widget, _, _| {
                widget.show_thread_digest_dialog();
            });
            klass.install_action_async(
                "chat-history.export-markdown",
                None,
                |widget, _, _| async move {
                    widget.export_transcript(false, false).await;
                },
            );
            klass.install_action_async(
                "chat-history.export-json",
                None,
                |widget, _, _| async move {
                    widget.export_transcript(true, false).await;
                },
            );
            klass.install_action("chat-history.scroll-down", None, move |widget, _, _| {
                // Jump to Latest also stops a jump still on its way.
                let imp = widget.imp();
                imp.jump_seq.set(imp.jump_seq.get().wrapping_add(1));
                widget.scroll_down();
            });
            klass.install_action(
                "chat-history.scroll-to-message",
                Some(glib::VariantTy::INT64),
                move |widget, _, variant| {
                    if let Some(message_id) = variant.and_then(|v| v.get::<i64>()) {
                        widget.scroll_to_message(message_id);
                    }
                },
            );
            klass.install_action(
                "chat-history.reply",
                Some(glib::VariantTy::INT64),
                move |widget, _, variant| {
                    if let Some(message_id) = variant.and_then(|v| v.get::<i64>()) {
                        widget.imp().chat_action_bar.reply_to_message_id(message_id);
                    }
                },
            );
            klass.install_action(
                "chat-history.edit",
                Some(glib::VariantTy::INT64),
                move |widget, _, variant| {
                    if let Some(message_id) = variant.and_then(|v| v.get::<i64>()) {
                        widget.imp().chat_action_bar.edit_message_id(message_id);
                    }
                },
            );
            klass.install_action("chat-history.close-secret-chat", None, move |widget, _, _| {
                widget.confirm_close_secret_chat();
            });
            klass.install_action_async(
                "chat-history.leave-chat",
                None,
                |widget, _, _| async move {
                    widget.show_leave_chat_dialog().await;
                },
            );
            klass.install_action(
                "chat-history.open-thread",
                Some(glib::VariantTy::INT64),
                move |widget, _, variant| {
                    if let Some(message_id) = variant.and_then(|v| v.get::<i64>()) {
                        widget.open_message_thread(message_id);
                    }
                },
            );
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for ChatHistory {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![
                    glib::ParamSpecObject::builder::<model::Chat>("chat")
                        .explicit_notify()
                        .build(),
                    glib::ParamSpecBoolean::builder("sticky")
                        .default_value(true)
                        .read_only()
                        .build(),
                    glib::ParamSpecInt::builder("bubble-max-width")
                        .minimum(320)
                        .maximum(2000)
                        .default_value(580)
                        .read_only()
                        .build(),
                    glib::ParamSpecUInt64::builder("thread-state-rev")
                        .default_value(0)
                        .read_only()
                        .build(),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            let obj = self.obj();

            match pspec.name() {
                "chat" => {
                    let chat = value.get().unwrap();
                    obj.set_chat(chat);
                }
                "sticky" => obj.set_sticky(value.get().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            let obj = self.obj();

            match pspec.name() {
                "chat" => obj.chat().to_value(),
                "sticky" => obj.sticky().to_value(),
                "bubble-max-width" => obj.bubble_max_width().to_value(),
                "thread-state-rev" => self.thread_state_rev.get().to_value(),
                _ => unimplemented!(),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();
            self.sticky.set(true);
            self.bubble_max_width.set(580);
            self.wide_layout.set(true);

            let obj = self.obj();
            obj.notify("sticky");

            obj.setup_expressions();
            glib::timeout_add_seconds_local(
                60,
                clone!(@weak obj => @default-return glib::ControlFlow::Break, move || {
                    obj.refresh_header_subtitle();
                    glib::ControlFlow::Continue
                }),
            );
            self.search_bar.connect_entry(&*self.search_entry);

            self.search_bar
                .connect_search_mode_enabled_notify(clone!(@weak obj => move |bar| {
                    if bar.is_search_mode() {
                        obj.imp().search_entry.grab_focus();
                    } else {
                        obj.clear_search_state();
                    }
                }));

            let filter_model = gtk::StringList::new(&[
                &gettext("All"),
                &gettext("Photos"),
                &gettext("Videos"),
                &gettext("Files"),
                &gettext("Links"),
                &gettext("Voice"),
            ]);
            self.search_filter_dropdown.set_model(Some(&filter_model));
            self.search_filter_dropdown.set_selected(0);
            self.search_filter_dropdown
                .connect_selected_notify(clone!(@weak obj => move |_| {
                    let q = obj.imp().search_entry.text().to_string();
                    obj.perform_in_chat_search(q);
                }));
            self.search_entry
                .connect_search_changed(clone!(@weak obj => move |entry| {
                    obj.perform_in_chat_search(entry.text().to_string());
                }));

            self.search_entry
                .connect_activate(clone!(@weak obj => move |_| {
                    obj.step_search_match(true);
                }));

            self.search_prev_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.step_search_match(true);
                }));

            self.search_next_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.step_search_match(false);
                }));

            self.pinned_banner_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    let msg_id = obj.imp().pinned_message_id.get();
                    if msg_id != 0 {
                        obj.scroll_to_message(msg_id);
                    }
                }));

            self.unpin_banner_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.unpin_current_banner_message();
                }));

            self.selection_cancel_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.exit_selection_mode();
                }));
            self.secret_ttl_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.show_secret_ttl_dialog();
                }));
            self.selection_forward_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.batch_forward_selected();
                }));
            self.selection_copy_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.batch_copy_selected();
                }));
            self.selection_export_md_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    utils::spawn(clone!(@weak obj => async move {
                        obj.export_transcript(false, true).await;
                    }));
                }));
            self.selection_delete_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.batch_delete_selected();
                }));

            self.voice_call_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.start_private_call(false);
                }));
            self.video_call_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.start_private_call(true);
                }));
            self.group_call_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.open_group_call();
                }));

            // Right-clicking empty topics panel or top bar space opens a cursor-anchored
            // context menu with New Topic and layout controls (zero fixed bottom buttons).
            let panel_rclick = gtk::GestureClick::builder().button(3).build();
            panel_rclick.connect_released(clone!(@weak obj => move |gesture, _, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                let panel = obj.imp().forum_topics_panel.get();
                obj.show_topic_context_menu(&panel, x, y, None);
            }));
            self.forum_topics_panel.add_controller(panel_rclick);

            let scroller_rclick = gtk::GestureClick::builder().button(3).build();
            scroller_rclick.connect_released(clone!(@weak obj => move |gesture, _, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                let scroller = obj.imp().forum_topics_scroller.get();
                obj.show_topic_context_menu(&scroller, x, y, None);
            }));
            self.forum_topics_scroller.add_controller(scroller_rclick);

            let esc_ctrl = gtk::EventControllerKey::new();
            esc_ctrl.connect_key_pressed(clone!(@weak obj => @default-return glib::Propagation::Proceed, move |_, key, _, _| {
                if key == gdk::Key::Escape && obj.is_selection_mode() {
                    obj.exit_selection_mode();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }));
            obj.add_controller(esc_ctrl);

            // Wide desktop layout binding (#347 / PR #234) — default fluid full-width
            let settings = utils::PaperPlaneSettings::default();
            obj.apply_wide_layout(utils::setting_bool("wide-chat-layout", true));
            if utils::has_setting_key(&settings, "wide-chat-layout") {
                settings.connect_changed(
                    Some("wide-chat-layout"),
                    clone!(@weak obj => move |s, _| {
                        obj.apply_wide_layout(s.boolean("wide-chat-layout"));
                    }),
                );
            }
            if utils::has_setting_key(&settings, "forum-topics-layout") {
                settings.connect_changed(
                    Some("forum-topics-layout"),
                    clone!(@weak obj => move |_, _| {
                        obj.apply_forum_topics_layout();
                    }),
                );
            }
            if utils::has_setting_key(&settings, "ghost-mode") {
                settings.connect_changed(
                    Some("ghost-mode"),
                    clone!(@weak obj => move |s, _| {
                        if !s.boolean("ghost-mode") && !obj.imp().viewed_message_ids.borrow().is_empty() {
                            obj.imp().viewed_message_ids_changed.set(true);
                            obj.schedule_view_messages();
                        }
                    }),
                );
            }
            let _ = self.settings.set(settings);

            self.chat_toolbar_view
                .connect_top_bar_height_notify(clone!(@weak obj => move |_| {
                    obj.sync_toolbar_insets();
                }));
            self.chat_toolbar_view
                .connect_bottom_bar_height_notify(clone!(@weak obj => move |_| {
                    obj.sync_toolbar_insets();
                }));
            obj.sync_toolbar_insets();

            // Clicking or right-clicking the chat header title opens Profile / Chat Info.
            self.window_title.set_cursor_from_name(Some("pointer"));
            self.window_title
                .set_tooltip_text(Some(&gettext("Click to view profile or chat info")));
            let title_lclick = gtk::GestureClick::builder().button(1).build();
            title_lclick.connect_released(clone!(@weak obj => move |gesture, _, _, _| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                obj.open_info_dialog();
            }));
            self.window_title.add_controller(title_lclick);

            let title_rclick = gtk::GestureClick::builder().button(3).build();
            title_rclick.connect_released(clone!(@weak obj => move |gesture, _, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                obj.show_header_context_menu(x, y);
            }));
            self.window_title.add_controller(title_rclick);

            // Drag-and-drop files/images directly onto chat history
            let drop_target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
            drop_target.connect_enter(clone!(@weak obj => @default-return gdk::DragAction::COPY, move |_, _, _| {
                obj.imp().background.add_css_class("drop-target-active");
                gdk::DragAction::COPY
            }));
            drop_target.connect_leave(clone!(@weak obj => move |_| {
                obj.imp().background.remove_css_class("drop-target-active");
            }));
            drop_target.connect_drop(clone!(@weak obj => @default-return false, move |_, value, _, _| {
                obj.imp().background.remove_css_class("drop-target-active");
                let Ok(file_list) = value.get::<gdk::FileList>() else {
                    return false;
                };
                let mut opened = false;
                for file in file_list.files() {
                    if let Some(path) = file.path().and_then(|p| p.to_str().map(str::to_owned)) {
                        obj.imp().chat_action_bar.open_send_media_for_path(path);
                        opened = true;
                        break;
                    }
                }
                opened
            }));
            self.background.add_controller(drop_target);

            // Frame-clock smooth scrolling for mouse wheels while preserving
            // GTK4's native 1:1 kinetic scrolling for touchpads and touchscreens.
            let wheel_scroll =
                gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
            wheel_scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
            wheel_scroll.connect_scroll(clone!(
                @weak obj => @default-return glib::Propagation::Proceed,
                move |ctrl, _dx, dy| obj.handle_smooth_wheel_scroll(ctrl, dy)
            ));
            self.scrolled_window.add_controller(wheel_scroll);

            let adj = self.list_view.vadjustment().unwrap();
            adj.connect_value_changed(clone!(@weak obj => move |adj| {
                obj.view_messages();

                let imp = obj.imp();
                let val = adj.value();
                let prev_val = imp.last_scroll_value.replace(val);
                let dist_from_bottom = (adj.upper() - (val + adj.page_size())).max(0.0);

                // If the user scrolled upward at all, cancel auto-scroll immediately so
                // the Jump-to-Latest button always reveals cleanly.
                if imp.is_auto_scrolling.get() {
                    if val + 1.0 < prev_val || dist_from_bottom <= 4.0 {
                        imp.is_auto_scrolling.set(false);
                    } else {
                        return;
                    }
                }

                if imp.is_loading_messages.get() {
                    return;
                }

                obj.update_sticky_from_adjustment();

                let has_newer = imp
                    .model
                    .borrow()
                    .as_ref()
                    .is_some_and(model::ChatHistoryModel::has_unloaded_newer);

                if has_newer && adj.value() + adj.page_size() >= adj.upper() - adj.page_size() * 1.2 {
                    if let Some(model) = imp.model.borrow().clone() {
                        imp.is_loading_messages.set(true);
                        utils::spawn(clone!(@weak obj, @weak model => async move {
                            let _ = model.load_newer_messages(25).await;
                            obj.imp().is_loading_messages.set(false);
                            obj.update_sticky_from_adjustment();
                        }));
                        return;
                    }
                }

                if adj.value() >= adj.page_size() * 2.0 && adj.upper() > adj.page_size() * 2.0 {
                    return;
                }

                let model_opt = imp.model.borrow().clone();
                if let Some(model) = model_opt {
                    imp.is_loading_messages.set(true);

                    utils::spawn(clone!(@weak obj, @weak model => async move {
                        if let Err(model::ChatHistoryError::Tdlib(e)) =
                            model.load_older_messages(20).await
                        {
                            log::warn!("Couldn't load more chat messages: {:?}", e);
                        }
                        obj.imp().is_loading_messages.set(false);
                        obj.update_sticky_from_adjustment();
                    }));
                }
            }));

            adj.connect_upper_notify(clone!(@weak obj => move |_| {
                if obj.sticky() || obj.imp().is_auto_scrolling.get() {
                    obj.snap_to_bottom_immediately();
                } else {
                    obj.update_sticky_from_adjustment();
                }
            }));

            adj.connect_page_size_notify(clone!(@weak obj => move |_| {
                if obj.sticky() {
                    obj.snap_to_bottom_immediately();
                } else {
                    obj.update_sticky_from_adjustment();
                }
            }));

            obj.refresh_topic_actions();
        }

        fn dispose(&self) {
            self.obj().cancel_smooth_scroll();
            if let Some(popover) = self.topic_context_popover.take() {
                popover.popdown();
                popover.unparent();
            }
            if let Some((weak_sg, handler_id)) = self.supergroup_forum_handler.take() {
                if let Some(sg) = weak_sg.upgrade() {
                    sg.disconnect(handler_id);
                }
            }
            if let Some(chat) = self.obj().chat() {
                for handler_id in self.chat_handlers.borrow_mut().drain(..) {
                    chat.disconnect(handler_id);
                }
                perform_chat_action(&chat, tdlib::functions::close_chat);
            }
        }
    }

    impl WidgetImpl for ChatHistory {
        fn map(&self) {
            self.parent_map();
            self.obj().sync_bubble_width_for_allocation();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            // AdwBin uses GtkBinLayout, so WidgetImpl::size_allocate is skipped by GTK4;
            // observe actual allocated width on snapshot and sync responsive bubble cap.
            self.obj().sync_bubble_width_for_allocation();
            self.parent_snapshot(snapshot);
        }

        fn root(&self) {
            self.parent_root();

            let obj = self.obj();
            if let Some(window) = obj.parent_window() {
                let handler_id = window.connect_is_active_notify(clone!(@weak obj => move |win| {
                    if win.is_active() && !obj.imp().viewed_message_ids.borrow().is_empty() {
                        obj.imp().viewed_message_ids_changed.set(true);
                        obj.schedule_view_messages();
                    }
                }));
                self.window_active_handler
                    .replace(Some((window.downgrade(), handler_id)));
            }
        }

        fn unroot(&self) {
            if let Some((weak_win, handler_id)) = self.window_active_handler.take() {
                if let Some(window) = weak_win.upgrade() {
                    window.disconnect(handler_id);
                }
            }
            self.parent_unroot();
        }

        fn direction_changed(&self, previous_direction: gtk::TextDirection) {
            let obj = self.obj();

            if obj.direction() == previous_direction {
                return;
            }

            if let Some((menu, _)) = self.message_menu.get() {
                menu.set_halign(if obj.direction() == gtk::TextDirection::Rtl {
                    gtk::Align::End
                } else {
                    gtk::Align::Start
                });
            }
        }
    }

    impl BinImpl for ChatHistory {}
}

glib::wrapper! {
    pub(crate) struct ChatHistory(ObjectSubclass<imp::ChatHistory>)
        @extends gtk::Widget, adw::Bin;
}

impl Default for ChatHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl ChatHistory {
    pub(crate) fn new() -> Self {
        glib::Object::new()
    }

    pub(super) fn setup_expressions(&self) {
        let chat_expression = Self::this_expression("chat");

        // Chat title
        expressions::chat_display_name(&chat_expression).bind(
            &*self.imp().window_title,
            "title",
            Some(self),
        );
    }


    pub(super) fn refresh_header_subtitle(&self) {
        let imp = self.imp();
        let Some(chat) = self.chat() else {
            imp.window_title.set_subtitle("");
            return;
        };
        if chat.is_own_chat() {
            imp.window_title.set_subtitle(&gettext("Cloud notes & saved items"));
            return;
        }
        let sub = match chat.chat_type() {
            model::ChatType::Private(user) => {
                if matches!(user.user_type().0, tdlib::enums::UserType::Bot(_)) {
                    gettext("bot")
                } else {
                    strings::user_status(&user.status().0)
                }
            }
            model::ChatType::Secret(sec) => {
                format!("🔒 {}", strings::user_status(&sec.user_().status().0))
            }
            model::ChatType::BasicGroup(bg) => {
                format!("{} members", bg.member_count())
            }
            model::ChatType::Supergroup(sg) => {
                let count = sg.member_count();
                if sg.is_channel() {
                    if count > 0 {
                        format!("{count} subscribers")
                    } else {
                        gettext("channel")
                    }
                } else if sg.is_forum() {
                    format!("{count} members · forum")
                } else if count > 0 {
                    format!("{count} members")
                } else {
                    String::new()
                }
            }
        };
        imp.window_title.set_subtitle(&sub);
    }

    pub(super) fn jump_to_first_unread(&self) {
        let Some(chat) = self.chat() else {
            return;
        };
        let anchor = chat.last_read_inbox_message_id();
        if anchor != 0 {
            self.scroll_to_message(anchor);
        } else {
            utils::show_toast(self, gettext("All messages in this chat are read"));
        }
    }

    pub(super) fn show_jump_to_date_dialog(&self) {
        let Some(win) = self.parent_window() else {
            return;
        };
        let Some(chat) = self.chat() else {
            return;
        };

        let dialog = adw::Window::builder()
            .title(gettext("Jump to Date"))
            .modal(true)
            .transient_for(&win)
            .default_width(340)
            .build();
        crate::theme::mark_reading_surface(&dialog);

        let tv = adw::ToolbarView::new();
        let hb = adw::HeaderBar::new();
        let jump_btn = gtk::Button::builder()
            .label(gettext("_Jump"))
            .use_underline(true)
            .build();
        jump_btn.add_css_class("suggested-action");
        hb.pack_end(&jump_btn);
        tv.add_top_bar(&hb);

        let vbox = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .margin_top(12)
            .margin_bottom(14)
            .margin_start(14)
            .margin_end(14)
            .build();

        let calendar = gtk::Calendar::new();
        vbox.append(&calendar);

        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        jump_btn.connect_clicked(clone!(@weak self as obj, @weak dialog, @weak calendar => move |_| {
            let dt = calendar.date();
            let end_of_day = glib::DateTime::from_local(
                dt.year(),
                dt.month(),
                dt.day_of_month(),
                23,
                59,
                59.0,
            )
            .unwrap_or(dt);
            let ts = end_of_day.to_unix() as i32;
            dialog.close();
            utils::spawn(clone!(@weak obj => async move {
                match tdlib::functions::get_chat_message_by_date(chat_id, ts, client_id).await {
                    Ok(tdlib::enums::Message::Message(m)) => {
                        obj.scroll_to_message(m.id);
                    }
                    Err(_) => {
                        utils::show_toast(&obj, gettext("No messages found on or before that date"));
                    }
                }
            }));
        }));

        tv.set_content(Some(&vbox));
        dialog.set_content(Some(&tv));
        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.connect_key_pressed(clone!(@weak dialog => @default-return glib::Propagation::Proceed, move |_, key, _, _| {
            if key == gdk::Key::Escape {
                dialog.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }));
        dialog.add_controller(key_ctrl);
        dialog.present();
    }

    pub(crate) fn effect_overlay_layer(&self) -> gtk::Fixed {
        self.imp().effect_overlay_layer.get()
    }

    pub(super) fn sync_toolbar_insets(&self) {
        let imp = self.imp();
        let top_h = imp.chat_toolbar_view.top_bar_height();
        let bottom_h = imp.chat_toolbar_view.bottom_bar_height();
        let in_side = imp.topics_split.sidebar().as_ref()
            == Some(imp.forum_topics_frost.upcast_ref::<gtk::Widget>());

        // Keep topic rows clear of the floating header & composer while the
        // solid topics sidebar pane extends seamlessly behind both bars.
        let (topics_top, topics_bottom) = if in_side {
            (top_h, bottom_h)
        } else {
            (0, 0)
        };
        if imp.forum_topics_scroller.margin_top() != topics_top {
            imp.forum_topics_scroller.set_margin_top(topics_top);
        }
        if imp.forum_topics_scroller.margin_bottom() != topics_bottom {
            imp.forum_topics_scroller.set_margin_bottom(topics_bottom);
        }

        if imp.scrolled_window.margin_top() != top_h {
            imp.scrolled_window.set_margin_top(top_h);
        }
        if imp.scrolled_window.margin_bottom() != bottom_h {
            imp.scrolled_window.set_margin_bottom(bottom_h);
        }
        let fab_bottom = bottom_h + 14;
        if imp.scroll_to_bottom_revealer.margin_bottom() != fab_bottom {
            imp.scroll_to_bottom_revealer.set_margin_bottom(fab_bottom);
        }
    }

    pub(super) fn show_header_context_menu(&self, x: f64, y: f64) {
        let Some(chat) = self.chat() else {
            return;
        };
        let anchor = self.imp().window_title.get();
        let popover = gtk::Popover::builder()
            .has_arrow(false)
            .autohide(true)
            .css_classes(["menu"])
            .build();
        let menu_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .margin_top(4)
            .margin_bottom(4)
            .margin_start(4)
            .margin_end(4)
            .build();

        let make_item = |label: &str| {
            let btn = gtk::Button::builder().halign(gtk::Align::Fill).build();
            btn.add_css_class("flat");
            let lbl = gtk::Label::builder().label(label).xalign(0.0).build();
            btn.set_child(Some(&lbl));
            btn
        };

        let info_label = match chat.chat_type() {
            model::ChatType::Private(_) | model::ChatType::Secret(_) => gettext("View Profile"),
            _ => gettext("View Group / Channel Info"),
        };
        let info_btn = make_item(&info_label);
        info_btn.connect_clicked(clone!(@weak self as obj, @weak popover => move |_| {
            popover.popdown();
            obj.open_info_dialog();
        }));
        menu_box.append(&info_btn);

        let search_btn = make_item(&gettext("Search in Chat"));
        search_btn.connect_clicked(clone!(@weak self as obj, @weak popover => move |_| {
            popover.popdown();
            obj.toggle_search();
        }));
        menu_box.append(&search_btn);

        popover.set_child(Some(&menu_box));
        popover.set_parent(&anchor);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.connect_closed(|p| {
            p.unparent();
        });
        popover.popup();
    }

    pub(super) fn open_info_dialog(&self) {
        if let Some(chat) = self.chat() {
            ui::ChatInfoWindow::new(&self.parent_window(), &chat).present();
        }
    }

    pub(super) async fn show_leave_chat_dialog(&self) {
        if let Some(chat) = self.chat() {
            let dialog = adw::MessageDialog::new(
                Some(&self.parent_window().unwrap()),
                Some(&gettext("Leave chat?")),
                Some(&gettext("Do you want to leave this chat?")),
            );
            dialog.add_responses(&[("no", &gettext("_No")), ("yes", &gettext("_Yes"))]);
            dialog.set_default_response(Some("no"));
            dialog.set_close_response("no");
            dialog.set_response_appearance("yes", adw::ResponseAppearance::Destructive);

            if dialog.choose_future().await == "yes" {
                match tdlib::functions::leave_chat(chat.id(), chat.session_().client_().id()).await
                {
                    Ok(_) => {
                        // Unselect recently left chat
                        utils::ancestor::<_, ui::Sidebar>(self)
                            .set_selected_chat(Option::<model::Chat>::None);
                    }
                    Err(e) => log::warn!("Failed to leave chat: {:?}", e),
                }
            }
        }
    }

    pub(super) fn parent_window(&self) -> Option<gtk::Window> {
        self.root()?.downcast().ok()
    }

    pub(super) fn request_sponsored_message(&self, chat: &model::Chat, list: &gio::ListStore) {
        utils::spawn(clone!(@weak chat, @weak list => async move {
            match model::SponsoredMessage::request(&chat).await {
                Ok(sponsored_message) => {
                    if let Some(sponsored_message) = sponsored_message {
                        list.append(&sponsored_message);
                    }
                }
                Err(e) => {
                    if e.code != 404 {
                        log::warn!("Failed to request a SponsoredMessage: {:?}", e);
                    }
                }
            }
        }));
    }

    pub(crate) fn add_to_viewed_message_ids(&self, message_id: i64) {
        let imp = self.imp();
        if imp.viewed_message_ids.borrow_mut().insert(message_id) {
            imp.viewed_message_ids_changed.set(true);
            self.schedule_view_messages();
        }
    }

    pub(crate) fn remove_from_viewed_message_ids(&self, message_id: i64) {
        let imp = self.imp();
        if imp.viewed_message_ids.borrow_mut().remove(&message_id) {
            imp.viewed_message_ids_changed.set(true);
        }
    }

    pub(super) fn schedule_view_messages(&self) {
        let imp = self.imp();
        if imp.view_messages_scheduled.replace(true) {
            return;
        }

        glib::idle_add_local_once(clone!(@weak self as obj => move || {
            obj.imp().view_messages_scheduled.set(false);
            obj.view_messages();
        }));
    }

    /// The shared message menu and the reaction strip at its top.
    pub(crate) fn message_menu(&self) -> &(gtk::PopoverMenu, gtk::Box) {
        self.imp().message_menu.get_or_init(|| {
            let (menu, strip) = Self::build_message_menu();

            menu.set_halign(if self.direction() == gtk::TextDirection::Rtl {
                gtk::Align::End
            } else {
                gtk::Align::Start
            });

            (menu, strip)
        })
    }

    /// Builds the message menu without a chat, so QA can open the same menu.
    pub(crate) fn build_message_menu() -> (gtk::PopoverMenu, gtk::Box) {
        let menu = gtk::Builder::from_resource(
            "/com/norvitech/apsis-messenger/ui/session/content/message_menu.ui",
        )
        .object::<gtk::PopoverMenu>("menu")
        .unwrap();

        let strip = ui::MessageRow::reaction_strip();
        menu.add_child(&strip, "reactions");
        menu.connect_show(clone!(@weak strip => move |menu| {
            // Adding the class on every open restarts the strip's CSS entrance animation.
            strip.add_css_class("opening");
            // The popover focuses its first focusable child, a reaction, so Enter would react
            // instead of replying. Start on the first menu item; Shift+Tab reaches the strip.
            if strip.focus_child().is_some() {
                strip.set_can_focus(false);
                menu.child_focus(gtk::DirectionType::TabForward);
                strip.set_can_focus(true);
            }
        }));
        menu.connect_closed(clone!(@weak strip => move |_| strip.remove_css_class("opening")));

        (menu, strip)
    }

    pub(crate) fn handle_paste_action(&self) {
        self.imp().chat_action_bar.handle_paste_action();
    }

    pub(crate) fn chat(&self) -> Option<model::Chat> {
        self.imp().chat.upgrade()
    }

    pub(crate) fn set_chat(&self, chat: Option<&model::Chat>) {
        let old_chat = self.chat();
        if chat == old_chat.as_ref() {
            return;
        }

        let imp = self.imp();

        if let Some((weak_sg, handler_id)) = imp.supergroup_forum_handler.take() {
            if let Some(sg) = weak_sg.upgrade() {
                sg.disconnect(handler_id);
            }
        }
        if let Some(chat) = old_chat {
            for handler_id in imp.chat_handlers.borrow_mut().drain(..) {
                chat.disconnect(handler_id);
            }
            perform_chat_action(chat.as_ref(), tdlib::functions::close_chat);
        }

        imp.list_view.set_model(gtk::SelectionModel::NONE);
        imp.model.replace(None);
        self.cancel_smooth_scroll();
        imp.is_auto_scrolling.set(false);
        imp.last_scroll_value.set(0.0);
        self.set_sticky(true);
        imp.viewed_message_ids.borrow_mut().clear();
        imp.viewed_message_ids_changed.set(false);
        imp.pinned_seq.set(imp.pinned_seq.get().wrapping_add(1));
        imp.jump_seq.set(imp.jump_seq.get().wrapping_add(1));
        imp.pending_jump_message_id.set(0);
        imp.pinned_message_id.set(0);
        imp.pinned_banner_revealer.set_reveal_child(false);
        imp.search_button.set_active(false);
        self.clear_search_state();
        imp.search_filter_dropdown.set_selected(0);
        imp.background.set_chat_id(chat.map(|c| c.id()));

        if let Some(chat) = chat {
            self.action_set_enabled(
                "chat-history.leave-chat",
                match chat.chat_type() {
                    model::ChatType::BasicGroup(data) => {
                        data.status().0 != tdlib::enums::ChatMemberStatus::Left
                    }
                    model::ChatType::Supergroup(data) => {
                        data.status().0 != tdlib::enums::ChatMemberStatus::Left
                    }
                    _ => false,
                },
            );

            let model = model::ChatHistoryModel::new(chat);
            // A forum shows no history until its first topic is selected (select_forum_topic loads it).
            if is_forum(chat) && utils::setting_string("forum-topics-layout", "side") != "off" {
                model.set_thread_filter(model::PENDING_TOPIC);
                imp.is_loading_messages.set(true);
            }

            // Request sponsored message only when ad-blocking is explicitly disabled
            let list_view_model: gio::ListModel = if !utils::setting_bool("block-sponsored-messages", true)
                && matches!(chat.chat_type(), model::ChatType::Supergroup(supergroup) if supergroup.is_channel())
            {
                let list = gio::ListStore::new::<gio::ListModel>();

                // We need to create a list here so that we can append the sponsored message
                // to the chat history in the GtkListView using a GtkFlattenListModel
                let sponsored_message_list = gio::ListStore::new::<model::SponsoredMessage>();
                list.append(&sponsored_message_list);
                self.request_sponsored_message(chat, &sponsored_message_list);

                list.append(&model);

                gtk::FlattenListModel::new(Some(list)).upcast()
            } else {
                model.clone().upcast()
            };

            utils::spawn(clone!(@weak self as obj, @weak model => async move {
                if model.thread_filter() == model::PENDING_TOPIC {
                    return;
                }
                let imp = obj.imp();

                imp.is_loading_messages.set(true);

                let scrollbar = imp.scrolled_window.vscrollbar();
                scrollbar.set_visible(false);

                let adj = imp.list_view.vadjustment().unwrap();
                adj.set_value(0.0);

                while adj.value() == 0.0 {
                    match model.load_older_messages(2).await {
                        Ok(can_load_more) => if !can_load_more {
                            break;
                        }
                        Err(e) => {
                            log::warn!("Couldn't load initial history messages: {}", e);
                            break;
                        }
                    }
                }

                scrollbar.set_visible(true);

                imp.is_loading_messages.set(false);
                let pending_jump = imp.pending_jump_message_id.replace(0);
                if pending_jump != 0 {
                    obj.scroll_to_message(pending_jump);
                } else {
                    obj.snap_to_bottom_immediately();
                    obj.set_sticky(true);
                }

                obj.view_messages();
            }));

            let new_msg_handler =
                chat.connect_new_message(clone!(@weak self as obj => move |_, msg| {
                    if msg.is_outgoing() {
                        obj.imp().background.animate();
                    } else {
                        obj.count_unread_in_other_topic(&msg);
                    }
                    if msg.reply_to().is_some() {
                        obj.bump_thread_state_rev();
                    }
                }));
            let pin_changed_handler =
                chat.connect_pinned_message_changed(clone!(@weak self as obj => move |chat| {
                    obj.refresh_pinned_message(chat);
                }));
            let perm_handler =
                chat.connect_permissions_notify(clone!(@weak self as obj => move |chat| {
                    obj.imp()
                        .unpin_banner_button
                        .set_visible(chat.can_pin_messages());
                }));
            imp.chat_handlers.replace(vec![
                new_msg_handler,
                pin_changed_handler,
                perm_handler,
            ]);

            if let model::ChatType::Supergroup(sg) = chat.chat_type() {
                if !sg.is_channel() {
                    let sg_handler = sg.connect_is_forum_notify(clone!(
                        @weak self as obj,
                        @weak chat => move |_| {
                            if obj.chat().as_ref() == Some(&chat) {
                                obj.refresh_header_subtitle();
                                obj.refresh_topic_actions();
                                obj.refresh_forum_topics(&chat);
                            }
                        }
                    ));
                    imp.supergroup_forum_handler
                        .replace(Some((sg.downgrade(), sg_handler)));
                }
            }

            let selection = gtk::NoSelection::new(Some(list_view_model));
            imp.list_view.set_model(Some(&selection));

            imp.model.replace(Some(model));

            perform_chat_action(chat, tdlib::functions::open_chat);
        }

        self.exit_selection_mode();
        imp.expanded_threads.borrow_mut().clear();
        imp.active_thread_id.set(0);
        imp.active_topic_name.replace(String::new());
        imp.active_topic_is_closed.set(false);
        imp.active_topic_is_pinned.set(false);
        imp.chat_action_bar.set_active_thread_id(0);
        imp.chat.set(chat);
        if let Some(chat) = chat {
            chat.refresh_administrators();
            self.refresh_pinned_message(chat);
            // The previous forum's list must not stay clickable while this one loads.
            self.clear_forum_topics();
            self.refresh_forum_topics(chat);
        } else {
            self.clear_forum_topics();
            self.apply_forum_topics_layout();
        }
        self.refresh_secret_chat_header();
        self.refresh_call_buttons();
        self.refresh_topic_actions();
        self.refresh_header_subtitle();
        self.notify("chat");
    }

    pub(crate) fn sync_bubble_width_for_allocation(&self) {
        let imp = self.imp();
        let full_width = self.width();
        let narrow = full_width < 560;
        if full_width > 0 && imp.topics_narrow.replace(narrow) != narrow {
            let obj = self.clone();
            glib::idle_add_local_once(move || obj.apply_forum_topics_layout());
        }
        // Bubbles fit the history pane, which is narrower than this widget beside the topic list.
        let width = imp.scrolled_window.width();
        if width > 0 && (imp.last_allocated_width.get() - width).abs() >= 4 {
            imp.last_allocated_width.set(width);
            let target = compute_bubble_max_width(width, imp.wide_layout.get());
            if (imp.bubble_max_width.get() - target).abs() >= 4 {
                let obj = self.clone();
                glib::idle_add_local_once(move || {
                    obj.set_bubble_max_width(target);
                });
            }
        }
    }

    pub(crate) fn bubble_max_width(&self) -> i32 {
        self.imp().bubble_max_width.get().max(320)
    }

    fn set_bubble_max_width(&self, width: i32) {
        let clamped = width.clamp(320, 2000);
        if self.imp().bubble_max_width.replace(clamped) != clamped {
            self.notify("bubble-max-width");
        }
    }

    pub(crate) fn sticky(&self) -> bool {
        self.imp().sticky.get()
    }

    pub(super) fn set_sticky(&self, sticky: bool) {
        if self.sticky() == sticky {
            return;
        }

        self.imp().sticky.set(sticky);
        self.notify("sticky");
    }

    pub(super) fn update_sticky_from_adjustment(&self) {
        let imp = self.imp();
        let Some(adj) = imp.list_view.vadjustment() else {
            return;
        };
        let has_newer = imp
            .model
            .borrow()
            .as_ref()
            .is_some_and(model::ChatHistoryModel::has_unloaded_newer);
        let dist_from_bottom = (adj.upper() - (adj.value() + adj.page_size())).max(0.0);
        let near_bottom = dist_from_bottom <= 24.0;
        self.set_sticky(!has_newer && near_bottom);
    }

    pub(super) fn cancel_smooth_scroll(&self) {
        let imp = self.imp();
        imp.smooth_scroll_active.set(false);
        imp.smooth_scroll_last_time_us.set(0);
        if let Some(tick_id) = imp.smooth_scroll_tick_id.take() {
            tick_id.remove();
        }
    }

    fn handle_smooth_wheel_scroll(
        &self,
        ctrl: &gtk::EventControllerScroll,
        dy: f64,
    ) -> glib::Propagation {
        if dy.abs() < 1e-6 {
            return glib::Propagation::Proceed;
        }
        if ctrl
            .current_event_state()
            .contains(gdk::ModifierType::CONTROL_MASK)
        {
            return glib::Propagation::Proceed;
        }
        // Precision trackpads / touchscreens already scroll 1:1 with native GTK4
        // kinetic momentum; never interfere with them.
        if ctrl.unit() == gdk::ScrollUnit::Surface {
            self.cancel_smooth_scroll();
            return glib::Propagation::Proceed;
        }
        if !smooth_scroll_animations_enabled() {
            return glib::Propagation::Proceed;
        }

        let imp = self.imp();
        let Some(adj) = imp.list_view.vadjustment() else {
            return glib::Propagation::Proceed;
        };
        let min_val = adj.lower();
        let max_val = (adj.upper() - adj.page_size()).max(min_val);
        if max_val <= min_val {
            return glib::Propagation::Proceed;
        }

        if dy < 0.0 {
            imp.is_auto_scrolling.set(false);
            self.set_sticky(false);
        }

        let step = smooth_wheel_step_px(adj.page_size());
        let base = if imp.smooth_scroll_active.get() {
            imp.smooth_scroll_target.get()
        } else {
            adj.value()
        };
        let target = (base + dy * step).clamp(min_val, max_val);
        self.animate_scroll_to(target);
        glib::Propagation::Stop
    }

    fn animate_scroll_to(&self, target: f64) {
        let imp = self.imp();
        let Some(adj) = imp.list_view.vadjustment() else {
            return;
        };
        let min_val = adj.lower();
        let max_val = (adj.upper() - adj.page_size()).max(min_val);
        let clamped = target.clamp(min_val, max_val);

        if !self.is_mapped()
            || !smooth_scroll_animations_enabled()
            || (clamped - adj.value()).abs() <= 0.5
        {
            self.cancel_smooth_scroll();
            adj.set_value(clamped);
            return;
        }

        imp.smooth_scroll_target.set(clamped);
        imp.smooth_scroll_active.set(true);
        imp.smooth_scroll_last_val.set(adj.value());
        imp.smooth_scroll_last_upper.set(adj.upper());

        if imp.smooth_scroll_tick_id.borrow().is_none() {
            imp.smooth_scroll_last_time_us.set(0);
            let tick_id = imp.scrolled_window.add_tick_callback(clone!(
                @weak self as obj => @default-return glib::ControlFlow::Break,
                move |_, clock| obj.tick_smooth_scroll(clock)
            ));
            imp.smooth_scroll_tick_id.replace(Some(tick_id));
        }
    }

    fn tick_smooth_scroll(&self, clock: &gdk::FrameClock) -> glib::ControlFlow {
        let imp = self.imp();
        if !imp.smooth_scroll_active.get() {
            imp.smooth_scroll_tick_id.take();
            return glib::ControlFlow::Break;
        }
        let Some(adj) = imp.list_view.vadjustment() else {
            imp.smooth_scroll_active.set(false);
            imp.smooth_scroll_tick_id.take();
            return glib::ControlFlow::Break;
        };

        let now_us = clock.frame_time();
        let last_us = imp.smooth_scroll_last_time_us.replace(now_us);
        let dt = if last_us == 0 || now_us <= last_us {
            1.0 / 60.0
        } else {
            ((now_us - last_us) as f64 / 1_000_000.0).clamp(0.001, 0.05)
        };

        let val = adj.value();
        let upper = adj.upper();
        let lower = adj.lower();
        let page = adj.page_size();
        let d_val = val - imp.smooth_scroll_last_val.get();
        let d_upper = upper - imp.smooth_scroll_last_upper.get();

        if d_val.abs() > 1.5 {
            // Reversed GtkListView shifts `value` by `d_upper` when older rows prepend above.
            // Preserve the user's glide across pagination, but yield immediately to scrollbar drags.
            if d_upper.abs() > 0.5 && (d_val - d_upper).abs() <= 4.0 {
                imp.smooth_scroll_target
                    .set(imp.smooth_scroll_target.get() + d_val);
            } else {
                imp.smooth_scroll_active.set(false);
                imp.smooth_scroll_tick_id.take();
                return glib::ControlFlow::Break;
            }
        }

        let max_val = (upper - page).max(lower);
        let target = imp.smooth_scroll_target.get().clamp(lower, max_val);
        imp.smooth_scroll_target.set(target);

        let (next, done) = smooth_scroll_step(val, target, dt);
        if done {
            imp.smooth_scroll_active.set(false);
            imp.smooth_scroll_tick_id.take();
            imp.smooth_scroll_last_val.set(target);
            imp.smooth_scroll_last_upper.set(upper);
            adj.set_value(target);
            return glib::ControlFlow::Break;
        }

        imp.smooth_scroll_last_val.set(next);
        imp.smooth_scroll_last_upper.set(upper);
        adj.set_value(next);
        imp.smooth_scroll_last_val.set(adj.value());
        imp.smooth_scroll_last_upper.set(adj.upper());
        glib::ControlFlow::Continue
    }

    pub(super) fn snap_to_bottom_immediately(&self) {
        self.cancel_smooth_scroll();
        let imp = self.imp();
        if let Some(adj) = imp.list_view.vadjustment() {
            let bottom = (adj.upper() - adj.page_size()).max(adj.lower());
            imp.last_scroll_value.set(bottom);
            adj.set_value(bottom);
        }
    }

    pub(super) fn scroll_down(&self) {
        let imp = self.imp();
        // Jump to Latest drops a target still waiting for its chat or topic to load.
        imp.pending_jump_message_id.set(0);
        let seq = imp.auto_scroll_seq.get().wrapping_add(1);
        imp.auto_scroll_seq.set(seq);

        if let Some(model) = imp.model.borrow().clone() {
            if model.has_unloaded_newer() {
                self.cancel_smooth_scroll();
                imp.is_auto_scrolling.set(true);
                utils::spawn(clone!(@weak self as obj, @weak model => async move {
                    let _ = model.reset_to_latest().await;
                    obj.perform_jump_to_bottom(seq);
                }));
                return;
            }
        }

        // When already near the bottom with latest messages loaded, glide smoothly down.
        if smooth_scroll_animations_enabled() && self.is_mapped() {
            if let Some(adj) = imp.list_view.vadjustment() {
                let bottom = (adj.upper() - adj.page_size()).max(adj.lower());
                let dist = (bottom - adj.value()).max(0.0);
                if dist > 4.0 && dist <= (adj.page_size().max(320.0) * 3.0) {
                    imp.is_auto_scrolling.set(false);
                    self.animate_scroll_to(bottom);
                    return;
                }
            }
        }

        self.perform_jump_to_bottom(seq);
    }

    fn perform_jump_to_bottom(&self, seq: u64) {
        self.cancel_smooth_scroll();
        let imp = self.imp();
        imp.is_auto_scrolling.set(true);
        if imp.list_view.model().is_some_and(|m| m.n_items() > 0) {
            imp.list_view
                .scroll_to(0, gtk::ListScrollFlags::NONE, None);
        }
        self.snap_to_bottom_immediately();
        self.set_sticky(true);

        // One idle snap after GTK settles row allocations, plus a bounded safety clear so
        // `is_auto_scrolling` can never remain stuck true.
        glib::idle_add_local_once(clone!(@weak self as obj => move || {
            if obj.imp().auto_scroll_seq.get() == seq && obj.imp().is_auto_scrolling.get() {
                obj.snap_to_bottom_immediately();
                obj.imp().is_auto_scrolling.set(false);
                obj.update_sticky_from_adjustment();
            }
        }));
        glib::timeout_add_local_once(
            std::time::Duration::from_millis(250),
            clone!(@weak self as obj => move || {
                if obj.imp().auto_scroll_seq.get() == seq {
                    obj.imp().is_auto_scrolling.set(false);
                    obj.update_sticky_from_adjustment();
                }
            }),
        );
    }

    pub(super) fn refresh_pinned_message(&self, chat: &model::Chat) {
        let imp = self.imp();
        let seq = imp.pinned_seq.get().wrapping_add(1);
        imp.pinned_seq.set(seq);

        utils::spawn(clone!(@weak self as obj, @weak chat => async move {
            match chat.fetch_pinned_message().await {
                Ok(Some(pinned)) => {
                    if obj.imp().pinned_seq.get() != seq {
                        return;
                    }
                    let imp = obj.imp();
                    imp.pinned_message_id.set(pinned.id());
                    let preview = strings::message_content(&pinned)
                        .lines()
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if preview.is_empty() {
                        imp.pinned_message_label.set_label(&gettext("Pinned message"));
                    } else {
                        imp.pinned_message_label.set_label(&preview);
                    }
                    imp.unpin_banner_button.set_visible(chat.can_pin_messages());
                    imp.pinned_banner_revealer.set_reveal_child(true);
                }
                Ok(None) => {
                    if obj.imp().pinned_seq.get() != seq {
                        return;
                    }
                    obj.imp().pinned_message_id.set(0);
                    obj.imp().pinned_banner_revealer.set_reveal_child(false);
                }
                Err(e) => {
                    log::warn!("Failed to fetch pinned message: {e:?}");
                }
            }
        }));
    }

    pub(super) fn unpin_current_banner_message(&self) {
        let msg_id = self.imp().pinned_message_id.get();
        let Some(chat) = self.chat() else {
            return;
        };
        if msg_id == 0 {
            return;
        }
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        utils::spawn(clone!(@weak self as obj, @weak chat => async move {
            match tdlib::functions::unpin_chat_message(chat_id, msg_id, client_id).await {
                Ok(()) => {
                    chat.emit_by_name::<()>("pinned-message-changed", &[]);
                    utils::show_toast(&obj, gettext("Message unpinned"));
                }
                Err(e) => {
                    utils::show_toast(
                        &obj,
                        gettext_f("Failed to unpin message: {error}", &[("error", &e.message)]),
                    );
                }
            }
        }));
    }

    pub(super) fn find_message_position(&self, message_id: i64) -> Option<u32> {
        let model = self.imp().list_view.model()?;
        for pos in 0..model.n_items() {
            if let Some(item) = model.item(pos).and_downcast::<model::ChatHistoryItem>() {
                if item.contains_message_id(message_id) {
                    return Some(pos);
                }
            }
        }
        None
    }

    pub(crate) fn prefill_composer_text(&self, text: &str) {
        self.imp().chat_action_bar.prefill_text(text);
    }

    pub(super) fn refresh_secret_chat_header(&self) {
        let imp = self.imp();
        let Some(chat) = self.chat() else {
            imp.secret_e2ee_badge.set_visible(false);
            imp.secret_ttl_button.set_visible(false);
            self.action_set_enabled("chat-history.close-secret-chat", false);
            return;
        };
        if let model::ChatType::Secret(secret) = chat.chat_type() {
            let badge = crate::secret_chat::header_badge_text(secret.layer(), secret.state());
            imp.secret_e2ee_badge.set_label(&badge);
            imp.secret_e2ee_badge.set_visible(true);
            imp.secret_ttl_button.set_visible(matches!(secret.state(), model::SecretChatState::Ready));
            self.action_set_enabled(
                "chat-history.close-secret-chat",
                !matches!(secret.state(), model::SecretChatState::Closed),
            );
            let chat_id = chat.id();
            let client_id = chat.session_().client_().id();
            utils::spawn(clone!(@weak self as obj => async move {
                if let Ok(tdlib::enums::Chat::Chat(info)) =
                    tdlib::functions::get_chat(chat_id, client_id).await
                {
                    if obj.chat().is_some_and(|c| c.id() == chat_id) {
                        let short = crate::secret_chat::format_ttl_short(info.message_auto_delete_time);
                        obj.imp().secret_ttl_button.set_label(&format!("⏱ {short}"));
                    }
                }
            }));
        } else {
            imp.secret_e2ee_badge.set_visible(false);
            imp.secret_ttl_button.set_visible(false);
            self.action_set_enabled("chat-history.close-secret-chat", false);
        }
    }

    pub(super) fn show_secret_ttl_dialog(&self) {
        let Some(chat) = self.chat() else { return };
        let Some(parent) = self.parent_window() else { return };
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        let dialog = adw::MessageDialog::new(
            Some(&parent),
            Some(&gettext("Secret Chat Self-Destruct Timer")),
            Some(&gettext("New messages sent in this E2EE Secret Chat will automatically self-destruct after being read.")),
        );
        let labels: Vec<&str> = crate::secret_chat::SECRET_TTL_PRESETS
            .iter()
            .map(|(_, l)| *l)
            .collect();
        let dropdown = gtk::DropDown::from_strings(&labels);
        dialog.set_extra_child(Some(&dropdown));
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("apply", &gettext("Set Timer"));
        dialog.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("apply"));
        dialog.connect_response(
            None,
            clone!(@weak self as obj, @weak dropdown => move |dlg, resp| {
                if resp == "apply" {
                    let secs = crate::secret_chat::SECRET_TTL_PRESETS
                        .get(dropdown.selected() as usize)
                        .map(|(s, _)| *s)
                        .unwrap_or(0);
                    utils::spawn(clone!(@weak obj => async move {
                        match tdlib::functions::set_chat_message_auto_delete_time(
                            chat_id,
                            secs,
                            client_id,
                        )
                        .await
                        {
                            Ok(()) => {
                                let short = crate::secret_chat::format_ttl_short(secs);
                                obj.imp().secret_ttl_button.set_label(&format!("⏱ {short}"));
                                utils::show_toast(&obj, format!("Self-destruct timer set to {short}"));
                            }
                            Err(e) => utils::show_toast(&obj, e.message),
                        }
                    }));
                }
                dlg.close();
            }),
        );
        dialog.present();
    }

    pub(super) fn confirm_close_secret_chat(&self) {
        let Some(chat) = self.chat() else { return };
        let model::ChatType::Secret(secret) = chat.chat_type() else {
            return;
        };
        let secret_chat_id = secret.id();
        let client_id = chat.session_().client_().id();
        let parent = self.parent_window();
        let weak_self = self.downgrade();
        ui::helpers::show_confirm_dialog(
            parent.as_ref(),
            &gettext("Close Secret Chat?"),
            &gettext("Closing permanently terminates this end-to-end encrypted session for both sides. Existing messages will remain readable locally until deleted."),
            &gettext("Close Secret Chat"),
            true,
            move || {
                if let Some(obj) = weak_self.upgrade() {
                    utils::spawn(async move {
                        match tdlib::functions::close_secret_chat(secret_chat_id, client_id).await {
                            Ok(()) => {
                                utils::show_toast(&obj, gettext("Secret chat closed"));
                                obj.refresh_secret_chat_header();
                            }
                            Err(e) => utils::show_toast(&obj, e.message),
                        }
                    });
                }
            },
        );
    }

    pub(super) fn refresh_call_buttons(&self) {
        let imp = self.imp();
        let (show_private, show_group) = match self.chat() {
            Some(chat) if chat.is_own_chat() => (false, false),
            Some(chat) => match chat.chat_type() {
                model::ChatType::Private(user) => {
                    (!matches!(user.user_type().0, tdlib::enums::UserType::Bot(_)), false)
                }
                model::ChatType::Secret(_) => (true, false),
                model::ChatType::BasicGroup(_) | model::ChatType::Supergroup(_) => {
                    (false, true)
                }
            },
            None => (false, false),
        };
        imp.voice_call_button.set_visible(show_private);
        imp.video_call_button.set_visible(show_private);
        imp.group_call_button.set_visible(show_group);
    }

    pub(super) fn private_call_user_id(&self) -> Option<i64> {
        let chat = self.chat()?;
        match chat.chat_type() {
            model::ChatType::Private(user) => Some(user.id()),
            model::ChatType::Secret(secret) => Some(secret.user_().id()),
            _ => None,
        }
    }

    pub(super) fn start_private_call(&self, is_video: bool) {
        let Some(user_id) = self.private_call_user_id() else {
            return;
        };
        let action = if is_video {
            "session.start-video-call"
        } else {
            "session.start-voice-call"
        };
        if self.activate_action(action, Some(&user_id.to_variant())).is_err() {
            utils::show_toast(self, gettext("Calls are not available yet"));
        }
    }


    pub(super) fn selected_in_chat_search_filter(&self) -> Option<tdlib::enums::SearchMessagesFilter> {
        use tdlib::enums::SearchMessagesFilter::*;
        match self.imp().search_filter_dropdown.selected() {
            1 => Some(Photo),
            2 => Some(Video),
            3 => Some(Document),
            4 => Some(Url),
            5 => Some(VoiceNote),
            _ => None,
        }
    }

    pub(super) fn toggle_auto_translate_chat(&self) {
        let Some(chat) = self.chat() else {
            return;
        };
        if !crate::secret_chat::allow_cloud_translate(&chat) {
            utils::show_toast(
                self,
                gettext("Auto-translate is disabled in E2EE Secret Chats to prevent cloud exfiltration"),
            );
            return;
        }
        let enabled = crate::auto_translate::toggle_chat_auto_translate(chat.id());
        let lang = utils::setting_string("translate-language", "en").to_ascii_uppercase();
        if enabled {
            utils::show_toast(
                self,
                gettext_f(
                    "Auto-translate enabled for this chat ({lang}) — new incoming messages translate automatically",
                    &[("lang", &lang)],
                ),
            );
        } else {
            utils::show_toast(self, gettext("Auto-translate disabled for this chat"));
        }
    }

    pub(super) fn open_chat_wallpaper_dialog(&self) {
        let Some(chat) = self.chat() else {
            return;
        };
        let parent = self.parent_window();
        let chat_id = chat.id();
        let title = chat.title();
        crate::per_chat_wallpaper::show_chat_wallpaper_dialog(
            parent.as_ref(),
            chat_id,
            &title,
            clone!(@weak self as obj => move || {
                obj.imp().background.apply_wallpaper_settings();
            }),
        );
    }

    pub(super) fn open_group_call(&self) {
        let Some(chat) = self.chat() else {
            return;
        };
        let chat_id = chat.id();
        if self
            .activate_action("session.open-group-call", Some(&chat_id.to_variant()))
            .is_err()
        {
            utils::show_toast(self, gettext("Video chats are not available yet"));
        }
    }

    pub(crate) fn apply_wide_layout(&self, wide: bool) {
        let imp = self.imp();
        imp.wide_layout.set(wide);
        // Bottom composer bar and in-chat search bar always scale smoothly across full chat width.
        imp.composer_clamp.set_maximum_size(10000);
        imp.composer_clamp.set_tightening_threshold(10000);
        imp.search_clamp.set_maximum_size(10000);
        imp.search_clamp.set_tightening_threshold(10000);

        if wide {
            imp.history_clamp.set_maximum_size(10000);
            imp.history_clamp.set_tightening_threshold(10000);
        } else {
            imp.history_clamp.set_maximum_size(1120);
            imp.history_clamp.set_tightening_threshold(960);
        }

        let current_w = imp.last_allocated_width.get().max(imp.scrolled_window.width());
        if current_w > 0 {
            self.set_bubble_max_width(compute_bubble_max_width(current_w, wide));
        }
    }

    pub(crate) fn jump_to_message_when_ready(&self, message_id: i64) {
        if message_id == 0 {
            return;
        }
        if self.imp().is_loading_messages.get() {
            self.imp().pending_jump_message_id.set(message_id);
        } else {
            self.scroll_to_message(message_id);
        }
    }

    pub(crate) fn consume_pending_highlight(&self, message_ids: &[i64]) -> bool {
        let target = self.imp().pending_highlight_id.get();
        if target != 0 && message_ids.contains(&target) {
            self.imp().pending_highlight_id.set(0);
            true
        } else {
            false
        }
    }

    fn flash_message_highlight(&self, message_id: i64) {
        if message_id == 0 {
            return;
        }
        self.imp().pending_highlight_id.set(message_id);
        let list_view = self.imp().list_view.get();
        let weak_self = self.downgrade();
        // Run on idle so scroll_to has materialized the target row if it was off-screen.
        glib::idle_add_local_once(move || {
            let Some(obj) = weak_self.upgrade() else {
                return;
            };
            if obj.imp().pending_highlight_id.get() != message_id {
                return;
            }
            let mut row_node = list_view.first_child();
            while let Some(node) = row_node {
                if let Some(ch_row) = node
                    .first_child()
                    .and_then(|w| w.downcast::<ui::ChatHistoryRow>().ok())
                {
                    if ch_row.matches_message_id(message_id) {
                        obj.imp().pending_highlight_id.set(0);
                        ch_row.trigger_jump_highlight();
                        return;
                    }
                }
                row_node = node.next_sibling();
            }
        });
    }

    pub(crate) fn scroll_to_message(&self, message_id: i64) {
        if message_id == 0 {
            return;
        }
        self.cancel_smooth_scroll();
        let imp = self.imp();
        // The newest target replaces one still waiting for its chat or topic to load.
        if imp.pending_jump_message_id.get() != 0 {
            imp.pending_jump_message_id.set(message_id);
        }
        let seq = imp.jump_seq.get().wrapping_add(1);
        imp.jump_seq.set(seq);

        if let Some(pos) = self.find_message_position(message_id) {
            self.set_sticky(pos == 0);
            imp.list_view
                .scroll_to(pos, gtk::ListScrollFlags::NONE, None);
            self.flash_message_highlight(message_id);
            return;
        }

        let Some(history_model) = imp.model.borrow().clone() else {
            return;
        };
        let Some(chat) = self.chat() else {
            return;
        };

        utils::spawn(clone!(@weak self as obj, @weak history_model, @weak chat => async move {
            // A target in another listed topic: select that topic, which scrolls once it has loaded.
            if obj.imp().active_thread_id.get() != 0 {
                if let Ok(msg) = chat.fetch_message(message_id).await {
                    if obj.imp().jump_seq.get() != seq {
                        return;
                    }
                    if let Some((tid, button, _)) = obj.listed_topic(&msg) {
                        if tid != obj.imp().active_thread_id.get() {
                            obj.imp().pending_jump_message_id.set(message_id);
                            button.set_active(true);
                            return;
                        }
                    }
                }
            }

            // Try 2 quick older pages if nearby, then random-access bidirectional slice (#445)
            for _ in 0..2 {
                if obj.imp().jump_seq.get() != seq {
                    return;
                }
                match history_model.load_older_messages(25).await {
                    Ok(can_more) => {
                        if obj.imp().jump_seq.get() != seq {
                            return;
                        }
                        if let Some(pos) = obj.find_message_position(message_id) {
                            obj.set_sticky(!history_model.has_unloaded_newer() && pos == 0);
                            obj.imp()
                                .list_view
                                .scroll_to(pos, gtk::ListScrollFlags::NONE, None);
                            obj.flash_message_highlight(message_id);
                            return;
                        }
                        if !can_more {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }

            if obj.imp().jump_seq.get() != seq {
                return;
            }
            if let Ok(true) = history_model.load_around_message(message_id, 25).await {
                if obj.imp().jump_seq.get() != seq {
                    return;
                }
                if let Some(pos) = obj.find_message_position(message_id) {
                    obj.set_sticky(!history_model.has_unloaded_newer() && pos == 0);
                    obj.imp()
                        .list_view
                        .scroll_to(pos, gtk::ListScrollFlags::NONE, None);
                    obj.flash_message_highlight(message_id);
                    return;
                }
            }

            if obj.imp().jump_seq.get() != seq {
                return;
            }
            if let Ok(msg) = chat.fetch_message(message_id).await {
                if obj.imp().jump_seq.get() != seq {
                    return;
                }
                if let Some(win) = obj.parent_window() {
                    let sender = strings::message_sender(&msg.sender(), true);
                    let body = strings::message_content(&msg);
                    let dialog = adw::MessageDialog::new(
                        Some(&win),
                        Some(&sender),
                        Some(&body),
                    );
                    dialog.add_response("close", &gettext("_Close"));
                    dialog.set_default_response(Some("close"));
                    dialog.set_close_response("close");
                    dialog.present();
                }
            }
        }));
    }

    pub(crate) fn view_messages(&self) {
        if utils::setting_bool("ghost-mode", false) {
            return;
        }
        let imp = self.imp();

        if !imp.viewed_message_ids_changed.get() {
            return;
        }

        if self.parent_window().is_some_and(|w| !w.is_active()) {
            return;
        }

        let Some(chat) = self.chat() else {
            return;
        };

        imp.viewed_message_ids_changed.set(false);

        let viewed_message_ids = Vec::from_iter(imp.viewed_message_ids.borrow().iter().copied());
        if viewed_message_ids.is_empty() {
            return;
        }

        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        utils::spawn(async move {
            if let Err(e) =
                tdlib::functions::view_messages(chat_id, viewed_message_ids, None, true, client_id)
                    .await
            {
                log::warn!("Failed to mark messages as viewed: {e:?}");
            }
        });
    }
}

fn is_forum(chat: &model::Chat) -> bool {
    matches!(chat.chat_type(), model::ChatType::Supergroup(ref sg) if sg.is_forum())
}

fn smooth_scroll_animations_enabled() -> bool {
    gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations())
}

pub(crate) fn smooth_wheel_step_px(page_size: f64) -> f64 {
    (page_size * 0.14).clamp(96.0, 148.0)
}

/// Frame-rate-independent exponential smooth-scroll interpolation step.
/// Returns `(next_value, arrived)`.
pub(crate) fn smooth_scroll_step(current: f64, target: f64, dt_secs: f64) -> (f64, bool) {
    let delta = target - current;
    if delta.abs() <= 0.5 {
        return (target, true);
    }
    let dt = dt_secs.clamp(0.001, 0.05);
    let alpha = 1.0 - (-dt * 14.0).exp();
    let next = current + delta * alpha;
    if (target - next).abs() <= 0.5 {
        (target, true)
    } else {
        (next, false)
    }
}

pub(crate) fn compute_bubble_max_width(allocated_width: i32, wide: bool) -> i32 {
    let effective_w = if wide {
        allocated_width
    } else {
        allocated_width.min(1120)
    };
    let available = (effective_w - 84).max(320);
    let fraction = if wide { 0.78 } else { 0.72 };
    (((available as f64) * fraction).round() as i32).clamp(340, 1400)
}

#[cfg(test)]
mod tests {
    use super::{compute_bubble_max_width, smooth_scroll_step, smooth_wheel_step_px};

    #[test]
    fn bubble_max_width_scales_with_window_width() {
        let narrow = compute_bubble_max_width(500, true);
        let medium = compute_bubble_max_width(900, true);
        let wide = compute_bubble_max_width(1400, true);
        let ultrawide = compute_bubble_max_width(2200, true);
        assert!(narrow >= 340);
        assert!(medium > narrow);
        assert!(wide > medium);
        assert!(ultrawide >= wide && ultrawide <= 1400);

        let compact = compute_bubble_max_width(1600, false);
        assert!(compact < wide);
        assert!(compact >= 650);
    }

    #[test]
    fn smooth_scroll_interpolates_monotonically_and_converges() {
        assert!((smooth_wheel_step_px(400.0) - 96.0).abs() < 1e-6);
        assert!((smooth_wheel_step_px(800.0) - 112.0).abs() < 1e-6);
        assert!((smooth_wheel_step_px(1400.0) - 148.0).abs() < 1e-6);

        let mut pos = 0.0;
        let target = 240.0;
        let mut arrived = false;
        for _ in 0..45 {
            let (next, done) = smooth_scroll_step(pos, target, 1.0 / 60.0);
            assert!(next > pos && next <= target);
            pos = next;
            if done {
                arrived = true;
                break;
            }
        }
        assert!(arrived, "smooth scroll should converge within ~750 ms");
        assert!((pos - target).abs() < 1e-6);

        // Scrolling upward (negative delta) behaves symmetrically.
        let (up_next, up_done) = smooth_scroll_step(500.0, 380.0, 1.0 / 60.0);
        assert!(!up_done && up_next < 500.0 && up_next > 380.0);
    }
}

pub(super) fn perform_chat_action<F, Fut>(chat: &model::Chat, op: F)
where
    F: Fn(i64, i32) -> Fut + 'static,
    Fut: Future<Output = Result<(), tdlib::types::Error>>,
{
    utils::spawn(clone!(@weak chat => async move  {
        if let Err(e) = op(
            chat.id(),
            chat.session_().client_().id(),
        )
        .await
        {
            log::warn!("Failed to perform chat action: {e:?}");
        }
    }));
}

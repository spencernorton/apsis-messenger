use std::borrow::Cow;
use std::cell::Cell;
use std::cell::OnceCell;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

use adw::prelude::*;
use gettextrs::gettext;
use glib::clone;
use glib::closure;
use gtk::glib;
use gtk::glib::subclass::Signal;
use gtk::pango;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use crate::model;

fn iso_country_flag(iso: &str) -> String {
    let bytes = iso.trim().as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1].is_ascii_alphabetic() {
        let c1 = char::from_u32(0x1F1E6 + u32::from(bytes[0].to_ascii_uppercase() - b'A'));
        let c2 = char::from_u32(0x1F1E6 + u32::from(bytes[1].to_ascii_uppercase() - b'A'));
        if let (Some(a), Some(b)) = (c1, c2) {
            return format!("{a}{b}");
        }
    }
    "🌐".to_string()
}

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/components/phone_number_input.ui")]
    pub(crate) struct PhoneNumberInput {
        /// The system's or TDLib-detected country code (#305)
        pub(super) system_country_code: RefCell<Option<String>>,
        pub(super) user_edited_digits: Cell<bool>,
        pub(super) sanitizing: Cell<bool>,
        pub(super) calling_code_bounds: Cell<(usize, usize)>,
        #[allow(dead_code)]
        pub(super) dummy_once: OnceCell<()>,
        #[template_child]
        pub(super) list_box: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub(super) combo_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub(super) entry_row: TemplateChild<adw::EntryRow>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PhoneNumberInput {
        const NAME: &'static str = "ApsisPhoneNumberInput";
        type Type = super::PhoneNumberInput;
        type ParentType = gtk::Widget;
        type Interfaces = (gtk::Editable,);

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for PhoneNumberInput {
        fn signals() -> &'static [Signal] {
            static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| vec![Signal::builder("activate").build()])
        }

        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![
                    glib::ParamSpecObject::builder::<model::CountryList>("model")
                        .explicit_notify()
                        .build(),
                    glib::ParamSpecString::builder("number")
                        .explicit_notify()
                        .build(),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            let obj = self.obj();

            match pspec.name() {
                "model" => obj.set_model(value.get().unwrap()),
                "number" => {
                    obj.set_number(&value.get::<Option<String>>().unwrap().unwrap_or_default())
                }
                other => self.entry_row.set_property(other, value),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            let obj = self.obj();

            match pspec.name() {
                "model" => obj.model().to_value(),
                "number" => obj.number().to_value(),
                other => self.entry_row.property(other),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();

            self.system_country_code.replace(
                locale_config::Locale::current()
                    .as_ref()
                    .split(',')
                    .next()
                    .and_then(|lang_country| {
                        lang_country
                            .split(['-', '_'])
                            .nth(1)
                            .map(|s| s.split('.').next().unwrap_or(s).to_ascii_uppercase())
                    }),
            );

            // Orca / AT-SPI screen reader labels (#478)
            self.combo_row.update_property(&[gtk::accessible::Property::Label(
                &gettext("Country or calling code"),
            )]);
            self.entry_row.update_property(&[gtk::accessible::Property::Label(
                &gettext("Phone number including country calling code"),
            )]);

            // Rich searchable expression: "{flag} {name} (+{code})" (#418)
            let display_expr = gtk::ClosureExpression::new::<String>(
                [
                    model::CountryInfo::this_expression("name"),
                    model::CountryInfo::this_expression("country-code"),
                    model::CountryInfo::this_expression("calling-codes"),
                ],
                closure!(|_: Option<glib::Object>,
                          name: String,
                          iso: String,
                          codes: model::CallingCodes| {
                    let flag = iso_country_flag(&iso);
                    let code = codes.first_or_empty();
                    if code.is_empty() {
                        format!("{flag} {name}")
                    } else {
                        format!("{flag} {name} (+{code})")
                    }
                }),
            );
            self.combo_row.set_expression(Some(&display_expr));

            let combo_row_handler = Rc::new(RefCell::new(None));
            let entry_handler = Rc::new(RefCell::new(None));

            combo_row_handler.replace(Some(self.combo_row.connect_selected_item_notify(clone!(
                @weak obj,
                @strong entry_handler,
                => move |combo_row|
            {
                combo_row.set_subtitle("");

                let imp = obj.imp();

                let entry_handler = entry_handler.borrow();
                let entry_handler = entry_handler.as_ref().unwrap();

                let (pos_start, pos_end) = imp.calling_code_bounds.get();
                let number_prefix = (0..pos_start).map(|_| ' ')
                    .chain(Some('+'))
                    .collect::<String>();

                let (number, pos_start, pos_end) = obj
                    .selected_country_info()
                    .map(|selected_country_info| {
                        let calling_codes = selected_country_info.calling_codes();
                        let first_calling_code = calling_codes.first_or_empty();
                        (
                            [
                                number_prefix.as_str(),
                                first_calling_code,
                                obj.number()
                                    .chars()
                                    .skip(pos_end)
                                    .collect::<String>()
                                    .as_str(),
                            ]
                            .concat(),
                            pos_start,
                            pos_start + first_calling_code.chars().count() + 1,
                        )
                    })
                    .unwrap_or((number_prefix, 0, 1));

                imp.entry_row.block_signal(entry_handler);
                obj.set_number(&number);
                imp.entry_row.unblock_signal(entry_handler);

                imp.calling_code_bounds.set((pos_start, pos_end));

                obj.highlight_calling_code();
            }))));

            entry_handler.replace(Some(self.entry_row.connect_changed(clone!(
                @weak obj,
                @strong combo_row_handler,
                => move |_|
            {
                let imp = obj.imp();
                if imp.sanitizing.get() {
                    return;
                }

                // #418: Preserve leading '+' and strip non-phone characters
                let raw_text = obj.number().to_string();
                let digits_and_spaces: String = raw_text
                    .chars()
                    .filter(|c| c.is_ascii_digit() || *c == ' ')
                    .collect();
                let sanitized = format!("+{}", digits_and_spaces.trim_start());
                if sanitized != raw_text {
                    imp.sanitizing.set(true);
                    imp.entry_row.set_text(&sanitized);
                    imp.entry_row.set_position(i32::MAX);
                    imp.sanitizing.set(false);
                }

                let (_, prev_end) = imp.calling_code_bounds.get();
                if sanitized.chars().count() > prev_end.max(2) {
                    imp.user_edited_digits.set(true);
                }

                if let Some(ref model) = obj.model() {
                    let combo_row_handler = combo_row_handler.borrow();
                    let combo_row_handler = combo_row_handler.as_ref().unwrap();

                    let number = obj.number();
                    let (text_pos_start, text_pos_end, list_pos) = match number
                        .char_indices()
                        .find(|(_, c)| !c.is_whitespace())
                    {
                        Some((text_pos_start, '+')) => {
                            let analysis = model.analyze_for_calling_code(
                                number
                                    .chars()
                                    .skip(text_pos_start + 1)
                                    .collect::<String>()
                                    .trim_end(),
                                obj.preferred_country_code().as_deref(),
                            );
                            (
                                text_pos_start,
                                text_pos_start as u32 + analysis.code_len + 1,
                                analysis.list_pos,
                            )
                        }
                        _ => (0, 0, None),
                    };

                    imp.combo_row.block_signal(combo_row_handler);
                    obj.set_selected_country_code(list_pos);
                    imp.combo_row.unblock_signal(combo_row_handler);

                    imp.calling_code_bounds.set((text_pos_start, text_pos_end as usize));

                    obj.highlight_calling_code();
                }
            }))));

            let focus_events = gtk::EventControllerFocus::new();
            focus_events.connect_leave(clone!(@weak obj => move |_| {
                glib::idle_add_local_once(clone!(
                    @weak obj => move || {
                        obj.imp().entry_row.set_position(i32::MAX);
                    }
                ));
            }));
            self.combo_row.add_controller(focus_events);
        }

        fn dispose(&self) {
            self.list_box.unparent();
        }
    }

    impl WidgetImpl for PhoneNumberInput {
        fn grab_focus(&self) -> bool {
            self.entry_row.grab_focus()
        }
    }

    impl EditableImpl for PhoneNumberInput {
        fn delegate(&self) -> Option<gtk::Editable> {
            self.entry_row.delegate()
        }
    }

    #[gtk::template_callbacks]
    impl PhoneNumberInput {
        #[template_callback]
        fn on_entry_row_activated(&self) {
            self.obj().emit_by_name::<()>("activate", &[]);
        }
    }
}

glib::wrapper! {
    pub(crate) struct PhoneNumberInput(ObjectSubclass<imp::PhoneNumberInput>)
        @extends gtk::Widget,
        @implements gtk::Editable, gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl PhoneNumberInput {
    pub(crate) fn model(&self) -> Option<model::CountryList> {
        self.imp()
            .combo_row
            .model()
            .map(|model| model.downcast::<model::CountryList>().unwrap())
    }

    pub(crate) fn set_model(&self, model: Option<&model::CountryList>) {
        if self.model().as_ref() == model {
            return;
        }
        self.imp().combo_row.set_model(model);
        self.notify("model");

        self.select_system_country_code();
    }

    /// Applies TDLib's network-guessed country code (#305) if the user hasn't started typing digits.
    pub(crate) fn apply_detected_country_code(&self, iso_code: &str) {
        let code = iso_code.trim().to_ascii_uppercase();
        if code.is_empty() {
            return;
        }
        self.imp().system_country_code.replace(Some(code));
        if !self.imp().user_edited_digits.get() {
            self.select_system_country_code();
        }
    }

    pub(crate) fn number(&self) -> glib::GString {
        self.imp().entry_row.text()
    }

    pub(crate) fn set_number(&self, number: &str) {
        if self.number() == number {
            return;
        }
        self.imp().entry_row.set_text(number);
        self.notify("number");
    }

    pub(crate) fn selected_country_info(&self) -> Option<model::CountryInfo> {
        self.imp()
            .combo_row
            .selected_item()
            .map(|item| item.downcast::<model::CountryInfo>().unwrap())
    }

    fn set_selected_country_code(&self, position: Option<u32>) {
        let combo_row = &self.imp().combo_row;

        combo_row.set_selected(position.unwrap_or(gtk::INVALID_LIST_POSITION));

        if position.is_some() {
            combo_row.set_subtitle("");
        } else {
            combo_row.set_subtitle(&gettext("You entered an invalid country code."));
        }
    }

    pub(crate) fn select_number_without_calling_code(&self) {
        let imp = self.imp();
        imp.entry_row.grab_focus();
        imp.entry_row
            .select_region(imp.calling_code_bounds.get().1 as i32, i32::MAX);
    }

    fn preferred_country_code(&self) -> Option<Cow<'_, str>> {
        let sys_opt = self.imp().system_country_code.borrow().clone();

        self.model()
            .and_then(|model| {
                self.selected_country_info()
                    .as_ref()
                    .map(model::CountryInfo::country_code)
                    .and_then(|country_code_1| {
                        let has_same_calling_code = sys_opt
                            .as_deref()
                            .map(|country_code_2| {
                                model.same_calling_code(&country_code_1, country_code_2)
                            })
                            .unwrap_or_default();

                        if has_same_calling_code {
                            Some(Cow::Owned(country_code_1.to_owned()))
                        } else {
                            None
                        }
                    })
            })
            .or_else(|| sys_opt.map(Cow::Owned))
    }

    fn select_system_country_code(&self) {
        if let Some(model) = self.model() {
            let position = self
                .imp()
                .system_country_code
                .borrow()
                .as_deref()
                .and_then(|country| model.country_code_pos(country));

            self.set_selected_country_code(position);
        }
    }

    fn highlight_calling_code(&self) {
        let imp = self.imp();

        let attr_list = pango::AttrList::new();

        let (pos_start, pos_end) = imp.calling_code_bounds.get();
        if pos_start < pos_end {
            let mut attr = pango::AttrInt::new_weight(pango::Weight::Bold);
            attr.set_start_index(pos_start as u32);
            attr.set_end_index(pos_end as u32);
            attr_list.insert(attr);

            let mut attr = pango::AttrInt::new_foreground_alpha(u16::MAX / 2);
            attr.set_start_index(pos_start as u32);
            attr.set_end_index(pos_end as u32);
            attr_list.insert(attr);
        }

        imp.entry_row.set_attributes(Some(&attr_list));
    }
}

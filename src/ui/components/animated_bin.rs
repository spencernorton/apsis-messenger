use std::sync::OnceLock;

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

mod imp {
    use super::*;

    #[derive(Debug, CompositeTemplate, Default)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/components/animated_bin.ui")]
    pub(crate) struct AnimatedBin {
        #[template_child]
        pub(super) stack: TemplateChild<gtk::Stack>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AnimatedBin {
        const NAME: &'static str = "ApsisAnimatedBin";
        type Type = super::AnimatedBin;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for AnimatedBin {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![glib::ParamSpecObject::builder::<gtk::Widget>("child")
                    .read_only()
                    .build()]
            })
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "child" => self.obj().child().to_value(),
                _ => unimplemented!(),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();

            self.stack.connect_transition_running_notify(|stack| {
                if !stack.is_transition_running() {
                    super::remove_hidden_children(stack);
                }
            });
        }

        fn dispose(&self) {
            self.stack.unparent();
        }
    }

    impl WidgetImpl for AnimatedBin {}

    #[gtk::template_callbacks]
    impl AnimatedBin {
        #[template_callback]
        fn on_stack_notify_visible_child(&self) {
            self.obj().notify("child");
        }
    }
}

glib::wrapper! {
    pub(crate) struct AnimatedBin(ObjectSubclass<imp::AnimatedBin>) @extends gtk::Widget;
}

impl AnimatedBin {
    pub(crate) fn child(&self) -> Option<gtk::Widget> {
        self.imp().stack.visible_child()
    }

    pub(crate) fn set_child<W: IsA<gtk::Widget>>(&self, child: &W) {
        let stack = &self.imp().stack;
        stack.add_child(child);
        stack.set_visible_child(child);
        // No transition runs with animations off or in a hidden window, so none ends either.
        if !stack.is_transition_running() {
            remove_hidden_children(stack);
        }
    }
}

fn remove_hidden_children(stack: &gtk::Stack) {
    let visible = stack.visible_child();
    let mut next = stack.first_child();
    while let Some(child) = next {
        next = child.next_sibling();
        if visible.as_ref() != Some(&child) {
            stack.remove(&child);
        }
    }
}

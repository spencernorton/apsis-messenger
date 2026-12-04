use std::cell::Cell;
use std::cell::RefCell;

use gtk::glib;
use gtk::graphene;
use gtk::gsk;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

const SNOW_SHADER: &[u8] = r#"
uniform float u_time;
uniform vec4 u_color;

float random(vec2 co) {
   return fract(sin(dot(co.xy,vec2(12.9898,78.233))) * 43758.5453);
}

float map(vec2 p) {
    float w = 0.05;
    p.y -= u_time * 0.05;
    vec2 idx = floor(p / w * 0.5 + 0.5);
    p.x += cos(u_time * random(idx)) * 0.01;
    float r = sin(random(idx)) * 0.005 + 0.001;
    p = mod(p + w, w * 2.) - w;
    float d = length(p - 0.03 * vec2(cos(idx.y), cos(idx.x))) - r;
    float color = d < 0.0 ? 0.5 : 0.0;
    color *= (sin(u_time * random(idx)) + 1.0) / 2.0;
	return color;
}

void mainImage(out vec4 fragColor,
               in vec2 fragCoord,
               in vec2 resolution,
               in vec2 uv) {

    float sum = 0;
    // anti-aliasing
    for (float i = -0.5; i < 1.5; i += 0.2) {
        for (float j = -0.5; j < 1.5; j += 0.2) {
            vec2 uv2 = (fragCoord.xy + vec2(i, j)) / resolution.yy * 0.2;
            sum += map(uv2);
        }
    }
    sum /= 25;

	fragColor = u_color * sum;
}
"#
.as_bytes();

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Snow {
        pub(super) snow_shader: RefCell<Option<gsk::GLShader>>,
        pub(super) time_start: Cell<i64>,
        pub(super) tick_id: RefCell<Option<gtk::TickCallbackId>>,
        pub(super) suspend_handler:
            RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>,
        pub(super) active_handler:
            RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Snow {
        const NAME: &'static str = "ApsisSnow";
        type Type = super::Snow;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Snow {
        fn constructed(&self) {
            if !super::Snow::correct_date() {
                self.obj().set_visible(false);
            }
        }

        fn dispose(&self) {
            self.obj().stop_watching();
        }
    }

    impl WidgetImpl for Snow {
        fn map(&self) {
            self.parent_map();
            if !super::Snow::correct_date() {
                return;
            }
            let obj = self.obj();
            if let Some(window) = obj.root().and_downcast::<gtk::Window>() {
                let weak_obj = obj.downgrade();
                let s_id = window.connect_suspended_notify(move |_| {
                    if let Some(obj) = weak_obj.upgrade() {
                        obj.sync_tick();
                    }
                });
                self.suspend_handler.replace(Some((window.downgrade(), s_id)));
                let weak_obj = obj.downgrade();
                let a_id = window.connect_is_active_notify(move |_| {
                    if let Some(obj) = weak_obj.upgrade() {
                        obj.sync_tick();
                    }
                });
                self.active_handler.replace(Some((window.downgrade(), a_id)));
            }
            obj.sync_tick();
        }

        fn unmap(&self) {
            self.obj().stop_watching();
            self.parent_unmap();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            widget.ensure_shader();

            if let Some(shader) = &*self.snow_shader.borrow() {
                let Some(clock) = widget.frame_clock() else {
                    return;
                };
                let frame_time = clock.frame_time();
                let time = (frame_time - self.time_start.get()) as f32 / 1000000.0;

                let color = self.obj().color();
                let color =
                    graphene::Vec4::new(color.red(), color.green(), color.blue(), color.alpha());
                let args_builder = gsk::ShaderArgsBuilder::new(shader, None);

                args_builder.set_float(0, time);
                args_builder.set_vec4(1, &color);

                let wigth = widget.width() as f32;
                let height = widget.height() as f32;
                let bounds = graphene::Rect::new(0.0, 0.0, wigth, height);

                snapshot.push_gl_shader(shader, &bounds, args_builder.to_args());
                snapshot.pop();
            }
        }
    }
}

glib::wrapper! {
    pub struct Snow(ObjectSubclass<imp::Snow>)
        @extends gtk::Widget;
}

impl Snow {
    fn stop_watching(&self) {
        let imp = self.imp();
        if let Some(tick) = imp.tick_id.take() {
            tick.remove();
        }
        if let Some((w, id)) = imp.suspend_handler.take() {
            if let Some(w) = w.upgrade() {
                w.disconnect(id);
            }
        }
        if let Some((w, id)) = imp.active_handler.take() {
            if let Some(w) = w.upgrade() {
                w.disconnect(id);
            }
        }
    }

    fn sync_tick(&self) {
        let imp = self.imp();
        let should_run = self.is_mapped()
            && self.is_visible()
            && !self
                .root()
                .and_downcast::<gtk::Window>()
                .is_some_and(|w| w.is_suspended() || !w.is_active());
        if should_run {
            if imp.tick_id.borrow().is_none() {
                let id = self.add_tick_callback(|widget, _clock| {
                    widget.queue_draw();
                    glib::ControlFlow::Continue
                });
                imp.tick_id.replace(Some(id));
            }
        } else if let Some(tick) = imp.tick_id.take() {
            tick.remove();
        }
    }

    fn correct_date() -> bool {
        match glib::DateTime::now_local() {
            Ok(date_time) => {
                let month = date_time.month();
                let day = date_time.day_of_month();
                match month {
                    12 => day >= 24,
                    1 => day <= 5,
                    _ => false,
                }
            }
            Err(_) => false,
        }
    }

    fn ensure_shader(&self) {
        let imp = self.imp();
        if imp.snow_shader.borrow().is_none() {
            let Some(renderer) = self.native().and_then(|n| n.renderer()) else {
                return;
            };

            let shader = {
                let bytes = glib::Bytes::from_static(SNOW_SHADER);
                let shader = gsk::GLShader::from_bytes(&bytes);
                match shader.compile(&renderer) {
                    Err(e) => {
                        // That shader isn't important
                        log::error!("Couldn't compile snow shader: {}", e);
                        self.set_visible(false);
                        None
                    }
                    Ok(_) => Some(shader),
                }
            };

            imp.snow_shader.replace(shader);
            imp.time_start.set(self.frame_clock().unwrap().frame_time());
        }
    }
}

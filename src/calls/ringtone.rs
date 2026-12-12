use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gstreamer as gst;
use gstreamer::prelude::*;
use gtk::glib;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RingtoneKind {
    Incoming,
    OutgoingRingback,
}

pub(crate) struct RingtonePlayer {
    pipeline: Option<gst::Pipeline>,
    volume: Option<gst::Element>,
    timer_id: Option<glib::SourceId>,
}

impl RingtonePlayer {
    #[cfg(feature = "qa")]
    pub(crate) fn start(kind: RingtoneKind) -> Self {
        Self::start_on(kind, None)
    }

    /// Starts the tone on `output_device` (a sound server sink name), or on
    /// the default output when there is none or it cannot be used.
    pub(crate) fn start_on(kind: RingtoneKind, output_device: Option<&str>) -> Self {
        if gst::init().is_err() {
            return Self {
                pipeline: None,
                volume: None,
                timer_id: None,
            };
        }

        let pipeline = gst::Pipeline::new();
        let Ok(src) = gst::ElementFactory::make("audiotestsrc")
            .name("ringtone-src")
            .property("is-live", true)
            .property_from_str("wave", "sine")
            .property("freq", initial_freq(kind))
            .build()
        else {
            return Self {
                pipeline: None,
                volume: None,
                timer_id: None,
            };
        };

        let Ok(volume) = gst::ElementFactory::make("volume")
            .name("ringtone-volume")
            .property("volume", initial_volume(kind))
            .build()
        else {
            return Self {
                pipeline: None,
                volume: None,
                timer_id: None,
            };
        };

        let Ok(convert) = gst::ElementFactory::make("audioconvert")
            .name("ringtone-conv")
            .build()
        else {
            return Self {
                pipeline: None,
                volume: None,
                timer_id: None,
            };
        };

        let Ok(resample) = gst::ElementFactory::make("audioresample")
            .name("ringtone-resamp")
            .build()
        else {
            return Self {
                pipeline: None,
                volume: None,
                timer_id: None,
            };
        };

        let sink = configured_sink(output_device)
            .ok_or(())
            .or_else(|_| {
                gst::ElementFactory::make("pipewiresink")
                    .name("ringtone-sink")
                    .property("async", false)
                    .build()
            })
            .or_else(|_| {
                gst::ElementFactory::make("pulsesink")
                    .name("ringtone-sink")
                    .property("async", false)
                    .build()
            })
            .or_else(|_| {
                gst::ElementFactory::make("fakesink")
                    .name("ringtone-sink")
                    .property("async", false)
                    .build()
            });
        let Ok(sink) = sink else {
            return Self {
                pipeline: None,
                volume: None,
                timer_id: None,
            };
        };

        if pipeline
            .add_many([&src, &volume, &convert, &resample, &sink])
            .is_err()
            || gst::Element::link_many([&src, &volume, &convert, &resample, &sink]).is_err()
        {
            return Self {
                pipeline: None,
                volume: None,
                timer_id: None,
            };
        }

        if pipeline.set_state(gst::State::Playing).is_err() {
            let _ = pipeline.set_state(gst::State::Null);
            return Self {
                pipeline: None,
                volume: None,
                timer_id: None,
            };
        }

        let step = Rc::new(Cell::new(0u32));
        let src_weak = src.downgrade();
        let vol_weak = volume.downgrade();
        let timer_id = glib::timeout_add_local(Duration::from_millis(250), move || {
            let Some(src) = src_weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let Some(vol) = vol_weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let idx = step.get();
            step.set(idx.wrapping_add(1));
            let (freq, level) = cadence_step(kind, idx);
            if freq > 0.0 {
                src.set_property("freq", freq);
            }
            vol.set_property("volume", level);
            glib::ControlFlow::Continue
        });

        Self {
            pipeline: Some(pipeline),
            volume: Some(volume),
            timer_id: Some(timer_id),
        }
    }

    pub(crate) fn stop(&mut self) {
        if let Some(id) = self.timer_id.take() {
            id.remove();
        }
        if let Some(vol) = self.volume.take() {
            vol.set_property("volume", 0.0f64);
            vol.set_property("mute", true);
        }
        if let Some(pipeline) = self.pipeline.take() {
            // Tear down off the GTK main thread so PipeWire/Pulse drain never freezes UI.
            std::thread::spawn(move || {
                let _ = pipeline.set_state(gst::State::Null);
            });
        }
    }
}

impl Drop for RingtonePlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The sink for the call output device the user chose, if one is set. The
/// sound server's sink names are the ones the call devices list holds.
fn configured_sink(device: Option<&str>) -> Option<gst::Element> {
    let device = device.map(str::trim).filter(|device| !device.is_empty())?;
    gst::ElementFactory::make("pulsesink")
        .name("ringtone-sink")
        .property("device", device)
        .property("async", false)
        .build()
        .ok()
}

fn initial_freq(kind: RingtoneKind) -> f64 {
    match kind {
        RingtoneKind::Incoming => 523.25,
        RingtoneKind::OutgoingRingback => 440.0,
    }
}

fn initial_volume(kind: RingtoneKind) -> f64 {
    match kind {
        RingtoneKind::Incoming => 0.16,
        RingtoneKind::OutgoingRingback => 0.10,
    }
}

pub(crate) fn cadence_step(kind: RingtoneKind, tick: u32) -> (f64, f64) {
    match kind {
        RingtoneKind::Incoming => match tick % 14 {
            0 | 1 => (523.25, 0.16), // C5 chime
            2 => (523.25, 0.0),
            3 | 4 => (659.25, 0.16), // E5 chime
            _ => (523.25, 0.0),
        },
        RingtoneKind::OutgoingRingback => match tick % 14 {
            0..=3 => (440.0, 0.10), // 1.0s gentle ringback
            _ => (440.0, 0.0),
        },
    }
}

pub(crate) fn probe_ringtone_elements() -> Result<(), String> {
    gst::init().map_err(|e| format!("gst::init failed: {e}"))?;
    for name in ["audiotestsrc", "volume", "audioconvert", "audioresample"] {
        if gst::ElementFactory::find(name).is_none() {
            return Err(format!("missing ringtone element: {name}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cadence_cycles_between_active_and_silent() {
        let (f0, v0) = cadence_step(RingtoneKind::Incoming, 0);
        let (f3, v3) = cadence_step(RingtoneKind::Incoming, 3);
        let (_, v8) = cadence_step(RingtoneKind::Incoming, 8);
        assert!(f3 > f0 && v0 > 0.0 && v3 > 0.0);
        assert_eq!(v8, 0.0);

        let (_, rv0) = cadence_step(RingtoneKind::OutgoingRingback, 1);
        let (_, rv6) = cadence_step(RingtoneKind::OutgoingRingback, 6);
        assert!(rv0 > 0.0);
        assert_eq!(rv6, 0.0);
    }
}

//! Network adaptation policy for calls. Pure functions, no GStreamer.
//!
//! A long but steady round trip (satellite, VPN, intercontinental relay) is
//! not congestion, so bitrate follows packet loss and the *growth* of delay
//! over the path's own baseline, never the absolute round-trip time.

use std::collections::VecDeque;
use std::time::Duration;
use std::time::Instant;

use super::engine::CallQuality;

/// One reading of the live connection, taken from RTCP statistics.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct NetworkSample {
    pub(crate) rtt_ms: Option<u32>,
    pub(crate) jitter_ms: Option<f64>,
    /// Loss the peer reports on what we send.
    pub(crate) send_loss_pct: Option<f64>,
    /// Loss on what we receive.
    pub(crate) recv_loss_pct: Option<f64>,
}

impl NetworkSample {
    /// The worse of the two directions, when either is known.
    pub(crate) fn loss_pct(&self) -> Option<f64> {
        match (self.send_loss_pct, self.recv_loss_pct) {
            (Some(send), Some(recv)) => Some(send.max(recv)),
            (send, recv) => send.or(recv),
        }
    }

    fn worst_loss(&self) -> f64 {
        self.loss_pct().unwrap_or(0.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MediaPlan {
    pub(crate) opus_bps: i32,
    /// Expected loss handed to the Opus encoder to size its in-band FEC.
    pub(crate) opus_loss_hint: i32,
    pub(crate) video_bps: i32,
}

/// Lowest round trip seen over the last minute: the path's own delay.
#[derive(Debug, Default)]
pub(crate) struct RttBaseline {
    window: VecDeque<u32>,
}

impl RttBaseline {
    /// Samples arrive every 2 s, so 30 of them cover one minute.
    const WINDOW: usize = 30;

    pub(crate) fn observe(&mut self, rtt_ms: u32) -> u32 {
        if self.window.len() == Self::WINDOW {
            self.window.pop_front();
        }
        self.window.push_back(rtt_ms);
        self.window.iter().copied().min().unwrap_or(rtt_ms)
    }
}

/// 0 = clear path .. 3 = heavily congested.
fn congestion_tier(sample: &NetworkSample, baseline_rtt_ms: Option<u32>) -> u8 {
    let loss = sample.worst_loss();
    let mut tier = if loss >= 8.0 {
        3
    } else if loss >= 3.0 {
        2
    } else if loss >= 1.0 {
        1
    } else {
        0
    };
    // Delay climbing well past the path's baseline means a queue is filling
    // somewhere: back off before it turns into loss.
    if let (Some(rtt), Some(base)) = (sample.rtt_ms, baseline_rtt_ms) {
        let growth = rtt.saturating_sub(base);
        if growth >= 400 {
            tier = tier.max(2);
        } else if growth >= 150 && growth >= base / 2 {
            tier = tier.max(1);
        }
    }
    tier
}

pub(crate) fn plan_media(sample: &NetworkSample, baseline_rtt_ms: Option<u32>) -> MediaPlan {
    let (opus_bps, opus_loss_hint, video_bps) = match congestion_tier(sample, baseline_rtt_ms) {
        0 => (48_000, 5, 1_100_000),
        1 => (36_000, 10, 850_000),
        2 => (24_000, 15, 550_000),
        _ => (16_000, 25, 300_000),
    };
    MediaPlan {
        opus_bps,
        opus_loss_hint,
        video_bps,
    }
}

pub(crate) const PLAYOUT_MIN_MS: u32 = 80;
pub(crate) const PLAYOUT_MAX_MS: u32 = 500;

/// Receive buffer depth that rides out the measured jitter without adding
/// delay the network did not ask for.
pub(crate) fn playout_target_ms(sample: &NetworkSample) -> u32 {
    // RFC 3550 jitter is a smoothed mean deviation; real spikes run ~4x it.
    let mut target = 40.0 + 4.0 * sample.jitter_ms.unwrap_or(0.0).max(0.0);
    // A retransmission takes one round trip to arrive, so waiting for one
    // only pays off when the round trip is short.
    if sample.recv_loss_pct.unwrap_or(0.0) >= 0.5 {
        if let Some(rtt) = sample.rtt_ms.filter(|rtt| *rtt <= 120) {
            target = target.max(f64::from(rtt) * 1.5 + 20.0);
        }
    }
    (target.round() as u32).clamp(PLAYOUT_MIN_MS, PLAYOUT_MAX_MS)
}

/// How long the path must have needed less before the buffer shrinks.
const PLAYOUT_SHRINK_AFTER: Duration = Duration::from_secs(15);

/// Whether going from one depth to the other is worth an audible resize.
fn worth_resizing(from_ms: u32, to_ms: u32) -> bool {
    let diff = from_ms.abs_diff(to_ms);
    // Audio sinks ignore timing changes under 40 ms anyway.
    diff >= 40 && diff * 4 >= from_ms.min(to_ms)
}

/// Receive buffer depth with hysteresis. Every resize is a small audible
/// glitch and a moment of echo. `wanted_ms` follows the readings: deeper at
/// once (a buffer that is too shallow glitches all the time), shallower only
/// after the path has stayed calm. The buffer takes a shallower `wanted_ms`
/// at once, and a deeper one only when a second reading asks for a deeper
/// buffer worth a resize while it is still wanted. Both ends starting up read
/// as 10 to 25 ms of jitter for the first seconds of a call over a slow link
/// (lab, `qa-call-netem.sh latency`); deepening for one such reading cost two
/// resizes and at least 15 s of added delay. Two readings of 20 ms or more
/// still deepen it. A spike that comes back only after `wanted_ms` has lapsed
/// (15 s of calm) counts as a first one again. The step goes to `wanted_ms`,
/// so it can be smaller than a resize is worth alone when `wanted_ms` moved
/// between the two askings.
#[derive(Debug)]
pub(crate) struct Playout {
    depth_ms: u32,
    /// The depth the readings call for: deeper at once, shallower after 15 s
    /// of calm. Never less than `depth_ms`.
    wanted_ms: u32,
    /// Last time the path still needed `wanted_ms`.
    needed_at: Instant,
}

impl Playout {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            depth_ms: PLAYOUT_MIN_MS,
            wanted_ms: PLAYOUT_MIN_MS,
            needed_at: now,
        }
    }

    pub(crate) fn depth_ms(&self) -> u32 {
        self.depth_ms
    }

    /// Returns the new depth when it has to change.
    pub(crate) fn update(&mut self, target_ms: u32, now: Instant) -> Option<u32> {
        // `wanted_ms` is still above the buffer, and this reading asks for a
        // deeper buffer worth a resize.
        let asked_again = self.wanted_ms > self.depth_ms
            && target_ms > self.depth_ms
            && worth_resizing(self.depth_ms, target_ms);
        let worth_it = worth_resizing(self.wanted_ms, target_ms);
        let shrink = worth_it && target_ms < self.wanted_ms;
        if !shrink || now.duration_since(self.needed_at) >= PLAYOUT_SHRINK_AFTER {
            self.needed_at = now;
            if worth_it {
                self.wanted_ms = target_ms;
            }
        }
        if self.wanted_ms < self.depth_ms || asked_again {
            self.depth_ms = self.wanted_ms;
            return Some(self.depth_ms);
        }
        None
    }
}

pub(crate) fn classify_call_quality(sample: &NetworkSample, ice_state: &str) -> CallQuality {
    let ice = ice_state.to_ascii_lowercase();
    if ice.contains("failed") || ice.contains("disconnected") {
        return CallQuality::Poor;
    }
    let loss = sample.worst_loss();
    let jitter = sample.jitter_ms.unwrap_or(0.0);
    let rtt = sample.rtt_ms.unwrap_or(0);
    // Delay alone makes a call laggy, not broken: it never rates below Fair.
    if loss >= 8.0 || jitter >= 120.0 {
        CallQuality::Poor
    } else if loss >= 3.0 || jitter >= 60.0 || rtt >= 800 {
        CallQuality::Fair
    } else if loss >= 1.0 || jitter >= 30.0 || rtt >= 300 {
        CallQuality::Good
    } else {
        CallQuality::Excellent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(rtt: u32, jitter: f64, loss: f64) -> NetworkSample {
        NetworkSample {
            rtt_ms: Some(rtt),
            jitter_ms: Some(jitter),
            send_loss_pct: Some(loss),
            recv_loss_pct: Some(loss),
        }
    }

    #[test]
    fn steady_high_latency_keeps_full_bitrate() {
        let clean = plan_media(&sample(20, 2.0, 0.0), Some(20));
        // 600 ms round trip, no loss, baseline equally high: a satellite hop.
        let satellite = plan_media(&sample(600, 5.0, 0.0), Some(590));
        assert_eq!(satellite, clean);
        assert_eq!(satellite.video_bps, 1_100_000);
        // Even with no baseline yet, latency alone must not cut bitrate.
        assert_eq!(plan_media(&sample(900, 5.0, 0.0), None), clean);
    }

    #[test]
    fn loss_and_delay_growth_back_off() {
        let clean = plan_media(&sample(40, 2.0, 0.0), Some(40));
        let lossy = plan_media(&sample(40, 2.0, 4.0), Some(40));
        assert!(lossy.video_bps < clean.video_bps && lossy.opus_bps < clean.opus_bps);
        assert!(lossy.opus_loss_hint > clean.opus_loss_hint);
        // Round trip ballooning from 40 to 300 ms with no loss yet: queue filling.
        let queueing = plan_media(&sample(300, 2.0, 0.0), Some(40));
        assert!(queueing.video_bps < clean.video_bps);
        // The same +60 ms on a 600 ms path is noise, not congestion.
        assert_eq!(plan_media(&sample(660, 2.0, 0.0), Some(600)), clean);
        let heavy = plan_media(&sample(40, 2.0, 12.0), Some(40));
        assert_eq!((heavy.opus_bps, heavy.video_bps), (16_000, 300_000));
    }

    #[test]
    fn plans_stay_inside_codec_limits() {
        for rtt in [5u32, 80, 300, 900, 3000] {
            for loss in [0.0, 0.9, 2.5, 6.0, 40.0] {
                let plan = plan_media(&sample(rtt, 10.0, loss), Some(5));
                assert!((16_000..=48_000).contains(&plan.opus_bps));
                assert!((5..=25).contains(&plan.opus_loss_hint));
                assert!((300_000..=1_100_000).contains(&plan.video_bps));
            }
        }
    }

    #[test]
    fn rtt_baseline_is_a_sliding_minimum() {
        let mut baseline = RttBaseline::default();
        assert_eq!(baseline.observe(600), 600);
        assert_eq!(baseline.observe(640), 600);
        assert_eq!(baseline.observe(580), 580);
        // The old minimum ages out once the path really changed.
        let mut last = 0;
        for _ in 0..RttBaseline::WINDOW {
            last = baseline.observe(900);
        }
        assert_eq!(last, 900);
    }

    #[test]
    fn playout_buffer_follows_jitter_not_latency() {
        // Clean path: no reason to hold 200 ms of audio.
        assert_eq!(playout_target_ms(&sample(20, 1.0, 0.0)), PLAYOUT_MIN_MS);
        // High latency with low jitter stays just as shallow.
        assert_eq!(playout_target_ms(&sample(700, 3.0, 0.0)), PLAYOUT_MIN_MS);
        // Jitter deepens it.
        assert_eq!(playout_target_ms(&sample(100, 40.0, 0.0)), 200);
        assert_eq!(playout_target_ms(&sample(100, 500.0, 0.0)), PLAYOUT_MAX_MS);
        // Short round trip with loss: leave room for a retransmission.
        assert_eq!(playout_target_ms(&sample(100, 1.0, 2.0)), 170);
        // Long round trip with loss: a retransmission cannot arrive in time.
        assert_eq!(playout_target_ms(&sample(400, 1.0, 2.0)), PLAYOUT_MIN_MS);
        assert_eq!(playout_target_ms(&NetworkSample::default()), PLAYOUT_MIN_MS);
    }

    #[test]
    fn playout_deepens_on_a_second_asking_and_shrinks_only_after_calm() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut playout = Playout::new(start);
        assert_eq!(playout.depth_ms(), PLAYOUT_MIN_MS);
        // A small difference is not worth an audible resize.
        assert_eq!(playout.update(110, at(2)), None);
        // The lab's call start: about 10, 25 and 18 ms of jitter, then calm. One
        // reading asks for a resize and no resize follows, then or later.
        assert_eq!(playout.update(82, at(4)), None);
        assert_eq!(playout.update(142, at(6)), None);
        assert_eq!(playout.update(113, at(8)), None);
        for seconds in (10..40).step_by(2) {
            assert_eq!(playout.update(80, at(seconds)), None);
        }
        // A spike after that one has lapsed is a first spike again.
        assert_eq!(playout.update(200, at(40)), None);
        for seconds in (42..56).step_by(2) {
            assert_eq!(playout.update(80, at(seconds)), None);
        }
        // It comes back while the depth it asked for is still wanted: deepen.
        assert_eq!(playout.update(200, at(56)), Some(200));
        // Deeper still needs a second asking of its own, and takes the depth
        // the readings settled on, not what the second one asked for.
        assert_eq!(playout.update(300, at(58)), None);
        // Neither a reading below the buffer nor one too close above it is a
        // second asking.
        assert_eq!(playout.update(80, at(59)), None);
        assert_eq!(playout.update(245, at(59)), None);
        assert_eq!(playout.update(260, at(60)), Some(300));
        assert_eq!(playout.update(322, at(62)), None);
        // Calm again, but not for long enough yet.
        assert_eq!(playout.update(200, at(64)), None);
        // A spike the current depth already covers restarts the wait.
        assert_eq!(playout.update(290, at(72)), None);
        assert_eq!(playout.update(80, at(84)), None);
        // 15 s of calm since the depth was last needed.
        assert_eq!(playout.update(80, at(88)), Some(80));
        assert_eq!(playout.depth_ms(), 80);
    }

    #[test]
    fn playout_resizes_no_more_often_than_deepening_at_once_would() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut playout = Playout::new(start);
        // About 25, 20 and 31 ms of jitter: one step, to what the first reading
        // asked for, where deepening at once also made one.
        assert_eq!(playout.update(142, at(2)), None);
        assert_eq!(playout.update(120, at(4)), Some(142));
        assert_eq!(playout.update(164, at(6)), None);
        // An 18 ms floor with a spike every 20 s: the floor keeps 142 wanted.
        for seconds in (8..22).step_by(2) {
            assert_eq!(playout.update(112, at(seconds)), None);
        }
        assert_eq!(playout.update(142, at(22)), None);
        // Calm: one step down, 15 s after the last reading that needed 142.
        assert_eq!(playout.update(80, at(36)), None);
        assert_eq!(playout.update(80, at(37)), Some(80));
    }

    #[test]
    fn playout_second_asking_takes_the_wanted_depth() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let first_then = |first: u32, second: u32| {
            let mut playout = Playout::new(start);
            assert_eq!(playout.update(first, at(2)), None);
            (playout.update(second, at(4)), playout)
        };
        // A second asking for a little more: the first one's depth.
        assert_eq!(first_then(142, 164).0, Some(142));
        // For much more: its own.
        assert_eq!(first_then(142, 300).0, Some(300));
        // For less: still the first one's, and the wait to shrink runs from
        // the first reading, the last one that needed that depth.
        let (step, mut playout) = first_then(300, 142);
        assert_eq!(step, Some(300));
        for seconds in (6..17).step_by(2) {
            assert_eq!(playout.update(80, at(seconds)), None);
        }
        assert_eq!(playout.update(80, at(18)), Some(80));

        // The wanted depth dropped between the two askings: the step goes to
        // what is wanted now (30 ms here, less than a resize is worth alone).
        let mut playout = Playout::new(start);
        assert_eq!(playout.update(300, at(2)), None);
        for seconds in (4..19).step_by(2) {
            assert_eq!(playout.update(110, at(seconds)), None);
        }
        assert_eq!(playout.update(130, at(20)), Some(110));

        // A deeper depth that was wanted but never taken lapses with the rest.
        let mut playout = Playout::new(start);
        assert_eq!(playout.update(142, at(2)), None);
        assert_eq!(playout.update(120, at(4)), Some(142));
        assert_eq!(playout.update(200, at(6)), None);
        for seconds in (8..21).step_by(2) {
            assert_eq!(playout.update(80, at(seconds)), None);
        }
        assert_eq!(playout.update(80, at(22)), Some(80));
    }

    #[test]
    fn quality_rates_media_health_not_distance() {
        assert_eq!(classify_call_quality(&sample(20, 2.0, 0.0), "Connected"), CallQuality::Excellent);
        // Steady 600 ms round trip with clean media is a good call that lags.
        assert_eq!(classify_call_quality(&sample(600, 4.0, 0.0), "Connected"), CallQuality::Good);
        assert_eq!(classify_call_quality(&sample(1200, 4.0, 0.0), "Connected"), CallQuality::Fair);
        assert_eq!(classify_call_quality(&sample(40, 2.0, 4.0), "Connected"), CallQuality::Fair);
        assert_eq!(classify_call_quality(&sample(40, 150.0, 0.0), "Connected"), CallQuality::Poor);
        assert_eq!(classify_call_quality(&sample(40, 2.0, 10.0), "Connected"), CallQuality::Poor);
        assert_eq!(classify_call_quality(&sample(20, 2.0, 0.0), "Failed"), CallQuality::Poor);
        assert_eq!(classify_call_quality(&NetworkSample::default(), "Checking"), CallQuality::Excellent);
    }
}

//! The freeze watchdog: notices when the picture stops changing while playback says it is playing.
//!
//! The engine samples a few counters every half second (engine.rs, bus thread) and feeds them to `Watchdog::step`. Two
//! frame counters are watched: the frames handed to the display layer (ours, exact) and the frames the layer itself
//! reports as shown (its performance metrics, read every second and reported a second or two late; only while the
//! window is on screen, since macOS does not draw a covered window). When playback should be moving (playing, not
//! paused, buffering or seeking, first frame shown) and either counter stays flat for `after_s`, the video is stalled;
//! the stall ends when every counter that stopped has moved again, or when playback stops being expected to move
//! (pause, seek, buffering, end). Pure logic with no clock of its own, so it is tested directly.
use serde::Serialize;

/// One reading of the counters. `at` is seconds on any monotonic clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sample {
    pub at: f64,
    /// Playback is expected to move: playing, not paused, buffering or seeking, and the first frame was shown.
    pub expected: bool,
    /// Frames handed to the layer.
    pub enqueued: i64,
    /// Frames the layer reports as shown; None while that count is not usable (window not on screen, stale counters).
    pub shown: Option<i64>,
    pub position_s: Option<f64>,
    pub audio_buffers: i64,
    pub layer_clock_ns: i64,
}

/// What still moved during a stall, against the last reading before the picture stopped.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Stall {
    /// Seconds since the counter that stopped last moved.
    pub for_s: f64,
    /// Playback position when it last moved.
    pub position_s: Option<f64>,
    pub position_advancing: bool,
    pub audio_advancing: bool,
    pub enqueued_advancing: bool,
    pub layer_clock_advancing: bool,
    /// Which counter stopped: "enqueued" (no frame reached the layer) or "shown" (the layer showed none of the frames
    /// it was given).
    pub signal: &'static str,
}

#[derive(Debug, PartialEq)]
pub enum Event {
    None,
    /// The picture just stopped.
    Stalled(Stall),
    /// The stall ended. `resumed` is true when frames moved again, false when playback stopped being expected to move.
    Cleared {
        stall: Stall,
        resumed: bool,
    },
}

pub struct Watchdog {
    after_s: f64,
    last: Option<Sample>,
    /// The last readings where each counter moved (or the watch was re-armed).
    enqueued_at: Option<Sample>,
    shown_at: Option<Sample>,
    /// While stalled: the reading the stall is measured from, which counter stopped, and when it was reported.
    stall: Option<(Sample, &'static str, f64)>,
}

impl Watchdog {
    /// `after_s` <= 0 turns the watchdog off.
    pub fn new(after_s: f64) -> Self {
        Self {
            after_s,
            last: None,
            enqueued_at: None,
            shown_at: None,
            stall: None,
        }
    }

    /// The current stall as of the last reading, if any.
    pub fn current(&self) -> Option<Stall> {
        let (base, signal, _) = self.stall?;
        Some(stall(&base, &self.last?, signal))
    }

    fn rearm(&mut self, s: Sample) {
        self.enqueued_at = Some(s);
        self.shown_at = s.shown.map(|_| s);
    }

    pub fn step(&mut self, s: Sample) -> Event {
        let prev = self.last.replace(s);
        if self.after_s <= 0.0 {
            return Event::None;
        }
        if !s.expected {
            let ended = self.current();
            self.stall = None;
            self.rearm(s);
            return ended.map_or(Event::None, |stall| Event::Cleared { stall, resumed: false });
        }
        // A fresh start (first reading, or expected again after a pause, seek or buffering) starts the clocks again.
        let Some(prev) = prev.filter(|p| p.expected) else {
            self.rearm(s);
            return Event::None;
        };
        if s.enqueued != prev.enqueued {
            self.enqueued_at = Some(s);
        }
        match s.shown {
            None => self.shown_at = None,
            Some(n) if prev.shown != Some(n) || self.shown_at.is_none() => self.shown_at = Some(s),
            Some(_) => {}
        }
        let enq = self.enqueued_at.unwrap_or(s);
        if let Some((_, _, reported)) = self.stall {
            // Over when every counter has moved since the stall was reported (the shown count lags, so both must).
            let shown_moved = self.shown_at.is_none_or(|x| x.at >= reported);
            if enq.at >= reported && shown_moved {
                let ended = self.current();
                self.stall = None;
                return ended.map_or(Event::None, |stall| Event::Cleared { stall, resumed: true });
            }
            return Event::None;
        }
        // The counter that has been flat the longest decides.
        let (base, signal) = match self.shown_at {
            Some(sh) if sh.at < enq.at => (sh, "shown"),
            _ => (enq, "enqueued"),
        };
        if s.at - base.at >= self.after_s {
            self.stall = Some((base, signal, s.at));
            return Event::Stalled(stall(&base, &s, signal));
        }
        Event::None
    }
}

fn stall(p: &Sample, s: &Sample, signal: &'static str) -> Stall {
    Stall {
        for_s: ((s.at - p.at) * 10.0).round() / 10.0,
        position_s: p.position_s.map(|x| (x * 1000.0).round() / 1000.0),
        position_advancing: matches!((p.position_s, s.position_s), (Some(a), Some(b)) if b - a > 0.2),
        audio_advancing: s.audio_buffers > p.audio_buffers,
        enqueued_advancing: s.enqueued > p.enqueued,
        layer_clock_advancing: s.layer_clock_ns - p.layer_clock_ns > 200_000_000,
        signal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Playback at 60 fps sampled every 0.5 s from `t0` for `secs`. `freeze` = (from, to): no frame reaches the layer;
    /// `layer_freeze` = (from, to): frames reach the layer but it shows none. The layer's shown count lags 2 s.
    fn run(w: &mut Watchdog, secs: f64, freeze: Option<(f64, f64)>, layer_freeze: Option<(f64, f64)>) -> Vec<(f64, Event)> {
        let in_span = |sp: Option<(f64, f64)>, t: f64| sp.is_some_and(|(a, b)| t >= a && t < b);
        let (mut t, mut enq, mut shown_hist, mut events) = (0.0, 0i64, vec![], vec![]);
        while t < secs {
            if !in_span(freeze, t) {
                enq += 30;
            }
            let shown_now = if in_span(layer_freeze, t) {
                shown_hist.last().copied().unwrap_or(0)
            } else {
                enq
            };
            shown_hist.push(shown_now);
            let lagged = shown_hist[shown_hist.len().saturating_sub(5)];
            let s = Sample {
                at: t,
                expected: true,
                enqueued: enq,
                shown: Some(lagged),
                position_s: Some(t),
                audio_buffers: (t * 50.0) as i64,
                layer_clock_ns: (t * 1e9) as i64,
            };
            let e = w.step(s);
            if e != Event::None {
                events.push((t, e));
            }
            t += 0.5;
        }
        events
    }

    #[test]
    fn smooth_playback_never_stalls() {
        let ev = run(&mut Watchdog::new(3.0), 600.0, None, None);
        assert!(ev.is_empty(), "{ev:?}");
    }

    #[test]
    fn frames_that_stop_reaching_the_layer_are_reported_after_the_threshold_and_cleared_when_they_resume() {
        let mut w = Watchdog::new(3.0);
        // No frame reaches the layer from 169 s for 20 s while audio and position go on (the case seen in the drops
        // study).
        let ev = run(&mut w, 240.0, Some((169.0, 189.0)), None);
        assert_eq!(ev.len(), 2, "{ev:?}");
        let (t, Event::Stalled(s)) = &ev[0] else { panic!("{ev:?}") };
        assert_eq!(*t, 171.5, "reported at {t}");
        assert_eq!(s.signal, "enqueued");
        assert!(s.position_advancing && s.audio_advancing && !s.enqueued_advancing && s.layer_clock_advancing);
        let (t, Event::Cleared { stall, resumed }) = &ev[1] else {
            panic!("{ev:?}")
        };
        assert!(*resumed);
        // Cleared once the lagging shown count moves too (2 s after frames reach the layer again).
        assert!((189.0..=191.5).contains(t), "cleared at {t}");
        assert!(stall.for_s >= 20.0, "{stall:?}");
        assert!(w.current().is_none());
    }

    #[test]
    fn a_layer_that_stops_showing_frames_it_is_given_is_reported_too() {
        let ev = run(&mut Watchdog::new(3.0), 120.0, None, Some((50.0, 70.0)));
        let (_, Event::Stalled(s)) = &ev[0] else { panic!("{ev:?}") };
        assert_eq!(s.signal, "shown");
        assert!(s.enqueued_advancing);
        assert!(matches!(ev[1], (_, Event::Cleared { resumed: true, .. })), "{ev:?}");
    }

    #[test]
    fn a_short_gap_is_not_a_stall() {
        let ev = run(&mut Watchdog::new(3.0), 60.0, Some((10.0, 12.5)), None);
        assert!(ev.is_empty(), "{ev:?}");
    }

    #[test]
    fn pause_seek_and_buffering_never_count_and_clear_a_stall() {
        let mut w = Watchdog::new(3.0);
        let base = Sample {
            expected: true,
            enqueued: 100,
            shown: Some(90),
            ..Default::default()
        };
        // Paused (not expected) for a minute with no frames: nothing.
        for i in 0..120 {
            let e = w.step(Sample {
                at: i as f64 * 0.5,
                expected: false,
                ..base
            });
            assert_eq!(e, Event::None);
        }
        // Expected again: the clock starts from the resume, not from the pause.
        assert_eq!(w.step(Sample { at: 60.0, ..base }), Event::None);
        assert_eq!(w.step(Sample { at: 62.5, ..base }), Event::None);
        assert!(matches!(w.step(Sample { at: 63.0, ..base }), Event::Stalled(_)));
        assert!(w.current().is_some());
        // The user pauses during the stall: it ends without frames having resumed.
        let e = w.step(Sample {
            at: 64.0,
            expected: false,
            ..base
        });
        assert!(matches!(e, Event::Cleared { resumed: false, .. }), "{e:?}");
        assert!(w.current().is_none());
    }

    #[test]
    fn off_when_threshold_is_zero() {
        let ev = run(&mut Watchdog::new(0.0), 60.0, Some((5.0, 50.0)), None);
        assert!(ev.is_empty());
    }

    #[test]
    fn a_covered_window_is_not_a_freeze() {
        let mut w = Watchdog::new(3.0);
        let s = Sample {
            expected: true,
            enqueued: 500,
            shown: Some(500),
            ..Default::default()
        };
        assert_eq!(w.step(Sample { at: 0.0, ..s }), Event::None);
        // The window is covered: the shown count is not usable, frames keep reaching the layer.
        for i in 1..20 {
            let e = w.step(Sample {
                at: i as f64 * 0.5,
                enqueued: 500 + i * 30,
                shown: None,
                ..s
            });
            assert_eq!(e, Event::None);
        }
    }
}

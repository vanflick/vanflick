//! The clock the presenter times frames by.
//!
//! Frames are held until their running time is within the lookahead of "now", and the display layer's own clock (a
//! CMTimebase on the host clock) is kept on the same running time so the layer presents each frame at its moment. "Now"
//! is the pipeline's running time: its clock minus its base time, which is the audio sink's clock while there is sound,
//! so the picture waits for the sound. In the soak of 2026-12-07 the pipeline clock of a fresh pipeline after a loop
//! restart stood still for the rest of the video: the running time read exactly 0, the layer's clock was pulled back to
//! it every few milliseconds, and every frame after the seventh waited for a time that never came, while audio and the
//! position went on.
//!
//! So the layer's clock is set from the pipeline clock only when that moves. While it stands still the layer's clock runs
//! on from where it was and frames are timed by it; a second of that counts as a fallback (recorded and logged). When
//! the pipeline clock moves again the layer follows it, back or forward, so the picture is in step with the sound again.
//! A pipeline clock that moves but is still behind its base time (a fresh pipeline, for its latency) is followed as
//! before: the running time is 0 and frames wait, as the sound does. Pure logic with no clock of its own, so it is tested
//! directly.

/// What to do to the layer's clock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    None,
    /// Set the layer's clock to this running time (ns) and run it at rate 1.
    SetTime(i64),
    /// Stop the layer's clock (rate 0).
    Stop,
}

/// A change worth recording.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    None,
    /// The pipeline clock has stood still for `STILL_S` while playing: frames are timed by the layer's clock.
    /// `clock_s`: the running time where it stands (negative when it stands behind its base time).
    FellBack {
        clock_s: f64,
    },
    /// The pipeline clock moves again, `after_s` seconds after it stopped; the layer's clock was `jump_s` ahead of it
    /// (the picture waits that long for the sound) or behind (negative).
    CaughtUp {
        after_s: f64,
        jump_s: f64,
    },
}

/// A pipeline clock whose reading has not changed this long while playing stands still: a fallback.
pub const STILL_S: f64 = 1.0;
/// The layer's clock is set again when it drifts this far from the pipeline's running time (read when that moves).
const DRIFT_NS: i64 = 2_000_000;

#[derive(Default)]
pub struct FrameClock {
    synced: bool,
    /// The last raw reading and when (seconds, caller's monotonic clock) it last changed.
    last_raw: Option<(i64, f64)>,
    /// When the pipeline clock stopped, once that counted as a fallback.
    still_since: Option<f64>,
    /// The last running time returned, and when.
    last_now: Option<(i64, f64)>,
}

impl FrameClock {
    /// One reading. `at`: seconds on any monotonic clock. `raw`: the pipeline clock minus its base time in ns (negative
    /// when the clock is behind its base time; None without a clock). `layer`: the layer's clock now (ns).
    /// Returns the running time to time frames by (None when not playing or without a clock), what to do to the layer's
    /// clock, and an event.
    pub fn step(&mut self, at: f64, playing: bool, raw: Option<i64>, layer: i64) -> (Option<i64>, Act, Event) {
        if !playing {
            let act = if self.synced { Act::Stop } else { Act::None };
            // Playing again sets a new base time: everything starts afresh.
            *self = FrameClock::default();
            return (None, act, Event::None);
        }
        let Some(raw) = raw else {
            return (None, Act::None, Event::None);
        };
        let changed_at = match self.last_raw {
            Some((r, t)) if r == raw => t,
            _ => at,
        };
        self.last_raw = Some((raw, changed_at));
        let moved = changed_at == at;
        let running = raw.max(0);
        let mut event = Event::None;
        if moved {
            if let Some(since) = self.still_since.take() {
                event = Event::CaughtUp {
                    after_s: round1(at - since),
                    jump_s: round1((layer - running) as f64 / 1e9),
                };
            }
        } else if self.still_since.is_none() && at - changed_at >= STILL_S {
            self.still_since = Some(changed_at);
            event = Event::FellBack {
                clock_s: round1(raw as f64 / 1e9),
            };
        }
        let act = if !self.synced {
            // Set again (a start, or after a flush or a new layer): from the pipeline clock, or while it stands still from
            // where frames were timed.
            match self.last_now {
                Some((t, when)) if !moved => Act::SetTime(t + ((at - when) * 1e9) as i64),
                _ => Act::SetTime(running),
            }
        } else if moved && (layer - running).abs() > DRIFT_NS {
            Act::SetTime(running)
        } else {
            Act::None
        };
        // Between moves of the pipeline clock, the layer's clock (set at the last move, running at rate 1) is the finer
        // reading, and while it stands still the only one.
        let now = match act {
            Act::SetTime(t) => t,
            _ if moved => running,
            _ => layer,
        };
        self.synced = true;
        self.last_now = Some((now, at));
        (Some(now), act, event)
    }

    /// The next reading must set the layer's clock again (after a flush or a new layer).
    pub fn resync(&mut self) {
        self.synced = false;
    }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A layer clock on the host clock: set to a time, then runs at rate 1 (or stands still at rate 0).
    struct Layer {
        anchor_ns: i64,
        anchor_at: f64,
        rate: f64,
    }
    impl Layer {
        fn new() -> Self {
            Layer {
                anchor_ns: 0,
                anchor_at: 0.0,
                rate: 0.0,
            }
        }
        fn now(&self, at: f64) -> i64 {
            self.anchor_ns + ((at - self.anchor_at) * self.rate * 1e9) as i64
        }
        fn apply(&mut self, at: f64, act: Act) {
            match act {
                Act::None => {}
                Act::SetTime(t) => (self.anchor_ns, self.anchor_at, self.rate) = (t, at, 1.0),
                Act::Stop => (self.anchor_ns, self.anchor_at, self.rate) = (self.now(at), at, 0.0),
            }
        }
    }

    /// Play `secs` at 60 fps with the pull thread's rule (hold a frame until rt <= now + 100 ms), reading every 5 ms.
    /// `raw(at)` is the pipeline clock minus its base time. Returns the frames released, the events and the last "now".
    fn play(secs: f64, raw: impl Fn(f64) -> i64) -> (usize, Vec<Event>, i64) {
        let mut c = FrameClock::default();
        let mut layer = Layer::new();
        let (mut released, mut events, mut at, mut last) = (0usize, vec![], 0.0, 0);
        while at < secs {
            let (now, act, ev) = c.step(at, true, Some(raw(at)), layer.now(at));
            layer.apply(at, act);
            if ev != Event::None {
                events.push(ev);
            }
            last = now.expect("playing with a clock");
            while (released as i64) * 1_000_000_000 / 60 <= last + 100_000_000 {
                released += 1;
            }
            at += 0.005;
        }
        (released, events, last)
    }

    /// The rule before this change: the running time clamped at 0, the layer's clock set to it whenever it drifted 2 ms.
    fn play_old_rule(secs: f64, raw: impl Fn(f64) -> i64) -> usize {
        let (mut released, mut at) = (0usize, 0.0);
        while at < secs {
            let now = raw(at).max(0);
            while (released as i64) * 1_000_000_000 / 60 <= now + 100_000_000 {
                released += 1;
            }
            at += 0.005;
        }
        released
    }

    const S: i64 = 1_000_000_000;

    #[test]
    fn a_healthy_clock_times_frames_by_the_running_time() {
        // Behind by the latency for the first 50 ms of a start, as a fresh pipeline is, and read in 10 ms steps, as an
        // audio clock moves.
        let (n, ev, last) = play(60.0, |at| ((at - 0.05) * 100.0).floor() as i64 * 10_000_000);
        assert!((3600..=3610).contains(&n), "{n} frames in 60 s");
        assert!(ev.is_empty(), "{ev:?}");
        assert!((last - 59_950_000_000).abs() < 20_000_000, "{last}");
    }

    #[test]
    fn a_clock_that_stops_right_after_a_restart_no_longer_freezes_the_picture() {
        // The soak's second freeze: after the restart the pipeline clock stopped at once and never moved again. The old
        // rule released the first 7 frames and then none for the rest of the video.
        let stopped = |at: f64| (at.min(0.001) * 1e9) as i64;
        assert_eq!(play_old_rule(540.0, stopped), 7);
        let (n, ev, _) = play(540.0, stopped);
        assert!(n >= 540 * 60, "only {n} frames in 9 minutes");
        assert_eq!(ev, vec![Event::FellBack { clock_s: 0.0 }]);
    }

    #[test]
    fn a_clock_that_stops_behind_its_base_time_no_longer_freezes_the_picture() {
        let behind = |_| -2 * S;
        assert_eq!(play_old_rule(60.0, behind), 7);
        let (n, ev, _) = play(60.0, behind);
        assert!(n >= 60 * 60 - 10, "{n} frames");
        assert_eq!(ev, vec![Event::FellBack { clock_s: -2.0 }]);
    }

    #[test]
    fn a_clock_that_stops_mid_video_and_runs_on_is_followed_again_without_a_jump() {
        // Stopped at 10 s for 5 s, then ran on from where the layer's clock is: no frame lost, no jump.
        let raw = |at: f64| if (10.0..15.0).contains(&at) { 10 * S } else { (at * 1e9) as i64 };
        let (n, ev, _) = play(30.0, raw);
        assert!(n >= 30 * 60, "{n} frames");
        assert_eq!(ev.len(), 2, "{ev:?}");
        assert_eq!(ev[0], Event::FellBack { clock_s: 10.0 });
        assert!(
            matches!(ev[1], Event::CaughtUp { after_s, jump_s } if (4.9..=5.1).contains(&after_s) && jump_s.abs() < 0.05),
            "{ev:?}"
        );
    }

    #[test]
    fn a_clock_that_runs_on_from_where_it_stopped_is_followed_back_so_the_picture_waits_for_the_sound() {
        // Stopped at 10 s for 5 s, then ran on from 10 s (the sound paused with it): the layer goes back 5 s and the
        // frames wait, so at the end the picture is where the sound is.
        let raw = |at: f64| {
            if at < 10.0 {
                (at * 1e9) as i64
            } else {
                ((at - 5.0).max(10.0) * 1e9) as i64
            }
        };
        let (n, ev, last) = play(30.0, raw);
        assert!(
            matches!(ev[..], [Event::FellBack { .. }, Event::CaughtUp { jump_s, .. }] if (4.9..=5.1).contains(&jump_s)),
            "{ev:?}"
        );
        assert!((last - 25 * S).abs() < 20_000_000, "{last}");
        assert!((25 * 60..=25 * 60 + 10).contains(&n), "{n} frames");
    }

    #[test]
    fn a_moving_clock_behind_its_base_time_makes_frames_wait_as_before() {
        // Started 5 s late but moving: frames wait for it, as the sound does, and nothing counts as a fallback.
        let raw = |at: f64| ((at - 5.0) * 1e9) as i64;
        let (n, ev, _) = play(30.0, raw);
        assert!(ev.is_empty(), "{ev:?}");
        assert_eq!(n, play_old_rule(30.0, raw));
    }

    #[test]
    fn a_new_layer_while_the_clock_stands_still_goes_on_from_where_frames_were_timed() {
        let mut c = FrameClock::default();
        let mut layer = Layer::new();
        let mut at = 0.0;
        while at < 20.0 {
            let (_, act, _) = c.step(at, true, Some(S), layer.now(at));
            layer.apply(at, act);
            at += 0.005;
        }
        // The layer is replaced: its clock is back at 0, stopped.
        layer = Layer::new();
        c.resync();
        let (now, act, _) = c.step(at, true, Some(S), layer.now(at));
        assert_eq!(
            now,
            Some(match act {
                Act::SetTime(t) => t,
                _ => panic!("{act:?}"),
            })
        );
        // Set to 1 s at the start, then 20 s on the layer's clock.
        assert!((now.unwrap() - 21 * S).abs() < 20_000_000, "{now:?}");
    }

    #[test]
    fn a_pause_stops_the_layer_and_starts_afresh() {
        let mut c = FrameClock::default();
        assert_eq!(c.step(0.0, true, Some(0), 0).1, Act::SetTime(0));
        assert_eq!(c.step(0.1, false, Some(S / 10), S / 10), (None, Act::Stop, Event::None));
        assert_eq!(c.step(0.2, false, None, S / 10).1, Act::None);
        // A long pause with the clock standing still is not a fallback.
        assert_eq!(
            c.step(100.0, true, Some(S / 10), S / 10),
            (Some(S / 10), Act::SetTime(S / 10), Event::None)
        );
    }

    #[test]
    fn drift_beyond_two_ms_sets_the_layer_again() {
        let mut c = FrameClock::default();
        c.step(0.0, true, Some(0), 0);
        assert_eq!(c.step(1.0, true, Some(S), S + 1_000_000).1, Act::None);
        assert_eq!(c.step(2.0, true, Some(2 * S), 2 * S + 3_000_000).1, Act::SetTime(2 * S));
        c.resync();
        assert_eq!(c.step(2.1, true, Some(2_100_000_000), 2_100_000_000).1, Act::SetTime(2_100_000_000));
    }
}

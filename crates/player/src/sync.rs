//! Where the sound is against the picture (docs/sync.md). Pure logic with no clock of its own, so it is tested directly;
//! engine.rs feeds it and puts its reading into status and player.log.
//!
//! Three things can move them apart, and each has its own number:
//! - what they play: each sink has a segment that says which part of the video its running time stands for. With sound
//!   and picture from two addresses, a seek that reaches only one of them leaves these seconds apart (`content_ms`);
//! - the output device: a sample is heard `output_delay_ms` after it was handed over, which the audio clock leaves out;
//! - the display layer's clock, which engine.rs holds that much behind the pipeline's (`picture_delay_ms`).
use serde::Serialize;

/// What part of the video a sink plays: at running time `rt_s` it is at `at_s` and moves on `rate` seconds per second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Track {
    pub rt_s: f64,
    pub at_s: f64,
    pub rate: f64,
}

impl Track {
    /// From a sink's segment. The playback rate is the segment's own times the one an element before the sink has
    /// already applied to the samples (scaletempo).
    pub fn of(seg: &gstreamer::FormattedSegment<gstreamer::ClockTime>) -> Option<Track> {
        let start = seg.start()?;
        Some(Track {
            rt_s: seg.to_running_time(start)?.nseconds() as f64 / 1e9,
            at_s: seg.to_stream_time(start)?.nseconds() as f64 / 1e9,
            rate: seg.rate() * seg.applied_rate(),
        })
    }
    fn at(&self, rt_s: f64) -> f64 {
        self.at_s + (rt_s - self.rt_s) * self.rate
    }
}

/// The reading, for status and the log.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Reading {
    /// How much later the sound is heard than its picture is shown, in ms (negative: earlier). The sum of the others.
    pub sound_late_ms: f64,
    /// The part of it that comes from playing different parts of the video.
    pub content_ms: f64,
    pub output_delay_ms: f64,
    /// How far the display layer's clock is behind the pipeline's.
    pub picture_delay_ms: f64,
    /// The speeds the two are played at.
    pub sound_rate: f64,
    pub picture_rate: f64,
    /// The pipeline's clock. Another one than the audio sink's own lets the sound wander up to 20 ms from it.
    pub clock: String,
}

/// `running_s`: the pipeline's running time. `layer_s`: the display layer's clock, read at the same moment.
pub fn read(sound: Track, picture: Track, running_s: f64, layer_s: f64, output_delay_s: f64, clock: &str) -> Reading {
    let ms = |s: f64| (s * 1e4).round() / 10.0 + 0.0; // + 0.0: never "-0"
    let rate = if picture.rate > 0.0 { picture.rate } else { 1.0 };
    let content = (picture.at(running_s) - sound.at(running_s)) / rate;
    let picture_delay = running_s - layer_s;
    Reading {
        sound_late_ms: ms(content + output_delay_s - picture_delay),
        content_ms: ms(content),
        output_delay_ms: ms(output_delay_s),
        picture_delay_ms: ms(picture_delay),
        sound_rate: sound.rate,
        picture_rate: picture.rate,
        clock: clock.to_string(),
    }
}

/// Differences below this between two readings are the clocks' own steps, not a change.
const CHANGED_MS: f64 = 20.0;
/// At most one line this often: sound and picture at different speeds change with every reading.
const EVERY_S: f64 = 10.0;

/// Decides when a reading is worth a line in the log: when it differs from the last one written and has held for two
/// readings in a row (the first after a seek or a change of output is still settling).
#[derive(Default)]
pub struct Reporter {
    written: Option<(f64, Reading)>,
    before: Option<Reading>,
}

impl Reporter {
    pub fn step(&mut self, at: f64, r: &Reading) -> bool {
        let differs = |a: &Reading, b: &Reading| {
            (a.sound_late_ms - b.sound_late_ms).abs() > CHANGED_MS
                || (a.output_delay_ms - b.output_delay_ms).abs() > 1.0
                || a.sound_rate != b.sound_rate
                || a.picture_rate != b.picture_rate
                || a.clock != b.clock
        };
        let apart = r.sound_rate != r.picture_rate;
        let settled = self.before.as_ref().is_some_and(|b| apart || !differs(b, r));
        self.before = Some(r.clone());
        let due = match &self.written {
            None => true,
            Some((t, w)) => at - t >= EVERY_S && differs(w, r),
        };
        if settled && due {
            self.written = Some((at, r.clone()));
        }
        settled && due
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gstreamer as gst;

    fn track(at_s: f64, rate: f64) -> Track {
        Track { rt_s: 0.0, at_s, rate }
    }

    #[test]
    fn in_step_with_the_picture_held_back_by_the_devices_delay() {
        let r = read(track(60.0, 1.0), track(60.0, 1.0), 5.0, 4.84, 0.16, "GstAudioSinkClock");
        assert_eq!((r.sound_late_ms, r.content_ms, r.picture_delay_ms), (0.0, 0.0, 160.0));
        // The old behaviour: the layer on the pipeline's clock.
        let r = read(track(60.0, 1.0), track(60.0, 1.0), 5.0, 5.0, 0.16, "GstAudioSinkClock");
        assert_eq!(r.sound_late_ms, 160.0);
    }

    #[test]
    fn a_seek_that_reached_only_the_picture_shows_as_seconds() {
        // Measured on the old code: restarted at 8.4 s, the sound began again at 0.
        let r = read(track(0.0, 1.0), track(8.4, 1.0), 3.0, 3.0, 0.0, "c");
        assert_eq!(r.sound_late_ms, 8400.0);
    }

    #[test]
    fn a_speed_that_reached_only_the_picture_grows() {
        // Measured on the old code at 1.25: 400 ms more with every marker (2 s of video, 1.6 s of playing).
        let late = |t| read(track(0.0, 1.0), track(0.0, 1.25), t, t, 0.0, "c").sound_late_ms;
        assert_eq!((late(1.6), late(3.2)), (320.0, 640.0));
    }

    #[test]
    fn a_segment_after_scaletempo_counts_its_speed_once() {
        gst::init().unwrap();
        let t = gst::ClockTime::from_seconds;
        let mut v = gst::FormattedSegment::<gst::ClockTime>::new();
        v.set_rate(1.25);
        v.set_start(t(60));
        v.set_time(t(60));
        let mut a = v.clone();
        a.set_rate(1.0);
        a.set_applied_rate(1.25);
        assert_eq!(Track::of(&v), Some(track(60.0, 1.25)));
        assert_eq!(Track::of(&a), Track::of(&v));
    }

    #[test]
    fn one_line_when_it_settles_and_one_when_it_changes() {
        let r = |late: f64, rate: f64| {
            let mut r = read(track(0.0, rate), track(0.0, 1.25), 0.0, 0.0, 0.0, "c");
            r.sound_late_ms = late;
            r
        };
        let mut p = Reporter::default();
        assert!(!p.step(0.0, &r(300.0, 1.25)), "the first reading may still be settling");
        assert!(!p.step(0.5, &r(1.0, 1.25)));
        assert!(p.step(1.0, &r(0.0, 1.25)));
        assert!(
            (3..100).all(|i| !p.step(i as f64 * 0.5, &r((i % 7) as f64, 1.25))),
            "steps of the clocks are no change"
        );
        assert!(!p.step(60.0, &r(160.0, 1.25)));
        assert!(p.step(60.5, &r(160.0, 1.25)));
        // Drifting apart: written every 10 s, not at every reading.
        let lines = (0..80)
            .filter(|i| p.step(61.0 + *i as f64 * 0.5, &r(*i as f64 * 100.0, 1.0)))
            .count();
        assert!((3..=4).contains(&lines), "{lines}");
    }
}

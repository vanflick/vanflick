//! What the audio sink receives, so silence is visible: the buffers it takes, the peak level of their samples, and,
//! after five seconds of playback, why nothing would be heard when that is the case (muted, volume 0, no audio stream,
//! no buffers reaching the sink, or no signal in them). Pure logic with no clock of its own, so it is tested directly;
//! engine.rs feeds it from a probe on the sink's pad and reads it for status and the log.
use std::time::Instant;

/// A level below this (dBFS) counts as no signal. Quiet speech or music peaks far above it.
pub const SILENT_DB: f64 = -60.0;
/// Seconds of playback before silence is judged (a video may start quietly).
pub const JUDGE_AFTER_S: f64 = 5.0;

/// The peak absolute sample value of interleaved samples in a raw audio format, from 0 to 1. None for a format this
/// does not read (the level is then unknown, not silent).
pub fn peak(format: &str, bytes: &[u8]) -> Option<f32> {
    let max = |it: &mut dyn Iterator<Item = f32>| it.fold(0f32, |m, v| m.max(v.abs()));
    match format {
        "F32LE" => Some(max(&mut bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)))),
        "S16LE" => Some(max(&mut bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b) as f32 / 32768.0))),
        "S32LE" => Some(max(&mut bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| i32::from_le_bytes(*b) as f32 / 2_147_483_648.0))),
        _ => None,
    }
}

/// dBFS of a peak (None for digital silence).
pub fn db(peak: f32) -> Option<f64> {
    (peak > 0.0).then(|| (20.0 * (peak as f64).log10() * 10.0).round() / 10.0)
}

/// The level meter on the sink's pad: the peak of each second, published when the second is over.
#[derive(Default)]
pub struct Meter {
    window_start: Option<Instant>,
    window_peak: f32,
    /// The peak of the last full second.
    pub last_peak: Option<f32>,
    /// Some second since the start had a signal above SILENT_DB.
    pub signal_seen: bool,
    /// The sample format at the sink (from its caps).
    pub format: Option<String>,
}

impl Meter {
    pub fn add(&mut self, now: Instant, peak: f32) {
        let start = *self.window_start.get_or_insert(now);
        self.window_peak = self.window_peak.max(peak);
        if now.duration_since(start).as_secs_f64() >= 1.0 {
            self.publish();
            self.window_start = Some(now);
        }
    }

    fn publish(&mut self) {
        self.last_peak = Some(self.window_peak);
        if db(self.window_peak).is_some_and(|d| d > SILENT_DB) {
            self.signal_seen = true;
        }
        self.window_peak = 0.0;
    }
}

/// Why nothing would be heard, or None when sound should come out. `sink`: an audio sink was linked. `buffers`: buffers
/// it took. `signal_seen`: a second with a level above SILENT_DB (None: the level cannot be read for this format).
pub fn silence(muted: bool, volume: f64, sink: bool, buffers: i64, signal_seen: Option<bool>) -> Option<&'static str> {
    if !sink {
        return Some("no audio stream");
    }
    if buffers == 0 {
        return Some("no audio buffers reach the sink");
    }
    if muted {
        return Some("muted");
    }
    if volume <= 0.0 {
        return Some("volume is 0");
    }
    if signal_seen == Some(false) {
        return Some("no signal in the audio");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn reads_the_peak_of_each_format() {
        let f: Vec<u8> = [0.25f32, -0.5, 0.1].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(peak("F32LE", &f), Some(0.5));
        let s: Vec<u8> = [100i16, -16384, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(peak("S16LE", &s), Some(0.5));
        let s32: Vec<u8> = [i32::MIN / 4].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(peak("S32LE", &s32), Some(0.25));
        assert_eq!(peak("U8", &[1, 2]), None);
        assert_eq!(db(0.5), Some(-6.0));
        assert_eq!(db(0.0), None);
    }

    #[test]
    fn publishes_each_second_and_remembers_a_signal() {
        let t0 = Instant::now();
        let mut m = Meter::default();
        m.add(t0, 0.0005); // -66 dB
        m.add(t0 + Duration::from_millis(500), 0.0001);
        assert_eq!(m.last_peak, None, "the first second is not over");
        m.add(t0 + Duration::from_millis(1000), 0.0002);
        assert_eq!(m.last_peak, Some(0.0005));
        assert!(!m.signal_seen);
        m.add(t0 + Duration::from_millis(1500), 0.3);
        m.add(t0 + Duration::from_millis(2000), 0.0);
        assert_eq!(m.last_peak, Some(0.3));
        assert!(m.signal_seen);
    }

    #[test]
    fn names_why_nothing_is_heard() {
        assert_eq!(silence(false, 1.0, true, 500, Some(true)), None);
        assert_eq!(silence(true, 1.0, true, 500, Some(true)), Some("muted"));
        assert_eq!(silence(false, 0.0, true, 500, Some(true)), Some("volume is 0"));
        assert_eq!(silence(false, 1.0, false, 0, None), Some("no audio stream"));
        assert_eq!(silence(false, 1.0, true, 0, None), Some("no audio buffers reach the sink"));
        assert_eq!(silence(false, 1.0, true, 500, Some(false)), Some("no signal in the audio"));
        assert_eq!(silence(false, 1.0, true, 500, None), None, "an unreadable format is not silence");
    }
}

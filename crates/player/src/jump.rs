//! Jumps with the keys (`[` and `]`, and the arrows): presses that follow each other add up to one target, and lead to
//! few seeks. The first press seeks at once; the ones after it are added, and one more seek goes there when the keys
//! rest. Pure logic with no clock of its own.

/// Presses this close together (seconds) are one jump.
const TOGETHER_S: f64 = 1.0;
/// The keys rest when none came for this long.
const REST_S: f64 = 0.2;
/// A held key counts this often at most; macOS repeats it up to 30 times a second.
const REPEAT_S: f64 = 0.15;
/// How close to the end a seek goes (Session::seek).
pub const END_S: f64 = 0.5;

/// The steps the menu offers, in seconds.
pub const STEPS: [u32; 7] = [2, 5, 10, 15, 30, 60, 300];

/// Whether a seek over `by_s` seconds goes exactly to its place. That decodes everything from the keyframe before, up
/// to 5 s of video: quick up to 1080p, half a second to more than one at 4K (docs/jumps.md). There only a short step
/// is exact, since from a keyframe it could end up where it began.
pub fn exact(height: Option<u32>, by_s: f64) -> bool {
    height.is_none_or(|h| h <= 1088) || by_s.abs() < 6.0
}

#[derive(Debug, Clone, PartialEq)]
pub struct Jump {
    /// Where the video was before the first press.
    from_s: f64,
    /// All presses together, in seconds.
    sum_s: f64,
    last_at: f64,
    /// Where the last seek went.
    sent_s: Option<f64>,
}

impl Jump {
    /// A press of `by_s` seconds (negative: back) at time `now`, with the video at `position_s`. None when a held key
    /// repeats too fast to count.
    pub fn press(before: Option<Jump>, now: f64, position_s: f64, duration_s: Option<f64>, by_s: f64, repeat: bool) -> Option<Jump> {
        let mut j = match before {
            Some(j) if now - j.last_at < TOGETHER_S => j,
            _ => Jump {
                from_s: position_s,
                sum_s: 0.0,
                last_at: f64::MIN,
                sent_s: None,
            },
        };
        if repeat && now - j.last_at < REPEAT_S {
            return None;
        }
        let end = duration_s.map_or(f64::MAX, |d| (d - END_S).max(0.0));
        // Stopped at the start and the end, so a press the other way counts at once.
        j.sum_s = (j.from_s + j.sum_s + by_s).clamp(0.0, end.max(j.from_s)) - j.from_s;
        j.last_at = now;
        Some(j)
    }

    pub fn target_s(&self) -> f64 {
        self.from_s + self.sum_s
    }

    /// The seek to do now, if any. `moving`: the last one has not shown its picture yet.
    pub fn due(&mut self, now: f64, moving: bool) -> Option<f64> {
        let to = self.target_s();
        let wait = self.sent_s.is_some() && (moving || now - self.last_at < REST_S);
        if wait || self.sent_s.unwrap_or(self.from_s) == to {
            return None;
        }
        self.sent_s = Some(to);
        Some(to)
    }

    /// Whether a further press would begin a new jump.
    pub fn over(&self, now: f64) -> bool {
        now - self.last_at >= TOGETHER_S
    }

    /// What the picture says: "+30 s", "−10 s", "+1:30", "+5 min"; "Start" or "End" when there was nowhere to go.
    pub fn label(&self, by_s: f64) -> String {
        let n = self.sum_s.abs().round() as u64;
        let sign = if self.sum_s < 0.0 { '−' } else { '+' };
        match n {
            0 if by_s < 0.0 && self.target_s() < 1.0 => "Start".into(),
            0 if by_s > 0.0 => "End".into(),
            0..=60 => format!("{sign}{n} s"),
            _ if n.is_multiple_of(60) => format!("{sign}{} min", n / 60),
            _ => format!("{sign}{}:{:02}", n / 60, n % 60),
        }
    }
}

/// A step in words, for the menus.
pub fn words(step: u32) -> String {
    match step {
        300 => "5 Minutes".into(),
        s => format!("{s} Seconds"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Presses at the given times with a seek taking 0.1 s; returns the seeks and the last label.
    fn play(at: f64, length: f64, presses: &[(f64, f64, bool)]) -> (Vec<f64>, String) {
        let (mut j, mut seeks, mut label, mut landed) = (None::<Jump>, vec![], String::new(), 0.0);
        let mut left = presses.iter().peekable();
        for ms in 0..8000 {
            let now = f64::from(ms) / 1000.0;
            while let Some((_, by, repeat)) = left.next_if(|p| p.0 <= now) {
                if let Some(n) = Jump::press(j.clone(), now, at, Some(length), *by, *repeat) {
                    label = n.label(*by);
                    j = Some(n);
                }
            }
            if let Some(to) = j.as_mut().and_then(|j| j.due(now, now < landed)) {
                seeks.push(to);
                landed = now + 0.1;
            }
        }
        (seeks, label)
    }

    #[test]
    fn presses_add_up_to_one_target_with_few_seeks() {
        assert_eq!(play(100.0, 600.0, &[(0.0, 10.0, false)]), (vec![110.0], "+10 s".into()));
        let three = [(0.0, 10.0, false), (0.15, 10.0, false), (0.3, 10.0, false)];
        assert_eq!(play(100.0, 600.0, &three), (vec![110.0, 130.0], "+30 s".into()));
        let back = [(0.0, 10.0, false), (0.3, -10.0, false), (0.6, -10.0, false)];
        assert_eq!(play(100.0, 600.0, &back).1, "−10 s");
        // Apart, they are jumps of their own.
        let apart = [(0.0, 5.0, false), (2.0, 5.0, false)];
        assert_eq!(play(100.0, 600.0, &apart).1, "+5 s");
    }

    #[test]
    fn a_held_key_counts_a_few_times_a_second_and_seeks_twice() {
        let held: Vec<_> = (0..60).map(|n| (f64::from(n) / 30.0, 10.0, n > 0)).collect();
        let (seeks, label) = play(0.0, 3600.0, &held);
        assert_eq!(seeks.len(), 2, "{seeks:?}");
        assert!((100.0..=140.0).contains(&seeks[1]), "two seconds of holding: {seeks:?}");
        assert!(label.starts_with('+'));
    }

    #[test]
    fn stops_at_the_start_and_the_end() {
        assert_eq!(play(4.0, 600.0, &[(0.0, -10.0, false)]), (vec![0.0], "−4 s".into()));
        assert_eq!(play(0.0, 600.0, &[(0.0, -10.0, false)]), (vec![], "Start".into()));
        assert_eq!(play(595.0, 600.0, &[(0.0, 300.0, false)]).0, vec![599.5]);
        assert_eq!(play(599.5, 600.0, &[(0.0, 10.0, false)]), (vec![], "End".into()));
        // Held against the end, one press back counts at once.
        let turn = [(0.0, 300.0, false), (0.3, 300.0, false), (0.6, -10.0, false)];
        assert_eq!(*play(500.0, 600.0, &turn).0.last().unwrap(), 589.5);
    }

    #[test]
    fn a_large_picture_goes_to_keyframes_unless_the_step_is_short() {
        assert!(exact(Some(1080), 60.0) && exact(None, -10.0));
        assert!(exact(Some(2160), 5.0) && exact(Some(2160), -5.0));
        assert!(!exact(Some(2160), 10.0) && !exact(Some(1440), -30.0));
    }

    #[test]
    fn says_long_jumps_in_minutes() {
        let l = |by| Jump::press(None, 0.0, 1000.0, None, by, false).unwrap().label(by);
        assert_eq!([l(60.0), l(90.0), l(300.0), l(-600.0)], ["+60 s", "+1:30", "+5 min", "−10 min"]);
    }
}

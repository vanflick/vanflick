//! Recovering the display layer when it stops taking frames.
//!
//! In the soak of 2026-12-07 `AVSampleBufferDisplayLayer` stopped taking frames with no error: `readyForMoreMediaData`
//! stayed false although the layer had shown every frame it was given and its clock was 3 s past the last one, so its
//! queue was empty. The picture stayed frozen to the end while audio went on. A layer that refuses frames while it has
//! nothing left to show is wedged: the pull thread flushes it (`[renderer flush]`), and if it still refuses a second
//! later replaces it with a new layer. The freeze watchdog can also ask for a flush when it reports a stall with the
//! pull thread waiting for the layer. Pure logic with no clock of its own, so it is tested directly.

/// What the pull thread should do while it waits for the layer to take a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Wait,
    Flush,
    Replace,
}

/// The layer counts as wedged when it has refused frames this long while its queue is empty.
pub const REFUSING_S: f64 = 0.5;
/// Its queue is empty when its clock is this far past the last frame it was given.
pub const EMPTY_NS: i64 = 250_000_000;
/// After a flush, the next step (a new layer) waits this long; after a new layer, the next one waits longer.
const AFTER_FLUSH_S: f64 = 1.0;
const AFTER_REPLACE_S: f64 = 10.0;

#[derive(Default)]
pub struct LayerGuard {
    refusing_since: Option<f64>,
    /// When the last recovery was done and what it was, since the layer last took a frame.
    last: Option<(f64, Action)>,
}

impl LayerGuard {
    /// One check while waiting for the layer. `at`: seconds on any monotonic clock. `ready`: the layer takes frames.
    /// `layer_ns`: its clock. `last_enqueued_ns`: running time of the last frame it took since the last flush (-1: none).
    /// `requested`: the watchdog asked for a recovery.
    pub fn check(&mut self, at: f64, ready: bool, playing: bool, layer_ns: i64, last_enqueued_ns: i64, requested: bool) -> Action {
        if ready || !playing {
            // A paused layer may be full and stop taking frames; that is not a wedge.
            self.refusing_since = None;
            return Action::Wait;
        }
        let since = *self.refusing_since.get_or_insert(at);
        let empty = last_enqueued_ns >= 0 && layer_ns - last_enqueued_ns > EMPTY_NS;
        if !(requested || (empty && at - since >= REFUSING_S)) {
            return Action::Wait;
        }
        let action = match self.last {
            None => Action::Flush,
            Some((t, Action::Flush)) if at - t >= AFTER_FLUSH_S => Action::Replace,
            Some((t, Action::Replace)) if at - t >= AFTER_REPLACE_S => Action::Replace,
            Some(_) => return Action::Wait,
        };
        self.last = Some((at, action));
        self.refusing_since = Some(at);
        action
    }

    /// The layer took a frame: it works again.
    pub fn took_frame(&mut self) {
        self.refusing_since = None;
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1_000_000_000;

    #[test]
    fn a_ready_layer_or_a_full_queue_is_left_alone() {
        let mut g = LayerGuard::default();
        for i in 0..1000 {
            let at = i as f64 * 0.005;
            assert_eq!(
                g.check(at, true, true, (at * 1e9) as i64, (at * 1e9) as i64 + S / 10, false),
                Action::Wait
            );
        }
        // Not ready for 3 s, but its queue holds frames ahead of its clock: waiting is right.
        for i in 0..600 {
            let at = 10.0 + i as f64 * 0.005;
            assert_eq!(g.check(at, false, true, 10 * S, 10 * S + S / 10, false), Action::Wait);
        }
    }

    #[test]
    fn a_layer_that_refuses_frames_with_an_empty_queue_is_flushed_then_replaced() {
        // The soak's first freeze: last frame at 360.85 s, the layer's clock running on past it, never ready again.
        let mut g = LayerGuard::default();
        let last = 360_850_000_000;
        let mut actions = vec![];
        for i in 0..600 {
            let at = 361.0 + i as f64 * 0.005;
            let layer = last + ((at - 360.85) * 1e9) as i64;
            let a = g.check(at, false, true, layer, last, false);
            if a != Action::Wait {
                actions.push((at, a));
            }
        }
        // Flushed once it has refused for 0.5 s with an empty queue, a new layer a second later.
        assert_eq!(actions.len(), 2, "{actions:?}");
        assert_eq!(actions[0].1, Action::Flush);
        assert!((actions[0].0 - 361.5).abs() < 0.01, "{actions:?}");
        assert_eq!(actions[1].1, Action::Replace);
        assert!((actions[1].0 - 362.5).abs() < 0.01, "{actions:?}");
    }

    #[test]
    fn a_layer_that_works_again_after_a_flush_starts_from_scratch() {
        let mut g = LayerGuard::default();
        assert_eq!(g.check(0.0, false, true, 2 * S, S, false), Action::Wait);
        assert_eq!(g.check(0.5, false, true, 2 * S, S, false), Action::Flush);
        g.took_frame();
        // Wedged again much later: a flush again, not a new layer.
        assert_eq!(g.check(100.0, false, true, 102 * S, 101 * S, false), Action::Wait);
        assert_eq!(g.check(100.5, false, true, 102 * S, 101 * S, false), Action::Flush);
    }

    #[test]
    fn a_paused_layer_is_never_recovered() {
        let mut g = LayerGuard::default();
        for i in 0..2000 {
            assert_eq!(g.check(i as f64 * 0.005, false, false, 5 * S, S, false), Action::Wait);
        }
    }

    #[test]
    fn the_watchdog_can_ask_for_a_flush() {
        let mut g = LayerGuard::default();
        // Its clock is not past the last frame (it stopped too), so only the watchdog's report shows the wedge.
        assert_eq!(g.check(0.0, false, true, S, S, false), Action::Wait);
        assert_eq!(g.check(0.1, false, true, S, S, true), Action::Flush);
        assert_eq!(g.check(0.2, false, true, S, S, true), Action::Wait, "one step per second at most");
        assert_eq!(g.check(1.1, false, true, S, S, true), Action::Replace);
        assert_eq!(
            g.check(5.0, false, true, S, S, true),
            Action::Wait,
            "a new layer at most every 10 s"
        );
        assert_eq!(g.check(11.1, false, true, S, S, true), Action::Replace);
    }
}

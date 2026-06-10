//! The Kira-clock-backed music transport.
//!
//! Each segment generation gets a fresh Kira clock running at the segment's
//! BPM (`ClockSpeed::TicksPerMinute`), so one tick = one beat. Stems are
//! scheduled on the clock with `start_time` *before* the clock is started,
//! which makes every stem of a segment (including beat-offset stems) start
//! sample-aligned on the audio thread — no game-thread polling.
//!
//! `tick_music_clock` derives `beat_clock` from the clock instead of from
//! stem playback positions. Because clock time is monotonic and never wraps,
//! the old wrap-detection / `segment_end_consumed` latch / staleness
//! extrapolation machinery is unnecessary: the segment boundary is simply
//! `beat_clock >= loop_duration`, observed exactly once per iteration.

use kira::clock::{ClockHandle, ClockSpeed, ClockTime};

/// The Kira clock serving one segment generation, owned by `AudioEngine`.
///
/// Dropping this removes the clock on the audio thread, which also silently
/// cancels any sounds still waiting on it — that's the cleanup path for
/// pre-armed stems when a segment transition displaces them.
pub(crate) struct MusicClock {
    pub handle: ClockHandle,
    /// The `MusicStateMachine::segment_generation` this clock was created
    /// for. `tick_music_clock` only trusts the clock when this matches —
    /// on the frame a transition is decided, the new clock doesn't exist
    /// yet and the tick falls back to wall-time extrapolation.
    pub generation: u64,
}

impl MusicClock {
    /// Monotonic beats elapsed since the clock started (ticks + fraction).
    /// One tick = one beat because the clock speed is `TicksPerMinute(bpm)`.
    pub fn beats(&self) -> f64 {
        let t = self.handle.time();
        t.ticks as f64 + t.fraction
    }

    /// A `ClockTime` on this clock at the given (possibly fractional) beat,
    /// for scheduling stems via `StaticSoundData::start_time`.
    pub fn at_beat(&self, beat: f64) -> ClockTime {
        ClockTime::from_ticks_f64(self.handle.id(), beat)
    }

    /// The clock speed for a given BPM: one tick per beat.
    pub fn speed_for_bpm(bpm: f64) -> ClockSpeed {
        ClockSpeed::TicksPerMinute(bpm)
    }
}

/// Per-frame smoothing of the raw clock reading.
///
/// `ClockHandle::time()` as seen from the game thread refreshes once per OS
/// audio callback (~5–20 ms), so reading it directly would make `beat_clock`
/// advance in steps — visible in `fractional_beat()`-driven animation and in
/// rhythm-game judgment windows. The smoother anchors at the last raw change
/// and extrapolates with wall time, clamped forward-only so `beat_clock`
/// never moves backwards:
///
/// - A new raw value re-anchors, so wall-vs-DAC drift can never accumulate
///   beyond one callback period.
/// - With `raw = None` (headless, clock not created yet, or generation
///   mismatch right after a transition) it degrades to pure wall-time
///   accumulation — the same code path is the headless fallback.
#[derive(Default, Debug, Clone)]
pub(crate) struct ClockSmoother {
    /// Last raw clock reading (beats).
    last_raw: f64,
    /// Wall seconds since `last_raw` changed.
    wall_since_raw_change: f64,
    /// Monotonic output: max of every anchor-extrapolated candidate so far.
    estimate: f64,
}

impl ClockSmoother {
    /// Advance one frame. `raw` is the latest clock reading in beats (None
    /// when no trusted clock exists), `dt` is the wall delta in seconds,
    /// `bps` is beats per second for extrapolation.
    pub fn advance(&mut self, raw: Option<f64>, dt: f64, bps: f64) -> f64 {
        match raw {
            Some(r) if r > self.last_raw => {
                self.last_raw = r;
                self.wall_since_raw_change = 0.0;
            }
            _ => self.wall_since_raw_change += dt,
        }
        let candidate = self.last_raw + self.wall_since_raw_change * bps;
        if candidate > self.estimate {
            self.estimate = candidate;
        }
        self.estimate
    }

    /// Reset for a new segment generation (new clock starting from zero).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BPS: f64 = 2.0; // 120 BPM

    #[test]
    fn follows_raw_when_advancing() {
        let mut s = ClockSmoother::default();
        assert!((s.advance(Some(0.10), 0.016, BPS) - 0.10).abs() < 1e-9);
        assert!((s.advance(Some(0.20), 0.016, BPS) - 0.20).abs() < 1e-9);
    }

    #[test]
    fn extrapolates_between_raw_updates() {
        let mut s = ClockSmoother::default();
        s.advance(Some(1.0), 0.016, BPS);
        // Raw frozen (between audio callbacks): wall extrapolation kicks in.
        let v = s.advance(Some(1.0), 0.010, BPS);
        assert!((v - 1.02).abs() < 1e-9, "got {v}");
        let v = s.advance(Some(1.0), 0.010, BPS);
        assert!((v - 1.04).abs() < 1e-9, "got {v}");
    }

    #[test]
    fn re_anchors_on_raw_change_without_going_backwards() {
        let mut s = ClockSmoother::default();
        s.advance(Some(1.0), 0.016, BPS);
        // Extrapolate ahead of the (stale) raw value.
        let ahead = s.advance(Some(1.0), 0.020, BPS); // 1.04
        // New raw arrives slightly behind our extrapolation: output must
        // hold (monotonic), not jump backwards.
        let v = s.advance(Some(1.02), 0.001, BPS);
        assert!(v >= ahead, "went backwards: {v} < {ahead}");
        // Raw eventually overtakes and the output follows it again.
        let v = s.advance(Some(1.10), 0.001, BPS);
        assert!((v - 1.10).abs() < 1e-9);
    }

    #[test]
    fn pure_wall_fallback_without_raw() {
        let mut s = ClockSmoother::default();
        let v = s.advance(None, 0.5, BPS);
        assert!((v - 1.0).abs() < 1e-9);
        let v = s.advance(None, 0.5, BPS);
        assert!((v - 2.0).abs() < 1e-9);
    }

    #[test]
    fn fallback_hands_off_to_raw_clock() {
        let mut s = ClockSmoother::default();
        // One fallback frame before the clock exists (transition frame).
        s.advance(None, 0.016, BPS); // 0.032
        // Clock appears, still reading ~0: hold position (no backwards jump),
        // then follow once the clock passes us.
        let v = s.advance(Some(0.0), 0.016, BPS);
        assert!(v >= 0.032);
        let v = s.advance(Some(0.10), 0.001, BPS);
        assert!((v - 0.10).abs() < 1e-9);
    }

    #[test]
    fn reset_clears_state() {
        let mut s = ClockSmoother::default();
        s.advance(Some(10.0), 0.016, BPS);
        s.reset();
        let v = s.advance(Some(0.05), 0.016, BPS);
        assert!((v - 0.05).abs() < 1e-9);
    }

    #[test]
    fn monotonic_under_jittery_raw() {
        let mut s = ClockSmoother::default();
        let mut last = 0.0;
        let raws = [0.0, 0.0, 0.05, 0.05, 0.05, 0.11, 0.11, 0.18, 0.18, 0.18];
        for r in raws {
            let v = s.advance(Some(r), 0.008, BPS);
            assert!(v >= last, "non-monotonic: {v} < {last}");
            last = v;
        }
    }
}

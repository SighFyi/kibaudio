use bevy::prelude::*;
use std::collections::HashMap;

/// The music state machine. A normal Bevy Resource (not NonSend) that tracks
/// the current musical state — segment, beat position, parameters. Drives
/// Bevy Events for markers/beats/segments that game systems can react to.
///
/// Always runs, even without audio hardware. `beat_clock` is derived from a
/// Kira clock running on the audio thread (sub-ms accuracy, drift-free
/// against the DAC), falling back to game time when no audio device exists.
///
/// # Continuous Clock Queries
///
/// For frame-precise animation sync, query the clock directly every frame
/// instead of reacting to events:
///
/// ```ignore
/// fn sync_animation(state: Res<MusicStateMachine>, mut q: Query<&mut AnimationPlayer>) {
///     let secs_to_downbeat = state.time_to_next_downbeat();
///     let lead_time = impact_frame as f64 / fps as f64;
///     if secs_to_downbeat <= lead_time { player.play(...); }
/// }
/// ```
#[derive(Resource)]
pub struct MusicStateMachine {
    /// Handle to the currently active arrangement asset
    pub arrangement: Option<Handle<super::config::Arrangement>>,

    /// The active music mode (references MusicTransitions modes)
    pub current_mode: Option<String>,

    /// Which segment is currently playing
    pub current_segment: Option<String>,

    /// Fractional beat position within the current segment (e.g. 14.3 = beat 14, 30% through)
    pub beat_clock: f64,

    /// Absolute beat count since arrangement started (doesn't reset per segment).
    /// Computed as absolute_beat_offset + beat_clock.
    pub absolute_beat: u64,

    /// Accumulated beats from all completed segments. Added to beat_clock
    /// to produce absolute_beat, ensuring it never resets on segment transitions.
    pub(crate) absolute_beat_offset: u64,

    /// BPM from the active arrangement
    pub bpm: f64,

    /// Time signature from the active arrangement (beats_per_bar, beat_value)
    pub time_signature: (u32, u32),

    /// Total bars in the current segment
    pub segment_bars: u32,

    /// Whether the state machine is actively advancing
    pub playing: bool,

    /// Whether the music clock is paused (distinct from not playing).
    /// When paused, clock doesn't advance and no events fire.
    /// Resume to continue from the exact same position.
    pub paused: bool,

    /// Named parameter values — shared namespace read by both events and arrangements.
    /// Set via `AudioDirector::set_parameter()`.
    pub parameters: HashMap<String, f64>,

    /// The beat value at the start of this frame (before tick). Used to
    /// detect cue crossings.
    pub(crate) prev_beat_clock: f64,

    /// The music-clock reading (in beats) that corresponds to beat 0 of the
    /// current segment iteration. `beat_clock = clock_beats - origin`.
    /// Bumped by the segment's total beats on each self-loop; reset to 0 on
    /// transitions (each segment generation gets a fresh clock).
    pub(crate) clock_origin_beats: f64,

    /// Smooths the callback-granular Kira clock reading into a continuous,
    /// monotonic beat position; doubles as the wall-time fallback when no
    /// clock exists (headless, or the frame a transition was just decided).
    pub(crate) clock_smoother: super::clock::ClockSmoother,

    /// Pending segment transition (set by flow rule evaluation or external command).
    pub(crate) pending_transition: Option<PendingTransition>,

    /// Pool usage history to support RandomNoRepeat selection.
    pub(crate) pool_last_picks: HashMap<String, usize>,

    /// Recursion guard: prevents feedback loops where a game observer triggers
    /// another music transition in the same frame. The drain system checks this
    /// and defers re-entrant transitions to the next frame.
    pub(crate) transition_triggered_this_frame: bool,

    /// Which bus name music is routed to (e.g. "music"). Used by PauseBus
    /// to automatically freeze the music clock when the music bus is paused.
    pub music_bus: Option<String>,

    /// Pending music mode transition (set by drain, consumed by process_music_commands).
    /// Works in headless mode where there's no AudioEngine.
    pub(crate) pending_mode: Option<String>,

    /// When true, fire beat 0 and its downbeat at the start of the next tick.
    /// Set on segment transitions and initial arrangement start.
    pub(crate) needs_initial_beat: bool,

    /// Active crossfade state (if a transition is currently crossfading).
    /// Consumed by `sync_audio_playback` to interpolate stem volumes.
    pub(crate) active_crossfade: Option<ActiveCrossfade>,

    /// Stinger audio file to play on the next transition.
    /// Set during transition execution, consumed by `sync_audio_playback`.
    pub(crate) pending_stinger: Option<String>,

    /// Incremented each time a segment transition occurs. Used by
    /// `sync_audio_playback` to detect that stems need to be restarted.
    pub(crate) segment_generation: u64,

    /// Incremented on both segment transitions AND self-loops. Used by
    /// `MusicCueRegistry` to reset one-shot cue fire tracking (markers,
    /// segment-start, segment-end) each time a segment iteration begins.
    /// Unlike `segment_generation`, this bumps on loops too so cues fire
    /// on every iteration of a looping segment.
    pub(crate) cue_generation: u64,

    /// Counts how many consecutive frames a deferred mode transition has
    /// been retried. Reset on successful transition. Used to prevent
    /// infinite retry loops when an arrangement asset fails to load.
    pub(crate) deferred_transition_retries: u32,

    /// Set to `true` when the current segment self-loops (reaches its end
    /// without transitioning). Consumed by `sync_audio_playback` to promote
    /// pre-armed `LoopAligned`/`Once` restarts (or start them late if they
    /// couldn't be armed).
    pub(crate) segment_looped: bool,
}

/// A segment transition that's waiting for the right exit cue.
pub struct PendingTransition {
    pub target_segment: String,
    /// Original SegmentRef — stored so pool targets can be re-resolved
    /// at execution time with up-to-date parameters.
    pub target_ref: Option<super::config::SegmentRef>,
    pub exit_at: super::config::ExitCue,
    pub crossfade_beats: u32,
    pub stinger: Option<String>,
    /// For cross-mode transitions: the new mode to switch to.
    pub target_mode: Option<String>,
    /// For cross-mode transitions: preloaded arrangement handle.
    pub target_arrangement: Option<Handle<super::config::Arrangement>>,
    /// When true, stop playback instead of transitioning to a new segment.
    pub stop: bool,
}

/// Tracks an in-progress crossfade between segments.
pub(crate) struct ActiveCrossfade {
    /// Segment being faded out
    pub from_segment: String,
    /// Total crossfade duration in beats
    pub total_beats: u32,
    /// Beats elapsed since crossfade started
    pub elapsed_beats: f64,
}

impl Default for MusicStateMachine {
    fn default() -> Self {
        Self {
            arrangement: None,
            current_mode: None,
            current_segment: None,
            beat_clock: 0.0,
            absolute_beat: 0,
            absolute_beat_offset: 0,
            bpm: 120.0,
            time_signature: (4, 4),
            segment_bars: 8,
            playing: false,
            paused: false,
            parameters: HashMap::new(),
            prev_beat_clock: 0.0,
            clock_origin_beats: 0.0,
            clock_smoother: super::clock::ClockSmoother::default(),
            pending_transition: None,
            pool_last_picks: HashMap::new(),
            transition_triggered_this_frame: false,
            music_bus: Some("music".to_string()),
            pending_mode: None,
            needs_initial_beat: false,
            active_crossfade: None,
            pending_stinger: None,
            segment_generation: 0,
            cue_generation: 0,
            deferred_transition_retries: 0,
            segment_looped: false,
        }
    }
}

impl MusicStateMachine {
    /// Bookkeeping for a segment self-loop: the boundary was reached with no
    /// pending transition, so the same segment plays another iteration.
    ///
    /// `beat_clock` wraps back into the new iteration (it may have transiently
    /// overshot `total_beats`, letting boundary cues fire via the prev→curr
    /// crossing before this is called) and the clock origin advances so the
    /// monotonic Kira clock maps onto the new iteration. `cue_generation`
    /// bumps so one-shot cues (markers, segment start/end) can fire again.
    pub(crate) fn apply_self_loop(&mut self, total_beats: u32) {
        self.segment_looped = true;
        self.absolute_beat_offset += total_beats as u64;
        self.clock_origin_beats += total_beats as f64;
        self.beat_clock = (self.beat_clock - total_beats as f64).max(0.0);
        self.prev_beat_clock = 0.0;
        self.needs_initial_beat = true;
        self.cue_generation += 1;
    }

    // ─── Position Queries ───

    /// Get the current beat as an integer (floor of beat_clock)
    pub fn current_beat(&self) -> u32 {
        self.beat_clock as u32
    }

    /// Get the current bar (0-indexed)
    pub fn current_bar(&self) -> u32 {
        self.current_beat() / self.time_signature.0
    }

    /// Get the beat within the current bar (0-indexed)
    pub fn beat_in_bar(&self) -> u32 {
        self.current_beat() % self.time_signature.0
    }

    /// Fractional position within the current beat (0.0–1.0).
    /// Useful for phase-locked animation that continuously syncs to the beat.
    ///
    /// # Example
    /// ```ignore
    /// // Pulse a UI element's scale with the beat:
    /// let scale = 1.0 + 0.1 * (1.0 - state.fractional_beat());
    /// ```
    pub fn fractional_beat(&self) -> f64 {
        self.beat_clock - self.beat_clock.floor()
    }

    /// Position within the current bar as a 0.0–1.0 fraction.
    /// Useful for phase-locked looping animations that repeat every bar.
    ///
    /// # Example
    /// ```ignore
    /// // Seek a looping walk cycle so foot-plant aligns with downbeat:
    /// let impact_phase = impact_frame as f64 / total_frames as f64;
    /// let adjusted = (state.bar_phase() + (1.0 - impact_phase)) % 1.0;
    /// player.seek_to(adjusted * player.duration());
    /// ```
    pub fn bar_phase(&self) -> f64 {
        let beats_per_bar = self.time_signature.0 as f64;
        let beat_in_bar = self.beat_clock % beats_per_bar;
        beat_in_bar / beats_per_bar
    }

    /// How far through the current segment we are, as a fraction 0.0–1.0
    pub fn segment_progress(&self) -> f64 {
        let total = self.segment_total_beats() as f64;
        if total == 0.0 { return 0.0; }
        (self.beat_clock / total).clamp(0.0, 1.0)
    }

    // ─── Duration Queries ───

    /// Duration of one beat in seconds (derived from BPM)
    pub fn beat_duration_secs(&self) -> f64 {
        60.0 / self.bpm
    }

    /// Duration of one bar in seconds
    pub fn bar_duration_secs(&self) -> f64 {
        self.beat_duration_secs() * self.time_signature.0 as f64
    }

    /// Total beats in the current segment
    pub fn segment_total_beats(&self) -> u32 {
        self.segment_bars * self.time_signature.0
    }

    // ─── Time-Until Queries (for animation sync) ───

    /// Seconds until the next beat boundary.
    /// Use this to schedule one-shot animations so a specific frame
    /// lands exactly on the beat.
    ///
    /// # Example
    /// ```ignore
    /// let lead_time = impact_frame as f64 / animation_fps as f64;
    /// if state.time_to_next_beat() <= lead_time && !already_started {
    ///     player.play(animation);
    /// }
    /// ```
    pub fn time_to_next_beat(&self) -> f64 {
        let frac = 1.0 - self.fractional_beat();
        frac * self.beat_duration_secs()
    }

    /// Seconds until the next downbeat (first beat of next bar).
    /// Use this to schedule animations that should sync to bar boundaries.
    ///
    /// # Example
    /// ```ignore
    /// let lead_time = impact_frame as f64 / animation_fps as f64;
    /// if state.time_to_next_downbeat() <= lead_time && !already_started {
    ///     player.play(attack_animation);
    /// }
    /// ```
    pub fn time_to_next_downbeat(&self) -> f64 {
        let beats_per_bar = self.time_signature.0 as f64;
        let beat_in_bar = self.beat_clock % beats_per_bar;
        let beats_until = beats_per_bar - beat_in_bar;
        beats_until * self.beat_duration_secs()
    }

    /// Seconds until a specific beat number in the current segment.
    /// Returns None if that beat has already passed.
    pub fn time_to_beat(&self, beat: u32) -> Option<f64> {
        let target = beat as f64;
        if self.beat_clock >= target {
            return None;
        }
        Some((target - self.beat_clock) * self.beat_duration_secs())
    }

    // ─── Rhythm Game Queries ───

    /// Distance in beats to the nearest beat boundary (for rhythm game input judgment).
    /// Returns a value in 0.0–0.5 range (0.0 = perfectly on beat, 0.5 = maximally off).
    pub fn distance_to_nearest_beat(&self) -> f64 {
        let frac = self.beat_clock - self.beat_clock.floor();
        if frac <= 0.5 { frac } else { 1.0 - frac }
    }

    /// Distance in milliseconds to the nearest beat boundary.
    /// Directly usable for rhythm game judgment windows (< 20ms = Perfect, etc.)
    pub fn distance_to_nearest_beat_ms(&self) -> f64 {
        let beat_duration_ms = 60_000.0 / self.bpm;
        self.distance_to_nearest_beat() * beat_duration_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_at(beat_clock: f64, bpm: f64, time_sig: (u32, u32), bars: u32) -> MusicStateMachine {
        MusicStateMachine {
            beat_clock,
            bpm,
            time_signature: time_sig,
            segment_bars: bars,
            ..Default::default()
        }
    }

    // ─── Position Queries ───

    #[test]
    fn current_beat_truncates() {
        let s = state_at(7.9, 120.0, (4, 4), 8);
        assert_eq!(s.current_beat(), 7);
    }

    #[test]
    fn current_beat_exact() {
        let s = state_at(4.0, 120.0, (4, 4), 8);
        assert_eq!(s.current_beat(), 4);
    }

    #[test]
    fn current_bar_in_4_4() {
        let s = state_at(9.5, 120.0, (4, 4), 8);
        // beat 9 → bar 2 (0-indexed: bars 0-3 cover beats 0-15)
        assert_eq!(s.current_bar(), 2);
    }

    #[test]
    fn beat_in_bar_wraps() {
        let s = state_at(5.3, 120.0, (4, 4), 8);
        // beat 5 % 4 = 1
        assert_eq!(s.beat_in_bar(), 1);
    }

    #[test]
    fn beat_in_bar_at_downbeat() {
        let s = state_at(8.0, 120.0, (4, 4), 8);
        assert_eq!(s.beat_in_bar(), 0);
    }

    #[test]
    fn fractional_beat_midway() {
        let s = state_at(3.5, 120.0, (4, 4), 8);
        assert!((s.fractional_beat() - 0.5).abs() < 1e-10);
    }

    #[test]
    fn fractional_beat_at_boundary() {
        let s = state_at(4.0, 120.0, (4, 4), 8);
        assert!((s.fractional_beat() - 0.0).abs() < 1e-10);
    }

    #[test]
    fn bar_phase_quarter() {
        // beat 1.0 in 4/4 → 25% through the bar
        let s = state_at(1.0, 120.0, (4, 4), 8);
        assert!((s.bar_phase() - 0.25).abs() < 1e-10);
    }

    #[test]
    fn bar_phase_wraps_across_bars() {
        // beat 5.0 in 4/4 → beat_in_bar = 1.0, phase = 0.25
        let s = state_at(5.0, 120.0, (4, 4), 8);
        assert!((s.bar_phase() - 0.25).abs() < 1e-10);
    }

    #[test]
    fn segment_progress_half() {
        // 8 bars * 4 beats = 32 total beats. beat 16 = 50%
        let s = state_at(16.0, 120.0, (4, 4), 8);
        assert!((s.segment_progress() - 0.5).abs() < 1e-10);
    }

    #[test]
    fn segment_progress_clamped_at_one() {
        let s = state_at(999.0, 120.0, (4, 4), 8);
        assert!((s.segment_progress() - 1.0).abs() < 1e-10);
    }

    #[test]
    fn segment_progress_zero_bars() {
        let s = state_at(5.0, 120.0, (4, 4), 0);
        assert_eq!(s.segment_progress(), 0.0);
    }

    // ─── Duration Queries ───

    #[test]
    fn beat_duration_at_120bpm() {
        let s = state_at(0.0, 120.0, (4, 4), 8);
        assert!((s.beat_duration_secs() - 0.5).abs() < 1e-10);
    }

    #[test]
    fn bar_duration_at_120bpm_4_4() {
        let s = state_at(0.0, 120.0, (4, 4), 8);
        assert!((s.bar_duration_secs() - 2.0).abs() < 1e-10);
    }

    #[test]
    fn bar_duration_3_4_time() {
        let s = state_at(0.0, 120.0, (3, 4), 8);
        // 3 beats * 0.5 secs = 1.5
        assert!((s.bar_duration_secs() - 1.5).abs() < 1e-10);
    }

    #[test]
    fn segment_total_beats() {
        let s = state_at(0.0, 120.0, (4, 4), 8);
        assert_eq!(s.segment_total_beats(), 32);
    }

    // ─── Time-Until Queries ───

    #[test]
    fn time_to_next_beat_halfway() {
        // At beat 2.5 with 120bpm (0.5s/beat), 0.5 beats remain → 0.25s
        let s = state_at(2.5, 120.0, (4, 4), 8);
        assert!((s.time_to_next_beat() - 0.25).abs() < 1e-10);
    }

    #[test]
    fn time_to_next_downbeat_from_beat_1() {
        // At beat 1.0 in 4/4 with 120bpm → 3 beats until next bar → 1.5s
        let s = state_at(1.0, 120.0, (4, 4), 8);
        assert!((s.time_to_next_downbeat() - 1.5).abs() < 1e-10);
    }

    #[test]
    fn time_to_beat_future() {
        // At beat 2.0, time to beat 6 = 4 beats * 0.5s = 2.0s
        let s = state_at(2.0, 120.0, (4, 4), 8);
        let t = s.time_to_beat(6).unwrap();
        assert!((t - 2.0).abs() < 1e-10);
    }

    #[test]
    fn time_to_beat_past_returns_none() {
        let s = state_at(10.0, 120.0, (4, 4), 8);
        assert!(s.time_to_beat(5).is_none());
    }

    // ─── Self-loop bookkeeping ───

    #[test]
    fn self_loop_wraps_beat_clock_and_advances_origin() {
        let mut s = state_at(16.07, 120.0, (4, 4), 4); // 16-beat segment, overshot
        s.absolute_beat_offset = 32;
        s.clock_origin_beats = 32.0;
        s.cue_generation = 5;
        s.apply_self_loop(16);
        assert!((s.beat_clock - 0.07).abs() < 1e-9);
        assert_eq!(s.absolute_beat_offset, 48);
        assert!((s.clock_origin_beats - 48.0).abs() < 1e-9);
        assert_eq!(s.cue_generation, 6);
        assert!(s.segment_looped);
        assert!(s.needs_initial_beat);
        assert_eq!(s.prev_beat_clock, 0.0);
    }

    #[test]
    fn self_loop_exact_boundary_clamps_to_zero() {
        let mut s = state_at(16.0, 120.0, (4, 4), 4);
        s.apply_self_loop(16);
        assert_eq!(s.beat_clock, 0.0);
    }

    #[test]
    fn self_loop_consistency_with_monotonic_clock() {
        // beat_clock = clock_beats - origin must hold across the wrap:
        // after the bump, the same clock reading maps into the new iteration.
        let mut s = state_at(0.0, 120.0, (4, 4), 4);
        let clock_beats = 16.05; // monotonic Kira clock reading
        s.beat_clock = clock_beats - s.clock_origin_beats;
        assert!(s.beat_clock >= 16.0); // at_boundary
        s.apply_self_loop(16);
        assert!((s.beat_clock - (clock_beats - s.clock_origin_beats)).abs() < 1e-9);
    }

    // ─── Rhythm Game Queries ───

    #[test]
    fn distance_to_beat_on_beat() {
        let s = state_at(4.0, 120.0, (4, 4), 8);
        assert!(s.distance_to_nearest_beat() < 1e-10);
    }

    #[test]
    fn distance_to_beat_just_after() {
        let s = state_at(4.1, 120.0, (4, 4), 8);
        assert!((s.distance_to_nearest_beat() - 0.1).abs() < 1e-10);
    }

    #[test]
    fn distance_to_beat_just_before() {
        let s = state_at(3.9, 120.0, (4, 4), 8);
        // 0.1 before beat 4 → distance = 0.1
        assert!((s.distance_to_nearest_beat() - 0.1).abs() < 1e-10);
    }

    #[test]
    fn distance_to_beat_max_at_half() {
        let s = state_at(3.5, 120.0, (4, 4), 8);
        assert!((s.distance_to_nearest_beat() - 0.5).abs() < 1e-10);
    }

    #[test]
    fn distance_to_beat_ms_at_120bpm() {
        // At 120bpm, 1 beat = 500ms. 0.1 beat off = 50ms.
        let s = state_at(4.1, 120.0, (4, 4), 8);
        assert!((s.distance_to_nearest_beat_ms() - 50.0).abs() < 1e-6);
    }
}

/// Diagnostic statistics for the music system.
/// Intended to be read by developer tools or UI.
#[derive(Resource, Debug, Clone, Reflect)]
#[reflect(Resource)]
pub struct MusicDiagnostics {
    /// Whether these diagnostics are actively updated.
    pub enabled: bool,
    /// Latest reported wall time (seconds).
    pub wall_time: f64,
    /// Latest reported audio position inside loop (beats).
    pub audio_beat_in_loop: Option<f64>,
    /// Accumulated drift between OS wall clock and Kira DAC clock (seconds).
    pub drift_seconds: f64,
    /// Drift represented as parts-per-million (ppm).
    pub drift_ppm: f64,
    /// Number of active stems playing.
    pub active_stems: usize,
    /// The logic branch the state machine is currently inside.
    pub current_branch: String,
    /// A log of recent notable events (transitions, etc.).
    pub recent_events: Vec<String>,
}

impl Default for MusicDiagnostics {
    fn default() -> Self {
        Self {
            enabled: false,
            wall_time: 0.0,
            audio_beat_in_loop: None,
            drift_seconds: 0.0,
            drift_ppm: 0.0,
            active_stems: 0,
            current_branch: "none".into(),
            recent_events: Vec::new(),
        }
    }
}

impl MusicDiagnostics {
    pub fn push_event(&mut self, event: String) {
        if self.recent_events.len() >= 20 {
            self.recent_events.remove(0);
        }
        self.recent_events.push(event);
    }
}

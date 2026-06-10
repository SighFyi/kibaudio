use bevy::prelude::*;
use std::collections::HashMap;

use super::config::Arrangement;
use super::state_machine::MusicStateMachine;

// ─── Public Types ───

/// Opaque handle for a registered cue, used with `MusicCueRegistry::remove`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CueId(u32);

/// What musical event a cue is anchored to.
#[derive(Debug, Clone)]
pub enum CueAnchor {
    /// Every integer beat boundary.
    Beat,
    /// First beat of every bar.
    Downbeat,
    /// A named marker position defined in the arrangement RON.
    Marker(String),
    /// The start of a segment (beat 0).
    SegmentStart,
    /// The end of a segment (last beat).
    SegmentEnd,
}

/// Timing offset from the anchor point.
#[derive(Debug, Clone, Copy)]
pub enum CueOffset {
    /// Exactly at the anchor.
    Exact,
    /// N beats before the anchor.
    BeatsBefore(f64),
    /// N beats after the anchor.
    BeatsAfter(f64),
    /// N milliseconds before the anchor.
    MsBefore(f64),
    /// N milliseconds after the anchor.
    MsAfter(f64),
}

/// Musical context available when a cue fires.
/// Passed to `on_with` callbacks for constructing dynamic events.
pub struct CueContext {
    /// Absolute beat since the arrangement started.
    pub beat: u32,
    /// Current bar (0-indexed).
    pub bar: u32,
    /// Beat within the current bar (0-indexed).
    pub beat_in_bar: u32,
    /// Beat within the current segment.
    pub segment_beat: u32,
    /// Current segment name.
    pub segment: String,
    /// Current music mode.
    pub mode: Option<String>,
    /// Marker name that triggered this cue (only for `CueAnchor::Marker`).
    pub marker: Option<String>,
    /// Current BPM.
    pub bpm: f64,
    /// Current parameter values.
    pub parameters: HashMap<String, f64>,
}

/// Builder for defining when a cue fires.
///
/// # Examples
/// ```ignore
/// // Fire on every beat
/// CueRule::on_beat()
///
/// // Fire 100ms before the "drop" marker, only when intensity > 0.5
/// CueRule::on_marker("drop")
///     .offset(CueOffset::MsBefore(100.0))
///     .when("intensity", 0.5..=1.0)
///
/// // Fire on downbeat, only in the "loop" segment
/// CueRule::on_downbeat().in_segment("loop")
/// ```
#[derive(Debug, Clone)]
pub struct CueRule {
    anchor: CueAnchor,
    offset: CueOffset,
    condition: Option<(String, f64, f64)>,
    segment_filter: Option<String>,
    mode_filter: Option<String>,
}

impl CueRule {
    /// Anchor to every integer beat.
    pub fn on_beat() -> Self {
        Self::new(CueAnchor::Beat)
    }

    /// Anchor to the first beat of every bar.
    pub fn on_downbeat() -> Self {
        Self::new(CueAnchor::Downbeat)
    }

    /// Anchor to a named marker in the arrangement.
    pub fn on_marker(name: impl AsRef<str>) -> Self {
        Self::new(CueAnchor::Marker(name.as_ref().to_string()))
    }

    /// Anchor to the start of a segment (beat 0).
    pub fn on_segment_start() -> Self {
        Self::new(CueAnchor::SegmentStart)
    }

    /// Anchor to the end of a segment.
    pub fn on_segment_end() -> Self {
        Self::new(CueAnchor::SegmentEnd)
    }

    /// Apply a timing offset from the anchor point.
    pub fn offset(mut self, offset: CueOffset) -> Self {
        self.offset = offset;
        self
    }

    /// Only fire when the given parameter is within the range.
    pub fn when(mut self, param: impl AsRef<str>, range: std::ops::RangeInclusive<f64>) -> Self {
        self.condition = Some((
            param.as_ref().to_string(),
            *range.start(),
            *range.end(),
        ));
        self
    }

    /// Only fire in the given segment.
    pub fn in_segment(mut self, segment: impl AsRef<str>) -> Self {
        self.segment_filter = Some(segment.as_ref().to_string());
        self
    }

    /// Only fire in the given music mode.
    pub fn in_mode(mut self, mode: impl AsRef<str>) -> Self {
        self.mode_filter = Some(mode.as_ref().to_string());
        self
    }

    fn new(anchor: CueAnchor) -> Self {
        Self {
            anchor,
            offset: CueOffset::Exact,
            condition: None,
            segment_filter: None,
            mode_filter: None,
        }
    }
}

// ─── Registry ───

/// Stores registered music cues and evaluates them each frame.
///
/// Insert as a Bevy `Resource` (done automatically by `GameAudioPlugin`).
/// Register cues in Startup systems, then react to them via Bevy observers.
///
/// # Example
/// ```ignore
/// fn setup(mut cues: ResMut<MusicCueRegistry>) {
///     cues.on(CueRule::on_beat(), MyBeatEvent);
///     cues.on_with(CueRule::on_marker("drop"), |ctx, cmd| {
///         cmd.trigger(DropEvent { segment: ctx.segment.clone() });
///     });
/// }
/// ```
#[derive(Resource, Default)]
pub struct MusicCueRegistry {
    cues: Vec<RegisteredCue>,
    next_id: u32,
}

struct RegisteredCue {
    id: CueId,
    rule: CueRule,
    fire: Box<dyn Fn(&CueContext, &mut Commands) + Send + Sync>,
    /// The cue_generation when this cue last fired. Used to prevent
    /// re-firing one-shot anchors (Marker, SegmentStart, SegmentEnd)
    /// within the same segment iteration.
    last_fire_generation: u64,
    /// The fractional beat position when this cue last fired within
    /// the current generation. Used to prevent re-firing repeating
    /// anchors (Beat, Downbeat) at the same beat.
    last_fire_beat: f64,
}

impl MusicCueRegistry {
    /// Register a cue that fires a static event (clone per fire).
    ///
    /// # Example
    /// ```ignore
    /// cues.on(CueRule::on_downbeat(), MyDownbeatEvent);
    /// ```
    pub fn on<E>(&mut self, rule: CueRule, event: E) -> CueId
    where
        E: Event + Clone + Send + Sync + 'static,
        for<'a> <E as Event>::Trigger<'a>: Default,
    {
        self.on_with(rule, move |_ctx, cmd| {
            cmd.trigger(event.clone());
        })
    }

    /// Register a cue with access to musical context for dynamic event construction.
    ///
    /// # Example
    /// ```ignore
    /// cues.on_with(CueRule::on_beat(), |ctx, cmd| {
    ///     cmd.trigger(BeatPulse { beat: ctx.beat, bar: ctx.bar });
    /// });
    /// ```
    pub fn on_with(
        &mut self,
        rule: CueRule,
        f: impl Fn(&CueContext, &mut Commands) + Send + Sync + 'static,
    ) -> CueId {
        let id = CueId(self.next_id);
        self.next_id += 1;
        self.cues.push(RegisteredCue {
            id,
            rule,
            fire: Box::new(f),
            last_fire_generation: u64::MAX,
            last_fire_beat: -1.0,
        });
        id
    }

    /// Remove a previously registered cue.
    pub fn remove(&mut self, id: CueId) {
        self.cues.retain(|c| c.id != id);
    }
}

// ─── Evaluation ───

/// Evaluate all registered cues against the current music state.
/// Called once per frame from `tick_music_clock` after the clock advances.
pub(crate) fn evaluate_cues(
    registry: &mut MusicCueRegistry,
    state: &MusicStateMachine,
    arrangement: Option<&Arrangement>,
    commands: &mut Commands,
    diagnostics: &mut super::state_machine::MusicDiagnostics,
) {
    let beats_per_bar = state.time_signature.0;
    let segment_total = state.segment_bars * beats_per_bar;
    let prev = state.prev_beat_clock;
    let curr = state.beat_clock;

    for cue in &mut registry.cues {
        // ─── Scope filters ───
        if let Some(ref seg_filter) = cue.rule.segment_filter {
            match &state.current_segment {
                Some(seg) if seg == seg_filter => {}
                _ => continue,
            }
        }
        if let Some(ref mode_filter) = cue.rule.mode_filter {
            match &state.current_mode {
                Some(mode) if mode == mode_filter => {}
                _ => continue,
            }
        }

        // ─── Parameter condition ───
        if let Some((ref param, min, max)) = cue.rule.condition {
            let val = state.parameters.get(param).copied().unwrap_or(0.0);
            if val < min || val > max {
                continue;
            }
        }

        // ─── Compute offset in beats ───
        let offset_beats = match cue.rule.offset {
            CueOffset::Exact => 0.0,
            CueOffset::BeatsBefore(b) => -b,
            CueOffset::BeatsAfter(b) => b,
            CueOffset::MsBefore(ms) => -(ms / 1000.0 * (state.bpm / 60.0)),
            CueOffset::MsAfter(ms) => ms / 1000.0 * (state.bpm / 60.0),
        };

        // ─── Determine if the cue should fire ───
        let fired = match &cue.rule.anchor {
            CueAnchor::Beat => {
                check_repeating_crossing(prev, curr, 1, offset_beats, cue, state.cue_generation)
            }
            CueAnchor::Downbeat => {
                check_repeating_crossing(prev, curr, beats_per_bar, offset_beats, cue, state.cue_generation)
            }
            CueAnchor::Marker(name) => {
                let marker_beat = arrangement
                    .and_then(|arr| state.current_segment.as_ref().and_then(|seg| arr.segments.get(seg)))
                    .and_then(|seg_def| seg_def.markers.get(name))
                    .map(|m| m.beat as f64);
                if let Some(anchor_beat) = marker_beat {
                    check_oneshot_crossing(prev, curr, anchor_beat + offset_beats, cue, state.cue_generation)
                } else {
                    false
                }
            }
            CueAnchor::SegmentStart => {
                if state.needs_initial_beat && offset_beats >= 0.0 {
                    // Beat 0 + positive offset: fire when crossing the offset beat
                    if offset_beats == 0.0 {
                        // Exact segment start — fire once per generation
                        check_oneshot_crossing(prev, curr, 0.0, cue, state.cue_generation)
                            || (state.needs_initial_beat && cue.last_fire_generation != state.cue_generation)
                    } else {
                        check_oneshot_crossing(prev, curr, offset_beats, cue, state.cue_generation)
                    }
                } else if offset_beats < 0.0 {
                    // "Before segment start" = near end of previous iteration (self-loop only).
                    // Trigger at (total_beats + offset_beats) in the previous generation.
                    let trigger = segment_total as f64 + offset_beats;
                    if trigger > 0.0 {
                        check_oneshot_crossing(prev, curr, trigger, cue, state.cue_generation)
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
            CueAnchor::SegmentEnd => {
                let trigger = segment_total as f64 + offset_beats;
                if trigger > 0.0 && trigger <= segment_total as f64 {
                    check_oneshot_crossing(prev, curr, trigger, cue, state.cue_generation)
                } else {
                    false
                }
            }
        };

        if fired {
            cue.last_fire_generation = state.cue_generation;
            cue.last_fire_beat = curr;

            let segment_beat = curr as u32;
            let abs_beat = state.absolute_beat_offset as u32 + segment_beat;
            // Loud log at loop boundary: whenever curr is near or above
            // segment_total (15+ in a 16-beat segment). Pinpoints phantom fires.
            if curr >= (segment_total as f64 - 1.0) || curr < 0.5 {
                diagnostics.push_event(format!(
                    "[DIAG-CUE-FIRE] anchor={:?} prev={:.4} curr={:.4} seg_total={} \
                     segment_beat={} abs_beat={} offset={} cue_gen={} needs_initial={}",
                    cue.rule.anchor, prev, curr, segment_total,
                    segment_beat, abs_beat, state.absolute_beat_offset,
                    state.cue_generation, state.needs_initial_beat,
                ));
            }
            let ctx = CueContext {
                beat: abs_beat,
                bar: abs_beat / beats_per_bar,
                beat_in_bar: abs_beat % beats_per_bar,
                segment_beat,
                segment: state.current_segment.clone().unwrap_or_default(),
                mode: state.current_mode.clone(),
                marker: match &cue.rule.anchor {
                    CueAnchor::Marker(name) => Some(name.clone()),
                    _ => None,
                },
                bpm: state.bpm,
                parameters: state.parameters.clone(),
            };
            (cue.fire)(&ctx, commands);
        }
    }
}

/// Check if a repeating anchor (Beat, Downbeat) was crossed this frame.
/// `period` is 1 for beats, beats_per_bar for downbeats.
fn check_repeating_crossing(
    prev: f64,
    curr: f64,
    period: u32,
    offset_beats: f64,
    cue: &RegisteredCue,
    generation: u64,
) -> bool {
    let p = period as f64;
    // Shift the timeline so the anchor point aligns with period boundaries.
    // For "1 beat before every downbeat" (offset = -1, period = 4):
    //   adjusted prev/curr shift by +1, so crossings at 3,7,11 become 4,8,12
    //   which are period boundaries.
    let adj_prev = prev - offset_beats;
    let adj_curr = curr - offset_beats;

    // Which period boundary did we cross?
    let prev_period = (adj_prev / p).floor() as i64;
    let curr_period = (adj_curr / p).floor() as i64;

    if curr_period > prev_period {
        // We crossed at least one period boundary.
        // Compute the actual trigger beat (un-shifted).
        let trigger_beat = curr_period as f64 * p + offset_beats;
        // Anti-re-fire: don't fire at the same beat in the same generation.
        if cue.last_fire_generation == generation
            && (cue.last_fire_beat - trigger_beat).abs() < 0.01
        {
            return false;
        }
        true
    } else {
        false
    }
}

/// Check if a one-shot trigger beat was crossed this frame.
fn check_oneshot_crossing(
    prev: f64,
    curr: f64,
    trigger_beat: f64,
    cue: &RegisteredCue,
    generation: u64,
) -> bool {
    if cue.last_fire_generation == generation {
        return false; // Already fired this segment iteration
    }
    // Standard crossing check: prev < trigger <= curr
    // For beat 0 at segment start: prev == 0.0 && curr == 0.0, handle with ==
    prev < trigger_beat && trigger_beat <= curr
}

// ─── Tests ───

#[cfg(test)]
mod tests {
    use super::*;

    fn make_state(prev: f64, curr: f64, bpm: f64, time_sig: (u32, u32), bars: u32) -> MusicStateMachine {
        MusicStateMachine {
            prev_beat_clock: prev,
            beat_clock: curr,
            bpm,
            time_signature: time_sig,
            segment_bars: bars,
            current_segment: Some("test_seg".to_string()),
            current_mode: Some("test_mode".to_string()),
            cue_generation: 1,
            needs_initial_beat: false,
            ..Default::default()
        }
    }

    fn dummy_cue() -> RegisteredCue {
        RegisteredCue {
            id: CueId(0),
            rule: CueRule::on_beat(),
            fire: Box::new(|_, _| {}),
            last_fire_generation: u64::MAX,
            last_fire_beat: -1.0,
        }
    }

    // ─── Repeating crossing (Beat) ───

    #[test]
    fn beat_crossing_fires() {
        let mut cue = dummy_cue();
        assert!(check_repeating_crossing(2.9, 3.1, 1, 0.0, &cue, 1));
        // Update tracking
        cue.last_fire_generation = 1;
        cue.last_fire_beat = 3.0;
        // Same beat in same generation should NOT re-fire
        assert!(!check_repeating_crossing(3.0, 3.1, 1, 0.0, &cue, 1));
    }

    #[test]
    fn beat_crossing_no_fire_within_beat() {
        let cue = dummy_cue();
        assert!(!check_repeating_crossing(2.1, 2.9, 1, 0.0, &cue, 1));
    }

    #[test]
    fn downbeat_crossing_fires_at_bar() {
        let cue = dummy_cue();
        // 4/4 time, crossing beat 4.0 (bar boundary)
        assert!(check_repeating_crossing(3.9, 4.1, 4, 0.0, &cue, 1));
    }

    #[test]
    fn downbeat_crossing_ignores_mid_bar_beat() {
        let cue = dummy_cue();
        // Crossing beat 2 in 4/4 — NOT a downbeat
        assert!(!check_repeating_crossing(1.9, 2.1, 4, 0.0, &cue, 1));
    }

    // ─── Repeating crossing with offset ───

    #[test]
    fn beat_before_offset() {
        let cue = dummy_cue();
        // "0.5 beats before every beat" → fires at 0.5, 1.5, 2.5, ...
        assert!(check_repeating_crossing(2.4, 2.6, 1, -0.5, &cue, 1));
    }

    #[test]
    fn downbeat_before_offset_1_beat() {
        let cue = dummy_cue();
        // "1 beat before every downbeat" in 4/4 → fires at beat 3, 7, 11, ...
        assert!(check_repeating_crossing(2.9, 3.1, 4, -1.0, &cue, 1));
        // Beat 4 itself should NOT fire
        assert!(!check_repeating_crossing(3.9, 4.1, 4, -1.0, &cue, 1));
    }

    // ─── One-shot crossing (Marker) ───

    #[test]
    fn oneshot_fires_on_crossing() {
        let cue = dummy_cue();
        assert!(check_oneshot_crossing(11.9, 12.1, 12.0, &cue, 1));
    }

    #[test]
    fn oneshot_no_fire_before_crossing() {
        let cue = dummy_cue();
        assert!(!check_oneshot_crossing(11.0, 11.5, 12.0, &cue, 1));
    }

    #[test]
    fn oneshot_no_re_fire_same_generation() {
        let mut cue = dummy_cue();
        cue.last_fire_generation = 1;
        assert!(!check_oneshot_crossing(11.9, 12.1, 12.0, &cue, 1));
    }

    #[test]
    fn oneshot_fires_new_generation() {
        let mut cue = dummy_cue();
        cue.last_fire_generation = 1;
        // New generation (e.g., segment looped)
        assert!(check_oneshot_crossing(11.9, 12.1, 12.0, &cue, 2));
    }

    // ─── Ms-to-beats conversion ───

    #[test]
    fn ms_offset_conversion() {
        // At 120 BPM: 1 beat = 500ms. 250ms = 0.5 beats.
        let offset = match CueOffset::MsBefore(250.0) {
            CueOffset::MsBefore(ms) => -(ms / 1000.0 * (120.0 / 60.0)),
            _ => unreachable!(),
        };
        assert!((offset - (-0.5)).abs() < 1e-10);
    }

    // ─── Parameter condition ───

    #[test]
    fn condition_satisfied() {
        let mut registry = MusicCueRegistry::default();
        let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fired_clone = fired.clone();

        registry.on_with(
            CueRule::on_beat().when("intensity", 0.5..=1.0),
            move |_, _| { fired_clone.store(true, std::sync::atomic::Ordering::SeqCst); },
        );

        let mut state = make_state(2.9, 3.1, 120.0, (4, 4), 8);
        state.parameters.insert("intensity".to_string(), 0.7);

        let mut world = World::new();
        let mut commands_queue = bevy::ecs::world::CommandQueue::default();
        let mut commands = Commands::new(&mut commands_queue, &world);
        evaluate_cues(&mut registry, &state, None, &mut commands, &mut super::super::state_machine::MusicDiagnostics::default());

        assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn condition_not_satisfied() {
        let mut registry = MusicCueRegistry::default();
        let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fired_clone = fired.clone();

        registry.on_with(
            CueRule::on_beat().when("intensity", 0.5..=1.0),
            move |_, _| { fired_clone.store(true, std::sync::atomic::Ordering::SeqCst); },
        );

        let mut state = make_state(2.9, 3.1, 120.0, (4, 4), 8);
        state.parameters.insert("intensity".to_string(), 0.2);

        let mut world = World::new();
        let mut commands_queue = bevy::ecs::world::CommandQueue::default();
        let mut commands = Commands::new(&mut commands_queue, &world);
        evaluate_cues(&mut registry, &state, None, &mut commands, &mut super::super::state_machine::MusicDiagnostics::default());

        assert!(!fired.load(std::sync::atomic::Ordering::SeqCst));
    }

    // ─── Scope filtering ───

    #[test]
    fn segment_filter_matches() {
        let mut registry = MusicCueRegistry::default();
        let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fired_clone = fired.clone();

        registry.on_with(
            CueRule::on_beat().in_segment("test_seg"),
            move |_, _| { fired_clone.store(true, std::sync::atomic::Ordering::SeqCst); },
        );

        let state = make_state(2.9, 3.1, 120.0, (4, 4), 8);
        let mut world = World::new();
        let mut commands_queue = bevy::ecs::world::CommandQueue::default();
        let mut commands = Commands::new(&mut commands_queue, &world);
        evaluate_cues(&mut registry, &state, None, &mut commands, &mut super::super::state_machine::MusicDiagnostics::default());

        assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn segment_filter_rejects() {
        let mut registry = MusicCueRegistry::default();
        let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fired_clone = fired.clone();

        registry.on_with(
            CueRule::on_beat().in_segment("other_seg"),
            move |_, _| { fired_clone.store(true, std::sync::atomic::Ordering::SeqCst); },
        );

        let state = make_state(2.9, 3.1, 120.0, (4, 4), 8);
        let mut world = World::new();
        let mut commands_queue = bevy::ecs::world::CommandQueue::default();
        let mut commands = Commands::new(&mut commands_queue, &world);
        evaluate_cues(&mut registry, &state, None, &mut commands, &mut super::super::state_machine::MusicDiagnostics::default());

        assert!(!fired.load(std::sync::atomic::Ordering::SeqCst));
    }

    // ─── CueId removal ───

    #[test]
    fn remove_cue_by_id() {
        let mut registry = MusicCueRegistry::default();
        let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fired_clone = fired.clone();

        let id = registry.on_with(
            CueRule::on_beat(),
            move |_, _| { fired_clone.store(true, std::sync::atomic::Ordering::SeqCst); },
        );

        registry.remove(id);

        let state = make_state(2.9, 3.1, 120.0, (4, 4), 8);
        let mut world = World::new();
        let mut commands_queue = bevy::ecs::world::CommandQueue::default();
        let mut commands = Commands::new(&mut commands_queue, &world);
        evaluate_cues(&mut registry, &state, None, &mut commands, &mut super::super::state_machine::MusicDiagnostics::default());

        assert!(!fired.load(std::sync::atomic::Ordering::SeqCst));
    }
}

use bevy::prelude::*;
use kira::{Decibels, StartTime, Tween};
use std::time::Duration;

use crate::engine::{AudioEngine, StemHandle, linear_to_db, SILENCE_DB, STEM_LAYER_FADE_SECS, MAX_DECAYING_STEMS};
use std::collections::HashMap;
use super::clock::MusicClock;
use super::config::{Arrangement, ExitCue, SegmentRef, PoolSelection, StemPlayMode};
use super::cues::{evaluate_cues, MusicCueRegistry};
use super::state_machine::{MusicStateMachine, PendingTransition, ActiveCrossfade};

/// Per-system state for clock drift instrumentation. Tracks the first
/// observed wall/clock anchor so we can print accumulated drift each tick.
#[derive(Default)]
pub(crate) struct ClockDebug {
    /// Frame counter for rate-limited logging.
    frame: u64,
    /// Which branch ran last frame ("clock" or "fallback"). Logs immediately
    /// when this changes so we can see fallback transitions.
    last_branch: &'static str,
    /// Wall clock elapsed (from Time) at the moment we first saw a
    /// non-fallback branch this play session. Reset on segment change
    /// so the "drift since anchor" number starts fresh per run.
    anchor_wall: Option<f64>,
    /// Audio elapsed (beats / bps for the anchor frame). Same contract.
    anchor_audio_secs: Option<f64>,
    /// segment_generation at the time anchor was set — used to reset when
    /// we transition to a new segment (e.g. None → Combat).
    anchor_generation: u64,
}

/// Runs in PreUpdate — advances the music clock from the Kira clock created
/// for the current segment (see [`MusicClock`]), falling back to game time
/// when no clock exists (headless, or the one frame between a transition
/// being decided and `sync_audio_playback` creating the new clock).
/// Evaluates registered cues (`MusicCueRegistry`) which trigger
/// developer-defined Bevy events when their anchors are crossed. Also drives
/// segment transitions via flow rules.
///
/// The Kira clock ticks once per beat (`ClockSpeed::TicksPerMinute(bpm)`)
/// and is monotonic — it never wraps or stalls, regardless of what the stem
/// audio is doing (`Once` stems ending early, loop regions wrapping, files a
/// few ms shorter than the segment math). The segment boundary is therefore
/// a single comparison, `beat_clock >= loop_duration`, observed on exactly
/// one frame per iteration.
///
/// For frame-precise animation sync, game systems should query
/// `MusicStateMachine` directly (e.g. `time_to_next_beat()`, `bar_phase()`)
/// rather than reacting to cue events.
pub(crate) fn tick_music_clock(
    mut state: ResMut<MusicStateMachine>,
    mut cue_registry: ResMut<MusicCueRegistry>,
    time: Res<Time>,
    engine: Option<NonSend<AudioEngine>>,
    arrangements: Res<Assets<Arrangement>>,
    mut commands: Commands,
    mut dbg: Local<ClockDebug>,
    mut diagnostics: ResMut<super::state_machine::MusicDiagnostics>,
) {
    // Reset recursion guard at frame start
    state.transition_triggered_this_frame = false;

    if !state.playing || state.paused {
        return;
    }

    // ─── 1. Advance the clock ───
    state.prev_beat_clock = state.beat_clock;
    let bps = state.bpm / 60.0;
    let dt = time.delta_secs_f64();
    let loop_duration = (state.segment_bars * state.time_signature.0) as f64;

    // Raw monotonic clock-beats (ticks + fraction) from the Kira clock
    // serving this segment generation. None when: running headless, the
    // clock for a just-decided transition hasn't been created yet
    // (sync_audio_playback creates it later this same frame), or clock
    // creation failed. The smoother turns the callback-granular reading
    // into a continuous monotonic position; with `raw = None` it degrades
    // to pure wall-time accumulation, which is the headless fallback.
    let raw_clock_beats = engine
        .as_ref()
        .and_then(|e| e.music_clock.as_ref())
        .filter(|c| c.generation == state.segment_generation)
        .map(|c| c.beats());

    let branch: &'static str = if raw_clock_beats.is_some() { "clock" } else { "fallback" };
    let clock_beats = state.clock_smoother.advance(raw_clock_beats, dt, bps);

    // The clock runs continuously across self-loops; the origin maps it
    // onto the current segment iteration. beat_clock may transiently exceed
    // loop_duration on the boundary frame — that overshoot is what lets
    // integer-crossing cues (Beat, Downbeat, SegmentEnd) fire naturally via
    // the prev→curr crossing in evaluate_cues before Section 7 wraps it.
    state.beat_clock = clock_beats - state.clock_origin_beats;

    // The segment-boundary signal. Because clock_beats is monotonic and
    // both consumers (a pending transition in Section 6, or the self-loop
    // in Section 7) immediately move beat_clock back below the boundary,
    // this is true on exactly one frame per iteration — no latch needed.
    let at_boundary = loop_duration > 0.0 && state.beat_clock >= loop_duration;

    // ─── Instrumentation: measure clock drift ───
    log_clock_debug(&mut dbg, &state, &time, engine.as_ref(), raw_clock_beats, bps, branch, &mut diagnostics);

    // ─── 1.5. Advance active crossfade ───
    // Wall-time driven by design: a crossfade should progress smoothly even
    // across the segment-boundary bookkeeping that resets beat_clock.
    if let Some(ref mut xfade) = state.active_crossfade {
        xfade.elapsed_beats += time.delta_secs_f64() * bps;
        if xfade.elapsed_beats >= xfade.total_beats as f64 {
            trace!("Crossfade from '{}' complete", xfade.from_segment);
            state.active_crossfade = None;
        }
    }

    let beats_per_bar = state.time_signature.0;

    // ─── 2. Evaluate registered cues ───
    // Replaces the old hardcoded beat/downbeat/marker/segment-change events.
    // Cues fire developer-defined Bevy events based on their registered
    // anchors, offsets, conditions, and scope filters.
    let arrangement = state.arrangement.as_ref().and_then(|h| arrangements.get(h));
    evaluate_cues(&mut cue_registry, &state, arrangement, &mut commands, &mut diagnostics);

    // Clear the one-frame signal consumed by SegmentStart cues.
    if state.needs_initial_beat {
        state.needs_initial_beat = false;
    }

    // ─── 3. Flow rule evaluation + transition execution ───
    if let (Some(arrangement), Some(segment_name)) =
        (arrangement, &state.current_segment.clone())
    {
        if let Some(segment) = arrangement.segments.get(segment_name) {
            evaluate_flow_rules(&mut state, arrangement);

            // ─── 6. Check if pending transition's exit cue has been reached ───
            let total_beats = segment.bars * beats_per_bar;
            if should_execute_transition(&state, total_beats, at_boundary) {
                let pending = state.pending_transition.take().unwrap();

                if pending.stop {
                    // Stop playback — current segment played through to exit cue
                    diagnostics.push_event("Music stopped via Stop flow rule".to_string());
                    state.playing = false;
                    state.current_segment = None;
                    state.segment_generation += 1;
                    if let Some(stinger) = pending.stinger {
                        state.pending_stinger = Some(stinger);
                    }
                } else if let (Some(target_mode), Some(target_arr_handle)) =
                    (pending.target_mode, pending.target_arrangement)
                {
                    // Cross-mode transition: swap the entire arrangement.
                    if let Some(new_arrangement) = arrangements.get(&target_arr_handle) {
                        state.deferred_transition_retries = 0;
                        configure_state_from_arrangement(
                            &mut state,
                            &target_mode,
                            new_arrangement,
                            target_arr_handle.clone(),
                            pending.crossfade_beats,
                            pending.stinger,
                            &mut diagnostics,
                        );
                    } else {
                        // Arrangement still loading — defer by re-setting pending
                        state.deferred_transition_retries += 1;
                        if state.deferred_transition_retries >= crate::engine::MAX_DEFERRED_TRANSITION_FRAMES {
                            error!(
                                "Abandoned mode transition to '{}' — arrangement failed to load \
                                 after {} frames. Check that the arrangement file exists and is valid.",
                                target_mode,
                                state.deferred_transition_retries,
                            );
                            state.deferred_transition_retries = 0;
                        } else {
                            trace!(
                                "Deferred mode transition to '{}' — arrangement not yet loaded (retry {}).",
                                target_mode,
                                state.deferred_transition_retries,
                            );
                            state.pending_transition = Some(PendingTransition {
                                target_segment: String::new(),
                                target_ref: None,
                                exit_at: ExitCue::Immediate,
                                crossfade_beats: pending.crossfade_beats,
                                stinger: pending.stinger,
                                target_mode: Some(target_mode),
                                target_arrangement: Some(target_arr_handle),
                                stop: false,
                            });
                        }
                    }
                } else {
                    // Intra-arrangement segment transition.
                    // Re-resolve pool targets for up-to-date parameters.
                    let final_target = pending.target_ref.as_ref()
                        .and_then(|seg_ref| {
                            let params = state.parameters.clone();
                            let mut pool_picks = state.pool_last_picks.clone();
                            let resolved = resolve_segment_ref(
                                seg_ref, arrangement, &params, &mut pool_picks,
                            );
                            state.pool_last_picks = pool_picks;
                            resolved
                        })
                        .unwrap_or(pending.target_segment);

                    execute_segment_transition(
                        &mut state,
                        &final_target,
                        pending.crossfade_beats,
                        false,
                        arrangement,
                        total_beats,
                        &mut diagnostics,
                    );
                }
            }
            // ─── 7. Fallback: segment end with no pending transition → loop ───
            //
            // `at_boundary` is observed on exactly one frame per iteration:
            // the underlying Kira clock is monotonic, and every path through
            // this block moves beat_clock back below the boundary (the
            // transition resets it; the self-loop subtracts total_beats and
            // advances clock_origin_beats by the same amount).
            else if at_boundary && state.pending_transition.is_none() {
                // Check if flow rules produce a next segment at section end
                let params = state.parameters.clone();
                let mut pool_picks = state.pool_last_picks.clone();
                let next_segment = resolve_next_segment(
                    arrangement,
                    segment_name,
                    &params,
                    &mut pool_picks,
                );
                state.pool_last_picks = pool_picks;

                if let Some(next) = next_segment {
                    execute_segment_transition(
                        &mut state,
                        &next,
                        0, // No crossfade for section-end default
                        false,
                        arrangement,
                        total_beats,
                        &mut diagnostics,
                    );
                } else {
                    // Self-loop — don't bump segment_generation (Loop stems
                    // keep playing). `segment_looped` signals
                    // sync_audio_playback to promote the pre-armed
                    // LoopAligned/Once restarts; cue_generation bumps so
                    // one-shot cues (markers, segment start/end) can fire
                    // again on the new iteration.
                    let prev_offset = state.absolute_beat_offset;
                    let prev_clock = state.beat_clock;
                    state.apply_self_loop(total_beats);
                    debug!(
                        "[DIAG-SELFLOOP] beat_clock {:.4} → {:.4} (total={}) offset {} → {} \
                         cue_gen={} clock_origin={:.4}",
                        prev_clock, state.beat_clock, total_beats,
                        prev_offset, state.absolute_beat_offset,
                        state.cue_generation, state.clock_origin_beats,
                    );
                }
            }
        }
    }

    // absolute_beat = offset from all completed segments + current position
    state.absolute_beat = state.absolute_beat_offset + state.beat_clock as u64;
}

/// Track wall-vs-clock drift and publish it (plus the current branch and
/// raw clock reading) into `MusicDiagnostics` when enabled.
///
/// Field meaning:
/// - `wall`  : Bevy Time::elapsed_secs_f64(). The OS monotonic clock.
/// - `raw_clock_beats` : raw Kira music-clock reading (audio-thread clock).
/// - `audio_secs` : (absolute_beat_offset + beat_clock) / bps — total musical
///                  time elapsed since the segment/arrangement began.
/// - `drift` : wall - audio_secs since the anchor frame. Positive means wall
///             time ran faster than the audio clock (or we're running on the
///             wall-time fallback).
/// - `branch`: clock | fallback.
fn log_clock_debug(
    dbg: &mut ClockDebug,
    state: &MusicStateMachine,
    time: &Time,
    engine: Option<&NonSend<AudioEngine>>,
    raw_clock_beats: Option<f64>,
    bps: f64,
    branch: &'static str,
    diagnostics: &mut super::state_machine::MusicDiagnostics,
) {
    dbg.frame += 1;

    let wall = time.elapsed_secs_f64();
    let stem_count = engine.map(|e| e.stems.active.len()).unwrap_or(0);

    // Audio elapsed = total beats played / bps. Anchored to the first
    // non-fallback frame we saw so we measure drift from a known alignment.
    let audio_secs = if bps > 0.0 {
        (state.absolute_beat_offset as f64 + state.beat_clock) / bps
    } else {
        0.0
    };

    // Establish/reset anchor. Reset when segment_generation bumps (e.g.
    // user transitioned back into combat) so "drift since anchor" reflects
    // only the current play session.
    if dbg.anchor_generation != state.segment_generation {
        dbg.anchor_wall = None;
        dbg.anchor_audio_secs = None;
        dbg.anchor_generation = state.segment_generation;
    }
    if dbg.anchor_wall.is_none() && branch != "fallback" {
        dbg.anchor_wall = Some(wall);
        dbg.anchor_audio_secs = Some(audio_secs);
    }

    let (wall_since_anchor, drift) =
        match (dbg.anchor_wall, dbg.anchor_audio_secs) {
            (Some(aw), Some(aa)) => {
                let w = wall - aw;
                let a = audio_secs - aa;
                (w, w - a)
            }
            _ => (0.0, 0.0),
        };

    let branch_changed = dbg.last_branch != branch;

    if branch_changed {
        dbg.last_branch = branch;
    }

    if diagnostics.enabled {
        diagnostics.wall_time = wall;
        // Raw clock position mapped into the current segment iteration —
        // roughly comparable to beat_clock, but unsmoothed.
        diagnostics.audio_beat_in_loop =
            raw_clock_beats.map(|r| r - state.clock_origin_beats);
        diagnostics.drift_seconds = drift;
        diagnostics.drift_ppm = if wall_since_anchor > 0.1 { drift / wall_since_anchor * 1_000_000.0 } else { 0.0 };
        diagnostics.active_stems = stem_count;
        diagnostics.current_branch = branch.to_string();
    }
}

/// Execute a transition to a new segment, updating all state machine fields.
fn execute_segment_transition(
    state: &mut MusicStateMachine,
    target_segment: &str,
    crossfade_beats: u32,
    _looped: bool,
    arrangement: &Arrangement,
    _completed_segment_beats: u32,
    diagnostics: &mut super::state_machine::MusicDiagnostics,
) {
    let old_segment = state.current_segment.clone();

    // Start crossfade if beats > 0
    if crossfade_beats > 0 {
        state.active_crossfade = Some(ActiveCrossfade {
            from_segment: old_segment.clone().unwrap_or_default(),
            total_beats: crossfade_beats,
            elapsed_beats: 0.0,
        });
        trace!(
            "Crossfade: '{}' → '{}' over {} beats",
            old_segment.as_deref().unwrap_or("(none)"),
            target_segment,
            crossfade_beats
        );
    }

    let prev_offset = state.absolute_beat_offset;
    let prev_clock = state.beat_clock;
    let prev_cue_gen = state.cue_generation;
    state.current_segment = Some(target_segment.to_string());
    // Use actual elapsed beats, not the segment's total length.
    // Accurate when transitions fire before the segment finishes
    // (e.g. Immediate or Beat exit cues).
    state.absolute_beat_offset += state.beat_clock as u64;
    state.beat_clock = 0.0;
    state.prev_beat_clock = 0.0;
    state.needs_initial_beat = true;
    state.segment_generation += 1;
    state.cue_generation += 1;
    // Clock resets — sync_audio_playback creates a fresh Kira clock for the
    // new generation; until then the smoother runs on wall time from zero.
    state.clock_origin_beats = 0.0;
    state.clock_smoother.reset();
    diagnostics.push_event(format!(
        "[DIAG-TRANSITION] {} → {} prev_clock={:.4} offset {} → {} cue_gen {} → {}",
        old_segment.as_deref().unwrap_or("?"), target_segment,
        prev_clock, prev_offset, state.absolute_beat_offset,
        prev_cue_gen, state.cue_generation,
    ));

    // Update segment properties from the new segment
    if let Some(new_seg) = arrangement.segments.get(target_segment) {
        state.segment_bars = new_seg.bars;
        // Per-segment BPM and time signature override the arrangement defaults
        state.bpm = new_seg.bpm.unwrap_or(arrangement.bpm);
        state.time_signature = new_seg.time_signature.unwrap_or(arrangement.time_signature);
    }
}

/// Evaluate flow rules each tick to see if conditions now match.
/// If a matching rule is found, populate `pending_transition` with
/// the target segment and exit cue. Does NOT execute the transition —
/// that happens when `should_execute_transition` returns true.
fn evaluate_flow_rules(
    state: &mut MusicStateMachine,
    arrangement: &Arrangement,
) {
    // Don't overwrite an existing pending transition
    if state.pending_transition.is_some() {
        return;
    }

    let Some(ref flow) = arrangement.flow else { return };
    let Some(ref current_seg) = state.current_segment.clone() else { return };

    for rule in &flow.rules {
        if !matches_segment_ref(&rule.from, current_seg, arrangement) {
            continue;
        }
        if !check_conditions(&rule.condition, &state.parameters) {
            continue;
        }

        // Handle Stop target — schedule playback stop at exit cue
        if matches!(&rule.next, SegmentRef::Stop) {
            state.pending_transition = Some(PendingTransition {
                target_segment: String::new(),
                target_ref: None,
                exit_at: rule.exit_at,
                crossfade_beats: rule.crossfade_beats,
                stinger: None,
                target_mode: None,
                target_arrangement: None,
                stop: true,
            });
            return;
        }

        // Resolve the target segment (will be re-resolved at execution time for pools)
        let params = state.parameters.clone();
        let mut pool_picks = state.pool_last_picks.clone();
        if let Some(target) = resolve_segment_ref(
            &rule.next, arrangement, &params, &mut pool_picks,
        ) {
            state.pool_last_picks = pool_picks;
            state.pending_transition = Some(PendingTransition {
                target_segment: target,
                target_ref: Some(rule.next.clone()),
                exit_at: rule.exit_at,
                crossfade_beats: rule.crossfade_beats,
                stinger: None,
                target_mode: None,
                target_arrangement: None,
                stop: false,
            });
            return;
        }
    }
}

/// Check if the pending transition's exit cue has been reached this frame.
///
/// `at_boundary` is true when `beat_clock` has reached/exceeded the segment's
/// loop duration. The underlying clock is monotonic and every boundary
/// consumer moves `beat_clock` back below the boundary, so this is observed
/// on exactly one frame per iteration — SectionEnd transitions can't
/// double-fire even when the game thread runs much faster than the audio
/// callback rate.
fn should_execute_transition(state: &MusicStateMachine, _total_beats: u32, at_boundary: bool) -> bool {
    let Some(ref pending) = state.pending_transition else { return false };
    let beats_per_bar = state.time_signature.0;

    match pending.exit_at {
        ExitCue::Immediate => true,
        ExitCue::Beat => {
            // Fire when we cross any integer beat boundary
            (state.beat_clock as u32) > (state.prev_beat_clock as u32)
        }
        ExitCue::BarEnd => {
            // Fire when we cross a bar boundary
            let prev_bar = state.prev_beat_clock as u32 / beats_per_bar;
            let curr_bar = state.beat_clock as u32 / beats_per_bar;
            curr_bar > prev_bar
        }
        ExitCue::SectionEnd => at_boundary,
    }
}


/// Evaluate flow rules to determine the next segment after the current one ends.
/// Used as a fallback when no pending_transition was set by evaluate_flow_rules.
fn resolve_next_segment(
    arrangement: &Arrangement,
    current_segment: &str,
    parameters: &std::collections::HashMap<String, f64>,
    pool_last_picks: &mut std::collections::HashMap<String, usize>,
) -> Option<String> {
    let flow = arrangement.flow.as_ref()?;

    // Find the first matching rule for the current segment
    for rule in &flow.rules {
        if !matches_segment_ref(&rule.from, current_segment, arrangement) {
            continue;
        }

        // Check conditions
        if !check_conditions(&rule.condition, parameters) {
            continue;
        }

        // Resolve the target (could be a pool or direct segment)
        return resolve_segment_ref(
            &rule.next,
            arrangement,
            parameters,
            pool_last_picks,
        );
    }

    None
}

/// Check if a SegmentRef matches the current segment name.
fn matches_segment_ref(
    seg_ref: &SegmentRef,
    current: &str,
    arrangement: &Arrangement,
) -> bool {
    match seg_ref {
        SegmentRef::Segment(name) => name == current,
        SegmentRef::Pool(pool_name) => {
            // Matches if the current segment is any member of this pool
            if let Some(pool) = arrangement.pools.get(pool_name) {
                pool.entries.iter().any(|e| e.segment == current)
            } else {
                false
            }
        }
        SegmentRef::Stop => false,
    }
}

/// Resolve a SegmentRef into an actual segment name.
fn resolve_segment_ref(
    seg_ref: &SegmentRef,
    arrangement: &Arrangement,
    parameters: &std::collections::HashMap<String, f64>,
    pool_last_picks: &mut std::collections::HashMap<String, usize>,
) -> Option<String> {
    match seg_ref {
        SegmentRef::Segment(name) => Some(name.clone()),
        SegmentRef::Stop => None,
        SegmentRef::Pool(pool_name) => {
            let pool = arrangement.pools.get(pool_name)?;

            // Filter entries by parameter conditions
            let eligible: Vec<(usize, &super::config::PoolEntry)> = pool
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| check_conditions(&entry.conditions, parameters))
                .collect();

            if eligible.is_empty() {
                return None;
            }

            let picked_index = match pool.selection {
                PoolSelection::RandomNoRepeat => {
                    let last = pool_last_picks.get(pool_name).copied();
                    pick_random_no_repeat(&eligible, last)
                }
                PoolSelection::Sequential => {
                    let last = pool_last_picks.get(pool_name).copied().unwrap_or(0);
                    let next = eligible
                        .iter()
                        .find(|(i, _)| *i > last)
                        .or_else(|| eligible.first());
                    next.map(|(i, _)| *i).unwrap_or(0)
                }
                PoolSelection::Shuffle => {
                    // Shuffle avoids repeats — like RandomNoRepeat but for pools
                    let last = pool_last_picks.get(pool_name).copied();
                    pick_random_no_repeat(&eligible, last)
                }
                PoolSelection::WeightedRandom => {
                    // Pure weighted random — may repeat the same entry
                    pick_weighted(&eligible)
                }
            };

            pool_last_picks.insert(pool_name.clone(), picked_index);
            pool.entries.get(picked_index).map(|e| e.segment.clone())
        }
    }
}

/// Check if all parameter conditions are met.
fn check_conditions(
    conditions: &std::collections::HashMap<String, (f64, f64)>,
    parameters: &std::collections::HashMap<String, f64>,
) -> bool {
    conditions.iter().all(|(param_name, (min, max))| {
        parameters
            .get(param_name)
            .map(|val| val >= min && val <= max)
            .unwrap_or(false)
    })
}

/// Pick a random index from eligible entries, avoiding the last pick.
fn pick_random_no_repeat(
    eligible: &[(usize, &super::config::PoolEntry)],
    last: Option<usize>,
) -> usize {
    use rand::RngExt;

    if eligible.len() == 1 {
        return eligible[0].0;
    }

    let filtered: Vec<_> = if let Some(last_idx) = last {
        eligible.iter().filter(|(i, _)| *i != last_idx).collect()
    } else {
        eligible.iter().collect()
    };

    if filtered.is_empty() {
        return eligible[0].0;
    }

    let mut rng = rand::rng();
    let pick = rng.random_range(0..filtered.len());
    filtered[pick].0
}

/// Pick a weighted random index from eligible entries.
fn pick_weighted(eligible: &[(usize, &super::config::PoolEntry)]) -> usize {
    use rand::RngExt;

    let total_weight: f64 = eligible.iter().map(|(_, e)| e.weight).sum();
    if total_weight <= 0.0 {
        return eligible.first().map(|(i, _)| *i).unwrap_or(0);
    }

    let mut rng = rand::rng();
    let mut roll: f64 = rng.random_range(0.0..total_weight);
    for (idx, entry) in eligible {
        roll -= entry.weight;
        if roll <= 0.0 {
            return *idx;
        }
    }

    eligible.last().map(|(i, _)| *i).unwrap_or(0)
}

// ─── Stem Playback Sync ───

/// Local state for sync_audio_playback to detect segment changes.
#[derive(Default)]
pub(crate) struct StemSyncState {
    /// The segment generation last time we started stems.
    last_generation: u64,
    /// Whether music was playing last frame.
    was_playing: bool,
    /// Stems that couldn't start at segment start — audio bytes not decoded
    /// yet, or no clock exists and their offset beat hasn't arrived. Retried
    /// each frame; a stem armed after its tick has passed starts immediately
    /// (Kira's `start_time` uses `>=` semantics).
    unarmed: Vec<(String, StemStartInfo)>,
    /// Info needed to restart LoopAligned/Once stems when the segment
    /// self-loops. Entries are removed once a stem is determined not to
    /// need a boundary restart (LoopAligned whose loop region spans the
    /// whole segment — its wrap *is* the restart).
    restart_on_loop: HashMap<String, StemStartInfo>,
}

/// Information needed to start (or restart) a stem.
#[derive(Clone)]
struct StemStartInfo {
    asset_path: String,
    offset_beat: f64,
    should_loop: bool,
    loop_duration_secs: Option<f64>,
    /// The stem's volume binding, resolved against current parameters at
    /// (re)start time so restarts enter at the right level.
    volume: crate::params::ParamBinding,
}

/// Runs in PostUpdate — syncs Kira audio playback to the state machine's decisions.
/// This is the only system that touches AudioEngine for music.
///
/// Responsibilities:
/// - Create the per-segment Kira clock and schedule stems on it
///   (sample-aligned starts, including beat-offset stems)
/// - Pre-arm next-iteration LoopAligned/Once restarts at the boundary tick
/// - Crossfade volumes between outgoing and incoming segments
/// - Drive per-stem volumes from their `volume` ParamBinding every frame
/// - Play transition stingers
pub(crate) fn sync_audio_playback(
    engine: Option<NonSendMut<AudioEngine>>,
    mut state: ResMut<MusicStateMachine>,
    arrangements: Res<Assets<Arrangement>>,
    audio_assets: Res<Assets<crate::audio_bytes::AudioBytes>>,
    asset_server: Res<AssetServer>,
    time: Res<Time>,
    mut sync: Local<StemSyncState>,
    mut diagnostics: ResMut<super::state_machine::MusicDiagnostics>,
) {
    let Some(mut engine) = engine else { return };

    // ─── Deferred clock pause (see drain.rs PauseBus/PauseAll) ───
    // The stems keep advancing through a pause fade; the clock is paused
    // when the fade completes so clock time and audio content freeze at the
    // same moment. Runs before the paused early-return below — the fade is
    // usually still counting down after `state.paused` is already set.
    if let Some(remaining) = engine.music_clock_pause_delay {
        let left = remaining - time.delta_secs_f64();
        if left <= 0.0 {
            if let Some(clock) = engine.music_clock.as_mut() {
                clock.handle.pause();
            }
            engine.music_clock_pause_delay = None;
        } else {
            engine.music_clock_pause_delay = Some(left);
        }
    }

    // ─── Handle music stop: kill all stems and the clock ───
    if !state.playing && sync.was_playing {
        let fade = Tween {
            duration: Duration::from_secs_f64(0.5),
            ..Default::default()
        };
        engine.stems.stop_all(fade);
        // Dropping the clock removes it on the audio thread and cancels
        // anything still scheduled against it.
        engine.music_clock = None;
        engine.music_clock_pause_delay = None;
        sync.unarmed.clear();
        sync.restart_on_loop.clear();
        sync.was_playing = false;
        return;
    }
    sync.was_playing = state.playing;

    if !state.playing || state.paused {
        return;
    }

    let bps = state.bpm / 60.0;
    let loop_duration_secs = if state.segment_bars > 0 {
        Some((state.segment_bars * state.time_signature.0) as f64 / bps)
    } else {
        None
    };

    // ─── Detect segment changes via generation counter ───
    let generation_changed = state.segment_generation != sync.last_generation;

    if generation_changed {
        sync.last_generation = state.segment_generation;

        // Tear down the previous generation's transport: cancel pre-armed
        // restarts, then drop the old clock — removing it on the audio
        // thread also cancels anything still scheduled against it. Stems
        // that are already audible are unaffected (their start gate has
        // passed); they're crossfaded or stopped below.
        engine.stems.cancel_scheduled();
        engine.music_clock = None;
        engine.music_clock_pause_delay = None;
        sync.unarmed.clear();
        sync.restart_on_loop.clear();

        let arrangement = state.arrangement.as_ref().and_then(|h| arrangements.get(h));

        // Preload all stem audio files across all segments so they're ready
        // before transitions happen.
        if let Some(arrangement) = arrangement {
            for segment_def in arrangement.segments.values() {
                for stem_def in segment_def.stems.values() {
                    let path = arrangement.resolve_stem_path(&stem_def.file);
                    engine.stems.preload(&path, &asset_server);
                }
            }
        }

        if let (Some(arrangement), Some(seg_name)) =
            (arrangement, &state.current_segment.clone())
        {
            if let Some(segment_def) = arrangement.segments.get(seg_name) {
                let has_crossfade = state.active_crossfade.is_some();

                if has_crossfade {
                    // Move current stems to crossfading (they'll be faded out over time)
                    let old_stems = std::mem::take(&mut engine.stems.active);
                    // If there are already crossfading stems (chained crossfade),
                    // don't hard-stop them — let them fade out gracefully via Kira tween.
                    if !engine.stems.crossfading.is_empty() {
                        // Calculate a smooth fade duration from the remaining crossfade progress.
                        // If the previous crossfade was 50% done, we only need to fade
                        // the displaced stems over their remaining portion — not slam them to silence.
                        let remaining_secs = state.active_crossfade.as_ref()
                            .map(|xf| {
                                let remaining_beats = (xf.total_beats as f64 - xf.elapsed_beats).max(0.0);
                                remaining_beats * (60.0 / state.bpm)
                            })
                            // Minimum 0.15s to avoid pops, max 2.0s to avoid hanging tails
                            .map(|s| s.clamp(0.15, 2.0))
                            .unwrap_or(0.5);

                        let decay_tween = Tween {
                            duration: Duration::from_secs_f64(remaining_secs),
                            ..Default::default()
                        };
                        let old_xfade: Vec<_> = engine.stems.crossfading.drain().collect();
                        for (_name, mut handle) in old_xfade {
                            // Fade to silence smoothly over the remaining duration,
                            // then stop once the fade completes. This avoids the audio pop
                            // caused by instantly setting volume to -80dB.
                            handle.set_volume(kira::Decibels(SILENCE_DB), decay_tween);
                            let stop_tween = Tween {
                                duration: Duration::from_secs_f64(remaining_secs + 0.05),
                                ..Default::default()
                            };
                            handle.stop(stop_tween);
                            engine.stems.decaying.push(crate::engine::DecayingStem {
                                handle,
                            });
                        }
                        trace!("Chained crossfade: moved {} old stems to decaying (fade {:.2}s)", engine.stems.decaying.len(), remaining_secs);
                    }
                    engine.stems.crossfading = old_stems;
                } else {
                    // Hard cut — stop old stems immediately
                    for (_, mut handle) in engine.stems.active.drain() {
                        handle.stop(Tween::default());
                    }
                    for (_, mut handle) in engine.stems.crossfading.drain() {
                        handle.stop(Tween::default());
                    }
                }

                // Fresh transport clock for this generation, one tick per
                // beat. Stems are scheduled on it while it's stopped, then
                // it's started below — Kira applies the whole batch on one
                // audio callback, so every stem (offset stems included) and
                // the clock itself begin sample-aligned.
                match engine.manager.add_clock(MusicClock::speed_for_bpm(state.bpm)) {
                    Ok(handle) => {
                        engine.music_clock = Some(MusicClock {
                            handle,
                            generation: state.segment_generation,
                        });
                    }
                    Err(e) => {
                        warn!(
                            "Failed to create music clock: {:?}. Stems start \
                             immediately and beat timing falls back to the wall clock.",
                            e
                        );
                    }
                }

                // Start new stems (respecting play_mode and offset)
                let music_bus_name =
                    state.music_bus.as_deref().unwrap_or("music").to_string();
                let mut deferred_stems: Vec<String> = Vec::new();

                for (stem_name, stem_def) in &segment_def.stems {
                    let asset_path = arrangement.resolve_stem_path(&stem_def.file);
                    let play_mode = stem_def.effective_play_mode();
                    let should_loop = !matches!(play_mode, StemPlayMode::Once);
                    let offset_beat = stem_def.offset.unwrap_or(0.0);
                    let info = StemStartInfo {
                        asset_path: asset_path.clone(),
                        offset_beat,
                        should_loop,
                        loop_duration_secs,
                        volume: stem_def.volume.clone(),
                    };

                    // Track stems that need restart on segment self-loop
                    if matches!(play_mode, StemPlayMode::LoopAligned | StemPlayMode::Once) {
                        sync.restart_on_loop.insert(stem_name.clone(), info.clone());
                    }

                    // Without a clock we can't schedule ahead — offset stems
                    // wait in the retry list for their game-thread beat.
                    if engine.music_clock.is_none() && offset_beat > 0.0 {
                        sync.unarmed.push((stem_name.clone(), info));
                        continue;
                    }

                    let target_db = stem_target_volume_db(stem_def, &state) as f32;
                    let initial_volume = if has_crossfade {
                        Decibels(SILENCE_DB)
                    } else {
                        Decibels(target_db)
                    };

                    // Schedule at the stem's beat tick. The clock origin is 0
                    // for a fresh generation, so the tick equals the offset.
                    let start = stem_start_time(&engine.music_clock, offset_beat);
                    let stem_handle = start_stem(
                        &mut engine,
                        &asset_path,
                        should_loop,
                        loop_duration_secs,
                        initial_volume,
                        start,
                        &music_bus_name,
                        &audio_assets,
                        &asset_server,
                    );

                    match stem_handle {
                        Some(handle) => {
                            engine.stems.active.insert(stem_name.clone(), handle);
                        }
                        None => {
                            // Audio not decoded yet — retried every frame;
                            // a late arm starts as soon as possible.
                            sync.unarmed.push((stem_name.clone(), info));
                            deferred_stems.push(stem_name.clone());
                        }
                    }
                }

                if !deferred_stems.is_empty() {
                    warn!(
                        "Segment '{}': {} stem(s) not decoded at segment start: [{}]. \
                         They join as soon as their audio is ready.",
                        seg_name,
                        deferred_stems.len(),
                        deferred_stems.join(", "),
                    );
                }

                diagnostics.push_event(format!(
                    "Started {} stems for segment '{}' ({} deferred)",
                    engine.stems.active.len(),
                    seg_name,
                    deferred_stems.len(),
                ));
            }
        }

        // Play stinger if one is pending
        if let Some(stinger_path) = state.pending_stinger.take() {
            let asset_path = arrangement
                .map(|a| a.resolve_stem_path(&stinger_path))
                .unwrap_or_else(|| stinger_path.clone());
            let stinger_data = engine.stems.get_or_load(&asset_path, &audio_assets, &asset_server);
            if stinger_data.is_none() {
                warn!("Failed to load stinger '{}' — transition will play without it.", stinger_path);
            }
            if let Some(data) = stinger_data {
                // Stingers are one-shot (no loop), scheduled at the new
                // segment's beat 0 so the accent lands exactly on the
                // downbeat alongside the stems.
                let data = data.start_time(stem_start_time(&engine.music_clock, 0.0));
                let music_bus_name = state.music_bus.as_deref().unwrap_or("music");
                let play_result = if let Some(bus) = engine.mixer.buses.get_mut(music_bus_name) {
                    bus.play(data)
                } else {
                    engine.manager.play(data)
                };
                match play_result {
                    Ok(_) => diagnostics.push_event(format!("Playing stinger: {}", stinger_path)),
                    Err(e) => warn!("Failed to play stinger '{}': {:?}", stinger_path, e),
                }
            }
        }

        // Everything for this generation is scheduled — start the transport.
        // The start command and the scheduled stems are applied on the same
        // audio callback, so playback begins together at tick 0.
        if let Some(clock) = engine.music_clock.as_mut() {
            clock.handle.start();
        }
    }

    // ─── Handle segment self-loop: bring in the LoopAligned/Once restarts ───
    if state.segment_looped {
        state.segment_looped = false;

        let music_bus_name = state.music_bus.as_deref().unwrap_or("music").to_string();
        let to_restart: Vec<_> = sync.restart_on_loop.iter()
            .map(|(name, info)| (name.clone(), info.clone()))
            .collect();

        for (stem_name, info) in to_restart {
            // Stop the previous iteration's instance (for Once stems it has
            // usually finished on its own). The pre-armed replacement started
            // exactly at the boundary tick on the audio thread; any overlap
            // with the old instance is bounded by one game frame and faded
            // out by the 10ms default tween.
            if let Some(mut handle) = engine.stems.active.remove(&stem_name) {
                handle.stop(Tween::default());
            }

            if let Some(armed) = engine.stems.scheduled.remove(&stem_name) {
                // Sample-aligned restart — already sounding since the boundary.
                engine.stems.active.insert(stem_name, armed);
            } else {
                // Couldn't be pre-armed (audio decoded late, no clock, …) —
                // start now at this iteration's offset tick; a tick already
                // in the past starts immediately.
                let target_db = info.volume.resolve(&state.parameters) as f32;
                let start = stem_start_time(
                    &engine.music_clock,
                    state.clock_origin_beats + info.offset_beat,
                );
                let handle = start_stem(
                    &mut engine,
                    &info.asset_path,
                    info.should_loop,
                    info.loop_duration_secs,
                    Decibels(target_db),
                    start,
                    &music_bus_name,
                    &audio_assets,
                    &asset_server,
                );
                if let Some(handle) = handle {
                    engine.stems.active.insert(stem_name, handle);
                }
            }
        }
    }

    // ─── Retry stems that couldn't start at segment start ───
    {
        let music_bus_name = state.music_bus.as_deref().unwrap_or("music").to_string();
        let mut i = 0;
        while i < sync.unarmed.len() {
            // With a clock the stem can always be scheduled (a tick in the
            // past starts immediately); without one, wait for the
            // game-thread beat to reach the offset.
            let can_start = engine.music_clock.is_some()
                || state.beat_clock >= sync.unarmed[i].1.offset_beat;
            if !can_start {
                i += 1;
                continue;
            }
            let (stem_name, info) = sync.unarmed[i].clone();

            let target_db = info.volume.resolve(&state.parameters) as f32;
            // During a crossfade the per-frame interpolation below owns
            // incoming volumes — enter silent and let it fade us in.
            let initial_volume = if state.active_crossfade.is_some() {
                Decibels(SILENCE_DB)
            } else {
                Decibels(target_db)
            };
            let start = stem_start_time(
                &engine.music_clock,
                state.clock_origin_beats + info.offset_beat,
            );
            let handle = start_stem(
                &mut engine,
                &info.asset_path,
                info.should_loop,
                info.loop_duration_secs,
                initial_volume,
                start,
                &music_bus_name,
                &audio_assets,
                &asset_server,
            );
            if let Some(handle) = handle {
                engine.stems.active.insert(stem_name, handle);
                sync.unarmed.remove(i);
            } else {
                // Audio still not decoded — try again next frame.
                i += 1;
            }
        }
    }

    // ─── Pre-armed restart maintenance ───
    if state.pending_transition.is_some() {
        // A transition will consume the upcoming boundary instead of a
        // self-loop — the armed restarts must never sound.
        engine.stems.cancel_scheduled();
    } else {
        // Idempotent: arms next-iteration restarts that aren't armed yet
        // (covers fresh segments, post-self-loop re-arming, and audio that
        // finished decoding mid-iteration).
        arm_restart_stems(&mut engine, &state, &mut sync, &audio_assets, &asset_server);
    }

    // ─── Crossfade volume interpolation ───
    if let Some(ref xfade) = state.active_crossfade {
        let progress = (xfade.elapsed_beats / xfade.total_beats as f64).clamp(0.0, 1.0);
        let fade_out_db = linear_to_db(1.0 - progress);
        let fade_in_db = linear_to_db(progress);

        // Per-stem target volume for the incoming segment, so a stem whose
        // ParamBinding maps to -20 dB fades in to -20 dB (not 0 dB).
        let segment = state.arrangement.as_ref()
            .and_then(|h| arrangements.get(h))
            .and_then(|arr| {
                let seg = state.current_segment.as_ref()?;
                arr.segments.get(seg)
            });

        // Instant tween — we update every frame
        let tween = Tween::default();

        for (_, handle) in engine.stems.crossfading.iter_mut() {
            handle.set_volume(Decibels(fade_out_db), tween);
        }
        for (stem_name, handle) in engine.stems.active.iter_mut() {
            let stem_target_db = segment
                .and_then(|seg| seg.stems.get(stem_name))
                .map(|stem| stem_target_volume_db(stem, &state) as f32)
                .unwrap_or(0.0);
            // Blend the fade-in envelope toward the stem's parameter-driven target.
            let target = stem_target_db + fade_in_db;
            handle.set_volume(Decibels(target), tween);
        }
    } else {
        // Crossfade complete — stop and remove crossfading stems
        if !engine.stems.crossfading.is_empty() {
            for (_, mut handle) in engine.stems.crossfading.drain() {
                handle.stop(Tween::default());
            }
        }
    }

    // Clean up decaying stems that have finished (Kira stops them via tween)
    engine.stems.decaying.retain(|s| s.handle.state() != kira::sound::PlaybackState::Stopped);

    // Cap decaying stems to prevent unbounded accumulation from rapid transitions
    while engine.stems.decaying.len() > MAX_DECAYING_STEMS {
        let mut oldest = engine.stems.decaying.remove(0);
        oldest.handle.stop(Tween::default());
    }

    // ─── Parameter-driven stem volumes ───
    update_stem_volumes(&mut engine, &state, &arrangements);
}

/// Where a stem should start: at the given absolute beat tick on the music
/// clock, or immediately when no clock exists (wall-clock fallback mode).
/// A tick that has already passed starts the sound as soon as possible.
fn stem_start_time(clock: &Option<MusicClock>, clock_beat: f64) -> StartTime {
    match clock {
        Some(c) => StartTime::ClockTime(c.at_beat(clock_beat)),
        None => StartTime::Immediate,
    }
}

/// Pre-arm next-iteration restarts of `LoopAligned`/`Once` stems at the
/// upcoming boundary tick, so a self-loop's restarts begin sample-aligned on
/// the audio thread instead of when the game thread notices the boundary.
///
/// Idempotent and cheap: skips stems already armed, no-ops without a clock
/// or while a transition is pending (the boundary will be a transition, not
/// a self-loop — armed restarts would have to be cancelled anyway).
///
/// `LoopAligned` stems whose loop region spans the whole segment are removed
/// from `restart_on_loop` here: their loop wrap lands exactly on the boundary
/// and *is* the restart — an armed second instance would double the content.
fn arm_restart_stems(
    engine: &mut AudioEngine,
    state: &MusicStateMachine,
    sync: &mut StemSyncState,
    audio_assets: &Assets<crate::audio_bytes::AudioBytes>,
    asset_server: &AssetServer,
) {
    if state.pending_transition.is_some() || engine.music_clock.is_none() {
        return;
    }
    let total_beats = (state.segment_bars * state.time_signature.0) as f64;
    if total_beats <= 0.0 {
        return;
    }
    let bps = state.bpm / 60.0;
    let segment_secs = total_beats / bps;
    let boundary = state.clock_origin_beats + total_beats;
    let music_bus_name = state.music_bus.as_deref().unwrap_or("music").to_string();

    let names: Vec<String> = sync.restart_on_loop.keys().cloned().collect();
    for stem_name in names {
        if engine.stems.scheduled.contains_key(&stem_name) {
            continue;
        }
        let Some(info) = sync.restart_on_loop.get(&stem_name).cloned() else { continue };
        // Need the decoded audio both to play and to decide whether a
        // restart is needed at all.
        let Some(data) = engine.stems.get_or_load(&info.asset_path, audio_assets, asset_server)
        else {
            continue; // not decoded yet — retried next frame
        };
        if info.should_loop && data.duration().as_secs_f64() >= segment_secs - 1e-6 {
            // LoopAligned with a file at least as long as the segment: the
            // loop region ends exactly at the boundary, so the wrap is the
            // restart. (Also removes the old behavior of audibly
            // re-triggering such stems at every loop.)
            sync.restart_on_loop.remove(&stem_name);
            continue;
        }

        let target_db = info.volume.resolve(&state.parameters) as f32;
        let start = stem_start_time(&engine.music_clock, boundary + info.offset_beat);
        let handle = start_stem(
            engine,
            &info.asset_path,
            info.should_loop,
            info.loop_duration_secs,
            Decibels(target_db),
            start,
            &music_bus_name,
            audio_assets,
            asset_server,
        );
        if let Some(handle) = handle {
            engine.stems.scheduled.insert(stem_name, handle);
        }
    }
}

/// Load and play a single stem, returning the handle.
/// Audio bytes are loaded through Bevy's AssetServer and decoded via Kira.
/// Returns None if the audio bytes aren't loaded yet.
fn start_stem(
    engine: &mut AudioEngine,
    asset_path: &str,
    should_loop: bool,
    loop_duration_secs: Option<f64>,
    initial_volume: Decibels,
    start: StartTime,
    music_bus_name: &str,
    audio_assets: &Assets<crate::audio_bytes::AudioBytes>,
    asset_server: &AssetServer,
) -> Option<StemHandle> {
    let data = engine.stems.get_or_load(asset_path, audio_assets, asset_server)?;
    let data = data.volume(initial_volume).start_time(start);

    let data = if should_loop {
        if let Some(dur_secs) = loop_duration_secs {
            let file_dur = data.duration().as_secs_f64();
            let end = dur_secs.min(file_dur);
            data.loop_region(0.0..end)
        } else {
            data.loop_region(..)
        }
    } else {
        data
    };

    let play_result = if let Some(bus) = engine.mixer.buses.get_mut(music_bus_name) {
        bus.play(data)
    } else {
        engine.manager.play(data)
    };

    match play_result {
        Ok(handle) => Some(StemHandle(handle)),
        Err(e) => {
            warn!("Failed to play stem '{}': {:?}", asset_path, e);
            None
        }
    }
}

/// Resolve a stem's target volume (dB) given the current parameter set.
/// Uses the stem's `volume` binding: `Fixed(db)` or `Param(name, mapping)`.
fn stem_target_volume_db(stem: &super::config::StemDef, state: &MusicStateMachine) -> f64 {
    stem.volume.resolve(&state.parameters)
}

/// Update stem volumes every frame from each stem's `volume` ParamBinding.
/// Called outside crossfades; during a crossfade the crossfade code blends
/// between the incoming stem's target and silence.
fn update_stem_volumes(
    engine: &mut AudioEngine,
    state: &MusicStateMachine,
    arrangements: &Assets<Arrangement>,
) {
    if state.active_crossfade.is_some() {
        return;
    }

    let Some(arrangement) = state.arrangement.as_ref().and_then(|h| arrangements.get(h)) else {
        return;
    };
    let Some(seg_name) = &state.current_segment else { return };
    let Some(segment) = arrangement.segments.get(seg_name) else { return };

    let tween = Tween {
        duration: Duration::from_secs_f64(STEM_LAYER_FADE_SECS),
        ..Default::default()
    };
    for (stem_name, handle) in engine.stems.active.iter_mut() {
        let Some(stem_def) = segment.stems.get(stem_name) else { continue };
        let db = stem_target_volume_db(stem_def, state) as f32;
        handle.set_volume(Decibels(db), tween);
    }
}

/// Handle to the loaded music_transitions.transitions.ron asset.
/// Inserted at Startup by `load_music_transitions`.
#[derive(Resource)]
pub struct MusicTransitionsHandle(pub Handle<super::config::MusicTransitions>);

/// Kick off loading the music transitions config at startup.
/// Silently skipped if the file doesn't exist on disk — checked via Bevy's
/// configured `AssetSource` so custom `AssetPlugin::file_path` values are
/// respected.
pub(crate) fn load_music_transitions(
    mut commands: Commands,
    asset_server: Res<AssetServer>,
    config: Res<crate::plugin::AudioConfig>,
) {
    let path = &config.transitions_path;
    if crate::audio_bytes::asset_file_exists(&asset_server, path) {
        let handle = asset_server.load(path.clone());
        commands.insert_resource(MusicTransitionsHandle(handle));
    } else {
        trace!(
            "Music transitions file '{}' not found, skipping. \
             This is normal if your project doesn't use music transitions.",
            path,
        );
    }
}

/// Scan `arrangements_path` at startup and register every discovered
/// arrangement RON. Skipped under [`crate::plugin::AssetLoadMode::Manual`].
///
/// Both layouts are picked up:
/// - File-based: `audio/arrangements/combat.arrangement.ron` → `"combat"`
/// - Directory-based: `audio/arrangements/combat/arrangement.ron` → `"combat"`
///
/// Discovery only kicks off the RON loads. The actual stem audio is queued
/// later by `auto_preload_arrangement_stems` once each arrangement asset
/// finishes parsing — that's when we know which stem files it references.
pub(crate) fn auto_discover_arrangements(
    mut registry: ResMut<super::registry::ArrangementRegistry>,
    asset_server: Res<AssetServer>,
    config: Res<crate::plugin::AudioConfig>,
) {
    if registry.scanned {
        return;
    }
    registry.scanned = true;
    if config.load_mode == crate::plugin::AssetLoadMode::Manual {
        return;
    }

    let base = config.arrangements_path.trim_end_matches('/').to_string();
    let base_prefix = format!("{}/", base);

    let file_based = crate::audio_bytes::scan_asset_dir(&asset_server, &base, ".arrangement.ron");
    let dir_based = crate::audio_bytes::scan_asset_dir(&asset_server, &base, "/arrangement.ron");

    for path in &file_based {
        let path_str = path.to_string_lossy().replace('\\', "/");
        let rel = path_str.strip_prefix(&base_prefix).unwrap_or(&path_str);
        let name = rel.trim_end_matches(".arrangement.ron").to_string();
        if name.is_empty() || registry.handles.contains_key(&name) {
            continue;
        }
        let handle = asset_server.load(path_str);
        registry.handles.insert(name, handle);
    }
    for path in &dir_based {
        let path_str = path.to_string_lossy().replace('\\', "/");
        let rel = path_str.strip_prefix(&base_prefix).unwrap_or(&path_str);
        let name = rel.trim_end_matches("/arrangement.ron").to_string();
        if name.is_empty() || registry.handles.contains_key(&name) {
            continue;
        }
        let handle = asset_server.load(path_str);
        registry.handles.insert(name, handle);
    }

    if !registry.handles.is_empty() {
        info!(
            "Auto-discovered {} arrangement(s) under '{}'",
            registry.handles.len(),
            base,
        );
    } else {
        trace!(
            "No arrangements discovered under '{}' (directory missing or empty).",
            base,
        );
    }
}

/// Once an arrangement RON finishes loading, queue its stem audio files
/// for decoding. Skipped unless `load_mode == EagerAll`.
///
/// Tracks which arrangements have been processed in the registry's
/// `preloaded` set so each one is walked exactly once. Hot-reload clears
/// entries so modified arrangements re-queue newly referenced stem files.
pub(crate) fn auto_preload_arrangement_stems(
    mut engine: Option<NonSendMut<AudioEngine>>,
    mut registry: ResMut<super::registry::ArrangementRegistry>,
    arrangements: Res<Assets<Arrangement>>,
    asset_server: Res<AssetServer>,
    config: Res<crate::plugin::AudioConfig>,
) {
    if config.load_mode != crate::plugin::AssetLoadMode::EagerAll {
        return;
    }
    let Some(ref mut engine) = engine else { return };

    let mut newly_preloaded: Vec<String> = Vec::new();
    for (name, handle) in &registry.handles {
        if registry.preloaded.contains(name) {
            continue;
        }
        let Some(arrangement) = arrangements.get(handle) else {
            continue;
        };
        for seg_def in arrangement.segments.values() {
            for stem_def in seg_def.stems.values() {
                let path = arrangement.resolve_stem_path(&stem_def.file);
                engine.stems.preload(&path, &asset_server);
            }
        }
        newly_preloaded.push(name.clone());
    }
    registry.preloaded.extend(newly_preloaded);
}

/// Runs in PostUpdate — processes pending music transitions from the drain system.
/// Resolves mode strings (e.g. "combat") into arrangements via the loaded
/// MusicTransitions asset, then configures the MusicStateMachine to play
/// the correct arrangement. Honors TransitionDef rules (exit cue, crossfade,
/// stingers) when transitioning between known mode pairs.
pub(crate) fn process_music_commands(
    engine: Option<NonSendMut<AudioEngine>>,
    mut state: ResMut<MusicStateMachine>,
    transitions_handle: Option<Res<MusicTransitionsHandle>>,
    transitions_assets: Res<Assets<super::config::MusicTransitions>>,
    arrangements: Res<Assets<Arrangement>>,
    asset_server: Res<AssetServer>,
    mut diagnostics: ResMut<super::state_machine::MusicDiagnostics>,
) {
    // Read pending mode from the state machine first (works in headless),
    // falling back to engine (for backwards compat).
    let pending_mode = state.pending_mode.take().or_else(|| {
        engine.as_ref().and_then(|e| e.pending_music_mode.clone())
    });

    let Some(mode) = pending_mode else { return };

    // Step 1: Look up the MusicTransitions asset
    let Some(transitions_handle) = transitions_handle else {
        warn!(
            "TransitionMusicTo('{}') — no MusicTransitionsHandle. \
             Ensure load_music_transitions runs at Startup.",
            mode
        );
        return;
    };
    let Some(transitions) = transitions_assets.get(&transitions_handle.0) else {
        trace!(
            "TransitionMusicTo('{}') — transitions asset not yet loaded, deferring.",
            mode
        );
        // Re-queue so we retry next frame once the asset finishes loading.
        state.pending_mode = Some(mode);
        return;
    };

    // Step 2: Resolve mode → arrangement path
    let Some(mode_def) = transitions.modes.get(&mode) else {
        warn!("TransitionMusicTo('{}') — unknown mode. Available: {:?}",
              mode, transitions.modes.keys().collect::<Vec<_>>());
        return;
    };

    let Some(arrangement_path) = &mode_def.arrangement else {
        // Mode with no arrangement = silence (e.g. a "none" mode)
        diagnostics.push_event(format!("Music mode '{}' has no arrangement — stopping music.", mode));
        state.playing = false;
        state.current_mode = Some(mode);
        state.arrangement = None;
        state.current_segment = None;
        state.segment_generation += 1; // Trigger stem stop
        return;
    };

    // Step 3: Look up TransitionDef for this mode pair
    let transition_def = state.current_mode.as_ref().and_then(|old_mode| {
        transitions.transitions.get(&(old_mode.clone(), mode.clone()))
    }).cloned();

    // Step 4: Load the arrangement asset
    let arrangement_handle: Handle<Arrangement> = asset_server.load(arrangement_path.clone());

    // Step 5: If a TransitionDef specifies a non-immediate exit cue,
    // defer the actual switch by setting a pending transition.
    if let Some(ref trans_def) = transition_def {
        if !matches!(trans_def.exit_at, ExitCue::Immediate) && state.playing {
            // Defer: let tick_music_clock pick up the pending transition
            // when the exit cue is reached. Preload the arrangement now.
            state.pending_transition = Some(PendingTransition {
                target_segment: String::new(), // Resolved when transition executes
                target_ref: None,
                exit_at: trans_def.exit_at,
                crossfade_beats: trans_def.crossfade_beats,
                stinger: trans_def.stinger.clone(),
                target_mode: Some(mode.clone()),
                target_arrangement: Some(arrangement_handle),
                stop: false,
            });
            trace!(
                "Music mode transition '{}' → '{}' deferred (exit_at: {:?})",
                state.current_mode.as_deref().unwrap_or("?"),
                mode,
                trans_def.exit_at
            );
            return;
        }
    }

    // Step 6: Immediate transition — configure now
    let stinger = transition_def.as_ref().and_then(|t| t.stinger.clone());
    if let Some(arrangement) = arrangements.get(&arrangement_handle) {
        let crossfade = transition_def.as_ref().map(|t| t.crossfade_beats).unwrap_or(0);
        configure_state_from_arrangement(
            &mut state,
            &mode,
            arrangement,
            arrangement_handle.clone(),
            crossfade,
            stinger,
            &mut diagnostics,
        );
    } else {
        // Arrangement not loaded yet — re-queue so we retry next frame.
        // The `asset_server.load()` call above already kicked off loading,
        // so it should be available shortly.
        // IMPORTANT: Store the handle in the state machine to keep it alive.
        // Without a strong handle, Bevy cancels the async load task.
        trace!(
            "Music mode '{}' — arrangement '{}' loading, will retry next frame.",
            mode, arrangement_path
        );
        state.arrangement = Some(arrangement_handle);
        state.pending_mode = Some(mode);
    }
}

/// Configure the state machine from a loaded arrangement.
fn configure_state_from_arrangement(
    state: &mut MusicStateMachine,
    mode: &str,
    arrangement: &Arrangement,
    handle: Handle<Arrangement>,
    crossfade_beats: u32,
    stinger: Option<String>,
    diagnostics: &mut super::state_machine::MusicDiagnostics,
) {
    let old_segment = state.current_segment.clone();

    // Start crossfade from old segment if requested
    if crossfade_beats > 0 {
        if let Some(old_seg) = &old_segment {
            state.active_crossfade = Some(ActiveCrossfade {
                from_segment: old_seg.clone(),
                total_beats: crossfade_beats,
                elapsed_beats: 0.0,
            });
        }
    }

    // Set pending stinger for sync_audio_playback to pick up
    state.pending_stinger = stinger;

    state.current_mode = Some(mode.to_string());
    state.arrangement = Some(handle);
    // Set arrangement defaults — may be overridden by entry segment below
    state.bpm = arrangement.bpm;
    state.time_signature = arrangement.time_signature;

    // Determine the entry segment
    let entry_segment = if let Some(ref flow) = arrangement.flow {
        match &flow.entry {
            SegmentRef::Segment(name) => Some(name.clone()),
            SegmentRef::Pool(pool_name) => {
                // Pick from the pool using current parameters
                let params = state.parameters.clone();
                let mut pool_picks = state.pool_last_picks.clone();
                let result = resolve_segment_ref(
                    &SegmentRef::Pool(pool_name.clone()),
                    arrangement,
                    &params,
                    &mut pool_picks,
                );
                state.pool_last_picks = pool_picks;
                result
            }
            SegmentRef::Stop => None,
        }
    } else {
        // No flow rules — use the first segment
        arrangement.segments.keys().next().cloned()
    };

    if let Some(ref seg_name) = entry_segment {
        if let Some(seg_def) = arrangement.segments.get(seg_name) {
            state.segment_bars = seg_def.bars;
            // Per-segment overrides for the entry segment
            if let Some(seg_bpm) = seg_def.bpm {
                state.bpm = seg_bpm;
            }
            if let Some(seg_ts) = seg_def.time_signature {
                state.time_signature = seg_ts;
            }
        }
    }

    state.current_segment = entry_segment.clone();
    state.beat_clock = 0.0;
    state.prev_beat_clock = 0.0;
    state.absolute_beat = 0;
    state.absolute_beat_offset = 0;
    state.playing = true;
    state.needs_initial_beat = true;
    state.segment_generation += 1;
    state.cue_generation += 1;
    // Clock resets — sync_audio_playback creates a fresh Kira clock for the
    // new generation; until then the smoother runs on wall time from zero.
    state.clock_origin_beats = 0.0;
    state.clock_smoother.reset();
    diagnostics.push_event(format!(
        "[DIAG-CONFIGURE] mode={} entry_segment={:?} offset reset to 0 cue_gen={}",
        mode, entry_segment, state.cue_generation,
    ));

    diagnostics.push_event(format!(
        "Music mode '{}' started — segment '{}', {:.0} BPM, {}/{}",
        mode,
        entry_segment.as_deref().unwrap_or("(none)"),
        state.bpm,
        state.time_signature.0,
        state.time_signature.1,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::state_machine::MusicStateMachine;
    use super::super::config::{ExitCue, PoolEntry};



    fn make_state(beat: f64, prev_beat: f64, time_sig: (u32, u32)) -> MusicStateMachine {
        MusicStateMachine {
            beat_clock: beat,
            prev_beat_clock: prev_beat,
            time_signature: time_sig,
            ..Default::default()
        }
    }

    fn with_pending(
        mut state: MusicStateMachine,
        exit_at: ExitCue,
    ) -> MusicStateMachine {
        state.pending_transition = Some(PendingTransition {
            target_segment: "next".to_string(),
            target_ref: None,
            exit_at,
            crossfade_beats: 0,
            stinger: None,
            target_mode: None,
            target_arrangement: None,
            stop: false,
        });
        state
    }

    // ─── should_execute_transition ───

    #[test]
    fn transition_immediate_always_fires() {
        let state = with_pending(make_state(0.0, 0.0, (4, 4)), ExitCue::Immediate);
        assert!(should_execute_transition(&state, 32, /*at_boundary=*/ false));
    }

    #[test]
    fn transition_beat_fires_on_crossing() {
        // Crossed from beat 2.8 to 3.2 → crossed integer boundary 3
        let state = with_pending(make_state(3.2, 2.8, (4, 4)), ExitCue::Beat);
        assert!(should_execute_transition(&state, 32, false));
    }

    #[test]
    fn transition_beat_no_crossing() {
        // 2.3 to 2.8 → still within beat 2, no crossing
        let state = with_pending(make_state(2.8, 2.3, (4, 4)), ExitCue::Beat);
        assert!(!should_execute_transition(&state, 32, false));
    }

    #[test]
    fn transition_bar_end_fires_on_bar_crossing() {
        // In 4/4: bar boundary at beat 4. Crossed from 3.9 to 4.1
        let state = with_pending(make_state(4.1, 3.9, (4, 4)), ExitCue::BarEnd);
        assert!(should_execute_transition(&state, 32, false));
    }

    #[test]
    fn transition_bar_end_no_crossing() {
        // Both in bar 0 (beats 0-3)
        let state = with_pending(make_state(2.5, 1.5, (4, 4)), ExitCue::BarEnd);
        assert!(!should_execute_transition(&state, 32, false));
    }

    #[test]
    fn transition_section_end_fires_when_boundary_hit() {
        // SectionEnd fires when the (monotonic) clock reaches the loop
        // boundary. The boundary is observed exactly once per iteration, so
        // no suppression latch is needed.
        let state = with_pending(make_state(15.99, 15.98, (4, 4)), ExitCue::SectionEnd);
        assert!(should_execute_transition(&state, 16, /*at_boundary=*/ true));
    }

    #[test]
    fn transition_section_end_not_yet() {
        // at_boundary=false → SectionEnd held back.
        let state = with_pending(make_state(31.9, 31.8, (4, 4)), ExitCue::SectionEnd);
        assert!(!should_execute_transition(&state, 32, /*at_boundary=*/ false));
    }

    #[test]
    fn transition_no_pending_returns_false() {
        let state = make_state(5.0, 4.0, (4, 4));
        assert!(!should_execute_transition(&state, 32, false));
    }

    // ─── check_conditions ───

    #[test]
    fn conditions_empty_always_true() {
        let conditions = std::collections::HashMap::new();
        let params = std::collections::HashMap::new();
        assert!(check_conditions(&conditions, &params));
    }

    #[test]
    fn conditions_satisfied() {
        let mut conditions = std::collections::HashMap::new();
        conditions.insert("intensity".to_string(), (0.5, 1.0));
        let mut params = std::collections::HashMap::new();
        params.insert("intensity".to_string(), 0.75);
        assert!(check_conditions(&conditions, &params));
    }

    #[test]
    fn conditions_at_boundary() {
        let mut conditions = std::collections::HashMap::new();
        conditions.insert("intensity".to_string(), (0.5, 1.0));
        let mut params = std::collections::HashMap::new();
        params.insert("intensity".to_string(), 0.5); // exactly at min
        assert!(check_conditions(&conditions, &params));
    }

    #[test]
    fn conditions_not_satisfied() {
        let mut conditions = std::collections::HashMap::new();
        conditions.insert("intensity".to_string(), (0.5, 1.0));
        let mut params = std::collections::HashMap::new();
        params.insert("intensity".to_string(), 0.3);
        assert!(!check_conditions(&conditions, &params));
    }

    #[test]
    fn conditions_missing_param_fails() {
        let mut conditions = std::collections::HashMap::new();
        conditions.insert("intensity".to_string(), (0.5, 1.0));
        let params = std::collections::HashMap::new();
        assert!(!check_conditions(&conditions, &params));
    }

    #[test]
    fn conditions_multiple_all_must_pass() {
        let mut conditions = std::collections::HashMap::new();
        conditions.insert("intensity".to_string(), (0.5, 1.0));
        conditions.insert("danger".to_string(), (0.0, 0.5));
        let mut params = std::collections::HashMap::new();
        params.insert("intensity".to_string(), 0.8);
        params.insert("danger".to_string(), 0.3);
        assert!(check_conditions(&conditions, &params));
    }

    #[test]
    fn conditions_multiple_one_fails() {
        let mut conditions = std::collections::HashMap::new();
        conditions.insert("intensity".to_string(), (0.5, 1.0));
        conditions.insert("danger".to_string(), (0.0, 0.5));
        let mut params = std::collections::HashMap::new();
        params.insert("intensity".to_string(), 0.8);
        params.insert("danger".to_string(), 0.9); // out of range
        assert!(!check_conditions(&conditions, &params));
    }

    // ─── pick_random_no_repeat ───

    fn pool_entry(name: &str, weight: f64) -> PoolEntry {
        PoolEntry {
            segment: name.to_string(),
            conditions: Default::default(),
            weight,
        }
    }

    #[test]
    fn pick_no_repeat_single_entry() {
        let entry = pool_entry("a", 1.0);
        let entries = vec![(0, &entry)];
        let idx = pick_random_no_repeat(&entries, None);
        assert_eq!(idx, 0);
    }

    #[test]
    fn pick_no_repeat_avoids_last() {
        let entry_a = pool_entry("a", 1.0);
        let entry_b = pool_entry("b", 1.0);
        let entries = vec![(0, &entry_a), (1, &entry_b)];
        // With only 2 entries and last=0, must always pick 1
        for _ in 0..20 {
            assert_eq!(pick_random_no_repeat(&entries, Some(0)), 1);
        }
    }

    // ─── pick_weighted ───

    #[test]
    fn pick_weighted_single_entry() {
        let entry = pool_entry("a", 1.0);
        let entries = vec![(0, &entry)];
        assert_eq!(pick_weighted(&entries), 0);
    }

    #[test]
    fn pick_weighted_zero_weight_fallback() {
        let entry = pool_entry("a", 0.0);
        let entries = vec![(0, &entry)];
        assert_eq!(pick_weighted(&entries), 0);
    }

    #[test]
    fn pick_weighted_returns_valid_index() {
        let entry_a = pool_entry("a", 1.0);
        let entry_b = pool_entry("b", 3.0);
        let entries = vec![(0, &entry_a), (1, &entry_b)];
        for _ in 0..100 {
            let idx = pick_weighted(&entries);
            assert!(idx == 0 || idx == 1, "weighted pick out of range: {}", idx);
        }
    }
}

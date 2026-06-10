mod audio_ids;
mod events;

use audio_ids::{Bus, Effect, MusicMode, Param, SfxEvent, arrange};
use bevy::asset::AssetPlugin;
use bevy::prelude::*;
use kibaudio::prelude::*;

use crate::events::{BeatPulse, DownbeatPulse, DropApproaching, IntenseDownbeat, MarkerHit, SegmentStarted};

fn main() {
    App::new()
        .add_plugins(DefaultPlugins.set(AssetPlugin {
            file_path: "examples/music_reactive/assets".to_string(),
            ..default()
        }))
        .add_plugins(GameAudioPlugin)
        .add_plugins(KiraEffectsPlugin)
        .add_systems(Startup, (setup_cues, print_help))
        .add_systems(Update, (handle_input, animate_beat_pulse))
        .add_observer(on_beat)
        .add_observer(on_downbeat)
        .add_observer(on_marker)
        .add_observer(on_segment_started)
        .add_observer(on_intense_downbeat)
        .add_observer(on_drop_approaching)
        .run();
}

fn print_help() {
    info!("=== Music Reactive Example ===");
    info!("(Default AssetLoadMode::EagerAll auto-loads every arrangement at startup.)");
    info!("Press 1 — transition to 'explore' mode");
    info!("Press 2 — transition to 'combat' mode");
    info!("Press 3 — transition to 'none' (silence)");
    info!("Press B — trigger 'boss_phase' interrupt (during combat)");
    info!("Press UP/DN — adjust 'intensity' parameter (0.0–1.0)");
    info!("Press M — pause/resume music bus only (SFX keep playing)");
    info!("Press SPACE — play a sound effect (unaffected by music pause)");
    info!("Press R — tween reverb send mix up");
    info!("Press T — tween reverb send mix back down");
}

// ─── Cue Registration ───
// Cues live in `MusicCueRegistry`. Each cue pairs a `CueRule` (what to anchor
// to + offset + optional filters) with either a static event (`on`) or a
// closure that builds a dynamic event from context (`on_with`).

fn setup_cues(mut cues: ResMut<MusicCueRegistry>) {
    // Every beat — uses ctx to populate absolute/segment beat info.
    cues.on_with(CueRule::on_beat(), |ctx, cmd| {
        cmd.trigger(BeatPulse {
            beat: ctx.beat,
            bar: ctx.bar,
            beat_in_bar: ctx.beat_in_bar,
            segment_beat: ctx.segment_beat,
        });
    });

    // Every downbeat (first beat of each bar).
    cues.on_with(CueRule::on_downbeat(), |ctx, cmd| {
        cmd.trigger(DownbeatPulse { bar: ctx.bar });
    });

    // Fires once at the start of each segment iteration.
    cues.on_with(CueRule::on_segment_start(), |ctx, cmd| {
        cmd.trigger(SegmentStarted {
            segment: ctx.segment.clone(),
        });
    });

    // Named markers defined in the arrangement RON. Nothing fires for
    // markers unless a cue is registered — the old system fired them
    // unconditionally.
    for marker in ["swell", "drop", "fill"] {
        cues.on_with(CueRule::on_marker(marker), |ctx, cmd| {
            cmd.trigger(MarkerHit {
                marker: ctx.marker.clone().unwrap_or_default(),
                segment: ctx.segment.clone(),
            });
        });
    }

    // Fire 100ms BEFORE the "drop" marker. The ms-to-beats conversion
    // uses the live BPM, so this stays correct even with per-segment BPM.
    cues.on(
        CueRule::on_marker("drop").offset(CueOffset::MsBefore(100.0)),
        DropApproaching,
    );

    // Parameter-gated + segment-scoped cue. Fires only when intensity is
    // in [0.5, 1.0] AND the current segment is combat's `loop`.
    cues.on(
        CueRule::on_downbeat()
            .when("intensity", 0.5..=1.0)
            .in_segment("loop"),
        IntenseDownbeat,
    );
}

fn handle_input(
    audio: Res<AudioDirector>,
    keys: Res<ButtonInput<KeyCode>>,
    mut intensity: Local<f64>,
    mut music_paused: Local<bool>,
) {
    if keys.just_pressed(KeyCode::Digit1) {
        audio.transition_music_to(MusicMode::Explore);
        info!("Transitioning to 'explore' arrangement");
    }
    if keys.just_pressed(KeyCode::Digit2) {
        audio.transition_music_to(MusicMode::Combat);
        info!("Transitioning to 'combat' arrangement");
    }
    if keys.just_pressed(KeyCode::Digit3) {
        audio.transition_music_to(MusicMode::None);
        info!("Transitioning to 'none' (silence)");
    }

    // Music interrupts — bypass flow rules for scripted moments.
    // This triggers the "boss_phase" interrupt defined in combat.arrangement.ron,
    // which jumps to the "boss_climax" segment at 160 BPM in 3/4 time
    // with a stinger sound over the crossfade.
    if keys.just_pressed(KeyCode::KeyB) {
        audio.trigger_interrupt(arrange::combat::Interrupt::BossPhase);
        info!("→ Triggered 'boss_phase' interrupt (160 BPM, 3/4 time, stinger)");
    }

    // Parameters drive both arrangement flow rules (which segment plays next)
    // and stem layers (which stems are audible at a given intensity).
    if keys.just_pressed(KeyCode::ArrowUp) {
        *intensity = (*intensity + 0.1).min(1.0);
        audio.set_parameter(Param::Intensity, *intensity);
        info!("intensity = {:.1}", *intensity);
    }
    if keys.just_pressed(KeyCode::ArrowDown) {
        *intensity = (*intensity - 0.1).max(0.0);
        audio.set_parameter(Param::Intensity, *intensity);
        info!("intensity = {:.1}", *intensity);
    }

    // Pause just the music bus — SFX keep playing.
    // The music clock freezes automatically because MusicStateMachine.music_bus
    // is set to "music" by default.
    if keys.just_pressed(KeyCode::KeyM) {
        *music_paused = !*music_paused;
        if *music_paused {
            audio.pause_bus(Bus::Music, 0.5);
            info!("Music bus paused (SFX still active)");
        } else {
            audio.resume_bus(Bus::Music, 0.5);
            info!("Music bus resumed");
        }
    }

    // Runtime effect parameter tweaks — no snapshot needed
    if keys.just_pressed(KeyCode::KeyR) {
        audio.set_effect_param(Bus::RoomReverb, Effect::Reverb, "mix", 0.9, 1.5);
        info!("Tweening room_reverb Reverb mix → 0.9 over 1.5s");
    }
    if keys.just_pressed(KeyCode::KeyT) {
        audio.set_effect_param(Bus::RoomReverb, Effect::Reverb, "mix", 0.0, 1.5);
        info!("Tweening room_reverb Reverb mix → 0.0 over 1.5s");
    }

    // SFX still work while music is paused
    if keys.just_pressed(KeyCode::Space) {
        audio.play_event(SfxEvent::UiClick, None);
    }
}

// ─── Cue Observers ───
// These fire as Bevy triggered events — standard observer pattern.
// Use them for reactive effects where one-frame latency is acceptable
// (particles, screen flash, SFX stingers).

fn on_beat(trigger: On<BeatPulse>) {
    let e = trigger.event();
    // Only log on downbeats to avoid spam; all beats are still available
    if e.beat_in_bar == 0 {
        info!(
            "BEAT {} (bar {}, segment beat {})",
            e.beat, e.bar, e.segment_beat
        );
    }
}

fn on_downbeat(trigger: On<DownbeatPulse>) {
    let e = trigger.event();
    trace!("DOWNBEAT — bar {}", e.bar);
}

fn on_marker(trigger: On<MarkerHit>) {
    let e = trigger.event();
    info!("MARKER '{}' in segment '{}'", e.marker, e.segment);
}

fn on_segment_started(trigger: On<SegmentStarted>) {
    info!("Segment started: '{}'", trigger.event().segment);
}

fn on_intense_downbeat(_trigger: On<IntenseDownbeat>) {
    info!("** INTENSE DOWNBEAT (intensity ≥ 0.5, combat 'loop' segment) **");
}

fn on_drop_approaching(_trigger: On<DropApproaching>) {
    info!(">>> DROP APPROACHING (100ms lead time) <<<");
}

// ─── Frame-Precise Animation Sync ───
// For tight visual sync (walk cycles, attack windups), query the
// MusicStateMachine directly every frame instead of reacting to events.

fn animate_beat_pulse(
    music: Res<MusicStateMachine>,
    // In a real game, this would query your sprite/mesh:
    // mut sprites: Query<&mut Transform, With<BeatPulseTarget>>,
) {
    if !music.playing || music.paused {
        return;
    }

    // Pulse scale: 1.0 at beat boundary, decays to 0.9 mid-beat
    let pulse = 1.0 - 0.1 * music.fractional_beat();
    let _scale = Vec3::splat(pulse as f32);

    // For scheduling an animation so a specific frame hits the downbeat:
    let _secs_to_downbeat = music.time_to_next_downbeat();
    let _lead_time = 0.3; // e.g., the windup takes 0.3s before the impact frame
    // if secs_to_downbeat <= lead_time && !already_started {
    //     player.play(attack_animation);
    // }

    // For rhythm game input judgment:
    let _ms_off_beat = music.distance_to_nearest_beat_ms();
    // if ms_off_beat < 20.0 { "Perfect!" }
    // else if ms_off_beat < 50.0 { "Great!" }
    // else if ms_off_beat < 100.0 { "Good" }

    // Bar phase for looping animations (0.0–1.0 per bar):
    let _bar_progress = music.bar_phase();
    // Use to seek a walk cycle so foot-plants align with beats

    // Log periodically for demo purposes
    // let beat = music.current_beat();
    // if beat % 16 == 0 && music.fractional_beat() < 0.02 {
    //     info!(
    //         "Clock: beat {:.1}, bar {}, segment progress {:.0}%, BPM {:.0}",
    //         music.beat_clock,
    //         music.current_bar(),
    //         music.segment_progress() * 100.0,
    //         music.bpm,
    //     );
    // }
}

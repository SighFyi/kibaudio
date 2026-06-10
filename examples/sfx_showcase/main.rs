//! SFX showcase: per-instance control, snapshots, effect tweaking, and loading screens.
//!
//! Demonstrates:
//! - Using KiraEffectsPlugin for automatic effect registration
//! - Returning SoundInstanceId for per-instance volume/pitch/pause
//! - Playing the same event multiple times with independent control
//! - Snapshot activation/deactivation (mix states with effect param overrides)
//! - Runtime effect parameter tweaking via set_effect_param()
//! - Loading screen via the default `AssetLoadMode::EagerAll` — no manual
//!   `preload_events` / `preload_event_audio` calls needed
//! - Stopping all instances of an event by name
//!
//! Run: `cargo run --example sfx_showcase`
//!
//! NOTE: Requires audio assets in `examples/sfx_showcase/assets/audio/`.

use bevy::prelude::*;
use bevy::asset::AssetPlugin;
use kibaudio::prelude::*;

#[path = "audio_ids.rs"]
mod audio_ids;
use audio_ids::{SfxEvent, Bus, Snapshot, Effect};

fn main() {
    App::new()
        .add_plugins(DefaultPlugins.set(AssetPlugin {
            file_path: "examples/sfx_showcase/assets".to_string(),
            ..default()
        }))
        // Default AudioConfig uses AssetLoadMode::EagerAll — every event RON
        // under `audio/events/` is auto-discovered and pre-decoded. No
        // `preload_events` calls needed.
        .add_plugins(GameAudioPlugin)
        .add_plugins(KiraEffectsPlugin)
        .init_state::<AppState>()
        .add_systems(Update, check_loading.run_if(in_state(AppState::Loading)))
        .add_systems(OnEnter(AppState::Playing), enter_playing)
        .add_systems(Update, handle_input.run_if(in_state(AppState::Playing)))
        .run();
}

#[derive(States, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
enum AppState {
    #[default]
    Loading,
    Playing,
}

// ─── Loading Screen ───
// AudioQuery aggregates progress across every discovered event + arrangement.
// Drive a progress bar from `load_progress()` and gate state on `all_loaded()`.

fn check_loading(
    audio_query: Res<AudioQuery>,
    mut next_state: ResMut<NextState<AppState>>,
) {
    let (loaded, total) = audio_query.load_progress();
    if total > 0 {
        let pct = (loaded as f32 / total as f32) * 100.0;
        trace!("Audio loading: {:.0}% ({loaded}/{total})", pct);
    }
    if audio_query.all_loaded() {
        info!("All audio loaded ({loaded}/{total})");
        next_state.set(AppState::Playing);
    }
}

// ─── Gameplay ───

fn enter_playing() {
    info!("=== SFX Showcase ===");
    info!("Press E — start engine loop (per-instance control)");
    info!("Press UP/DN — pitch engine up/down");
    info!("Press LEFT/RIGHT — engine volume up/down");
    info!("Press Q — pause engine instance");
    info!("Press W — resume engine instance");
    info!("Press S — stop engine with 1s fade");
    info!("Press SPACE — play footstep (fire-and-forget)");
    info!("Press X — play explosion");
    info!("Press F — stop ALL footstep instances (0.5s fade)");
    info!("Press 1 — activate 'underwater' snapshot (overrides volumes + effect params)");
    info!("Press 2 — deactivate 'underwater' snapshot");
    info!("Press 3 — one-off: tween reverb mix on room_reverb to 0.9");
    info!("Press 4 — one-off: tween reverb mix on room_reverb back to 0.4");
    info!("Press D — play dialogue (ducks music bus by -9dB automatically)");
}

/// Track active engine instance and its current pitch/volume.
#[derive(Default)]
struct EngineState {
    instance: Option<SoundInstanceId>,
    pitch: f64,
    volume: f64,
}

fn handle_input(
    audio: Res<AudioDirector>,
    keys: Res<ButtonInput<KeyCode>>,
    mut engine: Local<EngineState>,
) {
    // ─── Per-instance control ───
    // The engine loop demonstrates full instance lifecycle:
    // start → adjust pitch/volume in real time → pause → resume → fade out.

    if keys.just_pressed(KeyCode::KeyE) {
        // Type-safe: SfxEvent::SfxEngineLoop implements AsRef<str>
        let id = audio.play_event(SfxEvent::SfxEngineLoop, None);
        engine.instance = Some(id);
        engine.pitch = 1.0;
        engine.volume = 0.0; // 0 dB = full volume
        info!("Engine started (instance {:?})", id);
    }

    if let Some(id) = engine.instance {
        // Pitch: 0.5 = octave down, 1.0 = normal, 2.0 = octave up
        if keys.just_pressed(KeyCode::ArrowUp) {
            engine.pitch = (engine.pitch + 0.1).min(3.0);
            audio.set_instance_pitch(id, engine.pitch);
            info!("Engine pitch: {:.1}", engine.pitch);
        }
        if keys.just_pressed(KeyCode::ArrowDown) {
            engine.pitch = (engine.pitch - 0.1).max(0.3);
            audio.set_instance_pitch(id, engine.pitch);
            info!("Engine pitch: {:.1}", engine.pitch);
        }

        // Volume: 0 dB = full, -6 dB = half perceived loudness
        if keys.just_pressed(KeyCode::ArrowRight) {
            engine.volume = (engine.volume + 3.0).min(6.0);
            audio.set_instance_volume(id, engine.volume, 0.1);
            info!("Engine volume: {:.0} dB", engine.volume);
        }
        if keys.just_pressed(KeyCode::ArrowLeft) {
            engine.volume = (engine.volume - 3.0).max(-60.0);
            audio.set_instance_volume(id, engine.volume, 0.1);
            info!("Engine volume: {:.0} dB", engine.volume);
        }

        // Pause/resume freezes playback position (doesn't reset)
        if keys.just_pressed(KeyCode::KeyQ) {
            audio.pause_instance(id, 0.2);
            info!("Engine paused");
        }
        if keys.just_pressed(KeyCode::KeyW) {
            audio.resume_instance(id, 0.2);
            info!("Engine resumed");
        }

        // Stop with fade — after this, the instance ID is no longer valid
        if keys.just_pressed(KeyCode::KeyS) {
            audio.stop_instance(id, 1.0);
            engine.instance = None;
            info!("Engine stopping (1s fade)");
        }
    }

    // ─── Fire-and-forget with mass stop ───
    // Multiple footstep instances can be playing simultaneously.
    // stop_event() kills ALL instances of that event name.
    if keys.just_pressed(KeyCode::Space) {
        // Type-safe: no risk of typos
        audio.play_event(SfxEvent::SfxFootstep, None);
    }
    if keys.just_pressed(KeyCode::KeyX) {
        audio.play_event(SfxEvent::SfxExplosion, None);
    }
    if keys.just_pressed(KeyCode::KeyF) {
        audio.stop_event(SfxEvent::SfxFootstep, 0.5);
        info!("Stopped all footstep instances");
    }

    // ─── Snapshots ───
    // Snapshots override bus volumes AND effect parameters.
    // "underwater" sets: sfx -6dB + Filter cutoff 800Hz, music -12dB + Compressor threshold -24dB.
    // Multiple snapshots can be active simultaneously (priority-stacked).
    if keys.just_pressed(KeyCode::Digit1) {
        audio.activate_snapshot(Snapshot::Underwater);
        info!("Activated 'underwater' snapshot (volumes + effect params)");
    }
    if keys.just_pressed(KeyCode::Digit2) {
        audio.deactivate_snapshot(Snapshot::Underwater);
        info!("Deactivated 'underwater' snapshot (reverting to mixer defaults)");
    }

    // ─── One-off effect param tweaks ───
    // No snapshot needed — directly tween an effect parameter on a bus.
    // The effect must have been registered with the extended macro form.
    if keys.just_pressed(KeyCode::Digit3) {
        // Mix: typed bus enum + string effect/param names (effect params aren't codegen'd)
        audio.set_effect_param(Bus::RoomReverb, Effect::Reverb, "mix", 0.9, 1.0);
        info!("Tweening room_reverb Reverb mix → 0.9 over 1s");
    }
    if keys.just_pressed(KeyCode::Digit4) {
        audio.set_effect_param(Bus::RoomReverb, Effect::Reverb, "mix", 0.4, 1.0);
        info!("Tweening room_reverb Reverb mix → 0.4 over 1s");
    }

    // ─── Ducking demo ───
    // The dialogue bus has a duck rule: when dialogue is active, music drops -9dB.
    // Play a dialogue sound to hear the duck engage, then music restores when it ends.
    if keys.just_pressed(KeyCode::KeyD) {
        audio.play(SfxEvent::DialogueNpcLine);
        info!("Playing dialogue (music will duck by -9dB)");
    }
}

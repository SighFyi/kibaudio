//! Audio query demo: runtime state queries and loading screen pattern.
//!
//! Demonstrates:
//! - AudioQuery resource for checking playback state from game systems
//! - is_playing() to guard against overlapping sounds
//! - active_instance_count() for UI or gameplay logic
//! - Full loading screen pattern with config + audio progress tracking
//! - EventRegistry preloading and progress APIs
//!
//! Run: `cargo run --example audio_query_demo`
//!
//! NOTE: Requires audio assets in `examples/audio_query_demo/assets/audio/`.

use bevy::prelude::*;
use bevy::asset::AssetPlugin;
use kibaudio::prelude::*;
use kibaudio::events::SoundEvent;

#[path = "audio_ids.rs"]
mod audio_ids;
use audio_ids::SfxEvent;

fn main() {
    App::new()
        .add_plugins(DefaultPlugins.set(AssetPlugin {
            file_path: "examples/audio_query_demo/assets".to_string(),
            ..default()
        }))
        .insert_resource(AudioConfig::default())
        .add_plugins(GameAudioPlugin)
        .init_state::<AppState>()
        .add_systems(OnEnter(AppState::Loading), begin_loading)
        .add_systems(Update, loading_screen.run_if(in_state(AppState::Loading)))
        .add_systems(OnEnter(AppState::Playing), enter_playing)
        .add_systems(Update, gameplay.run_if(in_state(AppState::Playing)))
        .run();
}

#[derive(States, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
enum AppState {
    #[default]
    Loading,
    Playing,
}

// ─── Loading Screen ───
// Shows how to use EventRegistry to drive a loading bar. The loading
// sequence has two phases: config loading (tiny RON files) and audio
// loading (larger sound file decoding).

fn begin_loading(
    mut registry: ResMut<EventRegistry>,
    asset_server: Res<AssetServer>,
) {
    info!("=== Loading Screen ===");

    // Queue event configs for loading
    registry.preload_events(
        &[SfxEvent::UiAlert, SfxEvent::SfxCoin, SfxEvent::SfxHurt, SfxEvent::SfxJump, SfxEvent::SfxPowerup],
        &asset_server,
    );
}

fn loading_screen(
    mut registry: ResMut<EventRegistry>,
    event_assets: Res<Assets<SoundEvent>>,
    audio_assets: Res<Assets<AudioBytes>>,
    asset_server: Res<AssetServer>,
    mut next_state: ResMut<NextState<AppState>>,
) {
    // Phase 1: Wait for event.ron configs to load
    let (cfg_loaded, cfg_total) = registry.config_load_progress(&event_assets);
    if cfg_total > 0 && cfg_loaded < cfg_total {
        info!("  Configs: {}/{}", cfg_loaded, cfg_total);
        return;
    }

    // Phase 2: Trigger audio file decoding for all events
    for name in &[SfxEvent::UiAlert, SfxEvent::SfxCoin, SfxEvent::SfxHurt, SfxEvent::SfxJump, SfxEvent::SfxPowerup] {
        registry.preload_event_audio(name, &event_assets, &asset_server);
    }
    registry.process_pending_preloads(&audio_assets);

    // Phase 3: Track audio decoding progress
    let (audio_loaded, audio_total) = registry.audio_load_progress(&event_assets);
    if audio_total > 0 {
        let pct = (audio_loaded as f32 / audio_total as f32) * 100.0;
        info!("  Audio: {:.0}% ({}/{})", pct, audio_loaded, audio_total);
    }

    if registry.all_loaded(&event_assets) {
        info!("All audio loaded!");
        next_state.set(AppState::Playing);
    }
}

// ─── Gameplay ───
// Demonstrates AudioQuery for making gameplay decisions based on audio state.

fn enter_playing() {
    info!("=== Audio Query Demo ===");
    info!("Press SPACE — play 'sfx/jump' (guarded: won't overlap if already playing)");
    info!("Press C — play 'sfx/coin' (unlimited overlaps)");
    info!("Press H — play 'sfx/hurt'");
    info!("Press A — play 'ui/alert'");
    info!("Press P — play 'sfx/powerup'");
    info!("Press Q — log all active instance counts");
    info!("Press S — stop all 'sfx/coin' instances");
}

/// Tracks a cooldown for the HUD log to avoid spam.
#[derive(Default)]
struct QueryLogTimer(f32);

fn gameplay(
    audio: Res<AudioDirector>,
    audio_query: Res<AudioQuery>,
    keys: Res<ButtonInput<KeyCode>>,
    time: Res<Time>,
    mut log_timer: Local<QueryLogTimer>,
) {
    // ─── Guarded playback ───
    // Use AudioQuery to prevent overlapping jumps. The jump sound
    // should only play if no jump is currently active.
    if keys.just_pressed(KeyCode::Space) {
        if audio_query.is_playing(SfxEvent::SfxJump) {
            info!("Jump already playing — skipping");
        } else {
            audio.play_event(SfxEvent::SfxJump, None);
            info!("Jump!");
        }
    }

    // ─── Unguarded playback ───
    // Coins can overlap freely. We log the count to show AudioQuery tracking.
    if keys.just_pressed(KeyCode::KeyC) {
        audio.play_event(SfxEvent::SfxCoin, None);
        let count = audio_query.active_instance_count(SfxEvent::SfxCoin);
        info!("Coin! (now {} active)", count + 1); // +1 because this frame's play hasn't been drained yet
    }

    if keys.just_pressed(KeyCode::KeyH) {
        audio.play_event(SfxEvent::SfxHurt, None);
    }

    if keys.just_pressed(KeyCode::KeyA) {
        audio.play_event(SfxEvent::UiAlert, None);
    }

    if keys.just_pressed(KeyCode::KeyP) {
        audio.play_event(SfxEvent::SfxPowerup, None);
    }

    // ─── Batch stop by event name ───
    if keys.just_pressed(KeyCode::KeyS) {
        let count = audio_query.active_instance_count(SfxEvent::SfxCoin);
        audio.stop_event(SfxEvent::SfxCoin, 0.3);
        info!("Stopping {} coin instances", count);
    }

    // ─── Query all active instances ───
    // Log a summary of all playing events when Q is pressed.
    let all_events = [SfxEvent::UiAlert, SfxEvent::SfxCoin, SfxEvent::SfxHurt, SfxEvent::SfxJump, SfxEvent::SfxPowerup];
    if keys.just_pressed(KeyCode::KeyQ) {
        info!("─── Active Instances ───");
        for name in &all_events {
            let count = audio_query.active_instance_count(*name);
            if count > 0 {
                info!("  {}: {} active", name, count);
            }
        }
        let any_playing = all_events.iter().any(|n| audio_query.is_playing(*n));
        if !any_playing {
            info!("  (nothing playing)");
        }
    }

    // ─── Periodic HUD-style logging ───
    // In a real game, you'd update UI text; here we log periodically.
    log_timer.0 += time.delta_secs();
    if log_timer.0 >= 3.0 {
        log_timer.0 = 0.0;
        let total: u32 = all_events.iter().map(|n| audio_query.active_instance_count(*n)).sum();
        if total > 0 {
            info!("[HUD] {} total active sounds", total);
        }
    }
}

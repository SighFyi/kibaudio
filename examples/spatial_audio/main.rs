//! Spatial audio: 3D positioned sounds with listener tracking.
//!
//! Demonstrates:
//! - AudioListener component on the camera
//! - SpatialSound component for entity-tracked sounds
//! - Playing spatial events at world positions
//! - Manual position updates for non-entity sounds
//! - Distance-based attenuation with rolloff curves
//!
//! Run: `cargo run --example spatial_audio`
//!
//! NOTE: Requires audio assets in `examples/spatial_audio/assets/audio/`.

use bevy::prelude::*;
use bevy::asset::AssetPlugin;
use kibaudio::prelude::*;

#[path = "audio_ids.rs"]
mod audio_ids;
use audio_ids::SfxEvent;

fn main() {
    App::new()
        .add_plugins(DefaultPlugins.set(AssetPlugin {
            file_path: "examples/spatial_audio/assets".to_string(),
            ..default()
        }))
        .insert_resource(AudioConfig::default())
        .add_plugins(GameAudioPlugin)
        .add_systems(Startup, setup)
        .add_systems(Update, (handle_input, orbit_emitter, log_distances))
        .run();
}

/// Marker for the orbiting sound emitter entity.
#[derive(Component)]
struct OrbitEmitter {
    angle: f32,
    radius: f32,
    speed: f32,
}

/// Tracks a manually-positioned sound (no entity).
#[derive(Default)]
struct ManualSound {
    instance: Option<SoundInstanceId>,
    x: f32,
}

fn setup(
    mut commands: Commands,
    mut registry: ResMut<EventRegistry>,
    asset_server: Res<AssetServer>,
) {
    // Camera with AudioListener — this entity's transform drives the Kira listener.
    // Sounds pan left/right and attenuate based on distance from this point.
    commands.spawn((
        Camera2d,
        Transform::from_xyz(0.0, 0.0, 0.0),
        AudioListener,
    ));

    // Preload spatial events
    registry.preload_events(&[SfxEvent::SpatialEngineHum, SfxEvent::SpatialBeacon], &asset_server);

    info!("=== Spatial Audio Example ===");
    info!("An emitter orbits the listener automatically.");
    info!("Press E — spawn orbiting engine sound (entity-tracked via SpatialSound)");
    info!("Press B — play beacon at a fixed position (fire-and-forget spatial)");
    info!("Press M — start a manually-positioned sound");
    info!("Press LEFT/RIGHT — move the manual sound left/right");
    info!("Press S — stop the manual sound");
    info!("Press A/D — move the listener (camera) left/right");
}

fn handle_input(
    mut commands: Commands,
    audio: Res<AudioDirector>,
    keys: Res<ButtonInput<KeyCode>>,
    mut manual: Local<ManualSound>,
    mut listener_q: Query<&mut Transform, With<AudioListener>>,
) {
    // ─── Entity-tracked spatial sound ───
    // Spawn an entity with SpatialSound — its position is automatically
    // synced to Kira each frame. When the sound finishes, the component
    // is removed automatically.
    if keys.just_pressed(KeyCode::KeyE) {
        let start_pos = Vec3::new(5.0, 0.0, 0.0);
        let id = audio.play_event(SfxEvent::SpatialEngineHum, Some(start_pos));

        commands.spawn((
            Transform::from_translation(start_pos),
            SpatialSound::new(id),
            OrbitEmitter {
                angle: 0.0,
                radius: 5.0,
                speed: 1.0,
            },
        ));

        info!("Spawned orbiting engine at ({:.1}, 0, 0)", start_pos.x);
    }

    // ─── Fire-and-forget spatial ───
    // Play a spatial sound at a fixed world position.
    // No entity needed — it stays where you placed it.
    if keys.just_pressed(KeyCode::KeyB) {
        let pos = Vec3::new(-8.0, 0.0, 0.0);
        audio.play_event(SfxEvent::SpatialBeacon, Some(pos));
        info!("Played beacon at ({:.1}, 0, 0)", pos.x);
    }

    // ─── Manually positioned sound ───
    // For sounds that need position updates but aren't attached to entities,
    // use set_instance_position() directly.
    if keys.just_pressed(KeyCode::KeyM) {
        if manual.instance.is_none() {
            manual.x = 0.0;
            let pos = Vec3::new(manual.x, 0.0, 0.0);
            let id = audio.play_event(SfxEvent::SpatialEngineHum, Some(pos));
            manual.instance = Some(id);
            info!("Started manual sound at origin");
        }
    }

    if let Some(id) = manual.instance {
        let mut moved = false;
        if keys.pressed(KeyCode::ArrowLeft) {
            manual.x -= 0.15;
            moved = true;
        }
        if keys.pressed(KeyCode::ArrowRight) {
            manual.x += 0.15;
            moved = true;
        }
        if moved {
            audio.set_instance_position(id, Vec3::new(manual.x, 0.0, 0.0));
        }
    }

    if keys.just_pressed(KeyCode::KeyS) {
        if let Some(id) = manual.instance.take() {
            audio.stop_instance(id, 0.5);
            info!("Stopped manual sound");
        }
    }

    // ─── Move listener ───
    // Moving the listener changes the relative distance to all spatial sounds,
    // which changes their perceived volume and panning.
    if let Ok(mut transform) = listener_q.single_mut() {
        if keys.pressed(KeyCode::KeyA) {
            transform.translation.x -= 0.1;
        }
        if keys.pressed(KeyCode::KeyD) {
            transform.translation.x += 0.1;
        }
    }
}

/// Orbits emitter entities around the origin, demonstrating real-time
/// spatial position updates via the SpatialSound component.
fn orbit_emitter(
    time: Res<Time>,
    mut emitters: Query<(&mut Transform, &mut OrbitEmitter)>,
) {
    for (mut transform, mut emitter) in &mut emitters {
        emitter.angle += emitter.speed * time.delta_secs();
        transform.translation.x = emitter.angle.cos() * emitter.radius;
        transform.translation.z = emitter.angle.sin() * emitter.radius;
    }
}

/// Periodically log distances for demonstration.
fn log_distances(
    time: Res<Time>,
    mut timer: Local<f32>,
    listener: Query<&Transform, With<AudioListener>>,
    emitters: Query<&Transform, With<OrbitEmitter>>,
    audio_query: Res<AudioQuery>,
) {
    *timer += time.delta_secs();
    if *timer < 2.0 {
        return;
    }
    *timer = 0.0;

    let Ok(listener_pos) = listener.single() else { return };

    for emitter_pos in &emitters {
        let dist = listener_pos.translation.distance(emitter_pos.translation);
        info!(
            "Emitter at ({:.1}, {:.1}) — distance from listener: {:.1}",
            emitter_pos.translation.x, emitter_pos.translation.z, dist
        );
    }

    let engine_count = audio_query.active_instance_count(SfxEvent::SpatialEngineHum);
    let beacon_count = audio_query.active_instance_count(SfxEvent::SpatialBeacon);
    if engine_count > 0 || beacon_count > 0 {
        info!("Active: {} engine_hum, {} beacon", engine_count, beacon_count);
    }
}

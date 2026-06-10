//! Minimal example: play a sound event and control it.
//!
//! Demonstrates:
//! - Plugin setup with DefaultPlugins (windowed app)
//! - Preloading events at startup
//! - Playing sounds with fire-and-forget
//! - Per-instance control (volume, pitch, stop)
//! - Bus volume control
//! - Pause/resume
//! - Directory-based events (folder/event.ron pattern)
//!
//! Run: `cargo run --example minimal`
//!
//! NOTE: This example requires audio assets in `assets/audio/`.
//! See the README for the expected file layout.

use bevy::asset::AssetPlugin;
use bevy::prelude::*;
use kibaudio::prelude::*;

use crate::audio_ids::{SfxEvent, Bus};

mod audio_ids;

fn main() {
    App::new()
        .add_plugins(DefaultPlugins.set(AssetPlugin {
            file_path: "examples/minimal/assets".to_string(),
            ..default()
        }))
        // Default AudioConfig auto-discovers and pre-decodes every event RON
        // under `audio/events/` — no manual `preload_events` calls needed.
        .add_plugins(GameAudioPlugin)
        .add_systems(Startup, setup)
        .add_systems(Update, (handle_input, ui_click_button))
        .run();
}

fn setup(mut commands: Commands) {
    // Camera (required for UI rendering)
    commands.spawn(Camera2d);

    // UI button
    commands
        .spawn(Node {
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            ..default()
        })
        .with_children(|parent| {
            parent
                .spawn((
                    Button,
                    Node {
                        padding: UiRect::axes(Val::Px(32.0), Val::Px(12.0)),
                        justify_content: JustifyContent::Center,
                        align_items: AlignItems::Center,
                        ..default()
                    },
                    BackgroundColor(Color::srgb(0.25, 0.25, 0.3)),
                ))
                .with_child((
                    Text::new("Button"),
                    TextFont {
                        font_size: 24.0,
                        ..default()
                    },
                    TextColor(Color::WHITE),
                ));
        });

    info!("=== Minimal Audio Example ===");
    info!("Press SPACE  — play 'sfx/footstep' (fire-and-forget)");
    info!("Press A      — start 'sfx/ambient' (looping, fades in over 2s)");
    info!("Press S      — stop ambient with 2s fade");
    info!("Press UP/DN  — adjust SFX bus volume");
    info!("Press P      — pause all audio");
    info!("Press R      — resume all audio");
    info!("Click button — play 'ui/click'");
}

/// Button audio state — uses SoundSequence to handle press/hold/release timing.
struct ButtonAudioState {
    prev: Option<Interaction>,
    seq: SoundSequence,
}

impl Default for ButtonAudioState {
    fn default() -> Self {
        Self {
            prev: None,
            seq: SoundSequence::new(
                SfxEvent::UiClickPress,
                SfxEvent::UiClickHold,
                SfxEvent::UiClickRelease,
            )
            .with_hold_delay(0.08)
            .with_release_delay(0.06)
            .with_hold_fade_out(0.1),
        }
    }
}

/// Button with press/hold/release sounds using the SoundSequence helper.
/// All timing logic lives in the helper — game code just calls press/release/tick.
fn ui_click_button(
    audio: Res<AudioDirector>,
    time: Res<Time>,
    mut query: Query<(&Interaction, &mut BackgroundColor), With<Button>>,
    mut state: Local<ButtonAudioState>,
) {
    for (interaction, mut bg) in &mut query {
        let prev = state.prev.unwrap_or(Interaction::None);

        match (prev, *interaction) {
            (Interaction::None | Interaction::Hovered, Interaction::Pressed) => {
                bg.0 = Color::srgb(0.15, 0.15, 0.2);
                state.seq.press(&audio);
            }
            (Interaction::Pressed, Interaction::Hovered | Interaction::None) => {
                bg.0 = if *interaction == Interaction::Hovered {
                    Color::srgb(0.35, 0.35, 0.4)
                } else {
                    Color::srgb(0.25, 0.25, 0.3)
                };
                state.seq.release(&audio);
            }
            (Interaction::None, Interaction::Hovered) => {
                bg.0 = Color::srgb(0.35, 0.35, 0.4);
            }
            (Interaction::Hovered, Interaction::None) => {
                bg.0 = Color::srgb(0.25, 0.25, 0.3);
            }
            _ => {}
        }

        state.prev = Some(*interaction);
    }

    // Advance internal timers each frame
    state.seq.tick(time.delta_secs(), &audio);
}

/// Track the ambient loop instance so we can stop it later.
#[derive(Default)]
struct AmbientState {
    instance: Option<SoundInstanceId>,
}

fn handle_input(
    audio: Res<AudioDirector>,
    keys: Res<ButtonInput<KeyCode>>,
    mut ambient: Local<AmbientState>,
    mut sfx_volume: Local<f64>,
) {
    // ─── Fire-and-forget playback ───
    if keys.just_pressed(KeyCode::Space) {
        audio.play(SfxEvent::SfxFootstep);
        info!("Played footstep");
    }

    // ─── Controlled playback ───
    if keys.just_pressed(KeyCode::KeyA) {
        let id = audio.play(SfxEvent::SfxAmbient);
        ambient.instance = Some(id);
        info!("Started ambient sfx (instance {:?})", id);
    }
    if keys.just_pressed(KeyCode::KeyS) {
        if let Some(id) = ambient.instance.take() {
            audio.stop_instance(id, 2.0);
            info!("Stopping ambient with 2s fade");
        }
    }

    // ─── Bus volume ───
    if keys.just_pressed(KeyCode::ArrowUp) {
        *sfx_volume = (*sfx_volume + 3.0).min(6.0);
        audio.set_bus_volume(Bus::Sfx, *sfx_volume, 0.1);
        info!("SFX bus volume: {:.0} dB", *sfx_volume);
    }
    if keys.just_pressed(KeyCode::ArrowDown) {
        *sfx_volume = (*sfx_volume - 3.0).max(-60.0);
        audio.set_bus_volume(Bus::Sfx, *sfx_volume, 0.1);
        info!("SFX bus volume: {:.0} dB", *sfx_volume);
    }

    // ─── Global pause/resume ───
    if keys.just_pressed(KeyCode::KeyP) {
        audio.pause_all(0.3);
        info!("Paused all audio");
    }
    if keys.just_pressed(KeyCode::KeyR) {
        audio.resume_all(0.3);
        info!("Resumed all audio");
    }
}

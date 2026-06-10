//! # kibaudio
//!
//! A data-driven audio middleware plugin for [Bevy](https://bevyengine.org/),
//! built on [Kira](https://github.com/tesselode/kira).
//!
//! Provides professional game audio features — hierarchical bus routing,
//! adaptive music with beat-synced transitions, 3D spatial audio, mix
//! snapshots, and per-instance sound control — all driven by RON config files.
//!
//! ## Quick Start
//!
//! ```rust,ignore
//! use bevy::prelude::*;
//! use kibaudio::prelude::*;
//!
//! fn main() {
//!     App::new()
//!         .add_plugins(DefaultPlugins)
//!         .add_plugins(GameAudioPlugin)
//!         .add_systems(Update, gameplay)
//!         .run();
//! }
//!
//! fn gameplay(audio: Res<AudioDirector>, keys: Res<ButtonInput<KeyCode>>) {
//!     if keys.just_pressed(KeyCode::Space) {
//!         audio.play("sfx/footstep");
//!     }
//! }
//! ```
//!
//! No preloading ceremony needed: the default [`AssetLoadMode::EagerAll`]
//! discovers every event and arrangement at startup and pre-decodes their
//! audio. Gate loading screens on [`AudioQuery::all_loaded`].
//!
//! [`AssetLoadMode::EagerAll`]: crate::plugin::AssetLoadMode::EagerAll
//! [`AudioQuery::all_loaded`]: crate::query::AudioQuery::all_loaded
//!
//! ## Feature Overview
//!
//! - **Sound Events** — RON-configured sounds with playlists, variance, instancing,
//!   looping, fade-in, spatial positioning, and parameter-driven layers
//! - **Mixer** — Nested bus hierarchy with insert effects, send routing, and auto-ducking
//! - **Adaptive Music** — Segments, stems, beat-synced crossfades,
//!   flow rules, pools, interrupts, and intensity-driven layering
//! - **Spatial Audio** — Bevy component-based 3D positioning via [`AudioListener`] and
//!   [`SpatialSound`], backed by Kira's spatial tracks
//! - **Mix Snapshots** — Priority-stacked presets that override bus volumes and effect params
//! - **Beat Sync** — Sub-millisecond beat clock driven by a Kira clock on the audio thread, with queries
//!   for animation sync and rhythm games via [`MusicStateMachine`]
//! - **Type-Safe Codegen** — Companion `kiba-codegen` CLI generates `AsRef<str>` +
//!   `FromStr` enums from your RON configs
//!
//! ## Custom Asset Paths
//!
//! Insert an [`AudioConfig`] resource before adding the plugin:
//!
//! ```rust,ignore
//! app.insert_resource(AudioConfig {
//!     mixer_path: "audio/mixer.ron".to_string(),
//!     snapshots_path: "audio/snapshots".to_string(),
//!     events_path: "audio/events".to_string(),
//!     ..default()
//! })
//! .add_plugins(GameAudioPlugin);
//! ```
//!
//! See the [README](https://github.com/user/kibaudio) for full documentation.

pub mod audio_bytes;
pub mod director;
pub mod drain;
pub mod effects;
pub mod engine;
pub mod events;
pub mod helpers;
pub mod hot_reload;
pub mod mixer;
pub mod music;
pub mod params;
pub mod plugin;
pub mod query;
pub mod snapshots;
pub mod spatial;

pub mod prelude {
    pub use crate::audio_bytes::AudioBytes;
    pub use crate::director::{AudioDirector, SoundInstanceId, AudioListener, SpatialSound};
    pub use crate::effects::{EffectHandle, EffectRegistry, EffectParams, EffectDef, ParamValue, KiraEffectsPlugin};
    pub use crate::events::EventRegistry;
    pub use crate::music::MusicStateMachine;
    pub use crate::music::cues::{MusicCueRegistry, CueRule, CueAnchor, CueOffset, CueContext, CueId};
    pub use crate::query::AudioQuery;
    pub use crate::helpers::SoundSequence;
    pub use crate::kiba_effect;
    pub use crate::plugin::{AssetLoadMode, AudioConfig, GameAudioPlugin};
}
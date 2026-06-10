use bevy::prelude::*;

use crate::director::{AudioDirector, AudioListener, SoundInstanceId, SpatialSound};
use crate::effects;
use crate::engine::AudioEngine;
use crate::events;
use crate::mixer;
use crate::music;
use crate::query::AudioQuery;
use crate::snapshots;
use crate::spatial;

/// Controls how aggressively kibaudio loads assets at startup.
///
/// Most games can ship with the default ([`AssetLoadMode::EagerAll`]) and never
/// touch the manual preload APIs. Switch to [`AssetLoadMode::EagerConfigs`] or
/// [`AssetLoadMode::Manual`] only if you have a specific reason — usually
/// memory pressure on a very large catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AssetLoadMode {
    /// **Default.** At startup, scan `events_path` and `arrangements_path`,
    /// register every event and arrangement, and queue all referenced audio
    /// files for decoding. By the time `AudioQuery::all_loaded()` returns
    /// true, every sound in the project is in memory and will play with no
    /// hitch. Suits the vast majority of games.
    #[default]
    EagerAll,
    /// At startup, scan and load every event/arrangement *config* (the small
    /// RON files), but do not pre-decode any audio. Audio bytes load lazily
    /// on first play. Use when you have a huge audio catalog and want
    /// instantaneous game-state changes without paying memory upfront.
    EagerConfigs,
    /// Don't auto-discover anything. Game code must call
    /// [`EventRegistry::preload_events`] / [`AudioDirector::preload_stems`]
    /// explicitly. Use only if you're shipping DLC-style asset packs or
    /// otherwise need full control over what's loaded when.
    ///
    /// [`EventRegistry::preload_events`]: crate::events::EventRegistry::preload_events
    /// [`AudioDirector::preload_stems`]: crate::director::AudioDirector::preload_stems
    Manual,
}

/// Configuration for kibaudio asset paths and loading behavior.
///
/// All paths are relative to Bevy's asset directory (typically `assets/`).
/// Insert this resource **before** adding `GameAudioPlugin` to override defaults.
///
/// # Example
/// ```rust,ignore
/// app.insert_resource(AudioConfig {
///     mixer_path: "audio/mixer.ron".to_string(),
///     snapshots_path: "audio/snapshots".to_string(),
///     events_path: "audio/events".to_string(),
///     ..default()
/// })
/// .add_plugins(GameAudioPlugin);
/// ```
#[derive(Resource, Clone, Debug)]
pub struct AudioConfig {
    /// Path to the mixer config file. Default: `"audio/mixer.ron"`
    pub mixer_path: String,
    /// Path to the music transitions file.
    /// Default: `"audio/arrangements/transitions.ron"`.
    /// The file is loaded if it exists and silently skipped if it doesn't.
    pub transitions_path: String,
    /// Base directory for arrangement RON files. Default: `"audio/arrangements"`.
    ///
    /// Scanned at startup (when `load_mode` is not [`AssetLoadMode::Manual`])
    /// for `*.arrangement.ron` files (file-based) and `*/arrangement.ron`
    /// (directory-based). All discovered arrangements have their stem audio
    /// queued for decoding under [`AssetLoadMode::EagerAll`].
    ///
    /// If the directory does not exist, arrangement scanning is silently skipped.
    pub arrangements_path: String,
    /// Base directory for snapshot RON files. Default: `"audio/snapshots"`.
    ///
    /// Each snapshot is a separate `*.snapshot.ron` file. The snapshot name is
    /// derived from the path relative to this directory:
    /// - `audio/snapshots/underwater.snapshot.ron` → `"underwater"`
    /// - `audio/snapshots/combat/intense.snapshot.ron` → `"combat/intense"`
    ///
    /// If the directory does not exist, snapshot loading is silently skipped.
    pub snapshots_path: String,
    /// Base directory for event RON files. Default: `"audio/events"`
    ///
    /// Event names are resolved as `{events_path}/{name}.event.ron`
    /// or `{events_path}/{name}/event.ron` (directory-based events).
    pub events_path: String,
    /// How aggressively assets are auto-loaded at startup. See
    /// [`AssetLoadMode`]. Default: [`AssetLoadMode::EagerAll`] — scan and
    /// load everything so game systems can `audio.play(...)` from frame one
    /// once `AudioQuery::all_loaded()` reports ready.
    pub load_mode: AssetLoadMode,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            mixer_path: "audio/mixer.ron".to_string(),
            transitions_path: "audio/arrangements/transitions.ron".to_string(),
            arrangements_path: "audio/arrangements".to_string(),
            snapshots_path: "audio/snapshots".to_string(),
            events_path: "audio/events".to_string(),
            load_mode: AssetLoadMode::default(),
        }
    }
}

/// The main kibaudio plugin. Add to your Bevy `App` to enable audio.
///
/// # Basic usage
/// ```rust,ignore
/// app.add_plugins(GameAudioPlugin);
/// ```
///
/// # Custom asset paths
/// Insert an `AudioConfig` resource before adding the plugin:
/// ```rust,ignore
/// app.insert_resource(AudioConfig {
///     mixer_path: "audio/mixer.ron".to_string(),
///     snapshots_path: "audio/snapshots".to_string(),
///     events_path: "audio/events".to_string(),
///     ..default()
/// })
/// .add_plugins(GameAudioPlugin);
/// ```
pub struct GameAudioPlugin;

impl Plugin for GameAudioPlugin {
    fn build(&self, app: &mut App) {
        // Use existing AudioConfig if the user inserted one, otherwise use defaults.
        app.init_resource::<AudioConfig>();
        let config = app.world().resource::<AudioConfig>().clone();

        // Core engine (NonSend — pinned to main thread)
        // Gracefully handle missing audio device (CI, headless)
        match AudioEngine::new() {
            Ok(engine) => {
                app.insert_non_send_resource(engine);
            }
            Err(e) => {
                warn!("Failed to initialize audio engine: {:?}. Audio will be disabled.", e);
            }
        }

        // Public API resource
        app.init_resource::<AudioDirector>();

        // Effect registry (game code registers effect factories before mixer loads)
        app.init_resource::<effects::EffectRegistry>();

        // Event registry — initialized with configured events path
        app.insert_resource(events::EventRegistry::with_base_path(
            config.events_path.clone(),
        ));

        // Preload/validation bookkeeping (cleared by hot-reload on config changes)
        app.init_resource::<events::systems::EventBookkeeping>();

        // Music state machine (always present, independent of audio hardware)
        app.init_resource::<music::MusicStateMachine>();
        app.init_resource::<music::MusicDiagnostics>();

        // Music cue registry (developer-registered event triggers)
        app.init_resource::<music::MusicCueRegistry>();

        // Snapshot registry (directory-scanned at startup)
        app.init_resource::<snapshots::SnapshotRegistry>();

        // Arrangement registry (directory-scanned at startup unless Manual load_mode)
        app.init_resource::<music::ArrangementRegistry>();

        // Read-only query resource for game systems
        app.init_resource::<AudioQuery>();

        // Register reflected types for inspector tools
        app.register_type::<SoundInstanceId>();
        app.register_type::<AudioListener>();
        app.register_type::<SpatialSound>();
        app.register_type::<AudioQuery>();
        app.register_type::<music::MusicDiagnostics>();

        // Asset types
        app.init_asset::<mixer::MixerConfig>()
            .init_asset::<events::SoundEvent>()
            .init_asset::<music::Arrangement>()
            .init_asset::<music::MusicTransitions>()
            .init_asset::<snapshots::SnapshotDef>()
            .init_asset::<crate::audio_bytes::AudioBytes>();

        // Asset loaders
        app.init_asset_loader::<mixer::MixerLoader>()
            .init_asset_loader::<events::EventLoader>()
            .init_asset_loader::<music::ArrangementLoader>()
            .init_asset_loader::<music::TransitionsLoader>()
            .init_asset_loader::<snapshots::SnapshotLoader>()
            .init_asset_loader::<crate::audio_bytes::AudioBytesLoader>();

        // Startup
        app.add_systems(Startup, (
            mixer::systems::load_mixer_config,
            music::systems::load_music_transitions,
            music::systems::auto_discover_arrangements,
            snapshots::systems::load_snapshot_configs,
            events::systems::auto_discover_events,
        ));

        // PreUpdate — music clock + events (runs before game systems)
        app.add_systems(PreUpdate, music::systems::tick_music_clock);

        // PostUpdate — audio engine operations (runs after game systems)
        app.add_systems(
            PostUpdate,
            (
                crate::hot_reload::hot_reload_configs,
                crate::hot_reload::hot_reload_mixer,
                mixer::systems::build_mixer_from_config,
                events::systems::auto_preload_event_audio,
                music::systems::auto_preload_arrangement_stems,
                events::systems::validate_loaded_events,
                spatial::sync_listener_position,
                crate::drain::drain_commands,
                music::systems::process_music_commands,
                snapshots::systems::apply_snapshots,
                spatial::sync_spatial_positions,
                music::systems::sync_audio_playback,
                events::systems::cleanup_stopped_sounds,
                spatial::cleanup_spatial_components,
            )
                .chain(),
        );
    }
}

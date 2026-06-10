use bevy::prelude::*;
use kira::sound::PlaybackState;
use crate::audio_bytes::AudioBytes;
use crate::engine::AudioEngine;
use crate::events::config::SoundEvent;
use crate::events::registry::EventRegistry;
use crate::music::state_machine::MusicStateMachine;
use crate::plugin::{AssetLoadMode, AudioConfig};
use crate::query::AudioQuery;

/// Tracks which events have had their audio queued for decoding and which
/// have been validated against the mixer. A `Resource` (rather than system
/// `Local`s) so the hot-reload system can clear entries when an event's
/// config changes on disk, causing re-preload and re-validation.
#[derive(Resource, Default)]
pub struct EventBookkeeping {
    pub(crate) audio_queued: std::collections::HashSet<String>,
    pub(crate) validated: std::collections::HashSet<String>,
}

/// Removes finished sound instances from tracking so instance counts stay accurate
/// and the instance maps don't grow unbounded.
///
/// Polls each active Kira StaticSoundHandle's playback state. When a sound
/// reports `Stopped` (finished naturally or was stopped with a fade), we remove
/// it from `engine.instances`, `engine.instances_by_event`, and decrement the
/// event's `active_count` in `event_state`.
///
/// Also syncs the public `AudioQuery` resource so game systems can query
/// active event counts without accessing the NonSend engine.
pub(crate) fn cleanup_stopped_sounds(
    engine: Option<NonSendMut<AudioEngine>>,
    music_state: Res<MusicStateMachine>,
    mut event_registry: ResMut<EventRegistry>,
    audio_assets: Res<Assets<AudioBytes>>,
    event_assets: Res<Assets<SoundEvent>>,
    mut audio_query: ResMut<AudioQuery>,
) {
    // Sync music state into the public query first — MusicStateMachine runs
    // even in headless mode (no AudioEngine), and the README promises the
    // beat clock keeps working there.
    audio_query.current_mode = music_state.current_mode.clone();
    audio_query.current_segment = music_state.current_segment.clone();
    audio_query.music_playing = music_state.playing;
    audio_query.music_paused = music_state.paused;
    audio_query.beat_clock = music_state.beat_clock;
    audio_query.bpm = music_state.bpm;

    let Some(mut engine) = engine else { return };

    let count = engine.instances.cleanup_stopped();
    if count > 0 {
        trace!("Cleaned up {} stopped sound instances", count);
    }

    // Also clean up stopped music stems from the crossfade list
    let stopped_stems: Vec<String> = engine
        .stems.crossfading
        .iter()
        .filter(|(_, h)| h.state() == PlaybackState::Stopped)
        .map(|(name, _)| name.clone())
        .collect();
    for name in stopped_stems {
        engine.stems.crossfading.remove(&name);
    }

    // Clean up decaying stems (from chained crossfades)
    engine.stems.decaying.retain(|s| s.handle.state() != PlaybackState::Stopped);

    // Evaluate duck rules after cleanup (active counts are now accurate)
    // Build active bus set for ducking evaluation
    let mut active_buses = std::collections::HashSet::new();
    for (event_name, state) in &engine.instances.event_state {
        if state.active_count > 0 {
            if let Some(bus) = engine.mixer.event_bus_map.get(event_name) {
                active_buses.insert(bus.clone());
            }
        }
    }
    let stems_playing = !engine.stems.active.is_empty();
    engine.mixer.evaluate_ducks(&active_buses, stems_playing);

    // Sync public AudioQuery resource from engine state
    audio_query.event_counts.clear();
    for (event_name, state) in &engine.instances.event_state {
        if state.active_count > 0 {
            audio_query.event_counts.insert(event_name.clone(), state.active_count);
        }
    }
    audio_query.live_instances.clear();
    audio_query.live_instances.extend(engine.instances.sounds.keys().copied());

    // Sync bus volumes: base (user-set or default) plus any snapshot offset.
    // Transient duck reductions are intentionally excluded — settings UIs
    // should show the volume the bus returns to, not a momentary dip.
    audio_query.bus_volumes.clear();
    for bus_name in engine.mixer.default_volumes.keys() {
        audio_query
            .bus_volumes
            .insert(bus_name.clone(), engine.mixer.effective_volume(bus_name));
    }

    // Decode any preloaded audio bytes that have arrived (stems + events)
    engine.stems.process_pending_decodes(&audio_assets);
    event_registry.process_pending_preloads(&audio_assets);

    // Sync preload progress
    let (stem_dec, stem_total) = engine.stems.preload_progress();
    audio_query.stems_decoded = stem_dec;
    audio_query.stems_total = stem_total;
    // Use the locking variant so the "total" is monotonic once all event
    // configs have loaded — keeps loading bars from going backwards.
    let (event_dec, event_total) = event_registry.audio_load_progress(&event_assets);
    audio_query.events_decoded = event_dec;
    audio_query.events_total = event_total;
}

/// Scan `events_path` at startup and register every discovered event.
///
/// Skipped under [`AssetLoadMode::Manual`]. Mirrors the snapshot scanner:
/// walks the directory through Bevy's configured `AssetSource`, so custom
/// `AssetPlugin::file_path` values are respected.
///
/// Both layouts are picked up:
/// - File-based: `{events_path}/sfx/footstep.event.ron` → name `"sfx/footstep"`
/// - Directory-based: `{events_path}/sfx/footstep/event.ron` → name `"sfx/footstep"`
///
/// Events the game already registered (via `preload_events` etc.) are left
/// alone — manual registration always wins.
pub(crate) fn auto_discover_events(
    mut registry: ResMut<EventRegistry>,
    asset_server: Res<AssetServer>,
    config: Res<AudioConfig>,
) {
    if config.load_mode == AssetLoadMode::Manual {
        return;
    }

    let base = config.events_path.trim_end_matches('/').to_string();
    let base_prefix = format!("{}/", base);

    // File-based events: paths ending in `.event.ron` (but not `event.ron` alone).
    let file_based = crate::audio_bytes::scan_asset_dir(&asset_server, &base, ".event.ron");
    // Directory-based events: paths ending in `/event.ron`.
    let dir_based = crate::audio_bytes::scan_asset_dir(&asset_server, &base, "/event.ron");

    let mut discovered = 0;
    for path in &file_based {
        let path_str = path.to_string_lossy().replace('\\', "/");
        let rel = path_str.strip_prefix(&base_prefix).unwrap_or(&path_str);
        let name = rel.trim_end_matches(".event.ron").to_string();
        if name.is_empty() || registry.is_registered(&name) {
            continue;
        }
        let handle = asset_server.load(path_str);
        registry.register(&name, handle);
        discovered += 1;
    }
    for path in &dir_based {
        let path_str = path.to_string_lossy().replace('\\', "/");
        let rel = path_str.strip_prefix(&base_prefix).unwrap_or(&path_str);
        // Strip trailing `/event.ron` to get the directory-based event name.
        let name = rel.trim_end_matches("/event.ron").to_string();
        if name.is_empty() || registry.is_registered(&name) {
            continue;
        }
        let handle = asset_server.load(path_str);
        registry.register_dir(&name, handle);
        discovered += 1;
    }

    if discovered > 0 {
        info!(
            "Auto-discovered {} event(s) under '{}'",
            discovered, base,
        );
    } else {
        trace!(
            "No events discovered under '{}' (directory missing or empty).",
            base,
        );
    }
}

/// Once an event's RON config finishes loading, queue its referenced audio
/// files for decoding so `play_event` never blocks on disk I/O.
///
/// Runs every frame in PostUpdate. Skipped under
/// [`AssetLoadMode::Manual`] and [`AssetLoadMode::EagerConfigs`] — only
/// [`AssetLoadMode::EagerAll`] pre-decodes audio bytes.
///
/// Tracks which events have already had their audio queued in
/// [`EventBookkeeping`], so each event is processed exactly once even though
/// the system runs continuously. Hot-reload clears entries to re-queue.
pub(crate) fn auto_preload_event_audio(
    mut registry: ResMut<EventRegistry>,
    event_assets: Res<Assets<SoundEvent>>,
    asset_server: Res<AssetServer>,
    config: Res<AudioConfig>,
    mut bookkeeping: ResMut<EventBookkeeping>,
) {
    if config.load_mode != AssetLoadMode::EagerAll {
        return;
    }

    // Snapshot the currently-loaded event names that haven't been queued yet.
    // Done in two passes to avoid borrowing `registry` mutably while iterating.
    let pending: Vec<String> = registry
        .loaded_events()
        .filter_map(|(name, handle)| {
            if bookkeeping.audio_queued.contains(name) {
                return None;
            }
            event_assets.get(handle).map(|_| name.to_string())
        })
        .collect();

    for name in pending {
        registry.preload_event_audio(&name, &event_assets, &asset_server);
        bookkeeping.audio_queued.insert(name);
    }
}

/// Validates loaded SoundEvent assets against the mixer configuration.
/// Runs in PostUpdate after the mixer is built. Warns about:
/// - Events referencing buses that don't exist in the mixer
/// - Sound files that can't be found on disk
///
/// Only runs validation once per event asset (tracked in [`EventBookkeeping`];
/// hot-reload clears entries so modified events are re-validated).
pub(crate) fn validate_loaded_events(
    engine: Option<NonSendMut<AudioEngine>>,
    registry: Res<EventRegistry>,
    event_assets: Res<Assets<SoundEvent>>,
    asset_server: Res<AssetServer>,
    mut bookkeeping: ResMut<EventBookkeeping>,
) {
    let Some(engine) = engine else { return };

    // Only validate if the mixer is built (buses exist)
    if engine.mixer.buses.is_empty() {
        return;
    }

    for (event_name, handle) in registry.loaded_events() {
        if bookkeeping.validated.contains(event_name) {
            continue;
        }

        let Some(event_def) = event_assets.get(handle) else {
            continue; // Not loaded yet
        };

        bookkeeping.validated.insert(event_name.to_string());

        // Check bus exists
        if !engine.mixer.buses.contains_key(&event_def.bus) {
            warn!(
                "Event '{}' references bus '{}' which doesn't exist in the mixer. \
                 Available buses: {:?}. Sound will route to MainTrack at runtime.",
                event_name,
                event_def.bus,
                engine.mixer.buses.keys().collect::<Vec<_>>(),
            );
        }

        // Check sound files exist. On wasm we can't probe the filesystem,
        // so `asset_file_exists` returns false there — skip the check entirely.
        #[cfg(not(target_arch = "wasm32"))]
        {
            for (i, sound_ref) in event_def.playlist.sounds.iter().enumerate() {
                let asset_path = registry.resolve_event_file(&sound_ref.file, event_name);
                if !crate::audio_bytes::asset_file_exists(&asset_server, &asset_path) {
                    warn!(
                        "Event '{}' playlist[{}] references '{}' (resolved to '{}') which doesn't exist.",
                        event_name, i, sound_ref.file, asset_path,
                    );
                }
            }
            for (i, layer_def) in event_def.layers.iter().enumerate() {
                let asset_path = registry.resolve_event_file(&layer_def.file, event_name);
                if !crate::audio_bytes::asset_file_exists(&asset_server, &asset_path) {
                    warn!(
                        "Event '{}' layer[{}] references '{}' (resolved to '{}') which doesn't exist.",
                        event_name, i, layer_def.file, asset_path,
                    );
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        { let _ = &asset_server; }
    }
}

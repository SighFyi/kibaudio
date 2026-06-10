use bevy::prelude::*;
use kira::sound::static_sound::StaticSoundData;
use std::collections::HashMap;
use std::io::Cursor;

use super::config::SoundEvent;
use crate::audio_bytes::AudioBytes;

/// Maps event names (like "footstep") to loaded SoundEvent asset handles
/// and caches decoded audio data to avoid synchronous file I/O during playback.
///
/// # Convention-based lazy loading
/// First call to `get_or_load` triggers `asset_server.load("audio/events/{name}.event.ron")`.
///
/// # Audio data caching
/// `preload_audio_data` loads audio bytes through Bevy's AssetServer and decodes
/// them into Kira's StaticSoundData. This ensures `play_event` never causes
/// a frame hitch from synchronous file I/O.
///
/// # Loading screen integration
/// ```ignore
/// fn check_load_progress(registry: Res<EventRegistry>) {
///     let (loaded, total) = registry.load_progress();
///     progress_bar.set(loaded as f32 / total as f32);
///     if registry.all_audio_loaded() { next_state.set(GameState::Playing); }
/// }
/// ```
#[derive(Resource)]
pub struct EventRegistry {
    /// Event name → RON config asset handle
    handles: HashMap<String, Handle<SoundEvent>>,

    /// Events that use the directory-based pattern (folder/event.ron).
    /// Bare filenames in these events resolve relative to the folder.
    dir_events: std::collections::HashSet<String>,

    /// Audio asset path → Bevy handle for loading bytes
    audio_handles: HashMap<String, Handle<AudioBytes>>,

    /// Audio asset path → decoded audio data (ready to play instantly)
    audio_cache: HashMap<String, StaticSoundData>,

    /// Cached total count of unique audio files across all loaded events.
    /// Set once when all configs finish loading, then monotonically stable.
    /// Prevents progress bars from going backwards as new configs load.
    audio_total_cache: Option<usize>,

    /// Base path under `assets/` where event RON files live.
    /// Defaults to "audio/events".
    pub base_path: String,
}

impl EventRegistry {
    pub fn new() -> Self {
        Self::with_base_path("audio/events".to_string())
    }

    /// Create with a custom base path for event RON files.
    pub fn with_base_path(base_path: String) -> Self {
        Self {
            handles: HashMap::new(),
            dir_events: std::collections::HashSet::new(),
            audio_handles: HashMap::new(),
            audio_cache: HashMap::new(),
            audio_total_cache: None,
            base_path,
        }
    }

    // ─── Event Config Loading ───

    /// Get a cached handle or lazy-load from the convention path.
    ///
    /// Supports two layouts:
    /// - **File-based**: `{base_path}/{name}.event.ron`
    /// - **Directory-based**: `{base_path}/{name}/event.ron`
    ///
    /// The directory-based pattern is checked first. Bare filenames in the
    /// event's RON config resolve relative to whichever directory the
    /// `event.ron` file lives in.
    ///
    /// Accepts `&str` or any type implementing `AsRef<str>` (e.g. codegen'd enums).
    pub fn get_or_load(
        &mut self,
        name: impl AsRef<str>,
        asset_server: &AssetServer,
    ) -> Handle<SoundEvent> {
        let name = name.as_ref();
        if let Some(handle) = self.handles.get(name) {
            return handle.clone();
        }
        // Check directory-based pattern first: {name}/event.ron
        let dir_path = format!("{}/{}/event.ron", self.base_path, name);
        let handle = if crate::audio_bytes::asset_file_exists(asset_server, &dir_path) {
            self.dir_events.insert(name.to_string());
            asset_server.load(dir_path)
        } else {
            // Fall back to file-based: {name}.event.ron
            let file_path = format!("{}/{}.event.ron", self.base_path, name);
            asset_server.load(file_path)
        };
        self.handles.insert(name.to_string(), handle.clone());
        handle
    }

    /// Preload an event's RON config so it's ready for instant playback.
    /// Call this in a Startup system for critical sounds.
    pub fn preload(&mut self, name: impl AsRef<str>, asset_server: &AssetServer) {
        self.get_or_load(name, asset_server);
    }

    /// Preload multiple events at once. Convenience for loading screens.
    pub fn preload_events(&mut self, names: &[impl AsRef<str>], asset_server: &AssetServer) {
        for name in names {
            self.get_or_load(name.as_ref(), asset_server);
        }
    }

    /// Register an event with a pre-existing handle (for non-convention paths).
    pub fn register(&mut self, name: impl AsRef<str>, handle: Handle<SoundEvent>) {
        self.handles.insert(name.as_ref().to_string(), handle);
    }

    /// Register an event with a pre-existing handle, marking it as
    /// directory-based (so bare filenames in the RON resolve relative to
    /// `{base_path}/{name}/`). Used by the auto-discovery scanner.
    pub fn register_dir(&mut self, name: impl AsRef<str>, handle: Handle<SoundEvent>) {
        let name = name.as_ref().to_string();
        self.dir_events.insert(name.clone());
        self.handles.insert(name, handle);
    }

    /// True if an event with this name has already been registered. The
    /// auto-discovery scanner calls this to avoid clobbering events the user
    /// registered manually before plugin Startup ran.
    pub fn is_registered(&self, name: impl AsRef<str>) -> bool {
        self.handles.contains_key(name.as_ref())
    }

    /// Check if an event's RON config has been loaded.
    pub fn is_loaded(&self, name: impl AsRef<str>, assets: &Assets<SoundEvent>) -> bool {
        self.handles
            .get(name.as_ref())
            .map(|h| assets.get(h).is_some())
            .unwrap_or(false)
    }

    /// Iterate over all registered event names and their asset handles.
    /// Used by validation systems to check all loaded events.
    pub fn loaded_events(&self) -> impl Iterator<Item = (&str, &Handle<SoundEvent>)> {
        self.handles.iter().map(|(name, handle)| (name.as_str(), handle))
    }

    /// Look up an event's name by its asset id. Used by hot-reload to map
    /// `AssetEvent::Modified` back to the event it belongs to.
    pub fn name_for_id(&self, id: bevy::asset::AssetId<SoundEvent>) -> Option<&str> {
        self.handles
            .iter()
            .find(|(_, handle)| handle.id() == id)
            .map(|(name, _)| name.as_str())
    }

    /// Drop the decoded cache entry whose `AudioBytes` asset has the given id,
    /// returning its path. The Bevy handle is kept — the next decode pass
    /// re-decodes from the (reloaded) bytes. Used by hot-reload.
    pub fn invalidate_audio_for_id(
        &mut self,
        id: bevy::asset::AssetId<AudioBytes>,
    ) -> Option<String> {
        let path = self
            .audio_handles
            .iter()
            .find(|(_, handle)| handle.id() == id)
            .map(|(path, _)| path.clone())?;
        self.audio_cache.remove(&path)?;
        Some(path)
    }

    // ─── Audio Data Caching ───

    /// Preload the actual audio file data into memory via Bevy's AssetServer.
    /// This avoids synchronous disk I/O when `play_event` fires.
    ///
    /// Call this after the event RON configs are loaded, typically
    /// during a loading screen phase. The path should be a Bevy asset path
    /// (e.g. `"audio/events/sfx/footstep/footstep_01.ogg"`).
    pub fn preload_audio_data(&mut self, asset_path: &str, asset_server: &AssetServer) {
        if self.audio_cache.contains_key(asset_path) || self.audio_handles.contains_key(asset_path) {
            return; // Already cached or loading
        }
        let handle = asset_server.load::<AudioBytes>(asset_path.to_string());
        self.audio_handles.insert(asset_path.to_string(), handle);
    }

    /// Preload audio data for all sounds referenced by a loaded event config.
    /// Call after the event's RON config is loaded.
    pub fn preload_event_audio(
        &mut self,
        name: impl AsRef<str>,
        assets: &Assets<SoundEvent>,
        asset_server: &AssetServer,
    ) {
        let Some(handle) = self.handles.get(name.as_ref()) else { return };
        let Some(event) = assets.get(handle) else { return };

        let name_ref = name.as_ref();

        // Preload all playlist sounds
        for sound_ref in &event.playlist.sounds {
            let path = self.resolve_event_file(&sound_ref.file, name_ref);
            self.preload_audio_data(&path, asset_server);
        }
        // Preload all layer sounds
        for layer in &event.layers {
            let path = self.resolve_event_file(&layer.file, name_ref);
            self.preload_audio_data(&path, asset_server);
        }
    }

    /// Resolve an audio file path relative to the event's location.
    ///
    /// If the path contains a `/`, it's treated as a full asset-relative path
    /// (e.g. `"audio/sfx/footstep_01.ogg"`).
    ///
    /// If the path is a bare filename (no `/`), it's resolved relative to the
    /// directory containing the `event.ron` file:
    ///
    /// - **Directory-based** (`events/sfx/footstep/event.ron`):
    ///   `"footstep_01.ogg"` → `audio/events/sfx/footstep/footstep_01.ogg`
    /// - **File-based** (`events/sfx/footstep.event.ron`):
    ///   `"footstep_01.ogg"` → `audio/events/sfx/footstep_01.ogg`
    pub fn resolve_event_file(&self, file: &str, event_name: &str) -> String {
        if file.contains('/') || file.contains('\\') {
            // Full asset path — use as-is
            file.to_string()
        } else if self.dir_events.contains(event_name) {
            // Directory-based event: event.ron is inside {name}/ folder
            // Files live in the same folder: {base_path}/{name}/{file}
            format!("{}/{}/{}", self.base_path, event_name, file)
        } else {
            // File-based event: event.ron is at {base_path}/{parent_dir}/{stem}.event.ron
            // Files live next to it in {parent_dir}/
            let parent_dir = if let Some(slash_pos) = event_name.rfind('/') {
                &event_name[..slash_pos]
            } else {
                ""
            };
            if parent_dir.is_empty() {
                format!("{}/{}", self.base_path, file)
            } else {
                format!("{}/{}/{}", self.base_path, parent_dir, file)
            }
        }
    }

    /// Process pending audio byte loads. Call this from a system
    /// (e.g. in Update during loading screen) to decode loaded bytes into
    /// Kira's StaticSoundData. Returns the number of files decoded this call.
    pub fn process_pending_preloads(&mut self, audio_assets: &Assets<AudioBytes>) -> usize {
        let mut decoded = 0;
        let paths: Vec<String> = self.audio_handles.keys().cloned().collect();
        for path in paths {
            if self.audio_cache.contains_key(&path) {
                continue;
            }
            let Some(handle) = self.audio_handles.get(&path) else { continue };
            let Some(audio_bytes) = audio_assets.get(handle) else { continue };

            match StaticSoundData::from_cursor(Cursor::new(audio_bytes.bytes.clone())) {
                Ok(data) => {
                    self.audio_cache.insert(path, data);
                    decoded += 1;
                }
                Err(e) => {
                    warn!("Failed to decode audio '{}': {:?}", path, e);
                }
            }
        }
        decoded
    }

    /// Get cached audio data for an asset path. If bytes are loaded but not
    /// decoded, decodes them now. If not yet loading, kicks off a load.
    /// Returns None if the bytes aren't ready yet.
    pub fn get_audio_data(
        &mut self,
        asset_path: &str,
        audio_assets: &Assets<AudioBytes>,
        asset_server: &AssetServer,
    ) -> Option<StaticSoundData> {
        // 1. Check decoded cache
        if let Some(data) = self.audio_cache.get(asset_path) {
            return Some(data.clone());
        }

        // 2. Check if AudioBytes handle exists and is loaded
        if let Some(handle) = self.audio_handles.get(asset_path) {
            if let Some(audio_bytes) = audio_assets.get(handle) {
                match StaticSoundData::from_cursor(Cursor::new(audio_bytes.bytes.clone())) {
                    Ok(data) => {
                        self.audio_cache.insert(asset_path.to_string(), data.clone());
                        return Some(data);
                    }
                    Err(e) => {
                        warn!("Failed to decode audio '{}': {:?}", asset_path, e);
                        return None;
                    }
                }
            }
            // Handle exists but bytes not loaded yet
            return None;
        }

        // 3. Start loading (fallback — prefer preloading during loading screen)
        let handle = asset_server.load::<AudioBytes>(asset_path.to_string());
        self.audio_handles.insert(asset_path.to_string(), handle);
        None
    }

    // ─── Load Progress ───

    /// Returns (loaded_count, total_count) for all registered events.
    /// Use to drive loading screen progress bars.
    pub fn config_load_progress(&self, assets: &Assets<SoundEvent>) -> (usize, usize) {
        let total = self.handles.len();
        let loaded = self.handles.values().filter(|h| assets.get(*h).is_some()).count();
        (loaded, total)
    }

    /// Returns the number of cached audio files vs total unique audio files
    /// across all loaded events. Use for loading screen progress.
    ///
    /// The total count is cached once all event configs are loaded, so it
    /// never decreases — progress bars move monotonically forward.
    pub fn audio_load_progress(&mut self, assets: &Assets<SoundEvent>) -> (usize, usize) {
        let mut all_files = std::collections::HashSet::new();
        let mut all_configs_loaded = true;
        for (name, handle) in &self.handles {
            if let Some(event) = assets.get(handle) {
                for sound_ref in &event.playlist.sounds {
                    let path = self.resolve_event_file(&sound_ref.file, name);
                    all_files.insert(path);
                }
                for layer in &event.layers {
                    let path = self.resolve_event_file(&layer.file, name);
                    all_files.insert(path);
                }
            } else {
                all_configs_loaded = false;
            }
        }

        // Lock in the total once all configs are loaded to prevent backwards progress
        let total = if all_configs_loaded && !self.handles.is_empty() {
            let count = all_files.len();
            self.audio_total_cache = Some(count);
            count
        } else {
            // Use cached total if available, otherwise use current (may grow)
            self.audio_total_cache.unwrap_or(all_files.len())
        };

        let loaded = all_files.iter().filter(|f| self.audio_cache.contains_key(*f)).count();
        (loaded, total)
    }

    /// Check if all registered event configs AND their audio files are loaded.
    pub fn all_loaded(&mut self, assets: &Assets<SoundEvent>) -> bool {
        let (cfg_loaded, cfg_total) = self.config_load_progress(assets);
        let (audio_loaded, audio_total) = self.audio_load_progress(assets);
        cfg_loaded == cfg_total && audio_loaded == audio_total
    }

    /// Clear all cached decoded audio data and Bevy asset handles.
    ///
    /// Safe to call while sounds are playing — Kira holds its own `Arc`
    /// reference to the decoded frames. Events will re-load from disk
    /// on next play.
    pub fn clear_audio_cache(&mut self) {
        let count = self.audio_cache.len();
        self.audio_cache.clear();
        self.audio_handles.clear();
        self.audio_total_cache = None;
        if count > 0 {
            bevy::log::info!("Cleared {} cached event audio entries", count);
        }
    }

    /// Number of decoded audio entries in cache.
    pub fn audio_cache_len(&self) -> usize {
        self.audio_cache.len()
    }

    /// Number of audio asset paths being tracked (loading or loaded).
    pub fn audio_handles_len(&self) -> usize {
        self.audio_handles.len()
    }

    /// Remove cached audio for specific events by name.
    ///
    /// Resolves each event's playlist sounds and layers to asset paths,
    /// then removes those from the decoded cache and Bevy handles.
    pub fn unload_events(&mut self, event_names: &[String], assets: &Assets<SoundEvent>) {
        let mut removed = 0;
        for name in event_names {
            let Some(handle) = self.handles.get(name) else { continue };
            let Some(event) = assets.get(handle) else { continue };

            for sound_ref in &event.playlist.sounds {
                let path = self.resolve_event_file(&sound_ref.file, name);
                if self.audio_cache.remove(&path).is_some() {
                    removed += 1;
                }
                self.audio_handles.remove(&path);
            }
            for layer in &event.layers {
                let path = self.resolve_event_file(&layer.file, name);
                if self.audio_cache.remove(&path).is_some() {
                    removed += 1;
                }
                self.audio_handles.remove(&path);
            }
        }
        if removed > 0 {
            self.audio_total_cache = None;
            bevy::log::info!("Unloaded {} event audio cache entries", removed);
        }
    }
}

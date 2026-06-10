use bevy::prelude::*;
use kira::{AudioManager, AudioManagerSettings, DefaultBackend};
use kira::listener::ListenerHandle;
use kira::sound::static_sound::{StaticSoundData, StaticSoundHandle};
use kira::sound::PlaybackState;
use kira::track::{TrackHandle, SendTrackHandle, SpatialTrackHandle};
use std::collections::HashMap;
use std::io::Cursor;

use crate::audio_bytes::AudioBytes;

use crate::director::SoundInstanceId;
use crate::effects::config::EffectDef;
use crate::effects::registry::EffectHandle;
use crate::mixer::config::DuckDef;

// ─── Audio Constants ───

/// Decibel value treated as silence. Below this threshold, sounds are
/// effectively inaudible and can be stopped without audible artifacts.
pub(crate) const SILENCE_DB: f32 = -80.0;

/// Quick fade used when stealing instances to avoid clicks (seconds).
pub(crate) const STEAL_FADE_SECS: f64 = 0.01;

/// Fade used when updating layer parameters in real-time (seconds).
pub(crate) const PARAM_UPDATE_FADE_SECS: f64 = 0.05;

/// Fade used for intensity-based stem layer volume changes (seconds).
pub(crate) const STEM_LAYER_FADE_SECS: f64 = 0.1;

/// Maximum number of decaying stems allowed from chained crossfades.
/// Beyond this limit, the oldest decaying stems are force-stopped.
pub(crate) const MAX_DECAYING_STEMS: usize = 16;

/// Maximum consecutive frames a deferred mode transition can retry
/// before being abandoned with an error.
pub(crate) const MAX_DEFERRED_TRANSITION_FRAMES: u32 = 300; // ~5 seconds at 60fps

// ─── Core Engine ───

/// Core audio engine. NonSend because AudioManager holds a !Send cpal::Stream.
/// Only touched by PostUpdate systems on the main thread.
///
/// Fields are grouped into logical sub-structs:
/// - `mixer` — bus hierarchy, effects, volumes, ducking
/// - `instances` — per-sound-instance lifecycle tracking
/// - `stems` — music stem playback handles and cache
/// - `snapshots` — active/pending snapshot state
pub(crate) struct AudioEngine {
    /// Kira audio manager — the root of all audio operations.
    pub manager: AudioManager<DefaultBackend>,

    /// Bus hierarchy, effects, volumes, and ducking state.
    pub mixer: MixerState,

    /// Active sound instance lifecycle tracking.
    pub instances: InstanceTracker,

    /// Music stem playback handles and audio cache.
    pub stems: StemPlayback,

    /// Active and pending mix snapshots.
    pub snapshots: SnapshotState,

    /// Global named parameters set by game code via AudioDirector.
    /// Shared namespace read by both SFX layers and music flow rules.
    pub parameters: HashMap<String, f64>,

    /// Pending music mode transition (set by drain, consumed by music system).
    pub pending_music_mode: Option<String>,

    /// The Kira clock driving the music transport for the current segment
    /// generation. Created by `sync_audio_playback` when a segment starts,
    /// dropped (which removes it and cancels its waiting sounds) on
    /// transition or stop. `None` while no music plays or if clock creation
    /// failed — the beat clock then falls back to wall-time extrapolation.
    pub music_clock: Option<crate::music::clock::MusicClock>,

    /// Seconds until the music clock should be paused, mirroring an
    /// in-progress music-bus pause fade. The stems keep playing (and
    /// advancing) through the fade; pausing the clock at the same moment the
    /// stems freeze keeps clock time and audio content aligned. Counted down
    /// by `sync_audio_playback`.
    pub music_clock_pause_delay: Option<f64>,
}

impl AudioEngine {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let manager = AudioManager::<DefaultBackend>::new(AudioManagerSettings::default())?;
        Ok(Self {
            manager,
            mixer: MixerState::default(),
            instances: InstanceTracker::default(),
            stems: StemPlayback::default(),
            snapshots: SnapshotState::default(),
            parameters: HashMap::new(),
            pending_music_mode: None,
            music_clock: None,
            music_clock_pause_delay: None,
        })
    }

    /// Freeze the music clock in step with a music pause fade. The stems keep
    /// advancing through the fade, so the clock pause is deferred by the same
    /// amount (counted down by `sync_audio_playback`) — clock time and audio
    /// content freeze at the same moment.
    pub fn schedule_music_clock_pause(&mut self, fade_secs: f64) {
        if self.music_clock.is_none() {
            return;
        }
        if fade_secs <= 0.0 {
            if let Some(clock) = self.music_clock.as_mut() {
                clock.handle.pause();
            }
            self.music_clock_pause_delay = None;
        } else {
            self.music_clock_pause_delay = Some(fade_secs);
        }
    }

    /// Resume the music clock (and cancel any in-flight deferred pause).
    /// Starting an already-ticking clock is a no-op, so this is safe to call
    /// even when the pause fade hadn't completed yet.
    pub fn resume_music_clock(&mut self) {
        self.music_clock_pause_delay = None;
        if let Some(clock) = self.music_clock.as_mut() {
            clock.handle.start();
        }
    }
}

// ─── Mixer State ───

/// Runtime state of the mixer bus hierarchy built from mixer.ron.
/// Owns Kira TrackHandles, effect handles, volume defaults, and ducking rules.
#[derive(Default)]
pub(crate) struct MixerState {
    /// Kira sub-tracks keyed by bus name from mixer.ron.
    pub buses: HashMap<String, TrackHandle>,

    /// Send tracks for shared effects (reverb, delay aux buses).
    pub send_buses: HashMap<String, SendTrackHandle>,

    /// Per-effect runtime handles keyed by (bus_name, effect_name).
    pub effect_handles: HashMap<String, HashMap<String, Box<dyn EffectHandle>>>,

    /// Same as effect_handles but for send buses.
    pub send_effect_handles: HashMap<String, HashMap<String, Box<dyn EffectHandle>>>,

    /// Default bus volumes from mixer.ron. Immutable after the mixer is built —
    /// the baseline that snapshot offsets are computed against.
    pub default_volumes: HashMap<String, f64>,

    /// Runtime volumes set by the game via `set_bus_volume` (settings menus).
    /// Overrides the mixer.ron default as the bus's base volume and persists
    /// across duck cycles and snapshot activations.
    pub user_volumes: HashMap<String, f64>,

    /// Per-bus volume offset (dB) from the winning active snapshot, relative
    /// to the mixer.ron default. Composes with user volumes: a snapshot that
    /// sets music to -12 over a 0 dB default contributes a -12 dB offset on
    /// top of whatever base volume the user has chosen.
    pub snapshot_offsets: HashMap<String, f64>,

    /// Per-target sum of all currently-active duck amounts (dB). Multiple
    /// sources ducking the same target stack additively.
    pub duck_sums: HashMap<String, f64>,

    /// Default effect params from mixer.ron per (bus, effect_name).
    pub default_effect_params: HashMap<String, HashMap<String, HashMap<String, f64>>>,

    /// Duck rules from mixer.ron: source bus → list of duck rules.
    pub duck_rules: HashMap<String, Vec<DuckDef>>,

    /// Tracks which (source, target) duck rules are currently active.
    pub active_ducks: HashMap<(String, String), bool>,

    /// Maps event name → bus name for reverse lookup during duck evaluation.
    pub event_bus_map: HashMap<String, String>,

    /// The bus name used for music routing (synced from MusicStateMachine).
    pub music_bus_name: Option<String>,

    /// Snapshot of the mixer config the Kira track graph was built from.
    /// Used by hot-reload to tell live-applicable changes (volumes, float
    /// effect params, duck rules, send levels) from structural ones that
    /// require an app restart.
    pub built_shape: Option<BuiltMixerShape>,
}

/// The shape of one built bus, recorded at mixer build time.
pub(crate) struct BuiltBusShape {
    pub parent: Option<String>,
    pub effects: Vec<EffectDef>,
    pub sends: HashMap<String, f64>,
}

/// The full mixer shape recorded at build time, for hot-reload comparison.
pub(crate) struct BuiltMixerShape {
    pub buses: HashMap<String, BuiltBusShape>,
    pub sends: HashMap<String, Vec<EffectDef>>,
}

impl MixerState {
    /// Set an effect parameter on a bus or send bus.
    /// Returns true if the effect was found and the parameter was recognized.
    pub fn set_effect_param(
        &mut self,
        bus: &str,
        effect_name: &str,
        param: &str,
        value: f64,
        tween: kira::Tween,
    ) -> bool {
        if let Some(effects) = self.effect_handles.get_mut(bus) {
            if let Some(handle) = effects.get_mut(effect_name) {
                return handle.set_param(param, value, tween);
            }
        }
        if let Some(effects) = self.send_effect_handles.get_mut(bus) {
            if let Some(handle) = effects.get_mut(effect_name) {
                return handle.set_param(param, value, tween);
            }
        }
        false
    }

    /// Bypass or enable an effect on a bus or send bus.
    /// Returns true if the effect was found.
    pub fn set_effect_bypass(
        &mut self,
        bus: &str,
        effect_name: &str,
        bypassed: bool,
    ) -> bool {
        if let Some(effects) = self.effect_handles.get_mut(bus) {
            if let Some(handle) = effects.get_mut(effect_name) {
                handle.set_bypass(bypassed);
                return true;
            }
        }
        if let Some(effects) = self.send_effect_handles.get_mut(bus) {
            if let Some(handle) = effects.get_mut(effect_name) {
                handle.set_bypass(bypassed);
                return true;
            }
        }
        false
    }

    /// The bus's base volume (dB): the user-set value from `set_bus_volume`
    /// if any, falling back to the mixer.ron default.
    pub fn base_volume(&self, bus: &str) -> f64 {
        self.user_volumes
            .get(bus)
            .or_else(|| self.default_volumes.get(bus))
            .copied()
            .unwrap_or(0.0)
    }

    /// Base volume plus the winning snapshot offset (dB) — the volume the bus
    /// should sit at ignoring transient ducking. This is what duck release
    /// returns to and what `AudioQuery::bus_volume` reports.
    pub fn effective_volume(&self, bus: &str) -> f64 {
        self.base_volume(bus) + self.snapshot_offsets.get(bus).copied().unwrap_or(0.0)
    }

    /// Set the Kira track to `effective_volume + duck_sum` with the given tween.
    ///
    /// The single write path for bus volumes: user changes, snapshot
    /// activation/deactivation, and duck transitions all funnel through here
    /// so the layers always compose instead of overwriting each other.
    pub fn apply_bus_volume(&mut self, bus: &str, tween: kira::Tween) {
        let target = self.effective_volume(bus) + self.duck_sums.get(bus).copied().unwrap_or(0.0);
        if let Some(bus_handle) = self.buses.get_mut(bus) {
            bus_handle.set_volume(kira::Decibels(target as f32), tween);
        }
    }

    /// Evaluate duck rules: check which buses have active sounds and apply/release
    /// duck volume reductions on their targets.
    ///
    /// Duck amounts from multiple active sources targeting the same bus stack
    /// additively, and releasing one source only removes its own contribution.
    ///
    /// `active_event_buses` should contain bus names that currently have active sound instances.
    /// `stems_playing` indicates whether music stems are currently active.
    pub fn evaluate_ducks(
        &mut self,
        active_event_buses: &std::collections::HashSet<String>,
        stems_playing: bool,
    ) {
        let mut active_buses = active_event_buses.clone();
        if stems_playing {
            if let Some(ref bus_name) = self.music_bus_name {
                active_buses.insert(bus_name.clone());
            }
        }

        // Desired duck sum per target, plus the fade to use for any target
        // whose sum changed this frame. When several rules flip at once the
        // longest fade wins (smoothest result).
        let mut desired: HashMap<String, f64> = HashMap::new();
        let mut change_fades: HashMap<String, f64> = HashMap::new();

        for (source_bus, rules) in &self.duck_rules {
            let source_active = active_buses.contains(source_bus);
            for rule in rules {
                if source_active {
                    *desired.entry(rule.target.clone()).or_insert(0.0) += rule.amount;
                }
                let key = (source_bus.clone(), rule.target.clone());
                let was_active = self.active_ducks.get(&key).copied().unwrap_or(false);
                if was_active != source_active {
                    let fade = change_fades.entry(rule.target.clone()).or_insert(0.0);
                    *fade = fade.max(rule.fade);
                    self.active_ducks.insert(key, source_active);
                }
            }
        }

        let changed_targets: Vec<String> = change_fades.keys().cloned().collect();
        for target in changed_targets {
            let sum = desired.get(&target).copied().unwrap_or(0.0);
            if sum == 0.0 {
                self.duck_sums.remove(&target);
            } else {
                self.duck_sums.insert(target.clone(), sum);
            }
            let tween = kira::Tween {
                duration: std::time::Duration::from_secs_f64(change_fades[&target]),
                ..Default::default()
            };
            self.apply_bus_volume(&target, tween);
        }
    }
}

// ─── Instance Tracker ───

/// Tracks all active sound instances, their Kira handles, layers, and spatial state.
#[derive(Default)]
pub(crate) struct InstanceTracker {
    /// Active sound instances keyed by SoundInstanceId.
    pub sounds: HashMap<SoundInstanceId, SoundInstance>,

    /// Reverse lookup: event name → list of active instance IDs.
    pub by_event: HashMap<String, Vec<SoundInstanceId>>,

    /// Per-event tracking for instancing (cooldown, instance counts, last variant).
    pub event_state: HashMap<String, EventPlayState>,

    /// Layer sound handles associated with a parent instance.
    pub layers: HashMap<SoundInstanceId, Vec<LayerInstance>>,

    /// Kira listener, created lazily when an AudioListener entity is first seen.
    pub listener: Option<ListenerHandle>,

    /// Per-instance spatial track handles. Dropping removes the Kira spatial track.
    pub spatial: HashMap<SoundInstanceId, SpatialTrackHandle>,
}

impl InstanceTracker {
    /// Stop a sound instance with a fade tween, then remove all associated state
    /// (by_event, event_state, layers, spatial, chain children).
    ///
    /// This is the single correct path for explicitly stopping instances.
    /// Used by steal, StopEvent, StopInstance, and StopAll.
    pub fn stop_and_remove(&mut self, id: SoundInstanceId, tween: kira::Tween) {
        if let Some(mut instance) = self.sounds.remove(&id) {
            instance.handle.stop(tween);
            if let Some(ids) = self.by_event.get_mut(&instance.event_name) {
                ids.retain(|i| *i != id);
                if ids.is_empty() {
                    self.by_event.remove(&instance.event_name);
                } else if ids.capacity() > 16 && ids.len() < ids.capacity() / 4 {
                    ids.shrink_to(ids.len() * 2);
                }
            }
            if let Some(state) = self.event_state.get_mut(&instance.event_name) {
                state.active_count = state.active_count.saturating_sub(1);
            }
        }
        // Stop layer sounds
        if let Some(layers) = self.layers.remove(&id) {
            for mut layer in layers {
                layer.handle.stop(tween);
            }
        }
        // Drop spatial track handle
        self.spatial.remove(&id);
    }

    /// Remove a finished instance (already stopped by Kira) and clean up tracking.
    /// Called by cleanup_stopped for sounds that finished naturally.
    pub fn remove_finished(&mut self, id: SoundInstanceId) {
        if let Some(instance) = self.sounds.remove(&id) {
            if let Some(ids) = self.by_event.get_mut(&instance.event_name) {
                ids.retain(|i| *i != id);
                if ids.is_empty() {
                    self.by_event.remove(&instance.event_name);
                } else if ids.capacity() > 16 && ids.len() < ids.capacity() / 4 {
                    ids.shrink_to(ids.len() * 2);
                }
            }
            if let Some(state) = self.event_state.get_mut(&instance.event_name) {
                state.active_count = state.active_count.saturating_sub(1);
            }
        }
        self.layers.remove(&id);
        self.spatial.remove(&id);
    }

    /// Clean up instances whose Kira sound handles report Stopped state.
    /// Returns the number of instances cleaned up.
    pub fn cleanup_stopped(&mut self) -> usize {
        let stopped: Vec<SoundInstanceId> = self
            .sounds
            .iter()
            .filter(|(_, inst)| inst.handle.state() == PlaybackState::Stopped)
            .map(|(id, _)| *id)
            .collect();

        let count = stopped.len();
        for id in stopped {
            self.remove_finished(id);
        }
        count
    }
}

// ─── Stem Playback ───

/// Music stem playback handles and audio data cache.
#[derive(Default)]
pub(crate) struct StemPlayback {
    /// Active Kira handles for the current segment's stems, keyed by stem name.
    pub active: HashMap<String, StemHandle>,

    /// Stems from the previous segment being faded out during a crossfade.
    pub crossfading: HashMap<String, StemHandle>,

    /// Stems from older crossfades still fading out independently.
    pub decaying: Vec<DecayingStem>,

    /// Pre-armed next-iteration restarts: LoopAligned/Once stems scheduled
    /// on the music clock at the upcoming segment boundary, keyed by stem
    /// name. Promoted into `active` when the self-loop is observed, or
    /// stopped if a transition displaces them. Sounds in here are silent —
    /// they haven't reached their start tick yet.
    pub scheduled: HashMap<String, StemHandle>,

    /// Bevy handles for audio bytes being loaded, keyed by asset path.
    pub audio_handles: HashMap<String, Handle<AudioBytes>>,

    /// Cached decoded audio data for music stems. Keyed by asset path.
    pub cache: HashMap<String, StaticSoundData>,

    /// Arrangement handles kept alive while their RON configs load.
    /// `PreloadStems` stashes handles here so Bevy doesn't cancel the
    /// async load when the local handle goes out of scope.
    pub pending_arrangement_handles: Vec<Handle<super::music::config::Arrangement>>,
}

impl StemPlayback {
    /// Get decoded audio data for a stem, loading through Bevy's asset system.
    ///
    /// 1. Returns from cache if already decoded.
    /// 2. If AudioBytes are loaded, decodes from cursor and caches.
    /// 3. If not yet loading, kicks off a load via AssetServer.
    /// 4. Returns None if bytes aren't ready yet.
    pub fn get_or_load(
        &mut self,
        asset_path: &str,
        audio_assets: &Assets<AudioBytes>,
        asset_server: &AssetServer,
    ) -> Option<StaticSoundData> {
        // 1. Check decoded cache
        if let Some(data) = self.cache.get(asset_path) {
            return Some(data.clone());
        }

        // 2. Check if AudioBytes handle exists and is loaded
        if let Some(handle) = self.audio_handles.get(asset_path) {
            if let Some(audio_bytes) = audio_assets.get(handle) {
                match StaticSoundData::from_cursor(Cursor::new(audio_bytes.bytes.clone())) {
                    Ok(data) => {
                        self.cache.insert(asset_path.to_string(), data.clone());
                        return Some(data);
                    }
                    Err(e) => {
                        warn!("Failed to decode stem audio '{}': {:?}", asset_path, e);
                        return None;
                    }
                }
            }
            // Handle exists but not loaded yet
            return None;
        }

        // 3. Start loading
        let handle = asset_server.load::<AudioBytes>(asset_path.to_string());
        self.audio_handles.insert(asset_path.to_string(), handle);
        None
    }

    /// Preload audio bytes for a stem path without decoding.
    /// Call this early (e.g. when an arrangement loads) so bytes are ready
    /// by the time the stem needs to play.
    pub fn preload(&mut self, asset_path: &str, asset_server: &AssetServer) {
        if !self.cache.contains_key(asset_path) && !self.audio_handles.contains_key(asset_path) {
            let handle = asset_server.load::<AudioBytes>(asset_path.to_string());
            self.audio_handles.insert(asset_path.to_string(), handle);
        }
    }

    /// Stop all stems (active, crossfading, decaying, scheduled) with a fade.
    pub fn stop_all(&mut self, tween: kira::Tween) {
        for (_, mut handle) in self.active.drain() {
            handle.stop(tween);
        }
        for (_, mut handle) in self.crossfading.drain() {
            handle.stop(tween);
        }
        for mut decaying in self.decaying.drain(..) {
            decaying.handle.stop(tween);
        }
        for (_, mut handle) in self.scheduled.drain() {
            handle.stop(tween);
        }
    }

    /// Stop and clear all pre-armed (not yet started) stems.
    pub fn cancel_scheduled(&mut self) {
        for (_, mut handle) in self.scheduled.drain() {
            handle.stop(kira::Tween::default());
        }
    }

    /// Clear all cached decoded audio and Bevy asset handles.
    ///
    /// Safe to call while stems are playing — Kira holds its own `Arc`
    /// reference to the decoded frames, so playing audio is unaffected.
    /// Dropping our cache entry just releases our reference; Kira's copy
    /// stays alive until the sound stops.
    ///
    /// The next segment transition will re-load and re-decode any stems
    /// it needs from disk.
    pub fn clear_cache(&mut self) {
        let count = self.cache.len();
        self.cache.clear();
        self.audio_handles.clear();
        if count > 0 {
            bevy::log::info!("Cleared {} cached stem entries", count);
        }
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
        self.cache.remove(&path)?;
        Some(path)
    }

    /// Remove specific asset paths from the decoded cache and Bevy handles.
    pub fn unload_paths(&mut self, paths: &[String]) {
        let mut removed = 0;
        for path in paths {
            if self.cache.remove(path).is_some() {
                removed += 1;
            }
            self.audio_handles.remove(path);
        }
        if removed > 0 {
            bevy::log::info!("Unloaded {} stem cache entries", removed);
        }
    }

    /// Decode any AudioBytes that have finished loading into StaticSoundData.
    ///
    /// Called automatically each frame so preloaded stems are decoded as
    /// soon as their bytes arrive, rather than waiting until first play.
    /// Returns the number of stems decoded this call.
    pub fn process_pending_decodes(&mut self, audio_assets: &Assets<AudioBytes>) -> usize {
        let mut decoded = 0;
        let paths: Vec<String> = self.audio_handles.keys().cloned().collect();
        for path in paths {
            if self.cache.contains_key(&path) {
                continue;
            }
            let Some(handle) = self.audio_handles.get(&path) else { continue };
            let Some(audio_bytes) = audio_assets.get(handle) else { continue };

            match StaticSoundData::from_cursor(Cursor::new(audio_bytes.bytes.clone())) {
                Ok(data) => {
                    self.cache.insert(path, data);
                    decoded += 1;
                }
                Err(e) => {
                    warn!("Failed to decode stem audio: {:?}", e);
                }
            }
        }
        decoded
    }

    /// Returns (decoded, total) for all stems that have been preloaded or loaded.
    /// `total` = number of asset paths with a Bevy handle (loading or loaded).
    /// `decoded` = number of those that have been decoded into StaticSoundData.
    pub fn preload_progress(&self) -> (usize, usize) {
        let total = self.audio_handles.len();
        let decoded = self.cache.len();
        (decoded, total)
    }
}

// ─── Snapshot State ───

/// Active and pending mix snapshot state.
#[derive(Default)]
pub(crate) struct SnapshotState {
    /// Currently active snapshots, sorted by priority (lower number = higher priority).
    pub active: Vec<ActiveSnapshot>,

    /// Pending activations (set by drain, consumed by apply_snapshots).
    pub pending_activations: Vec<String>,

    /// Pending deactivations (set by drain, consumed by apply_snapshots).
    pub pending_deactivations: Vec<String>,

    /// Set by hot-reload when an active snapshot's definition changed on
    /// disk. Forces apply_snapshots to recompute even with no pending
    /// activations or deactivations.
    pub force_reapply: bool,
}

// ─── Supporting Types ───

/// A live playing sound, bridging our SoundInstanceId to Kira's handle.
pub(crate) struct SoundInstance {
    pub handle: StaticSoundHandle,
    pub event_name: String,
}

pub(crate) struct EventPlayState {
    pub active_count: u32,
    pub last_played: f64,
    pub last_variant_index: Option<usize>,
}

pub(crate) struct ActiveSnapshot {
    pub name: String,
    pub priority: u32,
}

/// A layer sound handle associated with a parent event instance.
pub(crate) struct LayerInstance {
    pub handle: StaticSoundHandle,
    pub param_name: Option<String>,
    pub volume_mapping: Option<crate::events::config::MappingDef>,
    pub pitch_mapping: Option<crate::events::config::MappingDef>,
}

/// A stem handle fading out after being displaced by a chained crossfade.
pub(crate) struct DecayingStem {
    pub handle: StemHandle,
}

/// Wrapper around a Kira static sound handle for music stems.
pub(crate) struct StemHandle(pub StaticSoundHandle);

impl StemHandle {
    pub fn state(&self) -> PlaybackState {
        self.0.state()
    }

    pub fn set_volume(&mut self, volume: kira::Decibels, tween: kira::Tween) {
        self.0.set_volume(volume, tween);
    }

    pub fn stop(&mut self, tween: kira::Tween) {
        self.0.stop(tween);
    }
}

/// Convert a linear amplitude (0.0–1.0) to decibels.
/// Returns -80.0 for values at or below 0.0 (effectively silent).
pub(crate) fn linear_to_db(linear: f64) -> f32 {
    if linear <= 0.0001 {
        SILENCE_DB
    } else {
        (20.0 * linear.log10()) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn duck(target: &str, amount: f64) -> DuckDef {
        DuckDef {
            target: target.to_string(),
            amount,
            fade: 0.3,
        }
    }

    fn mixer_with_default(bus: &str, vol: f64) -> MixerState {
        let mut mixer = MixerState::default();
        mixer.default_volumes.insert(bus.to_string(), vol);
        mixer
    }

    // ─── Volume layering ───

    #[test]
    fn base_volume_falls_back_to_default() {
        let mixer = mixer_with_default("music", -6.0);
        assert_eq!(mixer.base_volume("music"), -6.0);
        assert_eq!(mixer.base_volume("unknown"), 0.0);
    }

    #[test]
    fn user_volume_overrides_default() {
        let mut mixer = mixer_with_default("music", -6.0);
        mixer.user_volumes.insert("music".to_string(), -12.0);
        assert_eq!(mixer.base_volume("music"), -12.0);
    }

    #[test]
    fn effective_volume_adds_snapshot_offset_to_user_volume() {
        let mut mixer = mixer_with_default("music", 0.0);
        mixer.user_volumes.insert("music".to_string(), -12.0);
        mixer.snapshot_offsets.insert("music".to_string(), -9.0);
        // Snapshot offset composes with the user's volume instead of replacing it.
        assert_eq!(mixer.effective_volume("music"), -21.0);
    }

    // ─── Duck evaluation ───

    fn active(buses: &[&str]) -> HashSet<String> {
        buses.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn duck_applies_and_releases() {
        let mut mixer = mixer_with_default("music", 0.0);
        mixer
            .duck_rules
            .insert("dialogue".to_string(), vec![duck("music", -9.0)]);

        mixer.evaluate_ducks(&active(&["dialogue"]), false);
        assert_eq!(mixer.duck_sums.get("music"), Some(&-9.0));

        mixer.evaluate_ducks(&active(&[]), false);
        assert_eq!(mixer.duck_sums.get("music"), None);
    }

    #[test]
    fn overlapping_ducks_stack_and_release_independently() {
        let mut mixer = mixer_with_default("music", 0.0);
        mixer
            .duck_rules
            .insert("dialogue".to_string(), vec![duck("music", -9.0)]);
        mixer
            .duck_rules
            .insert("announcer".to_string(), vec![duck("music", -6.0)]);

        // Both sources active — amounts sum.
        mixer.evaluate_ducks(&active(&["dialogue", "announcer"]), false);
        assert_eq!(mixer.duck_sums.get("music"), Some(&-15.0));

        // Dialogue ends — announcer's duck must remain.
        mixer.evaluate_ducks(&active(&["announcer"]), false);
        assert_eq!(mixer.duck_sums.get("music"), Some(&-6.0));

        // Announcer ends — fully released.
        mixer.evaluate_ducks(&active(&[]), false);
        assert_eq!(mixer.duck_sums.get("music"), None);
    }

    #[test]
    fn duck_release_returns_to_user_volume() {
        let mut mixer = mixer_with_default("music", 0.0);
        mixer
            .duck_rules
            .insert("dialogue".to_string(), vec![duck("music", -9.0)]);
        // Player set music to -12 in a settings menu.
        mixer.user_volumes.insert("music".to_string(), -12.0);

        mixer.evaluate_ducks(&active(&["dialogue"]), false);
        let ducked = mixer.effective_volume("music")
            + mixer.duck_sums.get("music").copied().unwrap_or(0.0);
        assert_eq!(ducked, -21.0);

        mixer.evaluate_ducks(&active(&[]), false);
        let released = mixer.effective_volume("music")
            + mixer.duck_sums.get("music").copied().unwrap_or(0.0);
        // The duck release lands on the user's -12, not the mixer default 0.
        assert_eq!(released, -12.0);
    }

    #[test]
    fn music_bus_ducks_when_stems_playing() {
        let mut mixer = mixer_with_default("sfx", 0.0);
        mixer.music_bus_name = Some("music".to_string());
        mixer
            .duck_rules
            .insert("music".to_string(), vec![duck("sfx", -3.0)]);

        mixer.evaluate_ducks(&active(&[]), true);
        assert_eq!(mixer.duck_sums.get("sfx"), Some(&-3.0));

        mixer.evaluate_ducks(&active(&[]), false);
        assert_eq!(mixer.duck_sums.get("sfx"), None);
    }

    #[test]
    fn duck_steady_state_makes_no_changes() {
        let mut mixer = mixer_with_default("music", 0.0);
        mixer
            .duck_rules
            .insert("dialogue".to_string(), vec![duck("music", -9.0)]);

        mixer.evaluate_ducks(&active(&["dialogue"]), false);
        let sums_before = mixer.duck_sums.clone();
        // Re-evaluating with unchanged activity must not alter state.
        mixer.evaluate_ducks(&active(&["dialogue"]), false);
        assert_eq!(mixer.duck_sums, sums_before);
    }

    #[test]
    fn linear_to_db_unity() {
        assert!((linear_to_db(1.0) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn linear_to_db_half() {
        let db = linear_to_db(0.5);
        assert!((db - (-6.0206)).abs() < 0.01);
    }

    #[test]
    fn linear_to_db_zero() {
        assert_eq!(linear_to_db(0.0), SILENCE_DB);
    }

    #[test]
    fn linear_to_db_near_zero() {
        assert_eq!(linear_to_db(0.00001), SILENCE_DB);
    }

    #[test]
    fn linear_to_db_negative() {
        assert_eq!(linear_to_db(-1.0), SILENCE_DB);
    }

    #[test]
    fn linear_to_db_tenth() {
        let db = linear_to_db(0.1);
        assert!((db - (-20.0)).abs() < 0.01);
    }
}

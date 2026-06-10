use bevy::prelude::*;
use std::collections::{HashMap, HashSet};

use crate::director::SoundInstanceId;

/// Read-only resource exposing audio engine state for game logic queries.
///
/// Updated each frame from the NonSend `AudioEngine` and `MusicStateMachine`.
/// Safe to read from any system — no need to access the engine directly.
///
/// # Example
/// ```ignore
/// fn my_system(audio_query: Res<AudioQuery>) {
///     if audio_query.is_playing("footstep") {
///         // Don't trigger another footstep
///     }
///     let count = audio_query.active_instance_count("explosion");
///     info!("Active explosions: {}", count);
///
///     // Music state
///     if let Some(seg) = &audio_query.current_segment {
///         info!("Music segment: {} at beat {:.1}", seg, audio_query.beat_clock);
///     }
///
///     // Bus volumes (for settings UI)
///     let master_vol = audio_query.bus_volume("master");
/// }
/// ```
#[derive(Resource, Default, Reflect)]
#[reflect(Resource)]
pub struct AudioQuery {
    /// Active instance count per event name.
    pub(crate) event_counts: HashMap<String, u32>,
    /// Set of currently live instance IDs.
    pub(crate) live_instances: HashSet<SoundInstanceId>,

    // ─── Music State (synced from MusicStateMachine) ───

    /// Current music mode (e.g. "combat", "explore").
    pub current_mode: Option<String>,
    /// Current music segment (e.g. "buildup", "loop_a").
    pub current_segment: Option<String>,
    /// Whether music is currently playing.
    pub music_playing: bool,
    /// Whether music is paused.
    pub music_paused: bool,
    /// Fractional beat position within the current segment.
    pub beat_clock: f64,
    /// Current BPM.
    pub bpm: f64,

    // ─── Bus Volumes ───

    /// Effective bus volumes (accounting for snapshots). Keyed by bus name.
    /// Falls back to default mixer volumes for buses without active snapshot overrides.
    pub(crate) bus_volumes: HashMap<String, f64>,

    // ─── Preload Progress ───

    /// Number of music stems decoded and ready to play.
    pub(crate) stems_decoded: usize,
    /// Total number of music stem asset paths being tracked (loading + loaded).
    pub(crate) stems_total: usize,
    /// Number of SFX event audio files decoded and ready to play.
    pub(crate) events_decoded: usize,
    /// Total number of SFX event audio paths being tracked.
    pub(crate) events_total: usize,
}

impl AudioQuery {
    /// Check if any instance of the named event is currently playing.
    pub fn is_playing(&self, name: impl AsRef<str>) -> bool {
        self.event_counts
            .get(name.as_ref())
            .map(|c| *c > 0)
            .unwrap_or(false)
    }

    /// Get the number of active instances for a named event.
    pub fn active_instance_count(&self, name: impl AsRef<str>) -> u32 {
        self.event_counts
            .get(name.as_ref())
            .copied()
            .unwrap_or(0)
    }

    /// Check if a specific sound instance is still alive (playing or fading).
    /// Returns `false` once the sound has finished and been cleaned up.
    pub fn is_instance_alive(&self, id: SoundInstanceId) -> bool {
        self.live_instances.contains(&id)
    }

    /// Get the current effective volume of a bus (in dB).
    /// Reflects snapshot overrides if active. Returns 0.0 for unknown buses.
    pub fn bus_volume(&self, bus: impl AsRef<str>) -> f64 {
        self.bus_volumes.get(bus.as_ref()).copied().unwrap_or(0.0)
    }

    /// Returns (decoded, total) for music stem preloading.
    /// Use during loading screens to gate on all stems being ready.
    pub fn stem_preload_progress(&self) -> (usize, usize) {
        (self.stems_decoded, self.stems_total)
    }

    /// Returns (decoded, total) for SFX event audio preloading.
    pub fn event_preload_progress(&self) -> (usize, usize) {
        (self.events_decoded, self.events_total)
    }

    /// True when all preloaded stems are decoded and ready to play instantly.
    pub fn stems_ready(&self) -> bool {
        self.stems_total > 0 && self.stems_decoded == self.stems_total
    }

    /// True when all preloaded event audio is decoded and ready.
    pub fn events_ready(&self) -> bool {
        self.events_total > 0 && self.events_decoded == self.events_total
    }

    /// Returns `(loaded, total)` across **all** audio (events + stems).
    ///
    /// The default `AssetLoadMode::EagerAll` populates both totals at startup
    /// from the asset directory scan, so this is the one-liner you want for a
    /// loading screen. Returns `(0, 0)` until the first frame after Startup
    /// (the scanners run there) and stays monotonic afterward.
    ///
    /// # Example
    /// ```ignore
    /// fn loading_bar(query: Res<AudioQuery>, mut next: ResMut<NextState<AppState>>) {
    ///     let (loaded, total) = query.load_progress();
    ///     if total > 0 && loaded == total {
    ///         next.set(AppState::Playing);
    ///     }
    /// }
    /// ```
    pub fn load_progress(&self) -> (usize, usize) {
        (
            self.events_decoded + self.stems_decoded,
            self.events_total + self.stems_total,
        )
    }

    /// True when every event and stem audio file the audio system knows about
    /// has been decoded into Kira's `StaticSoundData` and is ready to play.
    ///
    /// Returns `false` while still scanning or loading. Equivalent to
    /// `let (l, t) = self.load_progress(); t > 0 && l == t`.
    pub fn all_loaded(&self) -> bool {
        let (loaded, total) = self.load_progress();
        total > 0 && loaded == total
    }
}

use bevy::prelude::*;
use parking_lot::RwLock;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

/// Opaque handle to a playing sound instance. Returned by `play_event()`
/// and used for per-instance control (volume, pitch, fade, stop).
///
/// This ID is generated immediately when `play_event()` is called, before
/// the sound actually starts playing (which happens next PostUpdate).
/// Commands referencing this ID are queued and processed when the
/// corresponding Kira handle becomes available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Reflect)]
pub struct SoundInstanceId(pub u64);

static NEXT_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

impl SoundInstanceId {
    fn next() -> Self {
        Self(NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed))
    }
}

/// Marker component: tag the entity whose `GlobalTransform` drives the Kira listener.
/// Only **one** entity should have this — typically your camera or player entity.
///
/// # Example
/// ```ignore
/// commands.spawn((Camera3d::default(), AudioListener));
/// ```
#[derive(Component, Reflect)]
#[reflect(Component)]
pub struct AudioListener;

/// Binds a spatial sound instance to an entity so its position is
/// automatically synced from `GlobalTransform` to Kira each frame.
///
/// Automatically removed when the sound instance finishes.
///
/// # Example
/// ```ignore
/// let id = audio.play_event("engine_hum", Some(transform.translation));
/// commands.entity(vehicle).insert(SpatialSound::new(id));
/// ```
#[derive(Component, Reflect)]
#[reflect(Component)]
pub struct SpatialSound {
    pub instance_id: SoundInstanceId,
}

impl SpatialSound {
    pub fn new(instance_id: SoundInstanceId) -> Self {
        Self { instance_id }
    }
}

/// The public API resource. Game systems use this to trigger audio.
/// Queues commands that the drain system processes each frame on the main thread.
///
/// # Fire-and-Forget
/// ```ignore
/// audio.play_event("footstep", Some(player_pos));
/// ```
///
/// # Controlled Playback  
/// ```ignore
/// let engine = audio.play_event("engine_loop", None);
/// // Later...
/// audio.set_instance_volume(engine, -6.0, 0.3);
/// audio.set_instance_pitch(engine, 1.5);
/// audio.stop_instance(engine, 2.0);
/// ```
#[derive(Resource, Default)]
pub struct AudioDirector {
    pub(crate) commands: RwLock<VecDeque<DirectorCommand>>,
}

pub(crate) enum DirectorCommand {
    PlayEvent {
        instance_id: SoundInstanceId,
        event_name: String,
        position: Option<Vec3>,
    },
    StopEvent {
        event_name: String,
        fade: f64,
    },
    StopInstance {
        instance_id: SoundInstanceId,
        fade: f64,
    },
    SetInstanceVolume {
        instance_id: SoundInstanceId,
        volume: f64,
        fade: f64,
    },
    SetInstancePitch {
        instance_id: SoundInstanceId,
        pitch: f64,
    },
    PauseInstance {
        instance_id: SoundInstanceId,
        fade: f64,
    },
    ResumeInstance {
        instance_id: SoundInstanceId,
        fade: f64,
    },
    PauseAll {
        fade: f64,
    },
    ResumeAll {
        fade: f64,
    },
    PauseBus {
        bus: String,
        fade: f64,
    },
    ResumeBus {
        bus: String,
        fade: f64,
    },
    SetParameter {
        name: String,
        value: f64,
    },
    TransitionMusicTo {
        mode: String,
    },
    ActivateSnapshot {
        name: String,
    },
    DeactivateSnapshot {
        name: String,
    },
    SetBusVolume {
        bus: String,
        volume: f64,
        fade: f64,
    },
    SetEffectParam {
        bus: String,
        effect: String,
        param: String,
        value: f64,
        fade: f64,
    },
    TriggerInterrupt {
        name: String,
    },
    SetInstancePosition {
        instance_id: SoundInstanceId,
        position: Vec3,
    },
    StopAll {
        fade: f64,
    },
    SeekInstance {
        instance_id: SoundInstanceId,
        position: f64,
    },
    BypassEffect {
        bus: String,
        effect: String,
        bypassed: bool,
    },
    /// Clear the music stem cache, freeing decoded audio memory.
    ClearStemCache,
    /// Clear the SFX event audio cache, freeing decoded audio memory.
    ClearEventCache,
    /// Unload cached stems for specific music modes.
    UnloadStems { modes: Vec<String> },
    /// Unload cached audio for specific events.
    UnloadEvents { events: Vec<String> },
    /// Preload all stems for the given music modes into cache.
    PreloadStems { modes: Vec<String> },
}

impl AudioDirector {
    /// Play a non-spatial sound event. Convenience wrapper around `play_event`.
    ///
    /// # Example
    /// ```ignore
    /// audio.play("footstep");
    /// ```
    pub fn play(&self, name: impl AsRef<str>) -> SoundInstanceId {
        self.play_event(name, None)
    }

    /// Play a sound event with an optional 3D position. Returns a `SoundInstanceId`.
    ///
    /// Pass `Some(position)` for spatial sounds, `None` for non-spatial.
    /// The sound begins playing on the next PostUpdate frame. The returned ID
    /// can be used immediately with `set_instance_volume`, `set_instance_pitch`,
    /// and `stop_instance` — commands are queued and applied once the sound starts.
    ///
    /// Accepts `&str` or any type implementing `AsRef<str>` (e.g. codegen'd enums).
    pub fn play_event(&self, name: impl AsRef<str>, position: Option<Vec3>) -> SoundInstanceId {
        let id = SoundInstanceId::next();
        self.push(DirectorCommand::PlayEvent {
            instance_id: id,
            event_name: name.as_ref().to_string(),
            position,
        });
        id
    }

    /// Stop ALL playing instances of an event by name, with a fade.
    /// For stopping a specific instance, use `stop_instance()` instead.
    pub fn stop_event(&self, name: impl AsRef<str>, fade: f64) {
        self.push(DirectorCommand::StopEvent {
            event_name: name.as_ref().to_string(),
            fade,
        });
    }

    /// Stop a specific playing instance with a fade-out.
    pub fn stop_instance(&self, instance: SoundInstanceId, fade: f64) {
        self.push(DirectorCommand::StopInstance {
            instance_id: instance,
            fade,
        });
    }

    /// Set the volume of a specific playing instance, with a fade time in seconds.
    /// Volume is in decibels (0.0 = full, -80.0 = silent).
    pub fn set_instance_volume(&self, instance: SoundInstanceId, volume: f64, fade: f64) {
        self.push(DirectorCommand::SetInstanceVolume {
            instance_id: instance,
            volume,
            fade,
        });
    }

    /// Set the pitch of a specific playing instance.
    /// 1.0 = normal, 2.0 = octave up, 0.5 = octave down.
    pub fn set_instance_pitch(&self, instance: SoundInstanceId, pitch: f64) {
        self.push(DirectorCommand::SetInstancePitch {
            instance_id: instance,
            pitch,
        });
    }

    /// Seek a playing sound instance to an absolute position in seconds.
    /// Useful for syncing to video, resuming from checkpoints, or scrubbing.
    pub fn seek_instance(&self, instance: SoundInstanceId, position: f64) {
        self.push(DirectorCommand::SeekInstance {
            instance_id: instance,
            position,
        });
    }

    /// Set a named parameter value. Affects both SFX layers and music flow.
    pub fn set_parameter(&self, name: impl AsRef<str>, value: f64) {
        self.push(DirectorCommand::SetParameter {
            name: name.as_ref().to_string(),
            value,
        });
    }

    /// Transition to a named music mode (defined in MusicTransitions).
    pub fn transition_music_to(&self, mode: impl AsRef<str>) {
        self.push(DirectorCommand::TransitionMusicTo {
            mode: mode.as_ref().to_string(),
        });
    }

    /// Activate a named mix snapshot.
    pub fn activate_snapshot(&self, name: impl AsRef<str>) {
        self.push(DirectorCommand::ActivateSnapshot {
            name: name.as_ref().to_string(),
        });
    }

    /// Deactivate a named mix snapshot.
    pub fn deactivate_snapshot(&self, name: impl AsRef<str>) {
        self.push(DirectorCommand::DeactivateSnapshot {
            name: name.as_ref().to_string(),
        });
    }

    /// Set an effect parameter on a bus at runtime, with a tween fade.
    ///
    /// This is the one-off API for tweaking effect params without defining a snapshot.
    /// The effect must have been registered with a handle (using the extended
    /// `kiba_effect!` macro form) for this to work.
    ///
    /// # Example
    /// ```ignore
    /// // Tween the reverb mix on the SFX bus from current to 0.8 over 0.5s
    /// audio.set_effect_param("sfx", "Reverb", "mix", 0.8, 0.5);
    ///
    /// // Instantly set filter cutoff
    /// audio.set_effect_param("sfx_impacts", "Filter", "cutoff", 2000.0, 0.0);
    /// ```
    pub fn set_effect_param(
        &self,
        bus: impl AsRef<str>,
        effect: impl AsRef<str>,
        param: impl AsRef<str>,
        value: f64,
        fade: f64,
    ) {
        self.push(DirectorCommand::SetEffectParam {
            bus: bus.as_ref().to_string(),
            effect: effect.as_ref().to_string(),
            param: param.as_ref().to_string(),
            value,
            fade,
        });
    }

    /// Trigger a named music interrupt defined in the current arrangement.
    ///
    /// Interrupts force an immediate or beat-synced transition to a specific
    /// segment/pool, bypassing normal flow rules. Useful for scripted game
    /// moments (boss phase changes, cutscene triggers, etc.).
    ///
    /// The interrupt name must match an entry in the active arrangement's
    /// `interrupts` map. If no arrangement is playing or the name isn't found,
    /// a warning is logged and the command is ignored.
    pub fn trigger_interrupt(&self, name: impl AsRef<str>) {
        self.push(DirectorCommand::TriggerInterrupt {
            name: name.as_ref().to_string(),
        });
    }

    /// Set a bus volume with fade. Volume in decibels.
    pub fn set_bus_volume(&self, bus: impl AsRef<str>, volume: f64, fade: f64) {
        self.push(DirectorCommand::SetBusVolume {
            bus: bus.as_ref().to_string(),
            volume,
            fade,
        });
    }

    // ─── Pause / Resume ───

    /// Stop ALL playing sounds and music with a fade-out. Unlike `pause_all`,
    /// stopped sounds cannot be resumed — they are removed from tracking.
    /// Use for level transitions, loading screens, or game-over cleanup.
    pub fn stop_all(&self, fade: f64) {
        self.push(DirectorCommand::StopAll { fade });
    }

    /// Pause ALL audio — buses, instances, and the music clock.
    /// Playback position is frozen. Use for pause menus.
    pub fn pause_all(&self, fade: f64) {
        self.push(DirectorCommand::PauseAll { fade });
    }

    /// Resume ALL audio after a pause_all.
    pub fn resume_all(&self, fade: f64) {
        self.push(DirectorCommand::ResumeAll { fade });
    }

    /// Pause a specific bus (and all sounds routed through it).
    /// Other buses continue playing. Use for pausing music during dialogue.
    pub fn pause_bus(&self, bus: impl AsRef<str>, fade: f64) {
        self.push(DirectorCommand::PauseBus {
            bus: bus.as_ref().to_string(),
            fade,
        });
    }

    /// Resume a specific bus after pausing.
    pub fn resume_bus(&self, bus: impl AsRef<str>, fade: f64) {
        self.push(DirectorCommand::ResumeBus {
            bus: bus.as_ref().to_string(),
            fade,
        });
    }

    /// Pause a specific sound instance. Playback position is frozen.
    pub fn pause_instance(&self, instance: SoundInstanceId, fade: f64) {
        self.push(DirectorCommand::PauseInstance {
            instance_id: instance,
            fade,
        });
    }

    /// Resume a specific previously-paused sound instance.
    pub fn resume_instance(&self, instance: SoundInstanceId, fade: f64) {
        self.push(DirectorCommand::ResumeInstance {
            instance_id: instance,
            fade,
        });
    }

    /// Update the 3D position of a spatial sound instance.
    /// For fire-and-forget sounds not attached to an entity.
    /// Entity-attached sounds use the `SpatialSound` component instead.
    pub fn set_instance_position(&self, instance: SoundInstanceId, position: Vec3) {
        self.push(DirectorCommand::SetInstancePosition {
            instance_id: instance,
            position,
        });
    }

    /// Convenience: set the master bus volume. Equivalent to `set_bus_volume("master", ...)`.
    ///
    /// Use this for global volume control in settings menus. Volume is in decibels
    /// (0.0 = full, -80.0 = silent).
    pub fn set_master_volume(&self, volume: f64, fade: f64) {
        self.set_bus_volume("master", volume, fade);
    }

    // ─── Effect Bypass ───

    /// Bypass an effect on a bus or send, skipping all audio processing.
    /// The effect stays in the chain but does zero work until re-enabled.
    ///
    /// # Example
    /// ```ignore
    /// // Stop the reverb from eating CPU when we don't need it
    /// audio.bypass_effect("room_reverb", "Reverb");
    /// ```
    pub fn bypass_effect(&self, bus: impl AsRef<str>, effect: impl AsRef<str>) {
        self.push(DirectorCommand::BypassEffect {
            bus: bus.as_ref().to_string(),
            effect: effect.as_ref().to_string(),
            bypassed: true,
        });
    }

    /// Re-enable a previously bypassed effect.
    ///
    /// # Example
    /// ```ignore
    /// audio.enable_effect("room_reverb", "Reverb");
    /// ```
    pub fn enable_effect(&self, bus: impl AsRef<str>, effect: impl AsRef<str>) {
        self.push(DirectorCommand::BypassEffect {
            bus: bus.as_ref().to_string(),
            effect: effect.as_ref().to_string(),
            bypassed: false,
        });
    }

    /// Clear ALL music stem audio from cache, freeing decoded audio memory.
    ///
    /// Safe to call while music is playing — Kira holds its own `Arc`
    /// reference to the decoded data, so current playback is unaffected.
    /// Stems will be re-loaded from disk when next needed.
    pub fn clear_stem_cache(&self) {
        self.push(DirectorCommand::ClearStemCache);
    }

    /// Unload cached stems for specific music modes.
    ///
    /// Resolves each mode name to its arrangement, collects all stem
    /// asset paths, and removes them from the decoded audio cache.
    /// Safe while playing — see `clear_stem_cache` for details.
    ///
    /// # Example
    /// ```ignore
    /// // After leaving combat, free its stems but keep explore loaded
    /// audio.unload_stems(&[MusicMode::Combat]);
    /// ```
    pub fn unload_stems(&self, modes: &[impl AsRef<str>]) {
        self.push(DirectorCommand::UnloadStems {
            modes: modes.iter().map(|m| m.as_ref().to_string()).collect(),
        });
    }

    /// Clear ALL SFX event audio from cache, freeing decoded audio memory.
    ///
    /// Safe while playing — currently-playing sounds are unaffected.
    /// Events will re-load from disk on next play.
    pub fn clear_event_cache(&self) {
        self.push(DirectorCommand::ClearEventCache);
    }

    /// Unload cached audio for specific events.
    ///
    /// Resolves each event name to its audio files (playlist sounds +
    /// layers) and removes them from the decoded audio cache.
    /// Safe while playing — see `clear_event_cache` for details.
    ///
    /// # Example
    /// ```ignore
    /// // Free audio for events no longer needed
    /// audio.unload_events(&[SfxEvent::BossRoar, SfxEvent::BossSlam]);
    /// ```
    pub fn unload_events(&self, events: &[impl AsRef<str>]) {
        self.push(DirectorCommand::UnloadEvents {
            events: events.iter().map(|e| e.as_ref().to_string()).collect(),
        });
    }

    /// Preload all stems for the given music modes into cache.
    ///
    /// Resolves each mode to its arrangement, then kicks off async loading
    /// of all stem audio files. Bytes are decoded into Kira's
    /// `StaticSoundData` as they arrive, so playback starts instantly
    /// when the mode is activated.
    ///
    /// Check progress via `AudioQuery::stem_preload_progress()`.
    ///
    /// # Example
    /// ```ignore
    /// // During loading screen setup
    /// audio.preload_stems(&[MusicMode::Combat, MusicMode::Explore]);
    ///
    /// // Each frame, check if ready
    /// fn check_loading(query: Res<AudioQuery>) {
    ///     let (loaded, total) = query.stem_preload_progress();
    ///     if loaded == total && total > 0 {
    ///         // All stems decoded and ready
    ///     }
    /// }
    /// ```
    pub fn preload_stems(&self, modes: &[impl AsRef<str>]) {
        self.push(DirectorCommand::PreloadStems {
            modes: modes.iter().map(|m| m.as_ref().to_string()).collect(),
        });
    }

    fn push(&self, cmd: DirectorCommand) {
        self.commands.write().push_back(cmd);
    }
}

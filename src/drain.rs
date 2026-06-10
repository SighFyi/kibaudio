use bevy::prelude::*;
use kira::{Tween, Decibels, PlaybackRate};
use std::collections::VecDeque;
use std::time::Duration;

use crate::audio_bytes::AudioBytes;
use crate::director::{AudioDirector, DirectorCommand};
use crate::engine::{
    AudioEngine, EventPlayState, SoundInstance, LayerInstance,
    STEAL_FADE_SECS, PARAM_UPDATE_FADE_SECS,
};
use crate::events::registry::EventRegistry;
use crate::events::config::{PlaylistMode, SoundEvent, VarianceParam, ParamBinding, MappingDef, SpatialDef};
use crate::music::config::{Arrangement, MusicTransitions};
use crate::music::state_machine::{MusicStateMachine, PendingTransition};
use crate::music::systems::MusicTransitionsHandle;

/// Convert Bevy Vec3 to mint Vector3 for Kira's spatial API.
fn vec3_to_mint(v: bevy::math::Vec3) -> mint::Vector3<f32> {
    mint::Vector3 { x: v.x, y: v.y, z: v.z }
}

/// Drains the AudioDirector command queue and dispatches commands.
/// Runs in PostUpdate. Works even without AudioEngine (headless/CI) —
/// parameters still reach the MusicStateMachine, music transitions still
/// update state. Only hardware-dependent operations (bus volume, playback)
/// are skipped when the engine is absent.
pub(crate) fn drain_commands(
    mut engine: Option<NonSendMut<AudioEngine>>,
    director: Res<AudioDirector>,
    mut music_state: ResMut<MusicStateMachine>,
    mut event_registry: ResMut<EventRegistry>,
    asset_server: Res<AssetServer>,
    event_assets: Res<Assets<SoundEvent>>,
    audio_assets: Res<Assets<AudioBytes>>,
    arrangements: Res<Assets<Arrangement>>,
    transitions_handle: Option<Res<MusicTransitionsHandle>>,
    transitions_assets: Res<Assets<MusicTransitions>>,
    time: Res<Time>,
) {
    // Clear pending state from previous frame (if engine exists)
    if let Some(ref mut engine) = engine {
        engine.pending_music_mode = None;
        engine.snapshots.pending_activations.clear();
        engine.snapshots.pending_deactivations.clear();
        // Sync music bus name so evaluate_ducks() uses the correct bus
        engine.mixer.music_bus_name = music_state.music_bus.clone();
    }

    // FIX: Deadlock prevention — drain all commands out of the lock first,
    // then process them. This avoids re-entering the RwLock when
    // TransitionMusicTo needs to re-queue a command.
    let commands: VecDeque<DirectorCommand> = {
        let mut lock = director.commands.write();
        std::mem::take(&mut *lock)
    };
    // Lock is now released — safe to re-queue commands below.

    // Collect commands that need to be re-queued for next frame.
    let mut requeue: Vec<DirectorCommand> = Vec::new();

    for cmd in commands {
        match cmd {
            DirectorCommand::SetParameter { name, value } => {
                // Always sync to state machine (works without audio hardware)
                music_state.parameters.insert(name.clone(), value);
                // Also sync to engine if it exists (for Kira operations)
                if let Some(ref mut engine) = engine {
                    engine.parameters.insert(name.clone(), value);

                    // Update any layer instances that are bound to this parameter
                    let tween = Tween {
                        duration: Duration::from_secs_f64(PARAM_UPDATE_FADE_SECS),
                        ..Default::default()
                    };
                    for layers in engine.instances.layers.values_mut() {
                        for layer in layers.iter_mut() {
                            if layer.param_name.as_deref() == Some(&name) {
                                if let Some(ref mapping) = layer.volume_mapping {
                                    let vol = map_value(value, mapping);
                                    layer.handle.set_volume(Decibels(vol as f32), tween);
                                }
                                if let Some(ref mapping) = layer.pitch_mapping {
                                    let pitch = map_value(value, mapping);
                                    layer.handle.set_playback_rate(PlaybackRate(pitch), tween);
                                }
                            }
                        }
                    }
                }
            }
            DirectorCommand::SetBusVolume { bus, volume, fade } => {
                if let Some(ref mut engine) = engine {
                    if engine.mixer.buses.contains_key(&bus) {
                        let tween = Tween {
                            duration: Duration::from_secs_f64(fade),
                            ..Default::default()
                        };
                        // Record as the bus's base volume so duck releases and
                        // snapshot deactivations return here instead of the
                        // mixer.ron default, then apply through the layered
                        // volume path (base + snapshot offset + duck sum).
                        engine.mixer.user_volumes.insert(bus.clone(), volume);
                        engine.mixer.apply_bus_volume(&bus, tween);
                    } else {
                        warn!("SetBusVolume: unknown bus '{}'", bus);
                    }
                }
            }
            DirectorCommand::PlayEvent {
                instance_id,
                event_name,
                position,
            } => {
                // Step 1: Resolve name → asset via EventRegistry
                let handle = event_registry.get_or_load(&event_name, &asset_server);
                let Some(event_def) = event_assets.get(&handle) else {
                    trace!(
                        "PlayEvent '{}' skipped — asset not yet loaded. \
                         Use EventRegistry::preload() for instant first play.",
                        event_name,
                    );
                    continue;
                };

                let now = time.elapsed_secs_f64();

                // Step 2: Cooldown check — prevent machine-gun spam
                if let Some(ref mut engine) = engine {
                    if event_def.cooldown > 0.0 {
                        let state = engine.instances.event_state.entry(event_name.clone()).or_insert(EventPlayState {
                            active_count: 0,
                            last_played: 0.0,
                            last_variant_index: None,
                        });
                        if now - state.last_played < event_def.cooldown {
                            trace!(
                                "PlayEvent '{}' skipped — cooldown ({:.3}s remaining)",
                                event_name,
                                event_def.cooldown - (now - state.last_played),
                            );
                            continue;
                        }
                    }
                }

                // Step 3: Max instances + steal — prevent unbounded stacking
                if let Some(ref mut engine) = engine {
                    let active_count = engine.instances.event_state
                        .get(&event_name)
                        .map(|s| s.active_count)
                        .unwrap_or(0);

                    if active_count >= event_def.max_instances {
                        // Pick a victim based on the configured steal mode
                        let stolen_id = match event_def.steal {
                            crate::events::config::StealMode::Oldest => {
                                engine.instances.by_event
                                    .get(&event_name)
                                    .and_then(|ids| ids.first().copied())
                            }
                            crate::events::config::StealMode::Newest => {
                                engine.instances.by_event
                                    .get(&event_name)
                                    .and_then(|ids| ids.last().copied())
                            }
                            crate::events::config::StealMode::Quietest => {
                                // Kira doesn't expose per-instance volume;
                                // fall back to oldest (most common game audio behavior).
                                engine.instances.by_event
                                    .get(&event_name)
                                    .and_then(|ids| ids.first().copied())
                            }
                        };
                        if let Some(id) = stolen_id {
                            let steal_tween = Tween {
                                duration: Duration::from_secs_f64(STEAL_FADE_SECS),
                                ..Default::default()
                            };
                            engine.instances.stop_and_remove(id, steal_tween);
                            trace!("PlayEvent '{}' — stole instance {:?} ({:?})", event_name, id, event_def.steal);
                        }
                    }
                }

                // Step 4: Select variant from playlist using the configured mode
                let sounds = &event_def.playlist.sounds;
                if sounds.is_empty() {
                    warn!("PlayEvent '{}' has no sounds in playlist", event_name);
                    continue;
                }

                let variant_index = if let Some(ref mut engine) = engine {
                    select_playlist_variant(
                        &event_name,
                        sounds,
                        &event_def.playlist.mode,
                        &mut engine.instances.event_state,
                    )
                } else {
                    0
                };

                let sound_ref = &sounds[variant_index];

                // Resolve to Bevy asset path
                let asset_path = event_registry.resolve_event_file(&sound_ref.file, &event_name);

                // Step 5: Compute pitch/volume variance
                let final_volume_db = randomize_variance(&event_def.volume);
                let final_pitch = randomize_variance(&event_def.pitch);

                // Step 6: Play via Kira (if engine exists)
                if let Some(ref mut engine) = engine {
                    let audio_data = event_registry.get_audio_data(&asset_path, &audio_assets, &asset_server);
                    match audio_data {
                        Some(sound_data) => {
                            // Apply volume, pitch, and looping to the sound data before playing
                            let mut sound_data = sound_data
                                .volume(Decibels(final_volume_db as f32))
                                .playback_rate(PlaybackRate(final_pitch));

                            if event_def.looping {
                                sound_data = sound_data.loop_region(..);
                            }

                            if event_def.fade_in > 0.0 {
                                sound_data = sound_data.fade_in_tween(Some(kira::Tween {
                                    duration: Duration::from_secs_f64(event_def.fade_in),
                                    ..Default::default()
                                }));
                            }

                            // ─── Spatial vs. non-spatial playback ───
                            let play_result = if let (Some(spatial_def), Some(pos)) = (&event_def.spatial, position) {
                                play_spatial(engine, sound_data, spatial_def, pos, &event_def.bus, instance_id)
                            } else {
                                // Non-spatial: route directly to bus
                                let result = if let Some(bus_handle) = engine.mixer.buses.get_mut(&event_def.bus) {
                                    bus_handle.play(sound_data)
                                } else {
                                    warn!(
                                        "PlayEvent '{}' — bus '{}' not found, routing to MainTrack",
                                        event_name, event_def.bus
                                    );
                                    engine.manager.play(sound_data)
                                };
                                result.map_err(|e| format!("{:?}", e))
                            };

                            match play_result {
                                Ok(sound_handle) => {
                                    // Track the instance
                                    engine.instances.sounds.insert(
                                        instance_id,
                                        SoundInstance {
                                            handle: sound_handle,
                                            event_name: event_name.clone(),
                                        },
                                    );
                                    engine
                                        .instances.by_event
                                        .entry(event_name.clone())
                                        .or_default()
                                        .push(instance_id);

                                    // Update event play state
                                    let state = engine.instances.event_state.entry(event_name.clone()).or_insert(EventPlayState {
                                        active_count: 0,
                                        last_played: 0.0,
                                        last_variant_index: None,
                                    });
                                    state.active_count += 1;
                                    state.last_played = now;

                                    // Track event→bus mapping for ducking evaluation
                                    engine.mixer.event_bus_map.insert(event_name.clone(), event_def.bus.clone());

                                    let spatial_tag = if event_def.spatial.is_some() { " [spatial]" } else { "" };
                                    trace!(
                                        "PlayEvent '{}' on bus '{}'{} (instance {:?}, vol={:.1}dB, pitch={:.3})",
                                        event_name, event_def.bus, spatial_tag, instance_id, final_volume_db, final_pitch,
                                    );

                                    // ─── Play layers ───
                                    // For spatial events, layers play on the spatial track.
                                    // For non-spatial events, layers play on the bus.
                                    if !event_def.layers.is_empty() {
                                        let mut layer_instances = Vec::new();
                                        for layer_def in &event_def.layers {
                                            let layer_path = event_registry.resolve_event_file(&layer_def.file, &event_name);
                                            let layer_data = event_registry.get_audio_data(&layer_path, &audio_assets, &asset_server);
                                            if let Some(data) = layer_data {
                                                let layer_vol = resolve_binding(&layer_def.volume, &engine.parameters);
                                                let layer_pitch = layer_def.pitch.as_ref()
                                                    .map(|b| resolve_binding(b, &engine.parameters))
                                                    .unwrap_or(1.0);

                                                let mut data = data.volume(Decibels(layer_vol as f32))
                                                    .playback_rate(PlaybackRate(layer_pitch));

                                                if layer_def.looping {
                                                    data = data.loop_region(..);
                                                }

                                                // Play layers on spatial track if spatial, otherwise on bus
                                                let play_result = if let Some(spatial_handle) = engine.instances.spatial.get_mut(&instance_id) {
                                                    spatial_handle.play(data).map_err(|e| format!("{:?}", e))
                                                } else if let Some(bus_handle) = engine.mixer.buses.get_mut(&event_def.bus) {
                                                    bus_handle.play(data).map_err(|e| format!("{:?}", e))
                                                } else {
                                                    engine.manager.play(data).map_err(|e| format!("{:?}", e))
                                                };

                                                match play_result {
                                                    Ok(handle) => {
                                                        let (param_name, vol_map, pitch_map) = extract_layer_mappings(
                                                            &layer_def.volume,
                                                            layer_def.pitch.as_ref(),
                                                        );
                                                        layer_instances.push(LayerInstance {
                                                            handle,
                                                            param_name,
                                                            volume_mapping: vol_map,
                                                            pitch_mapping: pitch_map,
                                                        });
                                                    }
                                                    Err(e) => warn!("Failed to play layer '{}': {}", layer_def.file, e),
                                                }
                                            }
                                        }
                                        if !layer_instances.is_empty() {
                                            trace!("PlayEvent '{}' — started {} layers", event_name, layer_instances.len());
                                            engine.instances.layers.insert(instance_id, layer_instances);
                                        }
                                    }

                                }
                                Err(e) => {
                                    warn!("Failed to play '{}': {}", event_name, e);
                                }
                            }
                        }
                        None => {
                            // Warning already logged by get_audio_data
                        }
                    }
                }
            }
            DirectorCommand::StopEvent { event_name, fade } => {
                if let Some(ref mut engine) = engine {
                    let tween = Tween {
                        duration: Duration::from_secs_f64(fade),
                        ..Default::default()
                    };
                    let ids: Vec<_> = engine.instances.by_event
                        .get(&event_name)
                        .map(|v| v.clone())
                        .unwrap_or_default();
                    for id in ids {
                        engine.instances.stop_and_remove(id, tween);
                    }
                }
            }
            DirectorCommand::StopInstance { instance_id, fade } => {
                if let Some(ref mut engine) = engine {
                    let tween = Tween {
                        duration: Duration::from_secs_f64(fade),
                        ..Default::default()
                    };
                    engine.instances.stop_and_remove(instance_id, tween);
                }
            }
            DirectorCommand::SetInstanceVolume {
                instance_id,
                volume,
                fade,
            } => {
                if let Some(ref mut engine) = engine {
                    let tween = Tween {
                        duration: Duration::from_secs_f64(fade),
                        ..Default::default()
                    };
                    if let Some(instance) = engine.instances.sounds.get_mut(&instance_id) {
                        instance.handle.set_volume(Decibels(volume as f32), tween);
                    }
                }
            }
            DirectorCommand::SetInstancePitch { instance_id, pitch } => {
                if let Some(ref mut engine) = engine {
                    if let Some(instance) = engine.instances.sounds.get_mut(&instance_id) {
                        instance
                            .handle
                            .set_playback_rate(PlaybackRate(pitch), Tween::default());
                    }
                }
            }
            DirectorCommand::PauseAll { fade } => {
                let tween = Tween {
                    duration: Duration::from_secs_f64(fade),
                    ..Default::default()
                };
                if let Some(ref mut engine) = engine {
                    // Pause all sub buses. This stops audio flowing into send
                    // buses (reverb, delay) as well — their tails will naturally
                    // decay. SendTrackHandle doesn't support pause/resume; Kira
                    // only exposes set_volume on sends.
                    for bus in engine.mixer.buses.values_mut() {
                        bus.pause(tween);
                    }
                    // The Kira music clock freezes when the fade completes —
                    // the same moment the stems stop advancing.
                    engine.schedule_music_clock_pause(fade);
                }
                // Freeze the beat clock (cue evaluation stops immediately)
                music_state.paused = true;
            }
            DirectorCommand::ResumeAll { fade } => {
                let tween = Tween {
                    duration: Duration::from_secs_f64(fade),
                    ..Default::default()
                };
                if let Some(ref mut engine) = engine {
                    // Resume all sub buses. Sends don't need explicit resume —
                    // they'll start receiving audio again as soon as sub buses
                    // are unpaused.
                    for bus in engine.mixer.buses.values_mut() {
                        bus.resume(tween);
                    }
                    engine.resume_music_clock();
                }
                music_state.paused = false;
            }
            DirectorCommand::PauseBus { bus, fade } => {
                if let Some(ref mut engine) = engine {
                    let tween = Tween {
                        duration: Duration::from_secs_f64(fade),
                        ..Default::default()
                    };
                    if let Some(bus_handle) = engine.mixer.buses.get_mut(&bus) {
                        bus_handle.pause(tween);
                    } else {
                        warn!("PauseBus: unknown bus '{}'", bus);
                    }
                }
                // If the music bus is being paused, freeze the clock too.
                // The bus name is stored on the MusicStateMachine.
                if music_state.music_bus.as_deref() == Some(&bus) {
                    music_state.paused = true;
                    if let Some(ref mut engine) = engine {
                        // The Kira music clock freezes when the fade
                        // completes — when the stems stop advancing.
                        engine.schedule_music_clock_pause(fade);
                    }
                }
            }
            DirectorCommand::ResumeBus { bus, fade } => {
                if let Some(ref mut engine) = engine {
                    let tween = Tween {
                        duration: Duration::from_secs_f64(fade),
                        ..Default::default()
                    };
                    if let Some(bus_handle) = engine.mixer.buses.get_mut(&bus) {
                        bus_handle.resume(tween);
                    } else {
                        warn!("ResumeBus: unknown bus '{}'", bus);
                    }
                }
                // If the music bus is being resumed, unfreeze the clock.
                if music_state.music_bus.as_deref() == Some(&bus) {
                    music_state.paused = false;
                    if let Some(ref mut engine) = engine {
                        engine.resume_music_clock();
                    }
                }
            }
            DirectorCommand::PauseInstance { instance_id, fade } => {
                if let Some(ref mut engine) = engine {
                    let tween = Tween {
                        duration: Duration::from_secs_f64(fade),
                        ..Default::default()
                    };
                    if let Some(instance) = engine.instances.sounds.get_mut(&instance_id) {
                        instance.handle.pause(tween);
                    }
                }
            }
            DirectorCommand::ResumeInstance { instance_id, fade } => {
                if let Some(ref mut engine) = engine {
                    let tween = Tween {
                        duration: Duration::from_secs_f64(fade),
                        ..Default::default()
                    };
                    if let Some(instance) = engine.instances.sounds.get_mut(&instance_id) {
                        instance.handle.resume(tween);
                    }
                }
            }
            DirectorCommand::TransitionMusicTo { mode } => {
                // Recursion guard: prevent feedback loops
                if music_state.transition_triggered_this_frame {
                    warn!(
                        "TransitionMusicTo('{}') blocked — a music transition was already \
                         processed this frame. This prevents feedback loops. The command \
                         will be re-queued for next frame.",
                        mode
                    );
                    // FIX: Push to requeue vec instead of re-locking director.commands
                    requeue.push(DirectorCommand::TransitionMusicTo { mode });
                    continue;
                }

                music_state.transition_triggered_this_frame = true;

                // FIX: Always set on the state machine (works in headless mode).
                // process_music_commands reads this, not engine.pending_music_mode.
                music_state.pending_mode = Some(mode.clone());

                if let Some(ref mut engine) = engine {
                    engine.pending_music_mode = Some(mode);
                }
            }
            DirectorCommand::SetEffectParam {
                bus,
                effect,
                param,
                value,
                fade,
            } => {
                if let Some(ref mut engine) = engine {
                    let tween = Tween {
                        duration: Duration::from_secs_f64(fade),
                        ..Default::default()
                    };
                    if !engine.mixer.set_effect_param(&bus, &effect, &param, value, tween) {
                        warn!(
                            "SetEffectParam: could not set '{}' on effect '{}' of bus '{}'. \
                             Either the bus/effect doesn't exist, the effect was registered \
                             without a handle, or the parameter name is not recognized.",
                            param, effect, bus
                        );
                    }
                }
            }
            DirectorCommand::BypassEffect { bus, effect, bypassed } => {
                if let Some(ref mut engine) = engine {
                    if !engine.mixer.set_effect_bypass(&bus, &effect, bypassed) {
                        warn!(
                            "BypassEffect: could not {} effect '{}' on bus '{}'. \
                             Either the bus/effect doesn't exist or was not registered.",
                            if bypassed { "bypass" } else { "enable" },
                            effect, bus
                        );
                    }
                }
            }
            DirectorCommand::ActivateSnapshot { name } => {
                if let Some(ref mut engine) = engine {
                    engine.snapshots.pending_activations.push(name);
                }
            }
            DirectorCommand::DeactivateSnapshot { name } => {
                if let Some(ref mut engine) = engine {
                    engine.snapshots.pending_deactivations.push(name);
                }
            }
            DirectorCommand::TriggerInterrupt { name } => {
                // Look up the interrupt in the current arrangement
                let arrangement = music_state.arrangement.as_ref()
                    .and_then(|h| arrangements.get(h));

                if let Some(arrangement) = arrangement {
                    if let Some(interrupt_def) = arrangement.interrupts.get(&name) {
                        // Resolve the target segment from the interrupt
                        let params = if interrupt_def.force_condition.is_empty() {
                            music_state.parameters.clone()
                        } else {
                            // Use forced conditions for pool resolution
                            let mut p = music_state.parameters.clone();
                            for (k, (min, _max)) in &interrupt_def.force_condition {
                                // Set param to midpoint of forced range so pool conditions pass
                                p.insert(k.clone(), (min + _max) / 2.0);
                            }
                            p
                        };

                        let mut pool_picks = music_state.pool_last_picks.clone();
                        let target_segment = match &interrupt_def.target {
                            crate::music::config::SegmentRef::Segment(s) => Some(s.clone()),
                            crate::music::config::SegmentRef::Pool(pool_name) => {
                                // Resolve pool using the same logic as flow rules
                                if let Some(pool) = arrangement.pools.get(pool_name) {
                                    let eligible: Vec<(usize, &crate::music::config::PoolEntry)> = pool
                                        .entries.iter().enumerate()
                                        .filter(|(_, entry)| {
                                            entry.conditions.iter().all(|(param, (min, max))| {
                                                params.get(param).map(|v| v >= min && v <= max).unwrap_or(false)
                                            })
                                        })
                                        .collect();
                                    if let Some((idx, entry)) = eligible.first() {
                                        pool_picks.insert(pool_name.clone(), *idx);
                                        Some(entry.segment.clone())
                                    } else {
                                        pool.entries.first().map(|e| e.segment.clone())
                                    }
                                } else {
                                    None
                                }
                            }
                            crate::music::config::SegmentRef::Stop => None,
                        };

                        if let Some(target) = target_segment {
                            music_state.pool_last_picks = pool_picks;
                            music_state.pending_transition = Some(PendingTransition {
                                target_segment: target.clone(),
                                target_ref: Some(interrupt_def.target.clone()),
                                exit_at: interrupt_def.exit_at,
                                crossfade_beats: interrupt_def.crossfade_beats,
                                stinger: interrupt_def.stinger.clone(),
                                target_mode: None,
                                target_arrangement: None,
                                stop: false,
                            });
                            info!(
                                "Music interrupt '{}' triggered → segment '{}' (exit_at: {:?})",
                                name, target, interrupt_def.exit_at
                            );
                        } else {
                            warn!("TriggerInterrupt('{}') — could not resolve target segment", name);
                        }
                    } else {
                        warn!(
                            "TriggerInterrupt('{}') — no such interrupt in current arrangement. Available: {:?}",
                            name,
                            arrangement.interrupts.keys().collect::<Vec<_>>()
                        );
                    }
                } else {
                    warn!("TriggerInterrupt('{}') — no active arrangement", name);
                }
            }
            DirectorCommand::SetInstancePosition { instance_id, position } => {
                if let Some(ref mut engine) = engine {
                    if let Some(spatial_handle) = engine.instances.spatial.get_mut(&instance_id) {
                        spatial_handle.set_position(vec3_to_mint(position), Tween::default());
                    }
                }
            }
            DirectorCommand::SeekInstance { instance_id, position } => {
                if let Some(ref mut engine) = engine {
                    if let Some(instance) = engine.instances.sounds.get_mut(&instance_id) {
                        instance.handle.seek_to(position);
                    }
                }
            }
            DirectorCommand::StopAll { fade } => {
                if let Some(ref mut engine) = engine {
                    let tween = Tween {
                        duration: Duration::from_secs_f64(fade),
                        ..Default::default()
                    };
                    // Stop all SFX instances
                    let all_ids: Vec<_> = engine.instances.sounds.keys().copied().collect();
                    for id in all_ids {
                        engine.instances.stop_and_remove(id, tween);
                    }
                    // Stop all music stems
                    engine.stems.stop_all(tween);
                }
                music_state.playing = false;
                music_state.paused = false;
                info!("StopAll: all audio stopped with {:.2}s fade", fade);
            }
            DirectorCommand::ClearStemCache => {
                if let Some(ref mut engine) = engine {
                    engine.stems.clear_cache();
                }
            }
            DirectorCommand::ClearEventCache => {
                event_registry.clear_audio_cache();
            }
            DirectorCommand::UnloadStems { modes } => {
                if let Some(ref mut engine) = engine {
                    let transitions = transitions_handle.as_ref()
                        .and_then(|h| transitions_assets.get(&h.0));
                    if let Some(transitions) = transitions {
                        let mut paths = Vec::new();
                        for mode in &modes {
                            let Some(mode_def) = transitions.modes.get(mode) else {
                                warn!("UnloadStems: unknown mode '{}'", mode);
                                continue;
                            };
                            let Some(arr_path) = &mode_def.arrangement else { continue };
                            let arr_handle: Handle<Arrangement> = asset_server.load(arr_path.clone());
                            let Some(arrangement) = arrangements.get(&arr_handle) else {
                                trace!("UnloadStems: arrangement for mode '{}' not loaded, skipping", mode);
                                continue;
                            };
                            for seg_def in arrangement.segments.values() {
                                for stem_def in seg_def.stems.values() {
                                    paths.push(arrangement.resolve_stem_path(&stem_def.file));
                                }
                            }
                        }
                        engine.stems.unload_paths(&paths);
                    } else {
                        warn!("UnloadStems: music transitions not loaded");
                    }
                }
            }
            DirectorCommand::UnloadEvents { events } => {
                event_registry.unload_events(&events, &event_assets);
            }
            DirectorCommand::PreloadStems { modes } => {
                if let Some(ref mut engine) = engine {
                    let transitions = transitions_handle.as_ref()
                        .and_then(|h| transitions_assets.get(&h.0));
                    if let Some(transitions) = transitions {
                        let mut count = 0;
                        let mut pending_modes = Vec::new();
                        for mode in &modes {
                            let Some(mode_def) = transitions.modes.get(mode) else {
                                warn!("PreloadStems: unknown mode '{}'", mode);
                                continue;
                            };
                            let Some(arr_path) = &mode_def.arrangement else { continue };
                            let arr_handle: Handle<Arrangement> = asset_server.load(arr_path.clone());
                            let Some(arrangement) = arrangements.get(&arr_handle) else {
                                // Arrangement RON still loading — keep the handle alive
                                // and retry next frame.
                                engine.stems.pending_arrangement_handles.push(arr_handle);
                                pending_modes.push(mode.clone());
                                continue;
                            };
                            for seg_def in arrangement.segments.values() {
                                for stem_def in seg_def.stems.values() {
                                    let path = arrangement.resolve_stem_path(&stem_def.file);
                                    engine.stems.preload(&path, &asset_server);
                                    count += 1;
                                }
                            }
                        }
                        if count > 0 {
                            info!("Preloading {} stem files for {} mode(s)", count, modes.len());
                        }
                        if !pending_modes.is_empty() {
                            trace!("PreloadStems: {} mode(s) waiting on arrangement load, retrying next frame", pending_modes.len());
                            requeue.push(DirectorCommand::PreloadStems { modes: pending_modes });
                        }
                    } else {
                        // Transitions not loaded yet — retry next frame.
                        requeue.push(DirectorCommand::PreloadStems { modes });
                    }
                }
            }
        }
    }

    // Re-queue deferred commands (after lock is released)
    if !requeue.is_empty() {
        let mut lock = director.commands.write();
        for cmd in requeue {
            lock.push_back(cmd);
        }
    }
}

/// Create a Kira SpatialTrackHandle as a child of the event's bus, then play
/// the sound on it. The spatial track handle is stored in engine.instances.spatial
/// so it stays alive (dropping it would remove the Kira track).
fn play_spatial(
    engine: &mut AudioEngine,
    sound_data: kira::sound::static_sound::StaticSoundData,
    spatial_def: &SpatialDef,
    position: bevy::math::Vec3,
    bus_name: &str,
    instance_id: crate::director::SoundInstanceId,
) -> Result<kira::sound::static_sound::StaticSoundHandle, String> {
    use kira::track::{SpatialTrackBuilder, SpatialTrackDistances};

    let listener_id = engine.instances.listener.as_ref()
        .map(|h| h.id())
        .ok_or_else(|| {
            "No AudioListener entity in scene — spatial sounds require an entity with the \
             AudioListener component (typically your camera). The sound will not be spatialized."
                .to_string()
        })?;

    let builder = SpatialTrackBuilder::new()
        .distances(SpatialTrackDistances {
            min_distance: spatial_def.min_distance as f32,
            max_distance: spatial_def.max_distance as f32,
        })
        .attenuation_function(spatial_def.rolloff.to_easing())
        .spatialization_strength(spatial_def.spatialization_strength)
        .persist_until_sounds_finish(true);

    let mint_pos = vec3_to_mint(position);

    let mut spatial_handle = if let Some(bus_handle) = engine.mixer.buses.get_mut(bus_name) {
        bus_handle.add_spatial_sub_track(listener_id, mint_pos, builder)
    } else {
        engine.manager.add_spatial_sub_track(listener_id, mint_pos, builder)
    }.map_err(|e| format!("{:?}", e))?;

    let sound_handle = spatial_handle.play(sound_data)
        .map_err(|e| format!("{:?}", e))?;

    // Store the spatial handle — it MUST stay alive while the sound plays
    engine.instances.spatial.insert(instance_id, spatial_handle);

    Ok(sound_handle)
}

/// Select a playlist variant index based on the playlist mode and event state.
fn select_playlist_variant(
    event_name: &str,
    sounds: &[crate::events::config::SoundRef],
    mode: &PlaylistMode,
    event_state: &mut std::collections::HashMap<String, EventPlayState>,
) -> usize {
    use rand::RngExt;

    let count = sounds.len();
    if count <= 1 {
        return 0;
    }

    let state = event_state.entry(event_name.to_string()).or_insert(EventPlayState {
        active_count: 0,
        last_played: 0.0,
        last_variant_index: None,
    });

    let index = match mode {
        PlaylistMode::Sequential => {
            state.last_variant_index.map(|i| (i + 1) % count).unwrap_or(0)
        }
        PlaylistMode::RandomNoRepeat => {
            let mut rng = rand::rng();
            let last = state.last_variant_index;
            loop {
                let pick = rng.random_range(0..count);
                if Some(pick) != last || count == 1 {
                    break pick;
                }
            }
        }
        PlaylistMode::Shuffle => {
            let mut rng = rand::rng();
            rng.random_range(0..count)
        }
        PlaylistMode::WeightedRandom => {
            let mut rng = rand::rng();
            let total_weight: f64 = sounds.iter()
                .map(|s| s.weight.unwrap_or(1.0))
                .sum();
            if total_weight <= 0.0 {
                return 0;
            }
            let mut roll = rng.random_range(0.0..total_weight);
            for (i, sound) in sounds.iter().enumerate() {
                roll -= sound.weight.unwrap_or(1.0);
                if roll <= 0.0 {
                    return { state.last_variant_index = Some(i); i };
                }
            }
            // Fallback (floating point edge case)
            count - 1
        }
    };

    state.last_variant_index = Some(index);
    index
}

/// Resolve a ParamBinding to a concrete value given current parameters.
fn resolve_binding(binding: &ParamBinding, parameters: &std::collections::HashMap<String, f64>) -> f64 {
    match binding {
        ParamBinding::Fixed(val) => *val,
        ParamBinding::Param(param_name, mapping) => {
            let param_val = parameters.get(param_name).copied().unwrap_or(mapping.input.0);
            map_value(param_val, mapping)
        }
    }
}

/// Map a value through a MappingDef: normalize to [0,1], apply curve, scale to output range.
fn map_value(value: f64, mapping: &MappingDef) -> f64 {
    let t = if (mapping.input.1 - mapping.input.0).abs() < f64::EPSILON {
        0.0
    } else {
        ((value - mapping.input.0) / (mapping.input.1 - mapping.input.0)).clamp(0.0, 1.0)
    };
    let curved = mapping.curve.apply(t);
    mapping.output.0 + curved * (mapping.output.1 - mapping.output.0)
}

/// Extract parameter name and mapping info from layer bindings for runtime updates.
fn extract_layer_mappings(
    volume: &ParamBinding,
    pitch: Option<&ParamBinding>,
) -> (Option<String>, Option<MappingDef>, Option<MappingDef>) {
    let (param_name, vol_map) = match volume {
        ParamBinding::Fixed(_) => (None, None),
        ParamBinding::Param(name, mapping) => (Some(name.clone()), Some(mapping.clone())),
    };
    let pitch_map = pitch.and_then(|p| match p {
        ParamBinding::Fixed(_) => None,
        ParamBinding::Param(_, mapping) => Some(mapping.clone()),
    });
    // If pitch has a param but volume doesn't, use the pitch param name
    let param_name = param_name.or_else(|| {
        pitch.and_then(|p| match p {
            ParamBinding::Param(name, _) => Some(name.clone()),
            _ => None,
        })
    });
    (param_name, vol_map, pitch_map)
}

/// Apply variance to a base value: base + random(variance.0, variance.1).
/// If variance range is zero, returns base directly (no RNG call).
fn randomize_variance(param: &VarianceParam) -> f64 {
    let (lo, hi) = param.variance;
    if (hi - lo).abs() < f64::EPSILON {
        return param.base + lo;
    }
    use rand::RngExt;
    let mut rng = rand::rng();
    param.base + rng.random_range(lo..=hi)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::config::{VarianceParam, ParamBinding, MappingDef, CurveType, PlaylistMode};

    /// Helper to build a linear MappingDef.
    fn linear_mapping(input: (f64, f64), output: (f64, f64)) -> MappingDef {
        MappingDef { input, output, curve: CurveType::Linear }
    }

    // ─── map_value (linear) ───

    #[test]
    fn map_value_identity() {
        let m = linear_mapping((0.0, 1.0), (0.0, 1.0));
        assert!((map_value(0.5, &m) - 0.5).abs() < 1e-10);
    }

    #[test]
    fn map_value_scales() {
        let m = linear_mapping((0.0, 100.0), (0.0, 10.0));
        assert!((map_value(50.0, &m) - 5.0).abs() < 1e-10);
    }

    #[test]
    fn map_value_clamps_above() {
        let m = linear_mapping((0.0, 100.0), (0.0, 10.0));
        assert!((map_value(200.0, &m) - 10.0).abs() < 1e-10);
    }

    #[test]
    fn map_value_clamps_below() {
        let m = linear_mapping((0.0, 100.0), (0.0, 10.0));
        assert!((map_value(-50.0, &m) - 0.0).abs() < 1e-10);
    }

    #[test]
    fn map_value_degenerate_input() {
        let m = linear_mapping((5.0, 5.0), (0.0, 10.0));
        assert!((map_value(5.0, &m) - 0.0).abs() < 1e-10);
    }

    #[test]
    fn map_value_inverted_output() {
        let m = linear_mapping((0.0, 100.0), (10.0, 0.0));
        assert!((map_value(100.0, &m) - 0.0).abs() < 1e-10);
    }

    // ─── CurveType::apply ───

    #[test]
    fn curve_linear_passthrough() {
        assert!((CurveType::Linear.apply(0.5) - 0.5).abs() < 1e-10);
    }

    #[test]
    fn curve_scurve_endpoints() {
        assert!((CurveType::SCurve.apply(0.0)).abs() < 1e-10);
        assert!((CurveType::SCurve.apply(1.0) - 1.0).abs() < 1e-10);
    }

    #[test]
    fn curve_scurve_midpoint() {
        // Smoothstep at 0.5 = 3*0.25 - 2*0.125 = 0.5
        assert!((CurveType::SCurve.apply(0.5) - 0.5).abs() < 1e-10);
    }

    #[test]
    fn curve_logarithmic_midpoint_above_linear() {
        // log curve rises fast then flattens → at t=0.5 should be > 0.5
        let v = CurveType::Logarithmic.apply(0.5);
        assert!(v > 0.5, "logarithmic at 0.5 should be > 0.5, got {}", v);
    }

    #[test]
    fn curve_exponential_midpoint_below_linear() {
        // exp curve rises slow then fast → at t=0.5 should be < 0.5
        let v = CurveType::Exponential.apply(0.5);
        assert!(v < 0.5, "exponential at 0.5 should be < 0.5, got {}", v);
    }

    #[test]
    fn curve_custom_square() {
        // Custom(2.0) = t^2
        assert!((CurveType::Custom(2.0).apply(0.5) - 0.25).abs() < 1e-10);
    }

    #[test]
    fn curve_custom_invalid_exponent_falls_back() {
        // Non-positive exponent → treated as 1.0 (linear)
        assert!((CurveType::Custom(0.0).apply(0.5) - 0.5).abs() < 1e-10);
        assert!((CurveType::Custom(-1.0).apply(0.5) - 0.5).abs() < 1e-10);
    }

    #[test]
    fn map_value_with_scurve() {
        let m = MappingDef {
            input: (0.0, 1.0),
            output: (0.0, 100.0),
            curve: CurveType::SCurve,
        };
        // At t=0.5, SCurve gives 0.5 → output 50.0
        assert!((map_value(0.5, &m) - 50.0).abs() < 1e-10);
        // At t=0.25, SCurve gives 3*0.0625 - 2*0.015625 = 0.15625 → 15.625
        assert!((map_value(0.25, &m) - 15.625).abs() < 1e-10);
    }

    // ─── resolve_binding ───

    #[test]
    fn resolve_binding_fixed() {
        let binding = ParamBinding::Fixed(-6.0);
        let params = std::collections::HashMap::new();
        assert!((resolve_binding(&binding, &params) - (-6.0)).abs() < 1e-10);
    }

    #[test]
    fn resolve_binding_param_present() {
        let binding = ParamBinding::Param(
            "intensity".to_string(),
            linear_mapping((0.0, 1.0), (-80.0, 0.0)),
        );
        let mut params = std::collections::HashMap::new();
        params.insert("intensity".to_string(), 0.5);
        // 0.5 → t=0.5 → -80 + 0.5 * 80 = -40
        assert!((resolve_binding(&binding, &params) - (-40.0)).abs() < 1e-10);
    }

    #[test]
    fn resolve_binding_param_missing_uses_input_min() {
        let binding = ParamBinding::Param(
            "missing".to_string(),
            linear_mapping((0.0, 1.0), (-80.0, 0.0)),
        );
        let params = std::collections::HashMap::new();
        // Missing param → uses input.0 = 0.0 → t=0.0 → output.0 = -80.0
        assert!((resolve_binding(&binding, &params) - (-80.0)).abs() < 1e-10);
    }

    // ─── extract_layer_mappings ───

    #[test]
    fn extract_layer_mappings_fixed_volume() {
        let vol = ParamBinding::Fixed(-6.0);
        let (param, vol_map, pitch_map) = extract_layer_mappings(&vol, None);
        assert!(param.is_none());
        assert!(vol_map.is_none());
        assert!(pitch_map.is_none());
    }

    #[test]
    fn extract_layer_mappings_param_volume() {
        let vol = ParamBinding::Param(
            "mud".to_string(),
            linear_mapping((0.0, 1.0), (-80.0, 0.0)),
        );
        let (param, vol_map, pitch_map) = extract_layer_mappings(&vol, None);
        assert_eq!(param.as_deref(), Some("mud"));
        assert!(vol_map.is_some());
        assert!(pitch_map.is_none());
    }

    #[test]
    fn extract_layer_mappings_pitch_param_fallback() {
        // Volume fixed, pitch has param → param name comes from pitch
        let vol = ParamBinding::Fixed(-6.0);
        let pitch = ParamBinding::Param(
            "speed".to_string(),
            linear_mapping((0.0, 1.0), (0.8, 1.2)),
        );
        let (param, vol_map, pitch_map) = extract_layer_mappings(&vol, Some(&pitch));
        assert_eq!(param.as_deref(), Some("speed"));
        assert!(vol_map.is_none());
        assert!(pitch_map.is_some());
    }

    // ─── randomize_variance ───

    #[test]
    fn randomize_variance_zero_range() {
        let param = VarianceParam { base: -6.0, variance: (0.0, 0.0) };
        // With zero variance, result is base + 0.0
        assert!((randomize_variance(&param) - (-6.0)).abs() < 1e-10);
    }

    #[test]
    fn randomize_variance_nonzero_in_range() {
        let param = VarianceParam { base: 0.0, variance: (-1.0, 1.0) };
        // Run multiple times to check bounds
        for _ in 0..100 {
            let val = randomize_variance(&param);
            assert!(val >= -1.0 && val <= 1.0, "variance out of range: {}", val);
        }
    }

    // ─── select_playlist_variant ───

    use crate::events::config::SoundRef;

    fn make_sounds(n: usize) -> Vec<SoundRef> {
        (0..n).map(|i| SoundRef { file: format!("sound_{i}.ogg"), weight: None }).collect()
    }

    fn make_weighted_sounds(weights: &[f64]) -> Vec<SoundRef> {
        weights.iter().map(|&w| SoundRef { file: "s.ogg".to_string(), weight: Some(w) }).collect()
    }

    #[test]
    fn select_sequential_cycles() {
        let sounds = make_sounds(3);
        let mut state = std::collections::HashMap::new();
        let indices: Vec<usize> = (0..6)
            .map(|_| select_playlist_variant("test", &sounds, &PlaylistMode::Sequential, &mut state))
            .collect();
        assert_eq!(indices, vec![0, 1, 2, 0, 1, 2]);
    }

    #[test]
    fn select_single_sound_always_zero() {
        let sounds = make_sounds(1);
        let mut state = std::collections::HashMap::new();
        for _ in 0..10 {
            assert_eq!(select_playlist_variant("test", &sounds, &PlaylistMode::RandomNoRepeat, &mut state), 0);
        }
    }

    #[test]
    fn select_random_no_repeat_never_consecutive() {
        let sounds = make_sounds(5);
        let mut state = std::collections::HashMap::new();
        let mut prev = None;
        for _ in 0..100 {
            let idx = select_playlist_variant("test", &sounds, &PlaylistMode::RandomNoRepeat, &mut state);
            assert!(idx < 5);
            if let Some(p) = prev {
                assert_ne!(idx, p, "RandomNoRepeat produced consecutive duplicate");
            }
            prev = Some(idx);
        }
    }

    #[test]
    fn select_shuffle_in_bounds() {
        let sounds = make_sounds(4);
        let mut state = std::collections::HashMap::new();
        for _ in 0..100 {
            let idx = select_playlist_variant("test", &sounds, &PlaylistMode::Shuffle, &mut state);
            assert!(idx < 4);
        }
    }

    #[test]
    fn select_weighted_random_respects_weights() {
        // Sound 0 has weight 0, sound 1 has weight 100 — should always pick 1
        let sounds = make_weighted_sounds(&[0.0, 100.0]);
        let mut state = std::collections::HashMap::new();
        for _ in 0..50 {
            let idx = select_playlist_variant("test", &sounds, &PlaylistMode::WeightedRandom, &mut state);
            assert_eq!(idx, 1, "zero-weight sound should never be picked");
        }
    }

    #[test]
    fn select_weighted_random_in_bounds() {
        let sounds = make_weighted_sounds(&[1.0, 2.0, 3.0]);
        let mut state = std::collections::HashMap::new();
        for _ in 0..100 {
            let idx = select_playlist_variant("test", &sounds, &PlaylistMode::WeightedRandom, &mut state);
            assert!(idx < 3);
        }
    }
}

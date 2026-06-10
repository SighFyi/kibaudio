use bevy::prelude::*;
use kira::track::{TrackBuilder, SendTrackBuilder};
use kira::Decibels;
use std::collections::HashMap;

use super::config::MixerConfig;
use crate::effects::config::EffectDef;
use crate::effects::registry::{EffectHandle, EffectRegistry};
use crate::engine::AudioEngine;

/// Handle to the loaded mixer.ron asset
#[derive(Resource)]
pub struct MixerHandle(pub Handle<MixerConfig>);

/// Kick off loading the mixer config at startup.
/// Path is configurable via `AudioConfig::mixer_path`.
pub(crate) fn load_mixer_config(
    mut commands: Commands,
    asset_server: Res<AssetServer>,
    config: Res<crate::plugin::AudioConfig>,
) {
    let handle = asset_server.load(&config.mixer_path);
    commands.insert_resource(MixerHandle(handle));
}

/// Polls the asset each frame until loaded, then builds the full Kira track hierarchy once.
///
/// Parent/child routing works by calling `parent_handle.add_sub_track(builder)` instead of
/// `manager.add_sub_track(builder)`. This is how Kira establishes the hierarchy — the parent
/// is determined by WHO creates the track, not by a method on the builder.
pub(crate) fn build_mixer_from_config(
    engine: Option<NonSendMut<AudioEngine>>,
    mixer_handle: Option<Res<MixerHandle>>,
    mixer_configs: Res<Assets<MixerConfig>>,
    effect_registry: Res<EffectRegistry>,
    mut built: Local<bool>,
) {
    if *built {
        return;
    }
    let Some(mut engine) = engine else { return };
    let Some(handle) = mixer_handle else { return };
    let Some(config) = mixer_configs.get(&handle.0) else { return };

    // 1. Create send buses first (reverb, delay, etc.) — other tracks reference these
    for (name, send_def) in &config.sends {
        let mut builder = SendTrackBuilder::new();
        let mut handles: HashMap<String, Box<dyn EffectHandle>> = HashMap::new();
        let mut default_params: HashMap<String, HashMap<String, f64>> = HashMap::new();

        for effect in &send_def.effects {
            let effect_handle = apply_effect_to_send(effect, &effect_registry, &mut builder);
            capture_default_params(effect, &mut default_params);
            if let Some(h) = effect_handle {
                handles.insert(effect.name.clone(), h);
            }
        }

        match engine.manager.add_send_track(builder) {
            Ok(track_handle) => {
                engine.mixer.send_buses.insert(name.clone(), track_handle);
                if !handles.is_empty() {
                    engine.mixer.send_effect_handles.insert(name.clone(), handles);
                }
                if !default_params.is_empty() {
                    engine.mixer.default_effect_params.insert(name.clone(), default_params);
                }
            }
            Err(e) => error!("Failed to create send bus '{}': {}", name, e),
        }
    }

    // 2. Flatten nested bus hierarchy and validate references
    let flat_buses = config.flatten_buses();
    let bus_names: std::collections::HashSet<&str> = flat_buses.keys().map(|s| s.as_str()).collect();
    let send_names: std::collections::HashSet<&str> = config.sends.keys().map(|s| s.as_str()).collect();

    for (bus_name, bus_def) in &flat_buses {
        // Validate send references
        for send_ref in bus_def.sends.keys() {
            if !send_names.contains(send_ref.as_str()) {
                warn!(
                    "Mixer validation: bus '{}' references unknown send '{}'. Available sends: {:?}",
                    bus_name, send_ref, send_names
                );
            }
        }
        // Validate duck targets
        for duck in &bus_def.ducks {
            if !bus_names.contains(duck.target.as_str()) {
                warn!(
                    "Mixer validation: bus '{}' has duck targeting unknown bus '{}'. Available buses: {:?}",
                    bus_name, duck.target, bus_names
                );
            }
        }
    }

    // 3. Create sub buses in dependency order (parents before children)
    let ordered = topological_sort(&flat_buses);
    for name in ordered {
        let bus_def = &flat_buses[&name];
        let mut builder = TrackBuilder::new();

        // Volume — store default for snapshot revert
        let default_volume = bus_def.volume.unwrap_or(0.0);
        engine.mixer.default_volumes.insert(name.clone(), default_volume);
        builder = builder.volume(Decibels(default_volume as f32));

        // Effects chain — looked up in the registry by name
        let mut handles: HashMap<String, Box<dyn EffectHandle>> = HashMap::new();
        let mut default_params: HashMap<String, HashMap<String, f64>> = HashMap::new();

        for effect in &bus_def.effects {
            let effect_handle = apply_effect_to_track(effect, &effect_registry, &mut builder);
            capture_default_params(effect, &mut default_params);
            if let Some(h) = effect_handle {
                handles.insert(effect.name.clone(), h);
            }
        }

        // Wire sends
        for (send_name, vol) in &bus_def.sends {
            if let Some(send_handle) = engine.mixer.send_buses.get(send_name) {
                builder = builder.with_send(send_handle, Decibels(*vol as f32));
            } else {
                warn!("Bus '{}' references unknown send '{}'", name, send_name);
            }
        }

        // Parent routing: Kira determines hierarchy by WHO calls add_sub_track.
        // If this bus has a parent, add it to the parent handle.
        // If not, add it to the AudioManager (routes to MainTrack).
        let result = if let Some(parent_name) = &bus_def.parent {
            if let Some(parent_handle) = engine.mixer.buses.get_mut(parent_name) {
                parent_handle.add_sub_track(builder)
            } else {
                error!(
                    "Bus '{}' references unknown parent '{}' — routing to root instead. \
                     This is likely a typo in mixer.ron. Available buses: {:?}",
                    name,
                    parent_name,
                    engine.mixer.buses.keys().collect::<Vec<_>>()
                );
                engine.manager.add_sub_track(builder)
            }
        } else {
            engine.manager.add_sub_track(builder)
        };

        match result {
            Ok(track_handle) => {
                engine.mixer.buses.insert(name.clone(), track_handle);
                if !handles.is_empty() {
                    engine.mixer.effect_handles.insert(name.clone(), handles);
                }
                if !default_params.is_empty() {
                    engine.mixer.default_effect_params.insert(name.clone(), default_params);
                }
            }
            Err(e) => error!("Failed to create bus '{}': {}", name, e),
        }
    }

    // 4. Store duck rules from config so the ducking system can evaluate them
    for (bus_name, bus_def) in &flat_buses {
        if !bus_def.ducks.is_empty() {
            engine.mixer.duck_rules.insert(bus_name.clone(), bus_def.ducks.clone());
        }
    }

    // 5. Record the shape we built from, so hot-reload can tell live-applicable
    // changes from structural ones that need a rebuild.
    engine.mixer.built_shape = Some(crate::engine::BuiltMixerShape {
        buses: flat_buses
            .iter()
            .map(|(name, def)| {
                (
                    name.clone(),
                    crate::engine::BuiltBusShape {
                        parent: def.parent.clone(),
                        effects: def.effects.clone(),
                        sends: def.sends.clone(),
                    },
                )
            })
            .collect(),
        sends: config
            .sends
            .iter()
            .map(|(name, def)| (name.clone(), def.effects.clone()))
            .collect(),
    });

    *built = true;
    info!(
        "Audio mixer built: {} buses, {} sends, {} duck sources",
        engine.mixer.buses.len(),
        engine.mixer.send_buses.len(),
        engine.mixer.duck_rules.len(),
    );
}

/// Look up the effect factory by name and apply it to a TrackBuilder.
/// Returns an optional EffectHandle for runtime parameter control.
fn apply_effect_to_track(
    effect: &EffectDef,
    registry: &EffectRegistry,
    builder: &mut TrackBuilder,
) -> Option<Box<dyn EffectHandle>> {
    if let Some(factory) = registry.get(&effect.name) {
        factory.apply_to_track(&effect.params, builder)
    } else {
        warn!(
            "Unknown effect '{}' — not registered in EffectRegistry. \
             Available: {:?}",
            effect.name,
            registry.registered_names()
        );
        None
    }
}

/// Look up the effect factory by name and apply it to a SendTrackBuilder.
/// Returns an optional EffectHandle for runtime parameter control.
fn apply_effect_to_send(
    effect: &EffectDef,
    registry: &EffectRegistry,
    builder: &mut SendTrackBuilder,
) -> Option<Box<dyn EffectHandle>> {
    if let Some(factory) = registry.get(&effect.name) {
        factory.apply_to_send(&effect.params, builder)
    } else {
        warn!(
            "Unknown effect '{}' — not registered in EffectRegistry. \
             Available: {:?}",
            effect.name,
            registry.registered_names()
        );
        None
    }
}

/// Capture the initial float params from an EffectDef into the defaults map.
/// Used for reverting when snapshots deactivate.
fn capture_default_params(
    effect: &EffectDef,
    defaults: &mut HashMap<String, HashMap<String, f64>>,
) {
    let mut params = HashMap::new();
    for (key, value) in effect.params.raw() {
        if let crate::effects::config::ParamValue::Float(v) = value {
            params.insert(key.clone(), *v);
        }
    }
    if !params.is_empty() {
        defaults.insert(effect.name.clone(), params);
    }
}

/// Topological sort so parents are created before children.
/// Detects cycles and logs an error — cyclic buses are skipped.
fn topological_sort(
    buses: &HashMap<String, super::config::BusDef>,
) -> Vec<String> {
    let mut result = Vec::new();
    let mut visited = std::collections::HashSet::new();
    let mut in_stack = std::collections::HashSet::new();

    fn visit(
        name: &str,
        buses: &HashMap<String, super::config::BusDef>,
        visited: &mut std::collections::HashSet<String>,
        in_stack: &mut std::collections::HashSet<String>,
        result: &mut Vec<String>,
    ) {
        if visited.contains(name) {
            return;
        }
        if in_stack.contains(name) {
            error!(
                "Cycle detected in mixer bus hierarchy involving '{}'. \
                 Check parent references in mixer.ron.",
                name
            );
            return;
        }
        in_stack.insert(name.to_string());
        if let Some(def) = buses.get(name) {
            if let Some(parent) = &def.parent {
                visit(parent, buses, visited, in_stack, result);
            }
        }
        in_stack.remove(name);
        visited.insert(name.to_string());
        result.push(name.to_string());
    }

    for name in buses.keys() {
        visit(name, buses, &mut visited, &mut in_stack, &mut result);
    }
    result
}

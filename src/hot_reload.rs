//! Hot-reload support for RON configs and audio files.
//!
//! When Bevy's file watcher is enabled (the `file_watcher` cargo feature on
//! the `bevy` dependency), edits to audio configs are picked up while the
//! game runs:
//!
//! - **Sound events** — changes apply on the next play of the event; newly
//!   referenced audio files are preloaded automatically.
//! - **Audio files** — the decoded cache entry is invalidated; the new audio
//!   is heard on the next play (or next stem start for music).
//! - **Snapshots** — currently-active snapshots re-apply immediately.
//! - **Arrangements** — parameter bindings and flow rules are read live;
//!   stem file changes apply at the next segment boundary.
//! - **Music transitions** — apply on the next mode change.
//! - **Mixer** — bus volumes, float effect parameters, duck rules, and send
//!   levels apply live. Structural changes (buses or effects added, removed,
//!   or reordered; routing changes; non-numeric effect params) log a warning
//!   and require an app restart.
//!
//! Without the file watcher these systems are inert — `AssetEvent::Modified`
//! only fires when an asset is actually replaced.

use bevy::asset::AssetEvent;
use bevy::prelude::*;
use kira::Tween;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::time::Duration;

use crate::audio_bytes::AudioBytes;
use crate::effects::config::ParamValue;
use crate::engine::{AudioEngine, BuiltBusShape, BuiltMixerShape};
use crate::events::config::SoundEvent;
use crate::events::registry::EventRegistry;
use crate::events::systems::EventBookkeeping;
use crate::mixer::config::{DuckDef, MixerConfig};
use crate::mixer::systems::MixerHandle;
use crate::music::config::{Arrangement, MusicTransitions};
use crate::music::registry::ArrangementRegistry;
use crate::snapshots::config::SnapshotDef;
use crate::snapshots::systems::SnapshotRegistry;

/// Fade used when hot-reload adjusts live volumes/params (seconds).
const HOT_RELOAD_FADE_SECS: f64 = 0.3;

/// Reacts to modified config and audio assets, invalidating just enough
/// state that the existing per-frame systems pick the changes up.
pub(crate) fn hot_reload_configs(
    mut engine: Option<NonSendMut<AudioEngine>>,
    mut event_msgs: MessageReader<AssetEvent<SoundEvent>>,
    mut snapshot_msgs: MessageReader<AssetEvent<SnapshotDef>>,
    mut arrangement_msgs: MessageReader<AssetEvent<Arrangement>>,
    mut transition_msgs: MessageReader<AssetEvent<MusicTransitions>>,
    mut bytes_msgs: MessageReader<AssetEvent<AudioBytes>>,
    mut event_registry: ResMut<EventRegistry>,
    mut bookkeeping: ResMut<EventBookkeeping>,
    mut arr_registry: ResMut<ArrangementRegistry>,
    snapshot_registry: Res<SnapshotRegistry>,
) {
    // Event configs: clear bookkeeping so audio preload and validation re-run.
    for msg in event_msgs.read() {
        let AssetEvent::Modified { id } = msg else { continue };
        if let Some(name) = event_registry.name_for_id(*id).map(str::to_string) {
            bookkeeping.audio_queued.remove(&name);
            bookkeeping.validated.remove(&name);
            info!("Hot-reloaded event '{}' — applies on next play", name);
        }
    }

    // Snapshots: if the modified snapshot is currently active, force a re-apply.
    for msg in snapshot_msgs.read() {
        let AssetEvent::Modified { id } = msg else { continue };
        let Some(name) = snapshot_registry.name_for_id(*id) else {
            continue;
        };
        let is_active = engine
            .as_ref()
            .map(|e| e.snapshots.active.iter().any(|s| s.name == name))
            .unwrap_or(false);
        if is_active {
            if let Some(ref mut engine) = engine {
                engine.snapshots.force_reapply = true;
            }
            info!("Hot-reloaded active snapshot '{}' — re-applying", name);
        } else {
            info!("Hot-reloaded snapshot '{}'", name);
        }
    }

    // Arrangements: re-queue stem preloading so newly referenced files are
    // decoded. Parameter bindings and flow rules are read fresh each frame
    // already; stem changes apply at the next segment boundary.
    for msg in arrangement_msgs.read() {
        let AssetEvent::Modified { id } = msg else { continue };
        if let Some(name) = arr_registry.name_for_id(*id).map(str::to_string) {
            arr_registry.preloaded.remove(&name);
            info!(
                "Hot-reloaded arrangement '{}' — stem changes apply at the next segment boundary",
                name,
            );
        }
    }

    for msg in transition_msgs.read() {
        if matches!(msg, AssetEvent::Modified { .. }) {
            info!("Hot-reloaded music transitions — applies on the next mode change");
        }
    }

    // Audio files: drop decoded cache entries so the new bytes are decoded.
    // Currently-playing sounds keep the old data (Kira holds its own Arc).
    for msg in bytes_msgs.read() {
        let AssetEvent::Modified { id } = msg else { continue };
        if let Some(path) = event_registry.invalidate_audio_for_id(*id) {
            info!("Hot-reloaded audio '{}' — applies on next play", path);
        }
        if let Some(ref mut engine) = engine {
            if let Some(path) = engine.stems.invalidate_audio_for_id(*id) {
                info!("Hot-reloaded stem audio '{}' — applies on next stem start", path);
            }
        }
    }
}

/// Applies non-structural mixer config changes live: bus volumes, float
/// effect parameters, duck rules, and send levels. Structural changes
/// (anything that would alter the built Kira track graph) are detected and
/// reported as requiring a restart — nothing is applied in that case so the
/// engine state never drifts from the graph.
pub(crate) fn hot_reload_mixer(
    engine: Option<NonSendMut<AudioEngine>>,
    mut msgs: MessageReader<AssetEvent<MixerConfig>>,
    mixer_handle: Option<Res<MixerHandle>>,
    mixer_configs: Res<Assets<MixerConfig>>,
) {
    let mut modified = false;
    for msg in msgs.read() {
        if let AssetEvent::Modified { id } = msg {
            if mixer_handle.as_ref().map(|h| h.0.id()) == Some(*id) {
                modified = true;
            }
        }
    }
    if !modified {
        return;
    }
    let Some(mut engine) = engine else { return };
    // `built_shape` is only present once the mixer has been built; this also
    // guards against Modified events racing the initial build.
    let Some(shape) = engine.mixer.built_shape.take() else {
        return;
    };
    let Some(config) = mixer_handle.and_then(|h| mixer_configs.get(&h.0)) else {
        engine.mixer.built_shape = Some(shape);
        return;
    };

    let flat = config.flatten_buses();

    // ─── Structural comparison ───
    let mut structural: Vec<String> = Vec::new();

    for (name, def) in &flat {
        let Some(built) = shape.buses.get(name) else {
            structural.push(format!("bus '{}' added", name));
            continue;
        };
        if built.parent != def.parent {
            structural.push(format!("bus '{}' re-parented", name));
        }
        let built_chain: Vec<&str> = built.effects.iter().map(|e| e.name.as_str()).collect();
        let new_chain: Vec<&str> = def.effects.iter().map(|e| e.name.as_str()).collect();
        if built_chain != new_chain {
            structural.push(format!("bus '{}' effect chain changed", name));
        } else {
            check_nonfloat_params(name, &built.effects, &def.effects, &mut structural);
        }
        let built_routes: BTreeSet<&String> = built.sends.keys().collect();
        let new_routes: BTreeSet<&String> = def.sends.keys().collect();
        if built_routes != new_routes {
            structural.push(format!("bus '{}' send routes changed", name));
        }
    }
    for name in shape.buses.keys() {
        if !flat.contains_key(name) {
            structural.push(format!("bus '{}' removed", name));
        }
    }
    for (name, send_def) in &config.sends {
        let Some(built_effects) = shape.sends.get(name) else {
            structural.push(format!("send '{}' added", name));
            continue;
        };
        let built_chain: Vec<&str> = built_effects.iter().map(|e| e.name.as_str()).collect();
        let new_chain: Vec<&str> = send_def.effects.iter().map(|e| e.name.as_str()).collect();
        if built_chain != new_chain {
            structural.push(format!("send '{}' effect chain changed", name));
        } else {
            check_nonfloat_params(name, built_effects, &send_def.effects, &mut structural);
        }
    }
    for name in shape.sends.keys() {
        if !config.sends.contains_key(name) {
            structural.push(format!("send '{}' removed", name));
        }
    }

    if !structural.is_empty() {
        warn!(
            "Mixer hot-reload: structural changes require an app restart — {}. \
             Only bus volumes, numeric effect params, duck rules, and send \
             levels can be applied live. No changes were applied.",
            structural.join("; "),
        );
        engine.mixer.built_shape = Some(shape);
        return;
    }

    // ─── Non-structural: apply live ───
    let tween = Tween {
        duration: Duration::from_secs_f64(HOT_RELOAD_FADE_SECS),
        ..Default::default()
    };
    let mut changes = 0usize;

    // Bus volumes. Updating the default flows through the layered volume
    // path, so user-set volumes still win as the base.
    for (name, def) in &flat {
        let new_default = def.volume.unwrap_or(0.0);
        let old_default = engine.mixer.default_volumes.get(name).copied().unwrap_or(0.0);
        if (new_default - old_default).abs() > f64::EPSILON {
            engine.mixer.default_volumes.insert(name.clone(), new_default);
            engine.mixer.apply_bus_volume(name, tween);
            changes += 1;
        }
    }

    // Duck rules: replace wholesale if changed and reset duck state so removed
    // rules don't leave stale volume reductions. The per-frame duck evaluation
    // re-applies active ducks with the new amounts on the next pass.
    let new_duck_rules: HashMap<String, Vec<DuckDef>> = flat
        .iter()
        .filter(|(_, def)| !def.ducks.is_empty())
        .map(|(name, def)| (name.clone(), def.ducks.clone()))
        .collect();
    if new_duck_rules != engine.mixer.duck_rules {
        let previously_ducked: Vec<String> = engine.mixer.duck_sums.keys().cloned().collect();
        engine.mixer.duck_rules = new_duck_rules;
        engine.mixer.active_ducks.clear();
        engine.mixer.duck_sums.clear();
        for target in previously_ducked {
            engine.mixer.apply_bus_volume(&target, tween);
        }
        changes += 1;
    }

    // Float effect params on buses and sends. Also refresh the stored
    // defaults so snapshot deactivation reverts to the new values.
    for (name, def) in &flat {
        let built = &shape.buses[name];
        changes += apply_float_param_changes(&mut engine, name, &built.effects, &def.effects, tween);
    }
    for (name, send_def) in &config.sends {
        let built_effects = &shape.sends[name];
        changes += apply_float_param_changes(&mut engine, name, built_effects, &send_def.effects, tween);
    }

    // Send levels (existing routes only — route changes are structural).
    for (name, def) in &flat {
        let built = &shape.buses[name];
        for (send_name, level) in &def.sends {
            if built.sends.get(send_name) == Some(level) {
                continue;
            }
            let send_id = engine.mixer.send_buses.get(send_name).map(|s| s.id());
            if let (Some(send_id), Some(bus_handle)) =
                (send_id, engine.mixer.buses.get_mut(name))
            {
                if bus_handle
                    .set_send(send_id, kira::Decibels(*level as f32), tween)
                    .is_ok()
                {
                    changes += 1;
                }
            }
        }
    }

    // Record the new shape as the baseline for the next reload.
    engine.mixer.built_shape = Some(BuiltMixerShape {
        buses: flat
            .iter()
            .map(|(name, def)| {
                (
                    name.clone(),
                    BuiltBusShape {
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

    info!("Mixer hot-reloaded: {} change(s) applied live", changes);
}

/// Detect changes to non-numeric effect params (strings, bools) — those are
/// build-time-only (e.g. a filter's mode), so they count as structural.
fn check_nonfloat_params(
    owner: &str,
    built: &[crate::effects::config::EffectDef],
    new: &[crate::effects::config::EffectDef],
    structural: &mut Vec<String>,
) {
    for (built_def, new_def) in built.iter().zip(new) {
        let built_nonfloat: HashMap<&String, &ParamValue> = built_def
            .params
            .raw()
            .iter()
            .filter(|(_, v)| !matches!(v, ParamValue::Float(_)))
            .collect();
        let new_nonfloat: HashMap<&String, &ParamValue> = new_def
            .params
            .raw()
            .iter()
            .filter(|(_, v)| !matches!(v, ParamValue::Float(_)))
            .collect();
        if built_nonfloat != new_nonfloat {
            structural.push(format!(
                "'{}' effect '{}' non-numeric param changed",
                owner, new_def.name,
            ));
        }
    }
}

/// Apply float param diffs between the built and new effect defs through the
/// runtime effect handles. Returns the number of params applied.
fn apply_float_param_changes(
    engine: &mut AudioEngine,
    owner: &str,
    built: &[crate::effects::config::EffectDef],
    new: &[crate::effects::config::EffectDef],
    tween: Tween,
) -> usize {
    let mut changes = 0;
    for (built_def, new_def) in built.iter().zip(new) {
        for (key, value) in new_def.params.raw() {
            let ParamValue::Float(v) = value else { continue };
            if built_def.params.float(key) == Some(*v) {
                continue;
            }
            if engine.mixer.set_effect_param(owner, &new_def.name, key, *v, tween) {
                engine
                    .mixer
                    .default_effect_params
                    .entry(owner.to_string())
                    .or_default()
                    .entry(new_def.name.clone())
                    .or_default()
                    .insert(key.clone(), *v);
                changes += 1;
            } else {
                warn!(
                    "Mixer hot-reload: effect '{}' on '{}' has no runtime handle \
                     for param '{}' — restart to apply",
                    new_def.name, owner, key,
                );
            }
        }
    }
    changes
}

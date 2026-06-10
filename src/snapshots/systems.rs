use bevy::prelude::*;
use kira::Tween;
use std::collections::HashMap;
use std::time::Duration;

use crate::engine::AudioEngine;
use super::config::SnapshotDef;

/// Registry of snapshot definitions loaded from individual `.snapshot.ron` files.
///
/// Snapshots are discovered by scanning a directory (default `audio/snapshots/`).
/// The snapshot name is derived from the file path relative to the base directory:
/// - `audio/snapshots/underwater.snapshot.ron` → `"underwater"`
/// - `audio/snapshots/combat/intense.snapshot.ron` → `"combat/intense"`
///
/// # Usage
///
/// Most users don't interact with this directly — `AudioDirector::activate_snapshot()`
/// and `AudioDirector::deactivate_snapshot()` are the public API.
///
/// For advanced use cases (listing available snapshots, checking if one exists):
/// ```ignore
/// fn debug_snapshots(registry: Res<SnapshotRegistry>) {
///     for name in registry.snapshot_names() {
///         info!("Available snapshot: {}", name);
///     }
/// }
/// ```
#[derive(Resource, Default)]
pub struct SnapshotRegistry {
    /// Snapshot name → asset handle (one per .snapshot.ron file)
    handles: HashMap<String, Handle<SnapshotDef>>,
    /// Set to true once directory scanning has been performed
    scanned: bool,
}

impl SnapshotRegistry {
    /// Check if a snapshot name is registered.
    pub fn has(&self, name: &str) -> bool {
        self.handles.contains_key(name)
    }

    /// List all registered snapshot names.
    pub fn snapshot_names(&self) -> Vec<&str> {
        self.handles.keys().map(|s| s.as_str()).collect()
    }

    /// Number of registered snapshots.
    pub fn len(&self) -> usize {
        self.handles.len()
    }

    /// Whether the registry is empty.
    pub fn is_empty(&self) -> bool {
        self.handles.is_empty()
    }

    /// Resolve a snapshot definition by name from loaded assets.
    pub(crate) fn get<'a>(
        &self,
        name: &str,
        assets: &'a Assets<SnapshotDef>,
    ) -> Option<&'a SnapshotDef> {
        self.handles
            .get(name)
            .and_then(|handle| assets.get(handle))
    }

    /// Look up a snapshot's name by its asset id. Used by hot-reload.
    pub fn name_for_id(&self, id: bevy::asset::AssetId<SnapshotDef>) -> Option<&str> {
        self.handles
            .iter()
            .find(|(_, handle)| handle.id() == id)
            .map(|(name, _)| name.as_str())
    }
}

/// Scan the snapshots directory at startup and load all `.snapshot.ron` files.
///
/// The base directory is configured via `AudioConfig::snapshots_path`.
/// Default: `"audio/snapshots"`.
pub(crate) fn load_snapshot_configs(
    mut registry: ResMut<SnapshotRegistry>,
    asset_server: Res<AssetServer>,
    config: Res<crate::plugin::AudioConfig>,
) {
    if registry.scanned {
        return;
    }
    registry.scanned = true;

    let base_path = &config.snapshots_path;

    // Walk the snapshots directory through Bevy's configured AssetSource.
    // This respects `AssetPlugin::file_path` — unlike `std::fs` directly.
    // Paths come back relative to the source root (e.g. "audio/snapshots/foo.snapshot.ron").
    let snapshot_files = crate::audio_bytes::scan_asset_dir(&asset_server, base_path, ".snapshot.ron");

    if snapshot_files.is_empty() {
        trace!(
            "No snapshots discovered under '{}' (directory missing or empty). \
             This is normal if your project doesn't use snapshots.",
            base_path,
        );
        return;
    }

    let base_prefix = format!("{}/", base_path.trim_end_matches('/'));
    for asset_path in &snapshot_files {
        let path_str = asset_path.to_string_lossy().replace('\\', "/"); // normalize Windows
        // Derive the snapshot name from the path relative to the base dir.
        // e.g. "audio/snapshots/combat/intense.snapshot.ron" → "combat/intense"
        let rel = path_str.strip_prefix(&base_prefix).unwrap_or(&path_str);
        let name = rel.trim_end_matches(".snapshot.ron").to_string();

        let handle = asset_server.load::<SnapshotDef>(path_str.clone());
        registry.handles.insert(name, handle);
    }

    info!(
        "Discovered {} snapshot(s) under '{}'",
        snapshot_files.len(),
        base_path,
    );
}

/// Applies active snapshot overrides to bus volumes and effect parameters.
/// Snapshots are priority-stacked — highest priority (lowest number) wins per-bus conflicts.
pub(crate) fn apply_snapshots(
    mut engine: Option<NonSendMut<AudioEngine>>,
    registry: Res<SnapshotRegistry>,
    snapshot_assets: Res<Assets<SnapshotDef>>,
) {
    let Some(ref mut engine) = engine else { return };

    // Process pending activations
    let activations = std::mem::take(&mut engine.snapshots.pending_activations);
    for name in &activations {
        // Don't double-activate
        if engine.snapshots.active.iter().any(|s| &s.name == name) {
            trace!("Snapshot '{}' already active, skipping", name);
            continue;
        }

        let priority = registry
            .get(name, &snapshot_assets)
            .map(|def| def.priority)
            .unwrap_or(0);

        engine.snapshots.active.push(crate::engine::ActiveSnapshot {
            name: name.clone(),
            priority,
        });
        // Sort by priority (lower number = higher priority = applied last = wins)
        engine.snapshots.active.sort_by_key(|s| s.priority);

        info!("Activated snapshot '{}' (priority {})", name, priority);
    }

    // Process pending deactivations
    let deactivations = std::mem::take(&mut engine.snapshots.pending_deactivations);
    for name in &deactivations {
        engine.snapshots.active.retain(|s| &s.name != name);
        info!("Deactivated snapshot '{}'", name);
    }

    // Skip if nothing changed this frame
    let force_reapply = std::mem::take(&mut engine.snapshots.force_reapply);
    if activations.is_empty() && deactivations.is_empty() && !force_reapply {
        return;
    }

    // Hot-reload of an active snapshot: its definition may have new
    // priorities, so refresh and re-sort before recomputing winners.
    if force_reapply {
        for snapshot in engine.snapshots.active.iter_mut() {
            if let Some(def) = registry.get(&snapshot.name, &snapshot_assets) {
                snapshot.priority = def.priority;
            }
        }
        engine.snapshots.active.sort_by_key(|s| s.priority);
    }

    // If all snapshots were deactivated and none remain, revert everything
    if engine.snapshots.active.is_empty() && !deactivations.is_empty() {
        revert_all_to_defaults(engine);
        return;
    }

    // Rebuild the effective state: for each bus, find the highest-priority
    // (lowest number) snapshot that overrides it.
    // Then apply volume and effect param overrides with the appropriate tween.

    // Collect all bus names that any active or just-deactivated snapshot touches
    let mut affected_buses = std::collections::HashSet::new();
    for snapshot in &engine.snapshots.active {
        if let Some(def) = registry.get(&snapshot.name, &snapshot_assets) {
            for bus_name in def.overrides.keys() {
                affected_buses.insert(bus_name.clone());
            }
        }
    }
    // Also include buses from deactivated snapshots (need to revert them)
    for name in &deactivations {
        if let Some(def) = registry.get(name, &snapshot_assets) {
            for bus_name in def.overrides.keys() {
                affected_buses.insert(bus_name.clone());
            }
        }
    }
    // On hot-reload, include every bus currently carrying a snapshot offset —
    // a reloaded definition may have *removed* an override, and that bus
    // must revert even though no snapshot mentions it anymore.
    if force_reapply {
        for bus_name in engine.mixer.snapshot_offsets.keys() {
            affected_buses.insert(bus_name.clone());
        }
    }

    // For each affected bus, find the winning snapshot override
    for bus_name in &affected_buses {
        // Find the highest-priority (first in sorted list) snapshot that overrides this bus
        let winning_override = engine
            .snapshots.active
            .iter()
            .filter_map(|s| {
                registry
                    .get(&s.name, &snapshot_assets)
                    .and_then(|def| {
                        def.overrides.get(bus_name.as_str())
                            .map(|ovr| (def.fade_in, ovr.clone()))
                    })
            })
            .next();

        match winning_override {
            Some((fade_time, bus_override)) => {
                let tween = Tween {
                    duration: Duration::from_secs_f64(fade_time),
                    ..Default::default()
                };

                // Apply volume override as an offset relative to the mixer.ron
                // default, so it composes with user-set volumes: a snapshot
                // putting music at -12 over a 0 dB default lowers the bus by
                // 12 dB from wherever the user has it.
                if let Some(vol) = bus_override.volume {
                    let default = engine
                        .mixer
                        .default_volumes
                        .get(bus_name.as_str())
                        .copied()
                        .unwrap_or(0.0);
                    engine
                        .mixer
                        .snapshot_offsets
                        .insert(bus_name.clone(), vol - default);
                    engine.mixer.apply_bus_volume(bus_name, tween);
                }

                // Apply effect parameter overrides
                for (effect_name, params) in &bus_override.effects {
                    for (param_name, value) in params {
                        engine.mixer.set_effect_param(bus_name, effect_name, param_name, *value, tween);
                    }
                }
            }
            None => {
                // No active snapshot overrides this bus — revert to defaults
                let fade_time = deactivations
                    .iter()
                    .filter_map(|name| registry.get(name, &snapshot_assets))
                    .map(|def| def.fade_out)
                    .next()
                    .unwrap_or(0.5);

                let tween = Tween {
                    duration: Duration::from_secs_f64(fade_time),
                    ..Default::default()
                };

                // Clear the snapshot offset and re-apply through the layered
                // path — this restores the user-set volume (not the mixer.ron
                // default) and keeps any active duck reductions in place.
                engine.mixer.snapshot_offsets.remove(bus_name.as_str());
                engine.mixer.apply_bus_volume(bus_name, tween);

                // Revert effect params to defaults
                if let Some(effects) = engine.mixer.default_effect_params.get(bus_name.as_str()).cloned()
                {
                    for (effect_name, params) in &effects {
                        for (param_name, value) in params {
                            engine.mixer.set_effect_param(
                                bus_name,
                                effect_name,
                                param_name,
                                *value,
                                tween,
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Revert all buses to their snapshot-free volumes and default effect params.
/// User-set volumes (`set_bus_volume`) and active duck reductions are preserved.
fn revert_all_to_defaults(engine: &mut AudioEngine) {
    let tween = Tween {
        duration: Duration::from_secs_f64(0.5),
        ..Default::default()
    };

    engine.mixer.snapshot_offsets.clear();
    let bus_names: Vec<String> = engine.mixer.default_volumes.keys().cloned().collect();
    for bus_name in bus_names {
        engine.mixer.apply_bus_volume(&bus_name, tween);
    }

    let default_params = engine.mixer.default_effect_params.clone();
    for (bus_name, effects) in &default_params {
        for (effect_name, params) in effects {
            for (param_name, value) in params {
                engine.mixer.set_effect_param(bus_name, effect_name, param_name, *value, tween);
            }
        }
    }
}

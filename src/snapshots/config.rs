use bevy::prelude::*;
use serde::Deserialize;
use std::collections::HashMap;

/// A single snapshot definition loaded from a `*.snapshot.ron` file.
///
/// The snapshot name is derived from the file path relative to the snapshots
/// directory (e.g. `audio/snapshots/underwater.snapshot.ron` → `"underwater"`,
/// `audio/snapshots/combat/intense.snapshot.ron` → `"combat/intense"`).
///
/// # RON Example (`underwater.snapshot.ron`)
/// ```ron
/// (
///     priority: 10,
///     fade_in: 0.8,
///     fade_out: 1.2,
///     overrides: {
///         "sfx": (
///             volume: Some(-6.0),
///             effects: {
///                 "Filter": { "cutoff": 800.0, "resonance": 0.7 },
///             },
///         ),
///         "music": ( volume: Some(-12.0) ),
///     },
/// )
/// ```
#[derive(Asset, TypePath, Deserialize, Debug, Clone)]
pub struct SnapshotDef {
    #[serde(default)]
    pub priority: u32,
    #[serde(default = "default_fade")]
    pub fade_in: f64,
    #[serde(default = "default_fade")]
    pub fade_out: f64,
    #[serde(default)]
    pub overrides: HashMap<String, BusOverride>,
}

/// Per-bus override within a snapshot.
///
/// # RON Example
/// ```ron
/// "sfx": (
///     volume: Some(-6.0),
///     effects: {
///         "Filter": { "cutoff": 800.0, "resonance": 0.7 },
///         "Reverb": { "mix": 0.6 },
///     },
/// ),
/// ```
#[derive(Deserialize, Debug, Clone)]
pub struct BusOverride {
    #[serde(default)]
    pub volume: Option<f64>,
    /// Per-effect parameter overrides. Outer key is effect name, inner map is param → value.
    #[serde(default)]
    pub effects: HashMap<String, HashMap<String, f64>>,
}

fn default_fade() -> f64 {
    0.5
}

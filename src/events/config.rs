use bevy::prelude::*;
use serde::Deserialize;
use std::collections::HashMap;

pub use crate::params::{CurveType, MappingDef, ParamBinding, ParameterDef};

#[derive(Asset, TypePath, Deserialize, Debug)]
pub struct SoundEvent {
    /// Target bus name from mixer.ron. Defaults to "sfx".
    #[serde(default = "default_bus")]
    pub bus: String,
    /// Sound file(s) to play. Defaults to Sequential mode.
    #[serde(default)]
    pub playlist: Playlist,
    /// Base pitch and optional random variance. Defaults to 1.0 (normal pitch).
    #[serde(default = "default_pitch")]
    pub pitch: VarianceParam,
    /// Base volume (dB) and optional random variance. Defaults to 0.0 dB.
    #[serde(default)]
    pub volume: VarianceParam,
    #[serde(default = "default_max_instances")]
    pub max_instances: u32,
    #[serde(default)]
    pub steal: StealMode,
    #[serde(default)]
    pub cooldown: f64,
    /// When true, sounds from this event loop continuously until stopped.
    /// Useful for ambient loops, engine sounds, music stingers, etc.
    #[serde(default)]
    pub looping: bool,
    /// Fade-in duration in seconds. When set, the sound starts silent and
    /// fades to full volume over this duration. Default: 0.0 (no fade).
    #[serde(default)]
    pub fade_in: f64,
    #[serde(default)]
    pub spatial: Option<SpatialDef>,
    #[serde(default)]
    pub parameters: HashMap<String, ParameterDef>,
    #[serde(default)]
    pub layers: Vec<LayerDef>,
}

fn default_bus() -> String {
    "sfx".to_string()
}

fn default_pitch() -> VarianceParam {
    VarianceParam { base: 1.0, variance: (0.0, 0.0) }
}

#[derive(Deserialize, Debug)]
pub struct Playlist {
    /// Playlist mode. Defaults to Sequential.
    #[serde(default)]
    pub mode: PlaylistMode,
    #[serde(default)]
    pub sounds: Vec<SoundRef>,
}

impl Default for Playlist {
    fn default() -> Self {
        Self {
            mode: PlaylistMode::Sequential,
            sounds: Vec::new(),
        }
    }
}

#[derive(Deserialize, Debug, Clone, Copy, Default)]
pub enum PlaylistMode {
    RandomNoRepeat,
    #[default]
    Sequential,
    Shuffle,
    /// Weighted random selection using each SoundRef's `weight` field.
    /// Sounds with higher weight are chosen more often. Default weight is 1.0.
    WeightedRandom,
}

#[derive(Deserialize, Debug)]
pub struct SoundRef {
    pub file: String,
    #[serde(default)]
    pub weight: Option<f64>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct VarianceParam {
    #[serde(default)]
    pub base: f64,
    #[serde(default)]
    pub variance: (f64, f64),
}

impl Default for VarianceParam {
    fn default() -> Self {
        Self { base: 0.0, variance: (0.0, 0.0) }
    }
}

/// Which instance to steal when `max_instances` is reached.
///
/// **Note:** `Quietest` currently falls back to `Oldest` behavior because
/// Kira does not expose per-instance volume introspection. This is the most
/// common game audio behavior and produces good results in practice.
#[derive(Deserialize, Debug, Clone, Copy, Default)]
pub enum StealMode {
    /// Steal the oldest (longest-playing) instance.
    #[default]
    Oldest,
    /// Steal the newest (most recently started) instance.
    Newest,
    /// Steal the quietest instance. Currently falls back to `Oldest`
    /// because Kira does not expose per-instance volume queries.
    Quietest,
}

#[derive(Deserialize, Debug, Clone)]
pub struct SpatialDef {
    pub min_distance: f64,
    pub max_distance: f64,
    #[serde(default)]
    pub rolloff: RolloffCurve,
    /// How much the sound is panned left/right based on direction from listener.
    /// 0.0 = no panning (center), 1.0 = full stereo panning. Default: 0.75.
    #[serde(default = "default_spatialization_strength")]
    pub spatialization_strength: f32,
}

fn default_spatialization_strength() -> f32 {
    0.75
}

#[derive(Deserialize, Debug, Clone, Copy, Default)]
pub enum RolloffCurve {
    #[default]
    Linear,
    InverseSquare,
    Logarithmic,
}

impl RolloffCurve {
    /// Convert to Kira's Easing type for distance attenuation.
    pub fn to_easing(&self) -> kira::Easing {
        match self {
            RolloffCurve::Linear => kira::Easing::Linear,
            RolloffCurve::InverseSquare => kira::Easing::InPowf(2.0),
            RolloffCurve::Logarithmic => kira::Easing::OutPowf(2.0),
        }
    }
}

#[derive(Deserialize, Debug, Clone)]
pub struct LayerDef {
    pub file: String,
    #[serde(default)]
    pub looping: bool,
    pub volume: ParamBinding,
    #[serde(default)]
    pub pitch: Option<ParamBinding>,
}

fn default_max_instances() -> u32 {
    8
}

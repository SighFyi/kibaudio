use bevy::prelude::*;
use serde::Deserialize;
use std::collections::HashMap;

pub use crate::params::{CurveType, MappingDef, ParamBinding, ParameterDef};

// ─── Arrangement (*.arrangement.ron) ───
// Unified music asset: handles everything from simple looping stems
// to complex segment graphs with pools and conditional flow.

#[derive(Asset, TypePath, Deserialize, Debug)]
pub struct Arrangement {
    pub bpm: f64,
    #[serde(default = "default_time_signature")]
    pub time_signature: (u32, u32),

    /// Named parameters this arrangement reads. Used for validation:
    /// conditions and stem `ParamBinding::Param` references must match one
    /// of these names, otherwise loading fails with a clear error.
    #[serde(default)]
    pub parameters: HashMap<String, ParameterDef>,

    /// The building blocks — each segment can have multiple stems
    pub segments: HashMap<String, SegmentDef>,

    /// Optional pools of interchangeable segments for dynamic selection
    #[serde(default)]
    pub pools: HashMap<String, PoolDef>,

    /// Segment flow rules — if absent, the first (or only) segment loops.
    #[serde(default)]
    pub flow: Option<FlowDef>,

    /// External interrupts (e.g. "combat_start" forces a specific segment/pool)
    #[serde(default)]
    pub interrupts: HashMap<String, InterruptDef>,

    /// Base directory for resolving relative stem file paths.
    /// Set automatically by the loader from the arrangement file's location.
    /// Not deserialized from RON.
    #[serde(skip)]
    pub base_dir: String,
}

impl Arrangement {
    /// Resolve a stem file path relative to this arrangement's location.
    ///
    /// - Bare filenames (`"drums.ogg"`) → resolved relative to the arrangement's directory
    /// - Paths starting with `/` (`"/audio/shared/hit.ogg"`) → treated as asset-root-relative (leading `/` stripped)
    /// - Paths containing `/` without leading `/` (`"buildup/drums.ogg"`) → relative to arrangement directory
    pub fn resolve_stem_path(&self, file: &str) -> String {
        if file.starts_with('/') {
            // Absolute from asset root — strip the leading /
            file[1..].to_string()
        } else if self.base_dir.is_empty() {
            // No base_dir (shouldn't happen with loader) — use as-is
            file.to_string()
        } else {
            // Relative to arrangement directory
            format!("{}/{}", self.base_dir, file)
        }
    }

    /// Walk every parameter reference (stem `ParamBinding::Param`, pool
    /// conditions, flow conditions, interrupt conditions) and return a list
    /// of names that aren't declared in `parameters`. Empty means valid.
    pub fn undeclared_parameter_refs(&self) -> Vec<String> {
        let mut missing: Vec<String> = Vec::new();
        let mut add = |name: &str| {
            if !self.parameters.contains_key(name) && !missing.iter().any(|n| n == name) {
                missing.push(name.to_string());
            }
        };

        for segment in self.segments.values() {
            for stem in segment.stems.values() {
                if let Some((n, _)) = stem.volume.as_param() { add(n); }
                if let Some(pitch) = &stem.pitch {
                    if let Some((n, _)) = pitch.as_param() { add(n); }
                }
            }
        }
        for pool in self.pools.values() {
            for entry in &pool.entries {
                for n in entry.conditions.keys() { add(n); }
            }
        }
        if let Some(flow) = &self.flow {
            for rule in &flow.rules {
                for n in rule.condition.keys() { add(n); }
            }
        }
        for interrupt in self.interrupts.values() {
            for n in interrupt.force_condition.keys() { add(n); }
        }
        missing
    }
}

#[derive(Deserialize, Debug, Clone)]
pub struct SegmentDef {
    /// Audio files that play simultaneously for this segment
    pub stems: HashMap<String, StemDef>,
    /// Length of this segment in bars
    #[serde(default = "default_bars")]
    pub bars: u32,
    /// Override BPM for this segment. If absent, uses the arrangement's BPM.
    /// Useful for songs with tempo changes between sections.
    #[serde(default)]
    pub bpm: Option<f64>,
    /// Override time signature for this segment. If absent, uses the arrangement's.
    /// Useful for songs that alternate between e.g. 3/4 and 4/4.
    #[serde(default)]
    pub time_signature: Option<(u32, u32)>,
    /// Named beat positions within the segment
    #[serde(default)]
    pub markers: HashMap<String, MarkerDef>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct StemDef {
    pub file: String,
    /// How this stem repeats. If unset, defaults to `Loop` (no offset)
    /// or `Once` (with offset).
    #[serde(default)]
    pub play_mode: Option<StemPlayMode>,
    /// Beat offset within the segment where this stem starts playing.
    #[serde(default)]
    pub offset: Option<f64>,
    /// Volume binding (dB). Defaults to `Fixed(0.0)` — always at full volume.
    /// Use `Param("name", MappingDef { ... })` to drive volume from a parameter.
    #[serde(default = "default_full_volume")]
    pub volume: ParamBinding,
    /// Optional pitch binding (multiplier). `None` leaves pitch at 1.0.
    #[serde(default)]
    pub pitch: Option<ParamBinding>,
}

fn default_full_volume() -> ParamBinding {
    ParamBinding::Fixed(0.0)
}

impl StemDef {
    /// Resolve the effective play mode, accounting for the offset-based default.
    pub fn effective_play_mode(&self) -> StemPlayMode {
        self.play_mode.unwrap_or(
            if self.offset.is_some() { StemPlayMode::Once } else { StemPlayMode::Loop }
        )
    }
}

#[derive(Deserialize, Debug, Clone)]
pub struct MarkerDef {
    pub beat: u32,
}

// ─── Stem Playback ───

/// Controls how a stem repeats within and across segment boundaries.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum StemPlayMode {
    /// Loops continuously, ignoring segment boundaries. (Default without offset)
    Loop,
    /// Loops within the segment but restarts when the segment loops.
    LoopAligned,
    /// Plays once per segment cycle, replays when the segment loops. (Default with offset)
    Once,
}

// ─── Pools ───

#[derive(Deserialize, Debug, Clone)]
pub struct PoolDef {
    #[serde(default)]
    pub selection: PoolSelection,
    pub entries: Vec<PoolEntry>,
}

#[derive(Deserialize, Debug, Clone, Copy, Default)]
pub enum PoolSelection {
    #[default]
    RandomNoRepeat,
    Sequential,
    Shuffle,
    WeightedRandom,
}

#[derive(Deserialize, Debug, Clone)]
pub struct PoolEntry {
    pub segment: String,
    /// Parameter conditions: segment is eligible when param value is within range
    #[serde(default)]
    pub conditions: HashMap<String, (f64, f64)>,
    #[serde(default = "default_weight")]
    pub weight: f64,
}

// ─── Flow ───

#[derive(Deserialize, Debug, Clone)]
pub struct FlowDef {
    /// The first segment or pool to play
    pub entry: SegmentRef,
    /// Rules for what plays next
    pub rules: Vec<FlowRule>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct FlowRule {
    /// Where this rule applies from
    pub from: SegmentRef,
    /// What to play next
    pub next: SegmentRef,
    /// When to exit the current segment
    #[serde(default)]
    pub exit_at: ExitCue,
    /// How many beats to crossfade over
    #[serde(default = "default_crossfade_beats")]
    pub crossfade_beats: u32,
    /// Optional parameter conditions for this rule to activate
    #[serde(default)]
    pub condition: HashMap<String, (f64, f64)>,
}

/// Reference to either a specific segment, a pool of segments, or a stop command.
#[derive(Deserialize, Debug, Clone)]
pub enum SegmentRef {
    Segment(String),
    Pool(String),
    /// Stop playback when the exit cue is reached. The current segment
    /// plays through to completion, then music stops.
    Stop,
}

// ─── Interrupts ───

#[derive(Deserialize, Debug, Clone)]
pub struct InterruptDef {
    /// Target segment or pool to switch to
    pub target: SegmentRef,
    /// Override pool conditions during this interrupt
    #[serde(default)]
    pub force_condition: HashMap<String, (f64, f64)>,
    #[serde(default)]
    pub exit_at: ExitCue,
    #[serde(default = "default_crossfade_beats")]
    pub crossfade_beats: u32,
    #[serde(default)]
    pub stinger: Option<String>,
}

// ─── Music Transitions (*.transitions.ron) ───
// Maps high-level game music modes to arrangements.

#[derive(Asset, TypePath, Deserialize, Debug)]
pub struct MusicTransitions {
    pub modes: HashMap<String, MusicModeDef>,
    #[serde(default)]
    pub transitions: HashMap<(String, String), TransitionDef>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct MusicModeDef {
    /// Which arrangement to play in this mode
    pub arrangement: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct TransitionDef {
    pub exit_at: ExitCue,
    #[serde(default = "default_crossfade_beats")]
    pub crossfade_beats: u32,
    #[serde(default)]
    pub stinger: Option<String>,
}

// ─── Shared Enums ───

#[derive(Deserialize, Debug, Clone, Copy, Default)]
pub enum ExitCue {
    Immediate,
    Beat,
    BarEnd,
    #[default]
    SectionEnd,
}

// ─── Defaults ───

fn default_time_signature() -> (u32, u32) {
    (4, 4)
}

fn default_bars() -> u32 {
    8
}

fn default_crossfade_beats() -> u32 {
    0
}

fn default_weight() -> f64 {
    1.0
}

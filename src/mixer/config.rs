use bevy::prelude::*;
use serde::Deserialize;
use std::collections::HashMap;

use crate::effects::config::EffectDef;

/// Mixer configuration loaded from `*.mixer.ron`.
///
/// Buses are nested — children are defined inside their parent's `children` map,
/// so the hierarchy is explicit from the structure:
///
/// ```ron
/// (buses: {
///     "master": (children: {
///         "music": (volume: -6.0),
///         "sfx": (children: {
///             "sfx_impacts": (),
///             "sfx_ui": (),
///         }),
///     }),
/// })
/// ```
#[derive(Asset, TypePath, Deserialize, Debug)]
pub struct MixerConfig {
    #[serde(default)]
    pub buses: HashMap<String, NestedBusDef>,
    #[serde(default)]
    pub sends: HashMap<String, SendDef>,
}

/// A bus definition with optional nested children.
/// All fields have sensible defaults — `()` is a valid empty bus.
#[derive(Deserialize, Debug, Default)]
pub struct NestedBusDef {
    #[serde(default)]
    pub volume: Option<f64>,
    #[serde(default)]
    pub effects: Vec<EffectDef>,
    #[serde(default)]
    pub sends: HashMap<String, f64>,
    #[serde(default)]
    pub ducks: Vec<DuckDef>,
    /// Child buses. Nesting determines parent routing.
    #[serde(default)]
    pub children: HashMap<String, NestedBusDef>,
}

/// Flattened bus definition used internally by the mixer builder.
/// Produced by flattening the nested config.
#[derive(Debug)]
pub struct BusDef {
    pub parent: Option<String>,
    pub volume: Option<f64>,
    pub effects: Vec<EffectDef>,
    pub sends: HashMap<String, f64>,
    pub ducks: Vec<DuckDef>,
}

impl MixerConfig {
    /// Flatten the nested bus hierarchy into a flat map with explicit parent references.
    /// This is what the mixer builder system consumes.
    pub fn flatten_buses(&self) -> HashMap<String, BusDef> {
        let mut flat = HashMap::new();
        for (name, def) in &self.buses {
            flatten_recursive(name, def, None, &mut flat);
        }
        flat
    }
}

fn flatten_recursive(
    name: &str,
    def: &NestedBusDef,
    parent: Option<&str>,
    out: &mut HashMap<String, BusDef>,
) {
    out.insert(name.to_string(), BusDef {
        parent: parent.map(|s| s.to_string()),
        volume: def.volume,
        effects: def.effects.clone(),
        sends: def.sends.clone(),
        ducks: def.ducks.clone(),
    });
    for (child_name, child_def) in &def.children {
        flatten_recursive(child_name, child_def, Some(name), out);
    }
}

#[derive(Deserialize, Debug, Default)]
pub struct SendDef {
    #[serde(default)]
    pub effects: Vec<EffectDef>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct DuckDef {
    pub target: String,
    pub amount: f64,
    pub fade: f64,
}

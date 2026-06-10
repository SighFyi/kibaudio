use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;

/// A single effect as defined in a `.mixer.ron` file.
///
/// Deserialized from a single-entry map like `{ "Reverb": { "mix": 0.4, "damping": 0.6 } }`.
/// The map key becomes `name`, and the inner map becomes `params`.
/// Any effect name is accepted — validation happens at build time when the
/// `EffectRegistry` looks up the factory.
///
/// This allows game code to register arbitrary effects without the library
/// needing to know about them at compile time.
#[derive(Debug, Clone)]
pub struct EffectDef {
    /// The effect name as written in RON (e.g. "Reverb", "BitCrush").
    pub name: String,
    /// All parameters from the RON fields.
    pub params: EffectParams,
}

/// Parameter bag for an effect. Provides typed accessors with defaults.
///
/// # Example (inside an EffectFactory)
/// ```ignore
/// fn apply_to_track(&self, params: &EffectParams, builder: &mut TrackBuilder) {
///     let mix = params.float("mix").unwrap_or(0.3);
///     let mode = params.string("mode").unwrap_or("LowPass");
///     let enabled = params.bool("enabled").unwrap_or(true);
///     // ...
/// }
/// ```
#[derive(Debug, Clone, Default)]
pub struct EffectParams {
    values: HashMap<String, ParamValue>,
}

/// A single parameter value. Covers all types needed by audio effects.
#[derive(Debug, Clone, PartialEq)]
pub enum ParamValue {
    Float(f64),
    Bool(bool),
    String(String),
}

// ─── EffectParams accessors ───

impl EffectParams {
    /// Get a float parameter, or None if missing or wrong type.
    pub fn float(&self, key: &str) -> Option<f64> {
        match self.values.get(key)? {
            ParamValue::Float(v) => Some(*v),
            _ => None,
        }
    }

    /// Get a float parameter with a default.
    pub fn float_or(&self, key: &str, default: f64) -> f64 {
        self.float(key).unwrap_or(default)
    }

    /// Get a string parameter, or None if missing or wrong type.
    pub fn string(&self, key: &str) -> Option<&str> {
        match self.values.get(key)? {
            ParamValue::String(v) => Some(v.as_str()),
            _ => None,
        }
    }

    /// Get a string parameter with a default.
    pub fn string_or<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.string(key).unwrap_or(default)
    }

    /// Get a bool parameter, or None if missing or wrong type.
    pub fn bool(&self, key: &str) -> Option<bool> {
        match self.values.get(key)? {
            ParamValue::Bool(v) => Some(*v),
            _ => None,
        }
    }

    /// Get a bool parameter with a default.
    pub fn bool_or(&self, key: &str, default: bool) -> bool {
        self.bool(key).unwrap_or(default)
    }

    /// Check if a parameter exists.
    pub fn has(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }

    /// Get raw access to the underlying map.
    pub fn raw(&self) -> &HashMap<String, ParamValue> {
        &self.values
    }
}

// ─── Custom serde: single-entry map → EffectDef ───
//
// Parses `{ "Reverb": { "mix": 0.4, "damping": 0.6 } }` as:
//   EffectDef { name: "Reverb", params: { "mix": 0.4, "damping": 0.6 } }
//
// This matches the same format used in snapshot overrides, so there's
// one consistent syntax across the entire project.

impl<'de> Deserialize<'de> for EffectDef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(EffectDefVisitor)
    }
}

struct EffectDefVisitor;

impl<'de> Visitor<'de> for EffectDefVisitor {
    type Value = EffectDef;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "a single-entry map like {{ \"Reverb\": {{ \"mix\": 0.4 }} }}")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let (name, params): (String, HashMap<String, ParamValueDe>) = map
            .next_entry()?
            .ok_or_else(|| de::Error::custom("expected a single-entry map with effect name as key"))?;

        // Convert HashMap<String, ParamValueDe> → EffectParams
        let values = params.into_iter().map(|(k, v)| (k, v.0)).collect();

        Ok(EffectDef {
            name,
            params: EffectParams { values },
        })
    }
}

// ─── ParamValue deserialization ───
//
// Tries: bool → float → string. This means RON values like `0.4`, `true`,
// `"LowPass"` all work naturally.

#[derive(Deserialize)]
#[serde(transparent)]
struct ParamValueDe(#[serde(deserialize_with = "deserialize_param_value")] ParamValue);

fn deserialize_param_value<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<ParamValue, D::Error> {
    deserializer.deserialize_any(ParamValueVisitor)
}

struct ParamValueVisitor;

impl<'de> Visitor<'de> for ParamValueVisitor {
    type Value = ParamValue;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "a float, bool, or string")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(ParamValue::Bool(v))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        Ok(ParamValue::Float(v as f64))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok(ParamValue::Float(v as f64))
    }

    fn visit_f32<E: de::Error>(self, v: f32) -> Result<Self::Value, E> {
        Ok(ParamValue::Float(v as f64))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        Ok(ParamValue::Float(v))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(ParamValue::String(v.to_string()))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
        Ok(ParamValue::String(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_effect_with_floats() {
        let ron = r#"{ "Reverb": { "mix": 0.4, "damping": 0.6 } }"#;
        let effect: EffectDef = ron::from_str(ron).unwrap();
        assert_eq!(effect.name, "Reverb");
        assert_eq!(effect.params.float("mix"), Some(0.4));
        assert_eq!(effect.params.float("damping"), Some(0.6));
    }

    #[test]
    fn parse_effect_with_string_param() {
        let ron = r#"{ "Filter": { "mode": "LowPass", "cutoff": 800.0, "resonance": 0.5 } }"#;
        let effect: EffectDef = ron::from_str(ron).unwrap();
        assert_eq!(effect.name, "Filter");
        assert_eq!(effect.params.string("mode"), Some("LowPass"));
        assert_eq!(effect.params.float("cutoff"), Some(800.0));
        assert_eq!(effect.params.float("resonance"), Some(0.5));
    }

    #[test]
    fn parse_effect_with_bool() {
        let ron = r#"{ "Custom": { "amount": 3.0, "enabled": true } }"#;
        let effect: EffectDef = ron::from_str(ron).unwrap();
        assert_eq!(effect.name, "Custom");
        assert_eq!(effect.params.float("amount"), Some(3.0));
        assert_eq!(effect.params.bool("enabled"), Some(true));
    }

    #[test]
    fn parse_unknown_effect_name() {
        let ron = r#"{ "BitCrush": { "bits": 0.0001 } }"#;
        let effect: EffectDef = ron::from_str(ron).unwrap();
        assert_eq!(effect.name, "BitCrush");
        assert_eq!(effect.params.float("bits"), Some(0.0001));
    }

    #[test]
    fn parse_effect_list() {
        let ron = r#"[
            { "Compressor": { "threshold": -12.0, "ratio": 3.0 } },
            { "Reverb": { "mix": 0.3, "damping": 0.5 } },
        ]"#;
        let effects: Vec<EffectDef> = ron::from_str(ron).unwrap();
        assert_eq!(effects.len(), 2);
        assert_eq!(effects[0].name, "Compressor");
        assert_eq!(effects[1].name, "Reverb");
    }

    #[test]
    fn parse_defaults() {
        let ron = r#"{ "Reverb": { "mix": 0.4, "damping": 0.6 } }"#;
        let effect: EffectDef = ron::from_str(ron).unwrap();
        // Missing key returns None / uses default
        assert_eq!(effect.params.float("nonexistent"), None);
        assert_eq!(effect.params.float_or("nonexistent", 99.0), 99.0);
        assert_eq!(effect.params.string_or("mode", "default"), "default");
        assert_eq!(effect.params.bool_or("enabled", true), true);
    }

    #[test]
    fn parse_empty_params() {
        let ron = r#"{ "Passthrough": {} }"#;
        let effect: EffectDef = ron::from_str(ron).unwrap();
        assert_eq!(effect.name, "Passthrough");
        assert!(!effect.params.has("anything"));
    }

    #[test]
    fn parse_effect_in_mixer_context() {
        // Simulates the full bus definition with effects array.
        // Uses implicit_some so bare values work for Option fields.
        let ron = r#"(
            volume: -6.0,
            effects: [
                { "Compressor": { "threshold": -18.0, "ratio": 4.0 } },
            ],
        )"#;
        #[derive(Deserialize)]
        struct TestBus {
            #[allow(dead_code)]
            volume: Option<f64>,
            effects: Vec<EffectDef>,
        }
        let bus: TestBus = ron::Options::default()
            .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME)
            .from_str(ron)
            .unwrap();
        assert_eq!(bus.effects.len(), 1);
        assert_eq!(bus.effects[0].name, "Compressor");
        assert_eq!(bus.effects[0].params.float("threshold"), Some(-18.0));
    }
}

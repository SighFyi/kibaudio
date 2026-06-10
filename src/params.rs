//! Shared parameter primitives for RTPC (real-time parameter control).
//!
//! Both SFX events and music arrangements declare parameters they need
//! and bind values (volume, pitch, etc.) to those parameters via `ParamBinding`.
//! Mappings convert parameter values through an input→output range and a curve.

use serde::Deserialize;
use std::collections::HashMap;

/// Declares a named parameter an asset expects, with its range and default.
#[derive(Deserialize, Debug, Clone)]
pub struct ParameterDef {
    pub min: f64,
    pub max: f64,
    pub default: f64,
}

/// Binds a value (volume in dB, pitch ratio, etc.) either to a constant
/// or to a named parameter via a mapping.
#[derive(Deserialize, Debug, Clone)]
pub enum ParamBinding {
    Fixed(f64),
    Param(String, MappingDef),
}

impl ParamBinding {
    /// Resolve this binding to a concrete value given the current parameter set.
    /// Missing parameters fall back to the mapping's input-min (treated as 0 normalized).
    pub fn resolve(&self, parameters: &HashMap<String, f64>) -> f64 {
        match self {
            ParamBinding::Fixed(v) => *v,
            ParamBinding::Param(name, mapping) => {
                let v = parameters.get(name).copied().unwrap_or(mapping.input.0);
                mapping.apply(v)
            }
        }
    }

    /// If this binding references a parameter, returns (name, &mapping).
    pub fn as_param(&self) -> Option<(&str, &MappingDef)> {
        match self {
            ParamBinding::Fixed(_) => None,
            ParamBinding::Param(name, mapping) => Some((name.as_str(), mapping)),
        }
    }
}

/// Maps a parameter value through an input range, curve, and output range.
#[derive(Deserialize, Debug, Clone)]
pub struct MappingDef {
    pub input: (f64, f64),
    pub output: (f64, f64),
    /// Interpolation curve applied to the normalized parameter value before
    /// mapping to the output range. Defaults to `Linear`.
    #[serde(default)]
    pub curve: CurveType,
}

impl MappingDef {
    /// Normalize `value` to `[0,1]` over `input`, apply the curve, scale to `output`.
    pub fn apply(&self, value: f64) -> f64 {
        let (in_min, in_max) = self.input;
        let (out_min, out_max) = self.output;
        let span = in_max - in_min;
        let t = if span.abs() < f64::EPSILON {
            0.0
        } else {
            ((value - in_min) / span).clamp(0.0, 1.0)
        };
        let shaped = self.curve.apply(t);
        out_min + shaped * (out_max - out_min)
    }
}

/// Interpolation curve for RTPC parameter mappings.
#[derive(Deserialize, Debug, Clone, Copy, Default)]
pub enum CurveType {
    /// Straight line from input min to input max.
    #[default]
    Linear,
    /// Slow start, fast finish — useful for volume fades (perceptually even).
    Logarithmic,
    /// Fast start, slow finish — inverse of logarithmic.
    Exponential,
    /// Smooth ease-in / ease-out (Hermite smoothstep).
    SCurve,
    /// Exponent: t^n. Defaults to linear (n=1) if the value is non-positive.
    Custom(f64),
}

impl CurveType {
    /// Apply the curve to a normalized `t` value in `[0, 1]`.
    pub fn apply(self, t: f64) -> f64 {
        match self {
            CurveType::Linear => t,
            CurveType::Logarithmic => (1.0 + t).ln() / 2.0_f64.ln(),
            CurveType::Exponential => 2.0_f64.powf(t) - 1.0,
            CurveType::SCurve => t * t * (3.0 - 2.0 * t),
            CurveType::Custom(exp) => {
                let exp = if exp > 0.0 { exp } else { 1.0 };
                t.powf(exp)
            }
        }
    }
}

/// Validate every `ParamBinding::Param(name, _)` in `bindings` against the
/// declared `parameters` set. Returns a list of undeclared names, if any.
pub fn validate_bindings<'a, I>(
    parameters: &HashMap<String, ParameterDef>,
    bindings: I,
) -> Vec<String>
where
    I: IntoIterator<Item = &'a ParamBinding>,
{
    bindings
        .into_iter()
        .filter_map(|b| b.as_param().map(|(n, _)| n))
        .filter(|n| !parameters.contains_key(*n))
        .map(|n| n.to_string())
        .collect()
}

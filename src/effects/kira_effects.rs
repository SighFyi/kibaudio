//! Built-in effect factories for all Kira effects.
//!
//! Each function returns a `Box<dyn EffectFactory>` that can be registered
//! under any name. Use [`register_defaults`] or [`KiraEffectsPlugin`] to
//! register all effects with standard names.
//!
//! # Library pattern
//!
//! ```ignore
//! // Use the default names ("Compressor", "Reverb", etc.)
//! app.add_plugins(KiraEffectsPlugin);
//!
//! // Or pick your own names
//! fn setup(mut effects: ResMut<EffectRegistry>) {
//!     effects.register("MyReverb", kibaudio::effects::kira_effects::reverb());
//!     effects.register("BigRoom",  kibaudio::effects::kira_effects::reverb());
//! }
//! ```

use bevy::prelude::*;
use super::registry::{EffectFactory, EffectRegistry};

// ─── Compressor ───

/// Creates a compressor effect factory.
///
/// Build-time params: `threshold` (f64, dB), `ratio` (f64), `attack_duration` (f64, seconds),
/// `release_duration` (f64, seconds), `makeup_gain` (f64, dB), `mix` (f64, 0.0–1.0).
///
/// Runtime params: all of the above.
pub fn compressor() -> Box<dyn EffectFactory> {
    crate::kiba_effect_factory!(|params| {
        kira::effect::compressor::CompressorBuilder::new()
            .threshold(params.float_or("threshold", 0.0))
            .ratio(params.float_or("ratio", 1.0))
            .attack_duration(std::time::Duration::from_secs_f64(
                params.float_or("attack_duration", 0.01),
            ))
            .release_duration(std::time::Duration::from_secs_f64(
                params.float_or("release_duration", 0.1),
            ))
            .makeup_gain(params.float_or("makeup_gain", 0.0) as f32)
            .mix(params.float_or("mix", 1.0) as f32)
    } => |handle: kira::effect::compressor::CompressorHandle, name, value, tween| {
        match name {
            "threshold" => { handle.set_threshold(value, tween); true }
            "ratio" => { handle.set_ratio(value, tween); true }
            "attack_duration" => {
                handle.set_attack_duration(std::time::Duration::from_secs_f64(value), tween);
                true
            }
            "release_duration" => {
                handle.set_release_duration(std::time::Duration::from_secs_f64(value), tween);
                true
            }
            "makeup_gain" => { handle.set_makeup_gain(value as f32, tween); true }
            "mix" => { handle.set_mix(value as f32, tween); true }
            _ => false,
        }
    })
}

// ─── Delay ───

/// Creates a delay effect factory.
///
/// Build-time params: `delay_time` (f64, seconds — default 0.5), `feedback` (f64, dB),
/// `mix` (f64, 0.0–1.0).
///
/// Runtime params: `feedback`, `mix`.
///
/// Note: `delay_time` is set at build time only. For feedback loop effects,
/// write a custom factory using [`kiba_effect_factory!`].
pub fn delay() -> Box<dyn EffectFactory> {
    crate::kiba_effect_factory!(|params| {
        kira::effect::delay::DelayBuilder::new()
            .delay_time(std::time::Duration::from_secs_f64(
                params.float_or("delay_time", 0.5),
            ))
            .feedback(params.float_or("feedback", -6.0) as f32)
            .mix(params.float_or("mix", 0.5) as f32)
    } => |handle: kira::effect::delay::DelayHandle, name, value, tween| {
        match name {
            "feedback" => { handle.set_feedback(value as f32, tween); true }
            "mix" => { handle.set_mix(value as f32, tween); true }
            _ => false,
        }
    })
}

// ─── Distortion ───

/// Creates a distortion effect factory.
///
/// Build-time params: `kind` (string: "HardClip" or "SoftClip"), `drive` (f64, dB),
/// `mix` (f64, 0.0–1.0).
///
/// Runtime params: `drive`, `mix`.
pub fn distortion() -> Box<dyn EffectFactory> {
    crate::kiba_effect_factory!(|params| {
        let kind = match params.string_or("kind", "HardClip") {
            "SoftClip" => kira::effect::distortion::DistortionKind::SoftClip,
            _ => kira::effect::distortion::DistortionKind::HardClip,
        };
        kira::effect::distortion::DistortionBuilder::new()
            .kind(kind)
            .drive(params.float_or("drive", 0.0) as f32)
            .mix(params.float_or("mix", 1.0) as f32)
    } => |handle: kira::effect::distortion::DistortionHandle, name, value, tween| {
        match name {
            "drive" => { handle.set_drive(value as f32, tween); true }
            "mix" => { handle.set_mix(value as f32, tween); true }
            _ => false,
        }
    })
}

// ─── EQ Filter ───

/// Creates an EQ filter effect factory.
///
/// Build-time params: `kind` (string: "Bell", "LowShelf", or "HighShelf"),
/// `frequency` (f64, Hz), `gain` (f64, dB), `q` (f64).
///
/// Runtime params: `frequency`, `gain`, `q`.
pub fn eq_filter() -> Box<dyn EffectFactory> {
    crate::kiba_effect_factory!(|params| {
        let kind = match params.string_or("kind", "Bell") {
            "LowShelf" => kira::effect::eq_filter::EqFilterKind::LowShelf,
            "HighShelf" => kira::effect::eq_filter::EqFilterKind::HighShelf,
            _ => kira::effect::eq_filter::EqFilterKind::Bell,
        };
        kira::effect::eq_filter::EqFilterBuilder::new(
            kind,
            params.float_or("frequency", 1000.0),
            params.float_or("gain", 0.0) as f32,
            params.float_or("q", 1.0),
        )
    } => |handle: kira::effect::eq_filter::EqFilterHandle, name, value, tween| {
        match name {
            "frequency" => { handle.set_frequency(value, tween); true }
            "gain" => { handle.set_gain(value as f32, tween); true }
            "q" => { handle.set_q(value, tween); true }
            _ => false,
        }
    })
}

// ─── Filter ───

/// Creates a filter effect factory.
///
/// Build-time params: `mode` (string: "LowPass", "HighPass", "BandPass", or "Notch"),
/// `cutoff` (f64, Hz), `resonance` (f64, 0.0–1.0), `mix` (f64, 0.0–1.0).
///
/// Runtime params: `cutoff`, `resonance`, `mix`.
pub fn filter() -> Box<dyn EffectFactory> {
    crate::kiba_effect_factory!(|params| {
        let mode = match params.string_or("mode", "LowPass") {
            "HighPass" => kira::effect::filter::FilterMode::HighPass,
            "BandPass" => kira::effect::filter::FilterMode::BandPass,
            "Notch" => kira::effect::filter::FilterMode::Notch,
            _ => kira::effect::filter::FilterMode::LowPass,
        };
        kira::effect::filter::FilterBuilder::new()
            .mode(mode)
            .cutoff(params.float_or("cutoff", 1000.0))
            .resonance(params.float_or("resonance", 0.0))
            .mix(params.float_or("mix", 1.0) as f32)
    } => |handle: kira::effect::filter::FilterHandle, name, value, tween| {
        match name {
            "cutoff" => { handle.set_cutoff(value, tween); true }
            "resonance" => { handle.set_resonance(value, tween); true }
            "mix" => { handle.set_mix(value as f32, tween); true }
            _ => false,
        }
    })
}

// ─── Panning Control ───

/// Creates a panning control effect factory.
///
/// Build-time params: `panning` (f64, 0.0 = center, negative = left, positive = right).
///
/// Runtime params: `panning`.
pub fn panning_control() -> Box<dyn EffectFactory> {
    crate::kiba_effect_factory!(|params| {
        kira::effect::panning_control::PanningControlBuilder(
            kira::Panning(params.float_or("panning", 0.0) as f32).into()
        )
    } => |handle: kira::effect::panning_control::PanningControlHandle, name, value, tween| {
        match name {
            "panning" => { handle.set_panning(value as f32, tween); true }
            _ => false,
        }
    })
}

// ─── Reverb ───

/// Creates a reverb effect factory.
///
/// Build-time params: `feedback` (f64, 0.0–1.0), `damping` (f64, 0.0–1.0),
/// `stereo_width` (f64, 0.0–1.0), `mix` (f64, 0.0–1.0).
///
/// Runtime params: all of the above.
pub fn reverb() -> Box<dyn EffectFactory> {
    crate::kiba_effect_factory!(|params| {
        kira::effect::reverb::ReverbBuilder::new()
            .feedback(params.float_or("feedback", 0.9))
            .damping(params.float_or("damping", 0.1))
            .stereo_width(params.float_or("stereo_width", 1.0))
            .mix(params.float_or("mix", 0.5) as f32)
    } => |handle: kira::effect::reverb::ReverbHandle, name, value, tween| {
        match name {
            "feedback" => { handle.set_feedback(value, tween); true }
            "damping" => { handle.set_damping(value, tween); true }
            "stereo_width" => { handle.set_stereo_width(value, tween); true }
            "mix" => { handle.set_mix(value as f32, tween); true }
            _ => false,
        }
    })
}

// ─── Volume Control ───

/// Creates a volume control effect factory.
///
/// Build-time params: `volume` (f64, dB — 0.0 = unity gain).
///
/// Runtime params: `volume`.
pub fn volume_control() -> Box<dyn EffectFactory> {
    crate::kiba_effect_factory!(|params| {
        kira::effect::volume_control::VolumeControlBuilder::new(
            params.float_or("volume", 0.0) as f32,
        )
    } => |handle: kira::effect::volume_control::VolumeControlHandle, name, value, tween| {
        match name {
            "volume" => { handle.set_volume(value as f32, tween); true }
            _ => false,
        }
    })
}

// ─── Convenience Registration ───

/// Register all Kira effects with their standard names.
///
/// This registers: `Compressor`, `Delay`, `Distortion`, `EqFilter`, `Filter`,
/// `PanningControl`, `Reverb`, `VolumeControl`.
///
/// Call this from a startup system, or use [`KiraEffectsPlugin`] instead.
pub fn register_defaults(effects: &mut EffectRegistry) {
    effects.register("Compressor", compressor());
    effects.register("Delay", delay());
    effects.register("Distortion", distortion());
    effects.register("EqFilter", eq_filter());
    effects.register("Filter", filter());
    effects.register("PanningControl", panning_control());
    effects.register("Reverb", reverb());
    effects.register("VolumeControl", volume_control());
}

// ─── Bevy Plugin ───

/// Bevy plugin that registers all Kira effects with their standard names.
///
/// Add this plugin so you don't need to register effects manually:
///
/// ```ignore
/// App::new()
///     .add_plugins(DefaultPlugins)
///     .add_plugins(GameAudioPlugin)
///     .add_plugins(KiraEffectsPlugin)
///     // ...
/// ```
///
/// If you need custom names or want to mix libraries, skip this plugin
/// and call [`register_defaults`] or register individual factories:
///
/// ```ignore
/// fn setup(mut effects: ResMut<EffectRegistry>) {
///     effects.register("MyReverb", kibaudio::effects::kira_effects::reverb());
/// }
/// ```
pub struct KiraEffectsPlugin;

impl Plugin for KiraEffectsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<EffectRegistry>();
        app.add_systems(Startup, register_kira_effects_system);
    }
}

fn register_kira_effects_system(mut effects: ResMut<EffectRegistry>) {
    register_defaults(&mut effects);
    info!(
        "KiraEffectsPlugin: registered {} effects",
        effects.registered_names().len()
    );
}

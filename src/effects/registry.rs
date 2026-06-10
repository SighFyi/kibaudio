use bevy::prelude::*;
use kira::effect::Effect;
use kira::Frame;
use kira::info::Info;
use kira::track::{TrackBuilder, SendTrackBuilder};
use kira::Tween;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::config::EffectParams;

/// Trait for runtime control of an effect instance on a bus.
///
/// Each effect handle wraps a Kira effect handle (e.g. `ReverbHandle`) and
/// maps string parameter names to the typed setter methods. This enables
/// snapshots and `set_effect_param()` to tween effect parameters at runtime
/// without knowing the concrete effect type.
///
/// # Example
/// ```ignore
/// impl EffectHandle for MyReverbHandle {
///     fn set_param(&mut self, name: &str, value: f64, tween: Tween) -> bool {
///         match name {
///             "mix" => { self.0.set_mix(value as f32, tween); true }
///             "damping" => { self.0.set_damping(value, tween); true }
///             _ => false,
///         }
///     }
/// }
/// ```
pub trait EffectHandle: Send + Sync {
    /// Set a named parameter to a value with a tween.
    /// Returns `true` if the parameter was recognized, `false` otherwise.
    fn set_param(&mut self, name: &str, value: f64, tween: Tween) -> bool;

    /// Bypass this effect (skip all processing on the audio thread).
    /// When bypassed, audio passes through unchanged — zero CPU cost.
    ///
    /// The default implementation does nothing; the `kiba_effect!` macro
    /// automatically generates a working implementation.
    fn set_bypass(&mut self, _bypassed: bool) {}
}
/// Wraps a Kira `EffectBuilder` to inject a bypass flag around the built `Effect`.
///
/// When bypassed, `process()` returns immediately without touching the audio buffer.
/// The `Handle` type from the inner builder is preserved — callers still get the
/// original handle for parameter control.
///
/// Created automatically by the `kiba_effect!` macro — game code never constructs this directly.
pub struct BypassableEffectBuilder<B> {
    inner: B,
    /// Shared with the `BypassableEffect` on the audio thread.
    pub bypassed: Arc<AtomicBool>,
}

impl<B> BypassableEffectBuilder<B> {
    /// Internal constructor used by the `kiba_effect!` macro.
    #[doc(hidden)]
    pub fn __new(inner: B, bypassed: Arc<AtomicBool>) -> Self {
        Self { inner, bypassed }
    }
}

impl<B: kira::effect::EffectBuilder> kira::effect::EffectBuilder for BypassableEffectBuilder<B> {
    type Handle = B::Handle;

    fn build(self) -> (Box<dyn Effect>, Self::Handle) {
        let (effect, handle) = self.inner.build();
        let wrapped = Box::new(BypassableEffect {
            inner: effect,
            bypassed: self.bypassed,
        });
        (wrapped, handle)
    }
}

/// Runtime wrapper around a boxed `Effect` that checks a shared bypass flag.
struct BypassableEffect {
    inner: Box<dyn Effect>,
    bypassed: Arc<AtomicBool>,
}

impl Effect for BypassableEffect {
    fn init(&mut self, sample_rate: u32, internal_buffer_size: usize) {
        self.inner.init(sample_rate, internal_buffer_size);
    }

    fn on_change_sample_rate(&mut self, sample_rate: u32) {
        self.inner.on_change_sample_rate(sample_rate);
    }

    fn on_start_processing(&mut self) {
        self.inner.on_start_processing();
    }

    fn process(&mut self, input: &mut [Frame], dt: f64, info: &Info) {
        if self.bypassed.load(Ordering::Relaxed) {
            return;
        }
        self.inner.process(input, dt, info);
    }
}

/// Trait for constructing a Kira effect from RON parameters.
///
/// Implement this for each effect type, then register it with `EffectRegistry`.
/// The library ships with no built-in implementations — game code registers
/// all effects it uses (including Kira's own reverb, compressor, etc.).
///
/// # TrackBuilder vs SendTrackBuilder
/// Kira's two builder types both have `add_effect` but don't share a trait.
/// That's why this trait has two methods. Use the `kiba_effect!` macro to
/// avoid writing the same construction logic twice.
///
/// # Effect Handles
/// If the factory returns `Some(Box<dyn EffectHandle>)`, the engine stores the
/// handle for runtime parameter control via snapshots and `set_effect_param()`.
/// Return `None` for fire-and-forget effects that don't need runtime tweaking.
pub trait EffectFactory: Send + Sync {
    /// Add this effect to a regular bus (sub track).
    /// Returns an optional handle for runtime parameter control.
    fn apply_to_track(
        &self,
        params: &EffectParams,
        builder: &mut TrackBuilder,
    ) -> Option<Box<dyn EffectHandle>>;

    /// Add this effect to a send bus (send track).
    /// Returns an optional handle for runtime parameter control.
    fn apply_to_send(
        &self,
        params: &EffectParams,
        builder: &mut SendTrackBuilder,
    ) -> Option<Box<dyn EffectHandle>>;
}

/// Registry of named effect factories. Game code registers factories at startup,
/// and the mixer builder looks them up by name when constructing the Kira track graph.
///
/// # Example
/// ```ignore
/// fn register_effects(mut effects: ResMut<EffectRegistry>) {
///     kiba_effect!(effects, "Reverb", |params| {
///         ReverbBuilder::new()
///             .mix(params.float_or("mix", 0.3) as f32)
///             .damping(params.float_or("damping", 0.5))
///     });
/// }
/// ```
#[derive(Resource, Default)]
pub struct EffectRegistry {
    factories: HashMap<String, Box<dyn EffectFactory>>,
}

impl EffectRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register an effect factory by name.
    /// The name must match the RON effect name (e.g. "Reverb", "BitCrush").
    pub fn register(&mut self, name: impl Into<String>, factory: Box<dyn EffectFactory>) {
        self.factories.insert(name.into(), factory);
    }

    /// Look up a factory by name.
    pub fn get(&self, name: &str) -> Option<&dyn EffectFactory> {
        self.factories.get(name).map(|f| f.as_ref())
    }

    /// Check if an effect name is registered.
    pub fn has(&self, name: &str) -> bool {
        self.factories.contains_key(name)
    }

    /// List all registered effect names.
    pub fn registered_names(&self) -> Vec<&str> {
        self.factories.keys().map(|s| s.as_str()).collect()
    }
}

/// Macro to create an effect factory without registering it.\n///
/// Returns a `Box<dyn EffectFactory>` that can be registered under any name.
/// This is the building block for community effect libraries — library authors
/// provide factory functions, game developers choose the names.
///
/// # Basic form (no runtime control)
/// ```ignore
/// let factory = kiba_effect_factory!(|params| {
///     ReverbBuilder::new()
///         .mix(params.float_or("mix", 0.3) as f32)
///         .damping(params.float_or("damping", 0.5))
/// });
/// effects.register("MyReverb", factory);
/// ```
///
/// # With runtime handle (enables snapshots + set_effect_param)
/// ```ignore
/// let factory = kiba_effect_factory!(|params| {
///     ReverbBuilder::new()
///         .mix(params.float_or("mix", 0.3) as f32)
/// } => |handle: ReverbHandle, name, value, tween| {
///     match name {
///         "mix" => { handle.set_mix(value as f32, tween); true }
///         _ => false,
///     }
/// });
/// effects.register("Reverb", factory);
/// ```
#[macro_export]
macro_rules! kiba_effect_factory {
    // Basic form — no runtime handle
    (|$params:ident| $body:expr) => {{
        struct __KibaEffectFactory;

        impl $crate::effects::registry::EffectFactory for __KibaEffectFactory {
            fn apply_to_track(
                &self,
                $params: &$crate::effects::config::EffectParams,
                builder: &mut kira::track::TrackBuilder,
            ) -> Option<Box<dyn $crate::effects::registry::EffectHandle>> {
                let bypassed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let effect = $body;
                let wrapper = $crate::effects::registry::BypassableEffectBuilder::__new(effect, bypassed.clone());
                builder.add_effect(wrapper);

                struct __KibaBypassOnlyHandle {
                    bypassed: std::sync::Arc<std::sync::atomic::AtomicBool>,
                }
                impl $crate::effects::registry::EffectHandle for __KibaBypassOnlyHandle {
                    fn set_param(&mut self, _: &str, _: f64, _: kira::Tween) -> bool { false }
                    fn set_bypass(&mut self, bypassed: bool) {
                        self.bypassed.store(bypassed, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                Some(Box::new(__KibaBypassOnlyHandle { bypassed }))
            }

            fn apply_to_send(
                &self,
                $params: &$crate::effects::config::EffectParams,
                builder: &mut kira::track::SendTrackBuilder,
            ) -> Option<Box<dyn $crate::effects::registry::EffectHandle>> {
                let bypassed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let effect = $body;
                let wrapper = $crate::effects::registry::BypassableEffectBuilder::__new(effect, bypassed.clone());
                builder.add_effect(wrapper);

                struct __KibaBypassOnlyHandle {
                    bypassed: std::sync::Arc<std::sync::atomic::AtomicBool>,
                }
                impl $crate::effects::registry::EffectHandle for __KibaBypassOnlyHandle {
                    fn set_param(&mut self, _: &str, _: f64, _: kira::Tween) -> bool { false }
                    fn set_bypass(&mut self, bypassed: bool) {
                        self.bypassed.store(bypassed, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                Some(Box::new(__KibaBypassOnlyHandle { bypassed }))
            }
        }

        Box::new(__KibaEffectFactory) as Box<dyn $crate::effects::registry::EffectFactory>
    }};

    // Extended form — with runtime handle for parameter control
    (|$params:ident| $body:expr
     => |$handle:ident : $handle_ty:ty, $pname:ident, $pvalue:ident, $ptween:ident| $handler:expr
    ) => {{
        struct __KibaEffectHandle {
            inner: $handle_ty,
            bypassed: std::sync::Arc<std::sync::atomic::AtomicBool>,
        }

        impl $crate::effects::registry::EffectHandle for __KibaEffectHandle {
            fn set_param(&mut self, $pname: &str, $pvalue: f64, $ptween: kira::Tween) -> bool {
                let $handle = &mut self.inner;
                $handler
            }

            fn set_bypass(&mut self, bypassed: bool) {
                self.bypassed.store(bypassed, std::sync::atomic::Ordering::Relaxed);
            }
        }

        struct __KibaEffectFactory;

        impl $crate::effects::registry::EffectFactory for __KibaEffectFactory {
            fn apply_to_track(
                &self,
                $params: &$crate::effects::config::EffectParams,
                builder: &mut kira::track::TrackBuilder,
            ) -> Option<Box<dyn $crate::effects::registry::EffectHandle>> {
                let bypassed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let effect = $body;
                let wrapper = $crate::effects::registry::BypassableEffectBuilder::__new(effect, bypassed.clone());
                let handle = builder.add_effect(wrapper);
                Some(Box::new(__KibaEffectHandle { inner: handle, bypassed }))
            }

            fn apply_to_send(
                &self,
                $params: &$crate::effects::config::EffectParams,
                builder: &mut kira::track::SendTrackBuilder,
            ) -> Option<Box<dyn $crate::effects::registry::EffectHandle>> {
                let bypassed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let effect = $body;
                let wrapper = $crate::effects::registry::BypassableEffectBuilder::__new(effect, bypassed.clone());
                let handle = builder.add_effect(wrapper);
                Some(Box::new(__KibaEffectHandle { inner: handle, bypassed }))
            }
        }

        Box::new(__KibaEffectFactory) as Box<dyn $crate::effects::registry::EffectFactory>
    }};
}

/// Macro to create and register an effect factory in one call.
///
/// This is a convenience wrapper around [`kiba_effect_factory!`] that immediately
/// registers the factory under the given name. Use this for one-off effects
/// in game code. Library authors should use `kiba_effect_factory!` instead
/// so users can choose the registration name.
///
/// # Basic form (no runtime control)
/// ```ignore
/// kiba_effect!(effects, "Reverb", |params| {
///     ReverbBuilder::new()
///         .mix(params.float_or("mix", 0.3) as f32)
///         .damping(params.float_or("damping", 0.5))
/// });
/// ```
///
/// # With runtime handle (enables snapshots + set_effect_param)
/// ```ignore
/// kiba_effect!(effects, "Reverb", |params| {
///     ReverbBuilder::new()
///         .mix(params.float_or("mix", 0.3) as f32)
///         .damping(params.float_or("damping", 0.5))
/// } => |handle: ReverbHandle, name, value, tween| {
///     match name {
///         "mix" => { handle.set_mix(value as f32, tween); true }
///         "damping" => { handle.set_damping(value, tween); true }
///         _ => false,
///     }
/// });
/// ```
#[macro_export]
macro_rules! kiba_effect {
    // Basic form — no runtime handle
    ($registry:expr, $name:expr, |$params:ident| $body:expr) => {{
        let factory = $crate::kiba_effect_factory!(|$params| $body);
        $registry.register($name, factory);
    }};

    // Extended form — with runtime handle for parameter control
    ($registry:expr, $name:expr, |$params:ident| $body:expr
     => |$handle:ident : $handle_ty:ty, $pname:ident, $pvalue:ident, $ptween:ident| $handler:expr
    ) => {{
        let factory = $crate::kiba_effect_factory!(
            |$params| $body
            => |$handle : $handle_ty, $pname, $pvalue, $ptween| $handler
        );
        $registry.register($name, factory);
    }};
}


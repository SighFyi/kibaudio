//! Convenience helpers for common audio patterns.
//!
//! These are game-side utilities that compose kibaudio's core API into
//! reusable patterns. They don't add engine features — they're just
//! state machines that call `AudioDirector` methods at the right time.

use bevy::prelude::*;
use crate::director::{AudioDirector, SoundInstanceId};

/// A press-hold-release sound sequence. Manages three separate sound events
/// as a single logical interaction:
///
/// 1. **Press** — plays immediately when `press()` is called
/// 2. **Hold** — starts automatically after a configurable delay (looping)
/// 3. **Release** — plays when `release()` is called (after a configurable delay)
///
/// Stopping the sequence at any point cleans up all active sounds.
///
/// # Example
/// ```rust,ignore
/// // Setup — define the three event names and timing
/// let mut button_sound = SoundSequence::new(
///     "ui/click/press",
///     "ui/click/hold",
///     "ui/click/release",
/// );
///
/// // In your system:
/// if keys.just_pressed(KeyCode::Space) {
///     button_sound.press(&audio);
/// }
/// if keys.just_released(KeyCode::Space) {
///     button_sound.release(&audio);
/// }
/// // Call tick() every frame to advance internal timers
/// button_sound.tick(time.delta_secs(), &audio);
/// ```
pub struct SoundSequence {
    press_event: String,
    hold_event: String,
    release_event: String,

    /// Delay before hold starts after press (seconds). Default: 0.0 — set via `with_hold_delay`.
    pub hold_delay: f32,
    /// Delay before release plays after release() is called (seconds). Default: 0.0 — set via `with_release_delay`.
    pub release_delay: f32,
    /// Fade duration when stopping the hold sound (seconds). Default: 0.0 — set via `with_hold_fade_out`.
    pub hold_fade_out: f64,

    // Internal state
    press_instance: Option<SoundInstanceId>,
    hold_instance: Option<SoundInstanceId>,
    hold_timer: Option<f32>,
    release_timer: Option<f32>,
    state: SequenceState,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum SequenceState {
    Idle,
    Pressed,
    Releasing,
}

impl SoundSequence {
    /// Create a new press-hold-release sequence with the given event names.
    /// Accepts `&str`, `String`, or codegen'd enums (anything implementing `AsRef<str>`).
    pub fn new(
        press: impl AsRef<str>,
        hold: impl AsRef<str>,
        release: impl AsRef<str>,
    ) -> Self {
        Self {
            press_event: press.as_ref().to_string(),
            hold_event: hold.as_ref().to_string(),
            release_event: release.as_ref().to_string(),
            hold_delay: 0.,
            release_delay: 0.,
            hold_fade_out: 0.,
            press_instance: None,
            hold_instance: None,
            hold_timer: None,
            release_timer: None,
            state: SequenceState::Idle,
        }
    }

    /// Set the delay before the hold sound starts (seconds).
    pub fn with_hold_delay(mut self, delay: f32) -> Self {
        self.hold_delay = delay;
        self
    }

    /// Set the delay before the release sound plays (seconds).
    pub fn with_release_delay(mut self, delay: f32) -> Self {
        self.release_delay = delay;
        self
    }

    /// Set the fade-out duration for the hold sound (seconds).
    pub fn with_hold_fade_out(mut self, fade: f64) -> Self {
        self.hold_fade_out = fade;
        self
    }

    /// Trigger the press. Plays the press sound immediately and schedules the hold.
    pub fn press(&mut self, audio: &AudioDirector) {
        // Clean up any previous sequence
        self.stop_all(audio);

        self.press_instance = Some(audio.play(&self.press_event));
        self.hold_timer = Some(self.hold_delay);
        self.state = SequenceState::Pressed;
    }

    /// Trigger the release. Stops press and hold, schedules the release sound.
    pub fn release(&mut self, audio: &AudioDirector) {
        // Cancel hold timer if it hasn't fired yet
        self.hold_timer = None;

        // Stop the hold loop
        if let Some(id) = self.hold_instance.take() {
            audio.stop_instance(id, self.hold_fade_out);
        }

        // Schedule release sound
        self.release_timer = Some(self.release_delay);
        self.state = SequenceState::Releasing;
    }

    /// Advance internal timers. Call every frame with `time.delta_secs()`.
    pub fn tick(&mut self, dt: f32, audio: &AudioDirector) {
        // Tick hold delay
        if let Some(ref mut timer) = self.hold_timer {
            *timer -= dt;
            if *timer <= 0.0 {
                self.hold_timer = None;
                self.hold_instance = Some(audio.play(&self.hold_event));
            }
        }

        // Tick release delay
        if let Some(ref mut timer) = self.release_timer {
            *timer -= dt;
            if *timer <= 0.0 {
                self.release_timer = None;
                audio.play(&self.release_event);
                self.state = SequenceState::Idle;
            }
        }
    }

    /// Stop everything immediately. Cancels all timers and stops all active sounds.
    pub fn stop_all(&mut self, audio: &AudioDirector) {
        self.hold_timer = None;
        self.release_timer = None;
        if let Some(id) = self.press_instance.take() {
            audio.stop_instance(id, 0.05);
        }
        if let Some(id) = self.hold_instance.take() {
            audio.stop_instance(id, 0.05);
        }
        self.state = SequenceState::Idle;
    }

    /// Whether the sequence is currently in the pressed state (press or hold active).
    pub fn is_pressed(&self) -> bool {
        self.state == SequenceState::Pressed
    }

    /// Whether the sequence is in the releasing state (waiting to play release sound).
    pub fn is_releasing(&self) -> bool {
        self.state == SequenceState::Releasing
    }

    /// Whether the sequence is idle (nothing playing or pending).
    pub fn is_idle(&self) -> bool {
        self.state == SequenceState::Idle
    }
}

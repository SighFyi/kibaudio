use bevy::prelude::*;

/// Fires on every beat. Populated with full musical context.
#[derive(Event, Clone)]
pub struct BeatPulse {
    pub beat: u32,
    pub bar: u32,
    pub beat_in_bar: u32,
    pub segment_beat: u32,
}

/// Fires on the first beat of every bar.
#[derive(Event, Clone)]
pub struct DownbeatPulse {
    pub bar: u32,
}

/// Fires when a named marker in the arrangement is crossed.
#[derive(Event, Clone)]
pub struct MarkerHit {
    pub marker: String,
    pub segment: String,
}

/// Fires at the start of every segment (including self-loops).
#[derive(Event, Clone)]
pub struct SegmentStarted {
    pub segment: String,
}

/// Parameter-gated downbeat — fires only when combat's `loop` segment
/// is active AND intensity is ≥ 0.5.
#[derive(Event, Clone)]
pub struct IntenseDownbeat;

/// Fires 100ms BEFORE the `drop` marker — useful for scheduling a
/// visual cue whose impact frame should land on the drop.
#[derive(Event, Clone)]
pub struct DropApproaching;

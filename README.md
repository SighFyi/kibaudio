# kibaudio

A data driven audio middleware plugin for [Bevy](https://bevyengine.org/), built on [Kira](https://github.com/tesselode/kira). Designed for games that need professional audio features: hierarchical bus routing, adaptive music, spatial audio, mix snapshots, and per instance sound control. All configured through RON files rather than code.

```
bevy 0.18 · kira 0.12 · rust edition 2024
```

---

### Warning

I used a heavy amount of vibe coding for this project. This is an audio engine used to fill a need for my personal projects that I thought may be useful to others. There's still a few features and incomplete examples "I'm working" on. If it's at all interesting to you, a star or feature request will help me gauge if it's worth maintaing for more than my own projects.

---

## Quick Start

```rust
use bevy::prelude::*;
use kibaudio::prelude::*;

fn main() {
    App::new()
        .add_plugins(DefaultPlugins)
        .add_plugins(GameAudioPlugin)
        .add_systems(Update, gameplay)
        .run();
}

fn gameplay(audio: Res<AudioDirector>, keys: Res<ButtonInput<KeyCode>>) {
    if keys.just_pressed(KeyCode::Space) {
        audio.play("sfx/footstep");
    }
}
```

No preloading ceremony needed: by default ([`AssetLoadMode::EagerAll`](#asset-loading))
every event and arrangement under `audio/` is discovered at startup and its audio
pre-decoded. Gate your loading screen on `AudioQuery::all_loaded()` for guaranteed
hitch-free first play.

### Asset Layout

Events are organized by category with audio files colocated next to their configs. Three event file patterns are supported:

```
assets/audio/
├── mixer.ron                              # Bus hierarchy + effects
│
├── events/                                # Sound events by category
│   ├── sfx/
│   │   ├── footstep/                      # directory-based: play as "sfx/footstep"
│   │   │   ├── event.ron                  #   config (named event.ron)
│   │   │   ├── footstep_01.ogg            #   colocated audio
│   │   │   └── footstep_02.ogg
│   │   └── explosion.event.ron            # file-based: play as "sfx/explosion"
│   └── ui/
│       └── click/
│           ├── press.event.ron            # play as "ui/click/press"
│           ├── press.ogg
│           ├── hold.event.ron             # play as "ui/click/hold"
│           └── release.event.ron          # play as "ui/click/release"
│
├── snapshots/                             # Mix snapshots (one file per snapshot)
│   ├── underwater.snapshot.ron            # activate as "underwater"
│   └── combat/
│       └── intense.snapshot.ron           # activate as "combat/intense"
│
└── arrangements/                          # Music arrangements
    ├── explore.arrangement.ron
    ├── combat.arrangement.ron
    └── transitions.ron                    # Music mode routing (optional)
```

Event names are the path relative to `events/`. Bare filenames in RON configs (like `"footstep_01.ogg"`) resolve relative to the directory containing the event file.

### Custom Paths

All paths are relative to Bevy's asset directory (`AssetPlugin::file_path`,
typically `assets/`). Insert `AudioConfig` **before** adding the plugin:

```rust
app.insert_resource(AudioConfig {
    mixer_path: "sound/mixer.ron".to_string(),
    events_path: "sound/events".to_string(),
    snapshots_path: "sound/snapshots".to_string(),
    arrangements_path: "sound/arrangements".to_string(),
    transitions_path: "sound/arrangements/transitions.ron".to_string(),
    ..default()
})
.add_plugins(GameAudioPlugin);
```

### Asset Loading

`AudioConfig::load_mode` controls how aggressively assets load at startup:

| Mode | Behavior |
|---|---|
| `EagerAll` (default) | Scan `events_path` + `arrangements_path`, register everything, pre-decode all referenced audio. Everything plays instantly once loaded. |
| `EagerConfigs` | Scan and load all RON configs, but decode audio lazily on first play. Use for huge catalogs where memory matters more than first-play latency. |
| `Manual` | No auto-discovery. Game code drives `EventRegistry::preload_events` / `AudioDirector::preload_stems` explicitly (DLC-style asset packs). |

Track progress from any system:

```rust
fn loading_screen(query: Res<AudioQuery>, mut next: ResMut<NextState<AppState>>) {
    let (loaded, total) = query.load_progress();   // events + music stems combined
    if query.all_loaded() {
        next.set(AppState::Playing);
    }
}
```

### Hot Reload

Enable Bevy's file watcher and config edits apply while the game runs:

```toml
# Cargo.toml — dev builds only
bevy = { version = "0.18", features = ["file_watcher"] }
```

| Asset | Live behavior |
|---|---|
| Sound events | Next play of the event; new audio files preload automatically |
| Audio files | Re-decoded; next play (or next stem start for music) |
| Snapshots | Active snapshots re-apply immediately |
| Arrangements | Param bindings + flow rules are live; stem changes at the next segment boundary |
| Music transitions | Next mode change |
| Mixer | Volumes, numeric effect params, duck rules, send levels apply live |

Structural mixer changes — buses or effects added/removed/reordered, routing
changes, non-numeric params like a filter's `mode` — can't be applied to a
built Kira track graph; they log a warning and require a restart.

---

## Sound Events

All fields have sensible defaults — a minimal event is just a file reference:

```ron
(playlist: (sounds: [( file: "click.ogg" )]))
```

Full example:

```ron
(
    bus: "sfx",                                    // default: "sfx"
    playlist: (
        mode: RandomNoRepeat,                      // default: Sequential
        sounds: [
            ( file: "footstep_01.ogg" ),           // bare name → colocated file
            ( file: "footstep_02.ogg" ),
            ( file: "footstep_03.ogg" ),
        ],
    ),
    pitch: ( base: 1.0, variance: (-0.05, 0.05) ),
    volume: ( variance: (-2.0, 0.0) ),
    max_instances: 4,                              // default: 8
    steal: Oldest,                                 // default: Oldest
    cooldown: 0.05,                                // default: 0.0
    looping: false,                                // default: false
    fade_in: 0.0,                                  // default: 0.0
)
```

| Field | Default | Description |
|---|---|---|
| `bus` | `"sfx"` | Mixer bus to route through |
| `playlist.mode` | `Sequential` | `Sequential`, `RandomNoRepeat`, `Shuffle`, or `WeightedRandom` |
| `playlist.sounds` | `[]` | Audio file references, each with optional `weight` for `WeightedRandom` |
| `pitch` | `1.0, (0,0)` | Base pitch with random deviation range |
| `volume` | `0.0 dB, (0,0)` | Base volume (dB) with random deviation range |
| `max_instances` | `8` | Maximum simultaneous instances |
| `steal` | `Oldest` | `Oldest`, `Newest`, or `Quietest` |
| `cooldown` | `0.0` | Minimum seconds between plays |
| `looping` | `false` | Loop continuously until stopped |
| `fade_in` | `0.0` | Fade-in duration in seconds |

### Spatial Events

```ron
(
    playlist: (sounds: [( file: "engine_hum.ogg" )]),
    looping: true,
    spatial: (
        min_distance: 1.0,
        max_distance: 20.0,
        rolloff: InverseSquare,         // Linear, InverseSquare, Logarithmic
        spatialization_strength: 0.9,   // default: 0.75
    ),
)
```

### Layers

Events can include parameter-driven layers with curve mapping:

```ron
(
    playlist: (sounds: [( file: "engine_base.ogg" )]),
    looping: true,
    parameters: { "rpm": ( min: 0.0, max: 1.0, default: 0.0 ) },
    layers: [
        (
            file: "engine_turbo.ogg",
            looping: true,
            volume: Param("rpm", ( input: (0.0, 1.0), output: (-80.0, 0.0) )),
        ),
    ],
)
```

Curve types: `Linear` (default), `Logarithmic`, `Exponential`, `SCurve`, `Custom(exponent)`.

### Playback API

```rust
// Fire-and-forget
audio.play("sfx/footstep");

// Spatial
let id = audio.play_event("spatial/engine_hum", Some(position));

// Per-instance control
audio.set_instance_volume(id, -6.0, 0.3);
audio.set_instance_pitch(id, 1.5);
audio.seek_instance(id, 5.0);
audio.pause_instance(id, 0.1);
audio.resume_instance(id, 0.1);
audio.stop_instance(id, 2.0);

// Bulk
audio.stop_event("sfx/footstep", 0.5);
audio.stop_all(1.0);

// Spatial position (non-entity sounds)
audio.set_instance_position(id, new_pos);
```

### Querying State

```rust
fn my_system(query: Res<AudioQuery>) {
    if query.is_playing("sfx/footstep") { /* ... */ }
    let count = query.active_instance_count("sfx/explosion");
    if !query.is_instance_alive(my_sound) { /* finished */ }

    // Music state
    if let Some(seg) = &query.current_segment {
        info!("Segment: {} at beat {:.1}", seg, query.beat_clock);
    }

    // Bus volumes (for settings UI)
    let vol = query.bus_volume("master");
}
```

---

## Spatial Audio

```rust
// Tag your camera as the listener
commands.spawn((Camera3d::default(), AudioListener));

// Entity-tracked spatial sound
let id = audio.play_event("spatial/engine_hum", Some(Vec3::ZERO));
commands.entity(vehicle).insert(SpatialSound::new(id));
```

`SpatialSound` is automatically removed when the sound finishes.

---

## Mixer

Buses are **nested** — children are defined inside their parent. All fields optional — `()` is a valid empty bus.

Effects use map syntax: `{ "EffectName": { "param": value } }`.

```ron
(
    buses: {
        "master": (children: {
            "music": (
                volume: Some(-6.0),
                effects: [
                    { "Compressor": { "threshold": -18.0, "ratio": 4.0 } },
                ],
            ),
            "sfx": (children: {
                "sfx_impacts": (
                    effects: [
                        { "Filter": { "mode": "HighPass", "cutoff": 80.0 } },
                    ],
                    sends: { "room_reverb": -6.0 },
                ),
                "sfx_ui": (),
            }),
            "dialogue": (
                ducks: [ ( target: "music", amount: -9.0, fade: 0.3 ) ],
            ),
        }),
    },
    sends: {
        "room_reverb": (
            effects: [
                { "Reverb": { "mix": 0.4, "damping": 0.6 } },
            ],
        ),
    },
)
```

### Runtime Control

```rust
audio.set_bus_volume("sfx", -12.0, 0.5);
audio.set_master_volume(-6.0, 0.3);
audio.pause_bus("music", 0.3);
audio.resume_bus("music", 0.3);
audio.pause_all(0.3);
audio.resume_all(0.3);
audio.stop_all(1.0);
```

### Ducking

Ducking automatically reduces a target bus when the source bus has active sounds.

Bus volume is layered as `base + snapshot offset + duck amounts`:

- **Base** is the mixer.ron default, or the value last set via `set_bus_volume`
  — duck releases and snapshot deactivations return to the user's volume, not
  the config default.
- **Snapshot overrides** apply as offsets relative to the mixer default, so
  they compose with user volume instead of replacing it.
- **Multiple ducks** targeting the same bus stack additively, and each source
  releases only its own contribution.

---

## Effects

The easiest path is `KiraEffectsPlugin`, which registers all of Kira's built-in
effects under their standard names — `Compressor`, `Delay`, `Distortion`,
`EqFilter`, `Filter`, `PanningControl`, `Reverb`, `VolumeControl` — each with
full runtime parameter control and bypass:

```rust
app.add_plugins(GameAudioPlugin)
   .add_plugins(KiraEffectsPlugin);
```

For custom effects (or custom names), register factories at startup with the
`kiba_effect!` macro. The macro supports both a basic form (fire-and-forget)
and an extended form with runtime parameter control and bypass:

```rust
fn register_effects(mut effects: ResMut<EffectRegistry>) {
    // Basic — no runtime control
    kiba_effect!(effects, "Compressor", |params| {
        CompressorBuilder::new()
            .threshold(params.float_or("threshold", -20.0))
            .ratio(params.float_or("ratio", 4.0))
    });

    // Extended — with runtime handle for snapshots, set_effect_param, and bypass
    kiba_effect!(effects, "Reverb", |params| {
        ReverbBuilder::new()
            .mix(params.float_or("mix", 0.3) as f32)
            .damping(params.float_or("damping", 0.5))
    } => |handle: ReverbHandle, name, value, tween| {
        match name {
            "mix" => { handle.set_mix(value as f32, tween); true }
            "damping" => { handle.set_damping(value, tween); true }
            _ => false,
        }
    });
}
```

```rust
audio.set_effect_param("room_reverb", "Reverb", "mix", 0.8, 0.5);
audio.bypass_effect("sfx", "Compressor", true);   // bypass
audio.bypass_effect("sfx", "Compressor", false);  // restore
```

---

## Adaptive Music

### Arrangements

Arrangements define segments of audio stems with flow rules, pools, interrupts, and per-segment tempo/time signature:

```ron
(
    bpm: 140.0,

    // Declare every parameter the arrangement reads. Stem ParamBindings,
    // pool / flow / interrupt conditions must only reference names declared
    // here — otherwise asset loading fails with a clear error.
    parameters: {
        "intensity": ( min: 0.0, max: 1.0, default: 0.0 ),
        "danger":    ( min: 0.0, max: 1.0, default: 0.0 ),
    },

    segments: {
        "buildup": (
            stems: {
                // No binding → Fixed(0.0 dB) — always at full volume.
                "drums": ( file: "audio/music/drums.ogg" ),
                "bass":  ( file: "audio/music/bass.ogg" ),
            },
            bars: 4,
            markers: { "hit": ( beat: 0 ) },
        ),
        "chorus": (
            bpm: Some(160.0),                 // per-segment tempo override
            time_signature: Some((3, 4)),     // per-segment meter override
            bars: 8,
            stems: {
                "all": ( file: "audio/music/chorus.ogg" ),
                // Smoothly fade this stem in as intensity goes 0.3 → 0.7.
                "lead": (
                    file: "audio/music/lead.ogg",
                    volume: Param("intensity",
                        (input: (0.3, 0.7), output: (-80.0, 0.0), curve: SCurve)),
                ),
            },
        ),
    },
    pools: {
        "combat_loops": (
            selection: RandomNoRepeat,
            entries: [
                ( segment: "loop_a" ),
                ( segment: "loop_b", weight: 2.0 ),
                ( segment: "loop_c", conditions: { "danger": (0.5, 1.0) } ),
            ],
        ),
    },
    flow: Some((
        entry: Segment("buildup"),
        rules: [
            ( from: Segment("buildup"), next: Pool("combat_loops"), exit_at: SectionEnd ),
        ],
    )),
    interrupts: {
        "boss_phase": (
            target: Segment("boss_climax"),
            exit_at: Beat,
            crossfade_beats: 2,
            stinger: Some("audio/sfx/roar.ogg"),
        ),
    },
)
```

Each stem can drive volume (and optionally pitch) from any declared parameter via a `ParamBinding`:

- `Fixed(db)` — constant volume in dB.
- `Param("name", (input: (a, b), output: (lo, hi), curve: ...))` — normalize the parameter over `input`, apply the curve (`Linear`, `Logarithmic`, `Exponential`, `SCurve`, or `Custom(n)`), then scale to `output`. This is the same RTPC mapping SFX layers use.

Different stems can bind to *different* parameters (e.g. lead on `intensity`, pad swells on `room_size`), giving smooth multi-dimensional layering without needing to pre-combine inputs.

| Segment Field | Default | Description |
|---|---|---|
| `stems` | — | Named audio tracks that play simultaneously |
| `bars` | `8` | Segment length in bars |
| `bpm` | arrangement default | Override tempo for this segment |
| `time_signature` | arrangement default | Override meter (e.g. `(3, 4)`) |
| `markers` | `{}` | Named beat positions — fire developer-defined events via `MusicCueRegistry::on(CueRule::on_marker(name), ...)` |

| Stem Field | Default | Description |
|---|---|---|
| `file` | — | Audio file path (relative to the arrangement, or `/asset-root/path`) |
| `play_mode` | inferred | `Loop`, `LoopAligned`, or `Once` (defaults to `Once` if `offset` is set, else `Loop`) |
| `offset` | `None` | Beat offset within the segment where this stem starts |
| `volume` | `Fixed(0.0)` | dB. Either `Fixed(db)` or `Param("name", mapping)` |
| `pitch` | `None` | Optional pitch multiplier. Same binding shape as `volume` |

Pool selection modes: `RandomNoRepeat` (default), `Sequential`, `Shuffle`, `WeightedRandom`.

Exit cues: `Immediate`, `Beat`, `BarEnd`, `SectionEnd`.

### Music Transitions

A single file mapping game modes to arrangements with per-pair transition rules:

```ron
(
    modes: {
        "explore": ( arrangement: Some("audio/arrangements/explore.arrangement.ron") ),
        "combat":  ( arrangement: Some("audio/arrangements/combat.arrangement.ron") ),
        "none":    ( arrangement: None ),
    },
    transitions: {
        ("explore", "combat"): ( exit_at: BarEnd, crossfade_beats: 4 ),
        ("combat", "explore"): ( exit_at: SectionEnd, crossfade_beats: 8 ),
    },
)
```

Transitions are optional — the file at `AudioConfig::transitions_path` (default
`"audio/arrangements/transitions.ron"`) is loaded if it exists and silently
skipped otherwise.

### Music API

```rust
audio.transition_music_to("combat");
audio.set_parameter("intensity", 0.7);
audio.trigger_interrupt("boss_phase");
```

### Beat Synchronization

```rust
fn sync(state: Res<MusicStateMachine>) {
    let frac = state.fractional_beat();           // 0.0-1.0 within beat
    let phase = state.bar_phase();                 // 0.0-1.0 within bar
    let to_beat = state.time_to_next_beat();       // seconds
    let ms_off = state.distance_to_nearest_beat_ms(); // rhythm games
}
```

Register cues to fire your own events on musical anchors. Nothing fires
unless registered — markers defined in RON do nothing until a cue targets
them.

```rust
#[derive(Event, Clone)]
struct Drop;

fn setup_cues(mut cues: ResMut<MusicCueRegistry>) {
    // Every beat (dynamic context)
    cues.on_with(CueRule::on_beat(), |ctx, cmd| {
        cmd.trigger(MyBeat { beat: ctx.beat, bar: ctx.bar });
    });

    // 100ms before the "drop" marker, only when intensity is high
    cues.on(
        CueRule::on_marker("drop")
            .offset(CueOffset::MsBefore(100.0))
            .when("intensity", 0.5..=1.0),
        Drop,
    );
}

app.add_observer(|_trigger: On<Drop>| { /* ... */ });
```

Anchors: `on_beat`, `on_downbeat`, `on_marker(name)`, `on_segment_start`,
`on_segment_end`. Offsets: `Exact`, `BeatsBefore/After`, `MsBefore/After`.
Filters: `.when(param, range)`, `.in_segment(name)`, `.in_mode(name)`.

---

## Mix Snapshots

Each snapshot is an individual `*.snapshot.ron` file, discovered automatically from the snapshots directory. Names are derived from file paths:

- `audio/snapshots/underwater.snapshot.ron` → `"underwater"`
- `audio/snapshots/combat/intense.snapshot.ron` → `"combat/intense"`

```ron
// audio/snapshots/underwater.snapshot.ron
(
    priority: 10,
    fade_in: 0.8,
    fade_out: 1.2,
    overrides: {
        "sfx": (
            volume: Some(-6.0),
            effects: { "Filter": { "cutoff": 800.0, "resonance": 0.7 } },
        ),
        "music": ( volume: Some(-12.0) ),
    },
)
```

Multiple snapshots can be active simultaneously — they stack by priority (lower number wins).

```rust
audio.activate_snapshot("underwater");
audio.deactivate_snapshot("underwater");
```

---

## Helpers

### SoundSequence

A press-hold-release helper for common interaction patterns (buttons, held abilities, charged attacks):

```rust
let mut seq = SoundSequence::new("ui/click/press", "ui/click/hold", "ui/click/release")
    .with_hold_delay(0.08)
    .with_release_delay(0.06)
    .with_hold_fade_out(0.1);

// In your system:
if pressed  { seq.press(&audio); }
if released { seq.release(&audio); }
seq.tick(time.delta_secs(), &audio);
```

The helper manages the state machine and timing — press sound plays immediately, hold loop starts after a delay, release sound fires on release with optional delay. Stopping at any point cleans up all active sounds.

---

## Type-Safe Codegen

The `kiba-codegen` CLI scans your RON configs and generates enums implementing `AsRef<str>`, `Display`, and `FromStr`:

```bash
kiba-codegen --assets assets/audio --output src/audio_ids.rs
kiba-codegen --assets assets/audio --output src/audio_ids.rs --check  # CI mode
```

### What It Generates

| Source | Enum | Example |
|---|---|---|
| `*.event.ron` / `event.ron` | `SfxEvent` | `SfxEvent::SfxFootstep` → `"sfx/footstep"` |
| `*.mixer.ron` | `Bus` | `Bus::SfxImpacts` → `"sfx_impacts"` |
| `*.snapshot.ron` | `Snapshot` | `Snapshot::Underwater` → `"underwater"` |
| `*.transitions.ron` | `MusicMode` | `MusicMode::Combat` → `"combat"` |
| event/arrangement params | `Param` | `Param::Intensity` → `"intensity"` |
| mixer/snapshot effects | `Effect` | `Effect::Reverb` → `"Reverb"` |

### Per-Arrangement Scoped Enums

Segments, pools, interrupts, and markers are scoped per-arrangement so names don't collide:

```rust
use audio_ids::arrange::combat::{Segment, Pool, Interrupt, Marker};
use audio_ids::arrange::explore::{Segment as ExploreSegment};

// combat::Segment::LoopA and explore::Segment::Intro coexist
```

### Directory and File Event Patterns

All three event file patterns produce the same result:

| File | Event Name | Variant |
|---|---|---|
| `events/sfx/footstep.event.ron` | `"sfx/footstep"` | `SfxEvent::SfxFootstep` |
| `events/sfx/footstep/event.ron` | `"sfx/footstep"` | `SfxEvent::SfxFootstep` |
| `events/sfx/footstep/.event.ron` | `"sfx/footstep"` | `SfxEvent::SfxFootstep` |

### Usage

```rust
use audio_ids::{SfxEvent, Bus, Snapshot};

audio.play(SfxEvent::SfxFootstep);
audio.set_bus_volume(Bus::Sfx, -12.0, 0.5);
audio.activate_snapshot(Snapshot::Underwater);

let event: SfxEvent = "sfx/footstep".parse().unwrap();
```

---

## Architecture

### System Schedule

```
Startup
  load_mixer_config
  load_music_transitions         (skipped if the file doesn't exist)
  auto_discover_arrangements     (scans arrangements directory; skipped under Manual)
  load_snapshot_configs          (scans snapshots directory)
  auto_discover_events           (scans events directory; skipped under Manual)

PreUpdate
  tick_music_clock

PostUpdate (chained)
  build_mixer_from_config
  auto_preload_event_audio       (EagerAll only)
  auto_preload_arrangement_stems (EagerAll only)
  validate_loaded_events
  sync_listener_position
  drain_commands
  process_music_commands
  apply_snapshots
  sync_spatial_positions
  sync_audio_playback
  cleanup_stopped_sounds
  cleanup_spatial_components
```

### Engine Structure

```
AudioEngine (NonSend)
├── manager         Kira AudioManager
├── mixer           MixerState (buses, effects, volumes, ducking)
├── instances       InstanceTracker (sounds, layers, spatial, listener)
├── stems           StemPlayback (active, crossfading, decaying, cache)
├── snapshots       SnapshotState (active, pending)
├── parameters      HashMap<String, f64>
└── pending_music_mode
```

### Headless Mode

If audio device init fails, the plugin continues without `AudioEngine`. Commands are accepted, the music state machine advances via `Time`, beat events fire — all gameplay logic works in tests and CI.

### Reflect Support

`SoundInstanceId`, `AudioListener`, `SpatialSound`, and `AudioQuery` implement `Reflect` for use with bevy_inspector_egui and similar tools.

---

## Gotchas

- **Effect syntax uses maps** — `{ "Reverb": { "mix": 0.4 } }` not `Reverb(mix: 0.4)`
- **Effects must be registered before mixer loads** — use a `Startup` system
- **Volume is in decibels** — `0.0` = full, `-6.0` ≈ half, `-80.0` = silent
- **First play may skip under `Manual`/`EagerConfigs` load modes** — the default `EagerAll` pre-decodes everything; in the other modes, preload critical events or accept that the first trigger of an unloaded event is dropped
- **Pitch is a rate multiplier** — `1.0` = normal, `2.0` = octave up, `0.5` = octave down
- **`Quietest` steal mode falls back to `Oldest`** — Kira doesn't expose per-handle volume
- **Pausing the music bus freezes the music clock** — `resume_bus` resumes it
- **Snapshot priority: lower = higher** — 10 beats 20
- **Only one AudioListener** — multiple entities log a warning, only first is used
- **Transitions are optional** — the file at `AudioConfig::transitions_path` is loaded only if it exists
- **Snapshots are per-file** — each `*.snapshot.ron` is one snapshot, names from file paths

---

## License

All code in this repository is dual-licensed under either MIT License or Apache License, Version 2.0 at your option
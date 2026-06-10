use bevy::prelude::*;
use std::collections::HashMap;

use super::config::Arrangement;

/// Registry of arrangement RON files discovered at startup.
///
/// Populated by [`auto_discover_arrangements`] and used by
/// [`auto_preload_arrangement_stems`] to pre-decode every stem in the project.
/// Both live in [`crate::music::systems`].
///
/// Keys are derived from the arrangement file path relative to
/// `AudioConfig::arrangements_path`:
/// - `audio/arrangements/combat/arrangement.ron` → `"combat"`
/// - `audio/arrangements/explore.arrangement.ron` → `"explore"`
///
/// The keys aren't used for lookup at runtime — `MusicTransitions` resolves
/// modes to arrangement *paths* directly. The registry exists to keep
/// arrangement handles alive (so Bevy doesn't drop the in-flight RON load)
/// and to give `auto_preload_arrangement_stems` a list of arrangements to
/// walk.
///
/// [`auto_discover_arrangements`]: crate::music::systems::auto_discover_arrangements
/// [`auto_preload_arrangement_stems`]: crate::music::systems::auto_preload_arrangement_stems
#[derive(Resource, Default)]
pub struct ArrangementRegistry {
    /// Arrangement key → asset handle. One per discovered `*.arrangement.ron`
    /// or `*/arrangement.ron` file.
    pub(crate) handles: HashMap<String, Handle<Arrangement>>,
    /// True once `auto_discover_arrangements` has run.
    pub(crate) scanned: bool,
    /// Arrangements whose stem audio has been queued for decoding.
    /// Hot-reload removes entries so modified arrangements re-queue
    /// any newly referenced stem files.
    pub(crate) preloaded: std::collections::HashSet<String>,
}

impl ArrangementRegistry {
    /// Look up an arrangement's name by its asset id. Used by hot-reload.
    pub fn name_for_id(&self, id: bevy::asset::AssetId<Arrangement>) -> Option<&str> {
        self.handles
            .iter()
            .find(|(_, handle)| handle.id() == id)
            .map(|(name, _)| name.as_str())
    }
}

impl ArrangementRegistry {
    /// Number of arrangements discovered.
    pub fn len(&self) -> usize {
        self.handles.len()
    }

    /// True if no arrangements have been discovered.
    pub fn is_empty(&self) -> bool {
        self.handles.is_empty()
    }

    /// Iterate over discovered arrangement names and their handles.
    pub fn arrangements(&self) -> impl Iterator<Item = (&str, &Handle<Arrangement>)> {
        self.handles.iter().map(|(k, h)| (k.as_str(), h))
    }
}

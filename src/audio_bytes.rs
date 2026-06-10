use bevy::asset::{AssetLoader, AssetServer, LoadContext, io::Reader};
use bevy::prelude::*;
use bevy::reflect::TypePath;

/// Classify a path in the default asset source.
///
/// Returns `Some(true)` if the path is a directory, `Some(false)` if it's a
/// file, and `None` if the path doesn't exist (or the source has no reader).
///
/// Uses Bevy's configured [`AssetSource`] reader so custom `AssetPlugin::file_path`
/// values are respected. On `wasm32` always returns `None` since directory
/// metadata isn't available over HTTP.
///
/// [`AssetSource`]: bevy::asset::io::AssetSource
pub fn classify_asset_path(asset_server: &AssetServer, asset_path: &str) -> Option<bool> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (asset_server, asset_path);
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use bevy::asset::io::AssetSourceId;
        let source = asset_server
            .get_source(AssetSourceId::Default)
            .ok()?;
        let reader = source.reader();
        let path = std::path::Path::new(asset_path);
        // `is_directory` returns Err(NotFound) if the path doesn't exist,
        // Ok(true) for dirs, Ok(false) for files. Safe to `block_on` because
        // FileAssetReader's impl is a thin wrapper around `metadata()` — no
        // real async work that could deadlock the main thread.
        bevy::tasks::block_on(reader.is_directory(path)).ok()
    }
}

/// Returns true if `asset_path` points to a file that exists in the default
/// asset source. See [`classify_asset_path`].
pub fn asset_file_exists(asset_server: &AssetServer, asset_path: &str) -> bool {
    matches!(classify_asset_path(asset_server, asset_path), Some(false))
}

/// Returns true if `asset_path` points to a directory in the default asset
/// source. See [`classify_asset_path`].
pub fn asset_dir_exists(asset_server: &AssetServer, asset_path: &str) -> bool {
    matches!(classify_asset_path(asset_server, asset_path), Some(true))
}

/// Recursively walk `asset_path` (which must be a directory) in the default
/// asset source and return the sub-paths (relative to the source root) of
/// every file whose name ends with `suffix`.
///
/// Uses Bevy's configured [`AssetSource`] reader so custom `AssetPlugin::file_path`
/// values are respected. Returns an empty Vec on wasm32 or if the directory
/// doesn't exist.
///
/// [`AssetSource`]: bevy::asset::io::AssetSource
#[cfg(not(target_arch = "wasm32"))]
pub fn scan_asset_dir(
    asset_server: &AssetServer,
    asset_path: &str,
    suffix: &str,
) -> Vec<std::path::PathBuf> {
    use bevy::asset::io::{AssetSourceId, ErasedAssetReader};
    use bevy::tasks::block_on;
    use bevy::tasks::futures_lite::StreamExt;

    fn walk(reader: &dyn ErasedAssetReader, path: &std::path::Path, suffix: &str, out: &mut Vec<std::path::PathBuf>) {
        let mut stream = match block_on(reader.read_directory(path)) {
            Ok(s) => s,
            Err(_) => return,
        };
        while let Some(child) = block_on(stream.next()) {
            // `is_directory` may fail on odd entries — treat Err as "not a dir"
            // and fall through to the suffix check.
            match block_on(reader.is_directory(&child)) {
                Ok(true) => walk(reader, &child, suffix, out),
                Ok(false) => {
                    if child.to_string_lossy().ends_with(suffix) {
                        out.push(child.to_path_buf());
                    }
                }
                Err(_) => {}
            }
        }
    }

    let mut out = Vec::new();
    let Ok(source) = asset_server.get_source(AssetSourceId::Default) else { return out };
    let reader = source.reader();
    let root = std::path::Path::new(asset_path);
    // Confirm it's a directory before walking (missing = silently skip).
    if matches!(block_on(reader.is_directory(root)), Ok(true)) {
        walk(reader, root, suffix, &mut out);
    }
    out
}

#[cfg(target_arch = "wasm32")]
pub fn scan_asset_dir(
    _asset_server: &AssetServer,
    _asset_path: &str,
    _suffix: &str,
) -> Vec<std::path::PathBuf> {
    Vec::new()
}

/// Raw audio file bytes loaded through Bevy's asset system.
///
/// This is a thin wrapper around `Vec<u8>` that allows Bevy to manage
/// audio file loading across all platforms (desktop, macOS bundles, WASM).
/// The raw bytes are decoded into Kira's `StaticSoundData` on first use.
#[derive(Asset, TypePath)]
pub struct AudioBytes {
    pub bytes: Vec<u8>,
}

/// Loads raw audio file bytes through Bevy's asset I/O.
///
/// Supports common audio formats: OGG, WAV, MP3, FLAC.
/// No decoding happens here — bytes are passed to Kira's
/// `StaticSoundData::from_cursor()` at playback time.
#[derive(Default, TypePath)]
pub struct AudioBytesLoader;

impl AssetLoader for AudioBytesLoader {
    type Asset = AudioBytes;
    type Settings = ();
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn extensions(&self) -> &[&str] {
        &["ogg", "wav", "mp3", "flac"]
    }

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _settings: &(),
        _load_context: &mut LoadContext<'_>,
    ) -> Result<AudioBytes, Self::Error> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;
        Ok(AudioBytes { bytes })
    }
}

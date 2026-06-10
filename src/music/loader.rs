use bevy::asset::{AssetLoader, LoadContext, io::Reader};
use bevy::reflect::TypePath;
use super::config::{Arrangement, MusicTransitions};

#[derive(Default, TypePath)]
pub struct ArrangementLoader;

impl AssetLoader for ArrangementLoader {
    type Asset = Arrangement;
    type Settings = ();
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn extensions(&self) -> &[&str] {
        &["arrangement.ron"]
    }

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _settings: &(),
        load_context: &mut LoadContext<'_>,
    ) -> Result<Arrangement, Self::Error> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;
        let content = std::str::from_utf8(&bytes).map_err(|e| {
            format!("Invalid UTF-8 in '{}': {}", load_context.path(), e)
        })?;
        let mut arrangement: Arrangement = ron::Options::default()
            .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME)
            .from_str(content)
            .map_err(|e| {
                format!(
                    "Failed to parse arrangement '{}': {}",
                    load_context.path(),
                    e
                )
            })?;

        // Set base_dir from the arrangement file's parent directory.
        // e.g. "audio/arrangements/combat/arrangement.ron" → "audio/arrangements/combat"
        // e.g. "audio/arrangements/combat.arrangement.ron" → "audio/arrangements"
        let asset_path = load_context.path().to_string().replace('\\', "/");
        arrangement.base_dir = asset_path
            .rfind('/')
            .map(|i| asset_path[..i].to_string())
            .unwrap_or_default();

        let missing = arrangement.undeclared_parameter_refs();
        if !missing.is_empty() {
            return Err(format!(
                "Arrangement '{}' references undeclared parameter(s): [{}]. \
                 Declare them in the top-level `parameters: {{ ... }}` block.",
                load_context.path(),
                missing.join(", "),
            ).into());
        }

        Ok(arrangement)
    }
}

#[derive(Default, TypePath)]
pub struct TransitionsLoader;

impl AssetLoader for TransitionsLoader {
    type Asset = MusicTransitions;
    type Settings = ();
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn extensions(&self) -> &[&str] {
        &["transitions.ron"]
    }

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _settings: &(),
        load_context: &mut LoadContext<'_>,
    ) -> Result<MusicTransitions, Self::Error> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;
        let content = std::str::from_utf8(&bytes).map_err(|e| {
            format!("Invalid UTF-8 in '{}': {}", load_context.path(), e)
        })?;
        let transitions = ron::Options::default()
            .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME)
            .from_str(content)
            .map_err(|e| {
                format!(
                    "Failed to parse music transitions '{}': {}",
                    load_context.path(),
                    e
                )
            })?;
        Ok(transitions)
    }
}

use bevy::prelude::*;

use crate::director::{AudioListener, SpatialSound};
use crate::engine::AudioEngine;

/// Convert Bevy Vec3 to mint Vector3 for Kira's spatial API.
fn vec3_to_mint(v: Vec3) -> mint::Vector3<f32> {
    mint::Vector3 { x: v.x, y: v.y, z: v.z }
}

/// Convert Bevy Quat to mint Quaternion for Kira's spatial API.
fn quat_to_mint(q: Quat) -> mint::Quaternion<f32> {
    mint::Quaternion {
        s: q.w,
        v: mint::Vector3 { x: q.x, y: q.y, z: q.z },
    }
}

/// Syncs the Bevy `AudioListener` entity's `GlobalTransform` to the Kira listener.
///
/// Creates the Kira listener lazily on first frame an `AudioListener` entity exists.
/// Runs in PostUpdate before `drain_commands` so the listener is available when
/// spatial play commands are processed.
pub(crate) fn sync_listener_position(
    mut engine: Option<NonSendMut<AudioEngine>>,
    listeners: Query<&GlobalTransform, With<AudioListener>>,
) {
    let Some(ref mut engine) = engine else { return };

    let mut iter = listeners.iter();
    let Some(transform) = iter.next() else { return };

    if iter.next().is_some() {
        warn_once!("Multiple AudioListener entities detected — only the first will be used.");
    }

    let (_, rotation, translation) = transform.to_scale_rotation_translation();
    let pos = vec3_to_mint(translation);
    let orient = quat_to_mint(rotation);

    match &mut engine.instances.listener {
        Some(listener) => {
            listener.set_position(pos, kira::Tween::default());
            listener.set_orientation(orient, kira::Tween::default());
        }
        None => {
            // Create the Kira listener for the first time
            match engine.manager.add_listener(pos, orient) {
                Ok(handle) => {
                    info!("Kira listener created at ({:.1}, {:.1}, {:.1})", translation.x, translation.y, translation.z);
                    engine.instances.listener = Some(handle);
                }
                Err(e) => {
                    error!("Failed to create Kira listener: {:?}", e);
                }
            }
        }
    }
}

/// Syncs `SpatialSound` entities' `GlobalTransform` to their Kira emitter positions.
///
/// Runs in PostUpdate after `drain_commands` so newly-created spatial tracks
/// are available for position updates on the same frame.
pub(crate) fn sync_spatial_positions(
    mut engine: Option<NonSendMut<AudioEngine>>,
    spatial_entities: Query<(&SpatialSound, &GlobalTransform)>,
) {
    let Some(ref mut engine) = engine else { return };

    for (spatial, transform) in &spatial_entities {
        if let Some(handle) = engine.instances.spatial.get_mut(&spatial.instance_id) {
            let pos = vec3_to_mint(transform.translation());
            handle.set_position(pos, kira::Tween::default());
        }
    }
}

/// Removes `SpatialSound` components from entities whose sound instance has finished.
///
/// Runs after `cleanup_stopped_sounds` so instances have already been removed
/// from the engine by the time we check.
pub(crate) fn cleanup_spatial_components(
    mut commands: Commands,
    engine: Option<NonSendMut<AudioEngine>>,
    spatial_entities: Query<(Entity, &SpatialSound)>,
) {
    let Some(engine) = engine else { return };

    for (entity, spatial) in &spatial_entities {
        if !engine.instances.sounds.contains_key(&spatial.instance_id) {
            commands.entity(entity).remove::<SpatialSound>();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vec3_to_mint_converts_correctly() {
        let v = Vec3::new(1.0, 2.0, 3.0);
        let m = vec3_to_mint(v);
        assert_eq!(m.x, 1.0);
        assert_eq!(m.y, 2.0);
        assert_eq!(m.z, 3.0);
    }

    #[test]
    fn quat_to_mint_converts_correctly() {
        let q = Quat::from_xyzw(0.1, 0.2, 0.3, 0.9);
        let m = quat_to_mint(q);
        assert_eq!(m.v.x, 0.1);
        assert_eq!(m.v.y, 0.2);
        assert_eq!(m.v.z, 0.3);
        assert_eq!(m.s, 0.9);
    }

    #[test]
    fn quat_identity_converts() {
        let q = Quat::IDENTITY;
        let m = quat_to_mint(q);
        assert_eq!(m.s, 1.0);
        assert_eq!(m.v.x, 0.0);
        assert_eq!(m.v.y, 0.0);
        assert_eq!(m.v.z, 0.0);
    }
}

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    time::Instant,
};

use futty_core::Transform;
use futty_mcp::SpawnSnapshot;
use futty_runtime::{Object, Scene};
use uuid::Uuid;

use crate::{
    network_player::decode_transform,
    network_pose::{BufferedPose, PoseBuffer},
};

#[derive(Default)]
pub(crate) struct SpawnVisuals {
    tick: Option<u64>,
    roots: BTreeMap<Uuid, (Uuid, PoseBuffer<1>)>,
    pub objects: Vec<Object>,
}

impl SpawnVisuals {
    pub fn update(
        &mut self,
        scene: &Scene,
        snapshot: &SpawnSnapshot,
        now: Instant,
    ) -> Result<(), &'static str> {
        if self.tick.is_some_and(|tick| snapshot.tick <= tick) {
            return Ok(());
        }
        let mut ids = HashSet::new();
        let mut frames = Vec::with_capacity(snapshot.instances.len());
        for instance in &snapshot.instances {
            if !ids.insert(instance.id)
                || scene
                    .entities
                    .iter()
                    .any(|object| object.uuid == instance.id)
            {
                return Err("Server sent a duplicate prefab instance ID");
            }
            let prefab = scene
                .prefabs
                .get(&instance.prefab)
                .filter(|prefab| prefab.sync_network_spawn())
                .ok_or("The host is using an unknown network prefab")?;
            let transform = decode_transform(
                Some(instance.position),
                Some(instance.rotation),
                prefab.entities[0].transform,
            )
            .ok_or("The host sent an invalid prefab pose")?;
            frames.push((
                instance.id,
                instance.prefab,
                BufferedPose {
                    active: instance.active,
                    transform: Some(transform),
                    animation: None,
                },
            ));
        }

        let topology_changed = self.roots.len() != ids.len()
            || frames
                .iter()
                .any(|(id, prefab, _)| self.roots.get(id).is_none_or(|(old, _)| prefab != old));
        self.roots.retain(|id, _| ids.contains(id));
        for (id, prefab, pose) in frames {
            let entry = self
                .roots
                .entry(id)
                .or_insert_with(|| (prefab, PoseBuffer::default()));
            if entry.0 != prefab {
                *entry = (prefab, PoseBuffer::default());
            }
            entry.1.push(snapshot.tick, [pose], now);
        }
        if topology_changed {
            self.objects = self
                .roots
                .iter()
                .flat_map(|(&id, (prefab, _))| scene.prefabs[prefab].visual_instance(id))
                .collect();
        }
        self.tick = Some(snapshot.tick);
        Ok(())
    }

    pub fn sample(
        &mut self,
        now: Instant,
        poses: &mut HashMap<Uuid, Transform>,
        hidden: &mut HashSet<Uuid>,
    ) {
        for (&id, (_, buffer)) in &mut self.roots {
            let [pose] = buffer.sample(now);
            if !pose.active {
                hidden.insert(id);
            }
            if let Some(transform) = pose.transform {
                poses.insert(id, transform);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futty_core::Camera;
    use futty_mcp::SpawnedPrefab;
    use futty_render::{SceneOverrides, draw_objects_with_overrides};

    #[test]
    fn visual_spawn_preserves_the_child_hierarchy_and_ignores_old_despawns() {
        let scene = Scene::decode(include_str!(
            "../../../examples/local-multiplayer/Network Props.futty.scene.ron"
        ))
        .unwrap();
        let prefab = *scene.prefabs.keys().next().unwrap();
        let root = Uuid::new_v4();
        let now = Instant::now();
        let mut visuals = SpawnVisuals::default();
        let snapshot = SpawnSnapshot {
            tick: 2,
            instances: vec![SpawnedPrefab {
                id: root,
                prefab,
                active: true,
                position: [1.0, 2.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
            }],
        };
        visuals.update(&scene, &snapshot, now).unwrap();
        visuals
            .update(
                &scene,
                &SpawnSnapshot {
                    tick: 1,
                    instances: Vec::new(),
                },
                now,
            )
            .unwrap();
        assert_eq!(visuals.objects.len(), 2);
        assert_eq!(visuals.objects[0].uuid, root);
        assert_eq!(visuals.objects[1].parent, Some(root));
        let mut poses = HashMap::new();
        let mut hidden = HashSet::new();
        visuals.sample(now, &mut poses, &mut hidden);
        let frame = draw_objects_with_overrides(
            &scene,
            &scene.hierarchy().unwrap(),
            None,
            Camera::default(),
            scene.camera_index(None),
            &[],
            SceneOverrides {
                transforms: Some(&poses),
                animations: None,
                hidden: Some(&hidden),
                spawned: &visuals.objects,
            },
        );
        assert_eq!(
            frame.world[scene.entities.len()].w_axis.truncate(),
            glam::vec3(1.0, 2.0, 0.0)
        );
        assert!(frame.world.last().unwrap().w_axis.y > 2.0);
        visuals
            .update(
                &scene,
                &SpawnSnapshot {
                    tick: 3,
                    instances: Vec::new(),
                },
                now,
            )
            .unwrap();
        assert!(visuals.objects.is_empty());
        visuals
            .update(
                &scene,
                &SpawnSnapshot {
                    tick: 4,
                    ..snapshot
                },
                now,
            )
            .unwrap();
        assert_eq!(visuals.objects.len(), 2);
        assert_eq!(visuals.objects[0].uuid, root);
        assert_eq!(visuals.objects[1].parent, Some(root));
    }
}

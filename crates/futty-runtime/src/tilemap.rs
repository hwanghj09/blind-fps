use std::collections::{BTreeMap, HashSet};

use futty_core::Transform;
use glam::Vec3;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Body, CollisionLayers, Motion, Scene, physics::Physics};

pub const MAX_TILEMAP_SIDE: u16 = 256;
pub(crate) const MAX_TILEMAP_CELLS: usize = 131_072;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tilemap {
    pub name: String,
    pub texture: Uuid,
    pub atlas: [u16; 2],
    pub size: [u16; 2],
    /// Row-major atlas indices. Null is an empty cell.
    pub cells: Vec<Option<u16>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub solid: Vec<u16>,
    /// World center of cell (0, 0). Rows run down the Y axis.
    pub origin: Vec3,
    pub tile_size: f32,
    pub layer: i16,
    #[serde(default)]
    pub collision: CollisionLayers,
}

impl Tilemap {
    pub fn cell(&self, x: u16, y: u16) -> Option<u16> {
        if x >= self.size[0] || y >= self.size[1] {
            return None;
        }
        self.cells
            .get(usize::from(y) * usize::from(self.size[0]) + usize::from(x))
            .copied()
            .flatten()
    }

    pub fn position(&self, x: f32, y: f32) -> Vec3 {
        self.origin + Vec3::new(x, -y, 0.0) * self.tile_size
    }

    pub fn uv(&self, cell: u16) -> [f32; 4] {
        let [columns, rows] = self.atlas;
        let u = f32::from(columns).recip();
        let v = f32::from(rows).recip();
        [
            f32::from(cell % columns) * u,
            f32::from(cell / columns) * v,
            u,
            v,
        ]
    }

    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.name.trim().is_empty() || self.name.len() > 256 {
            return Err("Tilemap name must contain 1 to 256 bytes");
        }
        if self
            .size
            .iter()
            .any(|side| !(1..=MAX_TILEMAP_SIDE).contains(side))
            || self.cells.len() != usize::from(self.size[0]) * usize::from(self.size[1])
        {
            return Err("Provide a rectangular tilemap up to 256 by 256 cells");
        }
        if self.atlas.iter().any(|side| !(1..=256).contains(side)) {
            return Err("Atlas dimensions must be between 1 and 256");
        }
        let atlas_size = u32::from(self.atlas[0]) * u32::from(self.atlas[1]);
        if self.solid.len() > atlas_size as usize
            || self
                .cells
                .iter()
                .flatten()
                .chain(&self.solid)
                .any(|&tile| u32::from(tile) >= atlas_size)
        {
            return Err("Tilemap cells and solid indices must refer to atlas tiles");
        }
        if !(0.05..=100.0).contains(&self.tile_size)
            || !self.origin.is_finite()
            || self.origin.abs().max_element() > 10_000.0
            || self
                .size
                .iter()
                .any(|&side| f32::from(side) * self.tile_size > 20_000.0)
        {
            return Err(
                "Tile size must be between 0.05 and 100, origin within ±10000, and each world side at most 20000",
            );
        }
        if !(1..=32).contains(&self.collision.layer) {
            return Err("Tilemap collision layer must be between 1 and 32");
        }
        Ok(())
    }

    fn solid_rectangles(&self, mut insert: impl FnMut(u16, u16, u16, u16)) {
        if self.solid.is_empty() {
            return;
        }
        let solid: HashSet<_> = self.solid.iter().copied().collect();
        let [width, height] = self.size;
        let mut active = BTreeMap::new();
        for y in 0..height {
            let mut spans = BTreeMap::new();
            let mut x = 0;
            while x < width {
                if self.cell(x, y).is_none_or(|tile| !solid.contains(&tile)) {
                    x += 1;
                    continue;
                }
                let left = x;
                x += 1;
                while x < width && self.cell(x, y).is_some_and(|tile| solid.contains(&tile)) {
                    x += 1;
                }
                let span = (left, x);
                let top = active.remove(&span).unwrap_or(y);
                spans.insert(span, top);
            }
            for ((left, right), top) in active {
                insert(left, right, top, y);
            }
            active = spans;
        }
        for ((left, right), top) in active {
            insert(left, right, top, height);
        }
    }
}

impl Scene {
    pub(crate) fn insert_tilemap_colliders(&self, physics: &mut Physics) {
        for (&id, map) in &self.tilemaps {
            map.solid_rectangles(|left, right, top, bottom| {
                let center_x = (f32::from(left) + f32::from(right) - 1.0) * 0.5;
                let center_y = (f32::from(top) + f32::from(bottom) - 1.0) * 0.5;
                physics.insert(
                    id,
                    Transform {
                        translation: map.position(center_x, center_y),
                        ..Default::default()
                    },
                    Body {
                        motion: Motion::Fixed,
                        size: Vec3::new(
                            f32::from(right - left) * map.tile_size,
                            f32::from(bottom - top) * map.tile_size,
                            1.0,
                        ),
                        layers: map.collision,
                        ..Default::default()
                    },
                );
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Runtime, SceneDimension};
    use futty_core::{Asset, AssetKind};

    #[test]
    fn stored_tiles_merge_collision_spans_and_keep_gaps_and_masks() {
        let texture = Uuid::new_v4();
        let id = Uuid::new_v4();
        let mut scene = Scene::new(SceneDimension::TwoD);
        scene.assets.push(Asset {
            id: texture,
            name: "Terrain".into(),
            kind: AssetKind::Texture,
        });
        let mut cells = vec![None; 128 * 64];
        for row in cells.chunks_exact_mut(128).take(6) {
            row.fill(Some(1));
            row[5] = Some(0);
        }
        scene.tilemaps.insert(
            id,
            Tilemap {
                name: "Terrain".into(),
                texture,
                atlas: [2, 1],
                size: [128, 64],
                cells,
                solid: vec![1],
                origin: Vec3::ZERO,
                tile_size: 1.0,
                layer: -1,
                collision: CollisionLayers {
                    layer: 3,
                    ..Default::default()
                },
            },
        );
        let mut runtime = Runtime::new(&scene).unwrap();
        runtime.prepare_play();
        assert_eq!(runtime.physics.count(), 2);
        assert_eq!(
            runtime
                .raycast(Vec3::new(4.0, 2.0, 0.0), -Vec3::Y, 8.0, 4)
                .unwrap()
                .entity,
            id
        );
        assert!(
            runtime
                .raycast(Vec3::new(5.0, 2.0, 0.0), -Vec3::Y, 8.0, 4)
                .is_none()
        );
        assert!(
            runtime
                .raycast(Vec3::new(4.0, 2.0, 0.0), -Vec3::Y, 8.0, 1)
                .is_none()
        );
    }
}

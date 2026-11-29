use std::collections::HashMap;

use eframe::egui::{self, Color32, Rect, Sense, Stroke, StrokeKind, TextureId, Vec2, pos2, vec2};
use futty_core::{Asset, AssetKind};
use futty_runtime::{MAX_TILEMAP_SIDE, Scene, SceneDimension, Tilemap};
use glam::Vec3;
use uuid::Uuid;

use crate::viewport::Viewport;

#[derive(Default)]
pub(crate) struct TilemapPanel {
    scene: Option<Uuid>,
    selected: Option<Uuid>,
    draft: Option<Draft>,
    brush: u16,
    erase: bool,
    cell: [u16; 2],
    last_painted: Option<[u16; 2]>,
}

struct Draft {
    id: Uuid,
    existing: bool,
    map: Tilemap,
    size: [u16; 2],
    error: Option<String>,
}

impl TilemapPanel {
    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        scene: &mut Scene,
        viewport: &mut Viewport,
        bytes: &HashMap<Uuid, Vec<u8>>,
    ) {
        if scene.dimension != SceneDimension::TwoD {
            ui.label("Open or create a 2D scene to edit tilemaps.");
            return;
        }
        if self.scene != Some(scene.scene_uuid) {
            *self = Self {
                scene: Some(scene.scene_uuid),
                ..Self::default()
            };
        }
        if let Some(draft) = &mut self.draft {
            match draft.show(ui, scene) {
                Some(true) => {
                    self.selected = Some(draft.id);
                    self.draft = None;
                    ui.ctx().request_repaint();
                }
                Some(false) => self.draft = None,
                None => {}
            }
            return;
        }
        if !self
            .selected
            .is_some_and(|id| scene.tilemaps.contains_key(&id))
        {
            self.selected = scene.tilemaps.keys().next().copied();
            self.last_painted = None;
        }
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("tilemap-selection")
                .selected_text(
                    self.selected
                        .map_or("No tilemaps", |id| &scene.tilemaps[&id].name),
                )
                .truncate()
                .show_ui(ui, |ui| {
                    for (id, map) in &scene.tilemaps {
                        if ui
                            .selectable_value(&mut self.selected, Some(*id), &map.name)
                            .changed()
                        {
                            self.cell = [0, 0];
                            self.last_painted = None;
                        }
                    }
                });
            let texture = scene
                .assets
                .iter()
                .find(|asset| asset.kind == AssetKind::Texture);
            if ui
                .add_enabled(texture.is_some(), egui::Button::new("New map"))
                .clicked()
                && let Some(texture) = texture
            {
                let size = [16, 10];
                self.draft = Some(Draft {
                    id: Uuid::new_v4(),
                    existing: false,
                    size,
                    map: Tilemap {
                        name: "Tilemap".into(),
                        texture: texture.id,
                        atlas: [1, 1],
                        size,
                        cells: vec![None; 16 * 10],
                        solid: Vec::new(),
                        origin: Vec3::new(-7.5, 4.5, 0.0),
                        tile_size: 1.0,
                        layer: 0,
                        collision: Default::default(),
                    },
                    error: None,
                });
            }
            if texture.is_none() {
                ui.label("Import a PNG in Project.");
            }
        });
        let Some(id) = self.selected else { return };
        let map = &scene.tilemaps[&id];
        let remove = ui
            .horizontal_wrapped(|ui| {
                ui.label(format!("{} × {} cells", map.size[0], map.size[1]));
                if ui.button("Settings").clicked() {
                    self.draft = Some(Draft {
                        id,
                        existing: true,
                        map: map.clone(),
                        size: map.size,
                        error: None,
                    });
                }
                ui.button("Delete map").clicked()
            })
            .inner;
        if remove {
            scene.tilemaps.remove(&id);
            self.selected = None;
            ui.ctx().request_repaint();
            return;
        }
        let map = scene.tilemaps.get_mut(&id).unwrap();
        let texture = viewport.ui_image(
            ui.ctx(),
            map.texture,
            bytes.get(&map.texture).map(Vec::as_slice),
        );
        self.paint_tools(ui, map, texture);
        ui.separator();
        egui::ScrollArea::both()
            .id_salt(("tilemap-grid", id))
            .show(ui, |ui| {
                self.paint_grid(ui, map, texture);
            });
    }

    fn paint_tools(
        &mut self,
        ui: &mut egui::Ui,
        map: &mut Tilemap,
        texture: Option<(TextureId, Vec2)>,
    ) {
        let max = (u32::from(map.atlas[0]) * u32::from(map.atlas[1]) - 1) as u16;
        self.brush = self.brush.min(max);
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.erase, false, "Paint");
            ui.selectable_value(&mut self.erase, true, "Erase");
            ui.add(
                egui::DragValue::new(&mut self.brush)
                    .range(0..=max)
                    .prefix("Tile "),
            );
            let mut solid = map.solid.contains(&self.brush);
            if ui
                .checkbox(&mut solid, "Solid")
                .on_hover_text("Applies to every cell using this tile")
                .changed()
            {
                if solid {
                    map.solid.push(self.brush);
                    map.solid.sort_unstable();
                    map.solid.dedup();
                } else {
                    map.solid.retain(|&cell| cell != self.brush);
                }
                ui.ctx().request_repaint();
            }
        });
        if let Some((id, size)) = texture {
            let scale = (ui.available_width().min(220.0) / size.x).min(64.0 / size.y);
            let palette = ui.add(egui::Image::new((id, size * scale)).sense(Sense::click()));
            if palette.clicked()
                && let Some(pos) = palette.interact_pointer_pos()
            {
                let cell_size =
                    palette.rect.size() / vec2(f32::from(map.atlas[0]), f32::from(map.atlas[1]));
                if let Some([x, y]) = coordinate(pos, palette.rect, cell_size, map.atlas) {
                    self.brush = (u32::from(y) * u32::from(map.atlas[0]) + u32::from(x)) as u16;
                    self.erase = false;
                }
            }
            let [u, v, w, h] = map.uv(self.brush);
            ui.painter().rect_stroke(
                Rect::from_min_size(
                    palette.rect.min + palette.rect.size() * vec2(u, v),
                    palette.rect.size() * vec2(w, h),
                ),
                0,
                Stroke::new(2.0, crate::FOCUS),
                StrokeKind::Inside,
            );
        } else {
            ui.label("Atlas image is unavailable.");
        }
        ui.horizontal_wrapped(|ui| {
            for ((axis, cell), size) in ["Column ", "Row "]
                .into_iter()
                .zip(&mut self.cell)
                .zip(map.size)
            {
                *cell = (*cell).min(size - 1);
                ui.add(egui::DragValue::new(cell).range(0..=size - 1).prefix(axis));
            }
            if ui
                .button(if self.erase {
                    "Erase cell"
                } else {
                    "Paint cell"
                })
                .clicked()
            {
                paint_line(
                    map,
                    self.cell,
                    self.cell,
                    (!self.erase).then_some(self.brush),
                );
                ui.ctx().request_repaint();
            }
        });
    }

    fn paint_grid(
        &mut self,
        ui: &mut egui::Ui,
        map: &mut Tilemap,
        texture: Option<(TextureId, Vec2)>,
    ) {
        const CELL: f32 = 32.0;
        let (rect, response) = ui.allocate_exact_size(
            vec2(f32::from(map.size[0]), f32::from(map.size[1])) * CELL,
            Sense::click_and_drag(),
        );
        let clip = rect.intersect(ui.clip_rect());
        if !clip.is_positive() {
            self.last_painted = None;
            return;
        }
        let primary = egui::PointerButton::Primary;
        let painting =
            response.clicked() || response.dragged_by(primary) || response.drag_stopped_by(primary);
        let target = response
            .interact_pointer_pos()
            .filter(|pos| painting && clip.contains(*pos))
            .and_then(|pos| coordinate(pos, rect, Vec2::splat(CELL), map.size));
        if let Some(cell) = target {
            let start = response
                .drag_started()
                .then(|| ui.input(|input| input.pointer.press_origin()))
                .flatten()
                .filter(|pos| clip.contains(*pos))
                .and_then(|pos| coordinate(pos, rect, Vec2::splat(CELL), map.size));
            paint_line(
                map,
                self.last_painted.or(start).unwrap_or(cell),
                cell,
                (!self.erase).then_some(self.brush),
            );
            self.cell = cell;
            ui.ctx().request_repaint();
        }
        self.last_painted = target.filter(|_| response.dragged_by(egui::PointerButton::Primary));
        let start = (clip.min - rect.min) / CELL;
        let end = (clip.max - rect.min) / CELL;
        let painter = ui.painter();
        painter.rect_filled(clip, 0, crate::BACKGROUND);
        for y in start.y.floor() as u16..(end.y.ceil() as u16).min(map.size[1]) {
            for x in start.x.floor() as u16..(end.x.ceil() as u16).min(map.size[0]) {
                let tile = Rect::from_min_size(
                    rect.min + vec2(f32::from(x), f32::from(y)) * CELL,
                    Vec2::splat(CELL),
                );
                if let Some(index) = map.cell(x, y) {
                    if let Some((id, size)) = texture {
                        let [u, v, w, h] = map.uv(index);
                        let inset = vec2(0.5 / size.x, 0.5 / size.y).min(vec2(w, h) * 0.5);
                        let uv = Rect::from_min_max(pos2(u, v) + inset, pos2(u + w, v + h) - inset);
                        painter.image(id, tile, uv, Color32::WHITE);
                    } else {
                        painter.text(
                            tile.center(),
                            egui::Align2::CENTER_CENTER,
                            index,
                            egui::FontId::default(),
                            crate::TEXT,
                        );
                    }
                }
                let stroke = if self.cell == [x, y] {
                    Stroke::new(2.0, crate::FOCUS)
                } else {
                    Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color)
                };
                painter.rect_stroke(tile, 0, stroke, StrokeKind::Inside);
            }
        }
    }
}

impl Draft {
    fn show(&mut self, ui: &mut egui::Ui, scene: &mut Scene) -> Option<bool> {
        egui::ScrollArea::vertical()
            .show(ui, |ui| {
                let existing = self.existing;
                ui.strong(if existing {
                    "Map settings"
                } else {
                    "New tilemap"
                });
                ui.label("Name");
                ui.text_edit_singleline(&mut self.map.name);
                atlas_picker(ui, &scene.assets, &mut self.map.texture);
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::DragValue::new(&mut self.map.atlas[0])
                            .range(1..=256)
                            .prefix("Atlas columns "),
                    );
                    ui.add(
                        egui::DragValue::new(&mut self.map.atlas[1])
                            .range(1..=256)
                            .prefix("Atlas rows "),
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::DragValue::new(&mut self.size[0])
                            .range(1..=MAX_TILEMAP_SIDE)
                            .prefix("Width "),
                    );
                    ui.add(
                        egui::DragValue::new(&mut self.size[1])
                            .range(1..=MAX_TILEMAP_SIDE)
                            .prefix("Height "),
                    );
                });
                if self
                    .size
                    .iter()
                    .zip(self.map.size)
                    .any(|(&new, old)| new < old)
                    && existing
                {
                    ui.label("Applying the smaller grid removes tiles outside its edges.");
                }
                ui.label("Top-left cell center");
                ui.horizontal_wrapped(|ui| {
                    for (axis, value) in
                        ["X ", "Y ", "Z "].into_iter().zip(self.map.origin.as_mut())
                    {
                        ui.add(
                            egui::DragValue::new(value)
                                .range(-10000.0..=10000.0)
                                .speed(0.1)
                                .prefix(axis),
                        );
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::DragValue::new(&mut self.map.tile_size)
                            .range(0.05..=100.0)
                            .speed(0.05)
                            .prefix("Tile size "),
                    );
                    ui.add(egui::DragValue::new(&mut self.map.layer).prefix("Draw layer "));
                    ui.add(
                        egui::DragValue::new(&mut self.map.collision.layer)
                            .range(1..=32)
                            .prefix("Collision layer "),
                    );
                    ui.add(
                        egui::DragValue::new(&mut self.map.collision.mask)
                            .prefix("Collision mask "),
                    );
                });
                if let Some(error) = &self.error {
                    ui.colored_label(crate::WARNING, error);
                }
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        return Some(false);
                    }
                    if ui
                        .button(if existing { "Apply" } else { "Create" })
                        .clicked()
                    {
                        match self.save(scene) {
                            Ok(()) => return Some(true),
                            Err(error) => self.error = Some(error),
                        }
                    }
                    None
                })
                .inner
            })
            .inner
    }

    fn save(&self, scene: &mut Scene) -> Result<(), String> {
        let mut map = self.map.clone();
        let current = if self.existing {
            scene
                .tilemaps
                .get(&self.id)
                .ok_or("This map has been removed. Cancel to continue.")?
        } else {
            &self.map
        };
        map.cells = if current.size == self.size {
            current.cells.clone()
        } else {
            (0..self.size[1])
                .flat_map(|y| (0..self.size[0]).map(move |x| current.cell(x, y)))
                .collect()
        };
        map.size = self.size;
        map.solid.clone_from(&current.solid);
        let old = scene.tilemaps.insert(self.id, map);
        if let Err(error) = scene.validate() {
            if let Some(old) = old {
                scene.tilemaps.insert(self.id, old);
            } else {
                scene.tilemaps.remove(&self.id);
            }
            return Err(error.to_string());
        }
        Ok(())
    }
}

fn atlas_picker(ui: &mut egui::Ui, assets: &[Asset], texture: &mut Uuid) {
    let name = assets
        .iter()
        .find(|asset| asset.id == *texture)
        .map_or("Missing PNG", |asset| &asset.name);
    ui.label("PNG atlas");
    egui::ComboBox::from_id_salt("tilemap-atlas")
        .selected_text(name)
        .truncate()
        .show_ui(ui, |ui| {
            for asset in assets
                .iter()
                .filter(|asset| asset.kind == AssetKind::Texture)
            {
                ui.selectable_value(texture, asset.id, &asset.name);
            }
        });
}

fn coordinate(point: egui::Pos2, rect: Rect, cell: Vec2, size: [u16; 2]) -> Option<[u16; 2]> {
    if !rect.contains(point) {
        return None;
    }
    let pos = (point - rect.min) / cell;
    let [x, y] = [pos.x as u16, pos.y as u16];
    (x < size[0] && y < size[1]).then_some([x, y])
}

fn paint_line(map: &mut Tilemap, from: [u16; 2], to: [u16; 2], brush: Option<u16>) {
    let [x, y] = from.map(i32::from);
    let [end_x, end_y] = to.map(i32::from);
    let [dx, dy] = [end_x - x, end_y - y];
    let steps = dx.abs().max(dy.abs()).max(1);
    for step in 0..=steps {
        let t = step as f32 / steps as f32;
        let col = (x as f32 + dx as f32 * t).round() as usize;
        let row = (y as f32 + dy as f32 * t).round() as usize;
        map.cells[row * usize::from(map.size[0]) + col] = brush;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Document;

    fn fixture() -> (Scene, Draft) {
        let mut scene = Scene::new(SceneDimension::TwoD);
        let texture = Uuid::new_v4();
        scene.assets.push(Asset {
            id: texture,
            name: "Tiles".into(),
            kind: AssetKind::Texture,
        });
        let map = Tilemap {
            name: "Track".into(),
            texture,
            atlas: [2, 1],
            size: [5, 3],
            cells: vec![None; 15],
            solid: vec![1],
            origin: Vec3::ZERO,
            tile_size: 1.0,
            layer: 0,
            collision: Default::default(),
        };
        (
            scene,
            Draft {
                id: Uuid::new_v4(),
                existing: false,
                size: map.size,
                map,
                error: None,
            },
        )
    }

    #[test]
    fn paint_and_erase_use_scene_history_and_saved_grid() {
        let (mut scene, draft) = fixture();
        draft.save(&mut scene).unwrap();
        let mut doc = Document::new(scene, None);
        let ctx = egui::Context::default();
        let mut panel = TilemapPanel {
            brush: 1,
            ..Default::default()
        };
        let frame = |doc: &mut Document, panel: &mut TilemapPanel, events, dragging| {
            let before = doc.scene.clone();
            let mut origin = egui::Pos2::ZERO;
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(220.0, 200.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    egui::ScrollArea::both().show(ui, |ui| {
                        origin = ui.next_widget_position();
                        panel.paint_grid(ui, doc.scene.tilemaps.get_mut(&draft.id).unwrap(), None);
                    });
                },
            );
            doc.record_frame(before, dragging);
            origin
        };
        let click = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let origin = frame(&mut doc, &mut panel, vec![], false);
        let start = origin + vec2(16.0, 16.0);
        let middle = origin + vec2(80.0, 48.0);
        let end = origin + vec2(144.0, 80.0);
        frame(
            &mut doc,
            &mut panel,
            vec![egui::Event::PointerMoved(start), click(start, true)],
            true,
        );
        frame(
            &mut doc,
            &mut panel,
            vec![egui::Event::PointerMoved(middle)],
            true,
        );
        frame(
            &mut doc,
            &mut panel,
            vec![egui::Event::PointerMoved(end), click(end, false)],
            false,
        );
        let map = &doc.scene.tilemaps[&draft.id];
        assert_eq!(map.cell(0, 0), Some(1));
        assert_eq!(map.cell(2, 1), Some(1));
        assert_eq!(map.cell(4, 2), Some(1));
        panel.erase = true;
        frame(
            &mut doc,
            &mut panel,
            vec![egui::Event::PointerMoved(middle), click(middle, true)],
            true,
        );
        frame(&mut doc, &mut panel, vec![click(middle, false)], false);
        assert_eq!(doc.scene.tilemaps[&draft.id].cell(2, 1), None);
        doc.undo();
        assert_eq!(doc.scene.tilemaps[&draft.id].cell(2, 1), Some(1));
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("Map.futty.scene.ron");
        doc.scene.save_new(&file).unwrap();
        assert_eq!(
            Scene::load(&file).unwrap().tilemaps[&draft.id],
            doc.scene.tilemaps[&draft.id]
        );
    }

    #[test]
    fn resize_keeps_top_left_cells_and_failed_settings_are_atomic() {
        let (mut scene, mut draft) = fixture();
        draft.save(&mut scene).unwrap();
        draft.existing = true;
        let live = scene.tilemaps.get_mut(&draft.id).unwrap();
        paint_line(live, [1, 1], [4, 1], Some(1));
        draft.size = [3, 4];
        draft.save(&mut scene).unwrap();
        assert_eq!(scene.tilemaps[&draft.id].size, [3, 4]);
        assert_eq!(scene.tilemaps[&draft.id].cell(2, 1), Some(1));
        assert_eq!(scene.tilemaps[&draft.id].cell(2, 3), None);
        let before = scene.clone();
        draft.map.atlas = [1, 1];
        assert!(draft.save(&mut scene).is_err());
        assert_eq!(scene, before);
    }
}

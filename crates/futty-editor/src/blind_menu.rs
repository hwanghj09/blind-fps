use std::{
    error::Error,
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    time::Duration,
};

use eframe::{
    App,
    egui::{self, Color32, Key, RichText},
};
use futty_mcp::TrainingServer;
use uuid::Uuid;

use crate::{
    blind_audio::{BlindAudio, Sound},
    blind_fps::{ICE, INK, MUTED, PAPER, cut_plate},
    blind_settings::{BlindSettings, SettingsPanel},
    network_player::NetworkPlayer,
};

const MAPS: [(&str, &str, u16); 2] = [
    ("Station concourse", "station.futty.scene.ron", 37930),
    ("Blackout warehouse", "warehouse.futty.scene.ron", 37931),
];
const SOLO_MAPS: [(&str, u16); 2] = [
    ("station-1v1.futty.scene.ron", 37932),
    ("warehouse-1v1.futty.scene.ron", 37933),
];
const STEEL: Color32 = Color32::from_rgb(17, 28, 33);
const ACTION: Color32 = Color32::from_rgb(241, 206, 145);
const MAP_DETAIL: [&str; 2] = [
    "Tile concourse and support pillars",
    "Metal walkways and cargo racks",
];
const ART: [&[u8]; 2] = [
    include_bytes!("../../../examples/blind-fps/art/station.png"),
    include_bytes!("../../../examples/blind-fps/art/warehouse.png"),
];

pub(crate) fn has_maps(root: &Path) -> bool {
    MAPS.iter().all(|(_, file, _)| root.join(file).is_file())
        && SOLO_MAPS.iter().all(|(file, _)| root.join(file).is_file())
}

pub(crate) struct BlindMenu {
    root: PathBuf,
    gpu: eframe::egui_wgpu::RenderState,
    art: [egui::TextureHandle; 2],
    audio: BlindAudio,
    settings: BlindSettings,
    settings_panel: SettingsPanel,
    server: String,
    codes: [String; 4],
    solo: bool,
    map: usize,
    show_controls: bool,
    player: Option<NetworkPlayer>,
    training: Option<TrainingServer>,
    roster: Option<usize>,
    playing: bool,
    notice: String,
}

impl BlindMenu {
    pub(crate) fn new(
        cc: &eframe::CreationContext<'_>,
        root: &Path,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        if !has_maps(root) {
            return Err("Both maps for 1v1 and 2v2 must be in the game folder".into());
        }
        let load_art = |map: usize| -> Result<egui::TextureHandle, Box<dyn Error + Send + Sync>> {
            let rgba = futty_assets::png(ART[map])
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [rgba.width() as usize, rgba.height() as usize],
                rgba.as_raw(),
            );
            Ok(cc
                .egui_ctx
                .load_texture(MAPS[map].0, image, egui::TextureOptions::LINEAR))
        };
        Ok(Self {
            root: root.to_owned(),
            art: [load_art(0)?, load_art(1)?],
            audio: BlindAudio::default(),
            gpu: cc
                .wgpu_render_state
                .clone()
                .ok_or("A wgpu device is required")?,
            settings: BlindSettings::load(cc.storage),
            settings_panel: SettingsPanel::default(),
            server: std::env::var("FUTTY_BLIND_SERVER").unwrap_or_else(|_| "49.50.143.148".into()),
            codes: std::array::from_fn(|_| std::env::var("FUTTY_ROOM_CODE").unwrap_or_default()),
            solo: false,
            map: 0,
            show_controls: false,
            player: None,
            training: None,
            roster: None,
            playing: false,
            notice: String::new(),
        })
    }

    fn code_index(&self) -> usize {
        self.map + if self.solo { 2 } else { 0 }
    }

    fn begin(&mut self, ctx: &egui::Context) {
        let result = (|| {
            let ip = self
                .server
                .trim()
                .parse::<Ipv4Addr>()
                .map_err(|_| "Enter a valid server IPv4 address.")?;
            let room_code = self.codes[self.code_index()].trim();
            let code = if room_code.is_empty() {
                None
            } else {
                Some(Uuid::parse_str(room_code).map_err(|_| "Enter a valid room code.")?)
            };
            let (_, file, port) = MAPS[self.map];
            let (file, port) = if self.solo {
                SOLO_MAPS[self.map]
            } else {
                (file, port)
            };
            NetworkPlayer::connect(
                ctx,
                self.gpu.clone(),
                self.settings.input(),
                &self.root.join(file),
                SocketAddrV4::new(ip, port),
                code,
            )
        })();
        match result {
            Ok(player) => {
                self.audio.play(Sound::Search, 0.45);
                self.player = Some(player);
                self.roster = None;
                self.notice.clear();
            }
            Err(error) => self.connection_failed(ctx, &error.to_string()),
        }
    }

    fn start_training(&mut self, ctx: &egui::Context) {
        let result = (|| -> Result<_, Box<dyn Error + Send + Sync>> {
            let scene = self.root.join("training.futty.scene.ron");
            let training = TrainingServer::start(&scene)?;
            let player = NetworkPlayer::connect(
                ctx,
                self.gpu.clone(),
                self.settings.input(),
                &scene,
                training.address,
                None,
            )?;
            Ok((training, player))
        })();
        match result {
            Ok((training, player)) => {
                self.audio.play(Sound::Search, 0.45);
                self.training = Some(training);
                self.player = Some(player);
                self.roster = None;
                self.notice.clear();
            }
            Err(error) => self.connection_failed(ctx, &error.to_string()),
        }
        ctx.request_repaint();
    }

    fn settings_ui(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if self.settings_panel.show(ctx, &mut self.settings) {
            self.audio.set_gain(self.settings.menu_gain());
            if let Some(storage) = frame.storage_mut() {
                self.settings.save(storage);
            }
            ctx.request_repaint();
        }
    }

    fn connection_failed(&mut self, ctx: &egui::Context, error: &str) {
        self.audio.play(Sound::Error, 0.49);
        self.return_to_menu(ctx, error);
    }

    fn return_to_menu(&mut self, ctx: &egui::Context, notice: &str) {
        if let Some(mut player) = self.player.take() {
            player.release_cursor(ctx);
        }
        self.training = None;
        self.playing = false;
        self.roster = None;
        self.notice = notice.to_owned();
        ctx.send_viewport_cmd(egui::ViewportCommand::Title("Blind FPS".into()));
    }
}

impl App for BlindMenu {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.settings.save(storage);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let settings_were_open = self.settings_panel.open;
        if ctx.current_pass_index() == 0 && (self.playing || self.player.is_none()) {
            self.settings_panel.shortcut(&ctx);
        }
        let block_controls = settings_were_open || self.settings_panel.open;
        self.audio.set_gain(self.settings.menu_gain());
        self.audio.update();
        if self.playing && !block_controls && ctx.input(|i| i.key_pressed(Key::F6)) {
            self.audio.play(Sound::Back, 0.40);
            self.return_to_menu(&ctx, "Returned to menu.");
        }
        if self.playing
            && let Some(player) = &mut self.player
        {
            if let Some(error) = player.connection_error().map(str::to_owned) {
                self.connection_failed(&ctx, &error);
            } else if player.match_ready() {
                if block_controls {
                    player.release_cursor(&ctx);
                }
                player.set_blind_settings(self.settings, block_controls);
                player.ui(ui, frame);
                self.settings_ui(&ctx, frame);
                return;
            } else {
                player.release_cursor(&ctx);
                self.playing = false;
                self.settings_panel = SettingsPanel::default();
            }
        }
        if self.player.is_some() && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.audio.play(Sound::Back, 0.40);
            self.return_to_menu(&ctx, "Match search canceled.");
        }
        if let Some(player) = &mut self.player {
            match player.poll_queue() {
                Ok((_, true)) => {
                    self.playing = true;
                    player.set_blind_settings(self.settings, false);
                    player.ui(ui, frame);
                    return;
                }
                Ok((count, false)) => {
                    if self.roster.is_some_and(|previous| count > previous) {
                        self.audio.play(Sound::PlayerJoined, 0.48);
                    }
                    self.roster = Some(count);
                }
                Err(error) => self.connection_failed(&ctx, &error.to_string()),
            }
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        let searching = self.player.is_some();
        let selection = (self.map, self.solo, self.show_controls);
        let mut start = false;
        let mut practice = false;
        let mut cancel = false;
        if !block_controls && ctx.input(|i| i.key_pressed(Key::F1)) {
            self.show_controls = !self.show_controls;
        }
        if !searching && !block_controls && !ctx.text_edit_focused() {
            if ctx.input(|i| i.key_pressed(Key::Num1)) {
                self.map = 0;
            }
            if ctx.input(|i| i.key_pressed(Key::Num2)) {
                self.map = 1;
            }
            if ctx.input(|input| input.key_pressed(Key::D)) {
                self.solo = !self.solo;
            }
            start =
                ctx.input(|i| i.key_pressed(Key::Enter)) && ctx.memory(|m| m.focused().is_none());
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(INK))
            .show(ui, |ui| {
                if block_controls {
                    ui.disable();
                }
                let bounds = ui.max_rect();
                paint_backdrop(ui, bounds, &self.art[self.map]);
                let wide = bounds.width() >= 740.0;
                let margin = if wide { 52.0 } else { 20.0 };
                let width = (bounds.width() - margin * 2.0).clamp(210.0, 360.0);
                if wide {
                    paint_map_title(ui, bounds, self.map);
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(if bounds.height() > 650.0 { 53.0 } else { 25.0 });
                        ui.horizontal_top(|ui| {
                            ui.add_space(margin);
                            ui.allocate_ui_with_layout(
                                egui::vec2(width, 0.0),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    ui.set_width(width);
                                    paint_wordmark(ui, width, self.solo);
                                    let capacity = if self.solo { 2 } else { 4 };
                                    ui.add_space(22.0);
                                    if searching {
                                        let count = self.roster.unwrap_or(0);
                                        ui.label(
                                            RichText::new(if self.training.is_some() {
                                                "Starting training"
                                            } else if count == 0 {
                                                "Connecting"
                                            } else {
                                                "Searching for players"
                                            })
                                            .size(25.0)
                                            .strong()
                                            .color(PAPER),
                                        );
                                        if self.training.is_none() {
                                            ui.label(
                                                RichText::new(format!(
                                                    "{}  /  {count} of {capacity} players",
                                                    MAPS[self.map].0
                                                ))
                                                .color(MUTED),
                                            );
                                            queue_slots(ui, width, count, capacity);
                                        }
                                        ui.add_space(18.0);
                                        cancel =
                                            menu_button(ui, "Cancel search", "ESC", width, false)
                                                .clicked();
                                    } else {
                                        ui.horizontal(|ui| {
                                            let half = (width - ui.spacing().item_spacing.x) * 0.5;
                                            if map_choice(ui, "1v1", "", half, self.solo).clicked()
                                            {
                                                self.solo = true;
                                            }
                                            if map_choice(ui, "2v2", "", half, !self.solo).clicked()
                                            {
                                                self.solo = false;
                                            }
                                        });
                                        ui.add_space(8.0);
                                        ui.label(
                                            RichText::new("Select battleground")
                                                .size(16.0)
                                                .color(PAPER),
                                        );
                                        ui.add_space(3.0);
                                        for (map, (name, _, _)) in MAPS.iter().enumerate() {
                                            let hint = if map == 0 { "1" } else { "2" };
                                            if map_choice(ui, name, hint, width, self.map == map)
                                                .clicked()
                                            {
                                                self.map = map;
                                            }
                                        }
                                        ui.add_space(14.0);
                                        start |=
                                            menu_button(ui, "Find match", "ENTER", width, true)
                                                .clicked();
                                        ui.add_space(5.0);
                                        ui.horizontal(|ui| {
                                            let half = (width - ui.spacing().item_spacing.x) * 0.5;
                                            practice = menu_button(ui, "Training", "", half, false)
                                                .clicked();
                                            if menu_button(ui, "Settings", "F10", half, false)
                                                .clicked()
                                            {
                                                self.settings_panel.open = true;
                                                self.audio.play(Sound::Select, 0.44);
                                            }
                                        });
                                    }
                                    if !self.notice.is_empty() {
                                        ui.add_space(6.0);
                                        ui.colored_label(ACTION, &self.notice);
                                    }
                                    ui.add_space(13.0);
                                    if ui
                                        .selectable_label(self.show_controls, "F1   Controls")
                                        .clicked()
                                    {
                                        self.show_controls = !self.show_controls;
                                    }
                                    if self.show_controls {
                                        for (key, action) in self.settings.shortcuts() {
                                            ui.horizontal_wrapped(|ui| {
                                                ui.label(RichText::new(key).monospace().color(ICE));
                                                ui.label(RichText::new(action).color(PAPER));
                                            });
                                        }
                                    }
                                    if !searching {
                                        ui.collapsing("Server settings", |ui| {
                                            let label = ui.label("Server IPv4");
                                            ui.text_edit_singleline(&mut self.server)
                                                .labelled_by(label.id);
                                            let label = ui.label("Private room code (optional)");
                                            let index = self.code_index();
                                            ui.add(
                                                egui::TextEdit::singleline(&mut self.codes[index])
                                                    .password(true),
                                            )
                                            .labelled_by(label.id);
                                        });
                                    }
                                    ui.add_space(18.0);
                                },
                            );
                        });
                    });
            });
        if cancel {
            self.audio.play(Sound::Back, 0.40);
            self.return_to_menu(&ctx, "Match search canceled.");
        }
        if start {
            self.begin(&ctx);
            ctx.request_repaint();
        } else if practice {
            self.start_training(&ctx);
        } else if selection != (self.map, self.solo, self.show_controls) {
            self.audio.play(Sound::Select, 0.44);
        }
        self.settings_ui(&ctx, frame);
    }
}

fn paint_wordmark(ui: &mut egui::Ui, width: f32, solo: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 111.0), egui::Sense::hover());
    let painter = ui.painter();
    let title_size = if width < 300.0 { 41.0 } else { 56.0 };
    painter.text(
        rect.left_top(),
        egui::Align2::LEFT_TOP,
        "BLIND FPS",
        egui::FontId::proportional(title_size),
        PAPER,
    );
    painter.line_segment(
        [
            rect.left_bottom() - egui::vec2(0.0, 37.0),
            rect.left_bottom() + egui::vec2(45.0, -37.0),
        ],
        (3.0, ICE),
    );
    painter.text(
        rect.left_bottom(),
        egui::Align2::LEFT_BOTTOM,
        if solo {
            "1v1   /   Capture & hold"
        } else {
            "2v2   /   Capture & hold"
        },
        egui::FontId::monospace(15.0),
        PAPER,
    );
}

fn paint_backdrop(ui: &egui::Ui, rect: egui::Rect, art: &egui::TextureHandle) {
    if !rect.is_positive() {
        return;
    }
    let painter = ui.painter();
    let [width, height] = art.size();
    let ratio = rect.aspect_ratio() / (width as f32 / height as f32);
    let uv = if ratio < 1.0 {
        let start = (1.0 - ratio) * 0.72;
        egui::Rect::from_min_max(egui::pos2(start, 0.0), egui::pos2(start + ratio, 1.0))
    } else {
        let start = (1.0 - ratio.recip()) * 0.56;
        egui::Rect::from_min_max(
            egui::pos2(0.0, start),
            egui::pos2(1.0, start + ratio.recip()),
        )
    };
    painter.image(art.id(), rect, uv, Color32::WHITE);
    let scrim = if rect.width() < 740.0 {
        (0.85, 0.53)
    } else {
        (0.95, 0.1)
    };
    gradient(
        painter,
        rect,
        [
            INK,
            INK.gamma_multiply(scrim.1),
            INK.gamma_multiply(scrim.1),
            INK.gamma_multiply(scrim.0),
        ],
    );
    if rect.width() >= 740.0 {
        let left =
            egui::Rect::from_min_max(rect.min, egui::pos2(rect.left() + 502.0, rect.bottom()));
        gradient(
            painter,
            left,
            [
                INK.gamma_multiply(0.74),
                Color32::TRANSPARENT,
                Color32::TRANSPARENT,
                INK.gamma_multiply(0.65),
            ],
        );
    }
    let floor = egui::Rect::from_min_max(rect.left_bottom() - egui::vec2(0.0, 150.0), rect.max);
    gradient(
        painter,
        floor,
        [
            Color32::TRANSPARENT,
            Color32::TRANSPARENT,
            INK.gamma_multiply(0.94),
            INK.gamma_multiply(0.94),
        ],
    );
}

fn gradient(painter: &egui::Painter, rect: egui::Rect, colors: [Color32; 4]) {
    let mut mesh = egui::Mesh::default();
    for (point, color) in [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ]
    .into_iter()
    .zip(colors)
    {
        mesh.colored_vertex(point, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(mesh);
}

fn paint_map_title(ui: &egui::Ui, bounds: egui::Rect, map: usize) {
    let painter = ui.painter();
    let anchor = bounds.right_bottom() - egui::vec2(36.0, 28.0);
    painter.text(
        anchor - egui::vec2(0.0, 24.0),
        egui::Align2::RIGHT_BOTTOM,
        MAPS[map].0,
        egui::FontId::proportional(if bounds.width() > 1000.0 { 31.0 } else { 24.0 }),
        PAPER,
    );
    painter.text(
        anchor,
        egui::Align2::RIGHT_BOTTOM,
        MAP_DETAIL[map],
        egui::FontId::monospace(12.0),
        ICE,
    );
}

fn map_choice(
    ui: &mut egui::Ui,
    title: &str,
    hint: &str,
    width: f32,
    selected: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 44.0), egui::Sense::click());
    response
        .widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, selected, title));
    let color = if selected || response.hovered() || response.has_focus() {
        ICE
    } else {
        MUTED
    };
    let fill = if selected {
        Color32::from_rgb(19, 53, 59)
    } else {
        STEEL.gamma_multiply(0.9)
    };
    let painter = ui.painter();
    painter.add(cut_plate(
        rect,
        fill,
        color.gamma_multiply(if selected { 0.9 } else { 0.54 }),
    ));
    painter.text(
        rect.left_center() + egui::vec2(15.0, 0.0),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(17.0),
        PAPER,
    );
    painter.text(
        rect.right_center() - egui::vec2(15.0, 0.0),
        egui::Align2::RIGHT_CENTER,
        hint,
        egui::FontId::monospace(13.0),
        color,
    );
    response
}

fn menu_button(
    ui: &mut egui::Ui,
    title: &str,
    hint: &str,
    width: f32,
    primary: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 51.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title));
    let focused = response.hovered() || response.has_focus();
    let fill = if primary {
        if focused {
            Color32::from_rgb(255, 228, 179)
        } else {
            ACTION
        }
    } else {
        STEEL
    };
    let ink = if primary { INK } else { PAPER };
    let painter = ui.painter();
    painter.add(cut_plate(rect, fill, if focused { PAPER } else { fill }));
    painter.text(
        rect.left_center() + egui::vec2(15.0, 0.0),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(22.0),
        ink,
    );
    painter.text(
        rect.right_center() - egui::vec2(15.0, 0.0),
        egui::Align2::RIGHT_CENTER,
        hint,
        egui::FontId::monospace(12.0),
        ink,
    );
    response
}

fn queue_slots(ui: &mut egui::Ui, width: f32, count: usize, capacity: usize) {
    ui.add_space(12.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 29.0), egui::Sense::hover());
    for i in 0..capacity {
        let x = width * i as f32 / capacity as f32;
        let slot = egui::Rect::from_min_size(
            rect.min + egui::vec2(x, 0.0),
            egui::vec2(width / capacity as f32 - 5.0, rect.height()),
        );
        let color = if i < count {
            ICE
        } else {
            MUTED.gamma_multiply(0.4)
        };
        ui.painter().add(cut_plate(slot, STEEL, color));
        ui.painter().line_segment(
            [
                slot.center() - egui::vec2(9.0, 0.0),
                slot.center() + egui::vec2(9.0, 0.0),
            ],
            (2.0, color),
        );
    }
}

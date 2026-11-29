use std::{
    collections::{HashMap, HashSet},
    error::Error,
    io,
    path::Path,
    time::{Duration, Instant},
};

use eframe::egui;
use futty_assets::AnimationSample;
use futty_core::{AssetKind, Transform};
use futty_mcp::{
    AnimationPlayback, DuelResult, GameClient, MAX_NETWORK_PLAYERS, network_first_person,
    network_hud_bindings, network_object_ranges, network_players,
};
use futty_render::{SceneOverrides, draw_objects_with_overrides};
use futty_runtime::{
    CharacterAim, CharacterMode, Hierarchy, InputAction, Scene, SceneDimension, ScriptFields,
    TopDownCollision,
};
use glam::{Quat, Vec3};
use uuid::Uuid;

use crate::{
    blind_fps::BlindView,
    blind_settings::BlindSettings,
    hud_view,
    input::{InputSettings, MouseMode},
    network_audio::NetworkAudio,
    network_pose::{BufferedPose, PoseBuffer},
    network_prediction::MovementPrediction,
    network_spawn::SpawnVisuals,
    range_view::ViewportControls,
    viewport::Viewport,
};

#[derive(Default)]
struct FirstPerson {
    avatars: Vec<Vec<Uuid>>,
    controls: ViewportControls,
    aim: Option<CharacterAim>,
}

struct WorldVisual {
    authored: Transform,
    scoped: bool,
    poses: PoseBuffer<1>,
}

pub(crate) struct NetworkPlayer {
    scene: Scene,
    hierarchy: Hierarchy,
    viewport: Viewport,
    input: InputSettings,
    client: GameClient,
    players: Vec<usize>,
    first_person: Option<FirstPerson>,
    poses: PoseBuffer<MAX_NETWORK_PLAYERS>,
    prediction: Option<MovementPrediction>,
    world: HashMap<Uuid, WorldVisual>,
    spawned: SpawnVisuals,
    audio: NetworkAudio,
    blind: Option<BlindView>,
    blind_settings: BlindSettings,
    input_blocked: bool,
    error: Option<String>,
}

impl NetworkPlayer {
    pub fn load(
        cc: &eframe::CreationContext<'_>,
        path: &Path,
        address: &str,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let address: std::net::SocketAddrV4 = address.parse()?;
        let code = if address.ip().is_loopback() {
            None
        } else {
            std::env::var("FUTTY_ROOM_CODE")
                .ok()
                .filter(|code| !code.trim().is_empty())
                .map(|code| Uuid::parse_str(code.trim()))
                .transpose()?
        };
        let gpu = cc
            .wgpu_render_state
            .clone()
            .ok_or("A wgpu device is required")?;
        let mut player = Self::connect(
            &cc.egui_ctx,
            gpu,
            InputSettings::load(cc.storage),
            path,
            address,
            code,
        )?;
        player.set_blind_settings(BlindSettings::load(cc.storage), false);
        Ok(player)
    }

    pub(crate) fn connect(
        ctx: &egui::Context,
        gpu: eframe::egui_wgpu::RenderState,
        input: InputSettings,
        path: &Path,
        address: std::net::SocketAddrV4,
        code: Option<Uuid>,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let scene = Scene::load(path).map_err(|error| io::Error::other(error.to_string()))?;
        let players = network_players(&scene)?;
        let camera = scene
            .camera_index(None)
            .ok_or("Multiplayer view requires a camera")?;
        let first_person = network_first_person(&scene, &players);
        if !first_person
            && scene.dimension == SceneDimension::ThreeD
            && scene.entities[camera].character.is_some()
        {
            return Err("Assign perspective cameras to both players or use a shared camera".into());
        }
        let player_ids: Vec<_> = players
            .iter()
            .map(|&index| scene.entities[index].uuid)
            .collect();
        let hierarchy = scene
            .hierarchy()
            .map_err(|error| io::Error::other(error.to_string()))?;
        let first_person = first_person.then(|| FirstPerson {
            avatars: players
                .iter()
                .map(|&player| {
                    hierarchy
                        .order
                        .iter()
                        .skip_while(|&&(index, _)| index != player)
                        .skip(1)
                        .take_while(|&&(_, depth)| depth > 0)
                        .map(|&(index, _)| scene.entities[index].uuid)
                        .collect()
                })
                .collect(),
            ..Default::default()
        });
        let mut viewport = Viewport::new(gpu);
        for asset in scene
            .assets
            .iter()
            .filter(|asset| matches!(asset.kind, AssetKind::Model | AssetKind::Texture))
        {
            let bytes = futty_assets::read_saved(path, asset)
                .map_err(|error| io::Error::other(error.to_string()))?;
            viewport
                .upload(asset, &bytes)
                .map_err(|error| io::Error::other(error.to_string()))?;
            if scene
                .hud
                .iter()
                .any(|widget| widget.image == Some(asset.id))
            {
                viewport.ui_image(ctx, asset.id, Some(&bytes));
            }
        }
        let input = input.with_profile(&scene.input);
        let tracked = network_object_ranges(&scene)?;
        let prediction = TopDownCollision::new(&scene).map(MovementPrediction::new);
        let audio = NetworkAudio::load(&scene, path)?;
        let mut client = if !address.ip().is_loopback()
            && !address.ip().is_private()
            && futty_mcp::arena_marker(&scene).is_some()
        {
            let map = match path.file_name().and_then(|name| name.to_str()) {
                Some("station.futty.scene.ron") => 0,
                Some("warehouse.futty.scene.ron") => 1,
                Some("station-1v1.futty.scene.ron") => 2,
                Some("warehouse-1v1.futty.scene.ron") => 3,
                _ => return Err("Choose a packaged Blind FPS map for online matchmaking".into()),
            };
            let relay = std::net::SocketAddrV4::new(*address.ip(), 3000);
            GameClient::connect_tcp(relay, map, code, player_ids)?
        } else {
            GameClient::connect(address, code, player_ids)?
        };
        client.track_world(
            tracked
                .iter()
                .map(|&(i, _)| scene.entities[i].uuid)
                .collect(),
        )?;
        client.track_hud(network_hud_bindings(&scene));
        client.track_audio();
        client.track_spawns(
            scene
                .prefabs
                .values()
                .any(|prefab| prefab.sync_network_spawn()),
        );
        let world = tracked
            .into_iter()
            .map(|(i, range)| {
                let object = &scene.entities[i];
                (
                    object.uuid,
                    WorldVisual {
                        authored: object.transform,
                        scoped: range.is_some(),
                        poses: PoseBuffer::default(),
                    },
                )
            })
            .collect();
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
            "Futty Multiplayer - {}",
            scene.name
        )));
        let blind = BlindView::new(&scene);
        Ok(Self {
            scene,
            hierarchy,
            viewport,
            input,
            client,
            players,
            first_person,
            poses: PoseBuffer::default(),
            prediction,
            world,
            spawned: SpawnVisuals::default(),
            audio,
            blind,
            blind_settings: BlindSettings::default(),
            input_blocked: false,
            error: None,
        })
    }

    pub(crate) fn poll_queue(&mut self) -> io::Result<(usize, bool)> {
        self.client.poll_with_aim(None, None)?;
        let snapshot = self.client.snapshot();
        Ok((
            snapshot.map_or(0, |s| s.players.iter().filter(|p| p.connected).count()),
            self.match_ready(),
        ))
    }

    pub(crate) fn match_ready(&self) -> bool {
        self.client
            .snapshot()
            .is_some_and(|s| s.arena.as_ref().is_some_and(|a| a.ready))
    }

    pub(crate) fn release_cursor(&mut self, ctx: &egui::Context) {
        if let Some(view) = &mut self.first_person {
            view.controls.release(ctx);
        }
    }

    pub(crate) fn set_blind_settings(&mut self, settings: BlindSettings, input_blocked: bool) {
        self.input_blocked = input_blocked;
        if let Some(view) = &mut self.blind {
            self.blind_settings = settings;
            self.input = settings.input();
            view.set_settings(settings);
        }
    }

    pub(crate) fn connection_error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

impl eframe::App for NetworkPlayer {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let now = Instant::now();
        if ctx.current_pass_index() == 0 && self.error.is_none() {
            let (keys, aim) = if self.input_blocked {
                (None, None)
            } else if let Some(view) = &mut self.first_person {
                let own = self.client.snapshot().and_then(|state| {
                    if state.finished()
                        || state
                            .arena
                            .as_ref()
                            .is_some_and(|arena| !arena.ready || arena.respawn > 0)
                    {
                        return None;
                    }
                    state.players.iter().find(|player| {
                        self.client.player() == Some(player.id)
                            && player.active == Some(true)
                            && player.connected
                    })
                });
                if view.aim.is_none()
                    && let Some(rotation) = own
                        .and_then(|player| player.rotation)
                        .map(Quat::from_array)
                        .filter(|rotation| (0.5..=1.5).contains(&rotation.length_squared()))
                {
                    view.aim = Some(CharacterAim::from_rotation(rotation.normalize()));
                }
                let mouse = view.controls.mouse_ready();
                let (_, input, _) = view.controls.input(
                    &ctx,
                    own.map(|_| ctx.viewport_rect()),
                    MouseMode::FirstPerson,
                    &self.input,
                    false,
                    false,
                );
                let keyboard =
                    self.blind.is_some() && own.is_some() && ctx.input(|input| input.focused);
                let keys = if keyboard {
                    Some(BlindView::control(
                        &ctx,
                        input,
                        &mut view.aim,
                        self.blind_settings,
                        mouse && !view.controls.cursor_free(),
                    ))
                } else {
                    (!view.controls.cursor_free()).then_some(input)
                };
                if let Some(input) = &keys {
                    view.aim = view
                        .aim
                        .map(|aim| aim.turned(InputSettings::aim_delta(input)));
                }
                (keys, own.and(view.aim))
            } else {
                (
                    ctx.input(|input| {
                        input
                            .focused
                            .then(|| self.input.sample(input, false, false))
                    }),
                    None,
                )
            };
            let previous_sequence = self.client.input_sequence();
            let was_reconnecting = self.client.is_reconnecting();
            if let Err(error) = self.client.poll_with_aim(keys.as_ref(), aim) {
                self.error = Some(error.to_string());
                self.audio.stop();
                if let Some(view) = &mut self.first_person {
                    view.controls.release(&ctx);
                }
            }
            if !was_reconnecting && self.client.is_reconnecting() {
                self.poses = PoseBuffer::default();
                for visual in self.world.values_mut() {
                    visual.poses = PoseBuffer::default();
                }
                self.spawned = SpawnVisuals::default();
                self.audio.reset_connection();
                if let Some(view) = &mut self.first_person {
                    view.aim = None;
                    view.controls.release(&ctx);
                }
            }
            if self.error.is_none() {
                self.audio.update(&mut self.client);
            }
            if let Some(prediction) = &mut self.prediction {
                let sequence = self.client.input_sequence();
                let direction = keys
                    .as_ref()
                    .map_or(Vec3::ZERO, TopDownCollision::direction);
                prediction.record(
                    now,
                    direction,
                    (sequence != previous_sequence).then_some(sequence),
                );
            }
        }
        let snapshot = self.client.snapshot();
        let own_player = self.client.player();
        if let Some(blind) = &mut self.blind {
            let problem = if self.client.is_reconnecting() {
                Some("Connection interrupted. Reconnecting.")
            } else {
                self.error.as_deref()
            };
            if blind.update(
                &ctx,
                snapshot,
                own_player,
                self.first_person.as_ref().and_then(|view| view.aim),
                problem,
                now,
                (!self.input_blocked && ctx.input(|input| input.focused)).then_some(
                    self.first_person
                        .as_ref()
                        .is_some_and(|view| view.controls.mouse_ready()),
                ),
            ) && let Some(view) = &mut self.first_person
            {
                view.aim = None;
            }
        }
        let prediction_source = snapshot.and_then(|snapshot| {
            if self.error.is_some() || snapshot.finished() {
                return None;
            }
            let i = snapshot
                .players
                .iter()
                .position(|player| Some(player.id) == own_player)?;
            let player = &snapshot.players[i];
            if !player.connected
                || player.active != Some(true)
                || player
                    .health
                    .as_ref()
                    .is_some_and(|health| health.current <= 0.0)
            {
                return None;
            }
            let object = &self.scene.entities[self.players[i]];
            let controller = object
                .character
                .filter(|controller| controller.mode != CharacterMode::SideScroller)?;
            let pose = decode_transform(player.position, player.rotation, object.transform)?;
            Some((snapshot.tick, player, controller, pose))
        });
        let predicted = self.prediction.as_mut().and_then(|prediction| {
            let Some((tick, player, controller, mut pose)) = prediction_source else {
                prediction.reset();
                return None;
            };
            prediction.reconcile(
                now,
                controller,
                tick,
                pose.translation,
                player
                    .applied_input
                    .map(|ack| (ack.sequence, ack.since_tick)),
            );
            pose.translation = prediction.present(now, controller)?;
            Some((player.id, pose))
        });
        if ctx.current_pass_index() == 0
            && let Some(snapshot) = snapshot
        {
            self.poses.push(
                snapshot.tick,
                std::array::from_fn(|i| {
                    let Some(player) = snapshot.players.get(i) else {
                        return BufferedPose::default();
                    };
                    BufferedPose {
                        active: player.connected,
                        animation: player.animation.map(decode_animation),
                        transform: decode_transform(
                            player.position,
                            player.rotation,
                            self.scene.entities[self.players[i]].transform,
                        ),
                    }
                }),
                now,
            );
            for page in self.client.world_pages() {
                for prop in &page.objects {
                    if let Some(visual) = self.world.get_mut(&prop.id) {
                        visual.poses.push(
                            page.tick,
                            [BufferedPose {
                                active: prop.active,
                                animation: prop.animation.map(decode_animation),
                                transform: decode_transform(
                                    prop.position,
                                    prop.rotation,
                                    visual.authored,
                                ),
                            }],
                            now,
                        );
                    }
                }
            }
            if let Some(snapshot) = self.client.spawn_snapshot()
                && let Err(error) = self.spawned.update(&self.scene, snapshot, now)
            {
                self.error = Some(error.into());
            }
        }
        if self.blind.is_none() {
            egui::Panel::bottom("multiplayer-status").show(ui, |ui| {
                if let Some(error) = &self.error {
                    ui.label(format!("Disconnected · {error}"));
                } else if self.client.is_reconnecting() {
                    ui.label("Reconnecting to server…");
                } else if let Some(snapshot) = snapshot {
                    ui.horizontal_wrapped(|ui| {
                        for (index, player) in snapshot.players.iter().enumerate() {
                            if index > 0 {
                                ui.separator();
                            }
                            let label = if own_player == Some(player.id) {
                                " (you)"
                            } else {
                                ""
                            };
                            let name = format!("Player {}{label}", index + 1);
                            if let Some(object) = self
                                .scene
                                .entities
                                .iter()
                                .find(|object| object.uuid == player.id)
                            {
                                let [r, g, b] = object.color.map(|value| (255.0 * value) as u8);
                                ui.colored_label(egui::Color32::from_rgb(r, g, b), name);
                            } else {
                                ui.label(name);
                            }
                            if !player.connected {
                                ui.weak("Offline");
                            } else if let Some(health) = &player.health {
                                ui.label(format!("HP {:.0}/{:.0}", health.current, health.max));
                            } else {
                                ui.weak("Connected");
                            }
                        }
                        if let Some(result) = snapshot.duel.as_ref().and_then(|duel| duel.result) {
                            ui.separator();
                            ui.strong(match result {
                                DuelResult::Winner(winner) if Some(winner) == own_player => {
                                    "You won"
                                }
                                DuelResult::Winner(_) => "You lost",
                                DuelResult::Draw => "Draw",
                            });
                        } else if let Some(outcome) = &snapshot.outcome {
                            ui.separator();
                            ui.label(format!("Result: {outcome}"));
                        } else if snapshot.requested_scene.is_some() {
                            ui.separator();
                            ui.label("The server finished this scene");
                        }
                        if let Some(issue) = self.audio.issue() {
                            ui.weak("Audio unavailable").on_hover_text(issue);
                        }
                    });
                } else {
                    ui.label("Connecting to server…");
                }
            });
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                let rect = ui.max_rect();
                if rect.width() < 2.0 || rect.height() < 2.0 {
                    return;
                }
                let mut poses = HashMap::new();
                let mut animations = HashMap::new();
                for (&index, pose) in self.players.iter().zip(self.poses.sample(now)) {
                    let id = self.scene.entities[index].uuid;
                    poses.extend(pose.transform.map(|transform| (id, transform)));
                    animations.extend(pose.animation.map(|animation| (id, animation)));
                }
                let mut hidden = HashSet::new();
                if let Some(blind) = &self.blind
                    && let Some(view) = &self.first_person
                {
                    for (slot, avatar) in view.avatars.iter().enumerate() {
                        if !blind.show_avatar(snapshot.and_then(|state| state.arena.as_ref()), slot)
                        {
                            hidden.extend(avatar.iter().copied());
                        }
                    }
                }
                if let Some((id, pose)) = predicted {
                    poses
                        .entry(id)
                        .and_modify(|visual| visual.translation = pose.translation)
                        .or_insert(pose);
                }
                for (&id, visual) in &mut self.world {
                    if visual.poses.has_frames() {
                        let [pose] = visual.poses.sample(now);
                        if !pose.active {
                            hidden.insert(id);
                        }
                        if let Some(transform) = pose.transform {
                            poses.insert(id, transform);
                        }
                        if let Some(animation) = pose.animation {
                            animations.insert(id, animation);
                        }
                    } else if visual.scoped {
                        hidden.insert(id);
                    }
                }
                self.spawned.sample(now, &mut poses, &mut hidden);
                let own_camera = self.first_person.as_ref().and_then(|view| {
                    let slot = self
                        .players
                        .iter()
                        .position(|&index| Some(self.scene.entities[index].uuid) == own_player)?;
                    let index = self.players[slot];
                    let object = &self.scene.entities[index];
                    hidden.extend(view.avatars[slot].iter().copied());
                    if let Some(aim) = view.aim {
                        poses
                            .entry(object.uuid)
                            .or_insert(object.transform)
                            .rotation = aim.rotation();
                    }
                    Some(index)
                });
                let frame = draw_objects_with_overrides(
                    &self.scene,
                    &self.hierarchy,
                    None,
                    self.viewport.camera,
                    own_camera.or_else(|| self.scene.camera_index(None)),
                    &[],
                    SceneOverrides {
                        transforms: Some(&poses),
                        animations: Some(&animations),
                        hidden: Some(&hidden),
                        spawned: &self.spawned.objects,
                    },
                );
                let mut render_scene = frame.render_scene(rect.aspect_ratio(), self.scene.sky);
                render_scene.echo = self.blind.as_ref().map(|blind| blind.echo(snapshot, now));
                self.viewport
                    .render_game(ui, rect, render_scene, self.error.is_none());
                let empty = ScriptFields::new();
                hud_view::paint_network(
                    ui,
                    rect,
                    &self.scene,
                    &mut self.viewport,
                    self.client.hud_values().unwrap_or(&empty),
                );
                if self.error.is_none()
                    && self
                        .first_person
                        .as_ref()
                        .is_none_or(|view| !view.controls.cursor_free())
                    && let Some(focus) = snapshot.and_then(|state| state.focus)
                    && let Some(interaction) = self
                        .scene
                        .entities
                        .iter()
                        .chain(&self.spawned.objects)
                        .find(|object| object.uuid == focus)
                        .and_then(|object| object.interaction.as_ref())
                        .filter(|interaction| !interaction.prompt.is_empty())
                {
                    let key = self.input.label(InputAction::Interact);
                    hud_view::paint_interaction_prompt(
                        ui,
                        rect,
                        format!("[{key}] {}", interaction.prompt),
                        0,
                    );
                }
                if let Some(view) = &mut self.first_person {
                    let playable = self.error.is_none()
                        && view.aim.is_some()
                        && snapshot.is_some_and(|state| !state.finished());
                    if playable {
                        let response = ui.interact(
                            rect,
                            ui.scope_id().with("first-person"),
                            egui::Sense::click(),
                        );
                        if view.controls.cursor_free() {
                            view.controls.paint_first_person_with_prompt(
                                ui,
                                &response,
                                !self.input_blocked,
                                self.blind.is_none(),
                            );
                        }
                        if !view.controls.cursor_free() || self.blind.is_some() {
                            let painter = ui.painter().with_clip_rect(rect);
                            let shot = snapshot.and_then(|state| {
                                let slot = state
                                    .players
                                    .iter()
                                    .position(|player| Some(player.id) == own_player)?;
                                state.duel.as_ref()?.shots[slot]
                                    .filter(|shot| state.tick.saturating_sub(shot.tick) <= 9)
                            });
                            let (radius, color) = match shot {
                                Some(shot) if shot.hit => (7.0, egui::Color32::LIGHT_GREEN),
                                Some(_) => (6.0, egui::Color32::WHITE),
                                None => (4.0, egui::Color32::WHITE),
                            };
                            painter.circle_stroke(
                                rect.center(),
                                radius,
                                egui::Stroke::new(3.0, egui::Color32::BLACK),
                            );
                            painter.circle_stroke(
                                rect.center(),
                                radius,
                                egui::Stroke::new(1.25, color),
                            );
                            if shot.is_some_and(|shot| shot.hit) {
                                painter.text(
                                    rect.center() + egui::vec2(0.0, 14.0),
                                    egui::Align2::CENTER_TOP,
                                    "HIT",
                                    egui::FontId::monospace(13.0),
                                    color,
                                );
                            }
                        }
                    } else {
                        view.controls.release(&ctx);
                    }
                }
                if let Some(blind) = &self.blind {
                    blind.hud(ui, rect, snapshot);
                    blind.overlay(ui, rect, snapshot);
                    if let Some(error) = &self.error {
                        ui.painter().text(
                            rect.center() - egui::vec2(0.0, 28.0),
                            egui::Align2::CENTER_BOTTOM,
                            error,
                            egui::FontId::proportional(16.0),
                            crate::blind_fps::PAPER,
                        );
                    }
                }
            });
        if self.error.is_none() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }
}

fn decode_animation((clip, elapsed_ms, looping): AnimationPlayback) -> AnimationSample {
    AnimationSample {
        clip: u32::from(clip),
        seconds: f64::from(elapsed_ms) / 1000.0,
        looping,
    }
}

pub(crate) fn decode_transform(
    position: Option<[f32; 3]>,
    rotation: Option<[f32; 4]>,
    authored: Transform,
) -> Option<Transform> {
    let translation = Vec3::from_array(position?);
    let rotation = Quat::from_array(rotation?);
    if !translation.is_finite() || !(0.5..=1.5).contains(&rotation.length_squared()) {
        return None;
    }
    Some(Transform {
        translation,
        rotation: rotation.normalize(),
        ..authored
    })
}

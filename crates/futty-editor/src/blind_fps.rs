use std::{collections::HashSet, time::Instant};

use eframe::egui::{self, Align2, Color32, FontId, Key};
use futty_mcp::{
    ArenaSnapshot, CAPTURE_TICKS, CueKind, GameSnapshot, PULSE_REACH, PULSE_TICKS, ZONE_RADIUS,
    arena_marker, training_arena,
};
use futty_render::EchoLight;
use futty_runtime::{CharacterAim, GameInput, InputAction, Scene};
use glam::{Quat, Vec3, Vec3Swizzles};
use uuid::Uuid;

use crate::{
    blind_audio::{BlindAudio, Sound},
    blind_settings::{BlindSettings, Control},
};

pub(crate) const INK: Color32 = Color32::from_rgb(9, 16, 24);
pub(crate) const PAPER: Color32 = Color32::from_rgb(223, 238, 243);
pub(crate) const MUTED: Color32 = Color32::from_rgb(143, 166, 180);
pub(crate) const ICE: Color32 = Color32::from_rgb(117, 226, 232);
const AMBER: Color32 = Color32::from_rgb(249, 179, 120);
pub(crate) struct BlindView {
    dim: bool,
    ripples: bool,
    zone: Vec3,
    landmark: Vec3,
    warehouse: bool,
    training: bool,
    settings: BlindSettings,
    tapped: bool,
    hits: u16,
    own: Option<usize>,
    audio: BlindAudio,
    last_frame: Option<(u64, Instant)>,
    heard: HashSet<(u64, CueKind, [i16; 2], u8)>,
    contact: Option<(CueKind, Vec3)>,
    last_zone: (Option<u8>, bool),
    was_ready: bool,
    last_round: u64,
    down: bool,
    result_tick: Option<u64>,
    show_help: bool,
    next_beacon: u64,
    next_landmark: u64,
}

impl BlindView {
    pub(crate) fn new(scene: &Scene) -> Option<Self> {
        let zone = arena_marker(scene)?.transform.translation;
        let landmark = scene
            .entities
            .iter()
            .find(|object| object.tags.iter().any(|t| t == "blind_fps_landmark"))
            .map_or(zone, |object| object.transform.translation);
        Some(Self {
            dim: false,
            ripples: true,
            zone,
            landmark,
            warehouse: scene.name.contains("Warehouse"),
            training: training_arena(scene),
            settings: BlindSettings::default(),
            tapped: false,
            hits: 0,
            audio: BlindAudio::default(),
            own: None,
            last_frame: None,
            heard: HashSet::new(),
            contact: None,
            last_zone: (None, false),
            was_ready: false,
            last_round: 0,
            down: false,
            result_tick: None,
            show_help: false,
            next_beacon: 0,
            next_landmark: 0,
        })
    }

    pub(crate) fn set_settings(&mut self, settings: BlindSettings) {
        self.settings = settings;
        self.audio.set_gain(settings.effects_gain());
    }

    pub(crate) fn echo(&self, snapshot: Option<&GameSnapshot>, now: Instant) -> EchoLight {
        let pulse = snapshot.and_then(|state| state.arena.as_ref()?.pulse);
        let ticks = self.last_frame.map_or(0.0, |(tick, arrival)| {
            tick as f64
                + now
                    .saturating_duration_since(arrival)
                    .as_secs_f64()
                    .min(0.12)
                    * 60.0
        });
        let progress = pulse.map_or(1.0, |pulse| {
            ((ticks - pulse.0 as f64) / PULSE_TICKS as f64).clamp(0.0, 1.0) as f32
        });
        EchoLight {
            center: pulse.map_or(Vec3::ZERO, |pulse| pulse.position()),
            radius: progress * PULSE_REACH,
            strength: if self.ripples && pulse.is_some() {
                (1.0 - progress).sqrt()
            } else {
                0.0
            },
            ambient: if self.dim { 0.16 } else { 0.0 },
        }
    }

    pub(crate) fn show_avatar(&self, arena: Option<&ArenaSnapshot>, index: usize) -> bool {
        self.ripples && arena.is_some_and(|arena| arena.visible & (1 << index) != 0)
    }

    pub(crate) fn control(
        ctx: &egui::Context,
        mut keys: GameInput,
        aim: &mut Option<CharacterAim>,
        settings: BlindSettings,
        mouse: bool,
    ) -> GameInput {
        use Control::*;
        ctx.input(|input| {
            let step = input.stable_dt.clamp(0.005, 0.05);
            let axis = |positive, negative| {
                i8::from(input.key_down(positive)) as f32
                    - i8::from(input.key_down(negative)) as f32
            };
            if let Some(a) = aim {
                *a = a.turned([
                    axis(Key::ArrowRight, Key::ArrowLeft) * step * 75.0,
                    axis(Key::ArrowUp, Key::ArrowDown) * step * 54.0,
                ]);
                if settings.read(Center, input, mouse).pressed {
                    *a = CharacterAim::from_degrees([a.degrees()[0], 0.0]).unwrap_or(*a);
                }
            }
            for (action, control) in [
                (InputAction::MoveForward, Forward),
                (InputAction::MoveBackward, Back),
                (InputAction::MoveLeft, Left),
                (InputAction::MoveRight, Right),
                (InputAction::Interact, Cane),
                (InputAction::Fire, Fire),
                (InputAction::Reload, Reload),
            ] {
                keys.actions[action as usize] = settings.read(control, input, mouse);
            }
            let alternate = settings.read(FireAlt, input, mouse);
            let fire = &mut keys.actions[InputAction::Fire as usize];
            fire.held |= alternate.held;
            fire.pressed |= alternate.pressed;
            fire.released |= alternate.released;
            keys.actions[InputAction::Jump as usize] = Default::default();
        });
        keys.forward = keys.action(InputAction::MoveForward).held;
        keys.left = keys.action(InputAction::MoveLeft).held;
        keys.backward = keys.action(InputAction::MoveBackward).held;
        keys.right = keys.action(InputAction::MoveRight).held;
        keys
    }

    pub(crate) fn update(
        &mut self,
        ctx: &egui::Context,
        snapshot: Option<&GameSnapshot>,
        own: Option<Uuid>,
        local_aim: Option<CharacterAim>,
        problem: Option<&str>,
        now: Instant,
        controls: Option<bool>,
    ) -> bool {
        self.audio.update();
        let [help, silhouettes, ripples, beacon, echo] = controls.map_or([false; 5], |mouse| {
            ctx.input(|input| {
                [
                    input.key_pressed(Key::F1),
                    input.key_pressed(Key::F3),
                    input.key_pressed(Key::F5),
                    self.settings.read(Control::Ping, input, mouse).pressed,
                    self.settings.read(Control::Echo, input, mouse).pressed,
                ]
            })
        });
        if help {
            self.show_help = !self.show_help;
        }
        if silhouettes {
            self.dim = !self.dim;
        }
        if ripples {
            self.ripples = !self.ripples;
        }
        let Some((state, arena)) = snapshot.and_then(|s| s.arena.as_ref().map(|a| (s, a))) else {
            return false;
        };
        let Some(index) = state.players.iter().position(|p| Some(p.id) == own) else {
            return false;
        };
        self.own = Some(index);
        let actor = state.players[index];
        let Some(at) = actor.position.map(Vec3::from_array) else {
            return false;
        };
        let network_aim = actor
            .rotation
            .map(Quat::from_array)
            .unwrap_or(Quat::IDENTITY);
        let rotation = local_aim.map_or(network_aim, CharacterAim::rotation);
        let ready = arena.ready && problem.is_none();
        let inside = (self.zone - at).xz().length() <= ZONE_RADIUS && arena.respawn == 0;
        let fresh_round = self.last_round != arena.round;
        let just_down = !self.down && arena.respawn > 0;
        let reset = (self.down && arena.respawn == 0) || fresh_round;
        if ready && ((!self.was_ready || fresh_round) && arena.state.winner.is_none()) {
            self.audio.play(Sound::MatchReady, 0.40);
            self.next_beacon = state.tick + 47;
            self.next_landmark = state.tick + 78;
        }
        self.was_ready = ready;
        if reset {
            self.contact = None;
        }
        if ready && just_down {
            self.audio.play(Sound::Down, 0.61);
        }
        self.down = arena.respawn > 0;
        self.last_round = arena.round;
        if let Some(winner) = arena.state.winner {
            if self.result_tick.is_none() {
                self.result_tick = Some(state.tick);
                let sound = if winner as usize == index % 2 {
                    Sound::Win
                } else {
                    Sound::Defeat
                };
                self.audio.play(sound, 0.53);
            }
        } else {
            self.result_tick = None;
        }
        let zone = (arena.state.owner, arena.state.contested);
        if ready && !self.down && !fresh_round && self.result_tick.is_none() {
            if let Some(owner) = zone.0
                && zone.0 != self.last_zone.0
            {
                let sound = if usize::from(owner) == index % 2 {
                    Sound::Captured
                } else {
                    Sound::Lost
                };
                self.audio.play(sound, 0.49);
                self.next_beacon = state.tick + 36;
            } else if zone.1 && !self.last_zone.1 {
                self.audio
                    .spatial(Sound::Contested, self.zone, at, rotation, 0.54);
                self.next_beacon = state.tick + 43;
            }
        }
        self.last_zone = zone;
        if self.last_frame.is_none_or(|(tick, _)| tick != state.tick) {
            self.last_frame = Some((state.tick, now));
            self.heard
                .retain(|(tick, _, _, _)| state.tick.saturating_sub(*tick) < 25);
            for cue in &arena.cues {
                if !self.heard.insert((cue.0, cue.1, cue.2, cue.3)) {
                    continue;
                }
                let local = cue.3 as usize == index && !matches!(cue.1, CueKind::Echo);
                if cue.1 == CueKind::Cane && local {
                    self.contact = None;
                    self.tapped = true;
                }
                if self.training && local && cue.1 == CueKind::Hit {
                    self.hits = self.hits.saturating_add(1);
                }
                if cue.1 == CueKind::Enemy || (cue.1 == CueKind::Echo && self.contact.is_none()) {
                    self.contact = Some((cue.1, cue.position()));
                }
                if self.down && (local || cue.1 == CueKind::Hurt) {
                    continue;
                }
                let sound = Sound::from_cue(cue.1, self.warehouse);
                let volume = match sound {
                    Sound::StationShot | Sound::WarehouseShot if local => 0.50,
                    Sound::StationShot | Sound::WarehouseShot => 0.68,
                    Sound::Cane | Sound::Echo | Sound::Enemy | Sound::Ally => 0.64,
                    Sound::Tile | Sound::Rubber | Sound::Metal => 0.52,
                    Sound::Hit | Sound::Hurt => 0.58,
                    _ => 0.47,
                };
                if local && matches!(sound, Sound::Tile | Sound::Rubber | Sound::Metal) {
                    self.audio.footstep(sound, cue.0, cue.3);
                } else if local {
                    self.audio.play(sound, volume);
                } else {
                    self.audio
                        .spatial(sound, cue.position(), at, rotation, volume);
                }
            }
        }
        if ready && !self.down && self.result_tick.is_none() {
            if state.tick >= self.next_beacon {
                let claim = arena.state.progress as f64 / f64::from(CAPTURE_TICKS);
                let interval = if arena.state.contested {
                    43
                } else if inside {
                    (54.0 - claim * 34.0) as u64
                } else {
                    130
                };
                self.next_beacon = state.tick + interval;
                self.audio.spatial(
                    if arena.state.contested {
                        Sound::Contested
                    } else {
                        Sound::Beacon
                    },
                    self.zone,
                    at,
                    rotation,
                    if inside { 0.34 } else { 0.31 },
                );
            }
            if state.tick >= self.next_landmark {
                self.next_landmark = state.tick + 141;
                let landmark = if self.warehouse {
                    Sound::Warehouse
                } else {
                    Sound::Station
                };
                self.audio
                    .spatial(landmark, self.landmark, at, rotation, 0.30);
            }
        }
        if beacon && ready && !self.down {
            self.audio
                .spatial(Sound::Beacon, self.zone, at, rotation, 0.82);
        }
        if echo
            && ready
            && !self.down
            && let Some((kind, point)) = self.contact
        {
            self.audio.spatial(
                Sound::from_cue(kind, self.warehouse),
                point,
                at,
                rotation,
                0.70,
            );
        }
        reset
    }

    pub(crate) fn hud(&self, ui: &egui::Ui, rect: egui::Rect, snapshot: Option<&GameSnapshot>) {
        let painter = ui.painter().with_clip_rect(rect);
        let Some((state, arena)) = snapshot.and_then(|s| s.arena.as_ref().map(|a| (s, a))) else {
            painter.text(
                rect.center_top() + egui::vec2(0.0, 18.0),
                Align2::CENTER_TOP,
                "Connecting to match",
                FontId::proportional(16.0),
                PAPER,
            );
            return;
        };
        let fill = INK.gamma_multiply(0.94);
        let border = MUTED.gamma_multiply(0.32);
        let anchor = rect.center_top() + egui::vec2(0.0, 14.0);
        let score_size = if rect.width() < 470.0 { 258.0 } else { 332.0 };
        let score = egui::Rect::from_center_size(
            anchor + egui::vec2(0.0, 35.0),
            egui::vec2(score_size, 70.0),
        );
        painter.add(cut_plate(score, fill, border));
        let [blue, amber] = arena.state.score.map(|score| score / 60);
        if self.training {
            painter.text(
                score.left_top() + egui::vec2(12.0, 7.0),
                Align2::LEFT_TOP,
                "TRAINING",
                FontId::monospace(11.0),
                ICE,
            );
            painter.text(
                score.right_top() + egui::vec2(-12.0, 7.0),
                Align2::RIGHT_TOP,
                format!("HITS  {}", self.hits),
                FontId::monospace(11.0),
                PAPER,
            );
        } else {
            for (edge, color, points, label, align) in [
                (score.left_top(), ICE, blue, "BLUE", Align2::LEFT_TOP),
                (score.right_top(), AMBER, amber, "AMBER", Align2::RIGHT_TOP),
            ] {
                let x = if align == Align2::LEFT_TOP {
                    15.0
                } else {
                    -15.0
                };
                painter.text(
                    edge + egui::vec2(x, 8.0),
                    align,
                    label,
                    FontId::monospace(10.0),
                    color,
                );
                painter.text(
                    edge + egui::vec2(x, 21.0),
                    align,
                    format!("{points:02}"),
                    FontId::monospace(30.0),
                    PAPER,
                );
            }
        }
        let color = if arena.state.contested || arena.state.claim.or(arena.state.owner) == Some(1) {
            AMBER
        } else {
            ICE
        };
        let point = score.center_top();
        let marker = point + egui::vec2(0.0, 16.0);
        painter.add(egui::Shape::convex_polygon(
            vec![
                marker - egui::vec2(0.0, 6.0),
                marker + egui::vec2(6.0, 0.0),
                marker + egui::vec2(0.0, 6.0),
                marker - egui::vec2(6.0, 0.0),
            ],
            color,
            egui::Stroke::NONE,
        ));
        let goal = if !self.training {
            zone_status(arena)
        } else if !self.tapped {
            format!("{}  Tap cane", self.settings.label(Control::Cane))
        } else if self.hits == 0 {
            "Reveal and hit a target".into()
        } else if arena.state.owner == Some(0) {
            "Practice complete".into()
        } else if arena.state.progress > 0 {
            zone_status(arena)
        } else {
            format!(
                "{}  Ping and hold the zone",
                self.settings.label(Control::Ping)
            )
        };
        painter.text(
            point + egui::vec2(0.0, 27.0),
            Align2::CENTER_TOP,
            goal,
            FontId::proportional(12.0),
            color,
        );
        let rail = egui::Rect::from_center_size(
            point + egui::vec2(0.0, 54.0),
            egui::vec2(score_size * 0.43, 4.0),
        );
        let progress = f32::from(arena.state.progress) / f32::from(CAPTURE_TICKS);
        meter(&painter, rail, progress, color, border);

        let margin = if rect.width() < 470.0 { 9.0 } else { 24.0 };
        let health = egui::Rect::from_min_size(
            rect.left_bottom() + egui::vec2(margin, -72.0),
            egui::vec2(128., 58.),
        );
        let ammo = egui::Rect::from_min_size(
            rect.right_bottom() + egui::vec2(-margin - 128.0, -72.0),
            egui::vec2(128., 58.),
        );
        for plate in [health, ammo] {
            painter.add(cut_plate(plate, fill, border));
        }
        let hp = self
            .own
            .and_then(|index| state.players[index].health)
            .map_or(0.0, |value| value.current);
        let hp_color = if hp < 35.0 { AMBER } else { ICE };
        painter.text(
            health.left_top() + egui::vec2(10., 6.),
            Align2::LEFT_TOP,
            "VITALS",
            FontId::monospace(10.),
            hp_color,
        );
        painter.text(
            health.left_top() + egui::vec2(9., 16.),
            Align2::LEFT_TOP,
            format!("{hp:03.0}"),
            FontId::monospace(25.),
            PAPER,
        );
        if let Some(own) = self.own {
            painter.text(
                health.right_top() + egui::vec2(-10., 27.),
                Align2::RIGHT_TOP,
                team(own as u8 % 2),
                FontId::proportional(12.),
                if own % 2 == 0 { ICE } else { AMBER },
            );
        }
        meter(
            &painter,
            egui::Rect::from_min_size(
                health.left_bottom() + egui::vec2(10., -12.),
                egui::vec2(108., 4.),
            ),
            hp / 100.0,
            hp_color,
            border,
        );
        painter.text(
            ammo.right_top() + egui::vec2(-10., 6.),
            Align2::RIGHT_TOP,
            "AMMO",
            FontId::monospace(10.),
            MUTED,
        );
        painter.text(
            ammo.right_top() + egui::vec2(-36., 16.),
            Align2::RIGHT_TOP,
            format!("{:02}", arena.ammo),
            FontId::monospace(25.),
            PAPER,
        );
        painter.text(
            ammo.right_top() + egui::vec2(-9., 26.),
            Align2::RIGHT_TOP,
            "/12",
            FontId::monospace(12.),
            MUTED,
        );
        for shot in 0..12 {
            let start = ammo.left_bottom() + egui::vec2(11.0 + shot as f32 * 9.0, -12.0);
            let cell = egui::Rect::from_min_size(start, egui::vec2(6.0, 4.0));
            painter.rect_filled(cell, 0, if shot < arena.ammo { ICE } else { border });
        }
        if rect.width() > 590.0 {
            painter.text(
                rect.center_bottom() - egui::vec2(0.0, 21.0),
                Align2::CENTER_BOTTOM,
                format!(
                    "{}  Cane     {}  Ping     F1  Controls     F10  Settings",
                    self.settings.label(Control::Cane),
                    self.settings.label(Control::Ping)
                ),
                FontId::monospace(12.),
                PAPER,
            );
        }
        if self.audio.failed() {
            painter.text(
                rect.center_bottom() - egui::vec2(0.0, 76.0),
                Align2::CENTER_BOTTOM,
                "Audio output unavailable",
                FontId::proportional(13.),
                AMBER,
            );
        }
    }

    pub(crate) fn overlay(
        &self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        snapshot: Option<&GameSnapshot>,
    ) {
        let Some((state, arena)) = snapshot.and_then(|s| s.arena.as_ref().map(|a| (s, a))) else {
            return;
        };
        let result = arena
            .state
            .winner
            .zip(self.own)
            .map(|(winner, own)| winner as usize == own % 2);
        if result.is_none() && arena.respawn == 0 && !self.show_help {
            return;
        }
        let size: [f32; 2] = if self.show_help && result.is_none() && arena.respawn == 0 {
            [420., 241.]
        } else {
            [380., 150.]
        };
        let card = egui::Rect::from_center_size(
            rect.center(),
            egui::vec2(size[0].min((rect.width() - 8.).max(0.)), size[1]),
        );
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0, INK.gamma_multiply(0.42));
        painter.add(cut_plate(card, INK, ICE.gamma_multiply(0.65)));

        let text = |y, label: &str, scale, color| {
            painter.text(
                egui::pos2(card.center().x, card.top() + y),
                Align2::CENTER_TOP,
                label,
                FontId::proportional(scale),
                color,
            );
        };
        if let Some(won) = result {
            let [blue, amber] = arena.state.score.map(|score| score / 60);
            let seconds = self.result_tick.map_or(12, |tick| {
                720_u64
                    .saturating_sub(state.tick.saturating_sub(tick))
                    .div_ceil(60)
            });
            text(
                16.,
                if won { "Victory" } else { "Defeat" },
                35.,
                if won { ICE } else { AMBER },
            );
            text(
                68.,
                &format!("BLUE {blue:02}  /  {amber:02} AMBER"),
                18.,
                PAPER,
            );
            text(
                105.,
                &format!("Next round in {seconds}s    ·    F6 Menu"),
                14.,
                MUTED,
            );
        } else if arena.respawn > 0 {
            text(25., "Down", 31., AMBER);
            text(
                82.,
                &format!("Respawn in {}s", arena.respawn.div_ceil(60)),
                18.,
                PAPER,
            );
        } else {
            text(15., "Controls  /  F1 to close", 21., ICE);
            for (i, (key, action)) in self.settings.shortcuts().iter().enumerate() {
                text(
                    54. + i as f32 * 22.,
                    &format!("{key}   {action}"),
                    13.,
                    PAPER,
                );
            }
        }
    }
}

pub(crate) fn cut_plate(rect: egui::Rect, fill: Color32, edge: Color32) -> egui::Shape {
    let cut = (rect.width().min(rect.height()) * 0.25).clamp(0.0, 12.0);
    egui::Shape::convex_polygon(
        vec![
            rect.left_top() + egui::vec2(cut, 0.0),
            rect.right_top(),
            rect.right_bottom() - egui::vec2(0.0, cut),
            rect.right_bottom() - egui::vec2(cut, 0.0),
            rect.left_bottom(),
            rect.left_top() + egui::vec2(0.0, cut),
        ],
        fill,
        egui::Stroke::new(1.0, edge),
    )
}

fn meter(painter: &egui::Painter, rail: egui::Rect, value: f32, color: Color32, empty: Color32) {
    painter.rect_filled(rail, 0, empty);
    if value > 0.0 {
        let filled = egui::Rect::from_min_size(
            rail.min,
            egui::vec2(rail.width() * value.clamp(0.0, 1.0), rail.height()),
        );
        painter.rect_filled(filled, 0, color);
    }
}

fn zone_status(arena: &ArenaSnapshot) -> String {
    if arena.state.contested {
        "Contested. Scoring paused".into()
    } else if let Some(claim) = arena.state.claim {
        format!("{} capturing", team(claim))
    } else if let Some(owner) = arena.state.owner {
        format!("{} holds the zone", team(owner))
    } else {
        "Zone neutral".into()
    }
}

fn team(team: u8) -> &'static str {
    if team == 0 { "Blue" } else { "Amber" }
}

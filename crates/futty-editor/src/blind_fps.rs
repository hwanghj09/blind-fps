use std::{collections::HashSet, f32::consts::TAU, time::Instant};

use eframe::egui::{self, Align2, Color32, FontId, Key};
use futty_audio::Audio;
use futty_mcp::{
    ArenaSnapshot, CAPTURE_TICKS, CueKind, GameSnapshot, PULSE_REACH, PULSE_TICKS, ZONE_RADIUS,
    arena_marker,
};
use futty_render::EchoLight;
use futty_runtime::{CharacterAim, GameInput, InputAction, Scene};
use glam::{Quat, Vec3, Vec3Swizzles};
use uuid::Uuid;

pub(crate) const INK: Color32 = Color32::from_rgb(9, 16, 24);
pub(crate) const PAPER: Color32 = Color32::from_rgb(223, 238, 243);
pub(crate) const MUTED: Color32 = Color32::from_rgb(143, 166, 180);
pub(crate) const ICE: Color32 = Color32::from_rgb(117, 226, 232);
const AMBER: Color32 = Color32::from_rgb(249, 179, 120);
pub(crate) const CONTROLS: [(&str, &str); 6] = [
    ("WASD / Mouse", "Move / aim"),
    ("Q", "Tap cane"),
    ("Click / Space · R", "Fire · reload"),
    ("G / H", "Ping objective / replay last echo"),
    ("F3 / F5", "Toggle faint silhouettes / ripples"),
    ("Esc / F6", "Release mouse / return to menu"),
];

pub(crate) struct BlindView {
    dim: bool,
    ripples: bool,
    zone: Vec3,
    landmark: Vec3,
    landmark_clip: u8,
    own: Option<usize>,
    audio: Audio,
    sound_error: bool,
    last_frame: Option<(u64, Instant)>,
    heard: HashSet<(u64, CueKind, [i16; 2], u8)>,
    contact: Option<(CueKind, Vec3)>,
    last_zone: (Option<u8>, Option<u8>, bool, bool),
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
        let mut result = Self {
            dim: false,
            ripples: true,
            zone,
            landmark,
            landmark_clip: if scene.name.contains("Warehouse") {
                16
            } else {
                15
            },
            audio: Audio::default(),
            sound_error: false,
            own: None,
            last_frame: None,
            heard: HashSet::new(),
            contact: None,
            last_zone: (None, None, false, false),
            last_round: 0,
            down: false,
            result_tick: None,
            show_help: false,
            next_beacon: 0,
            next_landmark: 0,
        };
        for (id, (hz, duration, grit)) in [
            (1490., 0.17, 0.34),
            (720., 0.16, 0.10),
            (460., 0.24, 0.03),
            (890., 0.19, 0.0),
            (115., 0.22, 0.79),
            (1170., 0.09, 0.01),
            (220., 0.18, 0.14),
            (510., 0.13, 0.54),
            (182., 0.11, 0.49),
            (1570., 0.15, 0.25),
            (936., 0.14, 0.10),
            (205., 0.10, 0.07),
            (658., 0.36, 0.0),
            (523., 0.24, 0.0),
            (190., 0.32, 0.0),
            (138., 0.52, 0.05),
            (181., 0.54, 0.22),
            (760., 0.52, 0.0),
            (232., 0.54, 0.09),
        ]
        .into_iter()
        .enumerate()
        {
            if result
                .audio
                .load(
                    Uuid::from_u128(id as u128 + 1),
                    "wav",
                    &tone(hz, duration, grit),
                )
                .is_err()
            {
                result.sound_error = true;
            }
        }
        Some(result)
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
    ) -> GameInput {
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
                if input.key_pressed(Key::C) {
                    *a = CharacterAim::from_degrees([a.degrees()[0], 0.0]).unwrap_or(*a);
                }
            }
            keys.actions[InputAction::Interact as usize].held = input.key_down(Key::Q);
            keys.actions[InputAction::Interact as usize].pressed = input.key_pressed(Key::Q);
            keys.actions[InputAction::Fire as usize].held |= input.key_down(Key::Space);
            keys.actions[InputAction::Fire as usize].pressed |= input.key_pressed(Key::Space);
            keys.actions[InputAction::Reload as usize].held = input.key_down(Key::R);
            keys.actions[InputAction::Jump as usize].held = false;
        });
        keys.forward = ctx.input(|input| input.key_down(Key::W));
        keys.left = ctx.input(|input| input.key_down(Key::A));
        keys.backward = ctx.input(|input| input.key_down(Key::S));
        keys.right = ctx.input(|input| input.key_down(Key::D));
        for (action, held) in [
            (InputAction::MoveForward, keys.forward),
            (InputAction::MoveLeft, keys.left),
            (InputAction::MoveBackward, keys.backward),
            (InputAction::MoveRight, keys.right),
        ] {
            keys.actions[action as usize].held = held;
        }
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
    ) -> bool {
        let _ = self.audio.update();
        let [help, silhouettes, ripples, beacon, echo] = ctx.input(|input| {
            [Key::F1, Key::F3, Key::F5, Key::G, Key::H].map(|key| input.key_pressed(key))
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
        let zone = (
            arena.state.owner,
            arena.state.claim,
            arena.state.contested,
            inside,
        );
        if ready
            && !self.down
            && self.result_tick.is_none()
            && zone != self.last_zone
            && (zone.0 != self.last_zone.0 || zone.2 != self.last_zone.2)
        {
            self.spatial(if zone.2 { 14 } else { 13 }, self.zone, at, rotation, 0.36);
        }
        self.last_zone = zone;
        if ready && arena.respawn > 0 && !self.down {
            self.play(6, 0.35, 0.0, 0.65);
        }
        let reset = (self.down && arena.respawn == 0) || self.last_round != arena.round;
        if reset {
            self.contact = None;
        }
        self.down = arena.respawn > 0;
        self.last_round = arena.round;
        if let Some(winner) = arena.state.winner {
            if self.result_tick.is_none() {
                self.result_tick = Some(state.tick);
                self.play(
                    if winner as usize == index % 2 { 17 } else { 18 },
                    0.43,
                    0.0,
                    1.0,
                );
            }
        } else {
            self.result_tick = None;
        }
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
                }
                if cue.1 == CueKind::Enemy || (cue.1 == CueKind::Echo && self.contact.is_none()) {
                    self.contact = Some((cue.1, cue.position()));
                }
                let id = cue_id(cue.1);
                let volume = match cue.1 {
                    CueKind::Shot => 0.52,
                    CueKind::Step | CueKind::Rubber | CueKind::Metal if local => 0.13,
                    CueKind::Step | CueKind::Rubber | CueKind::Metal => 0.41,
                    _ => 0.48,
                };
                if local {
                    self.play(id, volume, 0.0, 1.0);
                } else {
                    self.spatial(id, cue.position(), at, rotation, volume);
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
                self.spatial(
                    if arena.state.contested { 14 } else { 13 },
                    self.zone,
                    at,
                    rotation,
                    if inside { 0.26 } else { 0.21 },
                );
            }
            if state.tick >= self.next_landmark {
                self.next_landmark = state.tick + 141;
                self.spatial(self.landmark_clip, self.landmark, at, rotation, 0.21);
            }
        }
        if beacon && ready && !self.down {
            self.spatial(13, self.zone, at, rotation, 0.62);
        }
        if echo
            && ready
            && !self.down
            && let Some((kind, point)) = self.contact
        {
            self.spatial(cue_id(kind), point, at, rotation, 0.56);
        }
        reset
    }

    fn play(&mut self, id: u8, gain: f32, pan: f32, rate: f64) {
        if !self.sound_error {
            self.sound_error = self
                .audio
                .play_panned(
                    Uuid::nil(),
                    Uuid::from_u128(id as u128 + 1),
                    gain,
                    false,
                    pan,
                    rate,
                )
                .is_err();
        }
    }

    fn spatial(&mut self, id: u8, target: Vec3, at: Vec3, rotation: Quat, gain: f32) {
        let delta = (target - at).with_y(0.0);
        let forward = (rotation * Vec3::NEG_Z).with_y(0.0).normalize_or_zero();
        let right = (rotation * Vec3::X).with_y(0.0).normalize_or_zero();
        let distance = delta.length();
        let relative = delta.normalize_or_zero();
        let pan = right.dot(relative).clamp(-1.0, 1.0);
        let rate = if forward.dot(relative) < 0.0 {
            0.83
        } else {
            1.0
        };
        self.play(id, gain / (1.0 + distance * 0.15), pan, rate);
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
        painter.text(
            point + egui::vec2(0.0, 27.0),
            Align2::CENTER_TOP,
            zone_status(arena),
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
                "Q  Cane     G  Ping     F1  Controls",
                FontId::monospace(12.),
                PAPER,
            );
        }
        if self.sound_error {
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
            [396., 213.]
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
            for (i, (key, action)) in CONTROLS.iter().enumerate() {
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

fn cue_id(kind: CueKind) -> u8 {
    match kind {
        CueKind::Cane => 0,
        CueKind::Echo => 1,
        CueKind::Enemy => 2,
        CueKind::Ally => 3,
        CueKind::Shot => 4,
        CueKind::Hit => 5,
        CueKind::Hurt => 6,
        CueKind::Step => 7,
        CueKind::Rubber => 8,
        CueKind::Metal => 9,
        CueKind::Reload => 10,
        CueKind::Dry => 11,
        CueKind::Respawn => 12,
    }
}

fn tone(hz: f32, seconds: f32, grit: f32) -> Vec<u8> {
    const RATE: u32 = 22_050;
    let samples = (seconds * RATE as f32) as u32;
    let bytes = samples * 2;
    let mut out = Vec::with_capacity((bytes + 44) as usize);
    out.extend(b"RIFF");
    out.extend((bytes + 36).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(RATE.to_le_bytes());
    out.extend((RATE * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(bytes.to_le_bytes());
    let mut noise = 9177u32;
    for index in 0..samples {
        let t = index as f32 / RATE as f32;
        let envelope = (t / 0.008).min(1.0) * (1.0 - t / seconds).powi(2);
        noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let grain = (noise >> 16) as f32 / 32_768.0 - 1.0;
        let phase = TAU * hz * t * (1.0 - 0.14 * t / seconds);
        let sample =
            (phase.sin() * (1.0 - grit) + (phase * 1.48).sin() * 0.16 + grain * grit) * envelope;
        out.extend(((sample * 23_000.0) as i16).to_le_bytes());
    }
    out
}

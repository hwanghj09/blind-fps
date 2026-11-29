use futty_core::Transform;
use futty_runtime::{GameInput, HealthState, InputAction, Object, Runtime, Scene};
use glam::{Quat, Vec3, Vec3Swizzles};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, f32::consts::FRAC_PI_2};
use uuid::Uuid;

pub const ZONE_RADIUS: f32 = 4.2;
pub const CAPTURE_TICKS: u16 = 480;
pub const WIN_TICKS: u16 = 3600;
pub const PULSE_TICKS: u64 = 48;
pub const PULSE_REACH: f32 = 8.5;
const MAGAZINE: u8 = 12;

pub fn arena_marker(scene: &Scene) -> Option<&Object> {
    scene
        .entities
        .iter()
        .find(|o| o.tags.iter().any(|tag| tag == "blind_fps_zone"))
}

pub fn training_arena(scene: &Scene) -> bool {
    arena_marker(scene).is_some_and(is_training_marker)
}

fn is_training_marker(marker: &Object) -> bool {
    marker.tags.iter().any(|tag| tag == "blind_fps_training")
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct ArenaState {
    pub score: [u16; 2],
    pub owner: Option<u8>,
    pub claim: Option<u8>,
    pub progress: u16,
    pub contested: bool,
    pub winner: Option<u8>,
}

impl ArenaState {
    fn advance(&mut self, inside: [bool; 2]) {
        self.contested = inside == [true, true];
        if self.contested {
            return;
        }
        let team = inside.iter().position(|present| *present).map(|i| i as u8);
        if let Some(team) = team.filter(|team| Some(*team) != self.owner) {
            if self.claim != Some(team) {
                self.progress = 0;
                self.claim = Some(team);
            }
            self.progress += 1;
            if self.progress == CAPTURE_TICKS {
                self.owner = Some(team);
                self.claim = None;
                self.progress = 0;
            }
        } else {
            self.progress = 0;
            self.claim = None;
        }
        if let Some(team) = self.owner
            && !inside[1 - team as usize]
        {
            self.score[team as usize] += 1;
            if self.score[team as usize] == WIN_TICKS {
                self.winner = Some(team);
            }
        }
    }
}

fn planar(a: Vec3, b: Vec3) -> f32 {
    (a - b).xz().length()
}
fn encode(at: Vec3) -> [i16; 2] {
    [(at.x * 20.0).round() as i16, (at.z * 20.0).round() as i16]
}
fn decode([x, z]: [i16; 2]) -> Vec3 {
    Vec3::new(f32::from(x) / 20.0, 0.0, f32::from(z) / 20.0)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ArenaPulse(pub u64, pub [i16; 2]);
impl ArenaPulse {
    pub fn position(self) -> Vec3 {
        decode(self.1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CueKind {
    Cane,
    Echo,
    Enemy,
    Ally,
    Shot,
    Hit,
    Hurt,
    Step,
    Rubber,
    Metal,
    Reload,
    Dry,
    Respawn,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ArenaCue(pub u64, pub CueKind, pub [i16; 2], pub u8);
impl ArenaCue {
    pub fn position(self) -> Vec3 {
        decode(self.2)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ArenaSnapshot {
    pub state: ArenaState,
    pub pulse: Option<ArenaPulse>,
    pub visible: u8,
    pub ammo: u8,
    pub respawn: u16,
    pub ready: bool,
    pub round: u64,
    pub cues: Vec<ArenaCue>,
}

fn echo_delay(distance: f32) -> u64 {
    4 + (distance.clamp(0.0, PULSE_REACH) * 28.0 / PULSE_REACH).round() as u64
}

struct Fighter {
    id: Uuid,
    spawn: Transform,
    fired_at: u64,
    cane_at: u64,
    reload_at: u64,
    respawn_at: u64,
    ammo: u8,
    step_distance: f32,
    last_position: Vec3,
    pulse: Option<ArenaPulse>,
    seen: u8,
    shown_until: [u64; 4],
    echoes: Vec<(u64, Vec3)>,
    cues: VecDeque<ArenaCue>,
}

impl Fighter {
    fn new(id: Uuid, spawn: Transform) -> Self {
        Self {
            id,
            spawn,
            fired_at: 0,
            cane_at: 0,
            reload_at: 0,
            respawn_at: 0,
            ammo: MAGAZINE,
            last_position: spawn.translation,
            step_distance: 0.0,
            pulse: None,
            seen: 0,
            shown_until: [0; 4],
            echoes: Vec::new(),
            cues: VecDeque::new(),
        }
    }

    fn cue(&mut self, tick: u64, kind: CueKind, at: Vec3, source: usize) {
        if self.cues.len() == 6 {
            self.cues.pop_front();
        }
        self.cues
            .push_back(ArenaCue(tick, kind, encode(at), source as u8));
    }
}

pub(super) struct Arena {
    fighters: Vec<Fighter>,
    zone: Vec3,
    floors: Vec<(Transform, CueKind)>,
    state: ArenaState,
    ready: bool,
    round: u64,
    reset_at: u64,
    pub(super) training: bool,
}

impl Arena {
    pub(super) fn new(scene: &Scene, slots: &[usize], marker: &Object) -> Self {
        let fighters = slots
            .iter()
            .map(|&slot| {
                let player = &scene.entities[slot];
                Fighter::new(player.uuid, player.transform)
            })
            .collect();
        let floors = scene
            .entities
            .iter()
            .filter_map(|entity| {
                let kind = entity.tags.iter().find_map(|tag| match tag.as_str() {
                    "blind_fps_rubber" => Some(CueKind::Rubber),
                    "blind_fps_metal" => Some(CueKind::Metal),
                    _ => None,
                })?;
                Some((entity.transform, kind))
            })
            .collect();
        Self {
            fighters,
            zone: marker.transform.translation,
            floors,
            state: ArenaState::default(),
            ready: false,
            round: 1,
            reset_at: 0,
            training: is_training_marker(marker),
        }
    }

    pub(super) fn can_move(&self, slot: usize, connected: &[bool; 4]) -> bool {
        self.has_players(connected)
            && self.state.winner.is_none()
            && self.fighters[slot].respawn_at == 0
    }

    fn has_players(&self, connected: &[bool; 4]) -> bool {
        let seats = if self.training {
            1
        } else {
            self.fighters.len()
        };
        connected[..seats].iter().all(|value| *value)
    }

    pub(super) fn visible(&self, viewer: usize, target: usize, tick: u64) -> bool {
        self.fighters[viewer].shown_until[target] > tick && self.fighters[target].respawn_at == 0
    }

    pub(super) fn reset(&mut self, runtime: &mut Runtime) {
        self.state = ArenaState::default();
        self.ready = false;
        self.round += 1;
        for player in &mut self.fighters {
            runtime.respawn_character(player.id, player.spawn);
            *player = Fighter::new(player.id, player.spawn);
        }
    }

    pub(super) fn snapshot(&self, slot: usize, tick: u64) -> ArenaSnapshot {
        let fighter = &self.fighters[slot];
        ArenaSnapshot {
            state: self.state,
            pulse: fighter
                .pulse
                .filter(|pulse| tick.saturating_sub(pulse.0) <= PULSE_TICKS),
            visible: (0..self.fighters.len())
                .filter(|target| self.visible(slot, *target, tick))
                .fold(0, |bits, target| bits | 1 << target),
            ammo: fighter.ammo,
            respawn: fighter.respawn_at.saturating_sub(tick) as u16,
            ready: self.ready,
            round: self.round,
            cues: fighter
                .cues
                .iter()
                .copied()
                .filter(|cue| tick.saturating_sub(cue.0) < 18)
                .collect(),
        }
    }

    pub(super) fn advance(
        &mut self,
        tick: u64,
        runtime: &mut Runtime,
        inputs: &[GameInput; 4],
        connected: [bool; 4],
    ) {
        self.ready = self.has_players(&connected);
        if self.state.winner.is_some() {
            if tick >= self.reset_at {
                let ready = self.ready;
                self.reset(runtime);
                self.ready = ready;
            }
            return;
        }
        if !self.ready {
            return;
        }
        for (slot, input) in inputs[..self.fighters.len()].iter().enumerate() {
            let p = &mut self.fighters[slot];
            if p.respawn_at != 0 {
                if tick >= p.respawn_at {
                    runtime.respawn_character(p.id, p.spawn);
                    *p = Fighter::new(p.id, p.spawn);
                    if !self.training || slot == 0 {
                        p.cue(tick, CueKind::Respawn, p.spawn.translation, slot);
                    }
                }
                continue;
            }
            if self.training && slot != 0 {
                continue;
            }
            while p.echoes.first().is_some_and(|echo| echo.0 <= tick) {
                let (_, position) = p.echoes.remove(0);
                p.cue(tick, CueKind::Echo, position, slot);
            }
            let Some(pose) = runtime.object_pose(p.id) else {
                continue;
            };
            let at = pose.translation;
            if p.reload_at != 0 && p.reload_at <= tick {
                p.ammo = MAGAZINE;
                p.reload_at = 0;
                p.cue(tick, CueKind::Reload, at, slot);
            }
            if input.action(InputAction::Reload).pressed && p.ammo < MAGAZINE && p.reload_at == 0 {
                p.reload_at = tick + 75;
            }
            p.step_distance += planar(p.last_position, at);
            p.last_position = at;
            if p.step_distance >= 0.83 {
                p.step_distance = 0.0;
                let kind = self
                    .floors
                    .iter()
                    .find(|(floor, _)| {
                        let offset = (floor.translation - at).abs();
                        offset.x <= floor.scale.x / 2.0 && offset.z <= floor.scale.z / 2.0
                    })
                    .map_or(CueKind::Step, |(_, kind)| *kind);
                self.broadcast(runtime, tick, kind, at, slot, 13.0);
            }
            if input.action(InputAction::Interact).pressed && self.fighters[slot].cane_at <= tick {
                self.tap(runtime, tick, slot, pose);
            }
            self.reveal(runtime, tick, slot);
            let p = &mut self.fighters[slot];
            if input.action(InputAction::Fire).held && p.fired_at <= tick && p.reload_at == 0 {
                p.fired_at = tick + 17;
                if p.ammo == 0 {
                    p.cue(tick, CueKind::Dry, at, slot);
                } else {
                    p.ammo -= 1;
                    self.fire(runtime, tick, slot, at);
                }
            }
        }
        let mut inside = [false; 2];
        let participants = if self.training {
            1
        } else {
            self.fighters.len()
        };
        for (slot, p) in self.fighters[..participants].iter().enumerate() {
            if p.respawn_at == 0 && planar(p.last_position, self.zone) <= ZONE_RADIUS {
                inside[slot % 2] = true;
            }
        }
        self.state.advance(inside);
        if self.training {
            self.state.score = [0; 2];
        }
        if self.state.winner.is_some() {
            self.reset_at = tick + 720;
        }
    }

    fn broadcast(
        &mut self,
        runtime: &Runtime,
        tick: u64,
        kind: CueKind,
        at: Vec3,
        source: usize,
        reach: f32,
    ) {
        for (slot, p) in self.fighters.iter_mut().enumerate() {
            if p.respawn_at != 0 {
                continue;
            }
            let Some(viewer) = runtime.object_pose(p.id).map(|pose| pose.translation) else {
                continue;
            };
            let delta = at - viewer;
            let distance = delta.length();
            if distance <= reach
                && (slot == source
                    || distance <= reach * 0.55
                    || runtime
                        .raycast(viewer, delta.normalize_or_zero(), distance, u32::MAX)
                        .is_none())
            {
                p.cue(tick, kind, at, source);
            }
        }
    }

    fn tap(&mut self, runtime: &Runtime, tick: u64, slot: usize, pose: Transform) {
        let forward = (pose.rotation * Vec3::NEG_Z)
            .with_y(0.0)
            .normalize_or_zero();
        let low = pose.translation.with_y(0.35);
        let cane = runtime
            .raycast(low, forward, 0.82, u32::MAX)
            .map_or(low + forward * 0.82, |hit| hit.position - forward * 0.045);
        let Some(floor) = runtime.raycast(cane, Vec3::NEG_Y, 0.6, u32::MAX) else {
            return;
        };
        let p = &mut self.fighters[slot];
        p.cane_at = tick + 87;
        p.pulse = Some(ArenaPulse(tick, encode(floor.position)));
        p.seen = 0;
        self.broadcast(
            runtime,
            tick,
            CueKind::Cane,
            floor.position + Vec3::Y * 0.15,
            slot,
            18.0,
        );
        let mut echoes: Vec<_> = [0.0, -FRAC_PI_2, FRAC_PI_2, std::f32::consts::PI]
            .into_iter()
            .filter_map(|yaw| {
                runtime.raycast(
                    cane,
                    Quat::from_rotation_y(yaw) * forward,
                    PULSE_REACH,
                    u32::MAX,
                )
            })
            .collect();
        echoes.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        let returns = &mut self.fighters[slot].echoes;
        returns.clear();
        for hit in echoes {
            if !returns
                .iter()
                .any(|(_, position)| position.distance_squared(hit.position) < 0.45)
                && returns.len() < 3
            {
                returns.push((tick + echo_delay(hit.distance), hit.position));
            }
        }
    }

    fn reveal(&mut self, runtime: &Runtime, tick: u64, viewer: usize) {
        let Some(pulse) = self.fighters[viewer].pulse else {
            return;
        };
        if tick - pulse.0 > PULSE_TICKS {
            return;
        }
        let range = PULSE_REACH * (tick - pulse.0) as f32 / PULSE_TICKS as f32;
        for target in 0..self.fighters.len() {
            if target == viewer
                || self.fighters[viewer].seen & (1 << target) != 0
                || self.fighters[target].respawn_at != 0
            {
                continue;
            }
            let Some(target_at) = runtime
                .object_pose(self.fighters[target].id)
                .map(|pose| pose.translation)
            else {
                continue;
            };
            let from = pulse.position().with_y(1.2);
            let delta = target_at.with_y(1.2) - from;
            let length = delta.length();
            if length > range
                || (length > 0.01
                    && runtime
                        .raycast(from, delta / length, length, u32::MAX)
                        .is_some())
            {
                continue;
            }
            let p = &mut self.fighters[viewer];
            p.seen |= 1 << target;
            p.shown_until[target] = tick + 28;
            let kind = if target % 2 == viewer % 2 {
                CueKind::Ally
            } else {
                CueKind::Enemy
            };
            p.cue(tick, kind, target_at, target);
        }
    }

    fn fire(&mut self, runtime: &mut Runtime, tick: u64, shooter: usize, at: Vec3) {
        self.broadcast(runtime, tick, CueKind::Shot, at, shooter, 29.0);
        let id = self.fighters[shooter].id;
        let hit = (0..self.fighters.len())
            .filter(|target| target % 2 != shooter % 2 && self.fighters[*target].respawn_at == 0)
            .filter_map(|target| {
                let enemy = self.fighters[target].id;
                runtime.character_shot_hits(id, enemy, 42.0).then(|| {
                    (
                        target,
                        runtime
                            .object_pose(enemy)
                            .map_or(f32::MAX, |p| p.translation.distance_squared(at)),
                    )
                })
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((target, _)) = hit {
            let enemy = self.fighters[target].id;
            runtime.damage(enemy, id, 34.0);
            self.fighters[shooter].cue(tick, CueKind::Hit, at, shooter);
            let p = &mut self.fighters[target];
            p.cue(tick, CueKind::Hurt, at, shooter);
            if !runtime.health_state(enemy).is_some_and(HealthState::alive) {
                p.respawn_at = tick + if self.training { 120 } else { 300 };
                p.pulse = None;
                p.echoes.clear();
                p.shown_until = [0; 4];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capture_contest_score_and_retake() {
        let mut zone = ArenaState::default();
        for _ in 0..CAPTURE_TICKS - 1 {
            zone.advance([true, false]);
        }
        zone.advance([true, true]);
        assert_eq!(zone.progress, CAPTURE_TICKS - 1);
        assert_eq!(zone.score, [0, 0]);
        zone.advance([true, false]);
        assert_eq!(zone.owner, Some(0));
        zone.advance([true, true]);
        assert_eq!(zone.score, [1, 0]);
        for _ in 0..CAPTURE_TICKS {
            zone.advance([false, true]);
        }
        assert_eq!(zone.owner, Some(1));
        assert_eq!(zone.score, [1, 1]);
        for _ in 1..WIN_TICKS {
            zone.advance([false, false]);
        }
        assert_eq!(zone.winner, Some(1));
    }
}

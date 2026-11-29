use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use futty_runtime::{CharacterController, FIXED_STEP_SECONDS, TopDownCollision};
use glam::Vec3;

const HORIZON: Duration = Duration::from_millis(100);
const HISTORY_LIMIT: usize = 32;
const SNAP_DISTANCE: f32 = 0.75;

struct InputSample {
    at: Instant,
    direction: Vec3,
    sequence: Option<u32>,
}

struct Authority {
    tick: u64,
    position: Vec3,
    simulated_until: Instant,
}

pub(crate) struct MovementPrediction {
    collision: TopDownCollision,
    history: VecDeque<InputSample>,
    authority: Option<Authority>,
    correction: Vec3,
    last_presentation: Option<Instant>,
}

impl MovementPrediction {
    pub fn new(collision: TopDownCollision) -> Self {
        Self {
            collision,
            history: VecDeque::new(),
            authority: None,
            correction: Vec3::ZERO,
            last_presentation: None,
        }
    }

    pub fn record(&mut self, now: Instant, direction: Vec3, sequence: Option<u32>) {
        if sequence.is_none()
            && self
                .history
                .back()
                .is_some_and(|last| last.direction == direction)
        {
            return;
        }
        if self.history.len() == HISTORY_LIMIT {
            self.history.pop_front();
        }
        self.history.push_back(InputSample {
            at: now,
            direction,
            sequence,
        });
    }

    pub fn reset(&mut self) {
        self.authority = None;
        self.correction = Vec3::ZERO;
        self.last_presentation = None;
    }

    pub fn reconcile(
        &mut self,
        now: Instant,
        controller: CharacterController,
        tick: u64,
        position: Vec3,
        applied: Option<(u32, u64)>,
    ) {
        if self
            .authority
            .as_ref()
            .is_some_and(|state| tick <= state.tick)
        {
            return;
        }
        let before = self.project(now, controller);
        let simulated_until = applied
            .and_then(|(sequence, since_tick)| {
                let frames = tick.checked_sub(since_tick)?.saturating_add(1);
                let input = self
                    .history
                    .iter()
                    .find(|input| input.sequence == Some(sequence))?;
                Some(input.at + Duration::from_secs_f32(frames.min(15) as f32 * FIXED_STEP_SECONDS))
            })
            .unwrap_or(now)
            .min(now);
        self.authority = Some(Authority {
            tick,
            position,
            simulated_until,
        });
        if let Some(before) = before
            && let Some(after) = self.project(now, controller)
        {
            let adjustment = before - after;
            self.correction = if adjustment.length_squared() <= SNAP_DISTANCE.powi(2) {
                (self.correction + adjustment).clamp_length_max(SNAP_DISTANCE)
            } else {
                Vec3::ZERO
            };
        }
    }

    pub fn present(&mut self, now: Instant, controller: CharacterController) -> Option<Vec3> {
        let position = self.project(now, controller)?;
        let elapsed = self.last_presentation.replace(now).map_or(0.0, |last| {
            now.saturating_duration_since(last).as_secs_f32()
        });
        self.correction *= (-22.0 * elapsed).exp();
        if self.correction.length_squared() < 0.001_f32.powi(2) {
            self.correction = Vec3::ZERO;
        }
        Some(
            self.collision
                .constrain(controller, position, self.correction, FIXED_STEP_SECONDS),
        )
    }

    fn project(&self, now: Instant, controller: CharacterController) -> Option<Vec3> {
        let state = self.authority.as_ref()?;
        let end = now.min(state.simulated_until + HORIZON);
        let mut cursor = state.simulated_until;
        let mut direction = Vec3::ZERO;
        let mut position = state.position;
        for sample in self.history.iter().take_while(|sample| sample.at <= end) {
            if sample.at > cursor {
                position = self.advance(
                    controller,
                    position,
                    direction,
                    sample.at.duration_since(cursor),
                );
                cursor = sample.at;
            }
            direction = sample.direction;
        }
        Some(self.advance(
            controller,
            position,
            direction,
            end.saturating_duration_since(cursor),
        ))
    }

    fn advance(
        &self,
        controller: CharacterController,
        mut position: Vec3,
        direction: Vec3,
        duration: Duration,
    ) -> Vec3 {
        let mut seconds = duration.as_secs_f32();
        while direction != Vec3::ZERO && seconds > 0.0 {
            let step = seconds.min(FIXED_STEP_SECONDS);
            position = self.collision.constrain(
                controller,
                position,
                direction * controller.speed * step,
                step,
            );
            seconds -= step;
        }
        position
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futty_runtime::{Body, CharacterMode, Motion, Object, Scene, SceneDimension};

    fn settings() -> CharacterController {
        CharacterController {
            mode: CharacterMode::TopDown2d,
            speed: 4.0,
            ..Default::default()
        }
    }

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn predicts_unsent_input_replays_only_after_the_ack_and_caps_packet_loss_drift() {
        let scene = Scene::new(SceneDimension::TwoD);
        let mut prediction = MovementPrediction::new(TopDownCollision::new(&scene).unwrap());
        let start = Instant::now();
        prediction.reconcile(start, settings(), 1, Vec3::ZERO, None);
        prediction.record(start, Vec3::X, None);
        let early = prediction.present(start + ms(20), settings()).unwrap();
        assert!((early.x - 0.08).abs() < 0.0001);
        prediction.record(start + ms(20), Vec3::X, Some(1));
        prediction.record(start + ms(70), Vec3::ZERO, None);
        prediction.reconcile(start + ms(70), settings(), 5, Vec3::X * 0.15, Some((1, 4)));
        let replayed = prediction.project(start + ms(70), settings()).unwrap();
        assert!((replayed.x - (0.15 + 4.0 / 60.0)).abs() < 0.0001);
        let corrected = prediction.present(start + ms(70), settings()).unwrap();
        assert!(corrected.x > replayed.x && corrected.x < 0.28);
        prediction.record(start + ms(80), Vec3::X, None);
        let a = prediction.project(start + ms(250), settings()).unwrap();
        let b = prediction.project(start + ms(400), settings()).unwrap();
        assert_eq!(a, b);
        assert!(b.x - 0.15 <= 0.4);
    }

    #[test]
    fn checks_local_wall_collision_and_snaps_large_authoritative_corrections() {
        let mut scene = Scene::new(SceneDimension::TwoD);
        let mut wall = Object::cube("Wall".into(), Vec3::X * 0.75);
        wall.body = Some(Body {
            motion: Motion::Fixed,
            size: glam::vec3(0.2, 2.0, 1.0),
            ..Default::default()
        });
        scene.entities.push(wall);
        let mut prediction = MovementPrediction::new(TopDownCollision::new(&scene).unwrap());
        let start = Instant::now();
        let controller = CharacterController {
            speed: 15.0,
            ..settings()
        };
        prediction.reconcile(start, controller, 1, Vec3::ZERO, None);
        prediction.record(start, Vec3::X, None);
        assert!(prediction.present(start + ms(100), controller).unwrap().x < 0.65);
        prediction.reconcile(start + ms(110), controller, 10, Vec3::Y * 3.0, None);
        assert_eq!(
            prediction.present(start + ms(110), controller).unwrap(),
            Vec3::Y * 3.0
        );
        scene.entities[1].body.as_mut().unwrap().motion = Motion::Kinematic;
        assert!(TopDownCollision::new(&scene).is_none());
    }
}

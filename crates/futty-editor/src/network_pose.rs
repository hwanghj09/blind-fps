use std::{collections::VecDeque, time::Instant};

use futty_assets::AnimationSample;
use futty_core::Transform;
use futty_runtime::FIXED_STEP_SECONDS;

const DELAY_TICKS: f64 = 4.0;
const MAX_GAP_TICKS: u64 = 12;
const HISTORY_LIMIT: usize = 12;
const MAX_BLEND_DISTANCE: f32 = 3.0;

#[derive(Clone, Copy, Default)]
pub(crate) struct BufferedPose {
    pub active: bool,
    pub transform: Option<Transform>,
    pub animation: Option<AnimationSample>,
}

struct Frame<const N: usize> {
    tick: u64,
    poses: [BufferedPose; N],
}

#[derive(Default)]
pub(crate) struct PoseBuffer<const N: usize> {
    frames: VecDeque<Frame<N>>,
    received: Option<Instant>,
    cursor: f64,
}

impl<const N: usize> PoseBuffer<N> {
    pub fn has_frames(&self) -> bool {
        self.received.is_some()
    }

    pub fn push(&mut self, tick: u64, poses: [BufferedPose; N], now: Instant) {
        if let Some(latest) = self.frames.back() {
            if tick <= latest.tick {
                return;
            }
            if tick - latest.tick > MAX_GAP_TICKS {
                self.frames.clear();
            }
        }
        if self.frames.len() == HISTORY_LIMIT {
            self.frames.pop_front();
        }
        self.frames.push_back(Frame { tick, poses });
        self.received = Some(now);
    }

    pub fn sample(&mut self, now: Instant) -> [BufferedPose; N] {
        let Some(received) = self.received else {
            return [BufferedPose::default(); N];
        };
        let earliest = self.frames.front().unwrap();
        let latest = self.frames.back().unwrap();
        let elapsed_ticks =
            now.saturating_duration_since(received).as_secs_f64() / f64::from(FIXED_STEP_SECONDS);
        let desired = latest.tick as f64 + elapsed_ticks - DELAY_TICKS;
        // A late packet must never make the on-screen timeline run backward.
        self.cursor = desired
            .max(self.cursor)
            .clamp(earliest.tick as f64, latest.tick as f64);
        let Some(next) = self
            .frames
            .iter()
            .position(|frame| frame.tick as f64 > self.cursor)
        else {
            return latest.poses;
        };
        let before = &self.frames[next - 1];
        let after = &self.frames[next];
        let alpha = ((self.cursor - before.tick as f64) / (after.tick - before.tick) as f64) as f32;
        std::array::from_fn(|i| blend(before.poses[i], after.poses[i], alpha))
    }
}

fn blend(before: BufferedPose, after: BufferedPose, alpha: f32) -> BufferedPose {
    let mut pose = before;
    if let (Some(from), Some(to)) = (before.transform, after.transform)
        && before.active == after.active
        && from.translation.distance_squared(to.translation) <= MAX_BLEND_DISTANCE.powi(2)
    {
        pose.transform = Some(Transform {
            translation: from.translation.lerp(to.translation, alpha),
            rotation: from.rotation.slerp(to.rotation, alpha),
            ..from
        });
    }
    // Choose the new clip only at its snapshot boundary, including one-shot restarts.
    if let (Some(playback), Some(next)) = (&mut pose.animation, after.animation)
        && playback.clip == next.clip
        && playback.looping == next.looping
        && playback.seconds <= next.seconds
    {
        playback.seconds += (next.seconds - playback.seconds) * f64::from(alpha);
    }
    pose
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{Quat, Vec3};
    use std::time::Duration;

    fn pose(x: f32, angle: f32, active: bool) -> [BufferedPose; 2] {
        [
            BufferedPose {
                active,
                transform: Some(Transform {
                    translation: Vec3::X * x,
                    rotation: Quat::from_rotation_z(angle),
                    scale: Vec3::ONE,
                }),
                animation: None,
            },
            BufferedPose::default(),
        ]
    }

    fn ticks(count: f64) -> Duration {
        Duration::from_secs_f64(count * f64::from(FIXED_STEP_SECONDS))
    }

    #[test]
    fn interpolates_by_server_tick_and_holds_the_latest_pose_on_loss() {
        let now = Instant::now();
        let mut buffer = PoseBuffer::default();
        buffer.push(10, pose(0.0, 0.0, true), now);
        buffer.push(
            12,
            pose(2.0, std::f32::consts::FRAC_PI_2, true),
            now + ticks(2.0),
        );
        let halfway = buffer.sample(now + ticks(5.0))[0].transform.unwrap();
        assert!((halfway.translation.x - 1.0).abs() < 0.001);
        assert!(
            halfway
                .rotation
                .abs_diff_eq(Quat::from_rotation_z(std::f32::consts::FRAC_PI_4), 0.001)
        );
        buffer.push(11, pose(-10.0, 0.0, true), now + ticks(5.0));
        buffer.push(12, pose(-10.0, 0.0, true), now + ticks(5.0));
        buffer.push(
            14,
            pose(4.0, std::f32::consts::FRAC_PI_2, true),
            now + ticks(8.0),
        );
        let delayed = buffer.sample(now + ticks(8.0))[0].transform.unwrap();
        assert_eq!(delayed.translation, halfway.translation);
        assert_eq!(
            buffer.sample(now + ticks(25.0))[0]
                .transform
                .unwrap()
                .translation
                .x,
            4.0
        );
    }

    #[test]
    fn animation_clock_interpolates_without_blending_clip_changes_or_restarts() {
        let now = Instant::now();
        let animation = |clip, seconds, looping| {
            [BufferedPose {
                active: true,
                animation: Some(AnimationSample {
                    clip,
                    seconds,
                    looping,
                }),
                ..Default::default()
            }]
        };
        let mut buffer = PoseBuffer::default();
        buffer.push(10, animation(1, 0.100, true), now);
        buffer.push(12, animation(1, 0.134, true), now + ticks(2.0));
        let halfway = buffer.sample(now + ticks(5.0))[0].animation.unwrap();
        assert_eq!(halfway.clip, 1);
        assert!((halfway.seconds - 0.117).abs() < 1e-6);

        buffer.push(14, animation(2, 0.0, false), now + ticks(4.0));
        assert_eq!(
            buffer.sample(now + ticks(7.0))[0].animation.unwrap().clip,
            1
        );
        let signal = buffer.sample(now + ticks(8.1))[0].animation.unwrap();
        assert_eq!(signal.clip, 2);
        assert!(!signal.looping);
        buffer.push(16, animation(2, 0.034, false), now + ticks(6.0));
        buffer.push(18, animation(2, 0.0, false), now + ticks(8.0));
        assert_eq!(
            buffer.sample(now + ticks(11.0))[0]
                .animation
                .unwrap()
                .seconds,
            0.034
        );
        assert_eq!(
            buffer.sample(now + ticks(30.0))[0]
                .animation
                .unwrap()
                .seconds,
            0.0
        );
    }

    #[test]
    fn skips_blending_large_corrections_and_reconnects() {
        let now = Instant::now();
        let mut buffer = PoseBuffer::default();
        buffer.push(1, pose(0.0, 0.0, true), now);
        buffer.push(3, pose(10.0, 0.0, true), now + ticks(2.0));
        assert_eq!(
            buffer.sample(now + ticks(5.0))[0]
                .transform
                .unwrap()
                .translation
                .x,
            0.0
        );
        assert_eq!(
            buffer.sample(now + ticks(7.0))[0]
                .transform
                .unwrap()
                .translation
                .x,
            10.0
        );
        buffer.push(5, pose(11.0, 0.0, false), now + ticks(8.0));
        assert_eq!(
            buffer.sample(now + ticks(11.0))[0]
                .transform
                .unwrap()
                .translation
                .x,
            10.0
        );
        assert!(buffer.sample(now + ticks(11.0))[0].active);
        assert!(!buffer.sample(now + ticks(13.0))[0].active);
        buffer.push(32, pose(6.0, 0.0, true), now + ticks(35.0));
        assert_eq!(
            buffer.sample(now + ticks(35.0))[0]
                .transform
                .unwrap()
                .translation
                .x,
            6.0
        );
    }
}

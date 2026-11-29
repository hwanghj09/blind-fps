use std::f32::consts::{PI, TAU};

use futty_audio::Audio;
use futty_mcp::CueKind;
use glam::{Quat, Vec3};
use uuid::Uuid;

const RATE: u32 = 32_000;

#[derive(Clone, Copy)]
pub(crate) enum Sound {
    Cane,
    Echo,
    Enemy,
    Ally,
    StationShot,
    WarehouseShot,
    Hit,
    Hurt,
    Down,
    Tile,
    Rubber,
    Metal,
    Reload,
    Dry,
    Respawn,
    Beacon,
    Contested,
    Captured,
    Lost,
    Station,
    Warehouse,
    Win,
    Defeat,
    Select,
    Search,
    PlayerJoined,
    MatchReady,
    Back,
    Error,
}

use Sound::*;

impl Sound {
    pub(crate) fn from_cue(kind: CueKind, warehouse: bool) -> Self {
        match kind {
            CueKind::Cane => Cane,
            CueKind::Echo => Echo,
            CueKind::Enemy => Enemy,
            CueKind::Ally => Ally,
            CueKind::Shot if warehouse => WarehouseShot,
            CueKind::Shot => StationShot,
            CueKind::Hit => Hit,
            CueKind::Hurt => Hurt,
            CueKind::Step => Tile,
            CueKind::Rubber => Rubber,
            CueKind::Metal => Metal,
            CueKind::Reload => Reload,
            CueKind::Dry => Dry,
            CueKind::Respawn => Respawn,
        }
    }

    fn id(self) -> Uuid {
        Uuid::from_u128(self as u128 + 1)
    }
}

pub(crate) struct BlindAudio {
    audio: Audio,
    failed: bool,
    gain: f32,
}

impl Default for BlindAudio {
    fn default() -> Self {
        Self {
            audio: Audio::default(),
            failed: false,
            gain: 1.0,
        }
    }
}

impl BlindAudio {
    pub(crate) fn set_gain(&mut self, gain: f32) {
        if self.gain != gain {
            self.audio.stop();
            self.gain = gain;
        }
    }

    pub(crate) fn failed(&self) -> bool {
        self.failed
    }

    pub(crate) fn update(&mut self) {
        self.failed |= self.audio.update().is_some();
    }

    pub(crate) fn play(&mut self, sound: Sound, gain: f32) {
        self.play_at(sound, gain, 0.0, 1.0);
    }

    pub(crate) fn spatial(
        &mut self,
        sound: Sound,
        target: Vec3,
        at: Vec3,
        rotation: Quat,
        gain: f32,
    ) {
        let delta = (target - at).with_y(0.0);
        let direction = delta.normalize_or_zero();
        let facing = (rotation * Vec3::NEG_Z).with_y(0.0).normalize_or_zero();
        let right = (rotation * Vec3::X).with_y(0.0).normalize_or_zero();
        let behind = (-facing.dot(direction)).clamp(0.0, 1.0);
        let distance = delta.length();
        let falloff = if matches!(sound, Tile | Rubber | Metal) {
            0.23
        } else {
            0.14
        };
        self.play_at(
            sound,
            gain * (1.0 - 0.22 * behind) / (1.0 + distance * falloff),
            0.85 * right.dot(direction),
            f64::from(1.0 - 0.14 * behind),
        );
    }

    pub(crate) fn footstep(&mut self, sound: Sound, tick: u64, player: u8) {
        let variation = (tick.wrapping_add(u64::from(player) * 13) % 9) as f32 / 8.0;
        self.play_at(
            sound,
            0.15 + 0.035 * variation,
            0.0,
            0.94 + 0.12 * f64::from(variation),
        );
    }

    fn play_at(&mut self, sound: Sound, gain: f32, pan: f32, rate: f64) {
        if self.failed || self.gain == 0.0 {
            return;
        }
        let id = sound.id();
        if self.audio.duration(id).is_none() && self.audio.load(id, "wav", &render(sound)).is_err()
        {
            self.failed = true;
            return;
        }
        self.failed = self
            .audio
            .play_panned(Uuid::nil(), id, gain * self.gain, false, pan, rate)
            .is_err();
    }
}

enum Band {
    Low,
    Mid,
    High,
}

use Band::*;

struct Wave {
    samples: Vec<f32>,
    seed: u32,
}

impl Wave {
    fn new(seconds: f32, sound: Sound) -> Self {
        Self {
            samples: vec![0.0; (seconds * RATE as f32).round() as usize],
            seed: 9177 + sound as u32 * 77,
        }
    }

    fn voice(
        &mut self,
        start: f32,
        decay: f32,
        attack: f32,
        gain: f32,
        sample: impl Fn(f32) -> f32,
    ) {
        let start = (start * RATE as f32) as usize;
        for (i, out) in self.samples[start..].iter_mut().enumerate() {
            let t = i as f32 / RATE as f32;
            if t > decay * 8.0 {
                break;
            }
            let envelope = (t / attack).min(1.0) * (-t / decay).exp();
            *out += gain * envelope * sample(t);
        }
    }

    fn ring(&mut self, start: f32, hz: f32, decay: f32, gain: f32) {
        self.voice(start, decay, 0.002, gain, |t| (TAU * hz * t).sin());
    }

    fn sweep(&mut self, start: f32, hz: f32, bend: f32, decay: f32, gain: f32) {
        self.voice(start, decay, 0.004, gain, |t| {
            (TAU * (hz * t + bend * t.powi(2) / (1.0 + 12.0 * t))).sin()
        });
    }

    fn noise(&mut self, start: f32, decay: f32, gain: f32, band: Band) {
        let mut seed = self.seed;
        self.seed = self.seed.wrapping_add(1_013_904_223);
        let mut low = 0.0;
        let mut mid = 0.0;
        let start = (start * RATE as f32) as usize;
        for (i, out) in self.samples[start..].iter_mut().enumerate() {
            let t = i as f32 / RATE as f32;
            if t > decay * 8.0 {
                break;
            }
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let white = (seed >> 16) as f32 / 32_768.0 - 1.0;
            low += 0.075 * (white - low);
            mid += 0.37 * (white - mid);
            let sample = match band {
                Low => low * 2.6,
                Mid => (mid - low) * 2.1,
                High => white - mid,
            };
            *out += gain * (t / 0.0013).min(1.0) * (-t / decay).exp() * sample;
        }
    }

    fn reflection(&mut self, delay: f32, gain: f32) {
        let delay = (delay * RATE as f32) as usize;
        let mut low = 0.0;
        let dry = self.samples.clone();
        for (out, sample) in self.samples[delay..].iter_mut().zip(dry) {
            low += 0.26 * (sample - low);
            *out += gain * low;
        }
    }

    fn notes(&mut self, notes: &[(f32, f32)], decay: f32, gain: f32) {
        for &(start, hz) in notes {
            self.voice(start, decay, 0.014, gain, |t| {
                let phase = TAU * hz * t;
                phase.sin() + 0.31 * (2.0 * phase).sin() * (-t * 21.0).exp()
            });
        }
    }

    fn wav(mut self) -> Vec<u8> {
        let len = self.samples.len();
        // Fade the tail so short designed sounds also stop cleanly.
        let fade = (RATE / 100) as usize;
        for (index, sample) in self.samples[len - fade..].iter_mut().enumerate() {
            *sample *= 0.5 + 0.5 * (PI * index as f32 / (fade - 1) as f32).cos();
        }
        let size = len as u32 * 2;
        let mut bytes = Vec::with_capacity(size as usize + 44);
        bytes.extend(b"RIFF");
        bytes.extend((size + 36).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(RATE.to_le_bytes());
        bytes.extend((RATE * 2).to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(size.to_le_bytes());
        for sample in self.samples {
            let limited = sample / (1.0 + sample.abs() * 0.5);
            bytes.extend(((limited.clamp(-1.0, 1.0) * 32_000.0) as i16).to_le_bytes());
        }
        bytes
    }
}

fn render(sound: Sound) -> Vec<u8> {
    let duration = match sound {
        Cane | Echo => 0.26,
        Enemy | Ally | Beacon | Contested => 0.39,
        StationShot => 0.58,
        WarehouseShot => 0.79,
        Hit | Dry | Select => 0.14,
        Tile | Rubber => 0.19,
        Metal | Hurt | Back | PlayerJoined => 0.29,
        Reload | Search => 0.42,
        Down | Station | Warehouse | Respawn | Error => 0.65,
        Captured | Lost | MatchReady => 0.82,
        Win | Defeat => 1.26,
    };
    let mut wave = Wave::new(duration, sound);
    match sound {
        Cane => {
            wave.noise(0.0, 0.009, 0.72, High);
            wave.ring(0.0, 2760.0, 0.018, 0.34);
            wave.ring(0.0, 1641.0, 0.047, 0.40);
            wave.ring(0.004, 685.0, 0.045, 0.27);
            wave.reflection(0.028, 0.24);
        }
        Echo => {
            wave.noise(0.0, 0.024, 0.22, Mid);
            wave.ring(0.0, 1060.0, 0.032, 0.36);
            wave.ring(0.008, 573.0, 0.044, 0.38);
            wave.reflection(0.043, 0.39);
        }
        Enemy => {
            wave.sweep(0.0, 505.0, -570.0, 0.060, 0.51);
            wave.sweep(0.082, 465.0, -460.0, 0.080, 0.52);
            wave.noise(0.0, 0.061, 0.15, Mid);
        }
        Ally => wave.notes(&[(0.0, 698.0), (0.067, 1047.0)], 0.065, 0.48),
        StationShot | WarehouseShot => {
            wave.noise(0.0, 0.017, 1.23, High);
            wave.noise(0.002, 0.056, 0.82, Mid);
            wave.noise(0.008, 0.139, 0.67, Low);
            wave.sweep(0.001, 127.0, -208.0, 0.055, 0.64);
            wave.noise(0.052, 0.016, 0.23, High);
            if matches!(sound, WarehouseShot) {
                wave.reflection(0.087, 0.48);
                wave.reflection(0.151, 0.25);
                wave.ring(0.082, 327.0, 0.12, 0.14);
            } else {
                wave.reflection(0.036, 0.31);
                wave.reflection(0.101, 0.19);
            }
        }
        Hit => {
            wave.noise(0.0, 0.010, 0.36, Mid);
            wave.ring(0.005, 1325.0, 0.024, 0.54);
            wave.ring(0.025, 1890.0, 0.021, 0.37);
        }
        Hurt => {
            wave.noise(0.0, 0.050, 0.57, Low);
            wave.sweep(0.003, 194.0, -500.0, 0.067, 0.70);
            wave.ring(0.010, 86.0, 0.084, 0.41);
        }
        Down => {
            wave.noise(0.014, 0.115, 0.50, Low);
            wave.sweep(0.0, 190.0, -760.0, 0.161, 0.65);
            wave.ring(0.091, 71.0, 0.13, 0.45);
        }
        Tile => {
            wave.noise(0.0, 0.025, 0.66, Mid);
            wave.ring(0.0, 168.0, 0.024, 0.52);
            wave.noise(0.060, 0.014, 0.36, High);
        }
        Rubber => {
            wave.noise(0.0, 0.046, 0.65, Low);
            wave.sweep(0.0, 131.0, -270.0, 0.034, 0.57);
            wave.noise(0.064, 0.019, 0.29, Mid);
        }
        Metal => {
            wave.noise(0.0, 0.018, 0.64, High);
            wave.ring(0.002, 218.0, 0.048, 0.49);
            wave.ring(0.0, 723.0, 0.064, 0.38);
            wave.ring(0.0, 1817.0, 0.051, 0.31);
            wave.noise(0.068, 0.021, 0.38, Mid);
        }
        Reload => {
            for (start, hz, gain) in [
                (0.0, 740.0, 0.50),
                (0.102, 1567.0, 0.60),
                (0.229, 994.0, 0.75),
            ] {
                wave.noise(start, 0.023, gain, High);
                wave.ring(start, hz, 0.021, gain * 0.52);
            }
            wave.noise(0.186, 0.048, 0.47, Mid);
        }
        Dry => {
            wave.noise(0.0, 0.009, 0.68, High);
            wave.ring(0.003, 531.0, 0.019, 0.43);
            wave.noise(0.034, 0.011, 0.37, Mid);
        }
        Beacon => wave.notes(&[(0.0, 659.0), (0.095, 989.0)], 0.075, 0.40),
        Contested => wave.notes(&[(0.0, 340.0), (0.068, 315.0), (0.14, 340.0)], 0.049, 0.45),
        Captured => wave.notes(&[(0.0, 494.0), (0.085, 659.0), (0.17, 988.0)], 0.16, 0.50),
        Lost => wave.notes(&[(0.0, 440.0), (0.115, 349.0), (0.24, 262.0)], 0.12, 0.51),
        Station => {
            wave.notes(&[(0.0, 226.0), (0.11, 339.0)], 0.15, 0.30);
            wave.noise(0.0, 0.127, 0.19, Mid);
        }
        Warehouse => {
            wave.ring(0.0, 181.0, 0.17, 0.40);
            wave.ring(0.018, 283.0, 0.14, 0.23);
            wave.noise(0.0, 0.15, 0.17, Low);
        }
        Respawn => {
            wave.sweep(0.0, 245.0, 620.0, 0.128, 0.35);
            wave.notes(&[(0.15, 587.0), (0.24, 784.0)], 0.095, 0.41);
        }
        Win => {
            wave.notes(
                &[
                    (0.0, 392.0),
                    (0.11, 494.0),
                    (0.22, 587.0),
                    (0.36, 784.0),
                    (0.36, 523.0),
                    (0.36, 392.0),
                ],
                0.21,
                0.36,
            );
            wave.ring(0.36, 196.0, 0.23, 0.26);
        }
        Defeat => {
            wave.notes(
                &[(0.0, 392.0), (0.18, 311.0), (0.37, 233.0), (0.37, 155.0)],
                0.19,
                0.40,
            );
            wave.noise(0.35, 0.17, 0.23, Low);
        }
        Select => {
            wave.noise(0.0, 0.008, 0.32, High);
            wave.ring(0.003, 1054.0, 0.031, 0.42);
        }
        Search => wave.notes(&[(0.0, 587.0), (0.089, 784.0)], 0.082, 0.39),
        PlayerJoined => wave.notes(&[(0.0, 880.0), (0.060, 1175.0)], 0.055, 0.39),
        MatchReady => {
            wave.notes(
                &[(0.0, 392.0), (0.11, 523.0), (0.22, 659.0), (0.22, 784.0)],
                0.13,
                0.42,
            );
            wave.noise(0.20, 0.09, 0.24, Low);
        }
        Back => wave.notes(&[(0.0, 659.0), (0.065, 494.0)], 0.048, 0.33),
        Error => wave.notes(&[(0.0, 292.0), (0.115, 247.0)], 0.09, 0.41),
    }
    wave.wav()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_effect_decodes_and_has_distinct_non_clipping_pcm() {
        let mut audio = Audio::default();
        let mut waveforms = std::collections::HashSet::new();
        for sound in [
            Cane,
            Echo,
            Enemy,
            Ally,
            StationShot,
            WarehouseShot,
            Hit,
            Hurt,
            Down,
            Tile,
            Rubber,
            Metal,
            Reload,
            Dry,
            Respawn,
            Beacon,
            Contested,
            Captured,
            Lost,
            Station,
            Warehouse,
            Win,
            Defeat,
            Select,
            Search,
            PlayerJoined,
            MatchReady,
            Back,
            Error,
        ] {
            let wav = render(sound);
            audio.load(sound.id(), "wav", &wav).unwrap();
            let peak = wav[44..]
                .chunks_exact(2)
                .map(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs())
                .max()
                .unwrap();
            assert!(
                (1_500..32_000).contains(&peak),
                "effect {} peaks at {peak}",
                sound as u8
            );
            assert_eq!(&wav[44..46], &[0, 0]);
            assert_eq!(&wav[wav.len() - 2..], &[0, 0]);
            assert!(waveforms.insert(wav), "duplicate effect {}", sound as u8);
        }
    }
}

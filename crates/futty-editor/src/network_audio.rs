use std::{
    collections::{HashMap, HashSet},
    io,
    path::Path,
};

use futty_audio::Audio;
use futty_mcp::{AnimationPlayback, GameClient, NetworkAudioEvent};
use futty_runtime::{AudioSource, AudioStart, Scene};
use uuid::Uuid;

struct Cue {
    source: AudioSource,
    last: Option<(u64, Option<AnimationPlayback>)>,
}

pub(crate) struct NetworkAudio {
    audio: Audio,
    startup: Vec<(Uuid, AudioSource)>,
    cues: HashMap<Uuid, Cue>,
    clips: HashSet<Uuid>,
    gain: f32,
    issue: Option<String>,
}

impl NetworkAudio {
    pub(crate) fn load(scene: &Scene, path: &Path) -> io::Result<Self> {
        let mut startup = Vec::new();
        let mut cues = HashMap::new();
        for object in &scene.entities {
            let Some(source) = object.audio_source else {
                continue;
            };
            if source.start == AudioStart::OnPlay {
                startup.push((object.uuid, source));
            } else if source.start == AudioStart::Manual
                && !source.looping
                && object.tags.iter().any(|tag| tag == "network_sync")
                && object
                    .tags
                    .iter()
                    .any(|tag| tag == "network_animation_audio")
            {
                cues.insert(object.uuid, Cue { source, last: None });
            }
        }
        let clips: HashSet<_> = scene
            .referenced_objects()
            .filter_map(|object| object.audio_source.map(|source| source.clip))
            .collect();
        let mut audio = Audio::default();
        for asset in scene
            .assets
            .iter()
            .filter(|asset| clips.contains(&asset.id))
        {
            let bytes = futty_assets::read_saved(path, asset).map_err(audio_error)?;
            audio
                .load(asset.id, asset.kind.extension(), &bytes)
                .map_err(audio_error)?;
        }
        let gain = scene
            .entities
            .iter()
            .find_map(|object| object.audio_listener)
            .map_or(1.0, |listener| listener.volume);
        Ok(Self {
            audio,
            startup,
            cues,
            clips,
            gain,
            issue: None,
        })
    }

    pub(crate) fn update(&mut self, client: &mut GameClient) {
        if client.snapshot().is_none() {
            return;
        }
        if let Some(issue) = self.audio.update() {
            self.issue.get_or_insert(issue);
        }
        for event in client.drain_audio_events() {
            match event {
                NetworkAudioEvent::Play {
                    object,
                    clip,
                    volume,
                    looping,
                } => {
                    if self.clips.contains(&clip)
                        && self.issue.is_none()
                        && let Err(error) =
                            self.audio.play(object, clip, volume * self.gain, looping)
                    {
                        self.issue = Some(error.to_string());
                    }
                }
                NetworkAudioEvent::Stop { object } => self.audio.stop_object(object),
                NetworkAudioEvent::Reset => self.audio.stop(),
            }
        }
        let mut play = |object, source: AudioSource| {
            if self.issue.is_none()
                && let Err(error) = self.audio.play(
                    object,
                    source.clip,
                    source.volume * self.gain,
                    source.looping,
                )
            {
                self.issue.get_or_insert_with(|| error.to_string());
            }
        };
        for (object, source) in self.startup.drain(..) {
            if !client.syncs_audio() || !source.looping {
                play(object, source);
            }
        }
        for page in client.world_pages() {
            for object in &page.objects {
                let Some(cue) = self.cues.get_mut(&object.id) else {
                    continue;
                };
                if object.outside_interest {
                    cue.last = None;
                    continue;
                }
                let current = object.animation.filter(|_| object.active);
                if let Some((tick, previous)) = cue.last {
                    if page.tick <= tick {
                        continue;
                    }
                    if animation_began(previous, current) {
                        play(object.id, cue.source);
                    }
                }
                cue.last = Some((page.tick, current));
            }
        }
    }

    pub(crate) fn issue(&self) -> Option<&str> {
        self.issue.as_deref()
    }

    pub(crate) fn stop(&mut self) {
        self.audio.stop();
    }

    pub(crate) fn reset_connection(&mut self) {
        self.stop();
        for cue in self.cues.values_mut() {
            cue.last = None;
        }
    }
}

fn audio_error(error: Box<dyn std::error::Error>) -> io::Error {
    io::Error::other(error.to_string())
}

fn animation_began(
    previous: Option<AnimationPlayback>,
    current: Option<AnimationPlayback>,
) -> bool {
    let Some((clip, elapsed, false)) = current else {
        return false;
    };
    previous.is_none_or(|(prior_clip, prior_elapsed, prior_looping)| {
        prior_looping || clip != prior_clip || elapsed.saturating_add(25) < prior_elapsed
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_shot_animation_audio_only_replays_on_a_new_clip_or_restart() {
        assert!(animation_began(Some((0, 500, true)), Some((2, 20, false))));
        assert!(!animation_began(Some((2, 20, false)), Some((2, 40, false))));
        assert!(!animation_began(Some((2, 40, false)), Some((2, 40, false))));
        assert!(animation_began(Some((2, 650, false)), Some((2, 20, false))));
        assert!(!animation_began(Some((2, 650, false)), Some((0, 20, true))));
    }
}

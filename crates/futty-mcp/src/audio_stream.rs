use std::collections::VecDeque;

use futty_runtime::AudioCue;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const BACKLOG: usize = 64;
const PAGE_SIZE: usize = 6;
pub(super) const LOOP_LIMIT: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum NetworkAudioEvent {
    Play {
        object: Uuid,
        clip: Uuid,
        volume: f32,
        looping: bool,
    },
    Stop {
        object: Uuid,
    },
    Reset,
}

impl From<AudioCue> for NetworkAudioEvent {
    fn from(cue: AudioCue) -> Self {
        Self::Play {
            object: cue.object,
            clip: cue.source.clip,
            volume: cue.source.volume,
            looping: cue.source.looping,
        }
    }
}

impl NetworkAudioEvent {
    fn valid(self) -> bool {
        match self {
            Self::Play {
                object,
                clip,
                volume,
                ..
            } => !object.is_nil() && !clip.is_nil() && (0.0..=1.0).contains(&volume),
            Self::Stop { object } => !object.is_nil(),
            Self::Reset => true,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct AudioPage {
    pub(super) session_id: Uuid,
    start: u64,
    events: Vec<NetworkAudioEvent>,
}

#[derive(Default)]
pub(super) struct AudioQueue {
    next: u64,
    events: VecDeque<NetworkAudioEvent>,
}

impl AudioQueue {
    pub(super) fn joining(loops: impl IntoIterator<Item = NetworkAudioEvent>) -> Self {
        let mut queue = Self::default();
        queue.extend(loops);
        queue
    }

    pub(super) fn publish(
        &mut self,
        event: NetworkAudioEvent,
        loops: impl IntoIterator<Item = NetworkAudioEvent>,
    ) {
        if self.events.len() == BACKLOG {
            self.resync(loops);
            // The baseline already contains this event's effect on looping sources.
            if !matches!(event, NetworkAudioEvent::Play { looping: false, .. }) {
                return;
            }
        }
        self.extend([event]);
    }

    pub(super) fn resync(&mut self, loops: impl IntoIterator<Item = NetworkAudioEvent>) {
        self.events.clear();
        self.extend([NetworkAudioEvent::Reset]);
        self.extend(loops);
    }

    fn extend(&mut self, events: impl IntoIterator<Item = NetworkAudioEvent>) {
        let previous = self.events.len();
        self.events.extend(events);
        self.next += (self.events.len() - previous) as u64;
    }

    pub(super) fn start(&self) -> u64 {
        self.next - self.events.len() as u64
    }

    pub(super) fn page(&mut self, session_id: Uuid, next: u64) -> Result<AudioPage, &'static str> {
        if next > self.next {
            return Err("invalid_audio_sequence");
        }
        let acknowledged = next.saturating_sub(self.start()) as usize;
        self.events.drain(..acknowledged);
        Ok(AudioPage {
            session_id,
            start: self.start(),
            events: self.events.iter().take(PAGE_SIZE).copied().collect(),
        })
    }
}

#[derive(Default)]
pub(super) struct AudioReceiver {
    pub(super) next: u64,
    pub(super) pending: VecDeque<NetworkAudioEvent>,
}

impl AudioReceiver {
    pub(super) fn accept(&mut self, page: AudioPage) {
        let Some(end) = page.start.checked_add(page.events.len() as u64) else {
            return;
        };
        if page.events.len() > PAGE_SIZE
            || end <= self.next
            || page.events.iter().any(|event| !event.valid())
        {
            return;
        }
        if page.start > self.next {
            if page.events.first() != Some(&NetworkAudioEvent::Reset) {
                return;
            }
            self.pending.clear();
            self.next = page.start;
        }
        let skip = (self.next - page.start) as usize;
        let count = (BACKLOG - self.pending.len()).min(page.events.len() - skip);
        self.pending
            .extend(page.events.into_iter().skip(skip).take(count));
        self.next += count as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lagging_receiver_resets_to_current_loops_then_ignores_old_pages() {
        let session = Uuid::new_v4();
        let one_shot = NetworkAudioEvent::Play {
            object: Uuid::new_v4(),
            clip: Uuid::new_v4(),
            volume: 0.6,
            looping: false,
        };
        let dynamic_loop = NetworkAudioEvent::Play {
            object: Uuid::new_v4(),
            clip: Uuid::new_v4(),
            volume: 0.8,
            looping: true,
        };
        let mut queue = AudioQueue::default();
        for _ in 0..BACKLOG {
            queue.publish(one_shot, []);
        }
        let delayed = queue.page(session, 0).unwrap();
        queue.publish(dynamic_loop, [dynamic_loop]);
        let page = queue.page(session, 0).unwrap();
        assert_eq!(page.start, BACKLOG as u64);
        let mut receiver = AudioReceiver::default();
        receiver.accept(page);
        receiver.accept(delayed);
        receiver.accept(queue.page(session, 0).unwrap());
        assert_eq!(receiver.pending, [NetworkAudioEvent::Reset, dynamic_loop]);
        assert!(
            queue
                .page(session, receiver.next)
                .unwrap()
                .events
                .is_empty()
        );
    }

    #[test]
    fn full_audio_page_fits_the_udp_packet_budget() {
        let event = NetworkAudioEvent::Play {
            object: Uuid::from_u128(u128::MAX),
            clip: Uuid::from_u128(u128::MAX),
            volume: f32::MIN_POSITIVE,
            looping: true,
        };
        let page = AudioPage {
            session_id: Uuid::from_u128(u128::MAX),
            start: u64::MAX - PAGE_SIZE as u64,
            events: vec![event; PAGE_SIZE],
        };
        let bytes = serde_json::to_vec(&serde_json::json!({"audio":page})).unwrap();
        assert!(bytes.len() <= 1200, "{} bytes", bytes.len());
    }
}

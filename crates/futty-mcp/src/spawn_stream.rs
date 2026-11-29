use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{local_server::SPAWN_LIMIT, replication_history::RevisionHistory};

#[derive(Deserialize, Serialize)]
pub struct SpawnSnapshot {
    pub tick: u64,
    pub instances: Vec<SpawnedPrefab>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct SpawnedPrefab {
    pub id: Uuid,
    #[serde(rename = "f")]
    pub prefab: Uuid,
    #[serde(rename = "a")]
    pub active: bool,
    #[serde(rename = "p")]
    pub position: [f32; 3],
    #[serde(rename = "q")]
    pub rotation: [f32; 4],
}

#[derive(Deserialize, Serialize)]
pub(super) struct SpawnState {
    #[serde(flatten)]
    pub(super) snapshot: SpawnSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    base: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed: Vec<Uuid>,
}

pub(super) type SpawnHistory = RevisionHistory<Vec<SpawnedPrefab>>;

impl RevisionHistory<Vec<SpawnedPrefab>> {
    pub(super) fn spawn_packet(&self, revisions: bool, after: Option<u64>) -> SpawnState {
        let (tick, revision, latest) = self.latest();
        let mut state = SpawnState {
            snapshot: SpawnSnapshot {
                tick,
                instances: Vec::new(),
            },
            revision: revisions.then_some(revision),
            base: None,
            removed: Vec::new(),
        };
        if revisions
            && let Some(base) = after
            && let Some(old) = self.at(base)
        {
            state.snapshot.instances.extend(
                latest
                    .iter()
                    .filter(|instance| !old.contains(instance))
                    .copied(),
            );
            if state.snapshot.instances.len() < latest.len() {
                state.base = Some(base);
                state.removed.extend(
                    old.iter()
                        .filter(|instance| !latest.iter().any(|new| new.id == instance.id))
                        .map(|instance| instance.id),
                );
                return state;
            }
            // An entire replacement fits in the full-roster packet without removal IDs.
            state.snapshot.instances.clear();
        }
        state.snapshot.instances.extend_from_slice(latest);
        state
    }
}

impl SpawnState {
    pub(super) fn apply(mut self, current: &mut Option<Self>) {
        if current
            .as_ref()
            .is_some_and(|old| self.snapshot.tick <= old.snapshot.tick)
            || self.snapshot.instances.len() > SPAWN_LIMIT
            || self.removed.len() > SPAWN_LIMIT
            || self
                .snapshot
                .instances
                .iter()
                .enumerate()
                .any(|(i, instance)| {
                    self.snapshot.instances[..i]
                        .iter()
                        .any(|old| old.id == instance.id)
                        || self.removed.contains(&instance.id)
                })
        {
            return;
        }
        if let Some(base) = self.base {
            let Some(previous) = current.as_ref().filter(|old| old.revision == Some(base)) else {
                return;
            };
            let changes = !self.snapshot.instances.is_empty() || !self.removed.is_empty();
            if self
                .revision
                .is_none_or(|revision| revision < base || (revision == base && changes))
            {
                return;
            }
            for instance in &previous.snapshot.instances {
                if !self.removed.contains(&instance.id)
                    && !self
                        .snapshot
                        .instances
                        .iter()
                        .any(|update| update.id == instance.id)
                {
                    self.snapshot.instances.push(*instance);
                }
            }
            if self.snapshot.instances.len() > SPAWN_LIMIT {
                return;
            }
            self.snapshot
                .instances
                .sort_unstable_by_key(|instance| instance.id);
            self.base = None;
            self.removed.clear();
        } else if !self.removed.is_empty() {
            return;
        }
        *current = Some(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_delta_recovers_a_lost_update_and_does_not_resurrect_a_removed_root() {
        let prefab = Uuid::new_v4();
        let [keep, mut moving, added] = [1, 2, 3].map(|id| SpawnedPrefab {
            id: Uuid::from_u128(id),
            prefab,
            active: true,
            position: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
        });
        let mut history = SpawnHistory::default();
        let mut current = None;
        history.refresh(1, || vec![keep, moving]);
        let initial = history.spawn_packet(true, None);
        let initial = serde_json::to_vec(&initial).unwrap();
        serde_json::from_slice::<SpawnState>(&initial)
            .unwrap()
            .apply(&mut current);
        moving.position[0] = 1.0;
        history.refresh(2, || vec![keep, moving]);
        let delayed = history.spawn_packet(true, Some(1));
        assert_eq!(delayed.snapshot.instances, [moving]);

        history.refresh(3, || vec![keep, added]);
        history.spawn_packet(true, Some(2)).apply(&mut current);
        assert_eq!(current.as_ref().unwrap().revision, Some(1));
        let recovered = history.spawn_packet(true, Some(1));
        assert_eq!(recovered.snapshot.instances, [added]);
        assert_eq!(recovered.removed, [moving.id]);
        recovered.apply(&mut current);
        delayed.apply(&mut current);
        assert_eq!(current.as_ref().unwrap().snapshot.instances, [keep, added]);

        for tick in 4..=12 {
            moving.position[0] = tick as f32;
            history.refresh(tick, || vec![keep, moving]);
        }
        let full = history.spawn_packet(true, Some(3));
        assert!(full.base.is_none());
        full.apply(&mut current);
        assert_eq!(current.as_ref().unwrap().snapshot.instances, [keep, moving]);
        let legacy = history.spawn_packet(false, None);
        assert!(legacy.revision.is_none());
        assert_eq!(legacy.snapshot.instances, [keep, moving]);
    }
}

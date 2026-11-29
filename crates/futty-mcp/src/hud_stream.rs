use futty_runtime::ScriptFields;
use serde::{Deserialize, Serialize};

use super::replication_history::RevisionHistory;

pub(super) type HudHistory = RevisionHistory<ScriptFields>;

#[derive(Deserialize, Serialize)]
pub(super) struct HudState {
    pub(super) tick: u64,
    pub(super) values: ScriptFields,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    base: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed: Vec<String>,
}

impl HudState {
    pub(super) fn apply(mut self, current: &mut Option<Self>, bindings: &[String]) {
        if current.as_ref().is_some_and(|old| self.tick <= old.tick)
            || (self.base.is_none() && !self.removed.is_empty())
            || self
                .values
                .keys()
                .chain(&self.removed)
                .any(|name| !bindings.contains(name))
        {
            return;
        }
        if let Some(base) = self.base {
            let Some(previous) = current.as_mut().filter(|old| old.revision == Some(base)) else {
                return;
            };
            if self.revision.is_none_or(|revision| revision <= base) {
                return;
            }
            let mut merged = std::mem::take(&mut previous.values);
            for name in self.removed.drain(..) {
                merged.remove(&name);
            }
            merged.append(&mut self.values);
            self.values = merged;
            self.base = None;
        }
        *current = Some(self);
    }
}

impl RevisionHistory<ScriptFields> {
    pub(super) fn packet(&self, revisions: bool, after: Option<u64>) -> Option<HudState> {
        let (tick, revision, latest) = self.latest();
        if revisions && after == Some(revision) {
            return None;
        }
        let mut packet = HudState {
            tick,
            values: latest.clone(),
            revision: revisions.then_some(revision),
            base: None,
            removed: Vec::new(),
        };
        if revisions
            && let Some(base) = after
            && let Some(old) = self.at(base)
        {
            packet
                .values
                .retain(|name, value| old.get(name) != Some(value));
            packet.removed = old
                .keys()
                .filter(|name| !latest.contains_key(*name))
                .cloned()
                .collect();
            packet.base = Some(base);
        }
        Some(packet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futty_runtime::ScriptValue;

    #[test]
    fn changes_merge_against_the_received_revision_and_old_bases_get_full_state() {
        let mut history = HudHistory::default();
        let score = |n| ("score".into(), ScriptValue::Number(n));
        let message = ("message".into(), ScriptValue::Text("Ready".into()));
        let bindings = ["score".into(), "message".into()];
        history.refresh(1, || [score(0.0), message.clone()].into());
        let mut current = None;
        history
            .packet(true, None)
            .unwrap()
            .apply(&mut current, &bindings);
        assert!(history.packet(true, Some(1)).is_none());
        history.refresh(2, || [score(1.0), message.clone()].into());
        let changed = history.packet(true, Some(1)).unwrap();
        assert_eq!(changed.values, [score(1.0)].into());
        assert!(changed.removed.is_empty());
        history.refresh(3, || [score(2.0)].into());
        let delta = history.packet(true, Some(2)).unwrap();
        assert_eq!(delta.base, Some(2));
        delta.apply(&mut current, &bindings);
        assert_eq!(current.as_ref().unwrap().revision, Some(1));
        let recovered = history.packet(true, Some(1)).unwrap();
        assert_eq!(recovered.values, [score(2.0)].into());
        assert_eq!(recovered.removed, ["message"]);
        recovered.apply(&mut current, &bindings);
        assert_eq!(current.as_ref().unwrap().values, [score(2.0)].into());
        for tick in 4..=12 {
            history.refresh(tick, || [score(tick as f64)].into());
        }
        let full = history.packet(true, Some(3)).unwrap();
        assert!(full.base.is_none() && full.removed.is_empty());
        full.apply(&mut current, &bindings);
        assert_eq!(current.as_ref().unwrap().values, [score(12.0)].into());
        assert!(history.packet(false, Some(3)).unwrap().revision.is_none());
    }
}

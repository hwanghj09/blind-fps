use std::collections::VecDeque;

const HISTORY: usize = 8;

pub(super) struct RevisionHistory<T> {
    last_tick: Option<u64>,
    revision: u64,
    values: VecDeque<T>,
}

impl<T> Default for RevisionHistory<T> {
    fn default() -> Self {
        Self {
            last_tick: None,
            revision: 0,
            values: VecDeque::new(),
        }
    }
}

impl<T: PartialEq> RevisionHistory<T> {
    pub(super) fn refresh(&mut self, tick: u64, read: impl FnOnce() -> T) {
        if self.last_tick == Some(tick) {
            return;
        }
        self.last_tick = Some(tick);
        let values = read();
        if self.values.back() == Some(&values) {
            return;
        }
        self.revision += 1;
        if self.values.len() == HISTORY {
            self.values.pop_front();
        }
        self.values.push_back(values);
    }

    pub(super) fn latest(&self) -> (u64, u64, &T) {
        (
            self.last_tick.expect("Read state before encoding a packet"),
            self.revision,
            self.values
                .back()
                .expect("Read state before encoding a packet"),
        )
    }

    pub(super) fn at(&self, revision: u64) -> Option<&T> {
        let distance = self.revision.checked_sub(revision)?;
        if distance >= self.values.len() as u64 {
            return None;
        }
        self.values.get(self.values.len() - 1 - distance as usize)
    }
}

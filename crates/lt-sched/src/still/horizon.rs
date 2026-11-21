use std::time::Duration;

/// Per-window history for selecting which spreads to prefetch.
#[derive(Default)]
pub struct Horizon {
    last_turn: Option<Duration>,
    quick_turns: u8,
    misses: u8,
    jumps: u8,
    rest: Duration,
}

impl Horizon {
    /// One spread behind and two ahead initially. Sequential hits extend
    /// the forward reach up to six, while consecutive misses contract it.
    pub fn reach(&self) -> (u8, u8) {
        (
            1,
            (2 + self.quick_turns)
                .saturating_sub(self.misses)
                .clamp(1, 6),
        )
    }

    /// Updates the reach given whether the target was predicted and ready.
    pub fn turn(&mut self, now: Duration, predicted: bool, ready: bool) {
        let quick = self
            .last_turn
            .is_some_and(|last| now.saturating_sub(last) < Duration::from_millis(250));
        self.last_turn = Some(now);
        if predicted {
            self.jumps = 0;
            if ready {
                self.misses = 0;
                self.quick_turns = if quick {
                    (self.quick_turns + 1).min(4)
                } else {
                    0
                };
            } else {
                self.quick_turns = 0;
                self.misses = (self.misses + 1).min(2);
            }
        } else {
            self.quick_turns = 0;
            self.jumps = self.jumps.saturating_add(1);
        }
        if self.jumps >= 2 || now < self.rest {
            self.rest = now.saturating_add(Duration::from_millis(100));
        }
    }

    /// Earliest time to dispatch speculative full-resolution work.
    pub const fn detail_after(&self) -> Duration {
        self.rest
    }
}

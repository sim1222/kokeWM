// SPDX-License-Identifier: GPL-3.0-or-later
//! The time a machine slept since it booted, as a test sets it: a suspend without
//! suspending (m2-plan 4.11, the wake's fake).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::app::wake::SleepClock;

/// How long the machine slept, shared by its clones: the test keeps one, the app the other.
#[derive(Clone, Debug, Default)]
pub(crate) struct FakeSleep {
    total: Rc<Cell<Duration>>,
    missing: Rc<Cell<u32>>,
}

impl FakeSleep {
    pub(crate) fn miss_samples(&self, count: u32) {
        self.missing.set(count);
    }

    /// The machine sleeps for `d`, and wakes.
    pub(crate) fn sleep(&self, d: Duration) {
        self.total.set(self.total.get() + d);
    }
}

impl SleepClock for FakeSleep {
    fn slept(&self) -> Option<Duration> {
        if self.missing.get() > 0 {
            self.missing.set(self.missing.get() - 1);
            return None;
        }
        Some(self.total.get())
    }
}

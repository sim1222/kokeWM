// SPDX-License-Identifier: GPL-3.0-or-later
//! The real clocks: CLOCK_MONOTONIC, the only clock of M1a; how long the machine has
//! slept since it booted (CLOCK_BOOTTIME − CLOCK_MONOTONIC, M2 O6); and the date, for what
//! outlives a run ([`seconds_since_epoch`]).

use std::time::Duration;

use koke_time::{Clock, MonoTime};
use rustix::time::{ClockId, clock_gettime};

use super::wake::{SleepClock, SuspendWatch};

/// Reads CLOCK_MONOTONIC with `rustix::time::clock_gettime`.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct MonotonicClock;

impl MonotonicClock {
    /// The clock's id (`clockid_t`), as wp_presentation tells clients.
    pub(crate) const ID: u32 = ClockId::Monotonic as u32;
}

impl Clock for MonotonicClock {
    fn now(&self) -> MonoTime {
        #[cfg(test)]
        if let Some(pinned) = pinned::now() {
            return pinned;
        }
        MonoTime::from_since_origin(read(ClockId::Monotonic))
    }
}

/// The tests' pin of [`MonotonicClock`] on their own thread: while pinned it reads the time
/// the test set (the overview parity tool drives two worlds at the same times: O4).
#[cfg(test)]
pub(crate) mod pinned {
    use std::cell::Cell;

    use koke_time::MonoTime;

    thread_local! {
        static PINNED: Cell<Option<MonoTime>> = const { Cell::new(None) };
    }

    /// The pinned time, if the clock is pinned on this thread.
    pub(super) fn now() -> Option<MonoTime> {
        PINNED.with(Cell::get)
    }

    /// While it lives, [`super::MonotonicClock`] reads [`Pin::set`]'s time on this thread.
    #[derive(Debug)]
    pub(crate) struct Pin(());

    impl Pin {
        /// Pins this thread's clock at `t`.
        pub(crate) fn at(t: MonoTime) -> Self {
            PINNED.with(|p| p.set(Some(t)));
            Self(())
        }

        /// The clock reads `t` from now on.
        pub(crate) fn set(&self, t: MonoTime) {
            PINNED.with(|p| p.set(Some(t)));
        }
    }

    impl Drop for Pin {
        fn drop(&mut self) {
            PINNED.with(|p| p.set(None));
        }
    }
}

/// The date as seconds since 1970 (CLOCK_REALTIME, which the user may set back).
pub(crate) fn seconds_since_epoch() -> u64 {
    u64::try_from(clock_gettime(ClockId::Realtime).tv_sec).unwrap_or(0)
}

/// Reads how long the machine has slept since it booted: CLOCK_BOOTTIME read between two
/// reads of CLOCK_MONOTONIC, less the second. A look whose two reads are more than
/// [`PRECISE`] apart (the process was preempted) tells nothing, so that a look never takes a
/// preemption for a suspend.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct BootClock;

/// The widest gap between the two reads of CLOCK_MONOTONIC of a look that tells.
const PRECISE: Duration = Duration::from_millis(1);

impl Default for SuspendWatch {
    fn default() -> Self {
        Self::new(Box::new(BootClock))
    }
}

impl SleepClock for BootClock {
    fn slept(&self) -> Option<Duration> {
        let before = read(ClockId::Monotonic);
        let boot = read(ClockId::Boottime);
        let after = read(ClockId::Monotonic);
        (after.saturating_sub(before) <= PRECISE).then(|| boot.saturating_sub(after))
    }
}

/// The time of clock `id` since its origin.
fn read(id: ClockId) -> Duration {
    let ts = clock_gettime(id);
    let secs =
        u64::try_from(ts.tv_sec).expect("CLOCK_MONOTONIC and CLOCK_BOOTTIME are not negative");
    let nanos = u32::try_from(ts.tv_nsec).expect("tv_nsec is below one second");
    Duration::new(secs, nanos)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use koke_time::Clock;

    use super::{BootClock, MonotonicClock, PRECISE};
    use crate::app::wake::SleepClock;

    #[test]
    fn monotonic_clock_advances() {
        let clock = MonotonicClock;
        let before = clock.now();
        std::thread::sleep(Duration::from_millis(2));
        let after = clock.now();
        assert!(after.saturating_duration_since(before) >= Duration::from_millis(2));
    }

    /// A pin holds the clock of its thread where it was set, and lets it go when dropped.
    #[test]
    fn a_pin_holds_the_clock_until_it_is_dropped() {
        let clock = MonotonicClock;
        let t = clock.now();
        let later = t.checked_add(Duration::from_secs(5)).expect("a time");
        {
            let pin = super::pinned::Pin::at(t);
            std::thread::sleep(Duration::from_millis(2));
            assert_eq!(clock.now(), t);
            pin.set(later);
            assert_eq!(clock.now(), later);
            let other = std::thread::spawn(move || MonotonicClock.now() < later)
                .join()
                .expect("the thread");
            assert!(other, "another thread's clock is its own");
        }
        assert!(clock.now() < later, "let go");
    }

    /// Without a suspend, two looks tell the same time slept, to within a look's precision.
    #[test]
    fn the_time_slept_holds_still_while_the_machine_is_awake() {
        let look = || {
            (0..100)
                .find_map(|_| BootClock.slept())
                .expect("a look that tells")
        };
        let first = look();
        std::thread::sleep(Duration::from_millis(20));
        let second = look();

        assert!(first.abs_diff(second) <= PRECISE, "{first:?} {second:?}");
    }
}

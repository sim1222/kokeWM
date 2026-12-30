// SPDX-License-Identifier: GPL-3.0-or-later
//! Waking from a suspend (m2-plan 3.27, O6), without D-Bus.
//!
//! The machine slept when CLOCK_BOOTTIME − CLOCK_MONOTONIC grew: BOOTTIME counts a suspend
//! and MONOTONIC does not ([`WakeDetector`], which a [`SleepClock`] feeds). Each driven head
//! then comes back on its own ([`HeadWake`]): a flip pending across the suspend is waited
//! for [`FLIP_REFRESHES`] refreshes (i915 often completes the commit before it sleeps, and
//! its event only comes late) and abandoned after that; the head is driven again (its color
//! written with link-status Good, which trains a link the suspend left bad again; its
//! CRTC's state read back from KMS; a full frame), and what KMS shows of it is read back a
//! few refreshes later. A bad link, or a CRTC without a mode (0x0), drives it again after a
//! delay that doubles, [`MAX_RETRIES`] times at most. A head that was off as the machine woke
//! is driven by its power-on, whenever that comes; its way back starts there, at the
//! read-back ([`HeadWake::powered_on`]).

use std::time::Duration;

use koke_time::MonoTime;

/// The least growth of the time slept that counts as a suspend. BOOTTIME − MONOTONIC grows
/// only while the machine sleeps; a look reads it to within a millisecond (`BootClock`).
const MIN_SLEEP: Duration = Duration::from_millis(100);
/// How many refreshes a flip pending at the wake is waited for before it is abandoned (the
/// plan's N).
pub(crate) const FLIP_REFRESHES: u32 = 3;
/// How many refreshes after a head is driven again what KMS shows of it is read back: its
/// full frame has been queued and flipped by then.
const READ_BACK_REFRESHES: u32 = 3;
/// How long the frame that lights a head powered on after the wake is waited for before the
/// head is read back all the same: a modeset that trains a slow monitor's link takes a good
/// part of a second.
const LIGHT_LIMIT: Duration = Duration::from_secs(2);
/// The delay before a head that is not back is driven again the first time; it doubles each
/// time after.
const FIRST_RETRY: Duration = Duration::from_millis(250);
/// How many times a head that is not back is driven again before the way back gives up
/// (the delays add up to about 8 s, as long as a monitor takes to wake from a deep sleep).
const MAX_RETRIES: u32 = 5;

/// How long the machine has slept since it booted.
pub(crate) trait SleepClock: std::fmt::Debug {
    /// CLOCK_BOOTTIME − CLOCK_MONOTONIC now; `None` when this look cannot tell it precisely.
    fn slept(&self) -> Option<Duration>;
}

/// Tells a wake from a suspend by the growth of the time slept since the machine booted.
#[derive(Debug, Default)]
pub(crate) struct WakeDetector {
    /// The most the machine was seen to have slept; none before the first look.
    slept: Option<Duration>,
}

impl WakeDetector {
    /// The machine has slept `slept` since it booted: how long it slept since the last look,
    /// if that is a suspend ([`MIN_SLEEP`] or more). The first look only takes the time.
    pub(crate) fn observe(&mut self, slept: Duration) -> Option<Duration> {
        let Some(seen) = self.slept else {
            self.slept = Some(slept);
            return None;
        };
        self.slept = Some(seen.max(slept));
        let grown = slept.saturating_sub(seen);
        (grown >= MIN_SLEEP).then_some(grown)
    }

    /// Whether the next [`observe`](Self::observe) of `slept` would report a suspend; this
    /// look takes nothing.
    pub(crate) fn sees_a_wake(&self, slept: Duration) -> bool {
        self.slept
            .is_some_and(|seen| slept.saturating_sub(seen) >= MIN_SLEEP)
    }
}

/// An independent wake check for work that can run before a backend's display recovery.
#[derive(Debug)]
pub(crate) struct SuspendWatch {
    clock: Box<dyn SleepClock>,
    detector: WakeDetector,
}

impl SuspendWatch {
    pub(crate) fn new(clock: Box<dyn SleepClock>) -> Self {
        let mut watch = Self {
            clock,
            detector: WakeDetector::default(),
        };
        watch.interrupted();
        watch
    }

    pub(crate) fn has_baseline(&self) -> bool {
        self.detector.slept.is_some()
    }

    /// Reports a suspend or the loss of a reliable baseline once.
    pub(crate) fn interrupted(&mut self) -> bool {
        // A preemption between clock reads need not cost the user a grant. If every
        // attempt is imprecise, fail closed until a baseline is known again.
        let Some(slept) = (0..3).find_map(|_| self.clock.slept()) else {
            return self.detector.slept.take().is_some();
        };
        self.detector.observe(slept).is_some()
    }
}

/// One head's way back from a suspend.
#[derive(Debug)]
pub(crate) struct HeadWake {
    refresh: Duration,
    step: Step,
    /// How many times the head was driven again for a read-back that found it not back.
    retries: u32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Step {
    /// Waits for the flip pending at the wake until `until`.
    AwaitFlip { until: MonoTime },
    /// Waits for the flip of the frame that lights the head until `until`.
    AwaitLight { until: MonoTime },
    /// Drives the head again at `at`.
    Drive { at: MonoTime },
    /// Reads back what KMS shows of the head at `at`.
    ReadBack { at: MonoTime },
}

/// What a head's way back asks of the app.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum WakeStep {
    /// The flip pending across the suspend did not come in time: give it up
    /// (`ScanoutChain::abandon_flip`).
    AbandonFlip,
    /// Drive the head again; then [`HeadWake::not_driven`] if it cannot be yet.
    Drive,
    /// Read back what KMS shows of the head, and tell [`HeadWake::read_back`].
    ReadBack,
}

/// What a read-back made of a head's way back.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The head is back, after `retries` drives again.
    Back { retries: u32 },
    /// The head is not back: it is driven again at `at`, the `retry`th time.
    Retry { retry: u32, at: MonoTime },
    /// The head is still not back after [`MAX_RETRIES`] drives again: the way back ends.
    GaveUp,
}

impl HeadWake {
    /// The way back of a head refreshing every `refresh` that woke at `now`, with a flip
    /// pending or not.
    pub(crate) fn new(flip_pending: bool, refresh: Duration, now: MonoTime) -> Self {
        let step = if flip_pending {
            Step::AwaitFlip {
                until: after(now, refresh.saturating_mul(FLIP_REFRESHES)),
            }
        } else {
            Step::Drive { at: now }
        };
        Self {
            refresh,
            step,
            retries: 0,
        }
    }

    /// The way back of a head refreshing every `refresh` that was off as the machine woke and
    /// was powered on at `now`. The power-on drives it in full, so it is only read back, once
    /// the frame that lights it is shown: its link is trained by then.
    pub(crate) fn powered_on(refresh: Duration, now: MonoTime) -> Self {
        Self {
            refresh,
            step: Step::AwaitLight {
                until: after(now, LIGHT_LIMIT),
            },
            retries: 0,
        }
    }

    /// When the next step is due.
    pub(crate) fn deadline(&self) -> MonoTime {
        match self.step {
            Step::AwaitFlip { until } | Step::AwaitLight { until } => until,
            Step::Drive { at } | Step::ReadBack { at } => at,
        }
    }

    /// A flip of the head came: after the one pending at the wake the head is driven at
    /// once; after the one that lights it, it is read back a few refreshes later.
    pub(crate) fn flipped(&mut self, now: MonoTime) {
        match self.step {
            Step::AwaitFlip { .. } => self.step = Step::Drive { at: now },
            Step::AwaitLight { .. } => self.step = self.read_back_after(now),
            Step::Drive { .. } | Step::ReadBack { .. } => {}
        }
    }

    /// The read-back of a head whose frame was asked, or shown, at `now`.
    fn read_back_after(&self, now: MonoTime) -> Step {
        Step::ReadBack {
            at: after(now, self.refresh.saturating_mul(READ_BACK_REFRESHES)),
        }
    }

    /// The step due at `now`, if one is. A step asks once: the next one follows (the head
    /// driven again after a flip given up, read back after it is driven), except a
    /// read-back, which waits for [`read_back`](Self::read_back).
    pub(crate) fn due(&mut self, now: MonoTime) -> Option<WakeStep> {
        if now < self.deadline() {
            return None;
        }
        match self.step {
            Step::AwaitFlip { .. } => {
                self.step = Step::Drive { at: now };
                Some(WakeStep::AbandonFlip)
            }
            Step::Drive { .. } => {
                self.step = self.read_back_after(now);
                Some(WakeStep::Drive)
            }
            Step::AwaitLight { .. } | Step::ReadBack { .. } => Some(WakeStep::ReadBack),
        }
    }

    /// The head could not be driven again at `now` (a flip is pending, a color switch holds
    /// it): it is tried a refresh later.
    pub(crate) fn not_driven(&mut self, now: MonoTime) {
        self.step = Step::Drive {
            at: after(now, self.refresh),
        };
    }

    /// What KMS shows of the head at `now` is `back` (a good link, a CRTC with a mode) or
    /// not: the way back ends, or drives the head again later.
    pub(crate) fn read_back(&mut self, back: bool, now: MonoTime) -> Verdict {
        if back {
            return Verdict::Back {
                retries: self.retries,
            };
        }
        if self.retries >= MAX_RETRIES {
            return Verdict::GaveUp;
        }
        let at = after(now, FIRST_RETRY.saturating_mul(1 << self.retries));
        self.retries += 1;
        self.step = Step::Drive { at };
        Verdict::Retry {
            retry: self.retries,
            at,
        }
    }
}

/// `d` after `now`; `now` should that not be a time.
fn after(now: MonoTime, d: Duration) -> MonoTime {
    now.checked_add(d).unwrap_or(now)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use koke_time::MonoTime;

    use super::{
        FIRST_RETRY, FLIP_REFRESHES, HeadWake, LIGHT_LIMIT, MAX_RETRIES, MIN_SLEEP,
        READ_BACK_REFRESHES, Verdict, WakeDetector, WakeStep,
    };

    const REFRESH: Duration = Duration::from_micros(16_667);
    /// When the heads of the tests woke.
    const WOKE: Duration = Duration::from_millis(100);
    const NS: Duration = Duration::from_nanos(1);

    /// The time `d` after the origin.
    fn t(d: Duration) -> MonoTime {
        MonoTime::from_since_origin(d)
    }

    fn refreshes(n: u32) -> Duration {
        REFRESH * n
    }

    #[test]
    fn the_first_look_takes_the_time_slept_and_reports_no_wake() {
        let mut detector = WakeDetector::default();

        assert_eq!(detector.observe(Duration::from_secs(3600)), None);
        assert_eq!(detector.observe(Duration::from_secs(3600)), None);
    }

    #[test]
    fn a_growth_of_the_time_slept_is_a_wake_of_that_length() {
        let mut detector = WakeDetector::default();
        detector.observe(Duration::from_secs(10));

        let slept = detector.observe(Duration::from_secs(30));

        assert_eq!(slept, Some(Duration::from_secs(20)));
        assert_eq!(
            detector.observe(Duration::from_secs(30)),
            None,
            "reported once"
        );
    }

    /// What happens before the iteration's end looks (a flip alarm) may ask whether the
    /// machine slept since the last look: the answer is the next look's, and takes nothing.
    #[test]
    fn a_wake_is_told_before_it_is_observed_without_taking_it() {
        let mut detector = WakeDetector::default();
        assert!(
            !detector.sees_a_wake(Duration::from_secs(30)),
            "no look yet"
        );
        detector.observe(Duration::from_secs(10));

        assert!(!detector.sees_a_wake(Duration::from_secs(10) + MIN_SLEEP - NS));
        assert!(detector.sees_a_wake(Duration::from_secs(30)));
        assert!(detector.sees_a_wake(Duration::from_secs(30)), "not taken");
        assert_eq!(
            detector.observe(Duration::from_secs(30)),
            Some(Duration::from_secs(20))
        );
        assert!(!detector.sees_a_wake(Duration::from_secs(30)), "seen");
    }

    /// A look reads the clocks to within a millisecond: a growth below `MIN_SLEEP` is no
    /// suspend, and is not added up into one; a look that reads less never counts.
    #[test]
    fn growths_below_the_least_sleep_and_shrinks_are_no_wake() {
        let mut detector = WakeDetector::default();
        let base = Duration::from_secs(10);
        detector.observe(base);
        let below = MIN_SLEEP - Duration::from_millis(1);

        assert_eq!(detector.observe(base + below), None);
        assert_eq!(detector.observe(base), None, "a shrink");
        assert_eq!(
            detector.observe(base + below * 2),
            None,
            "the growth since the most seen"
        );
        assert_eq!(
            detector.observe(base + below * 2 + MIN_SLEEP),
            Some(MIN_SLEEP)
        );
    }

    /// m2-plan 3.27: without a flip pending, the head is driven again at once, and read back
    /// a few refreshes later.
    #[test]
    fn a_head_without_a_pending_flip_is_driven_at_once_then_read_back() {
        let mut wake = HeadWake::new(false, REFRESH, t(WOKE));

        assert_eq!(wake.due(t(WOKE)), Some(WakeStep::Drive));
        assert_eq!(wake.due(t(WOKE)), None, "asked once");
        let read_at = WOKE + refreshes(READ_BACK_REFRESHES);
        assert_eq!(wake.deadline(), t(read_at));
        assert_eq!(wake.due(t(read_at - NS)), None);
        assert_eq!(wake.due(t(read_at)), Some(WakeStep::ReadBack));
        assert_eq!(
            wake.read_back(true, t(read_at)),
            Verdict::Back { retries: 0 }
        );
    }

    /// m2-plan 3.27: the flip pending at the wake is waited for N refreshes; when it comes
    /// late (within them), it is not abandoned and the head is driven at once.
    #[test]
    fn a_late_flip_within_n_refreshes_is_not_abandoned() {
        let mut wake = HeadWake::new(true, REFRESH, t(WOKE));
        assert_eq!(wake.deadline(), t(WOKE + refreshes(FLIP_REFRESHES)));
        let late = WOKE + refreshes(2);
        assert_eq!(wake.due(t(late)), None);

        wake.flipped(t(late));

        assert_eq!(wake.due(t(late)), Some(WakeStep::Drive), "no abandon");
    }

    /// m2-plan 3.27: a flip whose event does not come within N refreshes is abandoned, then
    /// the head is driven again.
    #[test]
    fn a_flip_that_does_not_come_is_abandoned_after_n_refreshes() {
        let mut wake = HeadWake::new(true, REFRESH, t(WOKE));
        let until = WOKE + refreshes(FLIP_REFRESHES);

        assert_eq!(wake.due(t(until - NS)), None);
        assert_eq!(wake.due(t(until)), Some(WakeStep::AbandonFlip));
        assert_eq!(wake.due(t(until)), Some(WakeStep::Drive));
        wake.flipped(t(until));
        assert_eq!(
            wake.due(t(until)),
            None,
            "a flip after the drive changes nothing"
        );
    }

    /// A head that cannot be driven yet (a flip pending, a color switch) is tried a refresh
    /// later; that is no retry.
    #[test]
    fn a_head_not_driven_yet_is_tried_a_refresh_later() {
        let mut wake = HeadWake::new(false, REFRESH, t(WOKE));
        assert_eq!(wake.due(t(WOKE)), Some(WakeStep::Drive));

        wake.not_driven(t(WOKE));

        assert_eq!(wake.deadline(), t(WOKE + REFRESH));
        assert_eq!(wake.due(t(WOKE + REFRESH)), Some(WakeStep::Drive));
        let read_at = WOKE + REFRESH + refreshes(READ_BACK_REFRESHES);
        assert_eq!(wake.due(t(read_at)), Some(WakeStep::ReadBack));
        assert_eq!(
            wake.read_back(true, t(read_at)),
            Verdict::Back { retries: 0 }
        );
    }

    /// m2-plan O6: a head not back (link-status BAD, a CRTC without a mode) is driven again
    /// after a delay that doubles, and comes back on a later read-back.
    #[test]
    fn a_head_not_back_is_driven_again_after_a_doubling_delay() {
        let mut wake = HeadWake::new(false, REFRESH, t(WOKE));
        let mut now = WOKE;
        assert_eq!(wake.due(t(now)), Some(WakeStep::Drive));
        for retry in 1..=3 {
            now += refreshes(READ_BACK_REFRESHES);
            assert_eq!(wake.due(t(now)), Some(WakeStep::ReadBack));

            let verdict = wake.read_back(false, t(now));

            let delay = FIRST_RETRY * 2_u32.pow(retry - 1);
            assert_eq!(
                verdict,
                Verdict::Retry {
                    retry,
                    at: t(now + delay)
                }
            );
            assert_eq!(wake.due(t(now + delay - NS)), None);
            now += delay;
            assert_eq!(wake.due(t(now)), Some(WakeStep::Drive));
        }
        now += refreshes(READ_BACK_REFRESHES);
        assert_eq!(wake.due(t(now)), Some(WakeStep::ReadBack));
        assert_eq!(wake.read_back(true, t(now)), Verdict::Back { retries: 3 });
    }

    /// A head that was off as the machine woke is driven by its power-on: it is not driven
    /// again, but read back a few refreshes after the frame that lights it is on the screen
    /// (its link is trained by then, however long that took).
    #[test]
    fn a_head_powered_on_after_the_wake_is_read_back_once_its_frame_is_shown() {
        let mut wake = HeadWake::powered_on(REFRESH, t(WOKE));
        let lit = WOKE + refreshes(40);
        assert!(lit < WOKE + LIGHT_LIMIT);
        assert_eq!(wake.due(t(lit)), None, "its frame is not shown yet");

        wake.flipped(t(lit));

        let read_at = lit + refreshes(READ_BACK_REFRESHES);
        assert_eq!(wake.deadline(), t(read_at));
        assert_eq!(wake.due(t(read_at - NS)), None);
        wake.flipped(t(read_at - NS));
        assert_eq!(wake.deadline(), t(read_at), "a later flip changes nothing");
        assert_eq!(wake.due(t(read_at)), Some(WakeStep::ReadBack));
        assert_eq!(
            wake.read_back(true, t(read_at)),
            Verdict::Back { retries: 0 }
        );
    }

    /// A head powered on after the wake that is not back (its link did not train) is driven
    /// again as one that was on through the suspend; one whose frame is never shown is read
    /// back at the limit.
    #[test]
    fn a_head_powered_on_after_the_wake_that_is_not_back_is_driven_again() {
        let mut wake = HeadWake::powered_on(REFRESH, t(WOKE));
        let limit = WOKE + LIGHT_LIMIT;
        assert_eq!(wake.deadline(), t(limit));
        assert_eq!(wake.due(t(limit - NS)), None);
        assert_eq!(wake.due(t(limit)), Some(WakeStep::ReadBack));

        let retry_at = limit + FIRST_RETRY;
        assert_eq!(
            wake.read_back(false, t(limit)),
            Verdict::Retry {
                retry: 1,
                at: t(retry_at)
            }
        );
        assert_eq!(wake.due(t(retry_at)), Some(WakeStep::Drive));
        let read_at = retry_at + refreshes(READ_BACK_REFRESHES);
        assert_eq!(wake.due(t(read_at)), Some(WakeStep::ReadBack));
        assert_eq!(
            wake.read_back(true, t(read_at)),
            Verdict::Back { retries: 1 }
        );
    }

    /// The way back ends once the head is still not back after the last retry.
    #[test]
    fn the_way_back_gives_up_after_the_last_retry() {
        let mut wake = HeadWake::new(false, REFRESH, t(WOKE));
        let mut now = t(WOKE);
        let mut verdicts = Vec::new();
        for _ in 0..=MAX_RETRIES {
            assert_eq!(wake.due(now), Some(WakeStep::Drive));
            now = t(now.since_origin() + refreshes(READ_BACK_REFRESHES));
            assert_eq!(wake.due(now), Some(WakeStep::ReadBack));
            let verdict = wake.read_back(false, now);
            verdicts.push(verdict);
            if let Verdict::Retry { at, .. } = verdict {
                now = at;
            }
        }

        assert_eq!(verdicts.last(), Some(&Verdict::GaveUp));
        assert_eq!(
            verdicts
                .iter()
                .filter(|v| matches!(v, Verdict::Retry { .. }))
                .count(),
            usize::try_from(MAX_RETRIES).expect("a small count")
        );
    }

    #[test]
    fn losing_the_sleep_baseline_interrupts_once_and_recovery_does_not() {
        let clock = crate::testkit::fake_sleep::FakeSleep::default();
        let mut watch = super::SuspendWatch::new(Box::new(clock.clone()));
        clock.miss_samples(2);
        assert!(!watch.interrupted());
        clock.miss_samples(6);
        assert!(watch.interrupted());
        assert!(!watch.interrupted());
        clock.sleep(Duration::from_secs(1));
        assert!(!watch.interrupted());
        clock.sleep(Duration::from_secs(1));
        assert!(watch.interrupted());
    }
}

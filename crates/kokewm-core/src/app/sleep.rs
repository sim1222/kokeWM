// SPDX-License-Identifier: GPL-3.0-or-later
//! The machine's sleep, as logind announces it (m3-plan R3, 3 の 41; ADR-024, the logind
//! part). Before the machine sleeps, the session is locked if `[lock]` says so
//! (`app::locker`), then the outputs that are on are powered off. The machine waits meanwhile
//! (logind's delay inhibitor, a [`SleepDelay`]), in two parts ([`Part`]):
//!
//! 1. for the lock screen to be on every lit output ([`State::lock_presented`]), so that the
//!    first thing the outputs show after the wake is the lock screen;
//! 2. for the outputs: until the backend reports that every one is off and no flip is pending
//!    ([`State::settle_sleep`]).
//!
//! Each part has a limit, and both together stay below what logind waits at most
//! ([`Budget`]): the loop calls [`State::follow_sleep`] when one passes. A lock screen that is
//! not up in time is a WARN, and the machine sleeps all the same: kokeWM never keeps it awake
//! for a locker that fails.
//!
//! After the wake the same heads are let on again, though their outputs may have been made anew
//! meanwhile: the asks say why (`PowerAsk::SleepOff` and `Resume`), so that the wake undoes
//! only the sleep's off (m6-plan 3.24). No flip is then pending across the suspend, and each
//! output comes back by its power-on (a full frame in a modeset), after which the TTY reads
//! back whether it did (`app::wake`). Between the announcement and the wake the user's input
//! does not power them on ([`State::sleep_holds_input`]; at most [`INPUT_HOLD`]).
//!
//! logind may never tell of the wake (it went away while the machine slept). The outputs are
//! then let on by the first sign that the session is used again ([`State::sleep_is_over`]):
//! the backend's own look-out for a wake (the time slept) or a VT switch back, at once, and
//! input or an output-power client's on once [`INPUT_HOLD`] has passed. kokectl's on lets on
//! the outputs it names ([`State::explicit_asks`]). None of them ends a sleep that still
//! waits for the session.
//!
//! The backend's look-out is also the way back when kokeWM hears nothing of a sleep (no
//! logind, `[power] logind = false`).

#[cfg(all(test, feature = "testkit"))]
mod tests;

use std::collections::BTreeSet;
use std::time::Duration;

use koke_dbus::logind::SleepDelay;
use koke_time::{Clock, MonoTime};

use super::input_capture::CaptureEnd;
use super::power::PowerAsk;
use super::{State, input};
use crate::output::configure::HeadId;

/// How long the machine waits for the outputs at most: well under logind's default
/// `InhibitDelayMaxSec` (5 s), well over a flip and a CRTC's power-off (a few refreshes).
const SETTLE_LIMIT: Duration = Duration::from_secs(2);

/// How long the machine waits for the lock screen at most, however long logind would wait: a
/// locker that is not up by then will not be.
const LOCK_LIMIT: Duration = Duration::from_secs(10);

/// How often a wait for the lock screen looks whether it is up, besides at the loop's own
/// iterations: a frame that changes nothing on the screen is reported at an iteration's end,
/// with no event after it.
const LOCK_LOOK: Duration = Duration::from_millis(50);

/// How long after the outputs were asked off for a sleep the user's input leaves them off,
/// unless the sleep is known to be over first: the release of the key that asked for it, or
/// a palm on the touchpad as the lid closes, comes while the machine goes down. The monotonic
/// clock stands still while the machine sleeps, so this bounds only the time awake: it
/// matters when neither logind nor another sign ([`State::sleep_is_over`]) tells of the wake.
pub(crate) const INPUT_HOLD: Duration = Duration::from_secs(10);

/// The sleep the session is got ready for.
#[derive(Debug, Default)]
pub(crate) struct SleepState {
    /// The delay held until the session is ready.
    waiting: Option<Waiting>,
    /// The heads whose outputs were powered off for the sleep, to power on after it. Kept by
    /// head, not by output: an output made anew meanwhile (its monitor began or ended to
    /// mirror, changed its mode, was leased) is a new one on the same head, as dark as the one
    /// before it (the backend's wishes keep its monitor's reasons).
    powered_off: BTreeSet<HeadId>,
    /// When the latest sleep was announced, then when the outputs were asked off for it, until
    /// logind tells of the wake or a sign does ([`State::sleep_is_over`]).
    announced_at: Option<MonoTime>,
}

/// What a sleep waits for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Part {
    /// The lock screen on every lit output.
    Lock,
    /// The outputs off.
    Outputs,
}

/// A sleep that waits for the session.
#[derive(Debug)]
struct Waiting {
    delay: SleepDelay,
    /// When logind announced it.
    since: MonoTime,
    part: Part,
    /// When its part gives up, after `since`.
    until: Duration,
    /// When all of it gives up, after `since`.
    whole: Duration,
}

/// How long a sleep is held back at most, counted from its announcement.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Budget {
    /// Until the lock screen is up: what is left then is enough for the outputs.
    lock: Duration,
    /// Until the outputs are off too: a tenth below what logind waits, which counts from
    /// before the announcement reaches the main loop.
    whole: Duration,
}

impl Budget {
    /// The budget under a logind that waits `longest`.
    fn of(longest: Duration) -> Self {
        let whole = longest - longest / 10;
        let outputs = SETTLE_LIMIT.min(whole / 2);
        Self {
            lock: LOCK_LIMIT.min(whole - outputs),
            whole,
        }
    }
}

impl State {
    /// logind announced a sleep: the session is locked for it if `[lock]` says so, then the
    /// outputs that are on are asked off (the loop carries it out). `delay` is held until the
    /// lock screen is up and the backend reports the outputs settled, or their limits pass
    /// ([`Self::follow_sleep`]). A delay that holds nothing waits for no lock: the locker
    /// starts, and the outputs go off at once.
    pub(crate) fn prepare_for_sleep(&mut self, delay: SleepDelay) {
        self.agent_display_failed();
        self.end_capture(CaptureEnd::Interrupted);
        input::forget_contacts(self);
        let now = self.clock.now();
        if !delay.holds()
            && self
                .sleep
                .waiting
                .as_ref()
                .is_some_and(|waiting| waiting.delay.holds())
        {
            tracing::debug!("the sleep is announced again while it waits: it goes on waiting");
            return;
        }
        let budget = Budget::of(delay.longest());
        let locks = self.lock_before_sleep() && delay.holds();
        self.sleep.announced_at = Some(now);
        self.sleep.waiting = Some(Waiting {
            delay,
            since: now,
            part: Part::Lock,
            until: budget.lock,
            whole: budget.whole,
        });
        if locks {
            tracing::info!(limit = ?budget.lock, "the machine's sleep waits for the lock screen");
        } else {
            self.outputs_off_for_sleep(now);
        }
    }

    /// Asks the outputs that are on off for the sleep, the last thing it waits for.
    fn outputs_off_for_sleep(&mut self, now: MonoTime) {
        self.sleep.announced_at = Some(now);
        if let Some(waiting) = &mut self.sleep.waiting {
            waiting.part = Part::Outputs;
            let passed = now.saturating_duration_since(waiting.since);
            waiting.until = passed.saturating_add(SETTLE_LIMIT).min(waiting.whole);
        }
        let asked = self.ask_every_output(PowerAsk::SleepOff);
        self.sleep.powered_off.extend(asked);
        tracing::info!(
            outputs = self.sleep.powered_off.len(),
            "the outputs are powered off before the machine sleeps"
        );
    }

    /// Whether the user's input at `now` is to leave the outputs off (`app::power`): they
    /// were asked off for a sleep less than [`INPUT_HOLD`] ago, or the sleep still waits for
    /// the lock, and nothing has told of the wake.
    pub(crate) fn sleep_holds_input(&self, now: MonoTime) -> bool {
        self.sleep
            .announced_at
            .is_some_and(|at| now.saturating_duration_since(at) < INPUT_HOLD)
    }

    /// Whether the outputs are off for a sleep nothing told the end of.
    pub(super) fn is_asleep(&self) -> bool {
        self.sleep.announced_at.is_some() && !self.waits_for(Part::Lock)
    }

    /// Whether the machine still waits for the session to be ready for its sleep.
    pub(super) fn sleep_is_pending(&self) -> bool {
        self.sleep.waiting.is_some()
    }

    /// Whether a delay of the machine's sleep waits for the backend's outputs.
    pub(crate) fn sleep_waits(&self) -> bool {
        self.waits_for(Part::Outputs)
    }

    fn waits_for(&self, part: Part) -> bool {
        self.sleep
            .waiting
            .as_ref()
            .is_some_and(|waiting| waiting.part == part)
    }

    /// The backend's report, after it carried out the outputs' power: `settled` when no
    /// output is still turning off and no flip is pending. The machine may sleep then.
    pub(crate) fn settle_sleep(&mut self, settled: bool) {
        if settled
            && self.sleep_waits()
            && let Some(waiting) = self.sleep.waiting.take()
        {
            tracing::info!("the outputs are ready: the machine may sleep");
            waiting.delay.release();
        }
    }

    /// Follows the sleep that waits, at `now`: the outputs go off once the lock screen is up,
    /// or once its limit passed (a WARN); the machine may sleep once the outputs' limit passed,
    /// ready or not (a WARN). Returns when to call this again at the latest.
    pub(crate) fn follow_sleep(&mut self, now: MonoTime) -> Option<MonoTime> {
        if self.waits_for(Part::Lock) {
            if self.lock_presented() {
                tracing::info!("the lock screen is up: the outputs may go off");
                self.outputs_off_for_sleep(now);
            } else if self.sleep_limit_passed(now) {
                tracing::warn!(
                    locked = self.session_locked(),
                    "the lock screen was not up in time: the machine sleeps anyway"
                );
                self.outputs_off_for_sleep(now);
            } else if !self.lock_before_sleep() {
                // Asked for again at each look, since the locker may have died; not any more
                // once the configuration changed.
                self.outputs_off_for_sleep(now);
            }
        }
        if self.sleep_waits() && self.sleep_limit_passed(now) {
            tracing::warn!("the outputs were not ready in time: the machine sleeps anyway");
            if let Some(waiting) = self.sleep.waiting.take() {
                waiting.delay.release();
            }
        }
        let waiting = self.sleep.waiting.as_ref()?;
        let limit = waiting.since.checked_add(waiting.until);
        match waiting.part {
            Part::Lock => [limit, now.checked_add(LOCK_LOOK)]
                .into_iter()
                .flatten()
                .min(),
            Part::Outputs => limit,
        }
    }

    fn sleep_limit_passed(&self, now: MonoTime) -> bool {
        self.sleep
            .waiting
            .as_ref()
            .is_some_and(|waiting| now.saturating_duration_since(waiting.since) >= waiting.until)
    }

    /// The locker could not be started: a sleep that waits for the lock screen goes on to the
    /// outputs (a WARN).
    pub(super) fn sleep_without_lock(&mut self, now: MonoTime) {
        if self.waits_for(Part::Lock) {
            tracing::warn!("the session's locker did not start: the machine sleeps without it");
            self.outputs_off_for_sleep(now);
        }
    }

    /// logind told of the wake: a delay still held is released (whatever it waited for no
    /// longer matters), and the sleep is over.
    pub(crate) fn resumed_from_sleep(&mut self) {
        self.sleep.waiting = None;
        // One that landed after the announcement.
        input::forget_contacts(self);
        self.sleep_is_over("logind");
    }

    /// `sign` tells that the session is used again after a sleep, though logind may not have
    /// told of the wake: unless the machine still waits to sleep, the user's input wakes the
    /// outputs again, and the heads powered off for the sleep are let on again, whatever became
    /// of their outputs (`PowerAsk::Resume`: one also held off for another reason stays off).
    /// Nothing but [`Self::call_for_light`] without a sleep, or once another sign ended it.
    pub(crate) fn sleep_is_over(&mut self, sign: &str) {
        if self.sleep_is_pending() {
            return;
        }
        self.call_for_light();
        let announced = self.sleep.announced_at.take().is_some();
        let powered_off = std::mem::take(&mut self.sleep.powered_off);
        if !announced && powered_off.is_empty() {
            return;
        }
        tracing::info!(
            sign,
            outputs = powered_off.len(),
            "the machine's sleep is over: the outputs are powered on again"
        );
        for head in powered_off {
            self.request_head_power(head, PowerAsk::Resume);
        }
    }
}

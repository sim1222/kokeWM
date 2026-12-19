// SPDX-License-Identifier: GPL-3.0-or-later
//! Who answers the frame callbacks of the clients' surfaces and lets go of the commits held
//! for their timing, and when (m2-plan 3.32, 4.5, B1, F3).
//!
//! - A surface is paced by its primary output while it shows there and that output's frames
//!   come: the output's frames (its clock's `send_client_frames`) answer it, at most once per
//!   half its refresh (`koke_timing::callback_due`), and no other output's frames do. A
//!   surface on two outputs gets the callbacks of one, not of both.
//! - A window's surfaces (its subsurfaces and popups) have the window's output
//!   (`State::window_output`), and show there while the window is shown and overlaps it.
//!   The cursor surface and a drag's icon have the output the pointer is on, while they are
//!   drawn. A lock surface has its own output (`app::lock`), and shows there; so does a
//!   layer surface and its popups (`app::layers`), and an input method's popup while it
//!   shows (the output it is placed on: `app::ime::popup`).
//! - What no output paces (a surface shown nowhere, one without an output, one whose output
//!   stopped: off, or the session paused, or went) the fallback timer answers, about once a
//!   second (`koke_timing::FallbackTimer`), unless its window is captured: then the capture's
//!   clock answers it at the capture's interval (its output's refresh, 60 Hz without one;
//!   ADR-010 decision 6), until the capture stops (m3-plan 3 の 12).
//! - An orphaned subsurface (its wl_subsurface destroyed, its wl_surface kept) and its own
//!   subsurfaces show nowhere: the fallback answers them, until it is a subsurface again or
//!   gone (judgment-log 135, F6, 135.7), from the first commit of its tree that asks something
//!   (made, even if Smithay holds it back, or applied), or else from the idle maintenance,
//!   about once a second ([`State::pace_waiting_orphans`]). A wl_subsurface destroyed with
//!   nothing pending runs no commit handler, so the maintenance hands what waits from before
//!   to the fallback: a frame callback or presentation feedback of an applied commit (also
//!   one the fallback was to answer before, its output off: W7C-R2-1), a commit held back (a
//!   fifo barrier, a commit timer), a surface made a subsurface in an orphan's tree (M8 R's
//!   C6-5b, W7's G1c-fc-c-1). No other pacer walks the orphans' trees. A commit in a tree the
//!   fallback already paces gives its own surface its pacer, not the whole tree's (W7C-R2-3).
//!   One made a synchronized subsurface again takes its new tree's pacer at its own commit,
//!   which applies before its root's (W7C-R2-2).
//! - A surface without content (no buffer: a window not mapped yet, a layer surface before
//!   its first buffer) shows nothing, nor do the surfaces below it: what paces them lets go of
//!   their held commits alone (a synchronized subsurface's commit, which Smithay holds with
//!   its parent's, among them), and their frame callbacks wait for their content (GX-02,
//!   judgment-log J-11938; W6C-2). The presentation feedback of a commit that leaves a surface
//!   without content is discarded at once (`app::presentation`).
//!
//! The commits Smithay holds back (wp_fifo_v1, wp_commit_timer_v1) go when what paces their
//! surface lets them: a fifo barrier clears at its primary output's first frame after the
//! redraw that latched the content that set it (`output_redrawn` latches it, and hands the
//! presentation feedback of what the output paces to `app::presentation`); a commit timer's
//! commits go at the output's frames whose next flip is not before their time: the target
//! its clock gives the frame after (ADR-006's M5a addendum, 9), a refresh later where it
//! tells none. The fallback and a capture's clock clear both at their ticks, and discard the
//! presentation feedback (no output shows what they pace); an output's frames clear the
//! barrier of a surface without content, which no redraw latches. Each
//! that lets a commit go tries its client's held commits again (`blocker_cleared`), as every
//! blocker's source does. A redraw lets nothing go: the commits it would let go would change
//! the scene it is drawing.
//!
//! What paces a surface is kept in its data map (it goes with the surface). A commit that
//! asks something of it (a frame callback, a timestamp, for the fallback also a fifo barrier
//! or presentation feedback) wakes what paces its surface: the output's clock through the
//! redraw requests, or the fallback timer, whose deadline the loop arms. A surface whose
//! pacer changes while it waits is handed to the new one, so that nothing waits for a clock
//! that does not know of it; so is one whose captured window's clock went with its capture
//! or was made anew at another interval (G1c-fc-c-2).

#[cfg(all(test, feature = "testkit"))]
mod barrier_tests;
#[cfg(all(test, feature = "testkit"))]
mod tests;
#[cfg(all(test, feature = "testkit"))]
mod unmapped_tests;

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use koke_time::{Clock, MonoTime};
use koke_timing::{ClockActions, ClockEvent, FallbackTimer, FrameClock, callback_due};
use smithay::backend::renderer::element::Id;
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::desktop::utils::with_surfaces_surface_tree;
use smithay::desktop::{PopupManager, Window};
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource, Weak};
use smithay::utils::{Monotonic, Time};
use smithay::wayland::commit_timing::{
    CommitTimerBarrierStateUserData, CommitTimerStateUserData, Timestamp,
};
use smithay::wayland::compositor::{
    Barrier, CompositorHandler, SUBSURFACE_ROLE, SurfaceAttributes, SurfaceData, TraversalAction,
    add_pre_commit_hook, get_children, get_parent, get_role, is_sync_subsurface, with_states,
    with_surface_tree_downward,
};
use smithay::wayland::fifo::FifoBarrierCachedState;
use smithay::wayland::presentation::PresentationFeedbackCachedState;

use super::State;
use super::presentation::{Redraw, take_feedback};
use super::windows::root_surface;
use crate::input::OutputId;
use crate::wm::WindowId;

/// How an output's frames come, as one of them that answers its surfaces tells.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FramePace {
    /// Its refresh: a surface is answered at most once per half of it (`None`: each frame
    /// answers, as the nested host's do, of a rate kokeWM does not know).
    pub(crate) refresh: Option<Duration>,
    /// When its next frame shows, as its clock targets it (ADR-006's M5a addendum, 9): the
    /// commits timed no later go now. Use the current time for deadline-only
    /// release if the next scan is unknown. `None`: a refresh after the frame.
    pub(crate) next_flip: Option<MonoTime>,
}

impl From<Option<Duration>> for FramePace {
    /// Frames of `refresh`, the next a refresh after this one.
    fn from(refresh: Option<Duration>) -> Self {
        Self {
            refresh,
            next_flip: None,
        }
    }
}

/// The fallback timer, the clocks of the captured windows, and the outputs whose frames do
/// not come now.
#[derive(Debug, Default)]
pub(crate) struct FrameCallbacks {
    fallback: FallbackTimer,
    /// When the fallback ticks next, if something waits for it.
    fallback_at: Option<MonoTime>,
    /// The clock of each captured window, which paces it while no output does.
    captures: BTreeMap<WindowId, CaptureClock>,
    /// Outputs that are off, or whose session is paused.
    stopped: BTreeSet<OutputId>,
    /// Latest deadline released in anticipation of each output's next vblank.
    timed_until: BTreeMap<OutputId, Timestamp>,
    /// The orphaned subsurfaces whose trees the fallback paces, by id (those that asked
    /// something since their wl_subsurface went, and those the idle maintenance found); some
    /// may be gone or subsurfaces again until they are forgotten
    /// ([`FrameCallbacks::forget_former_orphans`]).
    orphans: HashMap<ObjectId, Weak<WlSurface>>,
    /// The surfaces that were made subsurfaces, while they live, by id: among them the idle
    /// maintenance finds the orphans ([`State::pace_waiting_orphans`]), and the look for new
    /// orphans those that lost their parent ([`FrameCallbacks::new_orphans`]).
    subsurfaces: HashMap<ObjectId, Followed>,
    /// The order in which the look for new orphans reads `subsurfaces`, in turn; an id whose
    /// surface is gone is dropped when it is read.
    look_order: VecDeque<ObjectId>,
    #[cfg(test)]
    counts: WalkCounts,
}

/// How many of the followed subsurfaces a look for new orphans reads at most
/// ([`FrameCallbacks::new_orphans`], at each take of the redraw requests): a client chooses
/// how many subsurfaces it makes (W7's G1c-fc-adv-1).
const ORPHAN_LOOK_BUDGET: usize = 256;

/// A surface made a subsurface, followed while it lives.
#[derive(Debug)]
struct Followed {
    surface: Weak<WlSurface>,
    /// It had a parent at its last look, or when it was made a subsurface: one that loses it
    /// before its first look, which may come some takes later, is found too.
    parented: bool,
}

impl Followed {
    /// Its surface, if it lives, and whether it lost its parent since its last look (its
    /// wl_subsurface destroyed, or its parent's surface).
    fn look(&mut self) -> Option<(WlSurface, bool)> {
        let surface = self.surface.upgrade().ok()?;
        let parented = get_parent(&surface).is_some();
        let lost = self.parented && !parented;
        self.parented = parented;
        Some((surface, lost))
    }
}

/// What the walks of the subsurfaces and of the orphans' trees cost, counted for the tests.
#[cfg(test)]
#[derive(Debug, Default)]
struct WalkCounts {
    /// Surfaces given their pacer ([`State::repace`]).
    repaces: std::cell::Cell<usize>,
    /// Orphans' trees walked, to give them their pacer or by a pacer's walk.
    orphan_walks: std::cell::Cell<usize>,
    /// Followed subsurfaces read by [`FrameCallbacks::new_orphans`].
    subsurface_reads: std::cell::Cell<usize>,
}

#[cfg(test)]
impl WalkCounts {
    fn add(counter: &std::cell::Cell<usize>, n: usize) {
        counter.set(counter.get() + n);
    }
}

impl FrameCallbacks {
    /// How many of the subsurfaces it reads lost their parent since their last look (their
    /// wl_subsurface destroyed, or their parent's surface). Each call reads the next
    /// [`ORPHAN_LOOK_BUDGET`] of them in turn, so that of N followed, a loss is found within
    /// ceil(N / budget) calls; it forgets those gone.
    pub(super) fn new_orphans(&mut self) -> usize {
        let mut lost = 0;
        for _ in 0..self.look_order.len().min(ORPHAN_LOOK_BUDGET) {
            let Some(id) = self.look_order.pop_front() else {
                break;
            };
            #[cfg(test)]
            WalkCounts::add(&self.counts.subsurface_reads, 1);
            let Some(followed) = self.subsurfaces.get_mut(&id) else {
                continue;
            };
            let Some((_, lost_now)) = followed.look() else {
                self.subsurfaces.remove(&id);
                continue;
            };
            lost += usize::from(lost_now);
            self.look_order.push_back(id);
        }
        lost
    }

    /// Looks at every followed subsurface, as [`Self::new_orphans`] looks at some (the idle
    /// maintenance reads them all): how many lost their parent since their last look, and the
    /// orphans among them.
    fn look_at_all(&mut self) -> (usize, Vec<WlSurface>) {
        let mut lost = 0;
        let mut orphans = Vec::new();
        for followed in self.subsurfaces.values_mut() {
            let Some((surface, lost_now)) = followed.look() else {
                continue;
            };
            lost += usize::from(lost_now);
            if is_orphan(&surface) {
                orphans.push(surface);
            }
        }
        (lost, orphans)
    }

    /// `surface` is destroyed, which asks every output once (`State::redraw_destroyed`): its
    /// subsurfaces lose their parent with it, a loss no look counts again (W7C-R2-7).
    pub(super) fn parent_destroyed(&mut self, surface: &WlSurface) {
        for child in get_children(surface) {
            if let Some(followed) = self.subsurfaces.get_mut(&child.id()) {
                followed.parented = false;
            }
        }
    }

    /// Sets the clock of window `id` while it is captured at `interval` (`None`: it is not):
    /// true if a clock it had went or was made anew, which forgets what waited for it.
    fn set_capture_clock(&mut self, id: WindowId, interval: Option<Duration>) -> bool {
        let Some(interval) = interval else {
            return self.captures.remove(&id).is_some();
        };
        let clock = self
            .captures
            .entry(id)
            .or_insert_with(|| CaptureClock::new(interval));
        let anew = clock.interval != interval;
        if anew {
            *clock = CaptureClock::new(interval);
        }
        anew
    }

    /// Forgets the orphans' trees whose root is gone or a subsurface again.
    fn forget_former_orphans(&mut self) {
        self.orphans
            .retain(|_, orphan| orphan.upgrade().is_ok_and(|orphan| is_orphan(&orphan)));
    }

    /// Forgets the followed subsurfaces that are gone, in the look's order too.
    fn forget_gone_subsurfaces(&mut self) {
        self.subsurfaces
            .retain(|_, followed| followed.surface.upgrade().is_ok());
        let subsurfaces = &self.subsurfaces;
        self.look_order.retain(|id| subsurfaces.contains_key(id));
    }
}

/// The clock of a captured window: ticks at most once per its capture's interval while
/// something waits for it (ADR-010 decision 6).
#[derive(Debug)]
struct CaptureClock {
    timer: FallbackTimer,
    interval: Duration,
    /// When it ticks next, if something waits for it.
    at: Option<MonoTime>,
}

impl CaptureClock {
    /// A clock of `interval` that nothing waits for yet.
    fn new(interval: Duration) -> Self {
        Self {
            timer: FallbackTimer::new(interval),
            interval,
            at: None,
        }
    }
}

/// What paces a surface, in its data map.
#[derive(Debug, Default)]
struct SurfacePacing(Mutex<Pacing>);

#[derive(Copy, Clone, Debug, Default)]
struct Pacing {
    /// Its primary output.
    primary: Option<OutputId>,
    /// It shows on its primary output.
    visible: bool,
    /// Its window, while that is captured.
    captured: Option<WindowId>,
    /// When its frame callbacks were last answered.
    last: Option<MonoTime>,
}

/// Who answers a surface's frame callbacks.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Pacer {
    Output(OutputId),
    /// A captured window's clock.
    Capture(WindowId),
    Fallback,
}

impl Pacer {
    /// Whether no output shows what it paces: it clears the fifo barriers it did not latch
    /// and discards the presentation feedback.
    fn shows_nothing(self) -> bool {
        matches!(self, Self::Capture(_) | Self::Fallback)
    }
}

/// The fifo barrier of a surface's content that an output's redraw latched, in its data
/// map until its output's next frame clears it.
#[derive(Debug, Default)]
struct LatchedBarrier(Mutex<Option<Barrier>>);

/// What a surface waits for from what paces it.
#[derive(Copy, Clone, Debug, Default)]
struct Asks {
    /// Frame callbacks.
    callbacks: bool,
    /// Commits held for their time, or a timestamp for the commit being made.
    timed: bool,
    /// The fifo barrier of its content, not latched yet.
    barrier: bool,
    /// A fifo barrier a redraw latched.
    latched: bool,
    /// Presentation feedback.
    feedback: bool,
    /// It, or a surface above it, has no content: no redraw latches its barrier.
    unmapped: bool,
}

impl Asks {
    /// What the surface of `states` asks, counted as unmapped if it has no content (the
    /// callers that know the surfaces above it count those too).
    fn of(states: &SurfaceData) -> Self {
        let timed = states
            .data_map
            .get::<CommitTimerBarrierStateUserData>()
            .is_some_and(|timers| {
                let timers = timers.lock().unwrap_or_else(PoisonError::into_inner);
                timers.next_deadline().is_some()
            })
            || states
                .data_map
                .get::<CommitTimerStateUserData>()
                .is_some_and(|timer| timer.borrow().timestamp.is_some());
        let barrier = states
            .cached_state
            .get::<FifoBarrierCachedState>()
            .current()
            .barrier
            .as_ref()
            .is_some_and(|barrier| !barrier.is_signaled());
        let feedback = !states
            .cached_state
            .get::<PresentationFeedbackCachedState>()
            .current()
            .callbacks
            .is_empty();
        let latched = states
            .data_map
            .get::<LatchedBarrier>()
            .is_some_and(|latched| {
                latched
                    .0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_some()
            });
        Self {
            callbacks: has_frame_callbacks(states),
            timed,
            barrier,
            latched,
            feedback,
            unmapped: is_unmapped(states),
        }
    }

    /// Whether `pacer` has something to do for the surface: an output's frames answer its
    /// frame callbacks and let its timed commits and latched barrier go (its redraws latch
    /// the barrier and take the feedback), and the barrier of a surface without content or
    /// below one; the fallback does it all.
    fn of_pacer(self, pacer: Pacer) -> bool {
        let of_frames = self.callbacks || self.timed || self.latched;
        if pacer.shows_nothing() {
            of_frames || self.barrier || self.feedback
        } else {
            of_frames || (self.unmapped && self.barrier)
        }
    }
}

/// What a pacer's frame did.
#[derive(Debug, Default)]
struct Answered {
    /// Some of its surfaces still wait: answered too recently, or holding commits whose
    /// time has not come.
    waiting: bool,
    retry_at: Option<MonoTime>,
    next_timed: Option<MonoTime>,
    timed_until: Option<Timestamp>,
    /// The clients whose held commits it let go.
    cleared: Vec<Client>,
}

/// Pending requests, including the next safe retry for rate-limited callbacks.
pub(super) struct CallbackWait {
    pub(super) retry_at: Option<MonoTime>,
}

impl State {
    /// A composited frame can include early-released content from any paced surface.
    pub(super) fn immediate_blocked(&self, id: OutputId, now: MonoTime) -> bool {
        self.frame_callbacks
            .timed_until
            .get(&id)
            .is_some_and(|&deadline| {
                deadline > Timestamp::from(Time::<Monotonic>::from(now.since_origin()))
            })
    }

    /// Answers what a frame of output `id` at `now`, whose frames come as `pace` tells, is
    /// due to: the frame callbacks of the surfaces it paces, answered no less than half its
    /// refresh ago, and lets go of their latched fifo barriers and of their commits timed no
    /// later than its next flip. True if some of those surfaces still wait, answered too
    /// recently or holding commits whose time has not come: the caller asks its clock again
    /// (`ClockEvent::FrameRequested`).
    pub(crate) fn send_frame_callbacks(
        &mut self,
        id: OutputId,
        now: MonoTime,
        pace: impl Into<FramePace>,
    ) -> bool {
        self.answer_output_frame(id, now, pace.into()).is_some()
    }

    pub(super) fn answer_output_frame(
        &mut self,
        id: OutputId,
        now: MonoTime,
        pace: FramePace,
    ) -> Option<CallbackWait> {
        let FramePace { refresh, next_flip } = pace;
        self.pace_pointer_surfaces();
        self.pace_lock_surfaces();
        self.pace_layer_surfaces();
        self.pace_input_popups();
        self.animation_tick(id);
        let refresh = refresh.unwrap_or(Duration::ZERO);
        let shows_at = next_flip.unwrap_or_else(|| now.checked_add(refresh).unwrap_or(now));
        let answered = self.answer(Pacer::Output(id), now, refresh, shows_at);
        if let Some(deadline) = answered.timed_until {
            self.frame_callbacks
                .timed_until
                .entry(id)
                .and_modify(|until| *until = (*until).max(deadline))
                .or_insert(deadline);
        }
        self.blockers_cleared(answered.cleared);
        answered.waiting.then_some(CallbackWait {
            retry_at: answered
                .retry_at
                .into_iter()
                .chain(answered.next_timed)
                .min(),
        })
    }

    /// Output `id` redrew as `redraw`: it latched the content of the surfaces it paces, so
    /// their fifo barriers clear at its next frame, and their presentation feedback goes with
    /// the frame it submitted (`app::presentation`), as does what its scene drew of the
    /// windows (`app::drawn_roots`); if it drew a window in motion, it asks for its next
    /// frame (`app::windows::visual`); input takes the clips of the clients a frame it
    /// submitted drew (`State::adopt_input_clips`). True if a barrier waits for that frame:
    /// the caller asks its clock for it (`ClockEvent::FrameRequested`).
    pub(crate) fn output_redrawn(&mut self, id: OutputId, redraw: Redraw) -> bool {
        if let Redraw::Submitted(frame) = redraw {
            self.agent_submitted(id, frame);
        }
        self.pace_pointer_surfaces();
        self.pace_lock_surfaces();
        self.pace_layer_surfaces();
        self.pace_input_popups();
        let mut feedback = Vec::new();
        let mut latched = false;
        self.for_each_paced(Pacer::Output(id), |surface, states, mapped| {
            if !mapped {
                return;
            }
            let element = Id::from_wayland_resource(surface);
            feedback.extend(
                take_feedback(states)
                    .into_iter()
                    .map(|f| (element.clone(), f)),
            );
            latched |= latch_barrier(states);
        });
        self.feedback_redrawn(id, redraw, feedback);
        self.drawn_roots.redrawn(id, redraw);
        self.animation_frame_drawn(id, redraw);
        if matches!(redraw, Redraw::Submitted(_)) {
            self.adopt_input_clips(id);
        }
        latched
    }

    /// When the loop is to call [`Self::frame_callbacks_due`], if anything waits for the
    /// fallback or a captured window's clock.
    pub(crate) fn frame_callbacks_deadline(&self) -> Option<MonoTime> {
        let captures = self.frame_callbacks.captures.values().filter_map(|c| c.at);
        self.frame_callbacks
            .fallback_at
            .into_iter()
            .chain(captures)
            .min()
    }

    /// The deadline of the fallback or of captured windows' clocks came: they answer what
    /// waits for them.
    pub(crate) fn frame_callbacks_due(&mut self, now: MonoTime) {
        self.pace_pointer_surfaces();
        self.pace_lock_surfaces();
        self.pace_layer_surfaces();
        self.pace_input_popups();
        let actions = self.frame_callbacks.fallback.handle(ClockEvent::Timer, now);
        self.follow_fallback(&actions, now);
        let due: Vec<WindowId> = self
            .frame_callbacks
            .captures
            .iter()
            .filter(|(_, clock)| clock.at.is_some_and(|at| at <= now))
            .map(|(&window, _)| window)
            .collect();
        for window in due {
            self.tick_capture(window, ClockEvent::Timer, now);
        }
    }

    /// Whether output `id`'s frames come (`paced`), or not (it is off, or the session is
    /// paused): meanwhile, the fallback answers the surfaces it paces.
    pub(crate) fn set_output_paced(&mut self, id: OutputId, paced: bool) {
        let changed = if paced {
            self.frame_callbacks.stopped.remove(&id)
        } else {
            self.frame_callbacks.stopped.insert(id)
        };
        if !changed {
            return;
        }
        // What waits goes to the new pacer.
        if paced {
            self.redraw_frame_callbacks(id);
        } else {
            self.request_fallback(self.clock.now());
        }
    }

    /// `surface` applied a commit, or makes one with a timestamp: if it asks something of
    /// what paces it (see [`Asks::of_pacer`]), that is woken.
    pub(super) fn pace_commit(&mut self, surface: &WlSurface) {
        let asks = Asks {
            unmapped: !redraws_reach(surface),
            ..with_states(surface, Asks::of)
        };
        if !asks.of_pacer(Pacer::Fallback) {
            return;
        }
        self.pace_orphan_commit(surface);
        self.pace_synchronized_commit(surface);
        self.pace_pointer_surfaces();
        self.pace_lock_surfaces();
        self.pace_layer_surfaces();
        self.pace_input_popups();
        let pacer = self.pacer(&with_states(surface, pacing_of));
        if !asks.of_pacer(pacer) {
            return;
        }
        match pacer {
            Pacer::Output(id) if asks.callbacks && !asks.timed && !asks.latched => {
                self.redraw.frame_callbacks.insert(id);
            }
            Pacer::Output(id) => self.redraw_frame_callbacks(id),
            Pacer::Capture(window) => {
                self.tick_capture(window, ClockEvent::FrameRequested, self.clock.now());
            }
            Pacer::Fallback => self.request_fallback(self.clock.now()),
        }
    }

    /// The output whose frames pace `surface` now, if one does.
    pub(super) fn paced_output(&self, surface: &WlSurface) -> Option<OutputId> {
        match self.pacer(&with_states(surface, pacing_of)) {
            Pacer::Output(id) => Some(id),
            Pacer::Capture(_) | Pacer::Fallback => None,
        }
    }

    /// The primary output of `surface`, whether it shows there now or not: the output its
    /// window, the pointer, its lock or its layer last gave it. It is the main output of
    /// the surface's color (ADR-029 decision 19).
    pub(super) fn primary_output(surface: &WlSurface) -> Option<OutputId> {
        with_states(surface, pacing_of).primary
    }

    /// Makes the commits of `surface` that carry a timestamp wake what paces it, before
    /// Smithay holds them back (its hook comes after this one, added at the surface's
    /// creation). So do the commits of an orphan's tree: no output walks it any more, so a
    /// fifo barrier its content set before its wl_subsurface went (or its commit timer)
    /// would hold its commits for ever if only an applied commit made the fallback pace it
    /// (judgment-log 135.7).
    pub(super) fn pace_timed_commits(surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, |state, _, surface| {
            let timed = with_states(surface, |states| {
                states
                    .data_map
                    .get::<CommitTimerStateUserData>()
                    .is_some_and(|timer| timer.borrow().timestamp.is_some())
            });
            if timed || is_orphan(&root_surface(surface)) {
                state.pace_commit(surface);
            }
        });
    }

    /// Paces every orphan's tree by the fallback, each once (the idle maintenance, about once
    /// a second), and wakes the fallback if a surface in one that shows (it and those above it
    /// have content) asks something of it, or a commit held in one does: a subsurface whose
    /// wl_subsurface went with nothing pending ran no commit handler, so what its tree asked
    /// before (a frame callback, presentation feedback, a commit held by a fifo barrier its
    /// output latched or by a commit timer) and a surface made a subsurface in its tree would
    /// wait for a next commit (M8 R's C6-5b, W7's G1c-fc-c-1), also when the fallback paced it
    /// before (its output off: the fallback's tick then came while no tree it walks held the
    /// orphan; W7C-R2-1). It forgets the former orphans and the subsurfaces gone first, and
    /// asks every output once if a subsurface lost its parent since its last look: the takes
    /// of the redraw requests look at 256 each, so that of many, one could wait for seconds
    /// (`app::damage_route`, W7C-R2-6).
    pub(crate) fn pace_waiting_orphans(&mut self) {
        self.frame_callbacks.forget_former_orphans();
        self.frame_callbacks.forget_gone_subsurfaces();
        let (lost, roots) = self.frame_callbacks.look_at_all();
        if lost > 0 {
            self.redraw_destroyed();
        }
        let mut waiting = false;
        for root in &roots {
            self.pace_orphan_tree(root);
            with_paced_surfaces(root, |_, states, mapped| {
                waiting |=
                    (mapped || holds_commits(states)) && Asks::of(states).of_pacer(Pacer::Fallback);
            });
        }
        if waiting {
            self.request_fallback(self.clock.now());
        }
    }

    /// `surface` was made a subsurface: the idle maintenance and the look for new orphans
    /// follow it while it lives. True if it was made one before (its role made again, of the
    /// same parent or another).
    pub(super) fn follow_subsurface(&mut self, surface: &WlSurface) -> bool {
        let callbacks = &mut self.frame_callbacks;
        match callbacks.subsurfaces.entry(surface.id()) {
            Entry::Occupied(mut entry) => {
                entry.get_mut().parented = true;
                true
            }
            Entry::Vacant(entry) => {
                entry.insert(Followed {
                    surface: surface.downgrade(),
                    parented: true,
                });
                callbacks.look_order.push_back(surface.id());
                false
            }
        }
    }

    /// Paces window `id`'s surfaces by its output while it shows there, else by its
    /// capture's clock while it is captured, else by the fallback. A clock that went with its
    /// capture, or was made anew at another interval, forgets what waited for it: what asks
    /// something then is handed to its pacer (G1c-fc-c-2).
    pub(super) fn pace_window(&mut self, id: WindowId) {
        let Some(window) = self.windows.get(id).map(|r| r.window().clone()) else {
            self.frame_callbacks.captures.remove(&id);
            return;
        };
        let interval = self.capture_interval(id);
        let clock_changed = self.frame_callbacks.set_capture_clock(id, interval);
        let captured = interval.map(|_| id);
        let primary = self.window_output(id);
        let shown = self.windows.shown_at(id).is_some();
        let visible = shown
            && primary
                .and_then(|output| self.output_frame(output))
                .zip(self.windows.rect(id))
                .is_some_and(|(frame, rect)| rect.intersects(&frame.logical_rect().to_f64()));
        let mut moved = Vec::new();
        window.with_surfaces(|_, states| {
            let repaced = self.repace(states, primary, visible, captured);
            moved.extend(repaced.or_else(|| {
                let pacer = self.pacer(&pacing_of(states));
                (clock_changed && Asks::of(states).of_pacer(pacer)).then_some(pacer)
            }));
        });
        self.wake(moved);
    }

    /// Forgets the clocks of the windows that are no longer captured (gone, or their
    /// captures stopped).
    pub(super) fn retain_capture_clocks(&mut self) {
        let clocks = std::mem::take(&mut self.frame_callbacks.captures);
        self.frame_callbacks.captures = clocks
            .into_iter()
            .filter(|(window, _)| self.capture_interval(*window).is_some())
            .collect();
    }

    /// An output went: what it paced goes to the fallback until its pacer is known again.
    pub(super) fn forget_output_pacing(&mut self, id: OutputId) {
        self.frame_callbacks.timed_until.remove(&id);
        self.frame_callbacks.stopped.remove(&id);
        self.request_fallback(self.clock.now());
    }

    /// Paces the cursor surface and the drag's icon by the output the pointer is on, while
    /// they are drawn.
    fn pace_pointer_surfaces(&mut self) {
        let output = self.pointer_output();
        let cursor = self.cursor_surface();
        let icon = self.drag_icon_surface().cloned();
        let mut moved = Vec::new();
        for (root, drawn) in cursor.into_iter().chain(icon.map(|icon| (icon, true))) {
            with_surfaces_surface_tree(&root, |_, states| {
                moved.extend(self.repace(states, output, drawn && output.is_some(), None));
            });
        }
        self.wake(moved);
    }

    /// Paces each lock surface by its output.
    fn pace_lock_surfaces(&mut self) {
        let mut moved = Vec::new();
        for (output, root) in self.lock_surfaces() {
            with_surfaces_surface_tree(&root, |_, states| {
                moved.extend(self.repace(states, Some(output), true, None));
            });
        }
        self.wake(moved);
    }

    /// Paces each layer surface and its popups by its output.
    fn pace_layer_surfaces(&mut self) {
        let mut moved = Vec::new();
        for (output, root) in self.layer_roots() {
            with_surfaces_surface_tree(&root, |_, states| {
                moved.extend(self.repace(states, Some(output), true, None));
            });
        }
        self.wake(moved);
    }

    /// Paces each popup of the input method by the output it shows on, else by the
    /// fallback.
    fn pace_input_popups(&mut self) {
        let mut moved = Vec::new();
        for (root, output) in self.input_popup_outputs() {
            with_surfaces_surface_tree(&root, |_, states| {
                moved.extend(self.repace(states, output, output.is_some(), None));
            });
        }
        self.wake(moved);
    }

    /// If `surface` is in an orphaned subsurface's tree, paces it by the fallback: the whole
    /// tree when the fallback does not pace the orphan yet ([`Self::pace_orphan_tree`]), else
    /// `surface` alone, so that the commits in one wide tree do not each walk all of it
    /// (W7C-R2-3; the idle maintenance gives every orphan's whole tree its pacer).
    fn pace_orphan_commit(&mut self, surface: &WlSurface) {
        let root = root_surface(surface);
        if !is_orphan(&root) {
            return;
        }
        let known = self.frame_callbacks.orphans.contains_key(&root.id())
            && self.pacer(&with_states(&root, pacing_of)) == Pacer::Fallback;
        if !known {
            self.pace_orphan_tree(&root);
            return;
        }
        let moved = with_states(surface, |states| self.repace(states, None, false, None));
        self.wake(moved.into_iter().collect());
    }

    /// If `surface` is a synchronized subsurface, gives it the pacer of its tree's root (what
    /// paces a tree paces each of its surfaces alike): its commit applies with its parent's,
    /// before the root's commit gives the tree its pacer, so it may still have the pacer it
    /// had before it joined the tree (an orphan's fallback), whose tick due then would answer
    /// it early and discard its presentation feedback (W7C-R2-2), and its output would not
    /// see the commit (`redraw_committed`, W8-R1#8).
    pub(super) fn pace_synchronized_commit(&self, surface: &WlSurface) {
        if !is_sync_subsurface(surface) {
            return;
        }
        let root = with_states(&root_surface(surface), pacing_of);
        with_states(surface, |states| {
            self.repace(states, root.primary, root.visible, root.captured);
        });
    }

    /// If `root` is an orphaned subsurface, paces its tree by the fallback (no output shows
    /// it) and keeps it among the orphans' trees, which the fallback walks.
    fn pace_orphan_tree(&mut self, root: &WlSurface) {
        if !is_orphan(root) {
            return;
        }
        self.frame_callbacks
            .orphans
            .entry(root.id())
            .or_insert_with(|| root.downgrade());
        #[cfg(test)]
        WalkCounts::add(&self.frame_callbacks.counts.orphan_walks, 1);
        let mut moved = Vec::new();
        with_surfaces_surface_tree(root, |_, states| {
            moved.extend(self.repace(states, None, false, None));
        });
        self.wake(moved);
    }

    /// The roots of the orphans' trees, those still orphans.
    fn orphan_roots(&self) -> Vec<WlSurface> {
        let roots: Vec<WlSurface> = self
            .frame_callbacks
            .orphans
            .values()
            .filter_map(|orphan| orphan.upgrade().ok())
            .filter(is_orphan)
            .collect();
        #[cfg(test)]
        WalkCounts::add(&self.frame_callbacks.counts.orphan_walks, roots.len());
        roots
    }

    /// Sets what paces the surface of `states`; returns its new pacer if that changed while
    /// its frame callbacks wait.
    fn repace(
        &self,
        states: &SurfaceData,
        primary: Option<OutputId>,
        visible: bool,
        captured: Option<WindowId>,
    ) -> Option<Pacer> {
        #[cfg(test)]
        WalkCounts::add(&self.frame_callbacks.counts.repaces, 1);
        states
            .data_map
            .insert_if_missing_threadsafe(SurfacePacing::default);
        let data = states.data_map.get::<SurfacePacing>()?;
        let mut pacing = data.0.lock().unwrap_or_else(PoisonError::into_inner);
        let before = self.pacer(&pacing);
        pacing.primary = primary;
        pacing.visible = visible;
        pacing.captured = captured;
        let after = self.pacer(&pacing);
        (after != before && Asks::of(states).of_pacer(after)).then_some(after)
    }

    /// Asks each of `pacers` to answer the callbacks that wait for it.
    fn wake(&mut self, pacers: Vec<Pacer>) {
        let mut woken: Vec<Pacer> = Vec::with_capacity(pacers.len());
        for pacer in pacers {
            if woken.contains(&pacer) {
                continue;
            }
            woken.push(pacer);
            match pacer {
                Pacer::Output(id) => self.redraw_frame_callbacks(id),
                Pacer::Capture(window) => {
                    self.tick_capture(window, ClockEvent::FrameRequested, self.clock.now());
                }
                Pacer::Fallback => self.request_fallback(self.clock.now()),
            }
        }
    }

    /// What paces a surface paced as `pacing` now.
    fn pacer(&self, pacing: &Pacing) -> Pacer {
        match pacing.primary {
            Some(id)
                if pacing.visible
                    && self.outputs.get(id).is_some()
                    && !self.frame_callbacks.stopped.contains(&id) =>
            {
                Pacer::Output(id)
            }
            _ => match pacing.captured {
                Some(window) if self.frame_callbacks.captures.contains_key(&window) => {
                    Pacer::Capture(window)
                }
                _ => Pacer::Fallback,
            },
        }
    }

    /// Something waits for the fallback from `now`.
    fn request_fallback(&mut self, now: MonoTime) {
        let actions = self
            .frame_callbacks
            .fallback
            .handle(ClockEvent::FrameRequested, now);
        self.follow_fallback(&actions, now);
    }

    /// Hands `event` at `now` to the clock of captured window `window` and carries out what
    /// it decided: a tick answers what it paces, at its interval; what was answered too
    /// recently, or holds commits for a later time, waits for the next tick.
    fn tick_capture(&mut self, window: WindowId, event: ClockEvent, now: MonoTime) {
        let Some(clock) = self.frame_callbacks.captures.get_mut(&window) else {
            return;
        };
        let actions = clock.timer.handle(event, now);
        clock.at = actions.timer;
        let interval = clock.interval;
        if !actions.send_client_frames {
            return;
        }
        let shows_at = now.checked_add(interval).unwrap_or(now);
        let answered = self.answer(Pacer::Capture(window), now, interval, shows_at);
        self.blockers_cleared(answered.cleared);
        if answered.waiting
            && let Some(clock) = self.frame_callbacks.captures.get_mut(&window)
        {
            clock.at = clock.timer.handle(ClockEvent::FrameRequested, now).timer;
        }
    }

    /// Carries out what the fallback decided at `now`: a tick answers what it paces; what
    /// was answered too recently waits for the next tick.
    fn follow_fallback(&mut self, actions: &ClockActions, now: MonoTime) {
        self.frame_callbacks.fallback_at = actions.timer;
        if !actions.send_client_frames {
            return;
        }
        self.frame_callbacks.forget_former_orphans();
        let answered = self.answer(Pacer::Fallback, now, Duration::ZERO, now);
        // The commits let go may ask the fallback again: it is waiting then, with its timer.
        self.blockers_cleared(answered.cleared);
        if answered.waiting {
            let again = self
                .frame_callbacks
                .fallback
                .handle(ClockEvent::FrameRequested, now);
            self.frame_callbacks.fallback_at = again.timer;
        }
    }

    /// Answers at `now` what the mapped surfaces that `pacer` paces wait for, if they are due
    /// (at most once per half a `refresh` for an output or a capture's clock, about once a
    /// second for the fallback): their frame callbacks, the commits held for a time no later
    /// than `shows_at` (the next flip of an output, an interval later for a capture's clock,
    /// now for the fallback),
    /// their latched fifo barriers, and for what no output shows (the fallback, a capture's
    /// clock) the barriers not latched and the presentation feedback. Of the surfaces without
    /// content and those below them it lets go of the held commits alone, the barrier too:
    /// their frame callbacks and feedback wait for their content.
    fn answer(
        &self,
        pacer: Pacer,
        now: MonoTime,
        refresh: Duration,
        shows_at: MonoTime,
    ) -> Answered {
        let fallback = pacer == Pacer::Fallback;
        let shows_nothing = pacer.shows_nothing();
        // The protocol's time is in milliseconds, wrapping.
        let time = now.since_origin().as_millis() as u32;
        let mut answered = Answered::default();
        let deadline_only = matches!(pacer, Pacer::Output(_)) && shows_at == now;
        self.for_each_paced(pacer, |surface, states, mapped| {
            let mut asks = Asks {
                unmapped: !mapped,
                ..Asks::of(states)
            };
            // While there is no safe lookahead, commit timers run independently
            // of the half-refresh callback throttle and do not advance it.
            if deadline_only && asks.timed {
                if release_timed(states, now, now, &mut answered) {
                    answered.cleared.extend(surface.client());
                }
                asks.timed = false;
            }
            if !asks.of_pacer(pacer) {
                return;
            }
            if mapped {
                let due = pacing_of(states).last.map_or(Some(now), |last| {
                    callback_due(last, !fallback, refresh, now)
                });
                if let Some(due) = due.filter(|&due| due > now) {
                    answered.waiting = true;
                    if asks.callbacks || asks.latched {
                        // Coalesce throttled clients into a single half-refresh retry.
                        answered.retry_at = answered.retry_at.max(Some(due));
                    }
                    return;
                }
                for callback in states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .frame_callbacks
                    .drain(..)
                {
                    callback.done(time);
                }
                if shows_nothing {
                    for feedback in take_feedback(states) {
                        feedback.discarded();
                    }
                }
                if let Some(data) = states.data_map.get::<SurfacePacing>() {
                    data.0.lock().unwrap_or_else(PoisonError::into_inner).last = Some(now);
                }
            }
            let mut cleared = release_latched(states);
            if asks.timed {
                cleared |= release_timed(states, now, shows_at, &mut answered);
                answered.waiting |= Asks::of(states).timed;
            }
            if shows_nothing || !mapped {
                cleared |= clear_barrier(states);
            }
            if cleared {
                answered.cleared.extend(surface.client());
            }
        });
        answered
    }

    /// Calls `f` with each surface that `pacer` paces, its states, and whether it is mapped
    /// ([`with_paced_surfaces`]). Only the fallback walks the orphans' trees: nothing else
    /// paces them.
    fn for_each_paced(&self, pacer: Pacer, mut f: impl FnMut(&WlSurface, &SurfaceData, bool)) {
        let mut roots = self.paced_roots();
        if pacer == Pacer::Fallback {
            roots.extend(self.orphan_roots());
        }
        for root in roots {
            with_paced_surfaces(&root, |surface, states, mapped| {
                if self.pacer(&pacing_of(states)) == pacer {
                    f(surface, states, mapped);
                }
            });
        }
    }

    /// Tries again the held commits of each of `clients`, some of whose blockers cleared.
    fn blockers_cleared(&mut self, clients: Vec<Client>) {
        let mut tried = Vec::with_capacity(clients.len());
        for client in clients {
            if tried.contains(&client.id()) {
                continue;
            }
            tried.push(client.id());
            let display = self.display.clone();
            self.client_compositor_state(&client)
                .blocker_cleared(self, &display);
        }
    }

    /// The roots of the surface trees whose frame callbacks kokeWM answers, but the orphans'
    /// ([`Self::orphan_roots`]): every window's surface and its popups', the cursor surface,
    /// the drag's icon, the lock surfaces, the layer surfaces and their popups, and the input
    /// method's popups.
    fn paced_roots(&self) -> Vec<WlSurface> {
        let mut roots = Vec::new();
        for (_, record) in self.windows.iter() {
            let Some(toplevel) = record.window().toplevel() else {
                continue;
            };
            let root = toplevel.wl_surface();
            roots.extend(
                PopupManager::popups_for_surface(root).map(|(popup, _)| popup.wl_surface().clone()),
            );
            roots.push(root.clone());
        }
        roots.extend(self.cursor_surface().map(|(surface, _)| surface));
        roots.extend(self.drag_icon_surface().cloned());
        roots.extend(self.lock_surfaces().into_iter().map(|(_, surface)| surface));
        roots.extend(self.layer_roots().into_iter().map(|(_, surface)| surface));
        roots.extend(
            self.input_popup_outputs()
                .into_iter()
                .map(|(surface, _)| surface),
        );
        roots
    }

    /// The output the pointer is on, if it is on one.
    pub(super) fn pointer_output(&self) -> Option<OutputId> {
        if !self.input.pointer_inside() {
            return None;
        }
        let at = self.pointer_location();
        self.outputs
            .iter()
            .find(|(_, entry)| entry.frame.logical_rect().to_f64().contains_point(at))
            .map(|(id, _)| id)
    }
}

/// Forgets what paces the surfaces of `window`, which is no longer a window: nothing does.
pub(super) fn forget_window_pacing(window: &Window) {
    window.with_surfaces(|_, states| {
        if let Some(data) = states.data_map.get::<SurfacePacing>() {
            let mut pacing = data.0.lock().unwrap_or_else(PoisonError::into_inner);
            pacing.primary = None;
            pacing.visible = false;
            pacing.captured = None;
        }
    });
}

/// What paces the surface of `states` (nothing yet if it has no record).
fn pacing_of(states: &SurfaceData) -> Pacing {
    states
        .data_map
        .get::<SurfacePacing>()
        .map_or_else(Pacing::default, |data| {
            *data.0.lock().unwrap_or_else(PoisonError::into_inner)
        })
}

/// Whether `surface` is an orphaned subsurface: a subsurface's surface whose wl_subsurface was
/// destroyed, and so has no parent (a subsurface whose parent surface was destroyed has none
/// either, and shows nowhere too).
pub(super) fn is_orphan(surface: &WlSurface) -> bool {
    surface.is_alive()
        && get_role(surface) == Some(SUBSURFACE_ROLE)
        && get_parent(surface).is_none()
}

/// Whether the surface of `states` has commits not applied yet (held by a blocker).
fn holds_commits(states: &SurfaceData) -> bool {
    states
        .cached_state
        .get::<SurfaceAttributes>()
        .queued()
        .next()
        .is_some()
}

fn has_frame_callbacks(states: &SurfaceData) -> bool {
    !states
        .cached_state
        .get::<SurfaceAttributes>()
        .current()
        .frame_callbacks
        .is_empty()
}

/// Whether the surface of `states` has no content to show (no buffer), as Smithay's
/// `send_frames_surface_tree` counts it: a surface without renderer state counts as mapped.
pub(super) fn is_unmapped(states: &SurfaceData) -> bool {
    states
        .data_map
        .get::<RendererSurfaceStateUserData>()
        .is_some_and(|data| {
            data.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .view()
                .is_none()
        })
}

/// Calls `f` with each surface of the tree of `root`, its states, and whether it is mapped:
/// it and every surface above it have content ([`is_unmapped`]), as Smithay's
/// `send_frames_surface_tree` reaches a surface. The surfaces below one without content are
/// walked too, for their held commits (a synchronized one's holds its parent's).
fn with_paced_surfaces(root: &WlSurface, mut f: impl FnMut(&WlSurface, &SurfaceData, bool)) {
    with_surface_tree_downward(
        root,
        true,
        |_, states, &above| TraversalAction::DoChildren(above && !is_unmapped(states)),
        |surface, states, &above| f(surface, states, above && !is_unmapped(states)),
        |_, _, _| true,
    );
}

/// Whether `surface` and every surface above it in its tree have content ([`is_unmapped`]):
/// the redraws of its tree reach it ([`with_paced_surfaces`]). The walk does not recurse.
fn redraws_reach(surface: &WlSurface) -> bool {
    let mut at = Some(surface.clone());
    while let Some(surface) = at {
        if with_states(&surface, is_unmapped) {
            return false;
        }
        at = get_parent(&surface);
    }
    true
}

/// Takes the fifo barrier of the current content of the surface of `states`, if it has one.
fn take_barrier(states: &SurfaceData) -> Option<Barrier> {
    states
        .cached_state
        .get::<FifoBarrierCachedState>()
        .current()
        .barrier
        .take()
        .filter(|barrier| !barrier.is_signaled())
}

/// Latches the fifo barrier of the current content of the surface of `states`; true if the
/// surface has a latched barrier then. A barrier latched before is cleared: no commit waits
/// for it, as the content now set a barrier of its own without waiting for it.
fn latch_barrier(states: &SurfaceData) -> bool {
    states
        .data_map
        .insert_if_missing_threadsafe(LatchedBarrier::default);
    let Some(data) = states.data_map.get::<LatchedBarrier>() else {
        return false;
    };
    let mut latched = data.0.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(barrier) = take_barrier(states)
        && let Some(older) = latched.replace(barrier)
    {
        older.signal();
    }
    latched.is_some()
}

/// Clears the latched fifo barrier of the surface of `states`, if it has one.
fn release_latched(states: &SurfaceData) -> bool {
    let barrier = states.data_map.get::<LatchedBarrier>().and_then(|latched| {
        latched
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    });
    barrier.is_some_and(|barrier| {
        barrier.signal();
        true
    })
}

/// Clears the fifo barrier of the current content of the surface of `states` (not latched
/// yet), if it has one.
fn clear_barrier(states: &SurfaceData) -> bool {
    take_barrier(states).is_some_and(|barrier| {
        barrier.signal();
        true
    })
}

/// Lets go of the commits of the surface of `states` held for a time no later than `at`.
fn release_timed(
    states: &SurfaceData,
    now: MonoTime,
    at: MonoTime,
    answered: &mut Answered,
) -> bool {
    states
        .data_map
        .get::<CommitTimerBarrierStateUserData>()
        .is_some_and(|timers| {
            let mut timers = timers.lock().unwrap_or_else(PoisonError::into_inner);
            let mut cleared =
                timers.signal_until(Time::<Monotonic>::from(now.min(at).since_origin()));
            if at == now
                && let Some(next) = timers.next_deadline()
            {
                let next = MonoTime::from_since_origin(Time::<Monotonic>::from(next).into());
                answered.next_timed = Some(answered.next_timed.map_or(next, |old| old.min(next)));
                answered.waiting = true;
            }
            let limit = Timestamp::from(Time::<Monotonic>::from(at.since_origin()));
            while let Some(deadline) = timers.next_deadline().filter(|&d| d <= limit) {
                answered.timed_until = answered.timed_until.max(Some(deadline));
                cleared |= timers.signal_until(deadline);
            }
            cleared
        })
}

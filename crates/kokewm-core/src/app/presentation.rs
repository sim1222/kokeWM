// SPDX-License-Identifier: GPL-3.0-or-later
//! The presentation feedback of the clients' surfaces (wp_presentation, m2-plan F2): when
//! their content updates showed, or that they never did.
//!
//! An output's redraw takes the feedback of the surfaces it paces (`app::frame_callbacks`):
//! a frame it queued (by its [`FrameId`], whether the GPU drew it or not) carries it until
//! the backend tells when that frame showed (TTY: its flip's vblank; nested: the host's own
//! feedback, or the commit to the host when the host does not tell), and the feedback is
//! presented with that time, refresh (variable while VRR is applied: m5a-plan 4.13),
//! sequence and flags; a frame that is dropped instead
//! (the output went, or is turned off) discards it. A surface whose element the frame's
//! planes scanned out directly ([`State::frame_scanned_out`]) is told so (`ZERO_COPY`, its
//! own flag: ADR-028 decision 13); the frame's other surfaces are not. A frame told of shows
//! after the older frames, which are discarded, except where the backend may tell of its
//! frames out of order (a host that tells: [`State::frame_shown_one`],
//! [`State::frame_discarded_one`]).
//! A redraw that changes nothing discards the feedback of the surfaces it paces: their
//! updates did not show (hidden behind others). What no output paces, the fallback discards
//! (`app::frame_callbacks`). An update superseded before any redraw took it is discarded by
//! Smithay. A commit that leaves its surface without content (no buffer) discards its
//! feedback as it applies: no output shows it, and Smithay would keep it for the next commit
//! that asks for none of its own (W6C-4).

#[cfg(all(test, feature = "testkit"))]
mod tests;

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use koke_time::MonoTime;
use smithay::backend::renderer::element::Id;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{SurfaceData, with_states};
use smithay::wayland::presentation::{
    PresentationFeedbackCachedState, PresentationFeedbackCallback, Refresh,
};

use super::State;
use super::frame_callbacks::is_unmapped;
use crate::input::OutputId;

/// A frame an output queued for display, by its presenter's number for it (every backend:
/// one more for each frame, with or without GPU work; m5a-plan 4.10).
pub(crate) use crate::output::FrameId;

/// What an output's redraw did.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Redraw {
    /// It queued frame `FrameId` (with or without GPU work), which shows later.
    Submitted(FrameId),
    /// Nothing it shows changed: no frame.
    Unchanged,
}

/// The refresh of the output a frame showed on, as wp_presentation tells it (m5a-plan
/// 4.13).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum FrameRefresh {
    /// It refreshes every this long.
    Fixed(Duration),
    /// It runs at a variable refresh (VRR applied), its frames no closer than this: a
    /// client of wp_presentation version 2 is told it, an older one a zero refresh.
    Variable(Duration),
    Unknown,
}

/// When and how a frame showed (`wp_presentation_feedback.presented`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shown {
    /// When it showed, in CLOCK_MONOTONIC.
    pub(crate) time: MonoTime,
    /// The output's refresh.
    pub(crate) refresh: FrameRefresh,
    /// The output's refresh counter at that time (0 without one).
    pub(crate) seq: u64,
    pub(crate) flags: Kind,
}

impl Shown {
    /// At a vblank at `time`, the `seq`th, of an output refreshing every `refresh`; the
    /// time is the hardware's when `hw_clock`.
    pub(crate) fn vblank(time: MonoTime, refresh: Duration, seq: u64, hw_clock: bool) -> Self {
        let mut flags = Kind::Vsync | Kind::HwCompletion;
        flags.set(Kind::HwClock, hw_clock);
        Self {
            time,
            refresh: FrameRefresh::Fixed(refresh),
            seq,
            flags,
        }
    }

    /// The same, on an output running at a variable refresh whose frames are no closer than
    /// `shortest` (VRR applied: m5a-plan 4.13).
    pub(crate) fn at_variable_refresh(self, shortest: Duration) -> Self {
        Self {
            refresh: FrameRefresh::Variable(shortest),
            ..self
        }
    }

    /// An asynchronous completion promises neither vertical sync nor a next refresh time.
    pub(super) fn with_async_flip(mut self, accepted: bool, received: MonoTime) -> Self {
        if accepted {
            // The DRM stamp can describe the preceding vblank, even before submission.
            self.time = received;
            self.flags.remove(Kind::Vsync | Kind::HwClock);
            self.refresh = FrameRefresh::Unknown;
        }
        self
    }

    /// At the `seq`th vblank of a timer's grid (the headless backend), at `time`, of an output
    /// refreshing every `refresh`: vsync, but no hardware clock or completion.
    pub(crate) fn synthetic_vblank(time: MonoTime, refresh: Duration, seq: u64) -> Self {
        Self {
            time,
            refresh: FrameRefresh::Fixed(refresh),
            seq,
            flags: Kind::Vsync,
        }
    }

    /// As a host compositor told of the commit that carried the frame: at `time` (in
    /// CLOCK_MONOTONIC), on an output refreshing every `refresh` (zero: unknown), the `seq`th
    /// refresh, with its `flags` but zero-copy (the clients' buffers were composited).
    pub(crate) fn relayed(time: MonoTime, refresh: Duration, seq: u64, flags: u32) -> Self {
        Self {
            time,
            refresh: if refresh.is_zero() {
                FrameRefresh::Unknown
            } else {
                FrameRefresh::Fixed(refresh)
            },
            seq,
            flags: Kind::from_bits_truncate(flags) - Kind::ZeroCopy,
        }
    }

    /// Committed to a host at `time` that does not tell when it shows its content: that
    /// time, no flags.
    pub(crate) fn committed(time: MonoTime) -> Self {
        Self {
            time,
            refresh: FrameRefresh::Unknown,
            seq: 0,
            flags: Kind::empty(),
        }
    }
}

/// The frames the outputs submitted that did not show yet, with their feedback.
#[derive(Debug, Default)]
pub(crate) struct Presentation {
    /// Oldest first.
    in_flight: BTreeMap<OutputId, VecDeque<InFlight>>,
}

/// The feedback of one surface's content, by the id of the surface's element.
pub(super) type SurfaceFeedback = (Id, PresentationFeedbackCallback);

#[derive(Debug)]
struct InFlight {
    frame: FrameId,
    feedback: Vec<SurfaceFeedback>,
    /// The elements the frame's planes scanned out directly.
    zero_copy: Vec<Id>,
}

impl InFlight {
    /// The frame showed on `output` as `shown`: its feedback is presented, with `ZERO_COPY`
    /// for the surfaces the planes scanned out.
    fn presented(self, output: &Output, shown: Shown) {
        let refresh = match shown.refresh {
            FrameRefresh::Fixed(refresh) => Refresh::fixed(refresh),
            FrameRefresh::Variable(shortest) => Refresh::variable(shortest),
            FrameRefresh::Unknown => Refresh::Unknown,
        };
        for (id, feedback) in self.feedback {
            let mut flags = shown.flags;
            flags.set(Kind::ZeroCopy, self.zero_copy.contains(&id));
            feedback.presented(output, shown.time.since_origin(), refresh, shown.seq, flags);
        }
    }

    /// The frame never showed: its feedback is discarded.
    fn discarded(self) {
        for (_, feedback) in self.feedback {
            feedback.discarded();
        }
    }
}

impl Presentation {
    /// Output `id` submitted `frame`, carrying `feedback`.
    fn submitted(&mut self, id: OutputId, frame: FrameId, feedback: Vec<SurfaceFeedback>) {
        if !feedback.is_empty() {
            self.in_flight.entry(id).or_default().push_back(InFlight {
                frame,
                feedback,
                zero_copy: Vec::new(),
            });
        }
    }

    /// Output `id`'s frame `frame`, if it carries feedback, scanned out `zero_copy`.
    fn scanned_out(&mut self, id: OutputId, frame: FrameId, zero_copy: Vec<Id>) {
        if let Some(in_flight) = self
            .in_flight
            .get_mut(&id)
            .and_then(|frames| frames.iter_mut().find(|f| f.frame == frame))
        {
            in_flight.zero_copy = zero_copy;
        }
    }

    /// Takes output `id`'s frames in flight up to `frame`, oldest first; none if `frame` is
    /// not in flight.
    fn take_through(&mut self, id: OutputId, frame: FrameId) -> Vec<InFlight> {
        let Some(frames) = self.in_flight.get_mut(&id) else {
            return Vec::new();
        };
        let Some(at) = frames.iter().position(|f| f.frame == frame) else {
            return Vec::new();
        };
        let taken = frames.drain(..=at).collect();
        if frames.is_empty() {
            self.in_flight.remove(&id);
        }
        taken
    }

    /// Takes output `id`'s frame `frame` alone, if it is in flight; the others stay.
    fn take_one(&mut self, id: OutputId, frame: FrameId) -> Option<InFlight> {
        let frames = self.in_flight.get_mut(&id)?;
        let at = frames.iter().position(|f| f.frame == frame)?;
        let taken = frames.remove(at);
        if frames.is_empty() {
            self.in_flight.remove(&id);
        }
        taken
    }

    /// Takes all of output `id`'s frames in flight.
    fn take_all(&mut self, id: OutputId) -> VecDeque<InFlight> {
        self.in_flight.remove(&id).unwrap_or_default()
    }
}

impl State {
    /// The presentation feedback `feedback`, taken by output `id`'s redraw `redraw`, goes
    /// with the frame it submitted, or is discarded if it submitted none.
    pub(super) fn feedback_redrawn(
        &mut self,
        id: OutputId,
        redraw: Redraw,
        feedback: Vec<SurfaceFeedback>,
    ) {
        match redraw {
            Redraw::Submitted(frame) => self.presentation.submitted(id, frame, feedback),
            Redraw::Unchanged => {
                for (_, feedback) in feedback {
                    feedback.discarded();
                }
            }
        }
    }

    /// The planes of output `id`'s frame `frame` (redrawn already) scanned out the elements
    /// `zero_copy` directly: the feedback of their surfaces carries `ZERO_COPY` when the
    /// frame shows (ADR-028 decision 13).
    pub(crate) fn frame_scanned_out<'a>(
        &mut self,
        id: OutputId,
        frame: FrameId,
        zero_copy: impl IntoIterator<Item = &'a Id>,
    ) {
        let zero_copy: Vec<Id> = zero_copy.into_iter().cloned().collect();
        if !zero_copy.is_empty() {
            self.presentation.scanned_out(id, frame, zero_copy);
        }
    }

    /// Frame `frame` of output `id` showed as `shown`: its feedback is presented (and that
    /// of the output's older frames still waiting, which never showed, discarded), and what
    /// it drew of the windows is what the output shows (`app::drawn_roots`).
    pub(crate) fn frame_shown(&mut self, id: OutputId, frame: FrameId, shown: Shown) {
        let Some(output) = self.outputs.get(id).map(|entry| entry.output.clone()) else {
            return self.frames_dropped(id);
        };
        self.drawn_roots.shown(id, frame, true);
        self.agent_shown(id, frame);
        for in_flight in self.presentation.take_through(id, frame) {
            if in_flight.frame == frame {
                in_flight.presented(&output, shown);
            } else {
                in_flight.discarded();
            }
        }
    }

    /// Frame `frame` of output `id` never showed: its feedback (and that of the older ones)
    /// is discarded, and what the output shows is not known (`app::drawn_roots`).
    pub(crate) fn frame_discarded(&mut self, id: OutputId, frame: FrameId) {
        self.drawn_roots.discarded(id, frame, true);
        for in_flight in self.presentation.take_through(id, frame) {
            in_flight.discarded();
        }
    }

    /// Frame `frame` of output `id` showed as `shown`: its feedback is presented, and what
    /// it drew of the windows is what the output shows unless a newer frame showed
    /// (`app::drawn_roots`); its other frames stay (a backend whose frames may be told of out
    /// of order).
    pub(crate) fn frame_shown_one(&mut self, id: OutputId, frame: FrameId, shown: Shown) {
        let Some(output) = self.outputs.get(id).map(|entry| entry.output.clone()) else {
            return self.frames_dropped(id);
        };
        self.drawn_roots.shown(id, frame, false);
        self.agent_shown(id, frame);
        if let Some(in_flight) = self.presentation.take_one(id, frame) {
            in_flight.presented(&output, shown);
        }
    }

    /// Frame `frame` of output `id` never showed: its feedback is discarded, and what the
    /// output shows is not known unless a newer frame showed (`app::drawn_roots`); its other
    /// frames stay (a backend whose frames may be told of out of order).
    pub(crate) fn frame_discarded_one(&mut self, id: OutputId, frame: FrameId) {
        self.drawn_roots.discarded(id, frame, false);
        if let Some(in_flight) = self.presentation.take_one(id, frame) {
            in_flight.discarded();
        }
    }

    /// Output `id` drops the frames it submitted that did not show yet: their feedback is
    /// discarded, and what the output shows is not known (`app::drawn_roots`).
    pub(crate) fn frames_dropped(&mut self, id: OutputId) {
        self.drawn_roots.dropped(id);
        for in_flight in self.presentation.take_all(id) {
            in_flight.discarded();
        }
    }
}

/// `surface` applied a commit: if that left it without content, the commit's feedback is
/// discarded (the module's doc). That of a commit held back waits with it until it applies.
pub(super) fn feedback_committed(surface: &WlSurface) {
    with_states(surface, |states| {
        if is_unmapped(states) {
            for feedback in take_feedback(states) {
                feedback.discarded();
            }
        }
    });
}

/// Takes the presentation feedback of the surface of `states`' current content.
pub(super) fn take_feedback(states: &SurfaceData) -> Vec<PresentationFeedbackCallback> {
    std::mem::take(
        &mut states
            .cached_state
            .get::<PresentationFeedbackCachedState>()
            .current()
            .callbacks,
    )
}

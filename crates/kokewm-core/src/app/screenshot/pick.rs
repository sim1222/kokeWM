// SPDX-License-Identifier: GPL-3.0-or-later
//! The pick as `State` drives it (m6-plan 4.6, X1–X3): its start, the input it owns, its
//! cover, what the user selects, what ends it, and the picture or the area it answers, over
//! one [`ScreenshotOp`].
//!
//! - **Start** ([`State::begin_pick`]): one at a time (a second is [`PickError::Busy`]);
//!   none while the session is locked, without an output, or while no output is lit (kokeWM's
//!   VT is away, or every output is off: J-4654) ([`PickError::Failed`]). An overview mode
//!   open closes first ([`State::cancel_overview`]); the pick is active once the mode is
//!   inactive (the loop's next iteration after its closing ended).
//! - **Input**: from its start until it is chosen or ends, the pick owns the keyboard and
//!   the pointer as an overview mode does ([`State::mode_owns_keyboard`] and
//!   [`State::mode_owns_pointer`]: the key router hands
//!   it every press but the emergency combinations', even while a client inhibits the
//!   shortcuts or the overview closes; the keyboard and the text inputs leave the clients;
//!   the pointer is on the cover and its grab ends). Escape (also while the overview closes)
//!   and a right click cancel it.
//! - **Selection** (`super::select`): the left button drags out an area (held once let go,
//!   its corners' handles drag it again). For [`PickKind::Screenshot`] (X3): Enter takes the
//!   area held, else the whole desktop; a click takes the window under it (its frame, with
//!   the decoration kokeWM draws), else the screen (output) under it; with no area, the
//!   window under the pointer is framed as the one a click takes. For [`PickKind::Area`]
//!   (X2): the area dragged out is the answer as the button is let go. For
//!   [`PickKind::Color`] (X4): a left click chooses the color under it (`super::color`).
//! - **Cover** ([`State::screenshot_cover`]): each output's, while the pick is active
//!   (`super::cover`), on the outputs' scanouts alone; the color pick's is its magnifier
//!   alone (`super::color`).
//! - **Picture**: chosen, the input is the clients' again and the cover goes, then the area
//!   chosen rides the outputs' frames as a shot of `app::screenshot`'s whose writer answers
//!   through the operation's one answer.
//! - **Ends**: the lock, leaving the VT and the device's rebuild end it at once
//!   ([`State::end_pick`]); so does an output's going under the area selected, or the last
//!   output's (one elsewhere goes, the pick goes on; a picture under way fails if one of its
//!   outputs went or changed, or the window its click took went: CP-M6-4 I1-2, I1-3); the
//!   caller's going too ([`State::pick_abandoned`], or the loop's next look at the answer),
//!   unanswered. The picture under way is dropped. A picture that was the answer is logged
//!   (INFO `a pick's picture is answered`: the pick's id, the picture's size and scale, the
//!   area's logical size, the outputs under it with their scales; m6-s11 2.1) as the pick
//!   ends.

use koke_dbus::Answer;
use koke_dbus::mutter::{
    PickError, PickId, PickKind, PickRequest, PickResult, Picked, ShotArea, ShotKind, ShotName,
};
use koke_geom::{GlobalLogical, Point, Rect};
use smithay::input::keyboard::Keysym;

use super::ShotTo;
use super::cover::Cover;
use super::limits::PictureSize;
use super::op::{Abort, Ending, Phase, ScreenshotOp};
use super::select::{Released, Selection};
use crate::app::State;
use crate::app::focus::{FocusTarget, Hit};
use crate::app::overview::{ModeKey, Phase as OverviewPhase};
use crate::elements::scene::{ScanoutShape, SceneLayer, SceneScanoutShape};
use crate::input::OutputId;
use crate::wm::WindowId;

/// The right button (evdev's `BTN_RIGHT`).
const BTN_RIGHT: u32 = 0x111;
/// The left button (evdev's `BTN_LEFT`).
const BTN_LEFT: u32 = 0x110;

/// What a picture is made of.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Target {
    /// The whole desktop.
    Desktop,
    /// An area of it (one selected, an output).
    Area(Rect<i32, GlobalLogical>),
    /// The frame `area` of window `id`, which a click took: its going before the picture is
    /// read back fails it (CP-M6-4 I1-3).
    Window {
        id: WindowId,
        area: Rect<i32, GlobalLogical>,
    },
}

impl State {
    /// Starts the pick `request`, answered through `answer` (see [`self`](super::pick)).
    pub(crate) fn begin_pick(&mut self, request: PickRequest, answer: Answer<PickResult>) {
        self.follow_pick();
        let refused = if self.screenshots.pick.is_some() {
            Some(PickError::Busy)
        } else if self.session_locked() {
            Some(PickError::Failed("the session is locked".into()))
        } else if self.outputs.iter().next().is_none() {
            Some(PickError::Failed("there is no output".into()))
        } else if self.outputs.lit().next().is_none() {
            Some(PickError::Failed(
                "no output shows anything (kokeWM's VT is away, or every output is off)".into(),
            ))
        } else {
            None
        };
        if let Some(e) = refused {
            tracing::info!(id = request.id.get(), kind = ?request.kind, %e, "a pick is refused");
            answer.send(Err(e));
            return;
        }
        tracing::info!(id = request.id.get(), kind = ?request.kind, "a pick starts");
        self.agent_pause_input();
        self.screenshots.pick = Some(ScreenshotOp::new(request, answer));
        self.screenshots.selection = Selection::default();
        if self.overview_phase() != OverviewPhase::Inactive {
            self.cancel_overview();
        }
        self.end_pointer_grab();
        self.follow_focus();
        self.repoint();
        self.follow_pick();
    }

    /// The caller of pick `id` went: it ends unanswered (another pick's id is nothing).
    pub(crate) fn pick_abandoned(&mut self, id: PickId) {
        if self
            .screenshots
            .pick
            .as_ref()
            .is_some_and(|op| op.id() == id)
        {
            self.end_pick_with(Ending::CallerGone);
        }
    }

    /// Whether a pick owns the keyboard and the pointer (from its start until it is chosen
    /// or ends).
    pub(crate) fn screenshot_owns_input(&self) -> bool {
        self.screenshots
            .pick
            .as_ref()
            .is_some_and(ScreenshotOp::owns_input)
    }

    /// Whether a mode owns the keyboard: an overview mode (`app::overview`) or a pick.
    pub(crate) fn mode_owns_keyboard(&self) -> bool {
        self.overview_owns_keyboard() || self.screenshot_owns_input()
    }

    /// Whether a mode owns the pointer: an overview mode (`app::overview`; a mode of windows
    /// that gave the keyboard back keeps the pointer until its closing ends) or a pick.
    pub(crate) fn mode_owns_pointer(&self) -> bool {
        self.overview_owns_pointer() || self.screenshot_owns_input()
    }

    /// `why` ends the pick at once (see [`Abort`]): cancelled before it was chosen, failed
    /// while its picture is made.
    pub(crate) fn end_pick(&mut self, why: Abort) {
        self.end_pick_with(Ending::Aborted(why));
    }

    /// A key the pick owns, as the router passed it: Escape cancels (also while an overview
    /// mode closes first), Enter chooses the picture (the area held, else the desktop).
    pub(crate) fn screenshot_key(&mut self, key: &ModeKey) {
        if !key.pressed || !self.screenshot_owns_input() {
            return;
        }
        let has = |sym| key.syms.contains(&sym);
        if has(Keysym::Escape) {
            self.end_pick_with(Ending::Cancelled);
        } else if (has(Keysym::Return) || has(Keysym::KP_Enter))
            && self.active_pick_of(PickKind::Screenshot)
        {
            let target = self
                .screenshots
                .selection
                .held()
                .map_or(Target::Desktop, Target::Area);
            self.produce_pick(target);
        }
    }

    /// `button` went down on the cover (the `first` one down, or one more) and the press went
    /// to no client: a right press cancels the pick while it owns the input, also while an
    /// overview mode open when it started still closes (CP-M6-4 H1-2, as Escape: J-4706) and
    /// in the middle of a drag (J-4722); its release reaches no client either (Smithay's
    /// click grab keeps the surface the first press went to, none). The first press, the
    /// left one, starts a selection on an active pick.
    pub(crate) fn screenshot_pressed(&mut self, button: u32, first: bool) {
        if button == BTN_RIGHT && self.screenshot_owns_input() {
            self.end_pick_with(Ending::Cancelled);
            return;
        }
        if !first || !self.active_pick() {
            return;
        }
        if button == BTN_LEFT {
            if self.active_pick_of(PickKind::Color) {
                // m6-plan X4: a left click picks the color under the pointer (`super::color`).
                self.color_chosen();
            } else {
                let at = self.pointer_location();
                self.screenshots.selection.pressed(at);
            }
        }
    }

    /// The pointer moved to `at`: the area dragged follows it, and the window it is over
    /// is framed (the cover is drawn again when either changes).
    pub(crate) fn screenshot_pointer_moved(&mut self, at: Point<f64, GlobalLogical>) {
        if !self.active_pick() {
            return;
        }
        let dragged = self.screenshots.selection.moved(at);
        let candidate = self.pick_candidate(at);
        let framed = std::mem::replace(&mut self.screenshots.candidate, candidate) != candidate;
        if dragged || framed {
            self.redraw_moved();
        }
    }

    /// Every button is up again, the last release having gone to no client: what the left
    /// button's press made (see [`self`](super::pick)).
    pub(crate) fn screenshot_released(&mut self) {
        if !self.active_pick() {
            return;
        }
        let at = self.pointer_location();
        let released = self.screenshots.selection.released(at);
        self.redraw_moved();
        let kind = self.screenshots.pick.as_ref().map(ScreenshotOp::kind);
        match (kind, released) {
            (Some(PickKind::Area), Released::Area(area)) => self.answer_area(area),
            (Some(PickKind::Screenshot), Released::Click(at)) => {
                let target = self
                    .pick_window_at(at)
                    .and_then(|id| {
                        self.window_shot_rect(id, true)
                            .map(|area| Target::Window { id, area })
                    })
                    .or_else(|| self.output_rect_at(at).map(Target::Area));
                if let Some(target) = target {
                    self.produce_pick(target);
                }
            }
            _ => {}
        }
    }

    /// The cover output `id` shows: the pick's while it is active, else none.
    pub(crate) fn screenshot_cover(&mut self, id: OutputId) -> Vec<SceneScanoutShape> {
        if !self.active_pick() {
            return Vec::new();
        }
        let shapes = if self.active_pick_of(PickKind::Color) {
            // m6-plan X4: the color pick dims nothing; its magnifier is its cover.
            self.color_pick_shapes(id)
        } else {
            self.cover_shapes(id)
        };
        let ids = &mut self.screenshots.cover_ids;
        if ids.len() < shapes.len() {
            ids.resize_with(shapes.len(), smithay::backend::renderer::element::Id::new);
        }
        shapes
            .into_iter()
            .zip(ids.iter())
            .map(|(shape, id)| SceneScanoutShape {
                id: id.clone(),
                shape,
            })
            .collect()
    }

    /// The shapes of the cover of a pick that selects on output `id` (X3): the dim, the area
    /// held or dragged with its handles and size, else the window a click would take.
    fn cover_shapes(&self, id: OutputId) -> Vec<ScanoutShape> {
        let Some(frame) = self.output_frame(id) else {
            return Vec::new();
        };
        let area = self.screenshots.selection.area();
        let candidate = if self.screenshots.selection.has_area() {
            None
        } else {
            self.pick_candidate(self.pointer_location())
                .and_then(|id| self.window_shot_rect(id, true))
        };
        let desktop = self
            .outputs
            .iter()
            .map(|(_, entry)| entry.frame.logical_rect().to_f64())
            .collect();
        let cover = Cover {
            area,
            label: area.and_then(|a| self.pick_picture_size(a)),
            candidate,
            desktop,
        };
        cover.shapes(frame.logical_rect().to_f64())
    }

    /// Output `id` went, from `gone` on the desktop: a pick that is not chosen yet ends
    /// ([`Abort::OutputGone`]) if the area selected was on it, or if no output is left;
    /// otherwise it goes on over the outputs left. A picture under way fails if it was one of
    /// its outputs (`app::screenshot`'s shot).
    pub(crate) fn screenshot_output_gone(&mut self, id: OutputId, gone: Rect<i32, GlobalLogical>) {
        let Some(op) = self.screenshots.pick.as_ref() else {
            return;
        };
        if !op.owns_input() {
            return;
        }
        let on_it = self
            .screenshots
            .selection
            .area()
            .is_some_and(|area| area.intersects(&gone));
        if on_it || self.outputs.iter().next().is_none() {
            tracing::info!(output = ?id, "the output under the pick went");
            self.end_pick(Abort::OutputGone);
        } else {
            self.redraw_moved();
        }
    }

    /// Follows the pick (once per loop iteration, and as it starts): it is done once it was
    /// answered (its writer's picture, or an area or a color picked), or ends once its caller
    /// stopped waiting; a pick waiting for an overview mode to close is active once the mode
    /// is inactive.
    pub(super) fn follow_pick(&mut self) {
        let Some(op) = self.screenshots.pick.as_mut() else {
            return;
        };
        if let Some(was) = op.settle() {
            self.pick_ended(was);
            return;
        }
        let closed = self.overview_phase() == OverviewPhase::Inactive;
        if let Some(op) = self.screenshots.pick.as_mut()
            && closed
            && op.opened()
        {
            tracing::debug!(id = op.id().get(), "a pick is active");
            self.redraw_moved();
        }
    }

    /// Whether a pick is active (the user picks).
    fn active_pick(&self) -> bool {
        self.screenshots
            .pick
            .as_ref()
            .is_some_and(|op| op.phase() == Phase::Active)
    }

    /// Whether a pick of `kind` is active.
    fn active_pick_of(&self, kind: PickKind) -> bool {
        self.active_pick()
            && self
                .screenshots
                .pick
                .as_ref()
                .is_some_and(|op| op.kind() == kind)
    }

    /// The window a click at `at` would take (a picture's pick with no area selected).
    fn pick_candidate(&self, at: Point<f64, GlobalLogical>) -> Option<WindowId> {
        if !self.active_pick_of(PickKind::Screenshot) || self.screenshots.selection.has_area() {
            return None;
        }
        self.pick_window_at(at)
    }

    /// The window under `at` as the clients would have it without the cover, front to back:
    /// none under an overlay layer surface (a panel is no window: the screen; J-4702), a
    /// fullscreen window, none under a top layer surface, else the first shown window whose
    /// frame holds it. A layer surface counts where its input region takes the pointer.
    fn pick_window_at(&self, at: Point<f64, GlobalLogical>) -> Option<WindowId> {
        if self.layer_hit(SceneLayer::Overlay, at).is_some() {
            return None;
        }
        if let Some(Hit::Surface {
            target: FocusTarget::Window(id),
            ..
        }) = self.fullscreen_hit(at)
        {
            return Some(id);
        }
        if self.layer_hit(SceneLayer::Top, at).is_some() {
            return None;
        }
        self.windows.shown().map(|(id, _, _)| id).find(|&id| {
            self.window_shot_rect(id, true)
                .is_some_and(|r| r.to_f64().contains_point(at))
        })
    }

    /// The output's rectangle under `at`.
    fn output_rect_at(&self, at: Point<f64, GlobalLogical>) -> Option<Rect<i32, GlobalLogical>> {
        self.outputs
            .iter()
            .map(|(_, entry)| entry.frame.logical_rect())
            .find(|r| r.to_f64().contains_point(at))
    }

    /// The size in pixels of the picture `area` makes (the label's), within the limits.
    fn pick_picture_size(&self, area: Rect<i32, GlobalLogical>) -> Option<(u32, u32)> {
        let shot = self.shot_area(ShotKind::Area(shot_area(area)?)).ok()?;
        PictureSize::fit(shot, self.scales_under(shot))
            .ok()
            .map(|(_, size)| (size.width, size.height))
    }

    /// The user dragged out `area` for an area's pick: it is the answer, and the pick ends
    /// (also when its caller stopped waiting: the answer was not sent).
    fn answer_area(&mut self, area: Rect<i32, GlobalLogical>) {
        let Some(picked) = shot_area(area) else {
            return;
        };
        let Some(op) = self.screenshots.pick.as_mut() else {
            return;
        };
        tracing::info!(id = op.id().get(), ?area, "a pick's area is picked");
        op.pick(Picked::Area(picked));
        self.follow_pick();
    }

    /// `ending` ends the pick, if one is under way.
    fn end_pick_with(&mut self, ending: Ending) {
        let Some(op) = self.screenshots.pick.as_mut() else {
            return;
        };
        let (id, kind) = (op.id(), op.kind());
        if let Some(was) = op.end(ending) {
            tracing::info!(id = id.get(), ?kind, ?ending, phase = ?was, "a pick ends");
            self.pick_ended(was);
        }
    }

    /// The pick ended from `was`: it is forgotten with what its color readback holds, the
    /// input it owned goes back to the clients and its cover goes, or the picture it made is
    /// dropped (logged if it was the answer).
    fn pick_ended(&mut self, was: Phase) {
        if let Some(op) = self.screenshots.pick.take()
            && let Some(picture) = op.answered_picture()
        {
            tracing::info!(
                id = op.id().get(),
                width = picture.width,
                height = picture.height,
                scale = picture.scale,
                logical = %format_args!("{}x{}", picture.logical.0, picture.logical.1),
                outputs = %picture.outputs_text(),
                "a pick's picture is answered"
            );
        }
        self.color_pick_ended();
        self.screenshots.selection = Selection::default();
        self.screenshots.candidate = None;
        self.screenshots
            .pending
            .retain(|shot| !matches!(shot.answer, ShotTo::Pick(_)));
        if matches!(was, Phase::Waiting | Phase::Active) {
            self.give_pick_input_back();
        }
    }

    /// The input the pick owned is the clients' again, and its cover goes.
    fn give_pick_input_back(&mut self) {
        self.follow_focus();
        self.refresh_pointer();
        self.redraw_moved();
    }

    /// The user chose the picture of `target` for the active pick: the cover goes and the
    /// input is the clients' again, then the area is drawn as a shot whose writer answers
    /// the pick. An area no output shows, or past the limits, fails it.
    fn produce_pick(&mut self, target: Target) {
        let Some(op) = self.screenshots.pick.as_mut() else {
            return;
        };
        if !op.produce() {
            return;
        }
        let answer = op.answer();
        tracing::info!(id = op.id().get(), ?target, "a pick's picture is made");
        self.screenshots.selection = Selection::default();
        self.screenshots.candidate = None;
        self.give_pick_input_back();
        let to = ShotTo::Pick(answer);
        let (kind, window) = match target {
            Target::Desktop => (Some(ShotKind::Screen), None),
            Target::Area(area) => (shot_area(area).map(ShotKind::Area), None),
            Target::Window { id, area } => (shot_area(area).map(ShotKind::Area), Some(id)),
        };
        let started = match kind.map(|kind| self.shot_area(kind)) {
            Some(Ok(area)) => {
                let name = ShotName::parse("Screenshot").expect("a bare file name");
                self.start_shot(area, false, name, window, to)
            }
            Some(Err(e)) => Err((e, to)),
            None => Err((
                koke_dbus::mutter::ShotError("the area has no pixel".into()),
                to,
            )),
        };
        if let Err((e, to)) = started {
            tracing::warn!(%e, "a pick's picture cannot be made");
            to.send(Err(e));
            self.follow_pick();
        }
    }
}

/// `area` as the D-Bus faces have it.
fn shot_area(area: Rect<i32, GlobalLogical>) -> Option<ShotArea> {
    Some(ShotArea {
        x: area.left(),
        y: area.top(),
        width: u32::try_from(area.width()).ok().filter(|w| *w > 0)?,
        height: u32::try_from(area.height()).ok().filter(|h| *h > 0)?,
    })
}

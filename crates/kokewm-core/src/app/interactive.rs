// SPDX-License-Identifier: GPL-3.0-or-later
//! The user's move and resize of a window (m2-plan 3.9, 3.17), with kokeWM's own pointer
//! grab: it starts at once (from Mod+drag, a client's request, or a decoration through
//! [`State::begin_interactive`]) and the policy is told; the window follows the pointer
//! until every button is up, and the policy may end it early (`CancelInteractive`).
//!
//! - A move places the window as the pointer goes, and its surfaces learn where it is as
//!   it goes (m2-plan 3.17): the outputs they enter and leave, and the scale of the window's
//!   output, chosen again with its hysteresis (`app::windows`). The drop tells them nothing
//!   new.
//! - A resize asks the client for sizes within its limits (configures with the `resizing`
//!   state), and places the window as the client takes them, keeping the edges the resize
//!   does not move where they were; until the commit of the last configure, after the drop.
//! - While the grab lasts, no client gets the pointer, not even the press or release of the
//!   drag (a cancelled drag swallows the rest of its click), and the cursor is kokeWM's: a
//!   closed hand for a move, the resize arrow of the edges for a resize. When it ends, the
//!   pointer goes back to the surface under it. A popup grab ends as the drag starts.
//! - Window rectangles are frames (`app::windows`): a resize asks the client for the frame
//!   without its decoration, and keeps the client's size limits with the decoration added.
//!
//! Mod+left drag moves and Mod+right drag resizes from the corner nearest the pointer
//! (m2-plan appendix A): kokeWM's own pointer bindings, with the configuration's Mod, which
//! the policy learns of from `InteractiveStarted` like any other move or resize.
//!
//! A move changes the size mode of its window too (`snap`, the user's request of
//! 2026-10-07, ADR-022 decision 11): dropped in a snap zone of an output, the window is
//! maximized there or snapped to a part of it; a maximized or snapped window moves out of it,
//! at its own size under the pointer.
//!
//! The window a move drags is never hidden by its group meanwhile (`wm::Windows`); dropped
//! on another output than the one it started on, or snapped there, it goes into the group
//! that output shows (m4-stage2-freeze 7.1, as Wayfire does) as it gets there (a snap's
//! place may wait for the window's size: the group waits with it), and the policy sees so in
//! the change it is told once the window is there. No group hides it at the drop, nor while a
//! snap's place waits: it keeps the focus.
//!
//! The window's simulation (`app::effects::simulations`) runs on a move and on a resize alike
//! (U2, CX8-1): its rule's pick at the start grabs the mesh where the pointer is, the move's
//! places (a resize's, as the client takes its sizes, also once the policy or the outputs
//! placed the window mid-resize) reach the mesh, and the end lets it go (a cancel too); a
//! window let go that still wobbles springs into a place made afterwards.
//!
//! The effects that follow a move learn how fast the pointer takes the window ([`velocity`]:
//! held, at the release, none for a cancel; m7-plan 4.4), as
//! [`State::interaction_following`] tells: a window's declared effect holds its bound
//! channels where the move or resize is while it goes on, and they return at the release's
//! velocity, read as it ends (J-6146), or still for a cancel.
//!
//! The grab's callbacks run inside Smithay's pointer: what they do must not use the pointer
//! (its lock is held). What follows a move's step and the end of a grab waits for
//! [`State::finish_interactive`], which the input path calls after it hands each event to the
//! pointer.

mod snap;
mod velocity;

use std::collections::{BTreeMap, BTreeSet};

use koke_geom::{GlobalLogical, Point, Rect, Scale120, Size};
use koke_time::Clock as _;
use smithay::input::SeatHandler;
use smithay::input::keyboard::ModifiersState;
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorIcon, Focus, GestureHoldBeginEvent, GestureHoldEndEvent,
    GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
    GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData, MotionEvent, PointerGrab,
    PointerInnerHandle, RelativeMotionEvent,
};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::{SurfaceCachedState, ToplevelSurface};

use super::State;
use super::arrange::{Batch, Held};
use super::effects::Effect as HeavyEffect;
use super::policy::bridge::{Change, Effect};
use crate::decor::Insets;
use crate::fx::SimulationChoice;
use crate::fx::cpu_watch::Declaration;
use crate::geom_bridge::global_point_f64_from_smithay;
use crate::input::OutputId;
use crate::input::binding::ModKey;
use crate::wm::interactive::{Drag, Interaction, ResizeEdges, SizeLimits};
use crate::wm::ops::{WindowMode, WmOp};
use crate::wm::snap::{Grip, far_enough};
use crate::wm::{ArrivalTicket, WindowId};
use snap::{SnapPreview, Snapped};
pub(crate) use velocity::Following;

/// The left button (linux/input-event-codes.h): Mod with it moves a window.
const BTN_LEFT: u32 = 0x110;
/// The right button: Mod with it resizes a window.
const BTN_RIGHT: u32 = 0x111;

/// The move or resize going on (one at a time), and the windows a resize still places.
#[derive(Debug, Default)]
pub(super) struct InteractiveState {
    drag: Option<Dragging>,
    /// kokeWM's grab of the pointer ended inside a pointer call.
    released: bool,
    /// A move placed its window inside a pointer call.
    moved: bool,
    /// The windows a resize places as their clients take its sizes.
    anchors: BTreeMap<WindowId, Anchor>,
    /// Where a drop now would maximize the moving window, as its output shows it.
    preview: Option<SnapPreview>,
    /// The pointer's samples during the move or resize going on.
    tracked: Option<velocity::Tracked>,
    /// The input time of the release that ended kokeWM's grab, inside a pointer call.
    released_at: Option<u64>,
    /// The move or resize going on ends with no drop and no velocity.
    cancelling: bool,
    /// How the latest move or resize that ended went.
    ended: Option<Following>,
    /// What the window of the move or resize going on does meanwhile, as its rule picked it
    /// when it started (m7-plan 4.5: `app::effects::simulations`).
    picked: Option<(WindowId, SimulationChoice)>,
}

#[derive(Copy, Clone, Debug)]
struct Dragging {
    window: WindowId,
    drag: Drag,
    /// Where the grab saw the pointer last.
    pointer: Point<f64, GlobalLogical>,
    stage: Stage,
    /// Where the window goes back to from a maximize at the drop: where it was at its own
    /// size before the move (a maximized window: before its maximize).
    restore: Option<Rect<f64, GlobalLogical>>,
    /// The output the window was on when the move started.
    from: Option<OutputId>,
}

/// How far a move took a maximized window out of its maximize.
#[derive(Copy, Clone, Debug, PartialEq)]
enum Stage {
    /// The window follows the pointer: a resize, or a move of a window at its own size.
    Following,
    /// A maximized or snapped window stays until the pointer goes far enough from the press.
    Maximized(Grip),
    /// The pointer went far enough: [`State::finish_interactive`] asks for the window's own
    /// size.
    Leaving(Grip),
    /// The window was asked for its own size, and stays until it is placed (once its client
    /// took the size, or at the batch's deadline): then it goes under the pointer, held by
    /// the grip, and follows it ([`Stage::Held`]).
    Restoring(Grip),
    /// The window follows the pointer, held by the grip: placed by other means, or at
    /// another size its client took (after the batch's deadline, or having left the
    /// maximize itself), it goes under the pointer again at the size it has.
    Held(Grip),
}

#[derive(Copy, Clone, Debug)]
struct Anchor {
    drag: Drag,
    /// The resize's last configure, once it ended: its commit ends the anchoring.
    last: Option<Serial>,
}

impl InteractiveState {
    /// Whether a move or resize goes on.
    pub(super) fn is_active(&self) -> bool {
        self.drag.is_some()
    }

    /// The cursor of the move or resize going on.
    pub(super) fn cursor(&self) -> Option<CursorIcon> {
        self.drag.map(|d| match d.drag.interaction() {
            Interaction::Move => CursorIcon::Grabbing,
            Interaction::Resize(edges) => resize_cursor(edges),
        })
    }

    /// Window `id` was placed by other means (the policy's command): a resize no longer
    /// places it.
    pub(super) fn unanchor(&mut self, id: WindowId) {
        self.anchors.remove(&id);
    }

    /// The declared simulations the app holds now are `held`: the move going on whose pick is
    /// another (forgotten, or of an earlier revision) wobbles no more until it ends.
    pub(super) fn keep_picked(&mut self, held: &BTreeSet<Declaration>) {
        if let Some((_, choice)) = &mut self.picked
            && let SimulationChoice::Declared(sim) = choice
            && !held.contains(&sim.declaration())
        {
            *choice = SimulationChoice::None;
        }
    }

    /// kokeWM lets the pointer's buttons go without the user's release (the session paused
    /// or locked): the move this ends is no drop, and maximizes nothing (`snap`).
    pub(super) fn forget_snap(&mut self) {
        self.preview = None;
        self.cancelling = self.drag.is_some();
    }
}

/// kokeWM's grab of the pointer while the user moves or resizes `window`.
struct InteractiveGrab {
    start: GrabStartData<State>,
    window: WindowId,
}

impl State {
    /// Starts moving or resizing window `id` with the pointer, which holds `button` down
    /// (the press that starts it): the seam that Mod+drag, a client's request and the
    /// decorations start a move or resize with. The window must be shown at its own size, or
    /// maximized for a move (which takes it out of its maximize: `snap`), and no other move or
    /// resize go on. The policy is told. Returns whether it started.
    pub(crate) fn begin_interactive(
        &mut self,
        id: WindowId,
        interaction: Interaction,
        button: u32,
    ) -> bool {
        if self.agent_blocked(id) || self.interactive.drag.is_some() {
            return false;
        }
        let (Some(start), Some(window)) = (
            self.windows
                .rect(id)
                .filter(|_| self.windows.shown_at(id).is_some()),
            self.windows.get(id).map(|r| r.window().clone()),
        ) else {
            return false;
        };
        let Some(toplevel) = window.toplevel().cloned() else {
            return false;
        };
        let pointer = self.pointer_location();
        let snapped = self.windows.is_snapped(id);
        let (stage, restore) = match (self.windows.mode(id), interaction) {
            (Some(WindowMode::Normal), Interaction::Move) if snapped => {
                (Stage::Maximized(Grip::new(start, pointer)), None)
            }
            (Some(WindowMode::Normal), _) => (Stage::Following, Some(start)),
            (Some(WindowMode::Maximized), Interaction::Move) => {
                (Stage::Maximized(Grip::new(start, pointer)), None)
            }
            _ => return false,
        };
        if snapped && interaction != Interaction::Move {
            self.forget_snapped(id);
        }
        let drag = Drag::new(
            interaction,
            start,
            pointer,
            size_limits(&toplevel, self.shown_insets(&window)),
            self.fx.window_turn(id),
        );
        self.interactive.drag = Some(Dragging {
            window: id,
            drag,
            pointer,
            stage,
            restore,
            from: self.windows.output_of(id),
        });
        self.interactive.tracked = Some(velocity::Tracked::new(id));
        self.interactive.released_at = None;
        self.interactive.cancelling = false;
        let picked = self.pick_move(id);
        self.interactive.picked = Some((id, picked));
        // The window follows the pointer where it rests: its crossfade (and its unsnap's, or
        // a maximize's end, which seed none) ends now.
        self.fx.end_crossfade(id, self.clock.now());
        self.decoration_interactive(id, interaction, true);
        if interaction == Interaction::Move {
            self.windows.set_dragged(Some(id));
        }
        if stage == Stage::Following {
            self.wobble(id, start);
        }
        if let Interaction::Resize(_) = interaction {
            self.interactive
                .anchors
                .insert(id, Anchor { drag, last: None });
            let size = self.client_size(&window, start.size());
            toplevel.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Resizing);
                state.size = Some(size);
            });
            toplevel.send_pending_configure();
        }
        let pointer = self.seat.pointer.clone();
        let grab = InteractiveGrab {
            start: GrabStartData {
                // No surface: the grab outlives a window that goes (`forget_interactive`)
                // until the buttons are up, and holds none of its surfaces.
                focus: None,
                button,
                location: pointer.current_location(),
            },
            window: id,
        };
        pointer.set_grab(self, grab, SERIAL_COUNTER.next_serial(), Focus::Clear);
        // A popup's grab ends: this grab took the pointer from it.
        self.follow_focus();
        self.override_cursor(self.interactive.cursor());
        self.tell_held_move_end(id);
        self.tell_policy(Change::InteractiveStarted(id, interaction));
        self.poll_policy();
        true
    }

    /// What Mod with `button` pressed on window `id` starts (m2-plan appendix A), if Mod
    /// is held: the left button moves, the right one resizes from the corner nearest the
    /// pointer.
    pub(super) fn pointer_binding(&self, button: u32, id: WindowId) -> Option<Interaction> {
        let mod_key = self.config_bindings().table.mod_key();
        if !mod_held(&self.seat.keyboard.modifier_state(), mod_key) {
            return None;
        }
        match button {
            BTN_LEFT => Some(Interaction::Move),
            BTN_RIGHT => {
                let rect = self.windows.rect(id)?;
                Some(Interaction::Resize(ResizeEdges::nearest_corner(
                    rect,
                    self.window_input_point(id, self.pointer_location())?,
                )))
            }
            _ => None,
        }
    }

    /// The client of `toplevel` asked to move or resize it from the press of `serial`: it
    /// starts if that press is the one the pointer holds now, on one of the client's
    /// surfaces (as Smithay's examples check).
    pub(super) fn client_interactive(
        &mut self,
        toplevel: &ToplevelSurface,
        serial: Serial,
        interaction: Interaction,
    ) {
        let pointer = self.seat.pointer.clone();
        if !pointer.has_grab(serial) {
            tracing::debug!("a move or resize request names no press the pointer holds");
            return;
        }
        let Some(start) = pointer.grab_start_data() else {
            return;
        };
        let surface = toplevel.wl_surface();
        let pressed_on_client = start
            .focus
            .as_ref()
            .is_some_and(|(focus, _)| focus.id().same_client_as(&surface.id()));
        if let Some(id) = self.window_of(surface)
            && pressed_on_client
        {
            self.begin_interactive(id, interaction, start.button);
        }
    }

    /// The policy ends the user's move or resize of window `id`: it stays where it went,
    /// and the grab swallows the rest of its click.
    pub(super) fn cancel_interactive(&mut self, id: WindowId) {
        if let Some(dragging) = self.interactive.drag.filter(|d| d.window == id) {
            self.interactive.drag = None;
            self.interactive.cancelling = true;
            self.end_drag(dragging);
        }
    }

    /// How the move or resize of window `id` goes for the effects that follow it: held now,
    /// or how the latest one ended (`None`: none since its last start, or of another window).
    pub(crate) fn interaction_following(&self, id: WindowId) -> Option<Following> {
        match &self.interactive.tracked {
            Some(tracked) if tracked.window() == id => Some(tracked.held()),
            _ => self.interactive.ended.filter(|ended| ended.window == id),
        }
    }

    /// The declared effect that follows window `window`'s move or resize (its bindings:
    /// m7-plan 4.4's Interaction) holds where the interaction put the window now, `rect`, at
    /// the pointer's velocity: the window's place from the move's start, or its size from the
    /// resize's.
    fn hold_following_effect(&mut self, window: WindowId, rect: Rect<f64, GlobalLogical>) {
        let Some(dragging) = self.interactive.drag.filter(|d| d.window == window) else {
            return;
        };
        if let Some(following) = self.interaction_following(window) {
            self.hold_effect_at(window, dragging.drag, rect, following.velocity);
        }
    }

    /// Window `window`'s declared effect holds the reading of `drag` with the window at
    /// `rect`, the pointer at `velocity`: a resize's rate is its size's, which grows as the
    /// pointer takes a right or bottom edge on and a left or top edge back (the unit of its
    /// reading, as the decorations' `WindowResize` reads it).
    fn hold_effect_at(
        &mut self,
        window: WindowId,
        drag: Drag,
        rect: Rect<f64, GlobalLogical>,
        velocity: [f64; 2],
    ) {
        let start = drag.start();
        let rate = |back: bool, on: bool, v: f64| match (back, on) {
            (_, true) => v,
            (true, false) => -v,
            (false, false) => 0.0,
        };
        let (offset, velocity) = match drag.interaction() {
            Interaction::Move => (
                [rect.left() - start.left(), rect.top() - start.top()],
                velocity,
            ),
            Interaction::Resize(edges) => (
                [rect.width() - start.width(), rect.height() - start.height()],
                [
                    rate(edges.left, edges.right, velocity[0]),
                    rate(edges.top, edges.bottom, velocity[1]),
                ],
            ),
        };
        let input = koke_ui::animate::Input {
            offset,
            velocity,
            angle: None,
        };
        let now = self.clock.now();
        self.fx
            .hold_effect(window, binding_source(drag.interaction()), input, now);
    }

    /// The move or resize `drag` of window `window` just ended: the declared effect that
    /// follows it returns to its rest values, at the velocity of the release read now, as it
    /// ends (J-6146: a later read would see the next move's), or still for a cancel.
    fn release_following_effect(&mut self, window: WindowId, drag: Drag) {
        let Some(following) = self.interaction_following(window) else {
            return;
        };
        let cancel = match following.phase {
            velocity::FollowPhase::Held => return,
            velocity::FollowPhase::Released => {
                if let Some(rect) = self.windows.rect(window) {
                    self.hold_effect_at(window, drag, rect, following.velocity);
                }
                false
            }
            velocity::FollowPhase::Cancelled => true,
        };
        let now = self.clock.now();
        self.fx
            .release_effect(window, binding_source(drag.interaction()), cancel, now);
    }

    /// The move or resize going on ended: how it went, from its samples ([`velocity`]).
    fn interaction_ended(&mut self) {
        let cancelled = std::mem::take(&mut self.interactive.cancelling);
        let released_at = self.interactive.released_at.take();
        if let Some(tracked) = self.interactive.tracked.take() {
            self.interactive.ended = Some(if cancelled {
                tracked.cancelled()
            } else {
                tracked.released(released_at)
            });
        }
    }

    /// Does what follows the pointer call that came before, outside the pointer: a
    /// maximized window the pointer took far enough is asked for its own size; the surfaces
    /// of a window the move placed learn where it is now; if kokeWM's grab of the pointer
    /// ended, the move or resize ends (a drop at the top edge of an output maximizes the
    /// window there), a focus that changes with it is told, and the pointer goes back to the
    /// surface under it.
    pub(super) fn finish_interactive(&mut self) {
        self.leave_maximize();
        if std::mem::take(&mut self.interactive.moved)
            && let Some(Dragging { window, .. }) = self.interactive.drag
        {
            self.show_on_outputs(window);
        }
        if !std::mem::take(&mut self.interactive.released) {
            return;
        }
        if let Some(dragging) = self.interactive.drag.take() {
            let focus = self.windows.focus();
            let mut batch = Batch::default();
            let snapped = self.snap_dropped(&dragging, &mut batch);
            self.end_drag_snapped(dragging, snapped, batch);
            // It gives the pointer to what is under it as well.
            self.tell_focus_change(focus);
        } else {
            self.refresh_pointer();
        }
        self.poll_policy();
    }

    /// Window `id` went: its move or resize ends (the grab swallows the rest of its click).
    pub(super) fn forget_interactive(&mut self, id: WindowId) {
        if let Some(dragging) = self.interactive.drag.filter(|d| d.window == id) {
            self.interactive.drag = None;
            self.interactive.cancelling = true;
            self.interaction_ended();
            self.release_following_effect(id, dragging.drag);
            self.interactive.preview = None;
            self.windows.set_dragged(None);
            self.override_cursor(None);
            self.redraw_scene();
        }
        self.interactive.anchors.remove(&id);
    }

    /// Window `id` was placed by other means (the policy's command, a batch that waited for
    /// its size): a resize no longer places it, and a window going back to its own size
    /// under the pointer goes there now ([`Stage::Restoring`], [`Stage::Held`]).
    pub(super) fn placed_elsewhere(&mut self, id: WindowId) {
        self.interactive.unanchor(id);
        let _placed = self.follow_restored(id);
        self.wobble_placed(id);
    }

    /// Window `id` was placed by other means (a snap, a maximize, the policy, the outputs): a
    /// mesh let go that still wobbles springs into its new place, and so does one a resize
    /// holds, which no longer places it (a move's held mesh goes where the pointer puts it).
    pub(super) fn wobble_placed(&mut self, id: WindowId) {
        if self.fx.wobbles(id)
            && (!self.fx.holds(id) || self.resizing(id))
            && let Some(rect) = self.windows.rect(id)
        {
            let scale = self.wobble_scale(id);
            self.fx.drag_to(id, rect, scale, self.clock.now());
        }
    }

    /// Whether the pointer resizes window `id` now.
    fn resizing(&self, id: WindowId) -> bool {
        self.interactive
            .drag
            .is_some_and(|d| d.window == id && d.drag.interaction() != Interaction::Move)
    }

    /// Keep the active resize and its pending commits on the same axes after a reset.
    pub(super) fn straighten_resize(&mut self) {
        let Some(dragging) = &mut self.interactive.drag else {
            return;
        };
        let id = dragging.window;
        if let Some(frame) = self.windows.rect(id)
            && let Some(drag) =
                dragging
                    .drag
                    .reoriented_resize(frame, dragging.pointer, self.fx.window_turn(id))
        {
            dragging.drag = drag;
            if let Some(anchor) = self.interactive.anchors.get_mut(&id) {
                anchor.drag = drag;
            }
        }
    }

    /// Places window `id`, which a resize may still place, as its client took the size of
    /// its latest commit (whose acked configure is `acked`).
    pub(super) fn anchor_resized(&mut self, id: WindowId, acked: Option<Serial>) {
        let Some(&Anchor { drag, last }) = self.interactive.anchors.get(&id) else {
            self.resized_unanchored(id);
            return;
        };
        if let Some(record) = self.windows.get(id) {
            let size = self.frame_size(record.window());
            let origin = drag.origin_for(size);
            if self.windows.position(id) != Some(origin)
                && let Ok(rect) = Rect::new(origin, size)
                && self.windows.apply(WmOp::Place(id, rect)).is_ok()
            {
                self.reconstrain_popups(id);
                self.redraw_scene();
            }
            // The size the client took, before the window manager takes it.
            if let Ok(rect) = Rect::new(origin, size) {
                self.hold_following_effect(id, rect);
                self.wobble_resized(id, rect);
            }
        }
        if let (Some(last), Some(acked)) = (last, acked)
            && acked >= last
        {
            self.interactive.anchors.remove(&id);
        }
    }

    /// The pointer went to `at` while the grab of window `window` lasts. Inside the
    /// pointer: nothing here uses it. A moved window's surfaces learn where it went after
    /// the pointer call ([`Self::finish_interactive`]): telling them may answer their frame
    /// callbacks at once, which applies the commits those held back, and a commit's handling
    /// uses the pointer. A maximized window does not follow the pointer until it is at its
    /// own size: the pointer going far enough only marks it ([`Stage::Leaving`]), and
    /// [`Self::finish_interactive`] asks for that size.
    fn drag_to(&mut self, window: WindowId, at: Point<f64, GlobalLogical>, time_us: u64) {
        if let Some(tracked) = self
            .interactive
            .tracked
            .as_mut()
            .filter(|t| t.window() == window)
        {
            tracked.moved(time_us, at);
        }
        let Some(dragging) = self
            .interactive
            .drag
            .as_mut()
            .filter(|d| d.window == window)
        else {
            return;
        };
        dragging.pointer = at;
        let drag = dragging.drag;
        match dragging.stage {
            Stage::Following | Stage::Held(_) => {}
            Stage::Maximized(grip) => {
                if far_enough(drag.pointer(), at) {
                    dragging.stage = Stage::Leaving(grip);
                }
                return;
            }
            Stage::Leaving(_) | Stage::Restoring(_) => return,
        }
        let Some(rect) = drag.rect_at(at) else {
            return;
        };
        match drag.interaction() {
            Interaction::Move => {
                let output_before = self.windows.output_of(window);
                if self.windows.apply(WmOp::Place(window, rect)).is_ok() {
                    // Taken to another output, it leaves the slide of the one it left (as a
                    // place does: CP-M4-3 Q2-3; J-1255).
                    if self.windows.output_of(window) != output_before {
                        self.fx.detach_slide(window, self.clock.now());
                    }
                    self.interactive.moved = true;
                    self.wobble(window, rect);
                    self.hold_following_effect(window, rect);
                    self.preview_snap(drag, at);
                    self.redraw_scene();
                }
            }
            Interaction::Resize(_) => {
                if let Some(record) = self.windows.get(window)
                    && let Some(toplevel) = record.window().toplevel()
                {
                    let size = self.client_size(record.window(), rect.size());
                    toplevel.with_pending_state(|state| state.size = Some(size));
                    toplevel.send_pending_configure();
                }
            }
        }
    }

    /// Ends a move or resize that no zone snapped (see [`Self::end_drag_snapped`]).
    fn end_drag(&mut self, dragging: Dragging) {
        self.end_drag_snapped(dragging, None, Batch::default());
    }

    /// Ends a move or resize: a resize's last configure goes out without the `resizing`
    /// state, a move dropped on another output (or snapped there by `batch`) puts the window
    /// into the group that output shows, the window's reactive popups are put again and its
    /// surfaces learn which outputs they are on, the snap preview goes, the cursor is the
    /// client's again, and, once `batch` applied, the policy is told where the window went
    /// (and the zone that snapped it, if one did). A move's drop settles the window's home on
    /// the output it lands on: the zone's, if one snapped it (`wm::Windows::drop_onto`).
    ///
    /// The window joins its new group before it stops being dragged, and one a snap still
    /// places is not hidden by its group meanwhile (`wm::Windows::drop_onto`): no group hides
    /// it at the drop, so that it keeps the focus (the user's report of 2026-12-17). Its
    /// callers tell a focus the end changes all the same ([`Self::finish_interactive`] for a
    /// release, the batch of a policy's cancel).
    fn end_drag_snapped(
        &mut self,
        Dragging {
            window,
            drag,
            from,
            stage,
            ..
        }: Dragging,
        snapped: Option<Snapped>,
        mut batch: Batch,
    ) {
        self.interactive.picked = None;
        self.interaction_ended();
        self.release_following_effect(window, drag);
        // A window dropped (and not snapped) before it went back to its own size goes where
        // that place puts it, once its client took the size: the move ends with that place.
        let restoring = drag.interaction() == Interaction::Move
            && snapped.is_none()
            && matches!(stage, Stage::Restoring(_))
            && self.held_place(window).is_some();
        if restoring {
            self.join_where_restored(window, from);
        } else if drag.interaction() == Interaction::Move {
            let on = match snapped {
                Some(snapped) => Some(snapped.output),
                None => self.windows.output_of(window),
            };
            let arrival = snapped.and_then(|snapped| snapped.arrival);
            self.join_dropped_group(window, on, from, arrival, &mut batch);
        }
        self.windows.set_dragged(None);
        self.decoration_interactive(window, drag.interaction(), false);
        self.fx.release(window, self.clock.now());
        if let Interaction::Resize(_) = drag.interaction()
            && let Some(toplevel) = self.windows.get(window).and_then(|r| r.window().toplevel())
        {
            toplevel.with_pending_state(|state| state.states.unset(xdg_toplevel::State::Resizing));
            match toplevel.send_pending_configure() {
                Some(last) => {
                    if let Some(anchor) = self.interactive.anchors.get_mut(&window) {
                        anchor.last = Some(last);
                    }
                }
                None => {
                    self.interactive.anchors.remove(&window);
                }
            }
        }
        self.reconstrain_popups(window);
        self.show_on_outputs(window);
        self.interactive.preview = None;
        self.override_cursor(None);
        self.redraw_scene();
        let ended = Held::Tell(Change::Interactive(window, snapped.map(|s| s.zone)));
        let ended = if restoring {
            self.txns.hold_with(|held| held.places(window), ended)
        } else {
            Some(ended)
        };
        if let Some(Held::Tell(change)) = ended {
            batch.tell(change);
        }
        self.commit_batch(batch);
    }

    /// The pointer that moves or resizes window `id` holds it at `rect` now (m4-plan E5; U2):
    /// its wobbly mesh, grabbed where the pointer is the first time if the gate admits wobbly
    /// (else it moves without wobbling: ADR-027 decision 12's table, and a mesh still wobbling
    /// from the move before rests), follows the rectangle, its rest judged in the pixels of the
    /// window's output.
    pub(super) fn wobble(&mut self, id: WindowId, rect: Rect<f64, GlobalLogical>) {
        let now = self.clock.now();
        let scale = self.wobble_scale(id);
        if self.fx.holds(id) {
            self.fx.drag_to(id, rect, scale, now);
        } else {
            let choice = match &self.interactive.picked {
                Some((window, picked)) if *window == id => picked.clone(),
                _ => self.simulation_choice(id),
            };
            if choice.wobbles() && self.admit_heavy(HeavyEffect::Wobbly, now) {
                let at = self
                    .interactive
                    .drag
                    .filter(|d| d.window == id)
                    .map_or_else(|| self.pointer_location(), |d| d.pointer);
                self.fx.grab(id, &choice, rect, scale, at, now);
            } else {
                self.fx.rest_mesh(id);
            }
        }
        self.redraw_moved();
    }

    /// Window `id`, which a resize places, is at `rect` now: the mesh the resize holds (or
    /// grabs now, as [`Self::wobble`] does) follows it, and one let go at the resize's end
    /// springs into it (U2, CX8-1).
    fn wobble_resized(&mut self, id: WindowId, rect: Rect<f64, GlobalLogical>) {
        if self.resizing(id) {
            self.wobble(id, rect);
        } else if self.fx.wobbles(id) {
            let scale = self.wobble_scale(id);
            self.fx.drag_to(id, rect, scale, self.clock.now());
        }
    }

    /// Window `id`, which the pointer may resize though something else placed it since (the
    /// policy, the outputs: the resize no longer places it), commits: the mesh the resize
    /// holds takes the size the client took, where the window is.
    fn resized_unanchored(&mut self, id: WindowId) {
        if !self.resizing(id) {
            return;
        }
        let Some((record, origin)) = self.windows.get(id).zip(self.windows.position(id)) else {
            return;
        };
        if let Ok(rect) = Rect::new(origin, self.frame_size(record.window())) {
            self.wobble(id, rect);
        }
    }

    /// The scale whose physical pixels judge whether window `id`'s wobbly mesh rests: its
    /// output's.
    fn wobble_scale(&self, id: WindowId) -> Scale120 {
        self.windows
            .output_of(id)
            .and_then(|output| self.output_frame(output))
            .map_or(Scale120::ONE, |frame| frame.scale())
    }

    /// Window `id`, which a move dropped on output `on` (where it is, or where `batch`'s snap
    /// puts it), goes into the group `on` shows at the drop if it is another output than the
    /// one it was on, `from` (m4-stage2-freeze 7.1): at once if it is there, else once the
    /// snap's place took it there, at the size its client took, so that its group hides it on
    /// neither output. That join is the snap's arrival's (`arrival`): it is not made if the
    /// arrival ended before (the window put in another group, moved again or unmapped, `on`
    /// switched to another group: `wm::Windows::arrival`).
    fn join_dropped_group(
        &mut self,
        id: WindowId,
        on: Option<OutputId>,
        from: Option<OutputId>,
        arrival: Option<ArrivalTicket>,
        batch: &mut Batch,
    ) {
        let Some(on) = on.filter(|&on| Some(on) != from) else {
            return;
        };
        let shown = self.windows.shown_group(on);
        if self.windows.group(id) == shown {
            return;
        }
        if self.windows.output_of(id) == Some(on) {
            self.apply_effect(Effect::Wm(WmOp::SetGroup(id, shown)));
            return;
        }
        if let Some(ticket) = arrival {
            batch.join(ticket, None);
        }
    }

    /// Window `id`, which left output `from`, was dropped before it went back to its own size
    /// from a maximize: once the place a batch holds for that size applied, it goes into the
    /// group the output that size lands it on shows, if that is another output than `from`
    /// (`wm::Windows::expect_landing`; a switch of groups meanwhile, another group given to
    /// it, a new move or its unmap, and it stays in its group).
    fn join_where_restored(&mut self, id: WindowId, from: Option<OutputId>) {
        let Some(ticket) = self.windows.expect_landing(id, from) else {
            return;
        };
        if let Some(Held::Join(ticket, _)) = self
            .txns
            .hold_with(|held| held.places(id), Held::Join(ticket, None))
        {
            self.windows.arrived(ticket);
        }
    }

    /// Tells the policy now how window `id`'s last move ended, if a batch still holds that (a
    /// window back from a maximize that waits for its size): before a new move or resize of
    /// it starts.
    fn tell_held_move_end(&mut self, id: WindowId) {
        let mut ended = Vec::new();
        self.txns.rework(|held| match held {
            Held::Tell(Change::Interactive(w, zone)) if w == id => {
                ended.push(Change::Interactive(w, zone));
                None
            }
            held => Some(held),
        });
        for change in ended {
            self.tell_policy(change);
        }
    }
}

impl PointerGrab<State> for InteractiveGrab {
    fn motion(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        _focus: Option<(
            <State as SeatHandler>::PointerFocus,
            smithay::utils::Point<f64, Logical>,
        )>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        data.drag_to(
            self.window,
            global_point_f64_from_smithay(event.location),
            event.time.micros(),
        );
    }

    fn relative_motion(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        _focus: Option<(
            <State as SeatHandler>::PointerFocus,
            smithay::utils::Point<f64, Logical>,
        )>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, None, event);
    }

    fn button(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &ButtonEvent,
    ) {
        if handle.current_pressed().is_empty() {
            data.interactive.released_at = Some(event.time.micros());
            handle.unset_grab(self, data, event.serial, event.time, false);
        }
    }

    fn axis(
        &mut self,
        _data: &mut State,
        _handle: &mut PointerInnerHandle<'_, State>,
        _details: AxisFrame,
    ) {
    }

    fn frame(&mut self, data: &mut State, handle: &mut PointerInnerHandle<'_, State>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        _data: &mut State,
        _handle: &mut PointerInnerHandle<'_, State>,
        _event: &GestureSwipeBeginEvent,
    ) {
    }

    fn gesture_swipe_update(
        &mut self,
        _data: &mut State,
        _handle: &mut PointerInnerHandle<'_, State>,
        _event: &GestureSwipeUpdateEvent,
    ) {
    }

    fn gesture_swipe_end(
        &mut self,
        _data: &mut State,
        _handle: &mut PointerInnerHandle<'_, State>,
        _event: &GestureSwipeEndEvent,
    ) {
    }

    fn gesture_pinch_begin(
        &mut self,
        _data: &mut State,
        _handle: &mut PointerInnerHandle<'_, State>,
        _event: &GesturePinchBeginEvent,
    ) {
    }

    fn gesture_pinch_update(
        &mut self,
        _data: &mut State,
        _handle: &mut PointerInnerHandle<'_, State>,
        _event: &GesturePinchUpdateEvent,
    ) {
    }

    fn gesture_pinch_end(
        &mut self,
        _data: &mut State,
        _handle: &mut PointerInnerHandle<'_, State>,
        _event: &GesturePinchEndEvent,
    ) {
    }

    fn gesture_hold_begin(
        &mut self,
        _data: &mut State,
        _handle: &mut PointerInnerHandle<'_, State>,
        _event: &GestureHoldBeginEvent,
    ) {
    }

    fn gesture_hold_end(
        &mut self,
        _data: &mut State,
        _handle: &mut PointerInnerHandle<'_, State>,
        _event: &GestureHoldEndEvent,
    ) {
    }

    fn start_data(&self) -> &GrabStartData<State> {
        &self.start
    }

    /// Inside the pointer: what follows waits for [`State::finish_interactive`].
    fn unset(&mut self, data: &mut State) {
        data.interactive.released = true;
    }
}

/// What drives the bindings that follow `interaction`.
fn binding_source(interaction: Interaction) -> koke_ui::BindingSource {
    match interaction {
        Interaction::Move => koke_ui::BindingSource::WindowDrag,
        Interaction::Resize(_) => koke_ui::BindingSource::WindowResize,
    }
}

/// Whether `mods` hold `mod_key`.
fn mod_held(mods: &ModifiersState, mod_key: ModKey) -> bool {
    match mod_key {
        ModKey::Super => mods.logo,
        ModKey::Alt => mods.alt,
    }
}

/// The cursor of a resize that moves `edges`: the arrow of its edge or corner.
pub(super) fn resize_cursor(edges: ResizeEdges) -> CursorIcon {
    let ResizeEdges {
        left,
        right,
        top,
        bottom,
    } = edges;
    match (top, bottom, left, right) {
        (true, _, true, _) => CursorIcon::NwResize,
        (true, _, _, true) => CursorIcon::NeResize,
        (_, true, true, _) => CursorIcon::SwResize,
        (_, true, _, true) => CursorIcon::SeResize,
        (true, ..) => CursorIcon::NResize,
        (_, true, ..) => CursorIcon::SResize,
        (.., true, _) => CursorIcon::WResize,
        _ => CursorIcon::EResize,
    }
}

/// The size limits the client of `toplevel` set, for a frame that adds `insets` (0 where
/// it set none).
fn size_limits(toplevel: &ToplevelSurface, insets: Insets) -> SizeLimits {
    let (min, max) = with_states(toplevel.wl_surface(), |states| {
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        let current = cached.current();
        (current.min_size, current.max_size)
    });
    let (w, h) = insets.extent();
    // A side the client did not limit stays 0.
    let framed = |side: i32, extra: f64| {
        if side > 0 {
            f64::from(side) + extra
        } else {
            0.0
        }
    };
    let size = |s: smithay::utils::Size<i32, smithay::utils::Logical>| {
        Size::new(framed(s.w, w), framed(s.h, h)).expect("a size not below 0")
    };
    SizeLimits {
        min: size(min),
        max: size(max),
    }
}

#[cfg(all(test, feature = "testkit"))]
mod tests;

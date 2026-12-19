// SPDX-License-Identifier: GPL-3.0-or-later
//! The pointer's part of the input path: what it is on, by the scene's one order of drawing
//! and hitting (m2-plan 3.16), the surface there that gets its events, and the press that
//! focuses and raises a window or gives the keyboard to a layer surface (`app::layers`), and
//! may end a popup's grab (`app::popups`). A press that reaches a client is noted with it
//! (`app::client::note_user_action`). A window's surfaces and popups are hit before its
//! decoration, which gets no client the pointer and works its own buttons
//! (`app::decoration`).
//!
//! Every device motion goes through the constraint gate first (m2-plan 4.2, `input::constraint`):
//! the constraint of the surface under the pointer activates, the client hears the relative
//! motion, and only then does the pointer move, as far as a lock or a confinement lets it
//! (`app::input::constraint`). Touchpad gestures go to the surface the pointer is on. The
//! window under the pointer after a motion goes to the policy's hover notices
//! (`app::input::hover`).

use koke_geom::{GlobalLogical, OutputLogical, Point};
use koke_time::Clock;
use smithay::backend::input::{Axis, AxisSource as SmithayAxisSource, ButtonState, InputTime};
use smithay::input::pointer::{
    AxisFrame as SmithayAxisFrame, ButtonEvent, ClickGrab, GestureHoldBeginEvent,
    GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
    GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, MotionEvent,
    RelativeMotionEvent,
};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;

use super::{Origin, State, micros};
use crate::app::client::{self, UserAction};
use crate::app::decoration::part_cursor;
use crate::app::focus::{FocusTarget, Hit};
use crate::app::policy::bridge::Effect;
use crate::app::ui::pointer::HitPoint;
use crate::app::windows::root_surface;
use crate::decor::Part;
use crate::elements::scene::SceneLayer;
use crate::geom_bridge::global_point_f64_to_smithay;
use crate::input::constraint::{ConstraintGate, Motion, RelativeMotion, onto_desktop};
use crate::input::{AxisFrame, AxisSource, GestureEvent, OutputId};
use crate::wm::WindowId;
use crate::wm::ops::WmOp;

mod warp;
#[cfg(all(test, feature = "testkit"))]
mod warp_tests;

/// The pointer is at `at` on `output`.
pub(super) fn motion_absolute(
    source: Origin,
    state: &mut State,
    output: OutputId,
    at: Point<f64, OutputLogical>,
    time_us: u64,
) {
    let Some(frame) = state.output_frame(output) else {
        tracing::debug!("dropping a motion on an output that went");
        return;
    };
    let origin = frame.origin().to_f64();
    let to = Point::new(origin.x() + at.x(), origin.y() + at.y());
    motion(source, state, Motion::To(to), time_us);
}

/// The pointer moved (see the module documentation).
pub(super) fn motion(source: Origin, state: &mut State, motion: Motion, time_us: u64) {
    let at = state.pointer_location();
    let held = state.settle_constraint(at);
    let desktop = state.desktop();
    let gate = ConstraintGate {
        constraint: held.as_ref().map(|held| &held.constraint),
        desktop: &desktop,
    };
    let mut gated = gate.pass(at, motion);
    if source == Origin::VirtualPointer {
        state.input.control.synthetic_motion();
    } else if let Some(to) = gated.to {
        let control = &state.input.control;
        // A physical delta resumes at the physical cursor, never at a remote warp.
        let physical = match motion {
            Motion::By(relative)
                if control.synthetic || control.physical.is_some_and(|p| p != at) =>
            {
                let base = control.physical.unwrap_or(Point::new(0., 0.));
                onto_desktop(
                    Point::new(base.x() + relative.delta.x(), base.y() + relative.delta.y()),
                    &desktop,
                )
            }
            _ => Some(to),
        };
        if state.agent_controls() && !state.session_locked() {
            gated.to = physical;
        }
        state.input.control.physical = physical;
        state.input.control.synthetic = false;
    }
    if gated.activate
        && let Some(held) = &held
    {
        state.activate_constraint(&held.surface);
    }
    if let Some(relative) = gated.relative
        && !state.pointer_blocked()
    {
        relative_motion(state, at, relative, time_us);
    }
    match gated.to {
        Some(to) => {
            state.input.pointer_inside = true;
            let under = move_to(state, to, time_us);
            state.hover_moved(under);
        }
        None if gated.relative.is_some() => {
            let pointer = state.seat.pointer.clone();
            pointer.frame(state);
        }
        None => {}
    }
}

/// Tells the surface the pointer is on at `at` how the device moved.
fn relative_motion(
    state: &mut State,
    at: Point<f64, GlobalLogical>,
    relative: RelativeMotion,
    time_us: u64,
) {
    let focus = state.hit(at).and_then(|hit| {
        hit.pointer_focus()
            .map(|(surface, origin)| (surface.clone(), global_point_f64_to_smithay(origin)))
    });
    let pointer = state.seat.pointer.clone();
    let event = RelativeMotionEvent {
        delta: global_point_f64_to_smithay(relative.delta),
        delta_unaccel: global_point_f64_to_smithay(relative.unaccel),
        time: InputTime::from_micros(time_us),
    };
    pointer.relative_motion(state, focus, &event);
}

/// A step of a touchpad gesture, for the surface the pointer is on.
pub(super) fn gesture(state: &mut State, event: GestureEvent) {
    let pointer = state.seat.pointer.clone();
    let serial = || SERIAL_COUNTER.next_serial();
    let time = InputTime::from_micros;
    match event {
        GestureEvent::SwipeBegin { fingers, time_us } => {
            let event = GestureSwipeBeginEvent {
                serial: serial(),
                time: time(time_us),
                fingers,
            };
            pointer.gesture_swipe_begin(state, &event);
        }
        GestureEvent::SwipeUpdate { delta, time_us } => {
            let event = GestureSwipeUpdateEvent {
                time: time(time_us),
                delta: global_point_f64_to_smithay(delta),
            };
            pointer.gesture_swipe_update(state, &event);
        }
        GestureEvent::SwipeEnd { cancelled, time_us } => {
            let event = GestureSwipeEndEvent {
                serial: serial(),
                time: time(time_us),
                cancelled,
            };
            pointer.gesture_swipe_end(state, &event);
        }
        GestureEvent::PinchBegin { fingers, time_us } => {
            let event = GesturePinchBeginEvent {
                serial: serial(),
                time: time(time_us),
                fingers,
            };
            pointer.gesture_pinch_begin(state, &event);
        }
        GestureEvent::PinchUpdate {
            delta,
            scale,
            rotation,
            time_us,
        } => {
            let event = GesturePinchUpdateEvent {
                time: time(time_us),
                delta: global_point_f64_to_smithay(delta),
                scale,
                rotation,
            };
            pointer.gesture_pinch_update(state, &event);
        }
        GestureEvent::PinchEnd { cancelled, time_us } => {
            let event = GesturePinchEndEvent {
                serial: serial(),
                time: time(time_us),
                cancelled,
            };
            pointer.gesture_pinch_end(state, &event);
        }
        GestureEvent::HoldBegin { fingers, time_us } => {
            let event = GestureHoldBeginEvent {
                serial: serial(),
                time: time(time_us),
                fingers,
            };
            pointer.gesture_hold_begin(state, &event);
        }
        GestureEvent::HoldEnd { cancelled, time_us } => {
            let event = GestureHoldEndEvent {
                serial: serial(),
                time: time(time_us),
                cancelled,
            };
            pointer.gesture_hold_end(state, &event);
        }
    }
}

/// Moves the pointer to `at` on the desktop: the surface there gets its events. Returns the
/// window under the pointer, from the hit at the top. The calls after the motion (the end of
/// a move or resize, of an effect's drag, the overview's and the screenshot's) change what is
/// under the pointer only at a release or while a mode owns the pointer, so no look within
/// them changes the window under an unheld motion; a change there must look again.
fn move_to(state: &mut State, at: Point<f64, GlobalLogical>, time_us: u64) -> Option<WindowId> {
    let hit = state.hit(at);
    dispatch_motion(state, at, time_us, hit)
}

fn dispatch_motion(
    state: &mut State,
    at: Point<f64, GlobalLogical>,
    time_us: u64,
    hit: Option<Hit<WlSurface>>,
) -> Option<WindowId> {
    let under = hit.clone().and_then(window_of);
    let held = state.turned_click_target(hit.as_ref());
    if held.is_some() {
        state.mark_pointer_stale();
    }
    let target = held.as_ref().or(hit.as_ref());
    let turned = state.turned_motion_origin(target, at);
    state.input.turned_origin = turned;
    let focus = target.and_then(|hit| {
        hit.pointer_focus().map(|(surface, origin)| {
            (
                surface.clone(),
                global_point_f64_to_smithay(turned.unwrap_or(origin)),
            )
        })
    });
    state.input.pointer_given = focus.as_ref().map(|(surface, _)| surface.clone());
    state.input.decoration_given = decoration_given(state, hit.as_ref(), at);
    let pointer = state.seat.pointer.clone();
    let event = MotionEvent {
        location: global_point_f64_to_smithay(at),
        serial: SERIAL_COUNTER.next_serial(),
        time: InputTime::from_micros(time_us),
    };
    let windows_gen = state.windows.generation();
    let outputs_gen = state.outputs.generation();
    let mode_owns = state.mode_owns_pointer();
    let locked = state.session_locked();
    pointer.motion(state, focus, &event);
    pointer.frame(state);
    state.decoration_pointer_moved(match hit {
        Some(Hit::Decoration(id, _)) => Some(id),
        _ => None,
    });
    state.overview_pointer_moved(at);
    state.screenshot_pointer_moved(at);
    if state.windows.generation() == windows_gen
        && state.outputs.generation() == outputs_gen
        && state.mode_owns_pointer() == mode_owns
        && state.session_locked() == locked
    {
        state.cursor_moved_with_hit(hit.as_ref());
    } else {
        state.cursor_moved();
    }
    state.drag_pointer_moved();
    state.finish_interactive();
    state.finish_effect_drag();
    show_compositor_cursor(state, hit.as_ref());
    under
}

/// A button went down or up where the pointer is. The first one down focuses and raises the
/// window there, before the window gets the press (or its decoration, after it); with Mod
/// held, it may start a move or resize instead (`app::interactive`). The release that drops
/// a drag where a client takes it focuses and raises the window there as well (`app::dnd`).
/// The release of a button that is not down (pressed before kokeWM had the device, or let
/// go by a reset) is nothing.
pub(super) fn button(
    state: &mut State,
    source: Option<u64>,
    button: u32,
    pressed: bool,
    time_us: u64,
) {
    let sources = &mut state.input.button_sources;
    if pressed {
        if !sources.insert((source, button)) || state.input.buttons.contains(&button) {
            return;
        }
        super::gestures::interrupt_desktop(state);
    } else if !sources.remove(&(source, button)) || sources.iter().any(|&(_, held)| held == button)
    {
        return;
    }
    let held_before = state.input.buttons.clone();
    let hit = state.hit(state.pointer_location());
    let decoration = match hit {
        Some(Hit::Decoration(id, part)) => Some((id, part)),
        _ => None,
    };
    // A pick ends on a press on the cover only after the press went to no client (Smithay's
    // click grab then keeps the release from the window under it as well); so it does on
    // the last release. A pick owns the presses before an overview mode that still closes
    // (as its keys: J-4654), and a right press in the middle of a drag as well (J-4722).
    let mut pick_press = None;
    let mut pick_release = false;
    // So does an overview mode's press on its cover (as it was at the press): a mode that
    // closes within it lets no client have that press or its release (M8 R2 F1-4).
    let mut mode_press = false;
    if pressed {
        let first = state.input.buttons.is_empty();
        state.input.buttons.push(button);
        if first {
            state.layers_pressed(hit.as_ref());
        }
        if matches!(hit, Some(Hit::Cover)) {
            if state.screenshot_owns_input() {
                pick_press = Some(first);
            } else {
                mode_press = first;
            }
        }
        if first
            && (state.begin_effect_drag(button)
                || state.begin_declared_pointer(button)
                || (state.built_in_modes_stand_in() && state.begin_cube(button)))
        {
            // An effect's drag (wrot's turn), a declared mode's pointer entry or the cube has
            // the press: no focus, no move or resize.
        } else if first && let Some(window) = hit.clone().and_then(window_of) {
            state.focus_and_raise(window);
            if let Some(interaction) = state.pointer_binding(button, window) {
                state.begin_interactive(window, interaction, button);
            }
        }
    } else {
        state.input.buttons.retain(|&b| b != button);
        if state.input.buttons.is_empty() {
            state.overview_released();
            pick_release = true;
        }
    }
    // A live cursor counts any press (m8-plan 3.2): its own buttons' first down, last up.
    state.live_cursors_buttons(&held_before);
    let pointer = state.seat.pointer.clone();
    let event = ButtonEvent {
        serial: SERIAL_COUNTER.next_serial(),
        time: InputTime::from_micros(time_us),
        button,
        state: if pressed {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        },
    };
    pointer.button(state, &event);
    pointer.frame(state);
    if let Some(first) = pick_press {
        state.screenshot_pressed(button, first);
    }
    if mode_press {
        state.overview_pressed(state.pointer_location());
    }
    if pick_release {
        state.screenshot_released();
    }
    if pressed {
        let focus = pointer.current_focus();
        if let Some(focus) = &focus {
            client::note_user_action(focus, UserAction::ButtonPress, event.serial);
        }
        state.activation_pressed(focus.as_ref(), event.serial);
    }
    if state.take_drop()
        && let Some(window) = hit.clone().and_then(window_of)
    {
        state.focus_and_raise(window);
    }
    state.follow_popup_grab();
    state.decoration_button(decoration, button, pressed);
    state.finish_interactive();
    state.finish_effect_drag();
    show_compositor_cursor(state, hit.as_ref());
    // The last button up of a press no surface had (Smithay's click grab ends on none), or
    // of one whose grab kept the pointer where something else is under it now: the pointer
    // goes to what is under it now, not at its next motion nor at the end of the input
    // event, which may dispatch a press held for the policy first (M8 R2 F1-4 (b), W8-R2#5).
    if !pressed
        && state.input.buttons.is_empty()
        && (state.input.pointer_stale || pointer.current_focus().is_none())
    {
        state.refresh_pointer();
    }
    // The hold of the buttons ended: the policy hears of the window there.
    if !pressed && state.input.buttons.is_empty() {
        state.hover_settle();
    }
}

/// One scroll, to the surface the pointer is on.
pub(super) fn axis(state: &mut State, frame: AxisFrame) {
    if state.overview_wheel(&frame) || state.opacity_wheel(&frame) || state.zoom_wheel(&frame) {
        return;
    }
    let AxisFrame {
        source,
        relative_direction,
        value,
        v120,
        stop,
        time_us,
    } = frame;
    let mut details = SmithayAxisFrame::new(InputTime::from_micros(time_us)).source(match source {
        AxisSource::Wheel => SmithayAxisSource::Wheel,
        AxisSource::Finger => SmithayAxisSource::Finger,
        AxisSource::Continuous => SmithayAxisSource::Continuous,
        AxisSource::WheelTilt => SmithayAxisSource::WheelTilt,
    });
    for (axis, i) in [(Axis::Horizontal, 0), (Axis::Vertical, 1)] {
        if value[i] != 0.0 {
            details = details
                .relative_direction(axis, relative_direction[i])
                .value(axis, value[i]);
        }
        if v120[i] != 0 {
            details = details.v120(axis, v120[i]);
        }
        if stop[i] {
            details = details.stop(axis);
        }
    }
    let pointer = state.seat.pointer.clone();
    pointer.axis(state, details);
    pointer.frame(state);
}

/// The pointer's buttons are all up now (the session paused): those down go up where the
/// pointer is, which stays there.
pub(super) fn reset(state: &mut State) {
    if state.input.buttons.is_empty() {
        return;
    }
    release_buttons(state);
    let pointer = state.seat.pointer.clone();
    pointer.frame(state);
    // The session paused: the decorations' bindings go back still, and so does a live
    // cursor's press (RELEASE, no CLICK).
    state.decorations_cancelled();
    state.live_cursors_cancelled();
    state.finish_interactive();
    state.finish_effect_drag();
    let hit = state.hit(state.pointer_location());
    show_compositor_cursor(state, hit.as_ref());
    state.hover_settle();
}

/// The pointer left every output: the buttons down go up, then it leaves its surface.
pub(super) fn left(state: &mut State) {
    state.input.pointer_inside = false;
    release_buttons(state);
    state.live_cursors_cancelled();
    let pointer = state.seat.pointer.clone();
    let time = InputTime::from_micros(micros(state.clock.now()));
    let event = MotionEvent {
        location: pointer.current_location(),
        serial: SERIAL_COUNTER.next_serial(),
        time,
    };
    state.input.pointer_given = None;
    state.input.turned_origin = None;
    pointer.motion(state, None, &event);
    pointer.frame(state);
    state.decoration_pointer_moved(None);
    state.cursor_moved_with_hit(None);
    state.finish_interactive();
    state.finish_effect_drag();
    show_compositor_cursor(state, None);
    state.hover_moved(None);
}

/// Lets the buttons down go up, in the order they went down, without their own releases:
/// the surface that has the pointer sees them go up, and a decoration's button they pressed
/// does nothing (as when it is released off the button), nor does a move's snap.
fn release_buttons(state: &mut State) {
    state.input.button_sources.clear();
    let pointer = state.seat.pointer.clone();
    let time = InputTime::from_micros(micros(state.clock.now()));
    for button in std::mem::take(&mut state.input.buttons) {
        let event = ButtonEvent {
            serial: SERIAL_COUNTER.next_serial(),
            time,
            button,
            state: ButtonState::Released,
        };
        pointer.button(state, &event);
        state.decoration_button(None, button, false);
    }
    // A drop these releases make is not the user's: no focus follows it.
    state.take_drop();
    state.interactive.forget_snap();
}

/// Shows kokeWM's own cursor where it has one: the move's or resize's, else that of the
/// part of a decoration `hit` is on; else what the client under the pointer asked for.
fn show_compositor_cursor(state: &mut State, hit: Option<&Hit<WlSurface>>) {
    let shape = state.interactive.cursor().or_else(|| match hit {
        Some(Hit::Decoration(_, part)) => Some(part_cursor(*part)),
        _ => None,
    });
    state.override_cursor(shape);
}

/// The decoration and part a hit is on.
fn decoration_of(hit: Option<&Hit<WlSurface>>) -> Option<(WindowId, Part)> {
    match hit {
        Some(Hit::Decoration(id, part)) => Some((*id, *part)),
        _ => None,
    }
}

/// The decoration and part `hit` (of the pointer at `at`) is on, with the point in the
/// window's decoration as the seat hits it: what `refresh_pointer` compares.
fn decoration_given(
    state: &State,
    hit: Option<&Hit<WlSurface>>,
    at: Point<f64, GlobalLogical>,
) -> Option<(WindowId, Part, Option<HitPoint>)> {
    decoration_of(hit).map(|(id, part)| (id, part, state.decoration_hit_point(id, at)))
}

/// The window a hit is on.
pub(super) fn window_of(hit: Hit<WlSurface>) -> Option<WindowId> {
    match hit {
        Hit::Surface {
            target: FocusTarget::Window(id),
            ..
        }
        | Hit::Decoration(id, _) => Some(id),
        Hit::Surface { .. } | Hit::Cover => None,
    }
}

impl State {
    // Smithay subtracts the supplied origin from the global pointer position.
    // Keep that position intact while delivering the inverse-turned local point.
    fn turned_motion_origin(
        &self,
        hit: Option<&Hit<WlSurface>>,
        at: Point<f64, GlobalLogical>,
    ) -> Option<Point<f64, GlobalLogical>> {
        let Hit::Surface {
            target: FocusTarget::Window(id),
            surface,
            origin,
        } = hit?
        else {
            return None;
        };
        let plane = self.window_projection(*id)?;
        if self.windows.get(*id)?.window().toplevel()?.wl_surface() != &root_surface(surface) {
            return None;
        }
        let point = plane.inverse().and_then(|inverse| inverse.map(at).ok());
        // A click grab can cross the vanishing line. Keep its last local point
        // until it returns to the plane and fits in Wayland's signed 24.8 range.
        let Some(point) = point.filter(|p| {
            (p.x() - origin.x()).abs() < 8_388_608.0 && (p.y() - origin.y()).abs() < 8_388_608.0
        }) else {
            let previous = self.input.turned_origin?;
            let from = self.pointer_location();
            return Some(Point::new(
                previous.x() + (at.x() - from.x()),
                previous.y() + (at.y() - from.y()),
            ));
        };
        Some(Point::new(
            origin.x() + (at.x() - point.x()),
            origin.y() + (at.y() - point.y()),
        ))
    }

    // ClickGrab only updates its origin when motion names the pressed surface.
    // Keep updating that origin even after the pointer has crossed another surface.
    fn turned_click_target(&self, hit: Option<&Hit<WlSurface>>) -> Option<Hit<WlSurface>> {
        self.input.turned_origin?;
        if self.input.buttons.is_empty() {
            return None;
        }
        let surface = self
            .seat
            .pointer
            .with_grab(|_, grab| {
                if !grab.is::<ClickGrab<State>>() {
                    return None;
                }
                grab.start_data()
                    .focus
                    .as_ref()
                    .map(|(surface, _)| surface.clone())
            })
            .flatten()?;
        if hit
            .and_then(Hit::pointer_focus)
            .is_some_and(|(under, _)| *under == surface)
            || !surface.is_alive()
        {
            return None;
        }
        let (root, origin) = self.surface_frame(&surface)?;
        Some(Hit::Surface {
            target: FocusTarget::Window(self.window_of(&root)?),
            surface,
            origin,
        })
    }

    /// Warp the seat without device activity or relative motion. The batch's final
    /// refresh reports a scene change, so focus-follows-mouse can wait for real motion.
    pub(in crate::app) fn warp_cursor(&mut self, target: Point<f64, GlobalLogical>) {
        if !self.input.pointer_inside
            || self.session_locked()
            || self.mode_owns_pointer()
            || self.hover_held()
            || self.drag.is_some()
            || self.seat.pointer.is_grabbed()
        {
            return;
        }
        let from = self.pointer_location();
        let Some(at) = onto_desktop(target, &self.desktop()) else {
            return;
        };
        if at == from {
            return;
        }
        // A window can lose the keyboard but stay under the pointer on another output.
        self.settle_constraint(from);
        if self.pointer_constrained() {
            return;
        }
        if self.agent_desktop()
            || (self.agent_controls() && matches!(self.hit(at), Some(Hit::Cover)))
        {
            return;
        }
        self.input.control.synthetic_motion();
        let under = move_to(self, at, micros(self.clock.now()));
        self.hover_looked(under);
    }

    /// What `at` on the desktop is on: the first layer of the scene's order with something
    /// there.
    pub(crate) fn hit(&self, at: Point<f64, GlobalLogical>) -> Option<Hit<WlSurface>> {
        if !self.session_locked() && (self.agent_desktop() || self.agent_panel_at(at)) {
            return Some(Hit::Cover);
        }
        let hit = self.scene_hit(at)?;
        if matches!(&hit, Hit::Decoration(id, _) | Hit::Surface{target:FocusTarget::Window(id),..} if self.agent_blocked(*id))
        {
            return Some(Hit::Cover);
        }
        Some(hit)
    }

    pub(in crate::app) fn scene_hit(
        &self,
        at: Point<f64, GlobalLogical>,
    ) -> Option<Hit<WlSurface>> {
        // An overview mode or a pick owns the pointer (`app::overview`, `app::screenshot`);
        // the lock goes first.
        if self.mode_owns_pointer() && !self.session_locked() {
            return Some(Hit::Cover);
        }
        SceneLayer::FRONT_TO_BACK
            .into_iter()
            .filter(|layer| layer.hittable())
            .find_map(|layer| match layer {
                // While the session is locked, the lock surface or the cover, and nothing
                // behind.
                SceneLayer::Lock => self.lock_hit(at),
                // The fullscreen windows in front of the others on their output.
                SceneLayer::Fullscreen => self.fullscreen_hit(at),
                // The layer surfaces, each with its popups in front of it.
                SceneLayer::Overlay
                | SceneLayer::Top
                | SceneLayer::Bottom
                | SceneLayer::Background => self.layer_hit(layer, at),
                // The input method's candidate popups: the pointer goes to its client.
                SceneLayer::ImePopup => self.input_popup_hit(at),
                // Each window with its popups, in front of it.
                SceneLayer::Windows => self.windows.shown().find_map(|(id, _, _)| {
                    let Some((surface, origin)) = self.surface_under(id, at) else {
                        return self
                            .decoration_at(id, at)
                            .map(|part| Hit::Decoration(id, part));
                    };
                    Some(Hit::Surface {
                        target: FocusTarget::Window(id),
                        surface,
                        origin,
                    })
                }),
                // Never hit (filtered out above).
                SceneLayer::Cursor
                | SceneLayer::Fade
                | SceneLayer::DebugOverlays
                | SceneLayer::Annotations
                | SceneLayer::SnapPreview
                | SceneLayer::Overview => None,
            })
    }

    /// Gives the pointer to the surface under it now, if another (during a drag, the drag
    /// goes there if it is not over it): the windows changed under it (one went, moved, was
    /// raised or hidden), or a surface committed (it may have shown, grown, shrunk or hidden
    /// under a pointer that does not move). A pointer outside the outputs stays out,
    /// one with a button down stays with the surface it pressed (Smithay's grab) while that
    /// surface lives, until the release of the last button gives it again (`pointer::button`:
    /// W7C-R3-4, W8-R2#5), and one that moves or resizes a window goes to no surface. Otherwise the policy hears of the window under it if another
    /// (`app::input::hover`).
    pub(crate) fn refresh_pointer(&mut self) {
        let grabbed = !self.input.buttons.is_empty()
            && self
                .seat
                .pointer
                .current_focus()
                .is_some_and(|surface| surface.is_alive());
        self.input.pointer_stale = grabbed;
        if !self.input.pointer_inside || self.interactive.is_active() {
            return;
        }
        let at = self.pointer_location();
        if grabbed {
            // A reset can change the pressed surface's coordinates before release.
            if let Some(pressed) = self.turned_click_target(None)
                && self.turned_motion_origin(Some(&pressed), at) != self.input.turned_origin
            {
                move_to(self, at, micros(self.clock.now()));
            }
            return;
        }
        let hit = self.hit(at);
        let under = hit
            .as_ref()
            .and_then(|hit| hit.pointer_focus().map(|(surface, _)| surface.clone()));
        // A drag's grab holds no focus of the pointer: its target is what it was given.
        let on = if self.drag.is_some() {
            self.input.pointer_given.clone()
        } else {
            self.seat.pointer.current_focus()
        };
        if on != under || self.input.turned_origin != self.turned_motion_origin(hit.as_ref(), at) {
            let window = move_to(self, at, micros(self.clock.now()));
            self.hover_looked(window);
            return;
        }
        // The same surface (or none) but another decoration, part or point in it under a
        // still pointer (the policy moved a window there, J-4838, J-4865 (c)): the
        // decorations' hover and playback follow, as a motion there would make them; the
        // client hears nothing.
        let decoration = decoration_given(self, hit.as_ref(), at);
        if decoration != self.input.decoration_given {
            self.input.decoration_given = decoration;
            self.decoration_pointer_moved(decoration.map(|(id, _, _)| id));
        }
        // kokeWM's own shape is what is under the pointer now, also where that did not change
        // but a move or resize the policy ended let the shape go (J-4839's guard went).
        show_compositor_cursor(self, hit.as_ref());
        // The cursor that shows may be another's under a still pointer (a window's scope).
        self.follow_live_cursors_with_hit(hit.as_ref());
        self.hover_looked(hit.and_then(window_of));
    }

    /// Something under the pointer may have shown, moved or hidden (an input method's popup
    /// that followed its text cursor) where the pointer cannot be given to it at once: inside
    /// a call of Smithay's seat, which holds the pointer. [`Self::settle_pointer`] does it.
    pub(crate) fn mark_pointer_stale(&mut self) {
        self.input.pointer_stale = true;
    }

    /// Gives the pointer to what is under it now if something there may have changed since
    /// it was last looked at ([`Self::mark_pointer_stale`]; see [`Self::refresh_pointer`]).
    /// Called where Smithay holds neither the pointer nor the keyboard.
    pub(crate) fn settle_pointer(&mut self) {
        if self.input.pointer_stale {
            self.refresh_pointer();
        }
    }

    /// Takes the pointer's grab away (a click, a move or resize, a popup's, a drag): the
    /// screen locked or an overview mode opened, which own the pointer from then on. A move
    /// or resize this ends is no drop (a move's snap does nothing), a drag is cancelled, and
    /// the buttons still down go up for no client. [`Self::repoint`] then gives the pointer
    /// to what is under it.
    pub(crate) fn end_pointer_grab(&mut self) {
        let pointer = self.seat.pointer.clone();
        if !pointer.is_grabbed() {
            return;
        }
        let time = InputTime::from_micros(micros(self.clock.now()));
        pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
        self.interactive.forget_snap();
        self.finish_interactive();
        self.finish_effect_drag();
    }

    /// Gives the pointer to what is under it now, even with a button down: the pointer's
    /// grab was just taken away ([`Self::end_pointer_grab`]). A pointer outside the outputs
    /// stays out.
    pub(crate) fn repoint(&mut self) {
        if self.input.pointer_inside && !self.interactive.is_active() {
            let window = move_to(self, self.pointer_location(), micros(self.clock.now()));
            self.hover_looked(window);
        }
    }

    /// Focuses and raises `window`, as the wm does the policy's commands, and tells the
    /// policy.
    fn focus_and_raise(&mut self, window: WindowId) {
        let focus = self.windows.focus();
        self.apply_effect(Effect::Wm(WmOp::Raise(window)));
        self.apply_effect(Effect::Wm(WmOp::Focus(Some(window))));
        self.tell_focus_change(focus);
        self.poll_policy();
    }
}

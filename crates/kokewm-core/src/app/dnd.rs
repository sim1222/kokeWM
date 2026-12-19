// SPDX-License-Identifier: GPL-3.0-or-later
//! Drag and drop between clients (wl_data_device; m2-plan A11).
//!
//! A client's `start_drag` on the seat's implicit grab (a pointer button it got the press
//! of is down) becomes Smithay's DnD grab: no client has the pointer while it lasts, the
//! drag is offered to the surface under the pointer, dropped there on the release (or
//! cancelled over nothing, or where nothing accepts it), and then the surface under the
//! pointer has it again. A drop that a client takes gives the window it landed on the focus,
//! as a press there would: a file manager answers a drop with a menu (KIO's Move Here, Copy
//! Here, Link Here) whose grab holds only on the focused window (S5). A drop that nothing
//! takes leaves the keyboard where it was. A drag starts only from the surface that got the
//! press, or from a surface it is a subsurface of (as mutter checks; toolkits name the
//! window's surface): a drag on another client's press (whose serial a client may guess) is
//! cancelled (m2-plan 15.4, CP-M2-1 N3), and so is one from another surface of the client
//! that pressed (B6-06). Smithay has already checked that the drag's serial is the implicit
//! grab's (the first press of the buttons held), so the drag does not also need the latest
//! press its client got (`app::client::got_user_action`, which a popup's grab does): a
//! second button pressed during the grab moves that on, and the first press's drag must
//! still start (CP-M3-1a D2-3).
//!
//! The drag's icon follows the pointer right under the cursor (`SceneSnapshot::drag_icon`),
//! moved by the offsets its commits carry; it is on the outputs it touches and told the
//! largest of their scales (`app::pointer_surfaces`). A popup's grab ends as the drag
//! starts. Smithay's grab ends a drag by itself only with the surface it started on; a drag
//! whose source the client destroyed (as it does to cancel it) ends at the next input
//! event.

#[cfg(all(test, feature = "testkit"))]
mod tests;

use std::os::fd::OwnedFd;
use std::sync::Arc;

use koke_geom::{GlobalLogical, Point};
use koke_resource::census::Tracked;
use koke_time::Clock;
use smithay::backend::input::InputTime;
use smithay::input::Seat;
use smithay::input::dnd::{
    DnDGrab, DndAction, DndGrabHandler, DndTarget, GrabType, Source, SourceMetadata,
};
use smithay::input::pointer::Focus;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point as SmithayPoint, SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::{SurfaceAttributes, get_parent, with_states};
use smithay::wayland::selection::data_device::WaylandDndGrabHandler;

use super::State;
use super::census_keys::DRAGS;
use super::input::micros;
use crate::elements::scene::SceneSurface;
use crate::geom_bridge::global_point_from_smithay;

/// The drag in progress: it lasts exactly as long as its grab of the pointer.
pub(super) struct Drag {
    icon: Option<DragIcon>,
    /// Whether the drag's source lives on.
    source: Arc<dyn IsAlive + Send + Sync>,
    _counted: Tracked,
}

/// The icon of a drag, and where its top-left corner is from the pointer.
struct DragIcon {
    surface: WlSurface,
    offset: Point<i32, GlobalLogical>,
}

impl WaylandDndGrabHandler for State {
    /// Starts the drag (replacing the one in progress, if any) on the pointer's implicit
    /// grab, from the surface pressed; the seat has no touch, so a drag that is not the
    /// pointer's is cancelled.
    fn dnd_requested<S: Source>(
        &mut self,
        source: S,
        origin: WlSurface,
        icon: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        type_: GrabType,
    ) {
        let pointer = self.seat.pointer.clone();
        if seat != self.seat.seat {
            source.cancel();
            return;
        }
        let start = match type_ {
            GrabType::Pointer => pointer.grab_start_data(),
            GrabType::Touch => None,
        };
        let Some(start) = start else {
            tracing::debug!("cancelling a drag without the pointer's implicit grab");
            source.cancel();
            return;
        };
        let from_pressed = start
            .focus
            .as_ref()
            .is_some_and(|(pressed, _)| originates_on(&origin, pressed));
        if !from_pressed {
            tracing::debug!("cancelling a drag whose origin is not the surface pressed");
            source.cancel();
            return;
        }
        let source = Arc::new(source);
        let grab = DnDGrab::new_pointer(
            &self.display,
            start,
            SharedSource(Arc::clone(&source)),
            seat,
        );
        // Replacing a grab ends it: the drag in progress is cancelled (`cancelled` below),
        // so the new drag is recorded only afterwards.
        pointer.set_grab(self, grab, serial, Focus::Clear);
        // A popup's grab ends: this grab took the pointer from it.
        self.follow_focus();
        self.drag = Some(Drag {
            icon: icon.map(|surface| DragIcon {
                surface,
                offset: Point::new(0, 0),
            }),
            source,
            _counted: self.census.track(DRAGS),
        });
        self.show_pointer_surfaces();
        self.redraw_scene();
    }
}

/// Smithay calls these with the pointer locked: they must not touch the pointer.
impl DndGrabHandler for State {
    fn dropped(
        &mut self,
        _target: Option<DndTarget<'_, Self>>,
        validated: bool,
        _seat: Seat<Self>,
        _location: SmithayPoint<f64, Logical>,
    ) {
        self.drop_taken = validated;
        self.forget_drag();
    }

    fn cancelled(&mut self, _seat: Seat<Self>, _location: SmithayPoint<f64, Logical>) {
        self.forget_drag();
    }
}

impl State {
    /// Ends the drag in progress if its source went: the drag is cancelled, which the
    /// surface it is over sees as its leave, and the surface under the pointer has the
    /// pointer again. The input path calls this before every event.
    pub(super) fn end_drag_without_source(&mut self) {
        if self.drag.as_ref().is_none_or(|drag| drag.source.alive()) {
            return;
        }
        let pointer = self.seat.pointer.clone();
        let time = InputTime::from_micros(micros(self.clock.now()));
        pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
    }

    /// Whether the release just handled dropped the drag where a client took it (it
    /// accepted a mime type and an action): the input path then gives the window there the
    /// focus, as a press there would. Asking forgets it.
    pub(super) fn take_drop(&mut self) -> bool {
        std::mem::take(&mut self.drop_taken)
    }

    /// The icon of the drag in progress, where the scene shows it: its top-left corner at
    /// the pointer, moved by its offsets.
    pub(super) fn drag_icon(&self) -> Option<SceneSurface> {
        let icon = self.drag.as_ref()?.icon.as_ref()?;
        if !icon.surface.is_alive() {
            return None;
        }
        let pointer = self.pointer_location();
        Some(SceneSurface {
            surface: icon.surface.clone(),
            loc: Point::new(
                pointer.x() + f64::from(icon.offset.x()),
                pointer.y() + f64::from(icon.offset.y()),
            ),
        })
    }

    /// The surface of the drag's icon, for its frame callbacks.
    pub(super) fn drag_icon_surface(&self) -> Option<&WlSurface> {
        Some(&self.drag.as_ref()?.icon.as_ref()?.surface)
    }

    /// Follows a commit of `surface`: the drag's icon moves by the offset it carries, and is
    /// on the outputs it touches now (its new subsurfaces too).
    pub(super) fn drag_icon_committed(&mut self, surface: &WlSurface) {
        let Some(icon) = self
            .drag
            .as_mut()
            .and_then(|drag| drag.icon.as_mut())
            .filter(|icon| icon.surface == *surface)
        else {
            return;
        };
        let delta = with_states(surface, |states| {
            states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .buffer_delta
                .take()
        });
        if let Some(delta) = delta.map(global_point_from_smithay) {
            icon.offset = Point::new(
                icon.offset.x().saturating_add(delta.x()),
                icon.offset.y().saturating_add(delta.y()),
            );
        }
        self.show_pointer_surfaces();
    }

    /// The pointer moved: the outputs draw the drag's icon where it is now.
    pub(super) fn drag_pointer_moved(&mut self) {
        if self.drag.as_ref().is_some_and(|drag| drag.icon.is_some()) {
            self.redraw_scene();
        }
    }

    /// The drag ended: its icon leaves every output, and is no longer drawn.
    fn forget_drag(&mut self) {
        if let Some(icon) = self.drag.take().and_then(|drag| drag.icon) {
            self.hide_pointer_surface(&icon.surface);
            self.redraw_scene();
        }
    }
}

/// Whether a drag from `origin` may start on the press of `pressed`: `origin` is that
/// surface or one it is a subsurface of. Both are the requesting client's, then (a
/// subsurface's parents are its client's), so this also refuses another client's press.
fn originates_on(origin: &WlSurface, pressed: &WlSurface) -> bool {
    let mut surface = Some(pressed.clone());
    while let Some(current) = surface {
        if current == *origin {
            return true;
        }
        surface = get_parent(&current);
    }
    false
}

/// The source of a drag, shared with the [`Drag`] that watches whether it lives.
struct SharedSource<S>(Arc<S>);

impl<S: Source> IsAlive for SharedSource<S> {
    fn alive(&self) -> bool {
        self.0.alive()
    }
}

impl<S: Source> Source for SharedSource<S> {
    fn is_client_local(&self, target: &dyn std::any::Any) -> bool {
        self.0.is_client_local(target)
    }

    fn metadata(&self) -> Option<SourceMetadata> {
        self.0.metadata()
    }

    fn accepted(&self, mime_type: Option<String>) {
        self.0.accepted(mime_type);
    }

    fn choose_action(&self, action: DndAction) {
        self.0.choose_action(action);
    }

    fn send(&self, mime_type: &str, fd: OwnedFd) {
        self.0.send(mime_type, fd);
    }

    fn drop_performed(&self) {
        self.0.drop_performed();
    }

    fn cancel(&self) {
        self.0.cancel();
    }

    fn finished(&self) {
        self.0.finished();
    }
}

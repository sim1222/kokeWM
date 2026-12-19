// SPDX-License-Identifier: GPL-3.0-or-later
//! Client-requested pointer motion in surface-local coordinates (wp_pointer_warp_v1).

use koke_geom::{GlobalLogical, Point};
use koke_time::Clock;
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::input::pointer::{ClickGrab, PointerHandle};
use smithay::reexports::wayland_server::{
    Resource,
    protocol::{wl_pointer::WlPointer, wl_surface::WlSurface},
};
use smithay::utils::{Logical, Point as LocalPoint, Serial};
use smithay::wayland::{compositor::get_parent, pointer_warp::PointerWarpHandler};

use super::{State, dispatch_motion, micros};

impl PointerWarpHandler for State {
    fn warp_pointer(
        &mut self,
        surface: WlSurface,
        resource: WlPointer,
        pos: LocalPoint<f64, Logical>,
        serial: Serial,
    ) {
        let pointer = &self.seat.pointer;
        if !self.input.pointer_inside
            || self.session_locked()
            || self.mode_owns_pointer()
            || self.interactive.is_active()
            || self.popup_grab_focus().is_some()
            || self.drag.is_some()
            || PointerHandle::<State>::from_resource(&resource).as_ref() != Some(pointer)
            || pointer.last_enter() != Some(serial)
            || self.pointer_constrained()
        {
            return;
        }
        let Some(focus) = pointer.current_focus() else {
            return;
        };
        if !focus.is_alive() || !focus.id().same_client_as(&surface.id()) {
            return;
        }
        // A click grab keeps delivering motion to the pressed surface even outside it.
        match pointer.with_grab(|_, grab| grab.is::<ClickGrab<State>>()) {
            Some(true) if focus == surface => {}
            None if self.input.buttons.is_empty() => {}
            _ => return,
        }
        let Some(at) = self.warp_target(&surface, pos) else {
            return;
        };
        let Some(hit) = self.hit(at) else {
            return;
        };
        if hit
            .pointer_focus()
            .is_none_or(|(target, _)| *target != surface)
        {
            return;
        }
        self.input.control.synthetic_motion();
        let under = dispatch_motion(self, at, micros(self.clock.now()), Some(hit));
        self.hover_looked(under);
    }
}

impl State {
    fn warp_target(
        &self,
        surface: &WlSurface,
        pos: LocalPoint<f64, Logical>,
    ) -> Option<Point<f64, GlobalLogical>> {
        let (root, origin) = self.surface_frame(surface)?;
        let point = Point::new(origin.x() + pos.x, origin.y() + pos.y);
        let at = match self
            .window_of(&root)
            .and_then(|id| self.window_projection(id))
        {
            Some(plane) => plane.map(point).ok()?,
            None => point,
        };
        (at != self.pointer_location()
            && self
                .outputs
                .iter()
                .any(|(_, output)| output.frame.logical_rect().to_f64().contains_point(at)))
        .then_some(at)
    }

    /// The tree root and the surface's origin before the window's turn.
    pub(super) fn surface_frame(
        &self,
        surface: &WlSurface,
    ) -> Option<(WlSurface, Point<f64, GlobalLogical>)> {
        let mut root = surface.clone();
        let mut offset = LocalPoint::<f64, Logical>::default();
        while let Some(parent) = get_parent(&root) {
            let view = with_renderer_surface_state(&root, |s| s.view())??;
            offset += view.offset.to_f64();
            root = parent;
        }
        let origin = self.surface_origin(&root)?;
        Some((
            root,
            Point::new(origin.x() + offset.x, origin.y() + offset.y),
        ))
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! The pointer constraints of clients (zwp_pointer_constraints_v1) as the input path's gate
//! (`input::constraint`) sees them. Smithay keeps each constraint on its surface; here they
//! are read for the gate and activated or deactivated as it and the keyboard say:
//! - a constraint may hold only on the surface the pointer is on, and only while what that
//!   surface is part of holds the keyboard (a window in the background never takes the
//!   pointer);
//! - it activates on the first motion where it holds (the gate decides), and one that may no
//!   longer hold, the keyboard having gone elsewhere, is deactivated at the next motion;
//! - Smithay deactivates it when the pointer leaves its surface; a oneshot one is gone then.
//!
//! Where it holds is its region (all of the surface without one), cut to the surface's
//! input region and to the surface itself as it takes input (a rounded window's client tree:
//! the box its frame draws it in, less its corners' squares), on the desktop's coordinates.

use koke_geom::{GlobalLogical, Point, Rect};
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{
    RectangleKind, RegionAttributes, SurfaceAttributes, with_states,
};
use smithay::wayland::pointer_constraints::{
    PointerConstraint, PointerConstraintsHandler, with_pointer_constraint,
};

use crate::app::State;
use crate::app::focus::{FocusTarget, Hit};
use crate::app::windows::root_surface;
use crate::input::constraint::{Area, Constraint, ConstraintKind, OutputClip, Region, RegionOp};
use crate::wm::WindowId;

/// The constraint that may hold the pointer, and its surface.
pub(super) struct HeldConstraint {
    pub(super) surface: WlSurface,
    pub(super) constraint: Constraint,
}

/// Activation follows the motions (`app::input::pointer`), not the requests.
impl PointerConstraintsHandler for State {}

impl State {
    /// A warp must leave an active constraint alone, even if the scene is changing.
    pub(super) fn pointer_constrained(&self) -> bool {
        let pointer = &self.seat.pointer;
        pointer.current_focus().is_some_and(|surface| {
            with_pointer_constraint(&surface, pointer, |found| {
                found.is_some_and(|c| c.is_active())
            })
        })
    }

    /// The constraint that may hold the pointer at `at`: that of the surface it is on, while
    /// what the surface is part of holds the keyboard. The constraint of that surface which
    /// may no longer hold is deactivated instead.
    pub(super) fn settle_constraint(
        &mut self,
        at: Point<f64, GlobalLogical>,
    ) -> Option<HeldConstraint> {
        let pointer = self.seat.pointer.clone();
        // Fast path: a constraint can only apply to the surface that currently holds pointer
        // focus, so skip the full scene hit-test when that surface has no constraint.
        let focused = pointer.current_focus()?;
        let has_constraint = with_pointer_constraint(&focused, &pointer, |found| found.is_some());
        if !has_constraint {
            return None;
        }
        let Some(Hit::Surface {
            target,
            surface,
            origin,
        }) = self.hit(at)
        else {
            return None;
        };
        if focused != surface {
            return None;
        }
        let window = match &target {
            FocusTarget::Window(id) => Some(*id),
            _ => None,
        };
        let (kind, active, region) = with_pointer_constraint(&surface, &pointer, |found| {
            let found = found?;
            let kind = match &*found {
                PointerConstraint::Locked(_) => ConstraintKind::Lock,
                PointerConstraint::Confined(_) => ConstraintKind::Confine,
            };
            Some((kind, found.is_active(), found.region().cloned()))
        })?;
        if self.keyboard_owner() != Some(target) || self.agent_controls() {
            if active {
                with_pointer_constraint(&surface, &pointer, |found| {
                    if let Some(found) = found {
                        found.deactivate();
                    }
                });
            }
            return None;
        }
        let mut area = area_of(&surface, origin, region)?;
        if let Some(clips) = window.and_then(|id| self.client_tree_clips(id, &surface)) {
            area = area.clipped(clips)?;
        }
        Some(HeldConstraint {
            surface,
            constraint: Constraint { kind, active, area },
        })
    }

    /// Where window `id`'s client tree takes input on each output when `surface` is of that
    /// tree (not of a popup, which no clip cuts) and a clip cuts the tree (rounded corners):
    /// its client box less its corners' squares, as that output's clip has them. A constraint
    /// holds only there, so that a confined pointer never reaches the decoration through a
    /// cut corner and leaves (UB4-5), on the output it is on or on another one it goes to
    /// (W8-R2#1).
    fn client_tree_clips(&self, id: WindowId, surface: &WlSurface) -> Option<Vec<OutputClip>> {
        let window = self.windows.get(id)?.window();
        if window.toplevel()?.wl_surface() != &root_surface(surface) {
            return None;
        }
        self.client_input_clips(id, window)
    }

    /// Activates the constraint of `surface`: its client is told it holds.
    pub(super) fn activate_constraint(&self, surface: &WlSurface) {
        with_pointer_constraint(surface, &self.seat.pointer, |found| {
            if let Some(found) = found {
                found.activate();
            }
        });
    }

    /// The outputs' rectangles, which the pointer stays on.
    pub(super) fn desktop(&self) -> Vec<Rect<f64, GlobalLogical>> {
        self.outputs
            .iter()
            .map(|(_, entry)| entry.frame.logical_rect().to_f64())
            .collect()
    }
}

/// Where a constraint with `region` holds on `surface`, whose (0, 0) is at `origin`: none
/// for a surface without a size (unmapped).
fn area_of(
    surface: &WlSurface,
    origin: Point<f64, GlobalLogical>,
    region: Option<RegionAttributes>,
) -> Option<Area> {
    let size = with_renderer_surface_state(surface, |state| state.surface_size()).flatten()?;
    let input = with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .input_region
            .clone()
    });
    let surface = Rect::from_edges(
        origin.x(),
        origin.y(),
        origin.x() + f64::from(size.w),
        origin.y() + f64::from(size.h),
    )
    .ok()?;
    let regions = [region, input]
        .into_iter()
        .flatten()
        .map(|region| on_desktop(&region, origin))
        .collect();
    Some(Area::new(surface, regions))
}

/// `region` (in the coordinates of a surface whose (0, 0) is at `origin`) on the desktop.
fn on_desktop(region: &RegionAttributes, origin: Point<f64, GlobalLogical>) -> Region {
    Region(
        region
            .rects
            .iter()
            .filter_map(|(kind, rect)| {
                let op = match kind {
                    RectangleKind::Add => RegionOp::Add,
                    RectangleKind::Subtract => RegionOp::Subtract,
                };
                let left = origin.x() + f64::from(rect.loc.x);
                let top = origin.y() + f64::from(rect.loc.y);
                let rect = Rect::from_edges(
                    left,
                    top,
                    left + f64::from(rect.size.w),
                    top + f64::from(rect.size.h),
                )
                .ok()?;
                Some((op, rect))
            })
            .collect(),
    )
}

#[cfg(all(test, feature = "testkit"))]
mod tests;

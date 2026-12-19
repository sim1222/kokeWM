// SPDX-License-Identifier: GPL-3.0-or-later
//! The virtual devices of the one seat. Smithay assembles scroll frames, rejects
//! zero extents and releases outstanding buttons before removing a device.

use koke_geom::Point;
use koke_resource::census::Tracked;
use koke_time::Clock;
use smithay::backend::input::{
    AbsolutePositionEvent, ButtonState, Event, InputEvent as BackendEvent, PointerButtonEvent,
    PointerMotionEvent,
};
use smithay::wayland::virtual_pointer::{
    VirtualPointerBackend, VirtualPointerDevice, VirtualPointerHandler,
};

use super::{Origin, State, handle_from, micros};
use crate::app::census_keys::VIRTUAL_POINTERS;
use crate::input::constraint::onto_desktop;
use crate::input::{AxisFrame, InputEvent, OutputId};

#[derive(Default)]
pub(super) struct Pointers {
    next: u64,
    live: Vec<Pointer>,
}

struct Pointer {
    device: VirtualPointerDevice,
    id: u64,
    target: Target,
    _tracked: Tracked,
}

enum Target {
    Desktop,
    Output(OutputId),
    Gone,
}

impl Target {
    // Keep a stable id: Smithay returns None both for an unbound device and
    // after its weak output expires.
    fn new(state: &State, device: &VirtualPointerDevice) -> Self {
        let Some(output) = device.output() else {
            return Self::Desktop;
        };
        state
            .outputs
            .iter()
            .find(|(_, entry)| entry.output == output)
            .map_or(Self::Gone, |(id, _)| Self::Output(id))
    }

    fn absolute(&self, state: &State, x: f64, y: f64, time_us: u64) -> Option<InputEvent> {
        let outputs: Vec<_> = state
            .outputs
            .iter()
            .filter(|(id, _)| match self {
                Self::Desktop => true,
                Self::Output(target) => id == target,
                Self::Gone => false,
            })
            .map(|(_, entry)| entry.frame.logical_rect().to_f64())
            .collect();
        let first = outputs.first()?;
        let (mut left, mut top, mut right, mut bottom) =
            (first.left(), first.top(), first.right(), first.bottom());
        for rect in &outputs {
            left = left.min(rect.left());
            top = top.min(rect.top());
            right = right.max(rect.right());
            bottom = bottom.max(rect.bottom());
        }
        let target = Point::new(left + x * (right - left), top + y * (bottom - top));
        let point = onto_desktop(target, &outputs)?;
        let (output, entry) = state.outputs.iter().find(|(id, entry)| match self {
            Self::Output(target) => id == target,
            _ => entry.frame.logical_rect().to_f64().contains_point(point),
        })?;
        let origin = entry.frame.origin().to_f64();
        Some(InputEvent::PointerMotionAbsolute {
            output,
            at: Point::new(point.x() - origin.x(), point.y() - origin.y()),
            time_us,
        })
    }
}

impl VirtualPointerHandler for State {
    fn process_virtual_pointer_event(&mut self, event: BackendEvent<VirtualPointerBackend>) {
        let time_us = micros(self.clock.now());
        let pointers = &self.input.virtual_pointers;
        let input = match event {
            BackendEvent::DeviceAdded { device } => {
                // The wl_seat resource may already be gone at disconnect. Keep the
                // admitted devices until Smithay sends their final releases.
                if device
                    .wl_seat()
                    .is_some_and(|seat| !self.seat.seat.owns(seat))
                {
                    return;
                }
                let target = Target::new(self, &device);
                let pointers = &mut self.input.virtual_pointers;
                pointers.next += 1;
                pointers.live.push(Pointer {
                    device,
                    id: pointers.next,
                    target,
                    _tracked: self.census.track(VIRTUAL_POINTERS),
                });
                return;
            }
            BackendEvent::DeviceRemoved { device } => {
                self.input
                    .virtual_pointers
                    .live
                    .retain(|p| p.device != device);
                return;
            }
            BackendEvent::PointerMotion { event } => {
                let device = event.device();
                if !pointers.live.iter().any(|p| p.device == device) {
                    return;
                }
                let delta = Point::new(event.delta_x(), event.delta_y());
                InputEvent::PointerMotion {
                    delta,
                    unaccel: delta,
                    time_us,
                }
            }
            BackendEvent::PointerMotionAbsolute { event } => {
                let device = event.device();
                let Some(input) = pointers
                    .live
                    .iter()
                    .find(|p| p.device == device)
                    .and_then(|p| p.target.absolute(self, event.x(), event.y(), time_us))
                else {
                    return;
                };
                input
            }
            BackendEvent::PointerButton { event } => {
                let device = event.device();
                let Some(p) = pointers.live.iter().find(|p| p.device == device) else {
                    return;
                };
                InputEvent::VirtualButton {
                    pointer: p.id,
                    button: event.button_code(),
                    pressed: event.state() == ButtonState::Pressed,
                    time_us,
                }
            }
            BackendEvent::PointerAxis { event } => {
                let device = event.device();
                if !pointers.live.iter().any(|p| p.device == device) {
                    return;
                }
                InputEvent::PointerAxis(AxisFrame::from_event(&event, time_us))
            }
            _ => return,
        };
        handle_from(self, input, Origin::VirtualPointer);
    }
}

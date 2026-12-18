// SPDX-License-Identifier: GPL-3.0-or-later
//! Send directly to the client's resources so Smithay's user focus, grab and
//! last enter serial stay unchanged.

#[cfg(all(test, feature = "testkit"))]
mod tests;

use std::collections::{HashMap, HashSet};

use smithay::backend::input::InputTime;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_pointer::{
    Axis, AxisRelativeDirection, AxisSource, ButtonState, WlPointer,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::compositor::CompositorHandler;

use crate::app::agent_delivery::{Delivery, State, WindowId, target::Target, valid_delta};

#[derive(Default)]
pub(super) struct Pointer {
    focus: Option<Focus>,
    buttons: HashMap<u32, HashSet<ObjectId>>,
}

struct Focus {
    id: WindowId,
    surface: WlSurface,
    position: (f64, f64),
    pointers: HashMap<ObjectId, WlPointer>,
}

impl Pointer {
    pub(super) fn held(&self) -> Option<(WindowId, WlSurface)> {
        let focus = self.focus.as_ref()?;
        (!self.buttons.is_empty()).then(|| (focus.id, focus.surface.clone()))
    }

    pub(super) fn clear(&mut self) {
        self.buttons.clear();
        if let Some(focus) = self.focus.take().filter(|f| f.surface.is_alive()) {
            let serial = SERIAL_COUNTER.next_serial().into();
            for pointer in focus.pointers.values().filter(|p| p.is_alive()) {
                pointer.leave(serial, &focus.surface);
                frame(pointer);
            }
        }
    }

    pub(super) fn motion(&mut self, state: &State, target: &Target) -> Delivery {
        self.deliver(state, target, Event::Motion)
    }

    pub(super) fn button(
        &mut self,
        state: &State,
        target: &Target,
        button: u32,
        pressed: bool,
    ) -> Delivery {
        if !(0x110..=0x11f).contains(&button) || self.buttons.contains_key(&button) == pressed {
            return Err("invalid button transition");
        }
        let direction = if pressed {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        };
        self.deliver(state, target, Event::Button(button, direction))
    }

    pub(super) fn scroll(&mut self, state: &State, target: &Target, x: f64, y: f64) -> Delivery {
        if !valid_delta(x, y) || (x == 0. && y == 0.) {
            return Err("invalid scroll");
        }
        self.deliver(state, target, Event::Scroll(x, y))
    }

    fn deliver(&mut self, state: &State, target: &Target, event: Event) -> Delivery {
        let client = target.surface.client().ok_or("target gone")?;
        let scale = state.client_compositor_state(&client).client_scale();
        let x = (target.at.x() - target.origin.x()) * scale;
        let y = (target.at.y() - target.origin.y()) * scale;
        let (x, y) = if fits_fixed(x, y) {
            (x, y)
        } else if matches!(event, Event::Button(_, ButtonState::Released)) {
            self.focus.as_ref().ok_or("lost pointer target")?.position
        } else {
            return Err("invalid coordinates");
        };
        let event = match event {
            Event::Scroll(dx, dy) => {
                let (dx, dy) = (dx * scale, dy * scale);
                if !fits_fixed(dx, dy) {
                    return Err("invalid scroll");
                }
                Event::Scroll(dx, dy)
            }
            other => other,
        };
        let pointers: HashMap<_, _> = state
            .seat
            .pointer
            .client_pointers(&client)
            .map(|p| (p.id(), p))
            .collect();
        if pointers.is_empty() {
            return Err("pointer not bound");
        }
        if self
            .focus
            .as_ref()
            .is_some_and(|f| f.id != target.id || f.surface != target.surface)
        {
            if !self.buttons.is_empty() {
                return Err("lost pointer target");
            }
            self.clear();
        }
        let next = Focus {
            id: target.id,
            surface: target.surface.clone(),
            position: (x, y),
            pointers,
        };
        if let Event::Button(code, ButtonState::Pressed) = event {
            self.buttons
                .insert(code, next.pointers.keys().cloned().collect());
        }
        next.send(self.focus.as_ref(), &event, &self.buttons);
        if let Event::Button(code, ButtonState::Released) = event {
            self.buttons.remove(&code);
        }
        self.focus = Some(next);
        Ok(())
    }
}

impl Focus {
    fn send(
        &self,
        previous: Option<&Self>,
        event: &Event,
        buttons: &HashMap<u32, HashSet<ObjectId>>,
    ) {
        let time = InputTime::now().millis();
        let (x, y) = self.position;
        let moving =
            matches!(event, Event::Motion) || previous.is_some_and(|f| f.position != self.position);
        let entering = |id: &ObjectId| previous.is_none_or(|f| !f.pointers.contains_key(id));
        let enter = self
            .pointers
            .keys()
            .any(entering)
            .then(|| SERIAL_COUNTER.next_serial().into());
        let mut button = None;
        for (id, pointer) in &self.pointers {
            let entered = enter.filter(|_| entering(id));
            if let Some(serial) = entered {
                pointer.enter(serial, &self.surface, x, y);
            } else if moving {
                pointer.motion(time, x, y);
            }
            match *event {
                Event::Motion => {}
                Event::Button(code, direction) => {
                    if buttons.get(&code).is_some_and(|ids| ids.contains(id)) {
                        let serial =
                            *button.get_or_insert_with(|| SERIAL_COUNTER.next_serial().into());
                        pointer.button(serial, time, code, direction);
                    } else if entered.is_none() && !moving {
                        continue;
                    }
                }
                Event::Scroll(dx, dy) => scroll(pointer, time, dx, dy),
            }
            frame(pointer);
        }
    }
}

fn scroll(pointer: &WlPointer, time: u32, x: f64, y: f64) {
    let axes = [(Axis::HorizontalScroll, x), (Axis::VerticalScroll, y)]
        .into_iter()
        .filter(|(_, value)| *value != 0.);
    if pointer.version() >= 5 {
        pointer.axis_source(AxisSource::Continuous);
    }
    for (axis, value) in axes.clone() {
        if pointer.version() >= 9 {
            pointer.axis_relative_direction(axis, AxisRelativeDirection::Identical);
        }
        pointer.axis(time, axis, value);
    }
    if pointer.version() >= 5 {
        // Each scroll action ends its own sequence in a separate frame.
        pointer.frame();
        pointer.axis_source(AxisSource::Continuous);
        for (axis, _) in axes {
            pointer.axis_stop(time, axis);
        }
    }
}

enum Event {
    Motion,
    Button(u32, ButtonState),
    Scroll(f64, f64),
}

fn frame(pointer: &WlPointer) {
    if pointer.version() >= 5 {
        pointer.frame();
    }
}

fn fits_fixed(x: f64, y: f64) -> bool {
    // Wayland serializes fixed-point arguments as signed 24.8 values.
    let range = -8_388_608.0..8_388_608.0;
    range.contains(&x) && range.contains(&y)
}

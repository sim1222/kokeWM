// SPDX-License-Identifier: GPL-3.0-or-later
//! Send directly to the target's bound keyboards. Smithay retains the user's
//! focus, modifiers, grab, IME and input serials.

#[cfg(all(test, feature = "testkit"))]
mod tests;

use std::collections::HashMap;

use smithay::backend::input::InputTime;
use smithay::input::keyboard::{Keycode, Keysym, SerializedMods, xkb};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_keyboard::{KeyState, WlKeyboard};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;

use crate::app::agent_delivery::{Delivery, KEY_MAX, MAX_TEXT_CHARS, State, WindowId, text};

#[derive(Default)]
pub(super) struct Keyboard {
    focus: Option<Focus>,
}

struct Focus {
    id: WindowId,
    surface: WlSurface,
    keyboards: HashMap<ObjectId, WlKeyboard>,
    pressed: Vec<u32>,
    layout: Layout,
    xkb: xkb::State,
}

struct Layout {
    source: std::rc::Rc<str>,
    group: u32,
}

impl Layout {
    fn current(state: &mut State) -> Result<Self, &'static str> {
        let mut cached = state.agent_seats.keymap.take();
        let layout = state.seat.keyboard.clone().with_xkb_state(state, |ctx| {
            let xkb = ctx.xkb().lock().map_err(|_| "keyboard unavailable")?;
            Ok::<_, &'static str>(Self {
                source: cached
                    .get_or_insert_with(|| xkb.keymap_as_string().into())
                    .clone(),
                group: xkb.active_layout().0,
            })
        })?;
        state.agent_seats.keymap = cached;
        Ok(layout)
    }

    fn for_keys(&self, pressed: &[u32]) -> Result<xkb::State, &'static str> {
        let map = text::compile(self.source.to_string())?;
        let mut xkb = xkb::State::new(&map);
        xkb.update_mask(0, 0, 0, 0, 0, self.group);
        // A seat keymap change also reaches the target. Replay only this
        // agent's chord, in press order, under the new map.
        for &code in pressed {
            xkb.update_key(Keycode::new(code + 8), xkb::KeyDirection::Down);
        }
        Ok(xkb)
    }
}

impl Keyboard {
    pub(super) fn held(&self) -> Option<(WindowId, WlSurface)> {
        let focus = self.focus.as_ref()?;
        (!focus.pressed.is_empty()).then(|| (focus.id, focus.surface.clone()))
    }

    pub(super) fn keymap_changed(&mut self, state: &mut State) -> Delivery {
        if let Some(focus) = self.focus.as_mut().filter(|f| f.surface.is_alive()) {
            focus.update_layout(Layout::current(state)?)?;
            let serial = SERIAL_COUNTER.next_serial().into();
            for keyboard in focus.keyboards.values().filter(|k| k.is_alive()) {
                focus.send_modifiers(keyboard, serial);
            }
        }
        Ok(())
    }

    pub(super) fn clear(&mut self) {
        if let Some(focus) = self.focus.take()
            && focus.surface.is_alive()
        {
            let serial = SERIAL_COUNTER.next_serial().into();
            for keyboard in focus.keyboards.into_values() {
                if keyboard.is_alive() {
                    keyboard.leave(serial, &focus.surface);
                }
            }
        }
    }

    pub(super) fn key(
        &mut self,
        state: &mut State,
        id: WindowId,
        surface: &WlSurface,
        code: u32,
        pressed: bool,
    ) -> Delivery {
        if !(1..=KEY_MAX).contains(&code) {
            return Err("invalid key");
        }
        let down = self
            .focus
            .as_ref()
            .is_some_and(|focus| focus.pressed.contains(&code));
        if down == pressed {
            return Err("invalid key transition");
        }
        let focus = self.focus(state, id, surface)?;
        let (direction, key_state) = if pressed {
            focus.pressed.push(code);
            (xkb::KeyDirection::Down, KeyState::Pressed)
        } else {
            focus.pressed.retain(|&held| held != code);
            (xkb::KeyDirection::Up, KeyState::Released)
        };
        let changed = focus.xkb.update_key(Keycode::new(code + 8), direction);
        let serial = SERIAL_COUNTER.next_serial().into();
        let time = InputTime::now().millis();
        for keyboard in focus.keyboards.values() {
            keyboard.key(serial, time, code, key_state);
            if changed != 0 {
                focus.send_modifiers(keyboard, serial);
            }
        }
        Ok(())
    }

    pub(super) fn text(
        &mut self,
        state: &mut State,
        id: WindowId,
        surface: &WlSurface,
        text: String,
    ) -> Delivery {
        if text.chars().nth(MAX_TEXT_CHARS).is_some() {
            return Err("text too long");
        }
        if self.held().is_some() || text.is_empty() || text.contains('\0') {
            return Err("invalid text or keys held");
        }
        let symbols: Vec<_> = text.chars().map(Keysym::from_char).collect();
        if symbols.iter().any(|s| s.raw() == 0) {
            return Err("unsupported character");
        }
        let focus = self.focus(state, id, surface)?;
        text::send(
            focus.keyboards.values(),
            &symbols,
            &focus.xkb.get_keymap(),
            focus.modifiers(),
        )
    }

    fn focus(
        &mut self,
        state: &mut State,
        id: WindowId,
        surface: &WlSurface,
    ) -> Result<&mut Focus, &'static str> {
        let client = surface.client().ok_or("target gone")?;
        let keyboards: HashMap<_, _> = state
            .seat
            .keyboard
            .client_keyboards(&client)
            .map(|keyboard| (keyboard.id(), keyboard))
            .collect();
        if keyboards.is_empty() {
            return Err("keyboard not bound");
        }
        let layout = Layout::current(state)?;
        if self
            .focus
            .as_ref()
            .is_some_and(|f| f.id != id || f.surface != *surface)
        {
            if self.held().is_some() {
                return Err("keys held on another target");
            }
            self.clear();
        }
        let (focus, changed) = match &mut self.focus {
            Some(focus) => {
                let changed = focus.update_layout(layout)?;
                (focus, changed)
            }
            slot @ None => (
                slot.insert(Focus {
                    id,
                    surface: surface.clone(),
                    keyboards: HashMap::new(),
                    pressed: Vec::new(),
                    xkb: layout.for_keys(&[])?,
                    layout,
                }),
                false,
            ),
        };
        let mut serial = None;
        for (resource, keyboard) in &keyboards {
            let entering = !focus.keyboards.contains_key(resource);
            if !entering && !changed {
                continue;
            }
            let serial = *serial.get_or_insert_with(|| SERIAL_COUNTER.next_serial().into());
            if entering {
                let keys = focus
                    .pressed
                    .iter()
                    .flat_map(|code| code.to_ne_bytes())
                    .collect();
                keyboard.enter(serial, surface, keys);
            }
            focus.send_modifiers(keyboard, serial);
        }
        focus.keyboards = keyboards;
        Ok(focus)
    }
}

impl Focus {
    fn update_layout(&mut self, layout: Layout) -> Result<bool, &'static str> {
        if !std::rc::Rc::ptr_eq(&self.layout.source, &layout.source)
            && self.layout.source != layout.source
        {
            self.xkb = layout.for_keys(&self.pressed)?;
            self.layout = layout;
        } else if self.layout.group != layout.group {
            // Only the group follows the seat. Replaying held keys would lose locks and latches.
            let mods = self.modifiers();
            self.xkb.update_mask(
                mods.depressed,
                mods.latched,
                mods.locked,
                0,
                0,
                layout.group,
            );
            self.layout.group = layout.group;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    fn modifiers(&self) -> SerializedMods {
        SerializedMods {
            depressed: self.xkb.serialize_mods(xkb::STATE_MODS_DEPRESSED),
            latched: self.xkb.serialize_mods(xkb::STATE_MODS_LATCHED),
            locked: self.xkb.serialize_mods(xkb::STATE_MODS_LOCKED),
            layout_effective: self.xkb.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
        }
    }

    fn send_modifiers(&self, keyboard: &WlKeyboard, serial: u32) {
        let mods = self.modifiers();
        keyboard.modifiers(
            serial,
            mods.depressed,
            mods.latched,
            mods.locked,
            mods.layout_effective,
        );
    }
}

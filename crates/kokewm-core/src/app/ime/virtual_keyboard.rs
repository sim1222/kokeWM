// SPDX-License-Identifier: GPL-3.0-or-later
//! The virtual keyboards (m2-plan 3.4 as 14.4 corrected it, m3-plan 3 の 41): kokeWM's own
//! zwp_virtual_keyboard_v1 (`protocols::virtual_keyboard`), for the clients that hold the
//! virtual keyboard's privilege (every client of the listening socket). The input method
//! kokeWM starts gives keys back through one, and makes one at each activation; a typing
//! tool types text through one with a keymap of its own.
//!
//! Their keys go through the input path as keys of their own source (`app::input`, which
//! sends each where the key router places it). Their keymaps are not applied, so they never
//! make the clients' keymap change for good:
//! - The input method's keys (those of a client that holds the input method's privilege)
//!   are read with the seat's keymap, whatever its own; one whose keymap is not the seat's
//!   is logged once. Its modifiers are not taken: they mirror what its grab was sent.
//! - Another client's keys are read with the seat's keymap while its keymap is the seat's
//!   (or cannot be read). Under a keymap of its own, a key goes as the seat's key that types
//!   its keysym without modifiers, if there is one, and is otherwise typed under its own
//!   keymap for the moment (Smithay's `inject_text_keysyms`: the client with the keyboard
//!   gets a keymap of that keysym, the key, and the seat's keymap again; at the press, and
//!   its release is no event). A release goes as its press was read, though the keymap
//!   changed in between. Its modifiers are not taken either.
//!
//! When one goes, the keys it holds are released.

use std::collections::HashMap;

use koke_resource::census::Tracked;
use koke_time::Clock;
use smithay::input::keyboard::{Keycode, Keysym};
use smithay::reexports::wayland_server::Client;

use super::super::State;
use super::super::census_keys::IME_VIRTUAL_KEYBOARDS;
use super::super::client::ClientCaps;
use super::super::input::{self, micros};
use crate::input::own_keymap::{OwnKeymap, seat_key};
use crate::input::{InputEvent, KeySource};
use crate::protocols::virtual_keyboard::{VirtualKeyboardHandler, VirtualKeyboardId};

/// The live virtual keyboards.
#[derive(Default)]
pub(super) struct VirtualKeyboards(HashMap<VirtualKeyboardId, LiveKeyboard>);

/// A live virtual keyboard: whose it is, how its keys are read, and its place in the census.
struct LiveKeyboard {
    /// It is the input method's: its keys are read with the seat's keymap.
    input_method: bool,
    /// It was logged for a keymap that is not the seat's (the input method's only).
    logged: bool,
    /// Its own keymap, while it is not the seat's (not the input method's).
    own: Option<OwnKeymap>,
    /// Each ordinary key's translation at press time, including identity mappings.
    read: HashMap<Keycode, Read>,
    _tracked: Tracked,
}

/// How a key pressed under a virtual keyboard's own keymap was read.
#[derive(Copy, Clone, Debug)]
enum Read {
    /// As this key of the seat's.
    Seat(Keycode),
    /// Typed under its own keymap, or not at all: its release is no event.
    Typed,
}

impl State {
    pub(in crate::app) fn remote_keys_down(&self) -> bool {
        self.ime
            .virtual_keyboards
            .0
            .values()
            .any(|keyboard| !keyboard.read.is_empty())
    }

    pub(in crate::app) fn forget_remote_presses(&mut self) {
        for keyboard in self
            .ime
            .virtual_keyboards
            .0
            .values_mut()
            .filter(|k| !k.input_method)
        {
            keyboard.read.clear();
        }
    }

    /// Whether virtual keyboard `keyboard` (by its number, as its key source names it) lives.
    pub(crate) fn virtual_keyboard_lives(&self, keyboard: u64) -> bool {
        self.ime
            .virtual_keyboards
            .0
            .keys()
            .any(|id| id.raw() == keyboard)
    }

    /// How a press of a key whose own keymap types `own_keysym` is read: as the seat's key
    /// that types the keysym without modifiers, else typed under the own keymap now (a key
    /// that types no keysym, not at all).
    fn read_own_press(&mut self, own_keysym: Option<Keysym>) -> Read {
        let Some(keysym) = own_keysym else {
            return Read::Typed;
        };
        let keyboard = self.seat.keyboard.clone();
        let seat = keyboard.with_xkb_state(self, |context| {
            let xkb = context.xkb().lock().ok()?;
            let layout = xkb.active_layout();
            seat_key(keysym, |code| xkb.raw_syms_for_key_in_layout(code, layout))
        });
        match seat {
            Some(code) => Read::Seat(code),
            None => {
                self.user_activity();
                if !self.agent_keys_blocked() {
                    keyboard.inject_text_keysyms(self, &[keysym]);
                }
                Read::Typed
            }
        }
    }

    fn virtual_key_event(&mut self, source: KeySource, code: Keycode, pressed: bool) {
        let time_us = micros(self.clock.now());
        input::handle(
            self,
            InputEvent::Key {
                code,
                pressed,
                time_us,
                source,
            },
        );
    }
}

impl VirtualKeyboardHandler for State {
    fn new_virtual_keyboard(&mut self, id: VirtualKeyboardId, client: &Client) {
        let keyboard = LiveKeyboard {
            input_method: ClientCaps::of(client).contains(ClientCaps::INPUT_METHOD),
            logged: false,
            own: None,
            read: HashMap::new(),
            _tracked: self.census.track(IME_VIRTUAL_KEYBOARDS),
        };
        self.ime.virtual_keyboards.0.insert(id, keyboard);
    }

    fn virtual_keyboard_keymap(&mut self, id: VirtualKeyboardId, keymap: Option<String>) {
        let seats = self.ime.grab.keymap_text();
        let same = keymap.is_some() && keymap.as_deref() == seats;
        let Some(keyboard) = self.ime.virtual_keyboards.0.get_mut(&id) else {
            return;
        };
        if !keyboard.input_method {
            keyboard.own = keymap
                .filter(|_| !same)
                .and_then(|text| OwnKeymap::new(&text));
            return;
        }
        if !same && !keyboard.logged {
            keyboard.logged = true;
            tracing::warn!(
                bytes = keymap.as_ref().map(String::len),
                "a virtual keyboard's keymap is not the seat's; its keys are read with the seat's"
            );
        }
    }

    fn virtual_keyboard_key(&mut self, id: VirtualKeyboardId, code: Keycode, pressed: bool) {
        let Some(keyboard) = self.ime.virtual_keyboards.0.get_mut(&id) else {
            return;
        };
        if keyboard.input_method {
            self.virtual_key_event(KeySource::Auxiliary(id.raw()), code, pressed);
            return;
        }
        let source = KeySource::Remote(id.raw());
        if !pressed {
            if let Some(Read::Seat(seat)) = keyboard.read.remove(&code)
                && !keyboard
                    .read
                    .values()
                    .any(|r| matches!(r, Read::Seat(c) if *c == seat))
            {
                self.virtual_key_event(source, seat, false);
            }
            return;
        }
        if keyboard.read.contains_key(&code) {
            return;
        }
        let read = match &keyboard.own {
            Some(own) => {
                let sym = own.keysym(code);
                self.read_own_press(sym)
            }
            None => Read::Seat(code),
        };
        if let Some(keyboard) = self.ime.virtual_keyboards.0.get_mut(&id) {
            keyboard.read.insert(code, read);
            if let Read::Seat(seat) = read {
                self.virtual_key_event(source, seat, true);
            }
        }
    }

    fn virtual_keyboard_gone(&mut self, id: VirtualKeyboardId) {
        if let Some(keyboard) = self.ime.virtual_keyboards.0.remove(&id) {
            self.input.control_keyboard_gone(id.raw());
            if keyboard.input_method {
                input::release_virtual_keys(self, id.raw());
            } else {
                input::release_remote_keys(self, Some(id.raw()));
            }
        }
    }
}

#[cfg(all(test, feature = "testkit"))]
mod own_keymap_tests;
#[cfg(all(test, feature = "testkit"))]
mod tests;

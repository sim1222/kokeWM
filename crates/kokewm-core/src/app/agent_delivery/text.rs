// SPDX-License-Identifier: GPL-3.0-or-later
//! A temporary keymap encodes the text itself. Smithay broadcasts keymap
//! changes to every keyboard on a seat, so send this one only to the target.

use std::fmt::Write;

use smithay::input::keyboard::{KeymapFile, Keysym, SerializedMods, xkb};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_keyboard::{
    KeyState, KeymapFormat, WlKeyboard,
};

use super::{Delivery, Devices, InputTime, KEY_MAX, SERIAL_COUNTER, State};

// Clients may handle shortcuts by physical code even with a temporary keymap.
const FIRST_TEXT_KEY: u32 = KEY_MAX + 1;

impl Devices {
    pub(super) fn type_text(&self, state: &mut State, symbols: &[Keysym]) -> Delivery {
        let client = self
            .keyboard
            .current_focus()
            .and_then(|surface| surface.client())
            .ok_or("lost keyboard target")?;
        let keyboards: Vec<_> = self.keyboard.client_keyboards(&client).collect();
        let original = self
            .keyboard
            .with_xkb_state(state, |ctx| {
                ctx.xkb().lock().ok().map(|xkb| xkb.keymap_as_string())
            })
            .ok_or("keyboard unavailable")?;
        let mods = self.keyboard.modifier_state().serialized;
        send(&keyboards, symbols, &compile(original)?, mods)
    }
}

pub(super) fn send<'a>(
    keyboards: impl IntoIterator<Item = &'a WlKeyboard>,
    symbols: &[Keysym],
    original: &xkb::Keymap,
    mods: SerializedMods,
) -> Delivery {
    let restore = KeymapFile::new(original);
    let temporary = KeymapFile::new(&compile(layout(symbols))?);
    for keyboard in keyboards {
        // Reserve the restoration fd before changing the client's keymap.
        let mut sent = false;
        restore
            .with_fd(keyboard.version() >= 7, |fd, size| {
                if temporary.send(keyboard).is_err() {
                    return;
                }
                keyboard.modifiers(serial(), 0, 0, 0, 0);
                for code in FIRST_TEXT_KEY..FIRST_TEXT_KEY + symbols.len() as u32 {
                    let time = InputTime::now().millis();
                    keyboard.key(serial(), time, code, KeyState::Pressed);
                    keyboard.key(serial(), time, code, KeyState::Released);
                }
                keyboard.keymap(KeymapFormat::XkbV1, fd, size as u32);
                keyboard.modifiers(
                    serial(),
                    mods.depressed,
                    mods.latched,
                    mods.locked,
                    mods.layout_effective,
                );
                sent = true;
            })
            .map_err(|_| "cannot restore keymap")?;
        if !sent {
            return Err("cannot send text keymap");
        }
    }
    Ok(())
}

fn serial() -> u32 {
    SERIAL_COUNTER.next_serial().into()
}

pub(super) fn compile(source: String) -> Result<xkb::Keymap, &'static str> {
    xkb::Keymap::new_from_string(
        &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        source,
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .ok_or("cannot compile keymap")
}

fn layout(symbols: &[Keysym]) -> String {
    let first = FIRST_TEXT_KEY + 8;
    let last = first + symbols.len() as u32 - 1;
    let mut codes = String::new();
    let mut keys = String::new();
    for (index, &symbol) in symbols.iter().enumerate() {
        let code = first + index as u32;
        let name = xkb::keysym_get_name(symbol);
        let _ = writeln!(codes, "<K{index}> = {code};");
        let _ = writeln!(keys, "key <K{index}> {{ [ {name} ] }};");
    }
    format!(
        r#"xkb_keymap {{
        xkb_keycodes "text" {{ minimum = 8; maximum = {last}; {codes} }};
        xkb_types "text" {{ include "complete" }};
        xkb_compatibility "text" {{ include "complete" }};
        xkb_symbols "text" {{ {keys} }};
    }};"#
    )
}

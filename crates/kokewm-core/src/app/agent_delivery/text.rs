// SPDX-License-Identifier: GPL-3.0-or-later
//! A temporary keymap encodes the text itself. Smithay broadcasts keymap
//! changes to every keyboard on a seat, so send this one only to the target.

use std::fmt::Write;

use smithay::input::keyboard::{KeymapFile, Keysym, xkb};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_keyboard::{KeyState, KeymapFormat};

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
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let restore = compile(&context, original)?;
        let mods = self.keyboard.modifier_state().serialized;
        let temporary = compile(&context, layout(symbols))?;
        for keyboard in &keyboards {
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
}

fn serial() -> u32 {
    SERIAL_COUNTER.next_serial().into()
}

fn compile(context: &xkb::Context, source: String) -> Result<KeymapFile, &'static str> {
    let keymap = xkb::Keymap::new_from_string(
        context,
        source,
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .ok_or("cannot compile keymap")?;
    Ok(KeymapFile::new(&keymap))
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

// SPDX-License-Identifier: GPL-3.0-or-later
//! The keys of the virtual keyboards (m2-plan 3.4 as 14.4 corrected it): where each press
//! went, by keycode, so that its release goes there too.
//!
//! A press is placed when it comes, by how the seat holds its key then:
//! - with a press the router took (the input method's grab got it, and the input method
//!   hands the key back through its virtual keyboard while it is held): to the client with
//!   the keyboard, past the seat's state, which the seat's own press moved already;
//! - not at all: into the seat's state as the virtual keyboard's own key, and on to the
//!   client;
//! - with a press a client has already, or one of a virtual keyboard: nowhere.
//!
//! A release goes where its press went, and one without its press nowhere (fcitx5 sends one
//! for every key it swallowed, and the release of a key it handed back only after the
//! seat's release went to its grab). A virtual keyboard that goes gives its presses up.

use smithay::input::keyboard::Keycode;

/// Where a key of a virtual keyboard goes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum VirtualRoute {
    /// To the client with the keyboard, without moving the seat's state.
    Forward,
    /// Into the seat's state, as the virtual keyboard's own key, and on to the client.
    Source,
    /// Nowhere.
    Drop,
}

/// How the seat holds a key when a virtual keyboard presses it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum SeatKey {
    /// Not at all.
    Free,
    /// With a press the router took: no client has it.
    Taken,
    /// With a press a client has.
    Client,
}

/// A press of a virtual keyboard: whose, of what, and where it went.
#[derive(Copy, Clone, Debug)]
struct Press {
    keyboard: u64,
    code: Keycode,
    route: VirtualRoute,
}

/// The presses of the virtual keyboards, until their releases.
#[derive(Debug, Default)]
pub(super) struct VirtualKeys {
    pressed: Vec<Press>,
}

impl VirtualKeys {
    pub(super) fn is_empty(&self) -> bool {
        self.pressed.is_empty()
    }

    /// Where `keyboard`'s press of `code` goes, the seat holding the key as `seat` says.
    pub(super) fn press(&mut self, keyboard: u64, code: Keycode, seat: SeatKey) -> VirtualRoute {
        if self.pressed.iter().any(|press| press.code == code) {
            return VirtualRoute::Drop;
        }
        let route = match seat {
            SeatKey::Taken => VirtualRoute::Forward,
            SeatKey::Free => VirtualRoute::Source,
            SeatKey::Client => return VirtualRoute::Drop,
        };
        self.pressed.push(Press {
            keyboard,
            code,
            route,
        });
        route
    }

    /// Where `keyboard`'s release of `code` goes: where its press went.
    pub(super) fn release(&mut self, keyboard: u64, code: Keycode) -> VirtualRoute {
        let Some(at) = self
            .pressed
            .iter()
            .position(|press| press.keyboard == keyboard && press.code == code)
        else {
            return VirtualRoute::Drop;
        };
        self.pressed.remove(at).route
    }

    /// Gives up the presses of `keyboard`, which went. Returns the keys of those that went
    /// past the seat's state, in order: the client is sent their releases (the seat
    /// releases the virtual keyboard's own keys itself).
    pub(super) fn gone(&mut self, keyboard: u64) -> Vec<Keycode> {
        let mut forwarded = Vec::new();
        self.pressed.retain(|press| {
            if press.keyboard != keyboard {
                return true;
            }
            if press.route == VirtualRoute::Forward {
                forwarded.push(press.code);
            }
            false
        });
        forwarded
    }
}

#[cfg(test)]
mod tests {
    use smithay::input::keyboard::Keycode;

    use super::{SeatKey, VirtualKeys, VirtualRoute};

    const A: Keycode = Keycode::new(38);
    const B: Keycode = Keycode::new(56);
    const FCITX: u64 = 1;
    const OTHER: u64 = 2;

    /// m2-plan 14.4: fcitx5 hands back a key its grab got while the key is held, and
    /// releases it after the seat's release went to the grab; the repeats it makes come as
    /// a release and a press each.
    #[test]
    fn a_key_handed_back_goes_past_the_seat_and_so_do_its_repeats_and_release() {
        let mut keys = VirtualKeys::default();
        assert_eq!(keys.press(FCITX, A, SeatKey::Taken), VirtualRoute::Forward);
        assert_eq!(keys.release(FCITX, A), VirtualRoute::Forward);
        assert_eq!(keys.press(FCITX, A, SeatKey::Taken), VirtualRoute::Forward);
        assert_eq!(
            keys.release(FCITX, A),
            VirtualRoute::Forward,
            "the seat's release went to the grab before"
        );
        assert_eq!(keys.release(FCITX, A), VirtualRoute::Drop, "once");
    }

    #[test]
    fn a_free_key_is_the_virtual_keyboards_own() {
        let mut keys = VirtualKeys::default();
        assert_eq!(keys.press(OTHER, A, SeatKey::Free), VirtualRoute::Source);
        assert_eq!(keys.release(OTHER, A), VirtualRoute::Source);
    }

    /// A key the client got from the seat, or another virtual keyboard holds, is not
    /// pressed twice; nor is one a virtual keyboard holds already.
    #[test]
    fn a_key_held_elsewhere_is_not_pressed_again() {
        let mut keys = VirtualKeys::default();
        assert_eq!(keys.press(FCITX, A, SeatKey::Client), VirtualRoute::Drop);
        assert_eq!(keys.release(FCITX, A), VirtualRoute::Drop);

        assert_eq!(keys.press(OTHER, B, SeatKey::Free), VirtualRoute::Source);
        assert_eq!(keys.press(FCITX, B, SeatKey::Client), VirtualRoute::Drop);
        assert_eq!(keys.press(OTHER, B, SeatKey::Client), VirtualRoute::Drop);
        assert_eq!(keys.release(FCITX, B), VirtualRoute::Drop, "not its press");
        assert_eq!(keys.release(OTHER, B), VirtualRoute::Source);

        assert_eq!(keys.press(FCITX, A, SeatKey::Taken), VirtualRoute::Forward);
        assert_eq!(keys.press(FCITX, A, SeatKey::Taken), VirtualRoute::Drop);
        assert_eq!(keys.press(OTHER, A, SeatKey::Taken), VirtualRoute::Drop);
        assert_eq!(keys.release(FCITX, A), VirtualRoute::Forward);
        assert_eq!(keys.release(FCITX, A), VirtualRoute::Drop, "pressed once");
    }

    /// fcitx5 releases every key its grab got, also those it swallowed.
    #[test]
    fn a_release_without_its_press_goes_nowhere() {
        let mut keys = VirtualKeys::default();
        assert_eq!(keys.release(FCITX, A), VirtualRoute::Drop);
        assert_eq!(keys.press(FCITX, A, SeatKey::Taken), VirtualRoute::Forward);
        assert_eq!(keys.release(FCITX, B), VirtualRoute::Drop);
    }

    #[test]
    fn a_virtual_keyboard_that_goes_gives_its_presses_up() {
        let mut keys = VirtualKeys::default();
        assert_eq!(keys.press(FCITX, B, SeatKey::Taken), VirtualRoute::Forward);
        assert_eq!(keys.press(FCITX, A, SeatKey::Free), VirtualRoute::Source);
        assert_eq!(
            keys.press(OTHER, Keycode::new(9), SeatKey::Taken),
            VirtualRoute::Forward
        );

        assert_eq!(keys.gone(FCITX), [B], "the keys that went past the seat");
        assert_eq!(keys.gone(FCITX), []);
        assert_eq!(keys.release(FCITX, B), VirtualRoute::Drop);
        assert_eq!(keys.press(OTHER, A, SeatKey::Free), VirtualRoute::Source);
        assert_eq!(keys.release(OTHER, Keycode::new(9)), VirtualRoute::Forward);
    }
}

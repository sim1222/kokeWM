// SPDX-License-Identifier: GPL-3.0-or-later
//! The fixed emergency combinations (m2-plan 3.2, appendix A): Ctrl+Alt+F1–F12 switch the
//! VT, and Mod+Ctrl+Shift with Escape, P, I or R toggle the shortcuts inhibitor, hand the
//! policy over, bypass or restart the input method. They are found by keycode and the held
//! modifiers, before anything else, so that no layout, binding, lock, inhibitor or input
//! method takes them.

use smithay::input::keyboard::{Keycode, Keysym, keysyms};

use super::binding::{BindingFlags, BindingSpec, EmergencyAction, ModKey, Mods, Trigger};

/// What xkb adds to an evdev code to make its keycode.
const XKB_OFFSET: u32 = 8;

/// The evdev codes of the combinations' keys.
const EVDEV_ESC: u32 = 1;
const EVDEV_R: u32 = 19;
const EVDEV_I: u32 = 23;
const EVDEV_P: u32 = 25;
const EVDEV_F1: u32 = 59;
const EVDEV_F11: u32 = 87;
const EVDEV_F12: u32 = 88;

/// The modifiers a combination holds.
#[derive(Copy, Clone)]
enum Held {
    CtrlAlt,
    ModCtrlShift,
}

impl Held {
    fn mods(self, m: ModKey) -> Mods {
        match self {
            Held::CtrlAlt => Mods {
                ctrl: true,
                alt: true,
                ..Mods::default()
            },
            Held::ModCtrlShift => Mods {
                ctrl: true,
                shift: true,
                alt: m == ModKey::Alt,
                logo: m == ModKey::Super,
            },
        }
    }
}

/// One combination: its modifiers, its key by evdev code and by its keysym on the us and
/// jp layouts, and what it does.
#[derive(Copy, Clone)]
struct Combination {
    held: Held,
    key: u32,
    sym: u32,
    action: EmergencyAction,
}

fn combinations() -> impl Iterator<Item = Combination> {
    let vts = (1..=12).map(|vt| Combination {
        held: Held::CtrlAlt,
        key: match vt {
            11 => EVDEV_F11,
            12 => EVDEV_F12,
            _ => EVDEV_F1 + vt - 1,
        },
        sym: keysyms::KEY_F1 + vt - 1,
        action: EmergencyAction::SwitchVt(vt),
    });
    let others = [
        (
            EVDEV_ESC,
            keysyms::KEY_Escape,
            EmergencyAction::ToggleShortcutsInhibit,
        ),
        (
            EVDEV_P,
            keysyms::KEY_p,
            EmergencyAction::TogglePolicyFallback,
        ),
        (EVDEV_I, keysyms::KEY_i, EmergencyAction::BypassIme),
        (EVDEV_R, keysyms::KEY_r, EmergencyAction::RestartIme),
    ]
    .map(|(key, sym, action)| Combination {
        held: Held::ModCtrlShift,
        key,
        sym,
        action,
    });
    vts.chain(others)
}

/// The combination of `code` with exactly `mods` held, `Mod` being `m`.
pub(crate) fn find(code: Keycode, mods: Mods, m: ModKey) -> Option<EmergencyAction> {
    let key = code.raw().checked_sub(XKB_OFFSET)?;
    combinations()
        .find(|c| c.key == key && c.held.mods(m) == mods)
        .map(|c| c.action)
}

/// Reclaim runs before the policy queue, even if another source holds F12.
pub(crate) fn reclaim_code(code: Keycode) -> bool {
    code.raw() == EVDEV_F12 + XKB_OFFSET
}

pub(crate) fn reclaim_mods(m: ModKey) -> Mods {
    Mods {
        ctrl: false,
        ..Held::ModCtrlShift.mods(m)
    }
}

/// The combinations as bindings write them, by keysym and by keycode: the keys a binding
/// table refuses to bind.
pub(crate) fn reserved(m: ModKey) -> impl Iterator<Item = BindingSpec> {
    combinations().flat_map(move |c| {
        [
            Trigger::Key(Keysym::new(c.sym)),
            Trigger::Code(Keycode::new(c.key + XKB_OFFSET)),
        ]
        .map(|trigger| BindingSpec {
            trigger,
            mods: c.held.mods(m),
            flags: BindingFlags::default(),
        })
    })
}

#[cfg(test)]
mod tests {
    use smithay::input::keyboard::{Keycode, Keysym, keysyms};

    use super::{find, reserved};
    use crate::input::binding::{BindingSpec, EmergencyAction, ModKey, Mods, Trigger};

    /// evdev codes, which xkb shifts by 8.
    const KEY_ESC: u32 = 1;
    const KEY_P: u32 = 25;
    const KEY_F1: u32 = 59;
    const KEY_F10: u32 = 68;
    const KEY_F11: u32 = 87;
    const KEY_F12: u32 = 88;

    fn code(key: u32) -> Keycode {
        Keycode::new(key + 8)
    }

    const CTRL_ALT: Mods = Mods {
        ctrl: true,
        alt: true,
        shift: false,
        logo: false,
    };
    const SUPER: Mods = Mods {
        ctrl: false,
        alt: false,
        shift: false,
        logo: true,
    };
    const SUPER_SHIFT: Mods = Mods {
        shift: true,
        ..SUPER
    };
    const SUPER_CTRL_SHIFT: Mods = Mods {
        ctrl: true,
        ..SUPER_SHIFT
    };

    #[test]
    fn the_combinations_are_found_by_keycode_and_exact_modifiers() {
        let m = ModKey::Super;
        assert_eq!(
            find(code(KEY_F1), CTRL_ALT, m),
            Some(EmergencyAction::SwitchVt(1))
        );
        assert_eq!(
            find(code(KEY_F10), CTRL_ALT, m),
            Some(EmergencyAction::SwitchVt(10))
        );
        assert_eq!(
            find(code(KEY_F11), CTRL_ALT, m),
            Some(EmergencyAction::SwitchVt(11))
        );
        assert_eq!(
            find(code(KEY_F12), CTRL_ALT, m),
            Some(EmergencyAction::SwitchVt(12))
        );
        assert_eq!(
            find(code(KEY_ESC), SUPER_CTRL_SHIFT, m),
            Some(EmergencyAction::ToggleShortcutsInhibit)
        );
        assert_eq!(
            find(code(KEY_P), SUPER_CTRL_SHIFT, m),
            Some(EmergencyAction::TogglePolicyFallback)
        );
        assert_eq!(find(code(KEY_F1), SUPER, m), None);
        assert_eq!(find(code(KEY_ESC), SUPER_SHIFT, m), None);
        assert_eq!(find(code(KEY_ESC), CTRL_ALT, m), None);
        assert_eq!(find(Keycode::new(3), CTRL_ALT, m), None, "below the offset");
        let alt_ctrl_shift = Mods {
            ctrl: true,
            alt: true,
            shift: true,
            logo: false,
        };
        assert_eq!(
            find(code(KEY_ESC), alt_ctrl_shift, ModKey::Alt),
            Some(EmergencyAction::ToggleShortcutsInhibit)
        );
        assert_eq!(find(code(KEY_ESC), SUPER_CTRL_SHIFT, ModKey::Alt), None);
    }

    #[test]
    fn the_reserved_keys_are_each_combination_by_keysym_and_by_keycode() {
        let specs: Vec<BindingSpec> = reserved(ModKey::Super).collect();
        let has = |trigger: Trigger, mods: Mods| {
            specs
                .iter()
                .any(|spec| spec.trigger == trigger && spec.mods == mods)
        };

        assert_eq!(specs.len(), 2 * 16);
        assert!(has(Trigger::Key(Keysym::new(keysyms::KEY_F3)), CTRL_ALT));
        assert!(has(Trigger::Code(code(KEY_F12)), CTRL_ALT));
        assert!(has(
            Trigger::Key(Keysym::new(keysyms::KEY_p)),
            SUPER_CTRL_SHIFT
        ));
        assert!(has(Trigger::Code(code(KEY_P)), SUPER_CTRL_SHIFT));
        assert!(!has(Trigger::Key(Keysym::new(keysyms::KEY_p)), CTRL_ALT));
    }
}

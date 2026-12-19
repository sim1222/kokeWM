// SPDX-License-Identifier: GPL-3.0-or-later
//! Where a key goes (m2-plan 3.2): the stages of the keyboard filter, in order:
//! 1. the fixed emergency combinations, by keycode and the held modifiers;
//! 1. (b) an overview mode that owns the keyboard (M4's N5, ADR-017's M4 addendum), unless
//!    the screen is locked: every press goes to the mode (no client has the keyboard then;
//!    the release of a key a client had goes on as the client's, to nobody, so that the
//!    seat forgets it as the client's). The app tells the mode of every release meanwhile,
//!    wherever it goes and whoever took its press (the switcher's modifier let go);
//! 2. the bindings, unless the screen is locked or a client inhibits the shortcuts (a
//!    binding's flags may allow either; this is stage 3, the shortcuts inhibitor);
//! 4. the input method's keyboard grab, never while the screen is locked;
//! 5. the client with the keyboard focus.
//!
//! The router keeps a ledger of the presses that stages 1, 1b, 2 and 4 took, and only of
//! those: their releases are swallowed, or go to the input method that took the press,
//! whatever changed in between (a press the mode took has its release swallowed even
//! after the mode ended). Presses that reached the client are Smithay's (its
//! keyboard tracks them), not the router's. A binding flagged to repeat repeats on the
//! router's timer while its key is held.
//!
//! Remote keys skip stage 1 and go straight to stage 5 while locked.
//! The input method's virtual keys go directly to the client, through or past
//! the seat's state as the router's ledger says, and the router keeps where each press of
//! theirs went until its release (`virtual_keys`).

mod virtual_keys;

use koke_time::MonoTime;
use smithay::input::keyboard::Keycode;

use super::KeyInput;
use super::binding::{Action, BindingFlags, EmergencyAction, ModKey, Mods};
use super::emergency;
use super::repeat::{BindingRepeat, RepeatInfo};
use super::table::BindingTable;
use virtual_keys::{SeatKey, VirtualKeys};

pub(crate) use virtual_keys::VirtualRoute;

/// What the routing of a key depends on besides the key.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RouteContext {
    pub(crate) locked: bool,
    pub(crate) shortcuts_inhibited: bool,
    /// The input method grabs the keyboard and is enabled for the focus.
    pub(crate) im_grab: bool,
    /// An overview mode owns the keyboard (`app::overview`).
    pub(crate) overview: bool,
}

impl RouteContext {
    /// Whether a binding with `flags` applies here (none while an overview mode owns the
    /// keyboard: a binding held into the mode stops repeating).
    fn allows(&self, flags: &BindingFlags) -> bool {
        !self.overview
            && (!self.locked || flags.when_locked)
            && (!self.shortcuts_inhibited || flags.when_inhibited)
    }
}

/// Where a key goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum KeyRoute {
    /// To the keyboard focus (Smithay forwards it).
    Client,
    /// To the input method's keyboard grab.
    InputMethod,
    /// Nowhere: the release of a press the router took (a binding's, an emergency
    /// combination's, or the input method's once [`KeyRouter::im_released`] gave it up).
    Swallow,
    /// Nowhere; the loop carries out the action.
    Action(Action),
    /// To the overview mode that owns the keyboard.
    Overview,
}

/// Where the release of a press the router took goes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Release {
    Swallow,
    InputMethod,
}

/// Routes keys: see the module documentation.
#[derive(Debug)]
pub(crate) struct KeyRouter {
    table: BindingTable,
    /// The presses stages 1, 2 and 4 took, in order, until their releases.
    taken: Vec<(Keycode, Release)>,
    /// The presses of the virtual keyboards, until their releases.
    virtual_keys: VirtualKeys,
    repeat: BindingRepeat,
}

impl KeyRouter {
    pub(crate) fn virtual_keys_down(&self) -> bool {
        !self.virtual_keys.is_empty()
    }

    pub(crate) fn reclaim_mods(&self) -> Mods {
        emergency::reclaim_mods(self.table.mod_key())
    }

    /// A router without bindings, whose emergency combinations use `mod_key`, with the
    /// default repeat.
    pub(crate) fn new(mod_key: ModKey) -> Self {
        Self {
            table: BindingTable::new(mod_key),
            taken: Vec::new(),
            virtual_keys: VirtualKeys::default(),
            repeat: BindingRepeat::default(),
        }
    }

    /// The emergency combination of `code` with `mods` held, if any (see
    /// `emergency`). By keycode, so that the app can look before xkb and before input is
    /// held.
    pub(crate) fn emergency(&self, code: Keycode, mods: Mods) -> Option<EmergencyAction> {
        emergency::find(code, mods, self.table.mod_key())
    }

    /// Where `k` goes (see the module documentation).
    pub(crate) fn route(&mut self, k: &KeyInput<'_>, cx: &RouteContext) -> KeyRoute {
        self.route_physical(k, cx, self.emergency(k.code, k.mods))
    }

    /// A physical key whose emergency was checked separately from the seat's modifiers.
    pub(crate) fn route_physical(
        &mut self,
        k: &KeyInput<'_>,
        cx: &RouteContext,
        emergency: Option<EmergencyAction>,
    ) -> KeyRoute {
        self.route_press_or_release(k, cx, true, emergency)
    }

    /// Remote key presses have no emergency privileges and are lock input only while locked.
    pub(crate) fn route_remote(&mut self, k: &KeyInput<'_>, cx: &RouteContext) -> KeyRoute {
        self.route_press_or_release(k, cx, false, None)
    }

    fn route_press_or_release(
        &mut self,
        k: &KeyInput<'_>,
        cx: &RouteContext,
        physical: bool,
        emergency: Option<EmergencyAction>,
    ) -> KeyRoute {
        if !k.pressed {
            self.repeat.released(k.code);
            let Some(at) = self.taken.iter().position(|(code, _)| *code == k.code) else {
                return KeyRoute::Client;
            };
            return match self.taken.remove(at).1 {
                Release::Swallow => KeyRoute::Swallow,
                Release::InputMethod => KeyRoute::InputMethod,
            };
        }
        self.repeat.stop();
        // A press whose release never came gives its key up.
        self.taken.retain(|(code, _)| *code != k.code);
        if cx.locked && !physical {
            return KeyRoute::Client;
        }
        let (release, route) = if let Some(action) = emergency {
            (
                Release::Swallow,
                KeyRoute::Action(Action::Emergency(action)),
            )
        } else if cx.overview && !cx.locked {
            (Release::Swallow, KeyRoute::Overview)
        } else if let Some(binding) = self.table.find(k, |flags| cx.allows(flags)) {
            let action = binding.action.clone();
            if binding.spec.flags.repeat {
                self.repeat.start(k.code, binding.clone(), k.time);
            }
            (Release::Swallow, KeyRoute::Action(action))
        } else if cx.im_grab && !cx.locked {
            (Release::InputMethod, KeyRoute::InputMethod)
        } else {
            return KeyRoute::Client;
        };
        self.taken.push((k.code, release));
        route
    }

    /// The presses the input method took whose releases have not come, in order: the app
    /// sends their releases to the input method's grab, and only there, when it stops
    /// taking keys (the grab ends, the input method is bypassed or gone, the screen
    /// locks). Their own releases are swallowed then.
    pub(crate) fn im_released(&mut self) -> Vec<Keycode> {
        self.taken
            .iter_mut()
            .filter(|(_, release)| *release == Release::InputMethod)
            .map(|(code, release)| {
                *release = Release::Swallow;
                *code
            })
            .collect()
    }

    /// Where virtual keyboard `keyboard`'s press of `code` goes, `seat_holds` saying whether
    /// the seat's keyboard holds `code` down now: past the seat's state if the router took
    /// the seat's press of it (m2-plan 14.4), into it if the seat does not hold it, else
    /// nowhere (see `virtual_keys`).
    pub(crate) fn virtual_press(
        &mut self,
        keyboard: u64,
        code: Keycode,
        seat_holds: bool,
    ) -> VirtualRoute {
        let seat = if self.taken.iter().any(|(taken, _)| *taken == code) {
            SeatKey::Taken
        } else if seat_holds {
            SeatKey::Client
        } else {
            SeatKey::Free
        };
        self.virtual_keys.press(keyboard, code, seat)
    }

    /// Where virtual keyboard `keyboard`'s release of `code` goes: where its press went, or
    /// nowhere without one.
    pub(crate) fn virtual_release(&mut self, keyboard: u64, code: Keycode) -> VirtualRoute {
        self.virtual_keys.release(keyboard, code)
    }

    /// Virtual keyboard `keyboard` went: its presses are given up. Returns the keys of those
    /// that went past the seat's state, whose releases the app sends the client the same
    /// way (the seat releases the virtual keyboard's own keys itself).
    pub(crate) fn virtual_keyboard_gone(&mut self, keyboard: u64) -> Vec<Keycode> {
        self.virtual_keys.gone(keyboard)
    }

    /// Replaces the bindings and the Mod key. Presses already taken keep their owner; a
    /// repeating binding stops.
    pub(crate) fn set_bindings(&mut self, table: BindingTable) {
        self.table = table;
        self.repeat.stop();
    }

    /// Takes `info` for the repeat of bindings pressed from now on.
    pub(crate) fn set_repeat(&mut self, info: RepeatInfo) {
        self.repeat.set_info(info);
    }

    /// The action of the held repeating binding if a repeat is due by `now`, once. A
    /// binding that no longer applies in `cx` (the screen locked, a client inhibits the
    /// shortcuts) stops repeating instead.
    pub(crate) fn repeat_due(&mut self, now: MonoTime, cx: &RouteContext) -> Option<Action> {
        let binding = self.repeat.due(now)?;
        if !cx.allows(&binding.spec.flags) {
            self.repeat.stop();
            return None;
        }
        Some(binding.action)
    }

    /// When [`KeyRouter::repeat_due`] has an action next: the app's timer.
    pub(crate) fn next_repeat(&self) -> Option<MonoTime> {
        self.repeat.deadline()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use koke_time::{Clock, ManualClock, MonoTime};
    use smithay::input::keyboard::{Keycode, Keysym, keysyms, xkb};

    use super::{KeyInput, KeyRoute, KeyRouter, RouteContext, VirtualRoute};
    use crate::input::binding::{
        Action, BindingError, BindingFlags, EmergencyAction, ModKey, Mods, PolicyBindingId, Tier,
    };
    use crate::input::repeat::RepeatInfo;
    use crate::input::table::{BindingRefused, BindingTable, DeclareError};

    /// evdev codes, which xkb shifts by 8.
    const KEY_ESC: u32 = 1;
    const KEY_2: u32 = 3;
    const KEY_Q: u32 = 16;
    const KEY_I: u32 = 23;
    const KEY_P: u32 = 25;
    const KEY_A: u32 = 30;
    const KEY_L: u32 = 38;
    const KEY_GRAVE: u32 = 41;
    const KEY_LEFTSHIFT: u32 = 42;
    const KEY_F1: u32 = 59;
    const KEY_VOLUMEUP: u32 = 115;
    const KEY_LEFTMETA: u32 = 125;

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
    const NONE: Mods = Mods {
        ctrl: false,
        alt: false,
        shift: false,
        logo: false,
    };
    const LOCKED: RouteContext = RouteContext {
        locked: true,
        shortcuts_inhibited: false,
        im_grab: false,
        overview: false,
    };
    const INHIBITED: RouteContext = RouteContext {
        locked: false,
        shortcuts_inhibited: true,
        im_grab: false,
        overview: false,
    };
    const GRAB: RouteContext = RouteContext {
        locked: false,
        shortcuts_inhibited: false,
        im_grab: true,
        overview: false,
    };
    const FREE: RouteContext = RouteContext {
        locked: false,
        shortcuts_inhibited: false,
        im_grab: false,
        overview: false,
    };
    /// An overview mode owns the keyboard (while the input method would grab it).
    const MODE: RouteContext = RouteContext {
        overview: true,
        im_grab: true,
        ..FREE
    };

    fn sym(raw: u32) -> Keysym {
        Keysym::new(raw)
    }

    fn at(ms: u64) -> MonoTime {
        MonoTime::from_since_origin(Duration::from_millis(ms))
    }

    fn key<'a>(key_code: u32, pressed: bool, mods: Mods, syms: &'a [Keysym]) -> KeyInput<'a> {
        timed(key_code, pressed, mods, syms, MonoTime::ORIGIN)
    }

    fn timed<'a>(
        key_code: u32,
        pressed: bool,
        mods: Mods,
        syms: &'a [Keysym],
        time: MonoTime,
    ) -> KeyInput<'a> {
        KeyInput {
            code: code(key_code),
            pressed,
            mods,
            syms,
            raw_syms: syms,
            time,
        }
    }

    fn flagged(flags: BindingFlags) -> impl Fn(&str, Action) -> (&str, BindingFlags, Action) {
        move |spec, action| (spec, flags, action)
    }

    fn router_with(bindings: &[(&str, BindingFlags, Action)]) -> KeyRouter {
        let mut table = BindingTable::new(ModKey::Super);
        for (spec, flags, action) in bindings {
            table
                .declare(Tier::Config, spec, *flags, action.clone())
                .expect("free keys");
        }
        let mut router = KeyRouter::new(ModKey::Super);
        router.set_bindings(table);
        router
    }

    fn plain(spec: &str, action: Action) -> (&str, BindingFlags, Action) {
        (spec, BindingFlags::default(), action)
    }

    /// The keysyms Smithay's keyboard gives the filter for `code` on the jp layout with
    /// `held` keys down: with the modifiers applied, and of the first shift level.
    fn jp_syms(code: Keycode, held: &[Keycode]) -> (Vec<Keysym>, Vec<Keysym>) {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        // Empty rules are xkbcommon's default rules, as Smithay's keyboard uses them.
        let keymap = xkb::Keymap::new_from_names(
            &context,
            "",
            "pc105",
            "jp",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("the jp layout (xkeyboard-config)");
        let mut state = xkb::State::new(&keymap);
        for down in held {
            state.update_key(*down, xkb::KeyDirection::Down);
        }
        let layout = state.key_get_layout(code);
        (
            state.key_get_syms(code).to_vec(),
            keymap.key_get_syms_by_level(code, layout, 0).to_vec(),
        )
    }

    // The A1 table (m2-plan 5, stage 1).

    #[test]
    fn a_swallowed_press_has_its_release_swallowed() {
        let mut router = router_with(&[plain("Mod+Q", Action::Lock)]);
        let q = [sym(keysyms::KEY_q)];
        let a = [sym(keysyms::KEY_a)];
        let f1 = [sym(keysyms::KEY_F1)];

        // Stage 2, a binding: Super is released first, the screen locks and the bindings
        // change before the release.
        assert_eq!(
            router.route(&key(KEY_Q, true, SUPER, &q), &FREE),
            KeyRoute::Action(Action::Lock)
        );
        router.set_bindings(BindingTable::new(ModKey::Super));
        assert_eq!(
            router.route(&key(KEY_Q, false, NONE, &q), &LOCKED),
            KeyRoute::Swallow
        );
        assert_eq!(
            router.route(&key(KEY_Q, false, SUPER, &q), &FREE),
            KeyRoute::Client,
            "a release is swallowed once"
        );

        // Stage 1, an emergency combination.
        assert_eq!(
            router.route(&key(KEY_F1, true, CTRL_ALT, &f1), &FREE),
            KeyRoute::Action(Action::Emergency(EmergencyAction::SwitchVt(1)))
        );
        assert_eq!(
            router.route(&key(KEY_F1, false, NONE, &f1), &INHIBITED),
            KeyRoute::Swallow
        );

        // Stage 4, the input method: the grab ends before the release.
        assert_eq!(
            router.route(&key(KEY_A, true, NONE, &a), &GRAB),
            KeyRoute::InputMethod
        );
        assert_eq!(
            router.route(&key(KEY_A, false, NONE, &a), &FREE),
            KeyRoute::InputMethod
        );

        // Stage 5 is not recorded: the client's release is Smithay's business.
        assert_eq!(
            router.route(&key(KEY_A, true, NONE, &a), &FREE),
            KeyRoute::Client
        );
        assert_eq!(
            router.route(&key(KEY_A, false, NONE, &a), &GRAB),
            KeyRoute::Client
        );
    }

    #[test]
    fn the_emergency_combinations_always_work() {
        let mut table = BindingTable::new(ModKey::Super);
        for spec in ["Ctrl+Alt+F1", "Mod+Ctrl+Shift+Escape"] {
            let all = BindingFlags {
                repeat: true,
                when_locked: true,
                when_inhibited: true,
                ime_key: true,
            };
            assert_eq!(
                table.declare(Tier::Config, spec, all, Action::Exit),
                Err(BindingRefused::Held(Tier::Emergency).into()),
                "{spec}"
            );
        }
        let mut router = KeyRouter::new(ModKey::Super);
        router.set_bindings(table);
        let everything = RouteContext {
            locked: true,
            shortcuts_inhibited: true,
            im_grab: true,
            overview: true,
        };
        let esc = [sym(keysyms::KEY_Escape)];
        let p = [sym(keysyms::KEY_p)];
        let i = [sym(keysyms::KEY_i)];
        let f1 = [sym(keysyms::KEY_F1)];

        for cx in [FREE, LOCKED, INHIBITED, GRAB, everything] {
            for (key_code, mods, syms, action) in [
                (KEY_F1, CTRL_ALT, &f1, EmergencyAction::SwitchVt(1)),
                (
                    KEY_ESC,
                    SUPER_CTRL_SHIFT,
                    &esc,
                    EmergencyAction::ToggleShortcutsInhibit,
                ),
                (
                    KEY_P,
                    SUPER_CTRL_SHIFT,
                    &p,
                    EmergencyAction::TogglePolicyFallback,
                ),
                (KEY_I, SUPER_CTRL_SHIFT, &i, EmergencyAction::BypassIme),
            ] {
                assert_eq!(
                    router.emergency(code(key_code), mods),
                    Some(action),
                    "before xkb and the hold queue"
                );
                assert_eq!(
                    router.route(&key(key_code, true, mods, syms), &cx),
                    KeyRoute::Action(Action::Emergency(action)),
                    "{cx:?}"
                );
                assert_eq!(
                    router.route(&key(key_code, false, mods, syms), &cx),
                    KeyRoute::Swallow
                );
            }
        }
    }

    #[test]
    fn the_emergency_combinations_keys_are_found_whatever_the_layout_gives_them() {
        let mut router = KeyRouter::new(ModKey::Super);
        // A layout whose P key gives `l` (Dvorak's), with Ctrl+Alt+F1 translated by xkb.
        let l = [sym(keysyms::KEY_l)];
        let vt = [sym(keysyms::KEY_XF86Switch_VT_1)];
        assert_eq!(
            router.route(&key(KEY_P, true, SUPER_CTRL_SHIFT, &l), &FREE),
            KeyRoute::Action(Action::Emergency(EmergencyAction::TogglePolicyFallback))
        );
        assert_eq!(
            router.route(&key(KEY_F1, true, CTRL_ALT, &vt), &FREE),
            KeyRoute::Action(Action::Emergency(EmergencyAction::SwitchVt(1)))
        );
    }

    /// Super+Shift+2 on the jp layout gives `quotedbl`; a binding of `Mod+Shift+2` still
    /// takes it, by the first shift level.
    #[test]
    fn jp_super_shift_2_matches_the_first_shift_level() {
        let (syms, raw_syms) = jp_syms(code(KEY_2), &[code(KEY_LEFTMETA), code(KEY_LEFTSHIFT)]);
        assert_eq!(syms, [sym(keysyms::KEY_quotedbl)], "the jp layout");
        assert_eq!(raw_syms, [sym(keysyms::KEY_2)], "the jp layout");
        let mut router = router_with(&[plain("Mod+Shift+2", Action::ReloadConfig)]);
        let k = KeyInput {
            code: code(KEY_2),
            pressed: true,
            mods: SUPER_SHIFT,
            syms: &syms,
            raw_syms: &raw_syms,
            time: MonoTime::ORIGIN,
        };

        assert_eq!(
            router.route(&k, &FREE),
            KeyRoute::Action(Action::ReloadConfig)
        );
    }

    /// The jp layout's key left of 1 is Zenkaku_Hankaku, which switches the input method.
    #[test]
    fn the_input_method_keys_are_not_bound() {
        let (zenkaku, raw) = jp_syms(code(KEY_GRAVE), &[]);
        assert_eq!(
            zenkaku,
            [sym(keysyms::KEY_Zenkaku_Hankaku)],
            "the jp layout"
        );
        let mut table = BindingTable::new(ModKey::Super);
        assert_eq!(
            table.declare(
                Tier::Config,
                "Zenkaku_Hankaku",
                BindingFlags::default(),
                Action::Lock
            ),
            Err(DeclareError::Refused(BindingRefused::ImeKey))
        );
        table
            .declare(
                Tier::Config,
                &format!("code:{}", code(KEY_GRAVE).raw()),
                BindingFlags::default(),
                Action::Lock,
            )
            .expect("a keycode is not known to be the input method's");
        let mut router = KeyRouter::new(ModKey::Super);
        router.set_bindings(table);
        let k = KeyInput {
            code: code(KEY_GRAVE),
            pressed: true,
            mods: NONE,
            syms: &zenkaku,
            raw_syms: &raw,
            time: MonoTime::ORIGIN,
        };

        assert_eq!(router.route(&k, &GRAB), KeyRoute::InputMethod);
        assert_eq!(router.route(&k, &FREE), KeyRoute::Client);
    }

    #[test]
    fn a_conflicting_policy_declaration_is_refused_with_its_reason() {
        let mut table = BindingTable::new(ModKey::Super);
        table
            .declare(
                Tier::Config,
                "Mod+Return",
                BindingFlags::default(),
                Action::Spawn(vec!["alacritty".into()]),
            )
            .expect("free keys");
        let declarations = [
            "Mod+Q",
            "Mod+Return",
            "Ctrl+Alt+F3",
            "Mod+Ctrl+Shift+P",
            "mod+q",
            "Zenkaku_Hankaku",
            "Mod+Shift",
            "Alt+F4",
        ];
        let outcomes: Vec<Result<(), DeclareError>> = declarations
            .iter()
            .zip(0..)
            .map(|(spec, id)| {
                table
                    .declare(
                        Tier::Policy,
                        spec,
                        BindingFlags::default(),
                        Action::Policy(PolicyBindingId(id)),
                    )
                    .map(|pushed_out| assert_eq!(pushed_out, None))
            })
            .collect();

        assert_eq!(
            outcomes,
            [
                Ok(()),
                Err(BindingRefused::Held(Tier::Config).into()),
                Err(BindingRefused::Held(Tier::Emergency).into()),
                Err(BindingRefused::Held(Tier::Emergency).into()),
                Err(BindingRefused::Held(Tier::Policy).into()),
                Err(BindingRefused::ImeKey.into()),
                Err(BindingError::ModifiersOnly.into()),
                Ok(()),
            ]
        );
        let reasons: Vec<String> = outcomes
            .iter()
            .filter_map(|outcome| outcome.as_ref().err().map(ToString::to_string))
            .collect();
        assert_eq!(
            reasons,
            [
                "the keys are bound already (in the Config tier)",
                "the keys are bound already (in the Emergency tier)",
                "the keys are bound already (in the Emergency tier)",
                "the keys are bound already (in the Policy tier)",
                "the key is the input method's; a binding takes it only if flagged so",
                "a binding needs a key besides its modifiers",
            ]
        );

        let mut router = KeyRouter::new(ModKey::Super);
        router.set_bindings(table);
        let q = [sym(keysyms::KEY_q)];
        let ret = [sym(keysyms::KEY_Return)];
        assert_eq!(
            router.route(&key(KEY_Q, true, SUPER, &q), &FREE),
            KeyRoute::Action(Action::Policy(PolicyBindingId(0))),
            "the first declaration is bound"
        );
        assert_eq!(
            router.route(&key(28, true, SUPER, &ret), &FREE),
            KeyRoute::Action(Action::Spawn(vec!["alacritty".into()])),
            "the configuration keeps its keys"
        );
    }

    #[test]
    fn the_repeat_stops_when_another_key_is_pressed() {
        let repeating = flagged(BindingFlags {
            repeat: true,
            ..BindingFlags::default()
        });
        let mut router = router_with(&[repeating(
            "XF86AudioRaiseVolume",
            Action::Spawn(vec!["volume-up".into()]),
        )]);
        router.set_repeat(RepeatInfo {
            delay: Duration::from_millis(400),
            rate_hz: 40,
        });
        let clock = ManualClock::new(at(0));
        let up = [sym(keysyms::KEY_XF86AudioRaiseVolume)];
        let a = [sym(keysyms::KEY_a)];
        let volume_up = Action::Spawn(vec!["volume-up".into()]);

        assert_eq!(
            router.route(&timed(KEY_VOLUMEUP, true, NONE, &up, clock.now()), &FREE),
            KeyRoute::Action(volume_up.clone())
        );
        clock.advance(Duration::from_millis(400));
        assert_eq!(
            router.repeat_due(clock.now(), &FREE),
            Some(volume_up.clone())
        );

        clock.advance(Duration::from_millis(10));
        assert_eq!(
            router.route(&timed(KEY_A, true, NONE, &a, clock.now()), &FREE),
            KeyRoute::Client
        );
        assert_eq!(router.next_repeat(), None);
        clock.advance(Duration::from_secs(1));
        assert_eq!(router.repeat_due(clock.now(), &FREE), None);
        assert_eq!(
            router.route(&timed(KEY_VOLUMEUP, false, NONE, &up, clock.now()), &FREE),
            KeyRoute::Swallow,
            "the binding's release is still swallowed"
        );
    }

    // The rest of the router.

    #[test]
    fn a_repeating_binding_repeats_on_the_routers_timer_until_its_release() {
        let repeating = flagged(BindingFlags {
            repeat: true,
            ..BindingFlags::default()
        });
        let mut router = router_with(&[repeating("Mod+L", Action::Lock)]);
        router.set_repeat(RepeatInfo {
            delay: Duration::from_millis(400),
            rate_hz: 40,
        });
        let clock = ManualClock::new(at(5_000));
        let l = [sym(keysyms::KEY_l)];
        let meta = [sym(keysyms::KEY_Super_L)];

        assert_eq!(router.next_repeat(), None);
        assert_eq!(
            router.route(&timed(KEY_L, true, SUPER, &l, clock.now()), &FREE),
            KeyRoute::Action(Action::Lock)
        );
        assert_eq!(router.next_repeat(), Some(at(5_400)));
        clock.advance(Duration::from_millis(399));
        assert_eq!(router.repeat_due(clock.now(), &FREE), None);
        clock.advance(Duration::from_millis(1));
        assert_eq!(router.repeat_due(clock.now(), &FREE), Some(Action::Lock));
        assert_eq!(router.next_repeat(), Some(at(5_425)));
        // Releasing another key (Super) does not stop it.
        assert_eq!(
            router.route(
                &timed(KEY_LEFTMETA, false, SUPER, &meta, clock.now()),
                &FREE
            ),
            KeyRoute::Client
        );
        clock.advance(Duration::from_millis(25));
        assert_eq!(router.repeat_due(clock.now(), &FREE), Some(Action::Lock));

        assert_eq!(
            router.route(&timed(KEY_L, false, NONE, &l, clock.now()), &FREE),
            KeyRoute::Swallow
        );
        assert_eq!(router.next_repeat(), None);
        assert_eq!(router.repeat_due(at(60_000), &FREE), None);
    }

    /// The screen locks, a client inhibits the shortcuts or an overview mode takes the
    /// keyboard while the key is held.
    #[test]
    fn a_repeat_stops_where_its_binding_would_not_apply() {
        let repeating = flagged(BindingFlags {
            repeat: true,
            ..BindingFlags::default()
        });
        let repeating_when_locked = flagged(BindingFlags {
            repeat: true,
            when_locked: true,
            ..BindingFlags::default()
        });
        let volume_up = Action::Spawn(vec!["volume-up".into()]);
        let mut router = router_with(&[
            repeating("Mod+L", Action::Lock),
            repeating_when_locked("XF86AudioRaiseVolume", volume_up.clone()),
        ]);
        router.set_repeat(RepeatInfo {
            delay: Duration::from_millis(400),
            rate_hz: 40,
        });
        let l = [sym(keysyms::KEY_l)];
        let up = [sym(keysyms::KEY_XF86AudioRaiseVolume)];

        let mode = RouteContext {
            im_grab: false,
            ..MODE
        };
        for cx in [LOCKED, INHIBITED, mode] {
            assert_eq!(
                router.route(&timed(KEY_L, true, SUPER, &l, at(0)), &FREE),
                KeyRoute::Action(Action::Lock)
            );
            assert_eq!(router.repeat_due(at(400), &cx), None, "{cx:?}");
            assert_eq!(router.next_repeat(), None, "{cx:?}: it stopped");
            assert_eq!(router.repeat_due(at(425), &FREE), None, "{cx:?}");
            assert_eq!(
                router.route(&timed(KEY_L, false, SUPER, &l, at(450)), &FREE),
                KeyRoute::Swallow
            );
        }

        assert_eq!(
            router.route(&timed(KEY_VOLUMEUP, true, NONE, &up, at(1000)), &FREE),
            KeyRoute::Action(volume_up.clone())
        );
        assert_eq!(
            router.repeat_due(at(1400), &LOCKED),
            Some(volume_up),
            "a binding that applies while the screen is locked"
        );
    }

    #[test]
    fn only_a_binding_flagged_to_repeat_repeats() {
        let mut router = router_with(&[plain("Mod+L", Action::Lock)]);
        let l = [sym(keysyms::KEY_l)];
        let f1 = [sym(keysyms::KEY_F1)];
        assert_eq!(
            router.route(&key(KEY_L, true, SUPER, &l), &FREE),
            KeyRoute::Action(Action::Lock)
        );
        assert_eq!(router.next_repeat(), None);
        assert_eq!(
            router.route(&key(KEY_F1, true, CTRL_ALT, &f1), &FREE),
            KeyRoute::Action(Action::Emergency(EmergencyAction::SwitchVt(1)))
        );
        assert_eq!(router.next_repeat(), None, "an emergency combination");
    }

    #[test]
    fn new_bindings_stop_the_repeat() {
        let repeating = flagged(BindingFlags {
            repeat: true,
            ..BindingFlags::default()
        });
        let mut router = router_with(&[repeating("Mod+L", Action::Lock)]);
        let l = [sym(keysyms::KEY_l)];
        router.route(&key(KEY_L, true, SUPER, &l), &FREE);
        assert!(router.next_repeat().is_some());

        router.set_bindings(BindingTable::new(ModKey::Super));

        assert_eq!(router.next_repeat(), None);
        assert_eq!(
            router.route(&key(KEY_L, false, SUPER, &l), &FREE),
            KeyRoute::Swallow
        );
    }

    #[test]
    fn im_released_gives_the_input_methods_presses_once_and_swallows_their_releases() {
        let mut router = router_with(&[plain("Mod+Q", Action::Lock)]);
        let q = [sym(keysyms::KEY_q)];
        let a = [sym(keysyms::KEY_a)];
        let meta = [sym(keysyms::KEY_Super_L)];
        assert_eq!(
            router.route(&key(KEY_A, true, NONE, &a), &GRAB),
            KeyRoute::InputMethod
        );
        assert_eq!(
            router.route(&key(KEY_LEFTMETA, true, NONE, &meta), &GRAB),
            KeyRoute::InputMethod
        );
        assert_eq!(
            router.route(&key(KEY_Q, true, SUPER, &q), &GRAB),
            KeyRoute::Action(Action::Lock)
        );

        assert_eq!(
            router.im_released(),
            [code(KEY_A), code(KEY_LEFTMETA)],
            "in order, without the binding's press"
        );
        assert_eq!(router.im_released(), [], "once");

        for (key_code, syms) in [(KEY_LEFTMETA, &meta), (KEY_A, &a), (KEY_Q, &q)] {
            assert_eq!(
                router.route(&key(key_code, false, NONE, syms), &GRAB),
                KeyRoute::Swallow
            );
        }
    }

    #[test]
    fn a_key_without_a_binding_goes_to_the_client() {
        let mut router = router_with(&[]);
        let q = [sym(keysyms::KEY_q)];
        assert_eq!(
            router.route(&key(KEY_Q, true, SUPER, &q), &FREE),
            KeyRoute::Client
        );
        assert_eq!(
            router.route(&key(KEY_Q, false, SUPER, &q), &FREE),
            KeyRoute::Client
        );
    }

    /// A press whose release never came (the keyboard was reset meanwhile) does not keep
    /// its key: the next press that goes to the client gets its release.
    #[test]
    fn a_press_to_the_client_takes_its_key_back_from_an_old_owner() {
        let mut router = router_with(&[plain("Mod+Q", Action::Lock)]);
        let q = [sym(keysyms::KEY_q)];
        assert_eq!(
            router.route(&key(KEY_Q, true, SUPER, &q), &FREE),
            KeyRoute::Action(Action::Lock)
        );

        assert_eq!(
            router.route(&key(KEY_Q, true, NONE, &q), &FREE),
            KeyRoute::Client
        );
        assert_eq!(
            router.route(&key(KEY_Q, false, NONE, &q), &FREE),
            KeyRoute::Client
        );
    }

    #[test]
    fn locks_and_inhibitors_leave_the_bindings_to_their_flags() {
        let when_locked = flagged(BindingFlags {
            when_locked: true,
            ..BindingFlags::default()
        });
        let when_inhibited = flagged(BindingFlags {
            when_inhibited: true,
            ..BindingFlags::default()
        });
        let mut router = router_with(&[
            when_locked("Mod+L", Action::Lock),
            when_inhibited("Mod+A", Action::ReloadConfig),
            plain("Mod+Q", Action::Exit),
        ]);
        let l = [sym(keysyms::KEY_l)];
        let a = [sym(keysyms::KEY_a)];
        let q = [sym(keysyms::KEY_q)];
        assert_eq!(
            router.route_remote(&key(KEY_L, true, SUPER, &l), &LOCKED),
            KeyRoute::Client
        );

        assert_eq!(
            router.route(&key(KEY_Q, true, SUPER, &q), &LOCKED),
            KeyRoute::Client
        );
        assert_eq!(
            router.route(&key(KEY_Q, true, SUPER, &q), &INHIBITED),
            KeyRoute::Client
        );
        assert_eq!(
            router.route(&key(KEY_L, true, SUPER, &l), &LOCKED),
            KeyRoute::Action(Action::Lock)
        );
        assert_eq!(
            router.route(&key(KEY_L, true, SUPER, &l), &INHIBITED),
            KeyRoute::Client
        );
        assert_eq!(
            router.route(&key(KEY_A, true, SUPER, &a), &INHIBITED),
            KeyRoute::Action(Action::ReloadConfig)
        );
        assert_eq!(
            router.route(&key(KEY_A, true, SUPER, &a), &LOCKED),
            KeyRoute::Client
        );
    }

    #[test]
    fn the_input_method_takes_the_rest_but_never_while_the_screen_is_locked() {
        let mut router = router_with(&[plain("Mod+Q", Action::Lock)]);
        let q = [sym(keysyms::KEY_q)];
        let a = [sym(keysyms::KEY_a)];

        assert_eq!(
            router.route(&key(KEY_Q, true, SUPER, &q), &GRAB),
            KeyRoute::Action(Action::Lock),
            "bindings come before the input method"
        );
        let locked_grab = RouteContext {
            locked: true,
            ..GRAB
        };
        assert_eq!(
            router.route(&key(KEY_A, true, NONE, &a), &locked_grab),
            KeyRoute::Client,
        );
    }

    /// m2-plan 14.4: a virtual keyboard's press of a key whose press the router took (the
    /// input method's grab got it) goes past the seat's state; of a key the client got from
    /// the seat, nowhere; of a free key, into the seat's state.
    #[test]
    fn a_virtual_press_is_placed_by_how_the_seat_holds_its_key() {
        const FCITX: u64 = 1;
        let mut router = router_with(&[plain("Mod+Q", Action::Lock)]);
        let a = [sym(keysyms::KEY_a)];
        let q = [sym(keysyms::KEY_q)];
        assert_eq!(
            router.route(&key(KEY_A, true, NONE, &a), &GRAB),
            KeyRoute::InputMethod
        );
        assert_eq!(
            router.virtual_press(FCITX, code(KEY_A), true),
            VirtualRoute::Forward
        );
        assert_eq!(
            router.route(&key(KEY_A, false, NONE, &a), &GRAB),
            KeyRoute::InputMethod,
            "the seat's release goes where its press went"
        );
        assert_eq!(
            router.virtual_release(FCITX, code(KEY_A)),
            VirtualRoute::Forward
        );

        assert_eq!(
            router.route(&key(KEY_Q, true, SUPER, &q), &GRAB),
            KeyRoute::Action(Action::Lock)
        );
        assert_eq!(
            router.virtual_press(FCITX, code(KEY_Q), true),
            VirtualRoute::Forward,
            "no client got the binding's press either"
        );

        assert_eq!(
            router.route(&key(KEY_L, true, NONE, &a), &FREE),
            KeyRoute::Client
        );
        assert_eq!(
            router.virtual_press(FCITX, code(KEY_L), true),
            VirtualRoute::Drop
        );
        assert_eq!(
            router.virtual_release(FCITX, code(KEY_L)),
            VirtualRoute::Drop
        );

        assert_eq!(
            router.virtual_press(FCITX, code(KEY_P), false),
            VirtualRoute::Source
        );
        assert_eq!(
            router.virtual_keyboard_gone(FCITX),
            [code(KEY_Q)],
            "its presses past the seat"
        );
        assert_eq!(
            router.virtual_release(FCITX, code(KEY_P)),
            VirtualRoute::Drop
        );
    }

    /// While an overview mode owns the keyboard (ADR-017's M4 addendum): every press but
    /// an emergency combination's goes to the mode, past the bindings and the input
    /// method, and its release is swallowed, even after the mode ended; the release of a
    /// key the clients had goes on as theirs.
    #[test]
    fn an_overview_mode_owns_the_keyboard() {
        let escape = [sym(keysyms::KEY_Escape)];
        let q = [sym(keysyms::KEY_q)];
        let alt = [sym(keysyms::KEY_Alt_L)];
        let mut router = router_with(&[(
            "Mod+Q",
            BindingFlags::default(),
            Action::Policy(PolicyBindingId(1)),
        )]);
        assert_eq!(
            router.route(&key(KEY_GRAVE, true, NONE, &alt), &FREE),
            KeyRoute::Client,
            "a modifier pressed before the mode"
        );
        assert_eq!(
            router.route(&key(KEY_ESC, true, NONE, &escape), &MODE),
            KeyRoute::Overview
        );
        assert_eq!(
            router.route(&key(KEY_Q, true, SUPER, &q), &MODE),
            KeyRoute::Overview,
            "a binding's keys are the mode's"
        );
        assert_eq!(
            router.route(&key(KEY_F1, true, CTRL_ALT, &[sym(keysyms::KEY_F1)]), &MODE),
            KeyRoute::Action(Action::Emergency(EmergencyAction::SwitchVt(1))),
            "the emergency combinations go first"
        );
        assert_eq!(
            router.route(&key(KEY_GRAVE, false, NONE, &alt), &MODE),
            KeyRoute::Client,
            "the release of a key the clients had"
        );
        assert_eq!(
            router.route(&key(KEY_ESC, false, NONE, &escape), &MODE),
            KeyRoute::Swallow
        );
        assert_eq!(
            router.route(&key(KEY_Q, false, SUPER, &q), &FREE),
            KeyRoute::Swallow,
            "the mode's press stays swallowed after it ended"
        );
        assert_eq!(router.im_released(), []);
        assert_eq!(
            router.route(&key(KEY_A, false, NONE, &[sym(keysyms::KEY_a)]), &FREE),
            KeyRoute::Client
        );
    }

    /// The lock ends the mode; until the app sees it, the lock's rules go first.
    #[test]
    fn the_lock_goes_before_an_overview_mode() {
        let mut router = router_with(&[]);
        let a = [sym(keysyms::KEY_a)];
        let locked_mode = RouteContext {
            overview: true,
            ..LOCKED
        };
        assert_eq!(
            router.route(&key(KEY_A, true, NONE, &a), &locked_mode),
            KeyRoute::Client
        );
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
use smithay::input::keyboard::XkbConfig;
use smithay::reexports::wayland_server::protocol::wl_seat::Capability;

use super::*;
use crate::testkit::client::{SeatEvent, TestClient};
use crate::testkit::fixture::Fixture;
use crate::testkit::input_codes::{KEY_A, KEY_CAPSLOCK, KEY_LEFTSHIFT};

fn mapped(version: u32) -> (Fixture, TestClient, TestClient, WindowId, WlSurface) {
    let mut fixture = Fixture::new().unwrap();
    let mut target = fixture.connect_with_seat_version(version).unwrap();
    fixture.map_toplevel(&mut target).unwrap();
    let id = fixture.state().windows.world().stack[0];
    let surface = fixture.state().agent_root(id).unwrap();
    let mut user = fixture.connect().unwrap();
    fixture.map_toplevel(&mut user).unwrap();
    fixture.roundtrip(&mut target).unwrap();
    assert!(target.keyboard_focus().is_none());
    target.take_seat_events();
    user.take_seat_events();
    (fixture, target, user, id, surface)
}

#[test]
fn bad_transitions_do_not_enter_and_clear_leaves_without_releasing() {
    let (mut fixture, mut target, mut user, id, surface) = mapped(5);
    let mut keyboard = Keyboard::default();
    let state = fixture.state_mut();
    let focus = state.seat.keyboard.current_focus();
    let enter = state.seat.keyboard.last_enter();
    let mods = state.seat.keyboard.modifier_state();
    for (code, down) in [
        (0, true),
        (KEY_MAX + 1, true),
        (u32::MAX, true),
        (KEY_A, false),
    ] {
        assert!(keyboard.key(state, id, &surface, code, down).is_err());
    }
    for text in [String::new(), "a\0b".into(), "文".repeat(248)] {
        assert!(keyboard.text(state, id, &surface, text).is_err());
    }
    assert!(keyboard.held().is_none());
    fixture.roundtrip(&mut target).unwrap();
    assert!(target.seat_events().is_empty());

    let state = fixture.state_mut();
    keyboard
        .key(state, id, &surface, KEY_LEFTSHIFT, true)
        .unwrap();
    assert_eq!(keyboard.held(), Some((id, surface.clone())));
    assert!(
        keyboard
            .key(state, id, &surface, KEY_LEFTSHIFT, true)
            .is_err()
    );
    assert!(keyboard.text(state, id, &surface, "x".into()).is_err());
    assert!(
        keyboard
            .key(state, id, focus.as_ref().unwrap(), KEY_A, true)
            .is_err()
    );
    assert_eq!(state.seat.keyboard.current_focus(), focus);
    assert_eq!(state.seat.keyboard.last_enter(), enter);
    assert_eq!(state.seat.keyboard.modifier_state(), mods);
    assert!(state.seat.keyboard.pressed_keys().is_empty());
    keyboard.clear();
    keyboard.clear();
    assert!(keyboard.held().is_none());
    assert!(
        keyboard
            .key(state, id, &surface, KEY_LEFTSHIFT, false)
            .is_err()
    );
    fixture.roundtrip(&mut target).unwrap();
    fixture.roundtrip(&mut user).unwrap();
    assert!(user.keys().is_empty());
    assert!(matches!(target.seat_events(), [
        SeatEvent::KeyboardEnter { keys, .. },
        SeatEvent::Modifiers { depressed: 0 },
        SeatEvent::Key { key: KEY_LEFTSHIFT, pressed: true },
        SeatEvent::Modifiers { depressed },
        SeatEvent::KeyboardLeave { .. },
    ] if keys.is_empty() && *depressed != 0));
}

#[test]
fn a_rebound_keyboard_enters_with_the_agent_chord_before_release() {
    let (mut fixture, mut target, _user, id, surface) = mapped(4);
    let mut keyboard = Keyboard::default();
    let state = fixture.state_mut();
    let seat = state
        .seat
        .seat
        .client_seats(&surface.client().unwrap())
        .pop()
        .unwrap();
    keyboard
        .key(state, id, &surface, KEY_LEFTSHIFT, true)
        .unwrap();
    seat.capabilities(Capability::Pointer);
    for _ in 0..2 {
        fixture.roundtrip(&mut target).unwrap();
    }
    assert!(
        keyboard
            .key(fixture.state_mut(), id, &surface, KEY_LEFTSHIFT, false)
            .is_err()
    );
    assert_eq!(keyboard.held(), Some((id, surface.clone())));
    seat.capabilities(Capability::Pointer | Capability::Keyboard);
    for _ in 0..3 {
        fixture.roundtrip(&mut target).unwrap();
    }
    target.take_seat_events();
    keyboard
        .key(fixture.state_mut(), id, &surface, KEY_LEFTSHIFT, false)
        .unwrap();
    assert!(keyboard.held().is_none());
    fixture.roundtrip(&mut target).unwrap();
    assert!(matches!(target.seat_events(), [
        SeatEvent::KeyboardEnter { keys, .. },
        SeatEvent::Modifiers { depressed },
        SeatEvent::Key { key: KEY_LEFTSHIFT, pressed: false },
        SeatEvent::Modifiers { depressed: 0 },
    ] if keys == &[KEY_LEFTSHIFT] && *depressed != 0));
}

#[test]
fn replacing_the_map_reinterprets_held_keys_and_text_restores_only_the_target() {
    let (mut fixture, mut target, mut user, id, surface) = mapped(9);
    let mut keyboard = Keyboard::default();
    let state = fixture.state_mut();
    keyboard
        .key(state, id, &surface, KEY_CAPSLOCK, true)
        .unwrap();
    let cached = Layout::current(state).unwrap();
    assert!(std::rc::Rc::ptr_eq(
        &cached.source,
        &Layout::current(state).unwrap().source
    ));
    state
        .set_xkb(&crate::config::KeyboardConfig {
            layout: "us".into(),
            options: "ctrl:nocaps".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(!std::rc::Rc::ptr_eq(
        &cached.source,
        &Layout::current(state).unwrap().source
    ));
    fixture.roundtrip(&mut target).unwrap();
    fixture.roundtrip(&mut user).unwrap();
    target.take_seat_events();
    let before = target.keymaps().len();
    let user_before = user.keymaps().len();
    let state = fixture.state_mut();
    keyboard
        .key(state, id, &surface, KEY_CAPSLOCK, false)
        .unwrap();
    keyboard.text(state, id, &surface, "文".into()).unwrap();
    fixture.roundtrip(&mut target).unwrap();
    fixture.roundtrip(&mut user).unwrap();
    assert!(matches!(
        target.seat_events(),
        [
            SeatEvent::Modifiers { depressed: 4 },
            SeatEvent::Key {
                key: KEY_CAPSLOCK,
                pressed: false
            },
            SeatEvent::Modifiers { depressed: 0 },
            ..
        ]
    ));
    assert_eq!(target.keymaps().len(), before + 2);
    let restored = text::compile(target.keymaps().last().unwrap().clone()).unwrap();
    let mut probe = xkb::State::new(&restored);
    probe.update_key(Keycode::new(KEY_CAPSLOCK + 8), xkb::KeyDirection::Down);
    assert!(probe.mod_name_is_active(xkb::MOD_NAME_CTRL, xkb::STATE_MODS_EFFECTIVE));
    assert_eq!(user.keymaps().len(), user_before);
    assert!(user.keys().is_empty());
    let keys = target.keys();
    assert!(
        matches!(keys.as_slice(), [(_, false), (a, true), (b, false)] if a == b && *a > KEY_MAX)
    );
}

#[test]
fn switching_groups_preserves_agent_caps_lock_and_held_shift_until_release() {
    let (mut fixture, mut target, _user, id, surface) = mapped(9);
    let state = fixture.state_mut();
    let seat = state.seat.keyboard.clone();
    seat.set_xkb_config(
        state,
        XkbConfig {
            layout: "us,de",
            ..Default::default()
        },
    )
    .unwrap();
    let mut keyboard = Keyboard::default();
    for (code, down) in [
        (KEY_CAPSLOCK, true),
        (KEY_CAPSLOCK, false),
        (KEY_LEFTSHIFT, true),
    ] {
        keyboard.key(state, id, &surface, code, down).unwrap();
    }
    let before = keyboard.focus.as_ref().unwrap().modifiers();
    assert_ne!(before.locked, 0);
    assert_ne!(before.depressed, 0);
    fixture.roundtrip(&mut target).unwrap();
    target.take_seat_events();

    let state = fixture.state_mut();
    seat.with_xkb_state(state, |mut ctx| ctx.set_modifier_mask(4, 8, 16, 1));
    let user = seat.modifier_state();
    keyboard
        .key(state, id, &surface, KEY_LEFTSHIFT, false)
        .unwrap();
    assert_eq!(
        keyboard.focus.as_ref().unwrap().modifiers(),
        SerializedMods {
            depressed: 0,
            layout_effective: 1,
            ..before
        }
    );
    assert_eq!(seat.modifier_state(), user);
    fixture.roundtrip(&mut target).unwrap();
    assert!(matches!(target.seat_events(), [
        SeatEvent::Modifiers { depressed },
        SeatEvent::Key { key: KEY_LEFTSHIFT, pressed: false },
        SeatEvent::Modifiers { depressed: 0 },
    ] if *depressed == before.depressed));
}

#[test]
fn group_changes_follow_the_seat_without_copying_user_modifiers() {
    let (mut fixture, mut target, _user, id, surface) = mapped(5);
    let state = fixture.state_mut();
    let seat = state.seat.keyboard.clone();
    seat.set_xkb_config(
        state,
        XkbConfig {
            layout: "us,de",
            ..Default::default()
        },
    )
    .unwrap();
    let mut keyboard = Keyboard::default();
    keyboard.key(state, id, &surface, KEY_A, true).unwrap();
    seat.with_xkb_state(state, |mut ctx| ctx.set_modifier_mask(1, 0, 0, 1));
    let user = seat.modifier_state();
    keyboard.key(state, id, &surface, KEY_A, false).unwrap();
    keyboard.text(state, id, &surface, "文".into()).unwrap();
    let mods = keyboard.focus.as_ref().unwrap().modifiers();
    assert_eq!(mods.layout_effective, 1);
    assert_eq!(mods.depressed, 0);
    assert_eq!(seat.modifier_state(), user);
    fixture.roundtrip(&mut target).unwrap();
    assert!(
        target
            .seat_events()
            .iter()
            .all(|event| !matches!(event, SeatEvent::Modifiers { depressed } if *depressed != 0))
    );
    let restored = text::compile(target.keymaps().last().unwrap().clone()).unwrap();
    assert_eq!(restored.num_layouts(), 2);
}

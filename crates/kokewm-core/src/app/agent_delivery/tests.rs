// SPDX-License-Identifier: GPL-3.0-or-later
use std::os::unix::net::UnixStream;

use super::*;
use crate::app::client::ClientCaps;
use crate::testkit::client::{SeatEvent, TestClient};
use crate::testkit::fixture::Fixture;
use crate::testkit::input_codes::{BTN_LEFT, KEY_A};

#[test]
fn only_the_target_can_decode_text_and_no_code_is_physical() {
    use smithay::input::keyboard::xkb;

    let (mut fixture, mut client, id) = mapped();
    bind(&mut fixture, &mut client, Scope::Window(id));
    let mut observer = fixture.connect().unwrap();
    fixture.roundtrip(&mut observer).unwrap();
    let before = observer.keymaps().len();
    assert!(before > 0);
    let original = client.keymaps().len();
    let text = format!("文Aé{}🦀", "字".repeat(243));
    fixture
        .state_mut()
        .agent_deliver(1, Scope::Window(id), Action::Text(text.clone()))
        .unwrap();
    fixture.roundtrip(&mut observer).unwrap();
    fixture.roundtrip(&mut client).unwrap();
    assert_eq!(observer.keymaps().len(), before);
    assert!(observer.keys().is_empty());
    assert_eq!(client.keymaps().len(), original + 2);
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap = xkb::Keymap::new_from_string(
        &context,
        client.keymaps()[original].clone(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap();
    let state = xkb::State::new(&keymap);
    let keys = client.keys();
    assert_eq!(keys.len(), 2 * text.chars().count());
    for (&pair, ch) in keys.as_chunks::<2>().0.iter().zip(text.chars()) {
        let code = pair[0].0;
        assert!(code > 0x2ff);
        assert_eq!(pair, [(code, true), (code, false)]);
        assert_eq!(state.key_get_utf8(Keycode::new(code + 8)), ch.to_string());
    }
}

#[test]
fn oversized_text_is_rejected_before_focus_or_partial_delivery() {
    let (mut fixture, mut client, id) = mapped();
    let scope = Scope::Window(id);
    bind(&mut fixture, &mut client, scope);
    let before = client.keymaps().len();
    assert!(
        fixture
            .state_mut()
            .agent_deliver(1, scope, Action::Text("文".repeat(248)))
            .is_err()
    );
    fixture.roundtrip(&mut client).unwrap();
    assert_eq!(client.keymaps().len(), before);
    assert!(client.keyboard_focus().is_none());
    assert!(client.keys().is_empty());
}

#[test]
fn serials_on_agent_seats_cannot_authorize_activation() {
    use crate::testkit::client::TokenSpec;
    use smithay::wayland::xdg_activation::XdgActivationHandler;

    let (mut fixture, mut client, id) = mapped();
    bind(&mut fixture, &mut client, Scope::Window(id));
    fixture
        .state_mut()
        .agent_deliver(1, Scope::Window(id), key(true))
        .unwrap();
    fixture.roundtrip(&mut client).unwrap();
    client
        .request_activation_token(TokenSpec {
            surface: None,
            serial: true,
        })
        .unwrap();
    fixture.roundtrip(&mut client).unwrap();
    assert_eq!(fixture.state_mut().activation_state().tokens().count(), 0);
}

#[test]
fn agent_devices_cannot_drive_the_user_ime_or_virtual_keyboard() {
    let (mut fixture, mut client, id) = mapped();
    bind(&mut fixture, &mut client, Scope::Window(id));
    client.text_input().unwrap();
    client.create_virtual_keyboard().unwrap();
    client.virtual_keyboard_keymap("invalid").unwrap();
    client.virtual_key(KEY_A, true).unwrap();
    fixture.roundtrip(&mut client).unwrap();
    assert_eq!(fixture.state().text_inputs_known(), 0);
    assert!(fixture.state().seat.keyboard.pressed_keys().is_empty());
}

fn mapped() -> (Fixture, TestClient, WindowId) {
    let mut fixture = Fixture::new().unwrap();
    // TestClient binds devices from the first seat only. Expose the agent's seat
    // first without changing the compositor's physical devices or focus.
    let state = fixture.state();
    state
        .display
        .disable_global::<State>(state.seat.seat.global().unwrap());
    let mut client = fixture.connect().unwrap();
    fixture.map_toplevel(&mut client).unwrap();
    let id = fixture.state().windows.world().stack[0];
    (fixture, client, id)
}

fn bind(fixture: &mut Fixture, client: &mut TestClient, scope: Scope) {
    fixture.state_mut().agent_prepare(1, scope).unwrap();
    for _ in 0..3 {
        fixture.roundtrip(client).unwrap();
    }
}

fn at(x: f64, y: f64) -> Action {
    Action::Move { x, y }
}
fn button(pressed: bool) -> Action {
    Action::Button {
        button: BTN_LEFT,
        pressed,
    }
}
fn key(pressed: bool) -> Action {
    Action::Key {
        code: KEY_A,
        pressed,
    }
}

#[test]
fn a_client_ignoring_the_agent_seat_never_gets_user_seat_input() {
    let mut fixture = Fixture::new().unwrap();
    let mut client = fixture.connect().unwrap();
    fixture.map_toplevel(&mut client).unwrap();
    let scope = Scope::Window(fixture.state().windows.world().stack[0]);
    bind(&mut fixture, &mut client, scope);
    assert_eq!(client.announced_globals("wl_seat"), 2);
    let id = fixture.state().windows.world().stack[0];
    assert!(!fixture.state().agent_devices_ready(1, id));
    let state = fixture.state_mut();
    for action in [at(12., 12.), key(true), Action::Text("hi".into())] {
        assert!(state.agent_deliver(1, scope, action).is_err());
    }
    fixture.roundtrip(&mut client).unwrap();
    assert!(client.keys().is_empty());
}

#[test]
fn delivery_and_revoke_stay_on_the_bound_seat_and_the_original_window() {
    let (mut fixture, mut client, id) = mapped();
    let scope = Scope::Window(id);
    let front = fixture.map_toplevel(&mut client).unwrap();
    bind(&mut fixture, &mut client, scope);
    let state = fixture.state_mut();
    assert!(state.agent_devices_ready(1, id));
    assert!(!state.agent_devices_ready(2, id));
    assert!(!state.agent_devices_ready(1, state.windows.world().stack[0]));
    let user = state.pointer_location();
    let focus = state.seat.keyboard.current_focus();
    let stack = state.windows.world().stack;
    assert!(state.agent_deliver(2, scope, key(true)).is_err());
    assert!(state.agent_deliver(1, Scope::Desktop, key(true)).is_err());
    assert!(state.agent_deliver(1, scope, button(false)).is_err());
    for action in [
        at(12., 12.),
        Action::Scroll { x: 2., y: 0. },
        button(true),
        at(72., 72.),
        Action::Text("文".into()),
        key(true),
    ] {
        state.agent_deliver(1, scope, action).unwrap();
    }
    assert!(state.agent_deliver(1, scope, key(true)).is_err());
    state.agent_release(1);
    assert!(!state.agent_devices_ready(1, id));
    assert!(state.agent_deliver(1, scope, key(true)).is_err());
    assert_eq!(state.pointer_location(), user);
    assert_eq!(state.seat.keyboard.current_focus(), focus);
    assert_eq!(state.windows.world().stack, stack);
    assert!(state.seat.keyboard.pressed_keys().is_empty());
    assert!(!state.seat.pointer.is_grabbed());
    fixture.roundtrip(&mut client).unwrap();
    assert!(client.is_activated(front));
    let keys = client.keys();
    let code = keys[0].0;
    assert!(code > 0x2ff);
    assert_eq!(keys, [(code, true), (code, false), (KEY_A, true)]);
    let events = client.seat_events();
    assert!(events.contains(&SeatEvent::Button {
        button: BTN_LEFT,
        pressed: true
    }));
    assert!(events.contains(&SeatEvent::Axis {
        horizontal: true,
        value: 2.
    }));
    assert!(events.contains(&SeatEvent::Motion { x: 72., y: 72. }));
    assert!(client.pointer_focus().is_none());
    assert!(client.keyboard_focus().is_none());
}

#[test]
fn revoking_a_grab_leaves_without_committing_a_click_or_releasing_a_key() {
    let (mut fixture, mut client, id) = mapped();
    let scope = Scope::Window(id);
    bind(&mut fixture, &mut client, scope);
    for action in [at(12., 12.), button(true), key(true)] {
        fixture.state_mut().agent_deliver(1, scope, action).unwrap();
    }
    fixture.roundtrip(&mut client).unwrap();
    assert!(client.pointer_focus().is_some());
    assert!(client.keyboard_focus().is_some());
    assert_eq!(client.keys(), [(KEY_A, true)]);
    assert!(client.take_seat_events().contains(&SeatEvent::Button {
        button: BTN_LEFT,
        pressed: true,
    }));
    fixture.state_mut().agent_release(1);
    fixture.roundtrip(&mut client).unwrap();
    let events = client.seat_events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, SeatEvent::PointerLeave { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, SeatEvent::KeyboardLeave { .. }))
    );
    assert!(!events.iter().any(|event| matches!(
        event,
        SeatEvent::Button { .. }
            | SeatEvent::Key { .. }
            | SeatEvent::PointerEnter { .. }
            | SeatEvent::KeyboardEnter { .. }
    )));
}

#[test]
fn a_button_uses_the_current_surface_offset_even_without_a_move() {
    let (mut fixture, mut client, _) = mapped();
    let top = fixture.map_toplevel(&mut client).unwrap();
    let id = fixture.state().windows.world().stack[0];
    let scope = Scope::Window(id);
    bind(&mut fixture, &mut client, scope);
    fixture
        .state_mut()
        .agent_deliver(1, scope, at(10., 12.))
        .unwrap();
    client.set_window_geometry(top, [4, 6, 50, 35]).unwrap();
    client.commit(top).unwrap();
    fixture.roundtrip(&mut client).unwrap();
    fixture
        .state_mut()
        .agent_deliver(1, scope, button(true))
        .unwrap();
    fixture.roundtrip(&mut client).unwrap();
    assert_eq!(client.pointer_position(), Some((Some(top), (14., 18.))));
}

#[test]
fn desktop_rechecks_the_scene_and_never_transfers_a_held_key() {
    let (mut fixture, mut client, _) = mapped();
    bind(&mut fixture, &mut client, Scope::Desktop);
    let state = fixture.state_mut();
    assert!(state.agent_deliver(1, Scope::Desktop, key(true)).is_err());
    state
        .agent_deliver(1, Scope::Desktop, at(40., 40.))
        .unwrap();
    state.agent_deliver(1, Scope::Desktop, key(true)).unwrap();
    let front = fixture.map_toplevel(&mut client).unwrap();
    let state = fixture.state_mut();
    state.agent_deliver(1, Scope::Desktop, key(false)).unwrap();
    state.agent_deliver(1, Scope::Desktop, key(true)).unwrap();
    fixture.roundtrip(&mut client).unwrap();
    assert!(client.seat_events().contains(&SeatEvent::KeyboardEnter {
        surface: Some(front),
        keys: vec![]
    }));
    assert_eq!(
        client.keys(),
        [(KEY_A, true), (KEY_A, false), (KEY_A, true)]
    );
}

#[test]
fn independent_seats_can_hold_the_same_key_and_button() {
    let (mut fixture, mut first, id) = mapped();
    bind(&mut fixture, &mut first, Scope::Window(id));
    let state = fixture.state();
    let first_global = state.agent_seats.live[&1].seat.global().unwrap();
    state.display.disable_global::<State>(first_global);
    let mut second = fixture.connect().unwrap();
    fixture.map_toplevel(&mut second).unwrap();
    let id2 = fixture.state().windows.world().stack[0];
    fixture
        .state_mut()
        .agent_prepare(2, Scope::Window(id2))
        .unwrap();
    for _ in 0..3 {
        fixture.roundtrip(&mut second).unwrap();
    }
    let state = fixture.state_mut();
    for (peer, window) in [(1, id), (2, id2)] {
        for action in [at(12., 12.), button(true), key(true)] {
            state
                .agent_deliver(peer, Scope::Window(window), action)
                .unwrap();
        }
    }
    state.agent_release(1);
    fixture.roundtrip(&mut first).unwrap();
    fixture.roundtrip(&mut second).unwrap();
    assert_eq!(first.keys(), [(KEY_A, true)]);
    assert_eq!(second.keys(), [(KEY_A, true)]);
    assert!(fixture.state().agent_seats.live[&2].pointer.is_grabbed());
    fixture.state_mut().agent_release(2);
    fixture.roundtrip(&mut second).unwrap();
    assert_eq!(second.keys(), [(KEY_A, true)]);
}

#[test]
fn a_grab_does_not_bypass_a_target_becoming_protected() {
    let (mut fixture, mut client, _) = mapped();
    let front = fixture.map_toplevel(&mut client).unwrap();
    bind(&mut fixture, &mut client, Scope::Desktop);
    for action in [at(40., 40.), button(true), key(true)] {
        fixture
            .state_mut()
            .agent_deliver(1, Scope::Desktop, action)
            .unwrap();
    }
    client.set_title(front, "Authentication").unwrap();
    client.commit(front).unwrap();
    fixture.roundtrip(&mut client).unwrap();
    let state = fixture.state_mut();
    assert!(state.agent_deliver(1, Scope::Desktop, at(5., 5.)).is_err());
    assert!(!state.agent_seats.live[&1].pointer.is_grabbed());
    assert!(
        state.agent_seats.live[&1]
            .keyboard
            .pressed_keys()
            .is_empty()
    );
    state
        .agent_deliver(1, Scope::Desktop, at(10., 10.))
        .unwrap();
}

#[test]
fn protected_connections_cannot_opt_in_with_an_ordinary_app_id() {
    for caps in [
        ClientCaps::PORTAL_DIALOG,
        ClientCaps::INPUT_METHOD,
        ClientCaps::listening(true),
    ] {
        let mut fixture = Fixture::new().unwrap();
        let (server, client) = UnixStream::pair().unwrap();
        fixture
            .state_mut()
            .insert_client_with(server, caps)
            .unwrap();
        let mut client = TestClient::new(client).unwrap();
        fixture.roundtrip(&mut client).unwrap();
        let top = fixture.map_toplevel(&mut client).unwrap();
        client.set_app_id(top, "org.example.Editor").unwrap();
        client.commit(top).unwrap();
        fixture.roundtrip(&mut client).unwrap();
        let state = fixture.state_mut();
        let id = state.windows.world().stack[0];
        assert!(!state.agent_eligible(id));
        assert!(state.agent_prepare(1, Scope::Window(id)).is_err());
    }
}

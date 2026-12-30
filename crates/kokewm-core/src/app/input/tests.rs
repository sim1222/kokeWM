// SPDX-License-Identifier: GPL-3.0-or-later
//! The input path against the headless fixture (m2-plan 5, stage 1, A2): the seat, focus,
//! bindings and the clipboard as clients see them.

use std::fs;
use std::os::fd::OwnedFd;
use std::path::Path;

use koke_geom::{GlobalLogical, Point, Rect};
use smithay::input::keyboard::Keycode;
use tracing::Level;
use wayland_client::backend::WaylandError;
use wayland_client::protocol::wl_seat;

use crate::app::agent::Scope;
use crate::app::policy::bridge::Effect;
use crate::app::virtual_outputs;
use crate::assert_census_eq;
use crate::config::{CONFIG_FILE, KeyboardConfig, ModContext};
use crate::input::binding::{Action, ModKey};
use crate::input::device::Leds;
use crate::input::{AxisFrame, AxisSource, GestureEvent, InputEvent};
use crate::testkit::client::{ClientError, ClientToplevel, SeatEvent, TestClient};
use crate::testkit::fixture::{Fixture, FixtureError, OutputSpec};
use crate::testkit::input_codes::{
    BTN_LEFT, BTN_RIGHT, KEY_A, KEY_B, KEY_C, KEY_CAPSLOCK, KEY_E, KEY_ENTER, KEY_F1, KEY_F2,
    KEY_F4, KEY_LEFTALT, KEY_LEFTCTRL, KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_NUMLOCK, KEY_Q, KEY_TAB,
};
use crate::testkit::log_capture::capture;
use crate::wm::WindowId;
use crate::wm::ops::WmOp;

const MIME: &str = "text/plain;charset=utf-8";

fn code(key: u32) -> Keycode {
    Keycode::new(key + 8)
}

/// The ids of the windows, in the order they were added (none was removed before).
fn window_ids(fixture: &Fixture) -> Vec<WindowId> {
    fixture.state().windows().iter().map(|(id, _)| id).collect()
}

/// The frontmost window.
fn front(fixture: &Fixture) -> WindowId {
    fixture.state().windows().world().stack[0]
}

/// A fixture with one client and its two windows: the back one at the origin (64x48) and
/// the front one at (32, 32), which has the focus.
fn two_windows() -> (Fixture, TestClient, ClientToplevel, ClientToplevel) {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    let back = fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    let front = fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    fixture.roundtrip(&mut client).expect("a roundtrip");
    (fixture, client, back, front)
}

/// The keyboard's enter and leave events among `events`.
fn keyboard_focus(events: &[SeatEvent]) -> Vec<SeatEvent> {
    events
        .iter()
        .filter(|e| {
            matches!(
                e,
                SeatEvent::KeyboardEnter { .. } | SeatEvent::KeyboardLeave { .. }
            )
        })
        .cloned()
        .collect()
}

/// The pointer's events among `events`.
fn pointer(events: &[SeatEvent]) -> Vec<SeatEvent> {
    events
        .iter()
        .filter(|e| {
            matches!(
                e,
                SeatEvent::PointerEnter { .. }
                    | SeatEvent::PointerLeave { .. }
                    | SeatEvent::Motion { .. }
                    | SeatEvent::Button { .. }
                    | SeatEvent::Axis { .. }
            )
        })
        .cloned()
        .collect()
}

fn button(pressed: bool) -> SeatEvent {
    SeatEvent::Button {
        button: BTN_LEFT,
        pressed,
    }
}

/// What the non-blocking `pipe` holds until its writers closed it or it runs dry.
fn read_all(pipe: &OwnedFd) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 256];
    loop {
        match rustix::io::read(pipe, &mut chunk) {
            Ok(0) | Err(rustix::io::Errno::AGAIN) => return bytes,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(e) => panic!("reading the selection failed: {e}"),
        }
    }
}

#[test]
fn a_click_focuses_and_raises_the_window_under_the_pointer() {
    let (mut fixture, mut client, back, front_window) = two_windows();
    let ids = window_ids(&fixture);
    assert_eq!(fixture.state().window_focus(), Some(ids[1]));
    assert!(client.is_activated(front_window));
    assert!(!client.is_activated(back));

    fixture.state_mut().take_redraw();

    // Only the back window is there.
    fixture.click(10.0, 10.0);
    fixture.roundtrip(&mut client).expect("a roundtrip");

    assert_eq!(fixture.state().window_focus(), Some(ids[0]));
    assert_eq!(front(&fixture), ids[0], "raised");
    assert!(
        fixture
            .state_mut()
            .take_redraw()
            .iteration_damage()
            .is_some(),
        "drawn raised without a commit"
    );
    assert!(client.is_activated(back));
    assert!(!client.is_activated(front_window));
    assert_eq!(
        keyboard_focus(client.seat_events()).last(),
        Some(&SeatEvent::KeyboardEnter {
            surface: Some(back),
            keys: Vec::new()
        })
    );
    assert_eq!(
        pointer(client.seat_events()),
        [
            SeatEvent::PointerEnter {
                surface: Some(back),
                x: 10.0,
                y: 10.0
            },
            button(true),
            button(false),
        ],
        "the click reaches the window"
    );

    // Where both are, the one in front now gets it.
    fixture.click(40.0, 40.0);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(fixture.state().window_focus(), Some(ids[0]));
    assert_eq!(front(&fixture), ids[0]);
}

#[test]
fn the_pointer_and_the_keyboard_leave_a_surface_before_they_enter_the_next() {
    let (mut fixture, mut client, back, front_window) = two_windows();
    client.take_seat_events();

    fixture.click(10.0, 10.0);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    let events = client.take_seat_events();
    assert_eq!(
        keyboard_focus(&events),
        [
            SeatEvent::KeyboardLeave {
                surface: Some(front_window)
            },
            SeatEvent::KeyboardEnter {
                surface: Some(back),
                keys: Vec::new()
            },
        ]
    );
    let entered = events
        .iter()
        .position(|e| matches!(e, SeatEvent::KeyboardEnter { .. }));
    let pressed = events.iter().position(|e| *e == button(true));
    assert!(
        entered < pressed,
        "the keyboard moves before the press: {events:?}"
    );

    // Only the front window is at (80, 70): (48, 38) on it.
    fixture.click(80.0, 70.0);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    let events = client.take_seat_events();
    assert_eq!(
        pointer(&events),
        [
            SeatEvent::PointerLeave {
                surface: Some(back)
            },
            SeatEvent::PointerEnter {
                surface: Some(front_window),
                x: 48.0,
                y: 38.0
            },
            button(true),
            button(false),
        ]
    );
    assert_eq!(
        keyboard_focus(&events),
        [
            SeatEvent::KeyboardLeave {
                surface: Some(back)
            },
            SeatEvent::KeyboardEnter {
                surface: Some(front_window),
                keys: Vec::new()
            },
        ]
    );
}

/// The pointer stays where it is while the window under it goes: the window behind gets
/// it.
#[test]
fn the_pointer_goes_to_the_window_under_it_when_the_one_it_was_on_goes() {
    let (mut fixture, mut client, back, front_window) = two_windows();
    fixture.pointer_at(40.0, 40.0);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    client.take_seat_events();

    client.destroy_toplevel(front_window).expect("destroyed");
    fixture.roundtrip(&mut client).expect("a roundtrip");

    assert_eq!(
        pointer(client.seat_events()),
        [
            // The client destroyed it already.
            SeatEvent::PointerLeave { surface: None },
            SeatEvent::PointerEnter {
                surface: Some(back),
                x: 40.0,
                y: 40.0
            }
        ]
    );
}

#[test]
fn the_keymap_is_sent_once() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    // The keyboard comes with the seat's capabilities, the keymap with the keyboard.
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(client.keymaps().len(), 1, "with the keyboard");

    fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    fixture.key_combo(&[KEY_A]);
    fixture.click(10.0, 10.0);
    fixture.key_combo(&[KEY_LEFTCTRL, KEY_B]);
    fixture.click(80.0, 70.0);
    fixture.roundtrip(&mut client).expect("a roundtrip");

    assert_eq!(
        client.keys(),
        [
            (KEY_A, true),
            (KEY_A, false),
            (KEY_LEFTCTRL, true),
            (KEY_B, true),
            (KEY_B, false),
            (KEY_LEFTCTRL, false),
        ]
    );
    assert_eq!(
        client.keymaps().len(),
        1,
        "focus changes and keys do not send it again"
    );
}

/// The seat has a keyboard and a pointer, no touch: a client that asks for a wl_touch all
/// the same makes a protocol error (`missing_capability`, which Smithay posts since
/// 6bc53e3; ADR-002, the addendum of M5a's start), and goes alone.
#[test]
fn a_touch_asked_of_the_seat_without_touch_is_a_protocol_error() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    let mut other = fixture.connect().expect("another client");
    fixture.roundtrip(&mut client).expect("a roundtrip");
    let touch = wl_seat::Capability::Touch.bits();
    assert_eq!(client.seat_capabilities().map(|c| c & touch), Some(0));

    client.get_touch_regardless().expect("asked");
    match fixture.roundtrip(&mut client) {
        Err(FixtureError::Client(ClientError::Wayland(WaylandError::Protocol(e)))) => {
            assert_eq!(e.code, wl_seat::Error::MissingCapability as u32, "{e}");
            assert_eq!(e.object_interface, "wl_seat", "{e}");
        }
        told => panic!("the client must get a protocol error: {told:?}"),
    }

    let _mapped = fixture.map_toplevel(&mut other).expect("a mapped toplevel");
    fixture.key_combo(&[KEY_A]);
    fixture.roundtrip(&mut other).expect("a roundtrip");
    assert_eq!(other.keys(), [(KEY_A, true), (KEY_A, false)]);
}

#[test]
fn a_layout_that_does_not_compile_leaves_the_default_keymap() {
    let mut fixture = Fixture::new().expect("a fixture");
    let default = {
        let mut client = fixture.connect().expect("a client");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        client.keymaps()[0].clone()
    };

    let (refused, log) = capture(|| {
        fixture.state_mut().set_xkb(&KeyboardConfig {
            layout: "kokewm-no-such-layout".into(),
            ..KeyboardConfig::default()
        })
    });
    assert!(refused.is_err());
    let warned = log.lines("the keyboard layout cannot be compiled; keeping the keymap");
    assert_eq!(warned.len(), 1, "{log:?}");
    assert_eq!(warned[0].level, Level::WARN);
    let mut client = fixture.connect().expect("a client");
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(client.keymaps(), std::slice::from_ref(&default));

    // A layout that compiles replaces it, once.
    fixture
        .state_mut()
        .set_xkb(&KeyboardConfig {
            layout: "jp".into(),
            ..KeyboardConfig::default()
        })
        .expect("the jp layout (xkeyboard-config)");
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(client.keymaps().len(), 2);
    assert_ne!(client.keymaps()[1], default);
}

/// Writes `text` as the configuration in `dir`.
fn write_config(dir: &Path, text: &str) {
    fs::write(dir.join(CONFIG_FILE), text).expect("written");
}

#[test]
fn the_keyboard_is_set_again_only_when_its_configuration_changes() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    let dir = tempfile::tempdir().expect("a directory");
    write_config(dir.path(), "[cursor]\nsize = 32\n");
    fixture
        .state_mut()
        .start_config(Some(dir.path().to_owned()), ModContext::Tty);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(client.keymaps().len(), 1, "the default keyboard stays");
    assert_eq!(client.repeat_infos(), [(25, 600)]);

    let jp = "[input.keyboard]\nlayout = \"jp\"\n";
    write_config(dir.path(), jp);
    fixture
        .state_mut()
        .reload_config()
        .expect("a good configuration");
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(client.keymaps().len(), 2);
    assert_ne!(client.keymaps()[1], client.keymaps()[0]);

    write_config(dir.path(), &format!("{jp}[cursor]\nsize = 48\n"));
    fixture
        .state_mut()
        .reload_config()
        .expect("a good configuration");
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(client.keymaps().len(), 2, "only the cursor changed");
    assert_eq!(
        client.repeat_infos().len(),
        2,
        "{:?}",
        client.repeat_infos()
    );

    write_config(
        dir.path(),
        &format!("{jp}repeat = {{ delay_ms = 400, rate_hz = 40 }}\n"),
    );
    fixture
        .state_mut()
        .reload_config()
        .expect("a good configuration");
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(
        client.keymaps().len(),
        2,
        "the same keymap is not sent again"
    );
    assert_eq!(client.repeat_infos().last(), Some(&(40, 400)));
}

#[test]
fn the_configurations_bindings_win_and_the_policys_go_on_top_after_each_reload() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    let window = fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    let dir = tempfile::tempdir().expect("a directory");
    write_config(dir.path(), "[bindings]\n\"Mod+Q\" = \"exit\"\n");

    let ((), log) = capture(|| {
        fixture
            .state_mut()
            .start_config(Some(dir.path().to_owned()), ModContext::Tty);
    });
    let refused = log.lines("refusing a key binding of the policy");
    assert_eq!(refused.len(), 1, "{log:?}");
    assert_eq!(refused[0].field("spec"), Some("Mod+Q"));
    fixture.key_combo(&[KEY_LEFTMETA, KEY_Q]);
    fixture.key_combo(&[KEY_LEFTMETA, KEY_Q]);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(
        fixture.backend().exits,
        1,
        "the configuration's Mod+Q, pressed twice"
    );
    assert!(!client.close_requested(window));

    write_config(dir.path(), "");
    fixture
        .state_mut()
        .reload_config()
        .expect("a good configuration");
    fixture.key_combo(&[KEY_LEFTMETA, KEY_Q]);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert!(client.close_requested(window), "the policy's Mod+Q again");
    assert_eq!(fixture.backend().exits, 1);
}

/// The policy's `Spawn` asks the loop to start its program, as a binding does: the loop
/// carries out what was asked after each of its iterations.
#[test]
fn the_policys_spawn_asks_the_loop_to_start_its_program() {
    let mut fixture = Fixture::new().expect("a fixture");
    let argv = vec!["foot".to_owned()];

    fixture
        .state_mut()
        .apply_effect(Effect::Spawn(argv.clone()));

    assert_eq!(fixture.state_mut().take_actions(), [Action::Spawn(argv)]);
}

/// A spawn binding of the configuration (appendix A's Mod+Return, and a configured one)
/// asks the loop to start its program once per press; the client sees only the modifier.
#[test]
fn a_spawn_binding_asks_the_loop_to_start_its_program() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    let dir = tempfile::tempdir().expect("a directory");
    write_config(
        dir.path(),
        "[bindings]\n\"Mod+B\" = { spawn = [\"sh\", \"-c\", \"exit 0\"] }\n",
    );
    fixture
        .state_mut()
        .start_config(Some(dir.path().to_owned()), ModContext::Tty);
    client.take_seat_events();

    fixture.key_combo(&[KEY_LEFTMETA, KEY_ENTER]);
    fixture.key_combo(&[KEY_LEFTMETA, KEY_B]);
    fixture.roundtrip(&mut client).expect("a roundtrip");

    let argv = |args: &[&str]| args.iter().map(|&a| a.to_owned()).collect::<Vec<_>>();
    assert_eq!(
        fixture.backend().programs,
        [argv(&["alacritty"]), argv(&["sh", "-c", "exit 0"])]
    );
    assert_eq!(
        client.keys(),
        [
            (KEY_LEFTMETA, true),
            (KEY_LEFTMETA, false),
            (KEY_LEFTMETA, true),
            (KEY_LEFTMETA, false),
        ],
        "the bound keys are not the client's"
    );
}

#[test]
fn mod_auto_is_the_nested_hosts_mod() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    let window = fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    fixture.state_mut().start_config(
        None,
        ModContext::Nested {
            host_mod: ModKey::Alt,
        },
    );
    client.take_seat_events();

    fixture.key_combo(&[KEY_LEFTMETA, KEY_Q]);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert!(!client.close_requested(window));
    assert_eq!(
        client.keys(),
        [
            (KEY_LEFTMETA, true),
            (KEY_Q, true),
            (KEY_Q, false),
            (KEY_LEFTMETA, false),
        ],
        "Super+Q is the client's"
    );

    fixture.key_combo(&[KEY_LEFTALT, KEY_Q]);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert!(
        client.close_requested(window),
        "the policy's Mod+Q is Alt+Q"
    );
}

#[test]
fn the_reload_binding_reloads_the_configuration_at_once() {
    let mut fixture = Fixture::new().expect("a fixture");
    let dir = tempfile::tempdir().expect("a directory");
    let bindings = "[bindings]\n\"Mod+Shift+C\" = \"reload-config\"\n";
    write_config(dir.path(), &format!("{bindings}[cursor]\nsize = 32\n"));
    fixture
        .state_mut()
        .start_config(Some(dir.path().to_owned()), ModContext::Tty);
    write_config(dir.path(), &format!("{bindings}[cursor]\nsize = 48\n"));

    let ((), log) = capture(|| fixture.key_combo(&[KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_C]));

    assert_eq!(fixture.state().config().cursor.size, Some(48));
    assert_eq!(log.lines("configuration reloaded").len(), 1, "{log:?}");
    assert!(
        log.at_or_above(Level::WARN).is_empty(),
        "nothing waits for the loop: {log:?}"
    );
}

/// Copies in one client and pastes in the other: `source` and `target` have their data
/// devices, `source`'s window is at the origin and `target`'s at (32, 32).
fn copy_between(
    fixture: &mut Fixture,
    source: &mut TestClient,
    target: &mut TestClient,
) -> Vec<u8> {
    source.create_data_device().expect("a data device");
    target.create_data_device().expect("a data device");
    fixture.map_toplevel(source).expect("a mapped toplevel");
    fixture.map_toplevel(target).expect("a mapped toplevel");

    fixture.click(10.0, 10.0);
    fixture.roundtrip(source).expect("a roundtrip");
    source
        .set_selection(MIME, b"kokeWM selection")
        .expect("a selection");
    fixture.roundtrip(source).expect("a roundtrip");
    fixture.click(80.0, 70.0);
    fixture.roundtrip(target).expect("a roundtrip");
    assert_eq!(
        target.selection_mime_types(),
        Some(&[MIME.to_owned()][..]),
        "the focused client is offered the selection"
    );

    let pipe = target.receive_selection(MIME).expect("a receive");
    fixture.roundtrip(target).expect("a roundtrip");
    fixture.roundtrip(source).expect("a roundtrip");
    read_all(&pipe)
}

#[test]
fn a_selection_passes_from_one_client_to_another() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut source = fixture.connect().expect("a client");
    let mut target = fixture.connect().expect("a client");

    let pasted = copy_between(&mut fixture, &mut source, &mut target);

    assert_eq!(pasted, b"kokeWM selection");
}

#[test]
fn the_census_is_back_at_its_baseline_once_the_clients_go() {
    let mut fixture = Fixture::new().expect("a fixture");
    let base = fixture.census();
    let mut source = fixture.connect().expect("a client");
    let mut target = fixture.connect().expect("a client");
    copy_between(&mut fixture, &mut source, &mut target);
    fixture.key_combo(&[KEY_LEFTMETA, KEY_A]);
    fixture.key_combo(&[KEY_LEFTALT, KEY_TAB]);
    fixture.drag((40.0, 40.0), (50.0, 50.0));
    fixture
        .settle(&mut [&mut source, &mut target])
        .expect("settled");

    fixture.disconnect(source).expect("disconnected");
    fixture.disconnect(target).expect("disconnected");

    assert_census_eq!(base, fixture.census());
}

/// A client that goes while it has the keyboard and the pointer (a button down on it) is
/// let go of.
#[test]
fn a_focused_client_that_goes_is_let_go() {
    let mut fixture = Fixture::new().expect("a fixture");
    let base = fixture.census();
    let mut client = fixture.connect().expect("a client");
    client.create_data_device().expect("a data device");
    fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    fixture.pointer_at(10.0, 10.0);
    fixture.button(BTN_LEFT, true);
    fixture.roundtrip(&mut client).expect("a roundtrip");

    fixture.disconnect(client).expect("disconnected");

    assert_census_eq!(base, fixture.census());
}

#[test]
fn the_emergency_combinations_always_work() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    client.take_seat_events();

    fixture.key_combo(&[KEY_LEFTCTRL, KEY_LEFTALT, KEY_F1]);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(fixture.backend().vt_switches, [1]);
    assert_eq!(
        client.keys(),
        [
            (KEY_LEFTCTRL, true),
            (KEY_LEFTALT, true),
            (KEY_LEFTALT, false),
            (KEY_LEFTCTRL, false),
        ],
        "F1 never reaches the client"
    );
    client.take_seat_events();

    // While a binding's answer is awaited, input waits in order; the combination does not.
    fixture.key(KEY_LEFTCTRL, true);
    fixture.key(KEY_LEFTALT, true);
    let awaited = fixture.state_mut().policy.pretend_awaiting();
    fixture.key(KEY_A, true);
    fixture.key(KEY_F1, true);
    fixture.key(KEY_A, false);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(fixture.backend().vt_switches, [1, 1]);
    assert_eq!(
        client.keys(),
        [(KEY_LEFTCTRL, true), (KEY_LEFTALT, true)],
        "A waits"
    );

    fixture.state_mut().policy.pretend_answered(awaited);
    fixture.key(KEY_F1, false);
    fixture.key(KEY_LEFTALT, false);
    fixture.key(KEY_LEFTCTRL, false);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(
        client.keys(),
        [
            (KEY_LEFTCTRL, true),
            (KEY_LEFTALT, true),
            (KEY_A, true),
            (KEY_A, false),
            (KEY_LEFTALT, false),
            (KEY_LEFTCTRL, false),
        ],
        "A comes once the answer is in, before the keys after it"
    );
}

/// CP-M2-1 N2: the modifiers pressed while the input waits for a binding's answer count for
/// the emergency combinations: Ctrl+Alt+F1 pressed then switches the VT at once, F1 never
/// reaches the client, and Ctrl and Alt reach it in order once the answer is in.
#[test]
fn modifiers_pressed_while_input_waits_count_for_the_emergency_combinations() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    client.take_seat_events();

    let awaited = fixture.state_mut().policy.pretend_awaiting();
    fixture.key(KEY_LEFTCTRL, true);
    fixture.key(KEY_LEFTALT, true);
    fixture.key(KEY_F1, true);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(fixture.backend().vt_switches, [1], "at once");
    assert_eq!(client.keys(), [], "Ctrl and Alt wait");

    fixture.key(KEY_F1, false);
    fixture.state_mut().policy.pretend_answered(awaited);
    fixture.key(KEY_LEFTALT, false);
    fixture.key(KEY_LEFTCTRL, false);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(
        client.keys(),
        [
            (KEY_LEFTCTRL, true),
            (KEY_LEFTALT, true),
            (KEY_LEFTALT, false),
            (KEY_LEFTCTRL, false),
        ],
        "F1 never reaches the client"
    );
    assert_eq!(fixture.backend().vt_switches, [1], "once");
    assert!(fixture.state().seat.keyboard.pressed_keys().is_empty());
}

/// CP-M2-1 N2, the other way: a modifier released while the input waits no longer counts,
/// so Alt+F1 is no emergency combination and F1 reaches the client after the answer.
#[test]
fn a_modifier_released_while_input_waits_no_longer_counts() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    client.take_seat_events();
    fixture.key(KEY_LEFTCTRL, true);
    fixture.key(KEY_LEFTALT, true);

    let awaited = fixture.state_mut().policy.pretend_awaiting();
    fixture.key(KEY_LEFTCTRL, false);
    fixture.key(KEY_F1, true);
    assert!(fixture.backend().vt_switches.is_empty(), "Alt+F1");

    fixture.state_mut().policy.pretend_answered(awaited);
    fixture.key(KEY_F1, false);
    fixture.key(KEY_LEFTALT, false);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert!(fixture.backend().vt_switches.is_empty());
    assert_eq!(
        client.keys(),
        [
            (KEY_LEFTCTRL, true),
            (KEY_LEFTALT, true),
            (KEY_LEFTCTRL, false),
            (KEY_F1, true),
            (KEY_F1, false),
            (KEY_LEFTALT, false),
        ]
    );
}

/// M8 R2 F1-5: the session pauses (the TTY's VT switch: a keyboard reset, then a pointer
/// reset) while an answer of the policy is awaited: the input held for it goes on first,
/// where it was made, and the resets then let its key and its button go at once; the answer
/// lets nothing go after the pause.
#[test]
fn a_pause_while_an_answer_is_awaited_resets_at_once_after_the_held_input() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    fixture.pointer_at(10.0, 10.0);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    client.take_seat_events();
    let keys = |events: &[SeatEvent]| -> Vec<(u32, bool)> {
        (events.iter())
            .filter_map(|e| match *e {
                SeatEvent::Key { key, pressed } => Some((key, pressed)),
                _ => None,
            })
            .collect()
    };
    let buttons = |events: &[SeatEvent]| -> Vec<SeatEvent> {
        (pointer(events).into_iter())
            .filter(|e| matches!(e, SeatEvent::Button { .. }))
            .collect()
    };

    let awaited = fixture.state_mut().policy.pretend_awaiting();
    fixture.key(KEY_A, true);
    fixture.button(BTN_LEFT, true);
    fixture.inject(InputEvent::KeyboardReset { held: Vec::new() });
    fixture.inject(InputEvent::PointerReset);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    let paused = client.take_seat_events();
    assert_eq!(keys(&paused), [(KEY_A, true), (KEY_A, false)], "{paused:?}");
    assert_eq!(
        buttons(&paused),
        [button(true), button(false)],
        "{paused:?}"
    );
    assert!(fixture.state().seat.keyboard.pressed_keys().is_empty());
    assert!(fixture.state().input.buttons().is_empty());

    fixture.state_mut().policy.pretend_answered(awaited);
    crate::app::input::release_held(fixture.state_mut());
    fixture.roundtrip(&mut client).expect("a roundtrip");
    let answered = client.take_seat_events();
    assert_eq!(
        keys(&answered),
        [],
        "nothing goes at the answer: {answered:?}"
    );
    assert_eq!(buttons(&answered), [], "{answered:?}");
}

#[test]
fn the_release_of_a_bindings_key_never_reaches_the_client() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    let window = fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    client.take_seat_events();

    // Super goes up before Q.
    fixture.key(KEY_LEFTMETA, true);
    fixture.key(KEY_Q, true);
    fixture.key(KEY_LEFTMETA, false);
    fixture.key(KEY_Q, false);
    fixture.roundtrip(&mut client).expect("a roundtrip");

    assert!(client.close_requested(window), "Mod+Q");
    assert_eq!(client.keys(), [(KEY_LEFTMETA, true), (KEY_LEFTMETA, false)]);
}

#[test]
fn mod_q_and_alt_f4_close_the_focused_window() {
    let (mut fixture, mut client, back, front_window) = two_windows();
    fixture.click(10.0, 10.0);

    fixture.key_combo(&[KEY_LEFTMETA, KEY_Q]);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert!(client.close_requested(back));
    assert!(!client.close_requested(front_window));

    fixture.click(80.0, 70.0);
    fixture.key_combo(&[KEY_LEFTALT, KEY_F4]);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert!(client.close_requested(front_window));
}

/// FloatingPolicy's Alt+Tab cycle, where the configuration gives the switcher's default keys
/// (m4-plan E13: the switcher comes before the policy's Alt+Tab) back to the policy.
#[test]
fn alt_tab_cycles_the_windows_and_commits_when_alt_is_released() {
    let mut fixture = Fixture::new().expect("a fixture");
    let dir = tempfile::tempdir().expect("a directory");
    write_config(
        dir.path(),
        "[bindings]\n\"Alt+Tab\" = \"none\"\n\"Alt+Shift+Tab\" = \"none\"\n",
    );
    fixture
        .state_mut()
        .start_config(Some(dir.path().to_owned()), ModContext::Tty);
    let mut client = fixture.connect().expect("a client");
    let mut toplevels = Vec::new();
    for _ in 0..3 {
        toplevels.push(
            fixture
                .map_toplevel(&mut client)
                .expect("a mapped toplevel"),
        );
    }
    let ids = window_ids(&fixture);
    assert_eq!(fixture.state().window_focus(), Some(ids[2]));
    client.take_seat_events();

    fixture.key(KEY_LEFTALT, true);
    fixture.key_combo(&[KEY_TAB]);
    assert_eq!(fixture.state().window_focus(), Some(ids[1]));
    assert_eq!(front(&fixture), ids[1]);
    fixture.key_combo(&[KEY_TAB]);
    assert_eq!(fixture.state().window_focus(), Some(ids[0]));
    fixture.key(KEY_LEFTALT, false);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert!(client.is_activated(toplevels[0]));
    assert_eq!(
        keyboard_focus(client.seat_events()).last(),
        Some(&SeatEvent::KeyboardEnter {
            surface: Some(toplevels[0]),
            keys: vec![KEY_LEFTALT]
        })
    );

    // Released Alt ended the cycle: the next one starts from the window it chose (in
    // front), not where the last one was.
    fixture.key_combo(&[KEY_LEFTALT, KEY_TAB]);
    assert_eq!(fixture.state().window_focus(), Some(ids[1]));
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(
        client.keys(),
        [
            (KEY_LEFTALT, true),
            (KEY_LEFTALT, false),
            (KEY_LEFTALT, true),
            (KEY_LEFTALT, false),
        ],
        "Tab never reaches the client"
    );
}

/// Appendix A: the exit binding ends the session on its second press within 2 s (the
/// table of `input::exit` has the times); the first only arms it, and says so.
#[test]
fn the_exit_binding_ends_the_session_on_its_second_press() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    client.take_seat_events();

    let ((), log) = capture(|| fixture.key_combo(&[KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_E]));
    assert_eq!(fixture.backend().exits, 0, "one press does not exit");
    assert_eq!(
        log.lines("press the exit binding again within 2 s to exit")
            .len(),
        1,
        "{log:?}"
    );

    fixture.key_combo(&[KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_E]);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(fixture.backend().exits, 1);
    let keys: Vec<u32> = client.keys().iter().map(|(key, _)| *key).collect();
    assert!(
        !keys.contains(&KEY_E),
        "E never reaches the client: {keys:?}"
    );
}

/// A VT switch leaves the keyboard as the switch found it, and the session's activation
/// resets it (`app::tty`): the keys still held go up through Smithay's keyboard, so the
/// client sees the releases of the presses it saw, and the router swallows the release of
/// the combination's key.
#[test]
fn a_keyboard_reset_after_a_vt_switch_releases_what_the_client_saw_pressed() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    client.take_seat_events();
    fixture.key(KEY_LEFTCTRL, true);
    fixture.key(KEY_LEFTALT, true);
    fixture.key(KEY_F2, true);
    assert_eq!(fixture.backend().vt_switches, [2]);

    fixture.inject(InputEvent::KeyboardReset { held: Vec::new() });
    // libinput's own releases come after the reset: nothing is held any more.
    for key in [KEY_F2, KEY_LEFTALT, KEY_LEFTCTRL] {
        fixture.key(key, false);
    }
    fixture.key_combo(&[KEY_A]);
    fixture.roundtrip(&mut client).expect("a roundtrip");

    assert_eq!(
        client.keys(),
        [
            (KEY_LEFTCTRL, true),
            (KEY_LEFTALT, true),
            (KEY_LEFTCTRL, false),
            (KEY_LEFTALT, false),
            (KEY_A, true),
            (KEY_A, false),
        ]
    );
    let modifiers: Vec<u32> = client
        .seat_events()
        .iter()
        .filter_map(|e| match e {
            SeatEvent::Modifiers { depressed } => Some(*depressed),
            _ => None,
        })
        .collect();
    assert_eq!(modifiers.last(), Some(&0), "{modifiers:?}");
    assert!(fixture.state().seat.keyboard.pressed_keys().is_empty());
    assert_eq!(
        fixture.backend().vt_switches,
        [2],
        "F2's release does nothing"
    );
}

/// Relative motion (libinput's mice and touchpads) moves the pointer from where it is, and
/// stops it at the edges of the outputs: here 1280x800 and, right of it, 1280x1024.
#[test]
fn relative_motion_moves_the_pointer_and_stops_it_at_the_edges_of_the_outputs() {
    let mut fixture = Fixture::with_outputs(&[
        OutputSpec {
            mode: (1280, 800),
            scale: 120,
        },
        OutputSpec {
            mode: (1280, 1024),
            scale: 120,
        },
    ])
    .expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    let window = fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    client.take_seat_events();
    let moved = |fixture: &mut Fixture, dx: f64, dy: f64| {
        fixture.inject(InputEvent::PointerMotion {
            delta: Point::new(dx, dy),
            unaccel: Point::new(dx / 2.0, dy / 2.0),
            time_us: 1_000,
        });
        let at = fixture.state().pointer_location();
        (at.x(), at.y())
    };

    assert_eq!(moved(&mut fixture, 10.0, 12.0), (10.0, 12.0));
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(
        pointer(client.seat_events()),
        [SeatEvent::PointerEnter {
            surface: Some(window),
            x: 10.0,
            y: 12.0
        }],
        "the first motion brings the pointer onto the outputs"
    );
    assert_eq!(moved(&mut fixture, -50.0, -50.0), (0.0, 0.0));
    // D5's gate keeps the pointer 1/256 (wl_fixed's step) short of the right and bottom
    // edges, so that a client sees a position inside its surface.
    let (right, bottom) = (2560.0 - 1.0 / 256.0, 1024.0 - 1.0 / 256.0);
    assert_eq!(moved(&mut fixture, 5000.0, 5000.0), (right, bottom));
    assert_eq!(
        moved(&mut fixture, -1500.0, 0.0),
        (1280.0, bottom),
        "below the lower output: onto the nearer edge, the taller output's"
    );
    assert_eq!(
        moved(&mut fixture, -1.0, -500.0),
        (1279.0, bottom - 500.0),
        "back onto the left output"
    );
}

/// Gestures go to Smithay's pointer, which hands them to the clients that asked for them
/// (D5's pointer gestures); they move nothing.
#[test]
fn a_gesture_leaves_the_pointer_where_it_is() {
    let mut fixture = Fixture::new().expect("a fixture");
    fixture.pointer_at(100.0, 100.0);
    for gesture in [
        GestureEvent::SwipeBegin {
            fingers: 3,
            time_us: 1,
        },
        GestureEvent::SwipeUpdate {
            delta: Point::new(30.0, 0.0),
            time_us: 2,
        },
        GestureEvent::SwipeEnd {
            cancelled: false,
            time_us: 3,
        },
        GestureEvent::PinchBegin {
            fingers: 2,
            time_us: 4,
        },
        GestureEvent::PinchUpdate {
            delta: Point::new(1.0, 1.0),
            scale: 1.2,
            rotation: 5.0,
            time_us: 5,
        },
        GestureEvent::PinchEnd {
            cancelled: true,
            time_us: 6,
        },
        GestureEvent::HoldBegin {
            fingers: 1,
            time_us: 7,
        },
        GestureEvent::HoldEnd {
            cancelled: false,
            time_us: 8,
        },
    ] {
        fixture.inject(InputEvent::Gesture(gesture));
    }
    let at = fixture.state().pointer_location();
    assert_eq!((at.x(), at.y()), (100.0, 100.0));
}

#[test]
fn a_keyboard_reset_leaves_exactly_the_held_keys_pressed() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    client.take_seat_events();
    fixture.key(KEY_A, true);
    fixture.key(KEY_B, true);

    fixture.inject(InputEvent::KeyboardReset {
        held: vec![code(KEY_B), code(KEY_C)],
    });
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(
        client.keys(),
        [(KEY_A, true), (KEY_B, true), (KEY_A, false), (KEY_C, true)]
    );

    fixture.inject(InputEvent::KeyboardReset { held: Vec::new() });
    fixture.roundtrip(&mut client).expect("a roundtrip");
    let mut released: Vec<(u32, bool)> = client.keys()[4..].to_vec();
    released.sort_unstable();
    assert_eq!(released, [(KEY_C, false), (KEY_B, false)]);
}

/// B5 for the buttons: the TTY's pause resets the pointer, whose buttons go up there (the
/// client sees the release while the session is paused, and a decoration's button does
/// not work); libinput's own release, later if at all, is nothing. The pointer stays.
#[test]
fn a_pointer_reset_lets_its_buttons_go_and_their_late_releases_are_nothing() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    let window = fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    fixture.pointer_at(10.0, 10.0);
    fixture.button(BTN_LEFT, true);
    fixture.button(BTN_RIGHT, true);

    fixture.inject(InputEvent::PointerReset);
    fixture.button(BTN_RIGHT, false);
    fixture.button(BTN_LEFT, false);
    fixture.roundtrip(&mut client).expect("a roundtrip");

    let right = |pressed| SeatEvent::Button {
        button: BTN_RIGHT,
        pressed,
    };
    assert_eq!(
        pointer(client.seat_events()),
        [
            SeatEvent::PointerEnter {
                surface: Some(window),
                x: 10.0,
                y: 10.0
            },
            button(true),
            right(true),
            button(false),
            right(false),
        ]
    );
    let at = fixture.state().pointer_location();
    assert_eq!((at.x(), at.y()), (10.0, 10.0));

    client.take_seat_events();
    fixture.click(12.0, 12.0);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(
        pointer(client.seat_events())[1..],
        [button(true), button(false)],
        "a click after it is a click"
    );
}

/// The release of a button that is not down (pressed before kokeWM had the device, or
/// let go by a reset) reaches no client.
#[test]
fn the_release_of_a_button_that_is_not_down_is_nothing() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    fixture.pointer_at(10.0, 10.0);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    client.take_seat_events();

    fixture.button(BTN_LEFT, false);
    fixture.roundtrip(&mut client).expect("a roundtrip");

    assert_eq!(pointer(client.seat_events()), []);
}

/// The keyboard's LEDs follow its lock state (`SeatHandler::led_state_changed`): Caps Lock
/// and Num Lock light theirs on their press, and put them out on the next.
#[test]
fn caps_lock_and_num_lock_light_the_keyboards_leds() {
    let mut fixture = Fixture::new().expect("a fixture");
    assert_eq!(fixture.state().keyboard_leds(), Leds::default());

    fixture.key_combo(&[KEY_CAPSLOCK]);
    assert_eq!(
        fixture.state().keyboard_leds(),
        Leds {
            caps: true,
            ..Leds::default()
        }
    );
    fixture.key_combo(&[KEY_NUMLOCK]);
    assert_eq!(
        fixture.state().keyboard_leds(),
        Leds {
            caps: true,
            num: true,
            scroll: false,
        }
    );
    fixture.key_combo(&[KEY_CAPSLOCK]);
    fixture.key_combo(&[KEY_NUMLOCK]);
    assert_eq!(fixture.state().keyboard_leds(), Leds::default());
}

#[test]
fn the_pointer_leaving_lets_its_buttons_go() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    let window = fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    fixture.pointer_at(10.0, 10.0);
    fixture.button(BTN_LEFT, true);

    fixture.inject(InputEvent::PointerLeft);
    fixture.roundtrip(&mut client).expect("a roundtrip");

    assert_eq!(
        pointer(client.seat_events()),
        [
            SeatEvent::PointerEnter {
                surface: Some(window),
                x: 10.0,
                y: 10.0
            },
            button(true),
            button(false),
            SeatEvent::PointerLeave {
                surface: Some(window)
            },
        ]
    );
}

#[test]
fn a_scroll_reaches_the_surface_under_the_pointer() {
    use smithay::backend::input::AxisRelativeDirection::{Identical, Inverted};
    use wayland_client::protocol::wl_pointer::{Axis, AxisRelativeDirection};
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect_with_seat_version(9).expect("a client");
    fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    fixture.pointer_at(10.0, 10.0);

    fixture.inject(InputEvent::PointerAxis(AxisFrame {
        source: AxisSource::Wheel,
        relative_direction: [Identical, Inverted],
        value: [-7.5, 15.0],
        v120: [-60, 120],
        stop: [false, false],
        time_us: 5_000,
    }));
    fixture.roundtrip(&mut client).expect("a roundtrip");

    for (axis, direction, value, v120) in [
        (
            Axis::HorizontalScroll,
            AxisRelativeDirection::Identical,
            -7.5,
            -60,
        ),
        (
            Axis::VerticalScroll,
            AxisRelativeDirection::Inverted,
            15.0,
            120,
        ),
    ] {
        assert!(
            client
                .seat_events()
                .contains(&SeatEvent::AxisValue120(axis, v120))
        );
        assert!(
            client.seat_events().windows(2).any(|pair| pair
                == [
                    SeatEvent::AxisRelativeDirection(axis, direction),
                    SeatEvent::Axis {
                        horizontal: axis == Axis::HorizontalScroll,
                        value
                    },
                ]),
            "{:?}",
            client.seat_events()
        );
    }
}

#[test]
fn the_keyboard_follows_the_policys_focus_when_a_window_goes() {
    let (mut fixture, mut client, back, front_window) = two_windows();
    client.take_seat_events();

    client.destroy_toplevel(front_window).expect("destroyed");
    fixture.roundtrip(&mut client).expect("a roundtrip");

    assert_eq!(
        keyboard_focus(client.seat_events()).last(),
        Some(&SeatEvent::KeyboardEnter {
            surface: Some(back),
            keys: Vec::new()
        })
    );
    assert!(client.is_activated(back));
}

/// The policy sees where the pointer is: FloatingPolicy opens a new window on the output
/// under it.
#[test]
fn a_new_window_opens_on_the_output_under_the_pointer() {
    let mut fixture = Fixture::two_outputs().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    fixture.pointer_at(1500.0, 100.0);

    fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");

    let shown = fixture.state().scene_snapshot();
    assert_eq!(shown.windows[0].loc, Point::new(1280.0, 0.0));
}

#[test]
fn virtual_pointer_maps_layout_and_output_and_ignores_missing_targets() {
    use koke_geom::OutputFrame;
    let mut f = Fixture::two_outputs().unwrap();
    let mut c = f.connect().unwrap();
    let desktop = c.virtual_pointer(None).unwrap();
    let left = c.virtual_pointer(Some("fixture-1")).unwrap();
    let id = f.output_id();
    let old = f.state().output_frame(id).unwrap();
    f.change_output_of(
        id,
        OutputFrame::new(
            Point::new(-1280, -100),
            old.mode_size(),
            old.scale(),
            old.transform(),
        )
        .unwrap(),
    );
    desktop.motion_absolute(0, 1, 1, 6, 2);
    f.roundtrip(&mut c).unwrap();
    assert_eq!(f.state().pointer_location(), Point::new(-640.0, 350.0));
    left.motion_absolute(0, 1, 1, 1, 1);
    f.roundtrip(&mut c).unwrap();
    let edge = f.state().pointer_location();
    assert!((-1.0..0.0).contains(&edge.x()) && (699.0..700.0).contains(&edge.y()));
    left.motion_absolute(0, 1, 1, 4, 2);
    left.motion_absolute(0, 1, 1, 0, 2);
    f.roundtrip(&mut c).unwrap();
    assert_eq!(f.state().pointer_location(), Point::new(-960.0, 300.0));
    // x = 320 is in the gap, nearer the left output.
    desktop.motion_absolute(0, 5, 1, 12, 2);
    f.roundtrip(&mut c).unwrap();
    assert!(
        (-1.0..0.0).contains(&f.state().pointer_location().x()),
        "gap clamped to nearest output"
    );
    f.remove_output(id);
    desktop.motion_absolute(0, 1, 1, 2, 2);
    left.motion_absolute(0, 0, 0, 1, 1);
    f.roundtrip(&mut c).unwrap();
    assert_eq!(f.state().pointer_location(), Point::new(1920.0, 400.0));
}

#[test]
fn virtual_pointer_motion_and_axis_frames_reach_the_focused_surface() {
    use wayland_client::protocol::wl_pointer::{Axis, AxisSource};
    let mut f = Fixture::new().unwrap();
    let mut c = f.connect().unwrap();
    f.map_toplevel(&mut c).unwrap();
    let p = c.virtual_pointer(None).unwrap();
    p.motion_absolute(0, 10, 10, 1280, 800);
    p.motion(0, 2.5, -1.0);
    p.axis_source(AxisSource::Wheel);
    p.axis_discrete(0, Axis::VerticalScroll, 15., 1);
    p.axis(0, Axis::HorizontalScroll, -5.);
    f.roundtrip(&mut c).unwrap();
    assert_eq!(f.state().pointer_location(), Point::new(12.5, 9.0));
    assert!(
        !c.take_seat_events()
            .iter()
            .any(|e| matches!(e, SeatEvent::Axis { .. }))
    );
    p.frame();
    p.axis_source(AxisSource::Finger);
    p.axis_stop(0, Axis::VerticalScroll);
    p.frame();
    f.roundtrip(&mut c).unwrap();
    for meta in [
        SeatEvent::AxisSource(AxisSource::Wheel),
        SeatEvent::AxisDiscrete(Axis::VerticalScroll, 1),
        SeatEvent::AxisSource(AxisSource::Finger),
        SeatEvent::AxisStop(Axis::VerticalScroll),
    ] {
        assert!(
            c.seat_events().contains(&meta),
            "{meta:?} in {:?}",
            c.seat_events()
        );
    }
    for (horizontal, value) in [(true, -5.), (false, 15.)] {
        assert!(
            c.seat_events()
                .contains(&SeatEvent::Axis { horizontal, value })
        );
    }
}

#[test]
fn virtual_pointer_holds_are_independent_and_disconnect_releases_only_its_buttons() {
    use crate::app::census_keys::VIRTUAL_POINTERS;
    use wayland_client::protocol::wl_pointer::ButtonState::{Pressed, Released};
    let mut f = Fixture::new().unwrap();
    let mut app = f.connect().unwrap();
    f.map_toplevel(&mut app).unwrap();
    f.pointer_at(10., 10.);
    let mut c = f.connect().unwrap();
    let p = c.virtual_pointer(None).unwrap();
    f.button(BTN_LEFT, true);
    p.button(0, BTN_LEFT, Pressed);
    p.button(0, BTN_LEFT, Pressed);
    f.roundtrip(&mut c).unwrap();
    assert_eq!(f.census().count(VIRTUAL_POINTERS), 1);
    f.button(BTN_LEFT, false);
    assert_eq!(f.state().input.buttons(), &[BTN_LEFT]);
    p.button(0, BTN_LEFT, Released);
    f.roundtrip(&mut c).unwrap();
    assert!(f.state().input.buttons().is_empty());
    f.button(BTN_LEFT, true);
    p.button(0, BTN_LEFT, Pressed);
    p.button(0, BTN_RIGHT, Pressed);
    f.roundtrip(&mut c).unwrap();
    f.disconnect(c).unwrap();
    assert_eq!(f.census().count(VIRTUAL_POINTERS), 0);
    assert_eq!(f.state().input.buttons(), &[BTN_LEFT]);
    f.button(BTN_LEFT, false);
    f.roundtrip(&mut app).unwrap();
    let events: Vec<_> = app
        .take_seat_events()
        .into_iter()
        .filter(|e| matches!(e, SeatEvent::Button { .. }))
        .collect();
    assert_eq!(
        events,
        [
            button(true),
            button(false),
            button(true),
            SeatEvent::Button {
                button: BTN_RIGHT,
                pressed: true
            },
            SeatEvent::Button {
                button: BTN_RIGHT,
                pressed: false
            },
            button(false)
        ]
    );
}

#[test]
fn remote_keyboard_routes_policy_but_never_emergency_combinations() {
    let (mut f, mut app, _, window) = two_windows();
    let mut remote = f.connect().unwrap();
    remote.start_virtual_keyboard().unwrap();
    for k in [KEY_LEFTCTRL, KEY_LEFTALT, KEY_F1] {
        remote.virtual_key(k, true).unwrap();
    }
    remote.virtual_key(KEY_F1, false).unwrap();
    f.roundtrip(&mut remote).unwrap();
    f.key_combo(&[KEY_F1]);
    assert!(f.backend().vt_switches.is_empty());
    for k in [KEY_LEFTCTRL, KEY_LEFTALT] {
        remote.virtual_key(k, false).unwrap();
    }
    remote.virtual_key(KEY_LEFTSHIFT, true).unwrap();
    f.roundtrip(&mut remote).unwrap();
    f.key_combo(&[KEY_LEFTCTRL, KEY_LEFTALT, KEY_F1]);
    assert_eq!(
        f.backend().vt_switches,
        [1],
        "remote Shift cannot block a physical emergency"
    );
    remote.virtual_key(KEY_LEFTSHIFT, false).unwrap();
    remote.virtual_key(KEY_LEFTMETA, true).unwrap();
    remote.virtual_key(KEY_Q, true).unwrap();
    f.roundtrip(&mut remote).unwrap();
    f.disconnect(remote).unwrap();
    f.roundtrip(&mut app).unwrap();
    assert!(app.close_requested(window));
    assert!(!app.keys().iter().any(|(key, _)| *key == KEY_Q));
    assert!(f.state().seat.keyboard.pressed_keys().is_empty());
}

#[test]
fn virtual_pointers_share_a_button_across_explicit_destruction() {
    use wayland_client::protocol::wl_pointer::ButtonState::Pressed;
    let mut f = Fixture::new().unwrap();
    let mut c = f.connect().unwrap();
    let a = c.virtual_pointer(None).unwrap();
    let b = c.virtual_pointer(None).unwrap();
    a.button(0, BTN_LEFT, Pressed);
    b.button(0, BTN_LEFT, Pressed);
    a.destroy();
    f.roundtrip(&mut c).unwrap();
    assert_eq!(f.state().input.buttons(), &[BTN_LEFT]);
    b.destroy();
    f.roundtrip(&mut c).unwrap();
    assert!(f.state().input.buttons().is_empty());
}

#[test]
fn remote_keyboard_does_not_release_a_physical_key_or_replay_queued_presses() {
    let mut f = Fixture::new().unwrap();
    let mut app = f.connect().unwrap();
    f.map_toplevel(&mut app).unwrap();
    let mut c = f.connect().unwrap();
    c.start_virtual_keyboard().unwrap();
    c.virtual_key(KEY_A, true).unwrap();
    f.roundtrip(&mut c).unwrap();
    f.key(KEY_A, true);
    let awaited = f.state_mut().policy.pretend_awaiting();
    c.virtual_key(KEY_B, true).unwrap();
    f.roundtrip(&mut c).unwrap();
    f.disconnect(c).unwrap();
    f.state_mut().policy.pretend_answered(awaited);
    super::release_held(f.state_mut());
    f.roundtrip(&mut app).unwrap();
    assert_eq!(app.keys(), [(KEY_A, true)]);
    f.key(KEY_A, false);
    f.roundtrip(&mut app).unwrap();
    assert_eq!(app.keys(), [(KEY_A, true), (KEY_A, false)]);
}

#[test]
fn remote_held_trigger_cannot_block_a_physical_emergency() {
    for waiting in [false, true] {
        let (mut f, mut app, _, _) = two_windows();
        let mut remote = f.connect().unwrap();
        remote.start_virtual_keyboard().unwrap();
        remote.virtual_key(KEY_F1, true).unwrap();
        f.roundtrip(&mut remote).unwrap();

        let awaited = waiting.then(|| f.state_mut().policy.pretend_awaiting());
        f.key_combo(&[KEY_LEFTCTRL, KEY_LEFTALT, KEY_F1]);
        assert_eq!(f.backend().vt_switches, [1], "immediate, waiting={waiting}");
        if let Some(awaited) = awaited {
            f.state_mut().policy.pretend_answered(awaited);
            super::release_held(f.state_mut());
        }
        f.roundtrip(&mut app).unwrap();
        assert_eq!(
            app.keys()
                .into_iter()
                .filter(|(k, _)| *k == KEY_F1)
                .collect::<Vec<_>>(),
            [(KEY_F1, true)]
        );
        f.disconnect(remote).unwrap();
        f.roundtrip(&mut app).unwrap();
        let f1: Vec<_> = app
            .keys()
            .into_iter()
            .filter(|(k, _)| *k == KEY_F1)
            .collect();
        assert_eq!(f1, [(KEY_F1, true), (KEY_F1, false)]);
        assert_eq!(f.backend().vt_switches, [1], "no repeat on release");
    }
}

#[test]
fn remote_and_physical_keys_share_unlocked_binding_modifiers() {
    for remote_modifier in [true, false] {
        let (mut f, mut app, _, window) = two_windows();
        let mut remote = f.connect().unwrap();
        remote.start_virtual_keyboard().unwrap();
        if remote_modifier {
            remote.virtual_key(KEY_LEFTMETA, true).unwrap();
            f.roundtrip(&mut remote).unwrap();
            f.key_combo(&[KEY_Q]);
            remote.virtual_key(KEY_LEFTMETA, false).unwrap();
            f.roundtrip(&mut remote).unwrap();
        } else {
            f.key(KEY_LEFTMETA, true);
            remote.virtual_key(KEY_Q, true).unwrap();
            remote.virtual_key(KEY_Q, false).unwrap();
            f.roundtrip(&mut remote).unwrap();
            f.key(KEY_LEFTMETA, false);
        }
        f.roundtrip(&mut app).unwrap();
        assert!(
            app.close_requested(window),
            "remote modifier={remote_modifier}"
        );
        assert!(!app.keys().iter().any(|(key, _)| *key == KEY_Q));
    }
}

#[test]
fn agent_reclaim_requires_physical_modifiers_even_under_inhibit_and_policy_wait() {
    const F12: u32 = 88;
    let (mut f, mut app, _, top) = two_windows();
    agent_request(&mut f, crate::app::agent::Scope::Desktop);
    app.inhibit_shortcuts(top).unwrap();
    f.roundtrip(&mut app).unwrap();
    let mut remote = f.connect().unwrap();
    remote.start_virtual_keyboard().unwrap();
    remote.virtual_key(KEY_LEFTMETA, true).unwrap();
    f.roundtrip(&mut remote).unwrap();
    f.key_combo(&[KEY_LEFTSHIFT, F12]);
    assert!(f.state().agent_panel().pending.is_some());
    f.roundtrip(&mut app).unwrap();
    assert!(app.keys().contains(&(F12, true)));
    app.take_seat_events();

    remote.virtual_key(KEY_LEFTCTRL, true).unwrap();
    f.roundtrip(&mut remote).unwrap();
    let awaited = f.state_mut().policy.pretend_awaiting();
    f.key_combo(&[KEY_LEFTMETA, KEY_LEFTSHIFT, F12]);
    assert!(f.state().agent_panel().pending.is_none());
    f.state_mut().policy.pretend_answered(awaited);
    super::release_held(f.state_mut());
    f.roundtrip(&mut app).unwrap();
    assert!(!app.keys().iter().any(|&(key, _)| key == F12));
    f.disconnect(remote).unwrap();
    assert!(!f.state().agent_input_busy());
}

#[test]
fn agent_busy_includes_queued_input_and_each_button_source() {
    use wayland_client::protocol::wl_pointer::ButtonState::Pressed;
    let mut f = Fixture::new().unwrap();
    let mut remote = f.connect().unwrap();
    let p = remote.virtual_pointer(None).unwrap();
    let awaited = f.state_mut().policy.pretend_awaiting();
    f.key(KEY_A, true);
    assert!(f.state().agent_input_busy());
    f.key(KEY_A, false);
    assert!(f.state().agent_input_busy());
    f.state_mut().policy.pretend_answered(awaited);
    super::release_held(f.state_mut());
    assert!(!f.state().agent_input_busy());
    f.button(BTN_LEFT, true);
    p.button(0, BTN_LEFT, Pressed);
    f.roundtrip(&mut remote).unwrap();
    f.button(BTN_LEFT, false);
    assert!(f.state().agent_input_busy());
    f.disconnect(remote).unwrap();
    assert!(!f.state().agent_input_busy());
}

#[test]
fn agent_ui_coordinates_ignore_virtual_motion_even_when_the_policy_queues_it() {
    let mut f = Fixture::new().unwrap();
    let mut remote = f.connect().unwrap();
    let p = remote.virtual_pointer(None).unwrap();
    f.pointer_at(55., 66.);
    let awaited = f.state_mut().policy.pretend_awaiting();
    p.motion_absolute(0, 300, 30, 1280, 800);
    p.motion(0, 90., 0.);
    f.roundtrip(&mut remote).unwrap();
    f.pointer_by(1., 2.);
    f.state_mut().policy.pretend_answered(awaited);
    super::release_held(f.state_mut());
    assert_eq!(f.state().pointer_location(), Point::new(391., 32.));
    assert_eq!(f.state().input.control.physical, Some(Point::new(56., 68.)));
    assert!(!f.state().physical_pointer_here());
    f.pointer_at(10., 20.);
    assert!(f.state().physical_pointer_here());
}

/// The user's hand did not put the pointer where a program that had the input left it: a
/// click there answers no agent.
#[test]
fn agent_consent_is_not_where_a_capture_gave_the_pointer_back() {
    use crate::app::agent::{Decision, Scope};
    let (mut f, _app, _, _) = two_windows();
    agent_request(&mut f, Scope::Desktop);
    let allow = control_at(&f, Decision::Allow);
    let _clock = after_consent_delay(&f);
    f.pointer_at(100., 100.);
    f.state_mut().warp_after_capture(allow);
    assert_eq!(f.state().pointer_location(), allow);
    for pressed in [true, false] {
        f.button(BTN_LEFT, pressed);
    }
    assert!(!f.state().agent_desktop());
    f.pointer_by(1., 0.);
    let moved = Point::new(allow.x() + 1., allow.y());
    assert_eq!(f.state().pointer_location(), moved, "on from there");
    for pressed in [true, false] {
        f.button(BTN_LEFT, pressed);
    }
    assert!(f.state().agent_desktop());
}

/// A point of the control on screen that decides `decision`.
fn control_at(f: &Fixture, decision: crate::app::agent::Decision) -> Point<f64, GlobalLogical> {
    let points = (0..200).flat_map(|y| (0..320).map(move |x| (x, y)));
    points
        .map(|(x, y)| Point::new(f64::from(x) * 4. + 1., f64::from(y) * 4. + 1.))
        .find(|&at| (f.state().agent_button_at(at)).is_some_and(|(_, d)| d == decision))
        .unwrap_or_else(|| panic!("no control for {decision:?}"))
}

fn show_controls(f: &mut Fixture) {
    let id = f.output_id();
    let state = f.state_mut();
    assert!(!state.agent_panels(id).is_empty());
    let frame = crate::output::FrameId(state.agent_revision());
    state.agent_submitted(id, frame);
    state.agent_shown(id, frame);
    assert!(state.agent_visible(id));
}

fn agent_request(f: &mut Fixture, scope: crate::app::agent::Scope) {
    let peer = f.state_mut().agent_connect(200).unwrap();
    f.state_mut().agent_propose(peer, scope).unwrap();
    show_controls(f);
}

#[test]
fn agent_move_repeated_physical_drags_preserve_the_grant_and_hide_input() {
    use crate::app::agent::{Decision, Scope};
    let (mut f, mut app, _, _) = two_windows();
    let id = front(&f);
    agent_request(&mut f, Scope::Window(id));
    let rev = f.state().agent_revision();
    f.state_mut().agent_decide(rev, Decision::Allow);
    show_controls(&mut f);
    f.pointer_at(60., 66.);
    f.roundtrip(&mut app).unwrap();
    app.take_seat_events();
    for n in [1., 2.] {
        f.key(KEY_LEFTMETA, true);
        f.button(BTN_LEFT, true);
        assert!(f.state().interactive.is_active());
        f.key(KEY_LEFTMETA, false);
        f.pointer_by(150., 100.);
        f.button(BTN_LEFT, false);
        assert_eq!(
            f.state().windows.rect(id).unwrap().origin(),
            Point::new(32. + n * 150., 32. + n * 100.)
        );
        assert!(f.state().agent_blocked(id));
        assert!(!f.state().agent_input_busy());
        assert!(f.state().seat.keyboard.current_focus().is_none());
    }
    f.button(BTN_LEFT, true);
    f.pointer_by(4., 2.);
    f.button(BTN_LEFT, false);
    assert_eq!(
        f.state().windows.rect(id).unwrap().origin(),
        Point::new(332., 232.)
    );
    f.roundtrip(&mut app).unwrap();
    assert!(pointer(app.seat_events()).is_empty());
    assert!(app.keys().is_empty());
}

#[test]
fn agent_move_ignores_virtual_modifiers_buttons_and_motion() {
    use crate::app::agent::{Decision, Scope};
    use wayland_client::protocol::wl_pointer::ButtonState::{Pressed, Released};
    let (mut f, _app, _, _) = two_windows();
    let id = front(&f);
    agent_request(&mut f, Scope::Window(id));
    let rev = f.state().agent_revision();
    f.state_mut().agent_decide(rev, Decision::Allow);
    show_controls(&mut f);
    f.pointer_at(60., 66.);
    let mut remote = f.connect().unwrap();
    remote.start_virtual_keyboard().unwrap();
    let p = remote.virtual_pointer(None).unwrap();
    remote.virtual_key(KEY_LEFTMETA, true).unwrap();
    f.roundtrip(&mut remote).unwrap();
    f.button(BTN_LEFT, true);
    assert!(!f.state().interactive.is_active());
    f.button(BTN_LEFT, false);
    remote.virtual_key(KEY_LEFTMETA, false).unwrap();
    f.roundtrip(&mut remote).unwrap();
    f.key(KEY_LEFTMETA, true);
    p.button(0, BTN_LEFT, Pressed);
    f.roundtrip(&mut remote).unwrap();
    assert!(!f.state().interactive.is_active());
    f.button(BTN_RIGHT, true);
    assert!(!f.state().interactive.is_active());
    f.button(BTN_RIGHT, false);
    f.button(BTN_LEFT, true);
    assert!(f.state().interactive.is_active());
    p.motion(0, 80., 20.);
    p.button(0, BTN_LEFT, Released);
    p.button(0, BTN_LEFT, Pressed);
    f.roundtrip(&mut remote).unwrap();
    assert_eq!(f.state().pointer_location(), Point::new(60., 66.));
    f.pointer_by(100., 80.);
    f.button(BTN_LEFT, false);
    assert!(!f.state().interactive.is_active());
    p.button(0, BTN_LEFT, Released);
    f.roundtrip(&mut remote).unwrap();
    f.key(KEY_LEFTMETA, false);
    assert!(!f.state().agent_input_busy());
    assert_eq!(
        f.state().windows.rect(id).unwrap().origin(),
        Point::new(132., 112.)
    );
}

#[test]
fn agent_move_lock_cancels_the_physical_press_before_repointing() {
    use crate::app::agent::{Decision, Scope};
    let (mut f, _app, _, _) = two_windows();
    let id = front(&f);
    agent_request(&mut f, Scope::Window(id));
    let rev = f.state().agent_revision();
    f.state_mut().agent_decide(rev, Decision::Allow);
    f.pointer_at(60., 66.);
    f.key(KEY_LEFTMETA, true);
    f.button(BTN_LEFT, true);
    f.key(KEY_LEFTMETA, false);
    assert!(f.state().interactive.is_active());
    let mut locker = f.connect().unwrap();
    locker.lock_session().unwrap();
    f.roundtrip(&mut locker).unwrap();
    assert!(f.state().session_locked());
    assert!(!f.state().agent_input_busy());
    assert!(!f.state().agent_blocked(id));
    f.button(BTN_LEFT, false);
    assert!(!f.state().agent_input_busy());
}

#[test]
fn agent_move_queued_release_preserves_the_next_click_on_another_window() {
    use crate::app::agent::{Decision, Scope};
    let (mut f, mut app, _, _) = two_windows();
    let id = front(&f);
    agent_request(&mut f, Scope::Window(id));
    let rev = f.state().agent_revision();
    f.state_mut().agent_decide(rev, Decision::Allow);
    f.pointer_at(60., 66.);
    f.key(KEY_LEFTMETA, true);
    f.button(BTN_LEFT, true);
    f.key(KEY_LEFTMETA, false);
    assert!(f.state().interactive.is_active());
    let awaited = f.state_mut().policy.pretend_awaiting();
    f.button(BTN_LEFT, false);
    f.click(10., 10.);
    f.state_mut().policy.pretend_answered(awaited);
    super::release_held(f.state_mut());
    f.roundtrip(&mut app).unwrap();
    assert!(pointer(app.seat_events()).contains(&button(true)));
    assert!(pointer(app.seat_events()).contains(&button(false)));
    assert!(f.state().agent_blocked(id));
    assert!(!f.state().agent_input_busy());
}

#[test]
fn agent_move_badge_body_drags_but_the_take_button_reclaims() {
    use crate::app::agent::{Decision, Scope};
    use crate::testkit::client::ShmContents;
    use smithay::input::pointer::{CursorIcon, CursorImageStatus};
    let (mut f, mut app, _, top) = two_windows();
    app.attach_shm(
        top,
        ShmContents::SizedPattern {
            width: 480,
            height: 320,
        },
    )
    .unwrap();
    f.roundtrip(&mut app).unwrap();
    let id = front(&f);
    let start = f.state().windows.rect(id).unwrap().origin();
    agent_request(&mut f, Scope::Window(id));
    let rev = f.state().agent_revision();
    f.state_mut().agent_decide(rev, Decision::Allow);
    show_controls(&mut f);
    let take = Decision::Take(f.state().agent_panel().active[0].id);
    let badge = Point::new(start.x() + 40., start.y() + 24.);
    assert!(f.state().agent_panel_at(badge));
    assert!(f.state().agent_button_at(badge).is_none());
    f.pointer_at(badge.x(), badge.y());
    assert!(matches!(
        f.state().cursor_shown(),
        CursorImageStatus::Named(CursorIcon::Grab)
    ));
    f.button(BTN_LEFT, true);
    assert!(f.state().interactive.is_active());
    assert!(matches!(
        f.state().cursor_shown(),
        CursorImageStatus::Named(CursorIcon::Grabbing)
    ));
    f.pointer_by(100., 80.);
    f.inject(InputEvent::PointerReset);
    assert!(!f.state().agent_input_busy());
    assert_eq!(
        f.state().windows.rect(id).unwrap().origin(),
        Point::new(start.x() + 100., start.y() + 80.)
    );
    assert!(f.state().agent_blocked(id));
    show_controls(&mut f);
    let origin = f.state().windows.rect(id).unwrap().origin();
    let button = (0..460)
        .map(|x| Point::new(origin.x() + f64::from(x), origin.y() + 24.))
        .find(|&at| {
            f.state()
                .agent_button_at(at)
                .is_some_and(|(_, d)| d == take)
        })
        .expect("the badge has a take button");
    f.pointer_at(button.x(), button.y());
    assert!(!matches!(
        f.state().cursor_shown(),
        CursorImageStatus::Named(CursorIcon::Grab)
    ));
    f.button(BTN_LEFT, true);
    assert!(!f.state().interactive.is_active());
    assert!(!f.state().agent_blocked(id));
    f.button(BTN_LEFT, false);
    assert!(!f.state().agent_input_busy());
}

/// The badge is under the pointer where a drag by it ends, and shows its open hand as soon as
/// the frame on screen has it there, though the pointer rests.
#[test]
fn agent_move_by_the_badge_ends_in_the_open_hand() {
    use crate::app::agent::{Decision, Scope};
    use crate::testkit::client::ShmContents;
    use smithay::input::pointer::{CursorIcon, CursorImageStatus};
    for drawn_before_the_release in [true, false] {
        let (mut f, mut app, _, top) = two_windows();
        let contents = ShmContents::SizedPattern {
            width: 480,
            height: 320,
        };
        app.attach_shm(top, contents).unwrap();
        f.roundtrip(&mut app).unwrap();
        let id = front(&f);
        let start = f.state().windows.rect(id).unwrap().origin();
        agent_request(&mut f, Scope::Window(id));
        let rev = f.state().agent_revision();
        f.state_mut().agent_decide(rev, Decision::Allow);
        show_controls(&mut f);
        let shows = |f: &Fixture, icon: CursorIcon| matches!(f.state().cursor_shown(), CursorImageStatus::Named(shown) if shown == icon);
        f.pointer_at(start.x() + 40., start.y() + 24.);
        assert!(shows(&f, CursorIcon::Grab));
        f.button(BTN_LEFT, true);
        // Past the badge as it was before the drag.
        f.pointer_by(30., 200.);
        if drawn_before_the_release {
            show_controls(&mut f);
        }
        assert!(shows(&f, CursorIcon::Grabbing));
        f.button(BTN_LEFT, false);
        assert!(!f.state().interactive.is_active());
        if !drawn_before_the_release {
            assert!(!shows(&f, CursorIcon::Grab), "nothing to hold there yet");
            show_controls(&mut f);
        }
        assert!(
            shows(&f, CursorIcon::Grab),
            "drawn before: {drawn_before_the_release}"
        );
        let away = Rect::from_edges(700., 32., 1180., 352.).unwrap();
        (f.state_mut()).apply_effect(Effect::Wm(WmOp::Place(id, away)));
        assert!(shows(&f, CursorIcon::Grab), "the badge is still on screen");
        show_controls(&mut f);
        assert!(!shows(&f, CursorIcon::Grab));
    }
}

#[test]
fn agent_move_cannot_override_desktop_control() {
    use crate::app::agent::{Decision, Scope};
    let (mut f, _app, _, _) = two_windows();
    let id = front(&f);
    agent_request(&mut f, Scope::Desktop);
    let rev = f.state().agent_revision();
    f.state_mut().agent_decide(rev, Decision::Allow);
    assert!(f.state().agent_desktop());
    f.pointer_at(60., 66.);
    f.key(KEY_LEFTMETA, true);
    f.button(BTN_LEFT, true);
    assert!(!f.state().interactive.is_active());
    f.pointer_by(100., 80.);
    f.button(BTN_LEFT, false);
    f.key(KEY_LEFTMETA, false);
    assert_eq!(
        f.state().windows.rect(id).unwrap().origin(),
        Point::new(32., 32.)
    );
    assert!(f.state().agent_desktop());
}

#[test]
fn agent_window_input_is_covered_without_clickthrough_or_changing_the_stack() {
    let (mut f, mut app, _, _) = two_windows();
    let top = front(&f);
    f.pointer_at(41., 40.);
    agent_request(&mut f, crate::app::agent::Scope::Window(top));
    let rev = f.state().agent_revision();
    f.state_mut()
        .agent_decide(rev, crate::app::agent::Decision::Allow);
    assert!(f.state().agent_blocked(top));
    assert!(f.state().seat.keyboard.current_focus().is_none());
    assert!(f.state().seat.pointer.current_focus().is_none());
    f.roundtrip(&mut app).unwrap();
    app.take_seat_events();
    f.click(42., 42.);
    f.key_combo(&[KEY_A]);
    let mut remote = f.connect().unwrap();
    remote.start_virtual_keyboard().unwrap();
    remote.virtual_key(KEY_B, true).unwrap();
    remote.virtual_key(KEY_B, false).unwrap();
    let p = remote.virtual_pointer(None).unwrap();
    use wayland_client::protocol::wl_pointer::ButtonState::{Pressed, Released};
    p.button(0, BTN_LEFT, Pressed);
    p.button(0, BTN_LEFT, Released);
    f.roundtrip(&mut remote).unwrap();
    f.roundtrip(&mut app).unwrap();
    assert!(pointer(app.seat_events()).is_empty());
    assert!(app.keys().is_empty());
    assert_eq!(front(&f), top);
    f.click(10., 10.);
    f.key_combo(&[KEY_A]);
    f.roundtrip(&mut app).unwrap();
    assert_ne!(front(&f), top);
    assert!(pointer(app.seat_events()).contains(&button(true)));
    assert_eq!(app.keys(), [(KEY_A, true), (KEY_A, false)]);
}

#[test]
fn agent_consent_needs_a_physical_click_and_take_consumes_both_edges() {
    use crate::app::agent::{Decision, Scope};
    use wayland_client::protocol::wl_pointer::ButtonState::{Pressed, Released};
    let (mut f, mut app, _, _) = two_windows();
    agent_request(&mut f, Scope::Desktop);
    let allow = control_at(&f, Decision::Allow);
    let _clock = after_consent_delay(&f);
    f.pointer_at(100., 100.);
    let mut remote = f.connect().unwrap();
    let p = remote.virtual_pointer(None).unwrap();
    p.motion_absolute(0, allow.x() as u32, allow.y() as u32, 1280, 800);
    p.button(0, BTN_LEFT, Pressed);
    p.button(0, BTN_LEFT, Released);
    f.roundtrip(&mut remote).unwrap();
    f.button(BTN_LEFT, true);
    f.button(BTN_LEFT, false);
    assert!(!f.state().agent_desktop());
    f.pointer_by(1., 2.);
    assert_eq!(f.state().pointer_location(), Point::new(101., 102.));
    f.pointer_at(allow.x(), allow.y());
    f.button(BTN_LEFT, true);
    assert!(!f.state().agent_desktop());
    f.button(BTN_LEFT, false);
    assert!(f.state().agent_desktop());
    let output = f.output_id();
    assert!(!f.state_mut().agent_panels(output).is_empty());
    f.click(850., 30.);
    assert!(
        f.state().agent_desktop(),
        "the new panel is not yet visible"
    );
    show_controls(&mut f);
    f.roundtrip(&mut app).unwrap();
    app.take_seat_events();
    f.key(KEY_A, true);
    f.button(BTN_RIGHT, true);
    let grant = f.state().agent_panel().active[0].id;
    let take = control_at(&f, Decision::Take(grant));
    f.pointer_at(take.x(), take.y());
    f.button(BTN_LEFT, true);
    assert!(!f.state().agent_desktop());
    f.pointer_at(42., 42.);
    f.button(BTN_LEFT, false);
    f.button(BTN_RIGHT, false);
    f.key(KEY_A, false);
    f.roundtrip(&mut app).unwrap();
    assert!(
        !app.seat_events()
            .iter()
            .any(|e| matches!(e, SeatEvent::Button { .. } | SeatEvent::Key { .. }))
    );
    assert!(
        !app.seat_events()
            .iter()
            .any(|e| matches!(e,SeatEvent::KeyboardEnter{keys,..} if !keys.is_empty()))
    );
    assert!(!f.state().agent_input_busy());
}

/// A virtual output, which is put before the desk (ADR-051).
fn virtual_output(f: &mut Fixture) -> crate::input::OutputId {
    let mode = crate::app::virtual_outputs::mode(1280, 720, 60).unwrap();
    f.state_mut().want_virtual_output(mode).unwrap();
    *f.follow_virtual_outputs().last().unwrap()
}

/// A program's pointer on a virtual output takes no window along that the user holds: it
/// waits at the edge of the monitors until the button is up (ADR-051).
#[test]
fn a_virtual_pointer_does_not_change_sides_with_a_button_down() {
    let (mut f, mut app, _, _) = two_windows();
    let made = virtual_output(&mut f);
    f.roundtrip(&mut app).unwrap();
    f.roundtrip(&mut app).unwrap();
    let monitor = f.output_id();
    let there = app.virtual_pointer(Some("VIRTUAL-1")).unwrap();
    let mut points = |f: &mut Fixture| {
        there.motion_absolute(1, 50, 50, 100, 100);
        there.frame();
        f.roundtrip(&mut app).unwrap();
        f.state().pointer_output()
    };
    f.pointer_at(20.0, 20.0);
    f.button(BTN_LEFT, true);
    assert_eq!(points(&mut f), Some(monitor));
    f.button(BTN_LEFT, false);
    assert_eq!(points(&mut f), Some(made));
}

/// Nobody at the desk sees a virtual output: a request is asked and answered on the monitors
/// alone, and the frames of one neither confirm a panel nor end the request.
#[test]
fn agent_consent_is_asked_and_given_on_the_monitors_alone() {
    use crate::app::agent::{Decision, Scope};
    let (mut f, _app, _, _) = two_windows();
    let made = virtual_output(&mut f);
    let monitor = f.output_id();
    let peer = f.state_mut().agent_connect(200).unwrap();
    f.state_mut().agent_propose(peer, Scope::Desktop).unwrap();
    let on = |f: &mut Fixture| {
        let state = f.state_mut();
        assert!(state.scene_for(made).scanout_panels.is_empty());
        let frame = crate::output::FrameId(state.agent_revision());
        state.agent_submitted(made, frame);
        state.agent_shown(made, frame);
        assert!(!state.agent_visible(made));
    };
    on(&mut f);
    assert!(f.state().agent_panel().pending.is_some(), "it goes on");
    show_controls(&mut f);
    on(&mut f);
    let _clock = after_consent_delay(&f);
    assert!(f.state().agent_panel().armed, "the monitor shows it");

    let allow = control_at(&f, Decision::Allow);
    for (output, given) in [(made, false), (monitor, true)] {
        f.inject(InputEvent::PointerMotionAbsolute {
            output,
            at: Point::new(allow.x(), allow.y()),
            time_us: 1,
        });
        assert_eq!(f.state().pointer_output(), Some(output));
        for pressed in [true, false] {
            f.button(BTN_LEFT, pressed);
        }
        assert_eq!(f.state().agent_desktop(), given, "{output:?}");
    }
    on(&mut f);
    show_controls(&mut f);
    on(&mut f);
    assert!(f.state().agent_desktop(), "it goes on with a share");
}

/// With no monitor there is nobody to ask.
#[test]
fn agent_consent_is_not_given_without_a_monitor() {
    use crate::app::agent::Scope;
    let (mut f, _app, _, _) = two_windows();
    virtual_output(&mut f);
    let monitor = f.output_id();
    assert!(f.state_mut().remove_output(monitor));
    f.follow_virtual_outputs();
    let peer = f.state_mut().agent_connect(200).unwrap();
    assert!(f.state_mut().agent_propose(peer, Scope::Desktop).is_err());
    assert!(f.state().agent_panel().pending.is_none());
}

#[test]
fn agent_desktop_reclaim_during_a_policy_wait_does_not_replay_keys_or_resets() {
    use crate::app::agent::{Decision, Scope};
    let (mut f, mut app, _, _) = two_windows();
    agent_request(&mut f, Scope::Desktop);
    let _clock = after_consent_delay(&f);
    let allow = control_at(&f, Decision::Allow);
    f.click(allow.x(), allow.y());
    assert!(f.state().agent_desktop());
    f.roundtrip(&mut app).unwrap();
    app.take_seat_events();
    f.key_combo(&[
        KEY_LEFTMETA,
        KEY_LEFTSHIFT,
        crate::testkit::input_codes::KEY_ESC,
    ]);
    assert_eq!(f.backend().programs, [vec![String::from("swaylock")]]);
    f.key_combo(&[KEY_LEFTCTRL, KEY_LEFTALT, KEY_F1]);
    assert_eq!(f.backend().vt_switches, [1]);
    f.inject(InputEvent::KeyboardReset {
        held: vec![code(KEY_A)],
    });
    let awaited = f.state_mut().policy.pretend_awaiting();
    f.key(KEY_B, true);
    f.key_combo(&[KEY_LEFTMETA, KEY_LEFTSHIFT, 88]);
    assert!(!f.state().agent_desktop());
    f.key(KEY_A, false);
    f.key(KEY_B, false);
    f.state_mut().policy.pretend_answered(awaited);
    super::release_held(f.state_mut());
    f.roundtrip(&mut app).unwrap();
    assert!(
        !app.seat_events()
            .iter()
            .any(|e| matches!(e,SeatEvent::KeyboardEnter{keys,..} if !keys.is_empty()))
    );
    assert!(app.keys().is_empty());
    assert!(!f.state().agent_input_busy());
}

#[test]
fn agent_reclaim_only_overrides_custom_shortcuts_while_controls_are_present() {
    let mut f = Fixture::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    write_config(
        dir.path(),
        "[bindings]\n\"Mod+Shift+F12\" = { spawn = [\"custom\"] }\n",
    );
    f.state_mut()
        .start_config(Some(dir.path().to_owned()), ModContext::Tty);
    let chord = [KEY_LEFTMETA, KEY_LEFTSHIFT, 88];
    f.key_combo(&chord);
    assert_eq!(f.backend().programs, [vec![String::from("custom")]]);
    agent_request(&mut f, crate::app::agent::Scope::Desktop);
    f.key_combo(&chord);
    assert!(f.state().agent_panel().pending.is_none());
    assert_eq!(f.backend().programs.len(), 1);
    assert!(f.state().agent_panel().notice.is_some());
    f.key_combo(&chord);
    assert_eq!(f.backend().programs.len(), 2);
}

#[test]
fn agent_prompt_cannot_take_a_click_queued_for_a_client() {
    use crate::app::agent::{Decision, Scope};
    let (mut f, mut app, _, _) = two_windows();
    f.pointer_at(40., 40.);
    let awaited = f.state_mut().policy.pretend_awaiting();
    f.button(BTN_LEFT, true);
    f.button(BTN_LEFT, false);
    agent_request(&mut f, Scope::Desktop);
    let (allow, deny) = (
        control_at(&f, Decision::Allow),
        control_at(&f, Decision::Deny),
    );
    f.pointer_at(allow.x(), allow.y());
    f.button(BTN_LEFT, true);
    f.button(BTN_LEFT, false);
    assert!(!f.state().agent_desktop());
    f.state_mut().policy.pretend_answered(awaited);
    super::release_held(f.state_mut());
    assert!(!f.state().agent_desktop());
    assert!(!f.state().agent_input_busy());
    f.roundtrip(&mut app).unwrap();
    let buttons: Vec<_> = pointer(app.seat_events())
        .into_iter()
        .filter(|ev| matches!(ev, SeatEvent::Button { .. }))
        .collect();
    assert_eq!(
        buttons,
        [button(true), button(false)],
        "only the first click at its original location"
    );
    f.click(deny.x(), deny.y());
    assert!(f.state().agent_panel().pending.is_none());
}

#[test]
fn agent_window_cannot_be_moved_or_resized_with_a_siblings_press() {
    use crate::app::agent::{Decision, Scope};
    use crate::testkit::client::ResizeEdge;

    let (mut f, mut app, back, top) = two_windows();
    let id = front(&f);
    agent_request(&mut f, Scope::Window(id));
    let rev = f.state().agent_revision();
    f.state_mut().agent_decide(rev, Decision::Allow);
    assert!(f.state().agent_blocked(id));

    f.pointer_at(10., 10.);
    f.button(BTN_LEFT, true);
    f.roundtrip(&mut app).unwrap();
    app.request_move(top).unwrap();
    app.request_resize(top, ResizeEdge::BottomRight).unwrap();
    f.roundtrip(&mut app).unwrap();
    assert!(!f.state().interactive.is_active());
    app.request_move(back).unwrap();
    f.roundtrip(&mut app).unwrap();
    assert!(f.state().interactive.is_active());
    f.button(BTN_LEFT, false);
}

fn after_consent_delay(f: &Fixture) -> crate::app::clock::pinned::Pin {
    use koke_time::Clock;
    crate::app::clock::pinned::Pin::at(
        f.state()
            .clock
            .now()
            .checked_add(std::time::Duration::from_secs(1))
            .unwrap(),
    )
}

#[test]
fn an_early_press_cannot_approve_and_denial_survives_reconnection() {
    use crate::app::agent::{Decision, Scope};
    let mut f = Fixture::new().unwrap();
    let pin = crate::app::clock::pinned::Pin::at(koke_time::MonoTime::ORIGIN);
    agent_request(&mut f, Scope::Desktop);
    let (allow, deny) = (
        control_at(&f, Decision::Allow),
        control_at(&f, Decision::Deny),
    );
    f.pointer_at(allow.x(), allow.y());
    f.button(BTN_LEFT, true);
    pin.set(koke_time::MonoTime::from_since_origin(
        std::time::Duration::from_secs(1),
    ));
    f.button(BTN_LEFT, false);
    assert!(!f.state().agent_desktop());
    f.click(deny.x(), deny.y());
    assert!(f.state().agent_panel().pending.is_none());
    let s = f.state_mut();
    let peer = s.agent_connect(99).unwrap();
    assert!(s.agent_propose(peer, Scope::Desktop).is_err());
    pin.set(koke_time::MonoTime::from_since_origin(
        std::time::Duration::from_secs(4),
    ));
    s.agent_propose(peer, Scope::Desktop).unwrap();
}

/// The panel is on screen with a request for the desktop, at the origin of the pinned clock.
fn prompted() -> (Fixture, crate::app::clock::pinned::Pin) {
    let mut f = Fixture::new().unwrap();
    let pin = crate::app::clock::pinned::Pin::at(at_ms(0));
    agent_request(&mut f, crate::app::agent::Scope::Desktop);
    (f, pin)
}

fn at_ms(ms: u64) -> koke_time::MonoTime {
    koke_time::MonoTime::from_since_origin(std::time::Duration::from_millis(ms))
}

/// What a loop iteration asks the outputs to draw for the panel's looks.
fn looked(f: &mut Fixture) -> crate::app::redraw::DamageCauses {
    let s = f.state_mut();
    s.take_redraw();
    s.agent_tick();
    s.agent_follow_face();
    s.take_redraw().causes()
}

#[test]
fn agent_hover_and_press_follow_only_the_physical_pointer() {
    use crate::app::agent::{Cue, Decision};
    let (mut f, pin) = prompted();
    let output = f.output_id();
    let (allow, deny) = (
        control_at(&f, Decision::Allow),
        control_at(&f, Decision::Deny),
    );
    let cue = |decision, pressed| Some(Cue { decision, pressed });
    f.pointer_at(allow.x(), allow.y());
    assert_eq!(f.state().agent_cue(output), None, "not armed");
    pin.set(at_ms(1000));
    assert_eq!(f.state().agent_cue(output), cue(Decision::Allow, false));

    f.pointer_at(10., 700.);
    let mut remote = f.connect().unwrap();
    let p = remote.virtual_pointer(None).unwrap();
    p.motion_absolute(0, deny.x() as u32, deny.y() as u32, 1280, 800);
    f.roundtrip(&mut remote).unwrap();
    assert_eq!(f.state().agent_cue(output), None);

    f.pointer_at(deny.x(), deny.y());
    assert_eq!(f.state().agent_cue(output), cue(Decision::Deny, false));
    f.inject(InputEvent::PointerLeft);
    assert_eq!(f.state().agent_cue(output), None);

    f.pointer_at(allow.x(), allow.y());
    f.button(BTN_LEFT, true);
    assert_eq!(f.state().agent_cue(output), cue(Decision::Allow, true));
    f.pointer_at(10., 700.);
    assert_eq!(f.state().agent_cue(output), None);
    f.pointer_at(allow.x(), allow.y());
    assert_eq!(f.state().agent_cue(output), cue(Decision::Allow, true));
    f.button(BTN_LEFT, false);
    assert!(f.state().agent_desktop());
    assert_eq!(f.state().agent_cue(output), None);
}

#[test]
fn agent_looks_ask_for_one_scanout_redraw_per_change() {
    use crate::app::agent::Decision;
    use crate::app::redraw::{DamageCause, DamageCauses};
    let scanout = DamageCauses::from([DamageCause::Scanout]);
    let nothing = DamageCauses::default();
    let (mut f, pin) = prompted();
    let allow = control_at(&f, Decision::Allow);
    let output = f.output_id();
    let revision = f.state().agent_revision();
    looked(&mut f);
    assert_eq!(looked(&mut f), nothing);
    pin.set(at_ms(600));
    assert_eq!(looked(&mut f), scanout, "Allow is armed");
    pin.set(at_ms(900));
    assert_eq!(looked(&mut f), nothing);
    pin.set(at_ms(1000));
    assert_eq!(looked(&mut f), scanout, "29 seconds left");
    assert_eq!(looked(&mut f), nothing, "also if no output drew it");
    f.pointer_at(allow.x(), allow.y());
    assert_eq!(looked(&mut f), scanout, "hovered");
    f.pointer_by(1., 0.);
    assert_eq!(looked(&mut f), nothing, "still the same button");
    f.button(BTN_LEFT, true);
    assert_eq!(looked(&mut f), scanout, "pressed");
    pin.set(at_ms(2000));
    assert_eq!(looked(&mut f), scanout, "28 seconds left");
    assert_eq!(f.state().agent_revision(), revision);
    assert!(f.state().agent_visible(output) && f.state().agent_allow_armed());
    f.button(BTN_LEFT, false);
    assert!(f.state().agent_desktop(), "a press outlives a second");
}

#[test]
fn a_prompt_that_ran_out_is_never_approved_by_the_frame_still_on_screen() {
    let (mut f, pin) = prompted();
    let allow = control_at(&f, crate::app::agent::Decision::Allow);
    pin.set(at_ms(29_999));
    f.pointer_at(allow.x(), allow.y());
    f.button(BTN_LEFT, true);
    pin.set(at_ms(30_000));
    f.button(BTN_LEFT, false);
    assert!(!f.state().agent_desktop());
    assert!(f.state().agent_panel().pending.is_none());
}

#[test]
fn consent_buttons_that_moved_cancel_the_press_and_arm_anew() {
    let (mut f, pin) = prompted();
    let allow = control_at(&f, crate::app::agent::Decision::Allow);
    pin.set(at_ms(1000));
    f.pointer_at(allow.x(), allow.y());
    f.button(BTN_LEFT, true);
    f.state_mut().agent_consent_moved();
    f.button(BTN_LEFT, false);
    f.click(allow.x(), allow.y());
    pin.set(at_ms(1499));
    f.click(allow.x(), allow.y());
    assert!(!f.state().agent_desktop());
    pin.set(at_ms(1500));
    f.click(allow.x(), allow.y());
    assert!(f.state().agent_desktop());
}

#[test]
fn control_can_be_taken_back_from_a_frame_the_panel_outgrew() {
    use crate::app::agent::{Decision, Scope};
    let (mut f, _pin) = prompted();
    let revision = f.state().agent_revision();
    f.state_mut().agent_decide(revision, Decision::Allow);
    show_controls(&mut f);
    let grant = f.state().agent_panel().active[0].id;
    let take = control_at(&f, Decision::Take(grant));
    let output = f.output_id();
    let s = f.state_mut();
    let next = s.agent_connect(201).unwrap();
    s.agent_propose(next, Scope::Desktop).unwrap();
    assert!(s.agent_desktop() && !s.agent_visible(output));
    f.pointer_at(take.x(), take.y());
    f.button(BTN_LEFT, true);
    assert!(!f.state().agent_desktop());
    f.button(BTN_LEFT, false);
}

#[test]
fn a_deferred_motion_never_clicks_the_old_deny_button() {
    let (mut f, mut app, _, _) = two_windows();
    agent_request(&mut f, crate::app::agent::Scope::Desktop);
    let deny = control_at(&f, crate::app::agent::Decision::Deny);
    f.pointer_at(deny.x(), deny.y());
    let awaited = f.state_mut().policy.pretend_awaiting();
    f.key(KEY_A, true);
    f.key(KEY_A, false);
    f.click(40., 40.);
    assert!(f.state().agent_panel().pending.is_some());
    f.state_mut().policy.pretend_answered(awaited);
    super::release_held(f.state_mut());
    f.roundtrip(&mut app).unwrap();
    assert!(f.state().agent_panel().pending.is_some());
    let buttons: Vec<_> = pointer(app.seat_events())
        .into_iter()
        .filter(|ev| matches!(ev, SeatEvent::Button { .. }))
        .collect();
    assert_eq!(buttons, [button(true), button(false)]);

    app.take_seat_events();
    f.pointer_at(deny.x(), deny.y());
    f.button(BTN_LEFT, true);
    let awaited = f.state_mut().policy.pretend_awaiting();
    f.key(KEY_A, true);
    f.key(KEY_A, false);
    f.pointer_at(40., 40.);
    f.button(BTN_LEFT, false);
    f.state_mut().policy.pretend_answered(awaited);
    super::release_held(f.state_mut());
    f.roundtrip(&mut app).unwrap();
    assert!(f.state().agent_panel().pending.is_some());
    assert!(
        !app.seat_events()
            .iter()
            .any(|ev| matches!(ev, SeatEvent::Button { .. }))
    );
}

/// While an agent works, a program that holds a button keeps the user's mouse neither off the
/// monitors nor off its controls. What the program holds goes to no virtual output with the mouse;
/// that is not where the program put the pointer either, which would press the controls there.
#[test]
fn a_programs_button_takes_nothing_along_with_the_users_mouse() {
    use wayland_client::protocol::wl_pointer::ButtonState::{Pressed, Released};
    for shared in [true, false] {
        let mut f = Fixture::new().unwrap();
        let mut app = f.connect().unwrap();
        f.map_toplevel(&mut app).unwrap();
        let id = f.state().windows().focus().unwrap();
        let mut remote = f.connect().unwrap();
        let p = remote.virtual_pointer(None).unwrap();
        let mode = virtual_outputs::mode(1280, 720, 60).unwrap();
        f.state_mut().want_virtual_output(mode).unwrap();
        let made = *f.follow_virtual_outputs().last().unwrap();
        let peer = f.state_mut().agent_connect(200).unwrap();
        (f.state_mut().agent_propose(peer, Scope::Window(id))).unwrap();
        let monitor = f.output_id();
        // Where the program has the pointer, and where the user had it.
        let [programs, users] = if shared {
            [made, monitor]
        } else {
            [monitor, made]
        };
        f.inject(InputEvent::PointerMotionAbsolute {
            output: users,
            at: Point::new(600., 400.),
            time_us: 1,
        });
        let hand = f.state().pointer_location();
        let corner = f.state().output_frame(programs).unwrap().origin();
        let there = Point::new(f64::from(corner.x()) + 900., f64::from(corner.y()) + 300.);
        f.state_mut().warp_cursor(there);
        assert_eq!(f.state().pointer_output(), Some(programs));
        p.button(0, BTN_LEFT, Pressed);
        f.roundtrip(&mut remote).unwrap();
        assert_eq!(f.state().input.buttons(), &[BTN_LEFT]);

        f.pointer_by(1., 0.);
        assert_eq!(f.state().pointer_output(), Some(monitor), "{shared}");
        assert_eq!(f.state().physical_pointer_here(), shared);
        p.button(0, BTN_LEFT, Released);
        f.roundtrip(&mut remote).unwrap();
        f.pointer_by(1., 0.);
        assert_eq!(f.state().pointer_output(), Some(users), "{shared}, let go");
        let went = if shared { 2. } else { 1. };
        let there = Point::new(hand.x() + went, hand.y());
        assert_eq!(f.state().pointer_location(), there);
    }
}

/// Where a share that ended had the user's pointer is no side of its own: the mouse goes on from
/// the monitors, and answers what an agent asks for, whatever a program holds down meanwhile.
#[test]
fn a_programs_button_does_not_keep_the_mouse_on_a_share_that_ended() {
    use crate::app::agent::{Decision, Scope};
    use wayland_client::protocol::wl_pointer::ButtonState::Pressed;
    let mut f = Fixture::new().unwrap();
    let mut app = f.connect().unwrap();
    f.map_toplevel(&mut app).unwrap();
    let id = f.state().windows().focus().unwrap();
    let mut remote = f.connect().unwrap();
    let p = remote.virtual_pointer(None).unwrap();
    let mode = virtual_outputs::mode(1280, 720, 60).unwrap();
    let share = f.state_mut().want_virtual_output(mode).unwrap();
    let made = *f.follow_virtual_outputs().last().unwrap();
    f.inject(InputEvent::PointerMotionAbsolute {
        output: made,
        at: Point::new(600., 400.),
        time_us: 1,
    });
    let there = Point::new(900., 700.);
    f.state_mut().warp_cursor(there);
    f.state_mut().drop_virtual_output(share);
    f.follow_virtual_outputs();
    assert_eq!(f.state().pointer_location(), there);
    agent_request(&mut f, Scope::Window(id));
    p.button(0, BTN_RIGHT, Pressed);
    f.roundtrip(&mut remote).unwrap();

    f.pointer_by(1., 0.);
    assert!(f.state().physical_pointer_here());
    let (deny, at) = (control_at(&f, Decision::Deny), f.state().pointer_location());
    f.pointer_by(deny.x() - at.x(), deny.y() - at.y());
    assert_eq!(f.state().pointer_location(), deny);
    f.button(BTN_LEFT, true);
    f.button(BTN_LEFT, false);
    assert!(f.state().agent_panel().pending.is_none(), "answered");
}

#[test]
fn native_input_bypasses_interception_without_controls() {
    let (mut f, mut client, _, _) = two_windows();
    for connected in [false, true] {
        if connected {
            f.state_mut().agent_connect(200).unwrap();
        }
        f.state_mut().input.control.interceptions = 0;
        f.state().input.control.panel_queries.set(0);
        client.take_seat_events();
        f.pointer_at(42., 42.);
        f.pointer_by(1., 2.);
        f.button(BTN_LEFT, true);
        f.button(BTN_LEFT, false);
        f.key_combo(&[KEY_A]);
        assert_eq!(f.state().input.control.interceptions, 0);
        assert_eq!(f.state().input.control.panel_queries.get(), 0);
        assert_eq!(f.state().input.control.physical, Some(Point::new(43., 44.)));
        f.roundtrip(&mut client).unwrap();
        assert!(pointer(client.seat_events()).contains(&button(true)));
        assert_eq!(client.keys(), [(KEY_A, true), (KEY_A, false)]);
    }
    agent_request(&mut f, crate::app::agent::Scope::Desktop);
    f.pointer_by(1., 0.);
    assert!(f.state().input.control.interceptions > 0);
    assert!(f.state().input.control.panel_queries.get() > 0);
}

#[test]
fn native_input_drains_captured_edges_after_controls_disappear() {
    use crate::app::agent::{Decision, Scope};
    let (mut f, mut client, _, _) = two_windows();
    agent_request(&mut f, Scope::Desktop);
    let revision = f.state().agent_revision();
    f.state_mut().agent_decide(revision, Decision::Allow);
    assert!(f.state().agent_desktop());
    f.pointer_at(42., 42.);
    f.pointer_by(1., 2.);
    assert_eq!(f.state().input.control.physical, Some(Point::new(43., 44.)));
    f.key(KEY_A, true);
    f.button(BTN_LEFT, true);
    f.state_mut().agent_display_failed();
    let output = f.output_id();
    assert!(f.state_mut().agent_panels(output).is_empty());
    assert!(!f.state().agent_controls());
    assert!(f.state().agent_input_busy());
    f.roundtrip(&mut client).unwrap();
    client.take_seat_events();
    f.key(KEY_A, true);
    f.button(BTN_LEFT, true);
    f.key(KEY_A, false);
    f.button(BTN_LEFT, false);
    assert!(!f.state().agent_input_busy());
    f.roundtrip(&mut client).unwrap();
    assert!(client.keys().is_empty());
    assert!(
        !client
            .seat_events()
            .iter()
            .any(|e| matches!(e, SeatEvent::Button { .. }))
    );
}

pub(super) mod extension;
mod native_bench;

#[test]
fn native_input_reserves_the_pending_pointer_client_during_a_drag() {
    use crate::app::agent::{Action as AgentAction, Scope};
    let (mut f, mut agent, _, _) = two_windows();
    let scope = Scope::Window(window_ids(&f)[0]);
    let mut user = f.connect().unwrap();
    f.map_toplevel(&mut user).unwrap();
    let rect = f.state().windows.rect(front(&f)).unwrap();
    f.pointer_at(rect.left() + 12., rect.top() + 12.);
    f.roundtrip(&mut agent).unwrap();
    agent.take_seat_events();
    f.state_mut().agent_prepare_existing(5, scope).unwrap();
    let motion = || AgentAction::Move { x: 12., y: 12. };
    f.state_mut().agent_deliver(5, scope, motion()).unwrap();
    f.button(BTN_LEFT, true);
    assert!(f.state().seat.pointer.is_grabbed());
    f.pointer_at(40., 40.);
    assert_ne!(
        f.state().seat.pointer.current_focus(),
        f.state().input.pointer_given
    );
    assert_eq!(
        f.state_mut().agent_deliver(5, scope, motion()),
        Err("user is operating this client")
    );
    f.button(BTN_LEFT, false);
    f.roundtrip(&mut agent).unwrap();
    let events = agent.take_seat_events();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, SeatEvent::PointerEnter { .. }))
            .count(),
        2,
        "{events:?}"
    );
}

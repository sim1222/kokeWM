// SPDX-License-Identifier: GPL-3.0-or-later
//! The input method's keyboard grab against the headless fixture (m2-plan 5, stage 7, I3):
//! a client's window and text input, and an input method client (with the privilege) that
//! grabs the keyboard, as fcitx5 does at each activation.

use std::os::unix::net::UnixStream;
use std::time::Duration;

use crate::app::client::ClientCaps;
use crate::config::KeyboardConfig;
use crate::input::repeat::RepeatInfo;
use crate::testkit::client::{
    ClientPopup, ClientSurface, ClientTextInput, ClientToplevel, GrabEvent, ImEvent, ImRequest,
    PopupParent, PopupSpec, SeatEvent, ShmContents, TestClient, TextInputEvent, TextInputRequest,
};
use crate::testkit::fixture::Fixture;
use crate::testkit::input_codes::{
    KEY_A, KEY_B, KEY_DOWN, KEY_ENTER, KEY_LEFTCTRL, KEY_LEFTMETA, KEY_LEFTSHIFT,
};

/// I (evdev).
const KEY_I: u32 = 23;
/// The Shift modifier's bit in the default keymaps.
const SHIFT: u32 = 1;

/// A client that holds the input method's privilege, with its input method created.
fn input_method_client(fixture: &mut Fixture) -> TestClient {
    let (server_end, client_end) = UnixStream::pair().expect("a socket pair");
    fixture
        .state_mut()
        .insert_client_with(server_end, ClientCaps::ORDINARY | ClientCaps::INPUT_METHOD)
        .expect("a privileged client");
    let mut client = TestClient::new(client_end).expect("a client");
    // The first round trip delivers the globals, the second the binds they trigger.
    fixture.roundtrip(&mut client).expect("a roundtrip");
    fixture.roundtrip(&mut client).expect("a roundtrip");
    client.create_input_method().expect("an input method");
    fixture.roundtrip(&mut client).expect("a roundtrip");
    client
}

/// A window with an enabled text input, and an input method active for it.
struct Typing {
    fixture: Fixture,
    app: TestClient,
    window: ClientToplevel,
    text_input: ClientTextInput,
    im: TestClient,
}

impl Typing {
    fn new() -> Self {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut app = fixture.connect().expect("a client");
        let window = fixture.map_toplevel(&mut app).expect("a mapped toplevel");
        let text_input = app.text_input().expect("a text input");
        fixture.roundtrip(&mut app).expect("a roundtrip");
        let im = input_method_client(&mut fixture);
        let mut typing = Self {
            fixture,
            app,
            window,
            text_input,
            im,
        };
        typing.text_input(&[TextInputRequest::Enable, TextInputRequest::Commit]);
        assert_eq!(
            typing.im.take_input_method_events().first(),
            Some(&ImEvent::Activate)
        );
        typing.app.take_text_input_events(typing.text_input);
        typing.app.take_seat_events();
        typing
    }

    /// Makes `requests` of the window's text input.
    fn text_input(&mut self, requests: &[TextInputRequest<'_>]) {
        self.app
            .text_input_requests(self.text_input, requests)
            .expect("requests");
        self.settle();
    }

    /// The input method grabs the keyboard; returns what the grab got at its start.
    fn grab(&mut self) -> Vec<GrabEvent> {
        self.im.grab_keyboard().expect("a grab");
        self.settle();
        self.im.take_grab_events()
    }

    fn key(&mut self, key: u32, pressed: bool) {
        self.fixture.key(key, pressed);
        self.settle();
    }

    fn settle(&mut self) {
        self.fixture
            .settle(&mut [&mut self.app, &mut self.im])
            .expect("settled");
    }

    /// The keys the window's client got since this was last asked.
    fn app_keys(&mut self) -> Vec<(u32, bool)> {
        keys(&self.app.take_seat_events())
    }
}

fn keys(events: &[SeatEvent]) -> Vec<(u32, bool)> {
    events
        .iter()
        .filter_map(|event| match *event {
            SeatEvent::Key { key, pressed } => Some((key, pressed)),
            _ => None,
        })
        .collect()
}

fn grab_keys(events: &[GrabEvent]) -> Vec<(u32, bool)> {
    events
        .iter()
        .filter_map(|event| match *event {
            GrabEvent::Key { key, pressed } => Some((key, pressed)),
            _ => None,
        })
        .collect()
}

fn press(key: u32) -> GrabEvent {
    GrabEvent::Key { key, pressed: true }
}

fn release(key: u32) -> GrabEvent {
    GrabEvent::Key {
        key,
        pressed: false,
    }
}

fn modifiers(depressed: u32) -> GrabEvent {
    GrabEvent::Modifiers {
        depressed,
        latched: 0,
        locked: 0,
        group: 0,
    }
}

fn jp(repeat: RepeatInfo) -> KeyboardConfig {
    KeyboardConfig {
        model: "pc105".into(),
        layout: "jp".into(),
        repeat,
        ..KeyboardConfig::default()
    }
}

const FAST: RepeatInfo = RepeatInfo {
    delay: Duration::from_millis(400),
    rate_hz: 40,
};

/// m2-plan 14.4: a grab starts with the seat's real keymap (the one the clients have), the
/// repeat and the modifiers, a held Shift included, once each; then it gets the keys, and
/// the modifiers whenever they change, also by a key that goes to the client.
#[test]
fn a_grab_starts_with_the_keymap_the_repeat_and_the_held_modifiers() {
    let mut t = Typing::new();
    t.key(KEY_LEFTSHIFT, true);
    assert_eq!(
        t.app_keys(),
        [(KEY_LEFTSHIFT, true)],
        "without a grab the keys go to the client"
    );

    let start = t.grab();

    let keymap = t.app.keymaps().last().expect("the client's keymap").clone();
    let &(rate, delay) = t.app.repeat_infos().last().expect("the client's repeat");
    assert_eq!(
        start,
        [
            GrabEvent::Keymap(keymap),
            GrabEvent::RepeatInfo { rate, delay },
            modifiers(SHIFT),
        ]
    );

    t.key(KEY_A, true);
    t.key(KEY_A, false);
    assert_eq!(t.im.take_grab_events(), [press(KEY_A), release(KEY_A)]);
    assert_eq!(t.app_keys(), [], "the grab took the keys");

    t.key(KEY_LEFTSHIFT, false);
    assert_eq!(
        t.app_keys(),
        [(KEY_LEFTSHIFT, false)],
        "the release of a press the client got goes to the client"
    );
    assert_eq!(t.im.take_grab_events(), [modifiers(0)]);
}

/// The configuration's keymap and repeat reach the grab when they change, and only then: a
/// layout that does not compile changes nothing.
#[test]
fn the_grab_gets_the_keymap_and_the_repeat_again_when_they_change() {
    let mut t = Typing::new();
    t.grab();
    let state = t.fixture.state_mut();

    state.set_xkb(&jp(RepeatInfo::default())).expect("jp");
    t.settle();
    let keymap = t.app.keymaps().last().expect("the client's keymap").clone();
    assert!(keymap.contains("jp"), "the client has the jp keymap");
    assert_eq!(t.im.take_grab_events(), [GrabEvent::Keymap(keymap)]);

    t.fixture.state_mut().set_xkb(&jp(FAST)).expect("jp");
    t.settle();
    assert_eq!(
        t.im.take_grab_events(),
        [GrabEvent::RepeatInfo {
            rate: 40,
            delay: 400
        }]
    );

    t.fixture.state_mut().set_xkb(&jp(FAST)).expect("jp");
    let broken = KeyboardConfig {
        layout: "no-such-layout".into(),
        ..jp(FAST)
    };
    assert!(t.fixture.state_mut().set_xkb(&broken).is_err());
    t.settle();
    assert_eq!(t.im.take_grab_events(), [], "nothing changed");
}

/// When the grab stops taking the keys (here the text input is disabled), the keys it holds
/// down get their releases there, and their own releases go nowhere.
#[test]
fn a_grab_that_stops_taking_the_keys_gets_the_releases_of_the_held_ones() {
    let mut t = Typing::new();
    t.grab();
    t.key(KEY_A, true);
    t.key(KEY_B, true);
    assert_eq!(t.im.take_grab_events(), [press(KEY_A), press(KEY_B)]);

    t.text_input(&[TextInputRequest::Disable, TextInputRequest::Commit]);
    assert_eq!(
        t.im.take_input_method_events(),
        [ImEvent::Deactivate, ImEvent::Done]
    );
    assert_eq!(t.im.take_grab_events(), [release(KEY_A), release(KEY_B)]);

    t.key(KEY_A, false);
    t.key(KEY_B, false);
    assert_eq!(t.im.take_grab_events(), []);
    assert_eq!(t.app_keys(), [], "the client never got the presses");

    t.key(KEY_A, true);
    assert_eq!(t.app_keys(), [(KEY_A, true)], "the keys go to the client");
}

/// The release of a key a released grab took goes nowhere.
#[test]
fn a_released_grab_takes_no_more_keys() {
    let mut t = Typing::new();
    t.grab();
    t.key(KEY_A, true);
    t.im.release_keyboard_grab();
    t.settle();

    t.key(KEY_A, false);
    t.key(KEY_B, true);
    assert_eq!(t.im.take_grab_events(), [press(KEY_A)]);
    assert_eq!(t.app_keys(), [(KEY_B, true)]);
}

/// When the input method dies, the key its grab held is released nowhere (the client never
/// had its press), the text input leaves, and a new input method brings it back: its new
/// grab gets the keys, and no release of the old press.
#[test]
fn the_input_method_dies_and_a_new_one_takes_over() {
    let mut t = Typing::new();
    t.grab();
    t.key(KEY_A, true);
    let stand_in = t.fixture.connect().expect("a client");
    let im = std::mem::replace(&mut t.im, stand_in);
    t.fixture.disconnect(im).expect("disconnected");
    t.fixture.settle(&mut [&mut t.app]).expect("settled");
    assert_eq!(
        t.app.take_text_input_events(t.text_input),
        [TextInputEvent::Leave(Some(ClientSurface::Toplevel(
            t.window
        )))]
    );

    t.fixture.key(KEY_A, false);
    t.fixture.settle(&mut [&mut t.app]).expect("settled");
    assert_eq!(t.app_keys(), []);

    t.im = input_method_client(&mut t.fixture);
    t.settle();
    assert_eq!(
        t.app.take_text_input_events(t.text_input),
        [TextInputEvent::Enter(Some(ClientSurface::Toplevel(
            t.window
        )))]
    );
    assert_eq!(
        t.im.take_input_method_events().first(),
        Some(&ImEvent::Activate),
        "the text input stayed enabled"
    );
    assert!(matches!(t.grab().first(), Some(GrabEvent::Keymap(_))));
    t.key(KEY_B, true);
    t.key(KEY_B, false);
    assert_eq!(t.im.take_grab_events(), [press(KEY_B), release(KEY_B)]);
    assert_eq!(t.app_keys(), []);
}

/// An input method destroyed before its grab takes its grab with it: the grab gets nothing
/// more, and the keys go to the client.
#[test]
fn a_destroyed_input_method_takes_its_grab_with_it() {
    let mut t = Typing::new();
    t.grab();
    t.im.destroy_input_method();
    t.settle();
    assert_eq!(
        t.app.take_text_input_events(t.text_input),
        [TextInputEvent::Leave(Some(ClientSurface::Toplevel(
            t.window
        )))]
    );

    for key in [KEY_LEFTSHIFT, KEY_A] {
        t.key(key, true);
        t.key(key, false);
    }
    assert_eq!(
        t.app_keys(),
        [
            (KEY_LEFTSHIFT, true),
            (KEY_LEFTSHIFT, false),
            (KEY_A, true),
            (KEY_A, false)
        ]
    );
    assert_eq!(t.im.take_grab_events(), [], "not even the modifiers");
}

/// A menu of the window that grabs the keyboard, opened by a click on it.
fn open_menu(t: &mut Typing) -> ClientPopup {
    t.fixture.click(10.0, 10.0);
    t.settle();
    let spec = PopupSpec::at((10, 10), (100, 50));
    let menu = t
        .app
        .create_popup(PopupParent::Toplevel(t.window), spec)
        .expect("a popup");
    t.app.grab_popup(menu).expect("a grab request");
    t.app.commit_popup(menu).expect("the initial commit");
    t.settle();
    t.app
        .ack_popup_and_attach(
            menu,
            ShmContents::SizedPattern {
                width: 100,
                height: 50,
            },
        )
        .expect("mapped");
    t.settle();
    menu
}

/// m2-plan 2.1 (1): a menu opened while the input method takes the keys gets the arrows and
/// Enter once its client's text input lets go of the input method (as GTK disables it when
/// its entry loses the keyboard), though the grab is still there; when the menu closes and
/// the text input is enabled again, the keys go to the input method (to the new grab it
/// makes at its activation, as fcitx5 does).
#[test]
fn a_menu_opened_while_typing_gets_its_keys_and_the_input_method_gets_them_back() {
    let mut t = Typing::new();
    t.grab();
    t.key(KEY_A, true);
    t.key(KEY_A, false);
    assert_eq!(t.im.take_grab_events(), [press(KEY_A), release(KEY_A)]);

    let menu = open_menu(&mut t);
    assert_eq!(t.app.keyboard_focus(), Some(ClientSurface::Popup(menu)));
    t.text_input(&[TextInputRequest::Disable, TextInputRequest::Commit]);
    t.app.take_seat_events();
    for key in [KEY_DOWN, KEY_DOWN, KEY_ENTER] {
        t.key(key, true);
        t.key(key, false);
    }
    assert_eq!(
        t.app_keys(),
        [
            (KEY_DOWN, true),
            (KEY_DOWN, false),
            (KEY_DOWN, true),
            (KEY_DOWN, false),
            (KEY_ENTER, true),
            (KEY_ENTER, false),
        ]
    );
    assert_eq!(grab_keys(&t.im.take_grab_events()), []);

    t.app.destroy_popup(menu).expect("the menu closes");
    t.settle();
    assert_eq!(
        t.app.keyboard_focus(),
        Some(ClientSurface::Toplevel(t.window))
    );
    t.im.take_input_method_events();
    t.text_input(&[TextInputRequest::Enable, TextInputRequest::Commit]);
    assert_eq!(
        t.im.take_input_method_events().first(),
        Some(&ImEvent::Activate)
    );
    let start = t.grab();
    assert!(matches!(start.first(), Some(GrabEvent::Keymap(_))));
    t.app.take_seat_events();
    t.key(KEY_B, true);
    t.key(KEY_B, false);
    assert_eq!(t.im.take_grab_events(), [press(KEY_B), release(KEY_B)]);
    assert_eq!(t.app_keys(), []);
}

/// m2-plan 3.7: while the screen is locked no key reaches the input method, though it
/// holds a grab (even one it makes then); the key it held down gets its release when the
/// lock starts, and the key's own release goes nowhere. The unlock gives it the keys again.
#[test]
fn no_key_reaches_the_input_method_while_the_screen_is_locked() {
    let mut t = Typing::new();
    t.grab();
    t.key(KEY_A, true);
    let mut locker = t.fixture.connect().expect("a lock client");
    locker.lock_session().expect("a lock");
    t.fixture.roundtrip(&mut locker).expect("a roundtrip");
    let lock_surface = locker.lock_surface("fixture-1").expect("a lock surface");
    t.fixture.roundtrip(&mut locker).expect("a roundtrip");
    locker
        .ack_lock_surface_and_attach(lock_surface)
        .expect("a drawn lock surface");
    t.fixture.roundtrip(&mut locker).expect("a roundtrip");
    let output = t.fixture.output_id();
    t.fixture.state_mut().lock_frame_shown(output);
    t.fixture
        .settle(&mut [&mut t.app, &mut t.im, &mut locker])
        .expect("settled");
    assert!(locker.is_locked());
    assert_eq!(t.im.take_grab_events(), [press(KEY_A), release(KEY_A)]);
    locker.take_seat_events();

    t.grab();
    t.fixture.key(KEY_A, false);
    t.fixture.key(KEY_B, true);
    t.fixture.key(KEY_B, false);
    t.fixture
        .settle(&mut [&mut t.app, &mut t.im, &mut locker])
        .expect("settled");
    assert_eq!(grab_keys(&t.im.take_grab_events()), []);
    assert_eq!(
        keys(&locker.take_seat_events()),
        [(KEY_B, true), (KEY_B, false)],
        "the lock surface gets the keys"
    );

    locker.unlock_session().expect("an unlock");
    t.fixture
        .settle(&mut [&mut t.app, &mut t.im, &mut locker])
        .expect("settled");
    t.key(KEY_B, true);
    t.key(KEY_B, false);
    assert_eq!(t.im.take_grab_events(), [press(KEY_B), release(KEY_B)]);
}

/// Mod+Ctrl+Shift+I bypasses the input method: the keys go to the client until it is
/// pressed again.
#[test]
fn the_input_method_can_be_bypassed() {
    let mut t = Typing::new();
    t.grab();
    let bypass = [KEY_LEFTMETA, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_I];

    t.fixture.key_combo(&bypass);
    t.settle();
    t.im.take_grab_events();
    t.app.take_seat_events();
    t.key(KEY_A, true);
    t.key(KEY_A, false);
    assert_eq!(t.app_keys(), [(KEY_A, true), (KEY_A, false)]);
    assert_eq!(grab_keys(&t.im.take_grab_events()), []);

    t.fixture.key_combo(&bypass);
    t.settle();
    t.im.take_grab_events();
    t.app.take_seat_events();
    t.key(KEY_A, true);
    t.key(KEY_A, false);
    assert_eq!(t.im.take_grab_events(), [press(KEY_A), release(KEY_A)]);
    assert_eq!(t.app_keys(), []);
}

/// The input method's global is listed to the clients that hold its privilege only.
#[test]
fn only_the_privileged_client_sees_the_input_method_manager() {
    let mut fixture = Fixture::new().expect("a fixture");
    let ordinary = fixture.connect().expect("a client");
    assert_eq!(ordinary.global_version("zwp_input_method_manager_v2"), None);
    let privileged = input_method_client(&mut fixture);
    assert_eq!(
        privileged.global_version("zwp_input_method_manager_v2"),
        Some(1)
    );
}

/// A second input method is unavailable: its grab gets nothing, and the first one's keeps
/// the keys.
#[test]
fn a_second_input_method_gets_no_keys() {
    let mut t = Typing::new();
    t.grab();
    let mut second = input_method_client(&mut t.fixture);
    assert_eq!(second.take_input_method_events(), [ImEvent::Unavailable]);
    second.grab_keyboard().expect("a grab request");
    t.fixture
        .settle(&mut [&mut t.app, &mut t.im, &mut second])
        .expect("settled");

    t.fixture.key(KEY_A, true);
    t.fixture
        .settle(&mut [&mut t.app, &mut t.im, &mut second])
        .expect("settled");
    assert_eq!(second.take_grab_events(), []);
    assert_eq!(t.im.take_grab_events(), [press(KEY_A)]);
}

/// The text the input method composes and commits reaches the text input through the
/// protocol, and the surrounding text reaches the input method.
#[test]
fn text_goes_between_the_input_method_and_the_text_input() {
    let mut t = Typing::new();
    t.text_input(&[
        TextInputRequest::SurroundingText {
            text: "かな",
            cursor: 6,
            anchor: 6,
        },
        TextInputRequest::Commit,
    ]);
    assert_eq!(
        t.im.take_input_method_events(),
        [
            ImEvent::SurroundingText {
                text: "かな".into(),
                cursor: 6,
                anchor: 6
            },
            ImEvent::ChangeCause {
                by_input_method: true
            },
            ImEvent::Done,
        ]
    );

    t.im.input_method_requests(&[
        ImRequest::Preedit {
            text: "にほん",
            cursor_begin: 0,
            cursor_end: 9,
        },
        ImRequest::Commit,
    ])
    .expect("requests");
    t.settle();
    t.im.input_method_requests(&[
        ImRequest::DeleteSurrounding {
            before: 6,
            after: 0,
        },
        ImRequest::CommitString("日本"),
        ImRequest::Commit,
    ])
    .expect("requests");
    t.settle();
    assert_eq!(
        t.app.take_text_input_events(t.text_input),
        [
            TextInputEvent::Preedit {
                text: Some("にほん".into()),
                cursor_begin: 0,
                cursor_end: 9
            },
            TextInputEvent::Done(2),
            TextInputEvent::Delete {
                before: 6,
                after: 0
            },
            TextInputEvent::Commit(Some("日本".into())),
            TextInputEvent::Preedit {
                text: None,
                cursor_begin: 0,
                cursor_end: 0
            },
            TextInputEvent::Done(2),
        ]
    );
}

#[test]
fn agent_consent_can_deactivate_an_idle_ime_grab() {
    use crate::app::agent::{Decision, Scope};
    let mut t = Typing::new();
    t.grab();
    let id = t.fixture.output_id();
    let s = t.fixture.state_mut();
    assert!(s.input_method_grabs_keys());
    let peer = s.agent_connect(43).unwrap();
    let window = s.windows.world().stack[0];
    s.agent_propose(peer, Scope::Window(window)).unwrap();
    let frame = crate::output::FrameId(1);
    assert!(!s.agent_panels(id).is_empty());
    s.agent_submitted(id, frame);
    s.agent_shown(id, frame);
    s.agent_decide(s.agent_revision(), Decision::Allow);
    assert!(s.agent_blocked(window));
    assert!(!s.input_method_grabs_keys());
}

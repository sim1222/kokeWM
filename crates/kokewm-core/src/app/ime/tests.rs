// SPDX-License-Identifier: GPL-3.0-or-later
//! The text-input-v3 shell against the headless fixture (m2-plan 4.8, I2): a client's text
//! inputs and a fake input method that drives the relay directly through the input method's
//! seam (the input-method-v2 shell is I3), round trips of text, the text inputs following
//! the keyboard (to another client, to a popup's grab, to a layer launcher, away while the
//! screen is locked) and the surrounding text.

use std::sync::{Arc, Mutex, PoisonError};

use koke_geom::{Point, Rect, Size};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::KeyboardInteractivity;

use super::InputMethodSink;
use crate::app::policy::bridge::Effect;
use crate::ime::relay::{
    ChangeCause, ContentType, InputMethodEvent, InputMethodId, InputMethodRequest,
};
use crate::ime::text::{Preedit, SurroundingText, Text};
use crate::protocols::input_method_v2::InputMethodHandler as _;
use crate::testkit::client::{
    ClientPopup, ClientSurface, ClientTextInput, ClientToplevel, LayerSpec, PopupParent, PopupSpec,
    ShmContents, TestClient, TextInputEvent, TextInputRequest,
};
use crate::testkit::fixture::Fixture;
use crate::wm::WindowId;
use crate::wm::ops::WmOp;

/// The id of the tests' input method.
const IM: InputMethodId = InputMethodId(1);

/// An input method that records what the relay sends it and counts its `done`s (the serial
/// its commits carry).
#[derive(Clone, Default)]
struct FakeInputMethod(Arc<Mutex<Received>>);

#[derive(Default)]
struct Received {
    events: Vec<InputMethodEvent>,
    dones: u32,
}

impl InputMethodSink for FakeInputMethod {
    fn send(&self, event: &InputMethodEvent) {
        let mut received = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if *event == InputMethodEvent::Done {
            received.dones += 1;
        }
        received.events.push(event.clone());
    }
}

impl FakeInputMethod {
    /// Appears on the seat as input method `id`.
    fn create(fixture: &mut Fixture, id: InputMethodId) -> Self {
        let im = Self::default();
        fixture
            .state_mut()
            .input_method_created(id, Box::new(im.clone()));
        im
    }

    /// The events received since they were last taken.
    fn take(&self) -> Vec<InputMethodEvent> {
        std::mem::take(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner).events)
    }

    /// Makes `requests` and commits them with the serial of the `done`s it received.
    fn commit(&self, fixture: &mut Fixture, requests: Vec<InputMethodRequest>) {
        let serial = self.0.lock().unwrap_or_else(PoisonError::into_inner).dones;
        for request in requests {
            fixture.state_mut().input_method_request(IM, request);
        }
        fixture
            .state_mut()
            .input_method_request(IM, InputMethodRequest::Commit { serial });
    }
}

/// A fixture with one client and its window, which has the keyboard.
fn one_window() -> (Fixture, TestClient, ClientToplevel) {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut client = fixture.connect().expect("a client");
    let toplevel = fixture
        .map_toplevel(&mut client)
        .expect("a mapped toplevel");
    (fixture, client, toplevel)
}

/// A text input of `client`, known to the compositor.
fn text_input(fixture: &mut Fixture, client: &mut TestClient) -> ClientTextInput {
    let text_input = client.text_input().expect("a text input");
    fixture.roundtrip(client).expect("a roundtrip");
    text_input
}

/// Makes `requests` of `text_input` and lets the compositor take them.
fn requests(
    fixture: &mut Fixture,
    client: &mut TestClient,
    text_input: ClientTextInput,
    requests: &[TextInputRequest<'_>],
) {
    client
        .text_input_requests(text_input, requests)
        .expect("requests");
    fixture.roundtrip(client).expect("a roundtrip");
}

fn surrounding(text: &str, cursor: i32, anchor: i32) -> InputMethodEvent {
    InputMethodEvent::SurroundingText(
        SurroundingText::new(text.into(), cursor, anchor).expect("valid surrounding text"),
    )
}

fn preedit(text: &str, begin: i32, end: i32) -> Preedit {
    Preedit::new(text.into(), begin, end).expect("a valid preedit")
}

fn text(text: &str) -> Text {
    Text::new(text.into()).expect("valid text")
}

fn the_window(fixture: &Fixture, n: usize) -> WindowId {
    fixture
        .state()
        .windows()
        .iter()
        .map(|(id, _)| id)
        .nth(n)
        .expect("a window")
}

#[test]
fn the_text_input_manager_is_advertised_at_version_1() {
    let mut fixture = Fixture::new().expect("a fixture");
    let client = fixture.connect().expect("a client");
    assert_eq!(client.global_version("zwp_text_input_manager_v3"), Some(1));
}

/// A text input enters the surface with the keyboard once an input method lives, and the
/// text the input method composes and commits reaches it, with the `done` serial counting
/// the text input's commits.
#[test]
fn text_goes_from_the_input_method_to_the_focused_text_input_and_back() {
    let (mut fixture, mut client, toplevel) = one_window();
    let ti = text_input(&mut fixture, &mut client);
    assert_eq!(
        client.take_text_input_events(ti),
        [],
        "no enter without an input method"
    );

    let im = FakeInputMethod::create(&mut fixture, IM);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(
        client.take_text_input_events(ti),
        [TextInputEvent::Enter(Some(ClientSurface::Toplevel(
            toplevel
        )))]
    );
    assert_eq!(im.take(), [], "not active before a text input is enabled");

    requests(
        &mut fixture,
        &mut client,
        ti,
        &[
            TextInputRequest::Enable,
            TextInputRequest::SurroundingText {
                text: "かな",
                cursor: 6,
                anchor: 6,
            },
            TextInputRequest::ContentType {
                hint: 0x1,
                purpose: 0,
            },
            TextInputRequest::Commit,
        ],
    );
    assert_eq!(
        im.take(),
        [
            InputMethodEvent::Activate,
            surrounding("かな", 6, 6),
            InputMethodEvent::TextChangeCause(ChangeCause::InputMethod),
            InputMethodEvent::ContentType(ContentType {
                hint: 1,
                purpose: 0
            }),
            InputMethodEvent::Done,
        ]
    );

    im.commit(
        &mut fixture,
        vec![InputMethodRequest::SetPreeditString(Ok(preedit(
            "にほん",
            0,
            9,
        )))],
    );
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(
        client.take_text_input_events(ti),
        [
            TextInputEvent::Preedit {
                text: Some("にほん".into()),
                cursor_begin: 0,
                cursor_end: 9
            },
            TextInputEvent::Done(1),
        ]
    );

    im.commit(
        &mut fixture,
        vec![
            InputMethodRequest::DeleteSurroundingText {
                before: 6,
                after: 0,
            },
            InputMethodRequest::CommitString(Ok(text("日本"))),
        ],
    );
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(
        client.take_text_input_events(ti),
        [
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
            TextInputEvent::Done(1),
        ]
    );
}

/// The surrounding text reaches the input method as the text input commits it; text the
/// protocol does not allow (an offset inside a character, more than 4000 bytes) leaves the
/// input method without one rather than with an old one.
#[test]
fn the_surrounding_text_reaches_the_input_method_or_is_unknown() {
    let (mut fixture, mut client, _toplevel) = one_window();
    let ti = text_input(&mut fixture, &mut client);
    let im = FakeInputMethod::create(&mut fixture, IM);
    requests(
        &mut fixture,
        &mut client,
        ti,
        &[TextInputRequest::Enable, TextInputRequest::Commit],
    );
    im.take();

    requests(
        &mut fixture,
        &mut client,
        ti,
        &[
            TextInputRequest::SurroundingText {
                text: "日本語",
                cursor: 3,
                anchor: 9,
            },
            TextInputRequest::ChangeCause {
                by_input_method: false,
            },
            TextInputRequest::Commit,
        ],
    );
    assert_eq!(
        im.take(),
        [
            surrounding("日本語", 3, 9),
            InputMethodEvent::TextChangeCause(ChangeCause::Other),
            InputMethodEvent::Done,
        ]
    );

    requests(
        &mut fixture,
        &mut client,
        ti,
        &[
            TextInputRequest::SurroundingText {
                text: "日本語",
                cursor: 1,
                anchor: 1,
            },
            TextInputRequest::Commit,
        ],
    );
    assert_eq!(
        im.take(),
        [
            InputMethodEvent::TextChangeCause(ChangeCause::InputMethod),
            InputMethodEvent::Done,
        ],
        "an offset inside a character: no surrounding text"
    );

    requests(
        &mut fixture,
        &mut client,
        ti,
        &[
            TextInputRequest::SurroundingText {
                text: "かな",
                cursor: 0,
                anchor: 0,
            },
            TextInputRequest::Commit,
        ],
    );
    assert_eq!(
        im.take(),
        [
            surrounding("かな", 0, 0),
            InputMethodEvent::TextChangeCause(ChangeCause::InputMethod),
            InputMethodEvent::Done,
        ]
    );
    let long = "a".repeat(4001);
    requests(
        &mut fixture,
        &mut client,
        ti,
        &[
            TextInputRequest::SurroundingText {
                text: &long,
                cursor: 0,
                anchor: 0,
            },
            TextInputRequest::Commit,
        ],
    );
    assert_eq!(
        im.take(),
        [
            InputMethodEvent::TextChangeCause(ChangeCause::InputMethod),
            InputMethodEvent::Done,
        ],
        "over 4000 bytes: no surrounding text"
    );
}

/// The text inputs follow the keyboard from one client to another: those of the client
/// that loses it leave, those of the one that gains it enter, and the input method moves
/// to the enabled text input there.
#[test]
fn the_text_inputs_follow_the_keyboard_between_clients() {
    let mut fixture = Fixture::new().expect("a fixture");
    let mut first = fixture.connect().expect("a client");
    let first_window = fixture.map_toplevel(&mut first).expect("a mapped toplevel");
    let mut second = fixture.connect().expect("a client");
    let second_window = fixture
        .map_toplevel(&mut second)
        .expect("a mapped toplevel");
    let first_ti = text_input(&mut fixture, &mut first);
    let second_ti = text_input(&mut fixture, &mut second);
    let im = FakeInputMethod::create(&mut fixture, IM);
    fixture
        .settle(&mut [&mut first, &mut second])
        .expect("settled");
    assert_eq!(first.take_text_input_events(first_ti), []);
    assert_eq!(
        second.take_text_input_events(second_ti),
        [TextInputEvent::Enter(Some(ClientSurface::Toplevel(
            second_window
        )))]
    );
    // Each enables its text input: the first while it has no focus (as Chromium does).
    for (client, ti) in [(&mut first, first_ti), (&mut second, second_ti)] {
        requests(
            &mut fixture,
            client,
            ti,
            &[TextInputRequest::Enable, TextInputRequest::Commit],
        );
    }
    assert_eq!(
        im.take(),
        [
            InputMethodEvent::Activate,
            InputMethodEvent::TextChangeCause(ChangeCause::InputMethod),
            InputMethodEvent::Done,
        ]
    );

    let first_id = the_window(&fixture, 0);
    fixture
        .state_mut()
        .apply_batch(vec![Effect::Wm(WmOp::Focus(Some(first_id)))]);
    fixture
        .settle(&mut [&mut first, &mut second])
        .expect("settled");

    assert_eq!(
        second.take_text_input_events(second_ti),
        [TextInputEvent::Leave(Some(ClientSurface::Toplevel(
            second_window
        )))]
    );
    assert_eq!(
        first.take_text_input_events(first_ti),
        [TextInputEvent::Enter(Some(ClientSurface::Toplevel(
            first_window
        )))]
    );
    assert_eq!(
        im.take(),
        [
            InputMethodEvent::Deactivate,
            InputMethodEvent::Done,
            InputMethodEvent::Activate,
            InputMethodEvent::TextChangeCause(ChangeCause::InputMethod),
            InputMethodEvent::Done,
        ],
        "the first client's text input stayed enabled"
    );
}

/// When nothing gets the keyboard, the text inputs leave and the input method is
/// deactivated.
#[test]
fn the_text_inputs_leave_when_nothing_has_the_keyboard() {
    let (mut fixture, mut client, toplevel) = one_window();
    let ti = text_input(&mut fixture, &mut client);
    let im = FakeInputMethod::create(&mut fixture, IM);
    requests(
        &mut fixture,
        &mut client,
        ti,
        &[TextInputRequest::Enable, TextInputRequest::Commit],
    );
    client.take_text_input_events(ti);
    im.take();

    fixture
        .state_mut()
        .apply_batch(vec![Effect::Wm(WmOp::Focus(None))]);
    fixture.roundtrip(&mut client).expect("a roundtrip");

    assert_eq!(client.keyboard_focus(), None);
    assert_eq!(
        client.take_text_input_events(ti),
        [TextInputEvent::Leave(Some(ClientSurface::Toplevel(
            toplevel
        )))]
    );
    assert_eq!(
        im.take(),
        [InputMethodEvent::Deactivate, InputMethodEvent::Done]
    );
}

/// The text inputs follow the keyboard to whatever surface holds it, not only to windows:
/// here a popup's grab (the panels that take the keyboard go the same way).
#[test]
fn the_text_inputs_follow_the_keyboard_to_a_grabbing_popup() {
    let (mut fixture, mut client, toplevel) = one_window();
    let ti = text_input(&mut fixture, &mut client);
    let _im = FakeInputMethod::create(&mut fixture, IM);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    client.take_text_input_events(ti);

    let menu = grabbing_menu(&mut fixture, &mut client, toplevel);

    assert_eq!(
        client.take_text_input_events(ti),
        [
            TextInputEvent::Leave(Some(ClientSurface::Toplevel(toplevel))),
            TextInputEvent::Enter(Some(ClientSurface::Popup(menu))),
        ]
    );
}

/// A menu of `toplevel` at (10, 10) on it that grabs the keyboard, opened by a click there.
fn grabbing_menu(
    fixture: &mut Fixture,
    client: &mut TestClient,
    toplevel: ClientToplevel,
) -> ClientPopup {
    fixture.click(10.0, 10.0);
    fixture.roundtrip(client).expect("a roundtrip");
    let spec = PopupSpec::at((10, 10), (100, 50));
    let menu = client
        .create_popup(PopupParent::Toplevel(toplevel), spec)
        .expect("a popup");
    client.grab_popup(menu).expect("a grab request");
    client.commit_popup(menu).expect("the initial commit");
    fixture.roundtrip(client).expect("a roundtrip");
    client
        .ack_popup_and_attach(
            menu,
            ShmContents::SizedPattern {
                width: 100,
                height: 50,
            },
        )
        .expect("mapped");
    fixture.roundtrip(client).expect("a roundtrip");
    menu
}

/// While the screen is locked no text input has the focus, the lock screen's included, and
/// the input method is deactivated (m2-plan 3.7); the unlock brings both back.
#[test]
fn no_text_input_has_the_focus_while_the_screen_is_locked() {
    let (mut fixture, mut client, toplevel) = one_window();
    let ti = text_input(&mut fixture, &mut client);
    let im = FakeInputMethod::create(&mut fixture, IM);
    requests(
        &mut fixture,
        &mut client,
        ti,
        &[TextInputRequest::Enable, TextInputRequest::Commit],
    );
    client.take_text_input_events(ti);
    im.take();
    let mut locker = fixture.connect().expect("a lock client");
    let locker_ti = text_input(&mut fixture, &mut locker);

    locker.lock_session().expect("a lock");
    fixture.roundtrip(&mut locker).expect("a roundtrip");
    let lock_surface = locker.lock_surface("fixture-1").expect("a lock surface");
    fixture.roundtrip(&mut locker).expect("a roundtrip");
    locker
        .ack_lock_surface_and_attach(lock_surface)
        .expect("a drawn lock surface");
    fixture.roundtrip(&mut locker).expect("a roundtrip");
    let output = fixture.output_id();
    assert!(fixture.state_mut().scene_lock(output).is_some());
    fixture.state_mut().lock_frame_shown(output);
    fixture
        .settle(&mut [&mut client, &mut locker])
        .expect("settled");
    assert!(locker.is_locked());
    assert_eq!(
        locker.keyboard_focus(),
        Some(ClientSurface::Lock(lock_surface)),
        "the lock surface has the keyboard"
    );

    assert_eq!(
        client.take_text_input_events(ti),
        [TextInputEvent::Leave(Some(ClientSurface::Toplevel(
            toplevel
        )))]
    );
    assert_eq!(locker.take_text_input_events(locker_ti), []);
    assert_eq!(
        im.take(),
        [InputMethodEvent::Deactivate, InputMethodEvent::Done]
    );

    locker.unlock_session().expect("an unlock");
    fixture
        .settle(&mut [&mut client, &mut locker])
        .expect("settled");
    assert_eq!(
        client.take_text_input_events(ti),
        [TextInputEvent::Enter(Some(ClientSurface::Toplevel(
            toplevel
        )))]
    );
    assert_eq!(locker.take_text_input_events(locker_ti), []);
    assert_eq!(
        im.take(),
        [
            InputMethodEvent::Activate,
            InputMethodEvent::TextChangeCause(ChangeCause::InputMethod),
            InputMethodEvent::Done,
        ]
    );
}

/// The cursor rectangle a text input commits anchors the input method's popups, in the
/// surface's coordinates.
#[test]
fn the_cursor_rectangle_anchors_the_input_methods_popups() {
    let (mut fixture, mut client, _toplevel) = one_window();
    let ti = text_input(&mut fixture, &mut client);
    let _im = FakeInputMethod::create(&mut fixture, IM);
    requests(
        &mut fixture,
        &mut client,
        ti,
        &[
            TextInputRequest::Enable,
            TextInputRequest::CursorRectangle {
                x: 12,
                y: 20,
                width: 2,
                height: 16,
            },
            TextInputRequest::Commit,
        ],
    );

    let anchor = fixture
        .state()
        .input_method_popup()
        .expect("the popups show");
    let expected =
        Rect::new(Point::new(12, 20), Size::new(2, 16).expect("a size")).expect("a rect");
    assert_eq!(anchor.cursor, Some(expected));

    requests(
        &mut fixture,
        &mut client,
        ti,
        &[TextInputRequest::Disable, TextInputRequest::Commit],
    );
    assert!(fixture.state().input_method_popup().is_none());
}

/// A second input method while one lives is told it is unavailable; the first goes on.
#[test]
fn a_second_input_method_is_unavailable() {
    let (mut fixture, mut client, _toplevel) = one_window();
    let ti = text_input(&mut fixture, &mut client);
    let first = FakeInputMethod::create(&mut fixture, IM);
    let second = FakeInputMethod::create(&mut fixture, InputMethodId(2));
    requests(
        &mut fixture,
        &mut client,
        ti,
        &[TextInputRequest::Enable, TextInputRequest::Commit],
    );

    assert_eq!(second.take(), [InputMethodEvent::Unavailable]);
    assert_eq!(first.take().first(), Some(&InputMethodEvent::Activate));
}

/// When the input method goes, the text input that shows its preedit gets an empty one,
/// then leaves; a new input method brings it back.
#[test]
fn a_text_input_leaves_when_the_input_method_goes() {
    let (mut fixture, mut client, toplevel) = one_window();
    let ti = text_input(&mut fixture, &mut client);
    let im = FakeInputMethod::create(&mut fixture, IM);
    requests(
        &mut fixture,
        &mut client,
        ti,
        &[TextInputRequest::Enable, TextInputRequest::Commit],
    );
    im.commit(
        &mut fixture,
        vec![InputMethodRequest::SetPreeditString(Ok(preedit(
            "か", 3, 3,
        )))],
    );
    fixture.roundtrip(&mut client).expect("a roundtrip");
    client.take_text_input_events(ti);

    fixture.state_mut().input_method_gone(IM);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(
        client.take_text_input_events(ti),
        [
            TextInputEvent::Preedit {
                text: None,
                cursor_begin: 0,
                cursor_end: 0
            },
            TextInputEvent::Done(1),
            TextInputEvent::Leave(Some(ClientSurface::Toplevel(toplevel))),
        ]
    );

    let again = FakeInputMethod::create(&mut fixture, InputMethodId(3));
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(
        client.take_text_input_events(ti),
        [TextInputEvent::Enter(Some(ClientSurface::Toplevel(
            toplevel
        )))]
    );
    assert_eq!(again.take().first(), Some(&InputMethodEvent::Activate));
}

/// A text input that is destroyed, or goes with its client, is forgotten: the input method
/// it was active for is deactivated.
#[test]
fn a_text_input_that_goes_is_forgotten() {
    let (mut fixture, mut client, _toplevel) = one_window();
    let ti = text_input(&mut fixture, &mut client);
    let im = FakeInputMethod::create(&mut fixture, IM);
    requests(
        &mut fixture,
        &mut client,
        ti,
        &[TextInputRequest::Enable, TextInputRequest::Commit],
    );
    im.take();

    client.destroy_text_input(ti);
    fixture.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(
        im.take(),
        [InputMethodEvent::Deactivate, InputMethodEvent::Done]
    );
    assert_eq!(fixture.state().text_inputs_known(), 0);

    let other = text_input(&mut fixture, &mut client);
    requests(
        &mut fixture,
        &mut client,
        other,
        &[TextInputRequest::Enable, TextInputRequest::Commit],
    );
    assert_eq!(im.take().first(), Some(&InputMethodEvent::Activate));
    fixture.disconnect(client).expect("disconnected");
    assert_eq!(fixture.state().text_inputs_known(), 0);
    assert_eq!(
        im.take(),
        [InputMethodEvent::Deactivate, InputMethodEvent::Done]
    );
}

/// m2-plan row I2 with D1: a launcher on the overlay layer that takes the keyboard
/// exclusively (a wofi) takes the text inputs with the keyboard as it maps: the window's
/// leaves, the launcher's enters its layer surface and gets the input method's text; when
/// the launcher goes, the window's enters again.
#[test]
fn a_text_input_enters_a_layer_launcher_with_the_exclusive_keyboard() {
    let (mut fixture, mut client, toplevel) = one_window();
    let ti = text_input(&mut fixture, &mut client);
    let im = FakeInputMethod::create(&mut fixture, IM);
    let mut launcher = fixture.connect().expect("a launcher client");
    let launcher_ti = text_input(&mut fixture, &mut launcher);
    fixture
        .settle(&mut [&mut client, &mut launcher])
        .expect("settled");
    assert_eq!(
        client.take_text_input_events(ti),
        [TextInputEvent::Enter(Some(ClientSurface::Toplevel(
            toplevel
        )))]
    );

    let spec = LayerSpec::centered(Layer::Overlay, (200, 100), KeyboardInteractivity::Exclusive);
    let layer = launcher
        .create_layer_surface(&spec)
        .expect("a layer surface");
    fixture.roundtrip(&mut launcher).expect("a roundtrip");
    launcher
        .ack_layer_and_attach(layer)
        .expect("a drawn launcher");
    fixture
        .settle(&mut [&mut client, &mut launcher])
        .expect("settled");

    assert_eq!(launcher.keyboard_focus(), Some(ClientSurface::Layer(layer)));
    assert_eq!(
        client.take_text_input_events(ti),
        [TextInputEvent::Leave(Some(ClientSurface::Toplevel(
            toplevel
        )))]
    );
    assert_eq!(
        launcher.take_text_input_events(launcher_ti),
        [TextInputEvent::Enter(Some(ClientSurface::Layer(layer)))]
    );
    requests(
        &mut fixture,
        &mut launcher,
        launcher_ti,
        &[TextInputRequest::Enable, TextInputRequest::Commit],
    );
    assert_eq!(
        im.take(),
        [
            InputMethodEvent::Activate,
            InputMethodEvent::TextChangeCause(ChangeCause::InputMethod),
            InputMethodEvent::Done,
        ]
    );
    im.commit(
        &mut fixture,
        vec![InputMethodRequest::CommitString(Ok(text(
            "ふぁいあふぉっくす",
        )))],
    );
    fixture.roundtrip(&mut launcher).expect("a roundtrip");
    let events = launcher.take_text_input_events(launcher_ti);
    assert!(
        events.contains(&TextInputEvent::Commit(Some("ふぁいあふぉっくす".into()))),
        "{events:?}"
    );
    assert_eq!(events.last(), Some(&TextInputEvent::Done(1)));

    launcher.destroy_layer_surface(layer).expect("destroyed");
    fixture
        .settle(&mut [&mut client, &mut launcher])
        .expect("settled");
    assert_eq!(
        client.take_text_input_events(ti),
        [TextInputEvent::Enter(Some(ClientSurface::Toplevel(
            toplevel
        )))]
    );
    assert_eq!(
        im.take(),
        [InputMethodEvent::Deactivate, InputMethodEvent::Done],
        "the window's text input is not enabled"
    );
}

#[test]
fn agent_grant_deactivates_the_input_method_and_rejects_late_text() {
    use crate::app::agent::{Decision, Scope};
    let (mut f, mut client, top) = one_window();
    let ti = text_input(&mut f, &mut client);
    let im = FakeInputMethod::create(&mut f, IM);
    requests(
        &mut f,
        &mut client,
        ti,
        &[TextInputRequest::Enable, TextInputRequest::Commit],
    );
    client.take_text_input_events(ti);
    im.take();

    let output = f.output_id();
    let window = the_window(&f, 0);
    let state = f.state_mut();
    let peer = state.agent_connect(80).unwrap();
    state.agent_propose(peer, Scope::Window(window)).unwrap();
    assert!(!state.agent_panels(output).is_empty());
    let frame = crate::output::FrameId(1);
    state.agent_submitted(output, frame);
    state.agent_shown(output, frame);
    state.agent_decide(state.agent_revision(), Decision::Allow);
    assert!(state.agent_blocked(window));
    assert_eq!(
        im.take(),
        [InputMethodEvent::Deactivate, InputMethodEvent::Done]
    );
    im.commit(
        &mut f,
        vec![InputMethodRequest::CommitString(Ok(text("late")))],
    );
    f.roundtrip(&mut client).unwrap();
    assert_eq!(
        client.take_text_input_events(ti),
        [TextInputEvent::Leave(Some(ClientSurface::Toplevel(top)))]
    );
}

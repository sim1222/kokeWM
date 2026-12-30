// SPDX-License-Identifier: GPL-3.0-or-later
//! The first finger as the press of the pointer: the focus, the moves and resizes, the
//! decorations, the grabs that clients ask for, the modes, the picks and the agents' controls.

use koke_dbus::mutter::{PickId, PickKind, PickRequest, PickResult, Picked, ShotArea};
use koke_dbus::{Reply, ReplyError};
use smithay::input::pointer::CursorImageStatus;

use super::TouchSaid::{Cancel, Down, Frame, Motion, Up};
use super::*;
use crate::app::agent::{Decision, Scope};
use crate::app::declared_copy::source::BuiltIns;
use crate::testkit::client::{
    ClientPopup, DecorationMode, DragEvent, PopupParent, PopupSpec, ResizeEdge, ShmContents,
    SourceEvent,
};
use crate::testkit::input_codes::{BTN_LEFT, BTN_MIDDLE, KEY_LEFTALT, KEY_LEFTCTRL, KEY_LEFTMETA};

const MIME: &str = "text/plain;charset=utf-8";

fn origin(f: &Fixture, id: WindowId) -> (f64, f64) {
    let at = f.state().windows.rect(id).expect("a window").origin();
    (at.x(), at.y())
}

fn downs(said: &[TouchSaid]) -> usize {
    said.iter().filter(|said| matches!(said, Down(..))).count()
}

/// A window with a frame of kokeWM's, at the origin: 70 x 79 with the frame, whose edges are
/// 3 wide.
fn decorated(f: &mut Fixture) -> (TestClient, ClientToplevel, WindowId) {
    let mut client = f.connect().expect("a client");
    f.roundtrip(&mut client).expect("a roundtrip");
    client.take_touch().expect("the fingers");
    let window = client.create_toplevel_without_commit().expect("a toplevel");
    client
        .decorate(window, Some(DecorationMode::Server))
        .expect("a decoration");
    client.commit(window).expect("committed");
    f.roundtrip(&mut client).expect("a roundtrip");
    client.ack_configure_and_attach(window).expect("mapped");
    f.roundtrip(&mut client).expect("a roundtrip");
    let id = *window_ids(f).last().expect("a window");
    told(f, &mut client);
    (client, window, id)
}

fn with_frame() -> (Fixture, TestClient, ClientToplevel, WindowId) {
    let mut f = Fixture::new().expect("a fixture");
    plug(&mut f, touch_screen(PANEL, "a panel"));
    let (client, window, id) = decorated(&mut f);
    (f, client, window, id)
}

#[test]
fn a_finger_focuses_and_raises_what_it_comes_down_on_and_the_next_ones_do_not() {
    let (mut f, mut one, _) = with_panel();
    let (mut two, _) = aware(&mut f);
    let [first, second] = window_ids(&f)[..] else {
        panic!("two windows");
    };
    place_window(&mut f, first, 0.0, 0.0);
    place_window(&mut f, second, 30.0, 0.0);
    let front = |f: &Fixture| f.state().windows.shown().next().map(|(id, ..)| id);
    assert_eq!(front(&f), Some(second));
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, 10.0, 10.0);
    assert_eq!(f.state().windows.focus(), Some(first));
    assert_eq!(front(&f), Some(first));
    hand.down(&mut f, 1, 80.0, 10.0);
    assert_eq!(f.state().windows.focus(), Some(first), "one is enough");
    hand.up(&mut f, 0);
    hand.up(&mut f, 1);
    assert_eq!(downs(&fingers(&mut f, &mut one)), 1);
    assert_eq!(downs(&fingers(&mut f, &mut two)), 1);
    assert_at_rest(&f);
}

/// The finger shows no cursor and hovers over nothing; a mouse has the pointer where the
/// finger left it.
#[test]
fn a_mouse_goes_on_from_where_the_finger_was() {
    let (mut f, mut client, window) = with_panel();
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, 10.0, 10.0);
    assert_eq!(f.state().cursor_shown(), CursorImageStatus::Hidden);
    // Not while the finger holds something.
    let nudge = |f: &mut Fixture| {
        let delta = Point::new(5.0, 0.0);
        f.inject(InputEvent::PointerMotion {
            delta,
            unaccel: delta,
            time_us: 1,
        });
    };
    nudge(&mut f);
    assert_eq!(f.state().pointer_location(), Point::new(10.0, 10.0));
    hand.up(&mut f, 0);
    assert_eq!(f.state().cursor_shown(), CursorImageStatus::Hidden);
    assert_eq!(told(&mut f, &mut client).1, []);
    nudge(&mut f);
    assert_ne!(f.state().cursor_shown(), CursorImageStatus::Hidden);
    assert_eq!(f.state().pointer_location(), Point::new(15.0, 10.0));
    let (_, pointer) = told(&mut f, &mut client);
    let entered = SeatEvent::PointerEnter {
        surface: Some(window),
        x: 10.0,
        y: 10.0,
    };
    assert_eq!(pointer[0], entered);
    assert_eq!(pointer[1], SeatEvent::Motion { x: 15.0, y: 10.0 });
}

#[test]
fn a_finger_moves_and_resizes_by_the_frame_and_beside_it() {
    let (mut f, mut client, _, id) = with_frame();
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, 8.0, 10.0);
    assert!(f.state().interactive.is_active());
    hand.moves(&mut f, 0, 208.0, 160.0);
    assert_eq!(f.state().cursor_shown(), CursorImageStatus::Hidden);
    hand.up(&mut f, 0);
    assert_eq!(origin(&f, id), (200.0, 150.0));
    assert_eq!(told(&mut f, &mut client), (vec![], vec![]), "kokeWM's own");
    assert_at_rest(&f);

    // 10 off the right edge, and 10 off both at the corner.
    for (x, y) in [(280.0, 190.0), (280.0, 239.0)] {
        let before = f.state().windows.rect(id).expect("a window");
        hand.down(&mut f, 0, x, y);
        assert!(f.state().interactive.is_active(), "({x}, {y})");
        hand.moves(&mut f, 0, x + 40.0, y + 30.0);
        hand.up(&mut f, 0);
        assert!(!f.state().interactive.is_active());
        let after = f.state().windows.rect(id).expect("a window");
        assert_eq!(after.origin(), before.origin(), "it grows, and stays");
        assert_at_rest(&f);
    }
    // Too far off, nothing is there.
    hand.down(&mut f, 0, 300.0, 190.0);
    assert!(!f.state().interactive.is_active());
    hand.up(&mut f, 0);
}

/// What is beside a frame goes before the frame's edge: a window's own rim is its own.
#[test]
fn a_finger_on_a_window_beside_a_frame_is_that_windows() {
    let (mut f, _framed, _, framed) = with_frame();
    let (mut beside, _) = aware(&mut f);
    let ids = window_ids(&f);
    let other = ids.into_iter().find(|id| *id != framed).expect("another");
    place_window(&mut f, other, 72.0, 0.0);
    let focused = f.state().windows.focus();
    assert_eq!(focused, Some(other));
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, 75.0, 20.0);
    assert!(!f.state().interactive.is_active());
    assert_eq!(downs(&fingers(&mut f, &mut beside)), 1);
    hand.up(&mut f, 0);
}

#[test]
fn a_finger_presses_a_button_of_the_frame_and_taken_back_does_not() {
    let (mut f, mut client, window, _) = with_frame();
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, 56.0, 16.0);
    hand.does(&mut f, &[(0, FingerAction::Cancel)]);
    f.roundtrip(&mut client).expect("a roundtrip");
    assert!(!client.close_requested(window), "taken back");
    assert_at_rest(&f);
    // The mouse's button is down as well.
    hand.down(&mut f, 0, 56.0, 16.0);
    f.button(BTN_LEFT, true);
    hand.does(&mut f, &[(0, FingerAction::Cancel)]);
    f.button(BTN_LEFT, false);
    f.roundtrip(&mut client).expect("a roundtrip");
    assert!(!client.close_requested(window), "taken back");
    assert_at_rest(&f);
    hand.down(&mut f, 0, 56.0, 16.0);
    hand.up(&mut f, 0);
    f.roundtrip(&mut client).expect("a roundtrip");
    assert!(client.close_requested(window));
    assert_at_rest(&f);
}

/// The screen takes one finger back, which takes all of them back: what goes up after it in
/// the same frame, or without a word, presses nothing.
#[test]
fn no_finger_presses_after_one_is_taken_back() {
    let (mut f, mut client, window, _) = with_frame();
    let mut hand = Hand::new(PANEL);
    let on_the_button = (0, FingerAction::Down(at(56.0, 16.0)));
    let elsewhere = |slot| (slot, FingerAction::Down(at(600.0, 400.0)));
    let frames: [&[&[(i32, FingerAction)]]; 4] = [
        &[
            &[on_the_button],
            &[elsewhere(1)],
            &[(1, FingerAction::Cancel), (0, FingerAction::Up)],
            &[(1, FingerAction::Up)],
        ],
        // It went up, and the screen lost that.
        &[&[on_the_button], &[elsewhere(0)], &[(0, FingerAction::Up)]],
        &[
            &[on_the_button, elsewhere(1)],
            &[
                elsewhere(2),
                (1, FingerAction::Cancel),
                (0, FingerAction::Up),
            ],
            &[(2, FingerAction::Up)],
        ],
        // The one that is taken back came down in that frame.
        &[
            &[on_the_button],
            &[
                elsewhere(1),
                elsewhere(2),
                (2, FingerAction::Cancel),
                (0, FingerAction::Up),
            ],
            &[(1, FingerAction::Up)],
        ],
    ];
    for frames in frames {
        for changes in frames {
            hand.does(&mut f, changes);
        }
        f.roundtrip(&mut client).expect("a roundtrip");
        assert!(!client.close_requested(window), "{frames:?}");
        assert_at_rest(&f);
    }
    // One that goes up before the other is taken back did press.
    hand.does(&mut f, &[on_the_button]);
    hand.does(&mut f, &[elsewhere(1)]);
    hand.does(&mut f, &[(0, FingerAction::Up), (1, FingerAction::Cancel)]);
    f.roundtrip(&mut client).expect("a roundtrip");
    assert!(client.close_requested(window));
    assert_at_rest(&f);
}

#[test]
fn mod_and_a_finger_move_the_window_of_a_client_that_takes_fingers() {
    let (mut f, mut client, _) = with_panel();
    let id = window_ids(&f)[0];
    f.key(KEY_LEFTMETA, true);
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, 10.0, 20.0);
    hand.moves(&mut f, 0, 60.0, 70.0);
    f.key(KEY_LEFTMETA, false);
    hand.up(&mut f, 0);
    assert_eq!(origin(&f, id), (50.0, 50.0));
    assert_eq!(told(&mut f, &mut client), (vec![], vec![]));
    assert_at_rest(&f);
}

#[test]
fn a_client_moves_and_resizes_its_window_by_a_fingers_press() {
    for resize in [false, true] {
        let (mut f, mut client, window) = with_panel();
        let id = window_ids(&f)[0];
        let mut hand = Hand::new(PANEL);
        hand.down(&mut f, 0, 60.0, 40.0);
        fingers(&mut f, &mut client);
        if resize {
            client
                .request_resize(window, ResizeEdge::BottomRight)
                .expect("a resize");
        } else {
            client.request_move(window).expect("a move");
        }
        f.roundtrip(&mut client).expect("a roundtrip");
        assert!(f.state().interactive.is_active());
        hand.moves(&mut f, 0, 160.0, 90.0);
        let (said, pointer) = told(&mut f, &mut client);
        assert_eq!(said.last(), Some(&Cancel), "kokeWM's from there: {said:?}");
        assert_eq!(pointer, []);
        hand.up(&mut f, 0);
        assert!(!f.state().interactive.is_active());
        if !resize {
            assert_eq!(origin(&f, id), (100.0, 50.0));
        }
        let (said, pointer) = told(&mut f, &mut client);
        assert!(!said.contains(&Up(0)), "{said:?}");
        assert_eq!(pointer, []);
        assert_at_rest(&f);
    }
}

/// Opens a menu of `parent` at (10, 10) on it, 100x50, with a grab on the client's latest
/// press.
fn open_menu(f: &mut Fixture, client: &mut TestClient, parent: PopupParent) -> ClientPopup {
    let spec = PopupSpec::at((10, 10), (100, 50));
    let popup = client.create_popup(parent, spec).expect("a popup");
    client.grab_popup(popup).expect("a grab");
    client.commit_popup(popup).expect("committed");
    f.roundtrip(client).expect("a roundtrip");
    let contents = ShmContents::SizedPattern {
        width: 100,
        height: 50,
    };
    client.ack_popup_and_attach(popup, contents).expect("drawn");
    f.roundtrip(client).expect("a roundtrip");
    popup
}

#[test]
fn a_menu_opened_by_a_finger_works_by_fingers_and_closes_by_one_elsewhere() {
    let (mut f, mut client, window) = with_panel();
    let mut hand = Hand::new(PANEL);
    // Opened while the finger is down, as by a long touch.
    hand.down(&mut f, 0, 12.0, 12.0);
    fingers(&mut f, &mut client);
    let menu = open_menu(&mut f, &mut client, PopupParent::Toplevel(window));
    assert!(f.state().popup_grab_focus().is_some());
    hand.moves(&mut f, 0, 13.0, 12.0);
    hand.up(&mut f, 0);
    let (said, pointer) = told(&mut f, &mut client);
    assert!(
        said.contains(&Up(0)) && !said.contains(&Cancel),
        "the touch goes on: {said:?}"
    );
    assert_eq!(pointer, []);
    assert!(f.state().popup_grab_focus().is_some());

    hand.down(&mut f, 0, 50.0, 30.0);
    hand.up(&mut f, 0);
    let (said, pointer) = told(&mut f, &mut client);
    let on_menu = Some(ClientSurface::Popup(menu));
    assert_eq!(said[0], Down(0, on_menu, 40.0, 20.0));
    assert_eq!(pointer, []);
    assert_eq!(client.popups_done(), [], "a touch on the menu keeps it");

    hand.down(&mut f, 0, 600.0, 400.0);
    hand.up(&mut f, 0);
    f.roundtrip(&mut client).expect("a roundtrip");
    assert_eq!(client.popups_done(), [menu]);
    assert_at_rest(&f);
}

#[test]
fn a_drag_goes_on_with_the_finger_and_drops_where_it_goes_up() {
    // `still`: the finger goes up without having moved since the drag began.
    for still in [false, true] {
        let (mut f, mut source, window) = with_panel();
        source.create_data_device().expect("a data device");
        let mut target = f.connect().expect("a client");
        target.create_data_device().expect("a data device");
        target.accept_drags(MIME);
        f.map_toplevel(&mut target).expect("a window");
        let ids = window_ids(&f);
        place_window(&mut f, ids[1], 200.0, 0.0);
        f.settle(&mut [&mut source, &mut target]).expect("settled");
        let mut hand = Hand::new(PANEL);
        hand.down(&mut f, 0, 10.0, 10.0);
        fingers(&mut f, &mut source);
        source
            .start_drag(window, MIME, b"by finger", false)
            .expect("a drag");
        f.settle(&mut [&mut source, &mut target]).expect("settled");
        assert!(f.state().drag.is_some());
        if !still {
            hand.moves(&mut f, 0, 100.0, 10.0);
            hand.moves(&mut f, 0, 210.0, 10.0);
            f.settle(&mut [&mut source, &mut target]).expect("settled");
        }
        hand.up(&mut f, 0);
        f.settle(&mut [&mut source, &mut target]).expect("settled");
        let events = target.drag_events().to_vec();
        assert_eq!(events.contains(&DragEvent::Drop), !still, "{events:?}");
        assert!(f.state().drag.is_none());
        let said = fingers(&mut f, &mut source);
        assert!(said.contains(&Cancel) && !said.contains(&Up(0)), "{said:?}");
        assert_at_rest(&f);
    }
}

/// Nobody dropped it: the session pauses, or the screen takes the finger back.
#[test]
fn a_drag_whose_finger_did_not_go_up_is_cancelled() {
    type Takes = (&'static str, fn(&mut Fixture, &mut Hand));
    let ends: [Takes; 4] = [
        ("a pause", |f, _| {
            f.state_mut().session_pausing();
            f.inject(InputEvent::PointerReset);
        }),
        ("the screen", |f, hand| {
            hand.does(f, &[(0, FingerAction::Cancel)]);
        }),
        ("the screen, the mouse's button down", |f, hand| {
            f.button(BTN_LEFT, true);
            hand.does(f, &[(0, FingerAction::Cancel)]);
            f.button(BTN_LEFT, false);
        }),
        ("the screen goes", |f, _| unplug(f, PANEL)),
    ];
    for (takes, (what, end)) in [true, false].into_iter().flat_map(|t| ends.map(|e| (t, e))) {
        let mut f = Fixture::new().expect("a fixture");
        plug(&mut f, touch_screen(PANEL, "a panel"));
        let mut source = f.connect().expect("a client");
        f.roundtrip(&mut source).expect("a roundtrip");
        if takes {
            source.take_touch().expect("the fingers");
        }
        let window = f.map_toplevel(&mut source).expect("a window");
        source.create_data_device().expect("a data device");
        let mut target = f.connect().expect("a client");
        target.create_data_device().expect("a data device");
        target.accept_drags(MIME);
        f.map_toplevel(&mut target).expect("a window");
        let ids = window_ids(&f);
        place_window(&mut f, ids[0], 0.0, 0.0);
        place_window(&mut f, ids[1], 200.0, 0.0);
        f.settle(&mut [&mut source, &mut target]).expect("settled");
        let mut hand = Hand::new(PANEL);
        hand.down(&mut f, 0, 10.0, 10.0);
        if !takes {
            hand.moves(&mut f, 0, 30.0, 10.0);
        }
        f.settle(&mut [&mut source, &mut target]).expect("settled");
        source
            .start_drag(window, MIME, b"by finger", false)
            .expect("a drag");
        f.settle(&mut [&mut source, &mut target]).expect("settled");
        hand.moves(&mut f, 0, 210.0, 10.0);
        f.settle(&mut [&mut source, &mut target]).expect("settled");
        assert!(matches!(
            target.drag_events()[..],
            [DragEvent::Enter { .. }, ..]
        ));

        end(&mut f, &mut hand);
        f.settle(&mut [&mut source, &mut target]).expect("settled");
        let events = target.drag_events();
        assert_eq!(events.last(), Some(&DragEvent::Leave), "{what}: {events:?}");
        assert!(!events.contains(&DragEvent::Drop), "{what}: {events:?}");
        let told = source.source_events();
        assert_eq!(
            told.last(),
            Some(&SourceEvent::Cancelled),
            "{what}: {told:?}"
        );
        assert!(f.state().drag.is_none(), "{what}");
        assert_at_rest(&f);
    }
}

#[test]
fn a_mode_that_opens_ends_the_touch_and_has_the_next_one() {
    let (mut f, mut client, _) = with_panel();
    workspaces(&mut f);
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, 10.0, 20.0);
    fingers(&mut f, &mut client);
    f.state_mut().open_expo();
    assert!(f.state().mode_owns_pointer(), "the expo is open");
    let (said, pointer) = told(&mut f, &mut client);
    assert_eq!(said.last(), Some(&Cancel), "{said:?}");
    hand.moves(&mut f, 0, 400.0, 300.0);
    hand.up(&mut f, 0);
    assert_eq!(pointer, []);
    assert!(f.state().mode_owns_pointer(), "it goes on");
    assert_at_rest(&f);

    // A tap on the second workspace shows it.
    settles(&mut f);
    hand.down(&mut f, 0, 960.0, 400.0);
    hand.up(&mut f, 0);
    let shown = f.state().windows.shown_group(f.output_id());
    assert_eq!(shown.map(|group| group.0), Some(2));
    assert_eq!(told(&mut f, &mut client), (vec![], vec![]));
    assert_at_rest(&f);
}

/// Ctrl+Alt and a finger turn the cube, kokeWM's own or a declared one: it shows the workspace
/// it is let go on, and the one before if nobody let go.
#[test]
fn a_cube_whose_finger_was_taken_back_shows_the_workspace_it_did() {
    let own = [BuiltIns::StandIn, BuiltIns::Retired];
    for (own, let_go) in own.into_iter().flat_map(|own| [(own, true), (own, false)]) {
        let (mut f, _client, _) = with_panel();
        workspaces(&mut f);
        if own == BuiltIns::Retired {
            f.state_mut().set_built_ins(own);
            f.state_mut().hold_the_default_package();
        }
        for key in [KEY_LEFTALT, KEY_LEFTCTRL] {
            f.key(key, true);
        }
        let mut hand = Hand::new(PANEL);
        hand.down(&mut f, 0, 400.0, 300.0);
        assert!(f.state().mode_owns_pointer(), "the cube is open");
        hand.moves(&mut f, 0, 250.0, 300.0);
        if let_go {
            hand.up(&mut f, 0);
        } else {
            hand.does(&mut f, &[(0, FingerAction::Cancel)]);
        }
        let shown = f.state().windows.shown_group(f.output_id());
        let expected = if let_go { 2 } else { 1 };
        assert_eq!(shown.map(|group| group.0), Some(expected), "{own:?}");
        settles(&mut f);
        assert_eq!(f.state().overview_shown(), None, "{own:?}: it closed");
        assert_at_rest(&f);
    }
}

/// Asks for a pick of `kind`: its caller's reply.
fn pick(f: &mut Fixture, kind: PickKind) -> Reply<PickResult> {
    let (answer, reply) = Reply::channel();
    let id = PickId::from_raw(1);
    f.state_mut().begin_pick(PickRequest { id, kind }, answer);
    reply
}

fn picked(reply: Reply<PickResult>) -> Result<PickResult, ReplyError> {
    reply.wait_blocking(std::time::Duration::ZERO)
}

#[test]
fn a_finger_selects_the_area_of_a_pick_and_taken_back_selects_none() {
    let (mut f, _client, _) = with_panel();
    let reply = pick(&mut f, PickKind::Area);
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, 600.0, 400.0);
    hand.moves(&mut f, 0, 700.0, 500.0);
    hand.does(&mut f, &[(0, FingerAction::Cancel)]);
    assert_at_rest(&f);
    assert!(f.state().screenshot_owns_input(), "it goes on");
    hand.down(&mut f, 0, 100.0, 50.0);
    hand.moves(&mut f, 0, 300.0, 200.0);
    hand.up(&mut f, 0);
    let area = ShotArea {
        x: 100,
        y: 50,
        width: 200,
        height: 150,
    };
    assert_eq!(picked(reply), Ok(Ok(Picked::Area(area))));
    assert_at_rest(&f);
}

/// Another button of the mouse, or the same one, is down as the finger is taken back.
#[test]
fn an_area_whose_finger_was_taken_back_is_not_chosen_by_a_mouse() {
    for button in [BTN_MIDDLE, BTN_LEFT] {
        let (mut f, _client, _) = with_panel();
        let reply = pick(&mut f, PickKind::Area);
        let mut hand = Hand::new(PANEL);
        hand.down(&mut f, 0, 600.0, 400.0);
        hand.moves(&mut f, 0, 700.0, 500.0);
        f.button(button, true);
        hand.does(&mut f, &[(0, FingerAction::Cancel)]);
        let still: Vec<u32> = (button != BTN_LEFT).then_some(button).into_iter().collect();
        assert_eq!(f.state().input.buttons(), still, "its own button is down");
        f.button(button, false);
        assert!(f.state().screenshot_owns_input(), "it goes on: {button}");
        assert_at_rest(&f);
        hand.down(&mut f, 0, 100.0, 50.0);
        hand.moves(&mut f, 0, 300.0, 200.0);
        hand.up(&mut f, 0);
        let area = ShotArea {
            x: 100,
            y: 50,
            width: 200,
            height: 150,
        };
        assert_eq!(picked(reply), Ok(Ok(Picked::Area(area))));
    }
}

fn show_controls(f: &mut Fixture) {
    let id = f.output_id();
    let state = f.state_mut();
    assert!(!state.agent_panels(id).is_empty());
    let frame = crate::output::FrameId(state.agent_revision());
    state.agent_submitted(id, frame);
    state.agent_shown(id, frame);
}

#[test]
fn a_finger_works_an_agents_panel_whatever_the_policy_does_and_nothing_the_agent_has() {
    for waits in [false, true] {
        let (mut f, mut client, _) = with_panel();
        let id = window_ids(&f)[0];
        place_window(&mut f, id, 500.0, 400.0);
        let peer = f.state_mut().agent_connect(200).expect("an agent");
        let scope = Scope::Window(id);
        f.state_mut().agent_propose(peer, scope).expect("asked");
        show_controls(&mut f);
        let revision = f.state().agent_revision();
        f.state_mut().agent_decide(revision, Decision::Allow);
        show_controls(&mut f);

        let mut hand = Hand::new(PANEL);
        hand.down(&mut f, 0, 510.0, 420.0);
        hand.moves(&mut f, 0, 520.0, 420.0);
        hand.up(&mut f, 0);
        assert_eq!(told(&mut f, &mut client), (vec![], vec![]), "the agent's");
        assert!(f.state().agent_blocked(id));

        let points = (0..200).flat_map(|y| (0..320).map(move |x| (x, y)));
        let take = points
            .map(|(x, y)| Point::new(f64::from(x) * 4.0 + 1.0, f64::from(y) * 4.0 + 1.0))
            .find(|at| {
                let button = f.state().agent_button_at(*at);
                matches!(button, Some((_, Decision::Take(_))))
            })
            .expect("a button that takes it back");
        let awaited = waits.then(|| f.state_mut().policy.pretend_awaiting());
        hand.down(&mut f, 0, take.x(), take.y());
        assert!(!f.state().agent_blocked(id), "at once: {waits}");
        hand.up(&mut f, 0);
        assert!(!f.state().agent_input_busy(), "no press is left");
        if let Some(awaited) = awaited {
            f.state_mut().policy.pretend_answered(awaited);
        }
        assert_eq!(told(&mut f, &mut client), (vec![], vec![]));
        assert_at_rest(&f);
    }
}

/// The dot that shows where the pointer is on the controls is a mouse's.
#[test]
fn no_dot_shows_under_a_finger_on_an_agents_panel() {
    let (mut f, _client, _) = with_panel();
    let id = window_ids(&f)[0];
    let peer = f.state_mut().agent_connect(200).expect("an agent");
    (f.state_mut().agent_propose(peer, Scope::Window(id))).expect("asked");
    show_controls(&mut f);
    let output = f.output_id();
    let shown = |f: &mut Fixture| f.state_mut().agent_panels(output).len();
    let bare = shown(&mut f);
    let points = (0..200).flat_map(|y| (0..320).map(move |x| (x, y)));
    let at = points
        .map(|(x, y)| Point::new(f64::from(x) * 4.0 + 1.0, f64::from(y) * 4.0 + 1.0))
        .find(|at| f.state().pointer_over_panel(*at) && f.state().agent_button_at(*at).is_none())
        .expect("a place on the panel");
    f.pointer_at(at.x(), at.y());
    assert_eq!(shown(&mut f), bare + 1);
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, at.x(), at.y());
    assert_eq!(shown(&mut f), bare);
    hand.up(&mut f, 0);
    assert_eq!(shown(&mut f), bare);
}

/// An agent's own devices wait for the user's finger to leave its client.
#[test]
fn a_touch_keeps_agents_waiting() {
    let (mut f, _client, _) = with_panel();
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, 10.0, 10.0);
    assert!(f.state().agent_input_busy());
    hand.up(&mut f, 0);
    assert!(!f.state().agent_input_busy());
}

/// The mouse holds something: the finger is its client's alone.
#[test]
fn a_finger_beside_a_mouses_button_moves_no_pointer() {
    let (mut f, mut client, _) = with_panel();
    let (mut other, _) = aware(&mut f);
    let ids = window_ids(&f);
    place_window(&mut f, ids[0], 0.0, 0.0);
    place_window(&mut f, ids[1], 600.0, 400.0);
    f.pointer_at(610.0, 410.0);
    f.button(BTN_LEFT, true);
    told(&mut f, &mut other);
    let focused = f.state().windows.focus();
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, 10.0, 10.0);
    hand.moves(&mut f, 0, 20.0, 10.0);
    hand.up(&mut f, 0);
    assert_eq!(f.state().pointer_location(), Point::new(610.0, 410.0));
    assert_eq!(f.state().windows.focus(), focused);
    assert_eq!(downs(&fingers(&mut f, &mut client)), 1);
    assert_eq!(f.state().input.buttons(), [BTN_LEFT]);
    f.button(BTN_LEFT, false);
    let released = SeatEvent::Button {
        button: BTN_LEFT,
        pressed: false,
    };
    assert_eq!(told(&mut f, &mut other).1, [released]);
    assert_at_rest(&f);
}

#[test]
fn a_finger_stays_its_clients_as_the_menu_it_opened_closes() {
    let (mut f, mut client, window) = with_panel();
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, 12.0, 12.0);
    fingers(&mut f, &mut client);
    let menu = open_menu(&mut f, &mut client, PopupParent::Toplevel(window));
    hand.moves(&mut f, 0, 13.0, 12.0);
    told(&mut f, &mut client);
    client.destroy_popup(menu).expect("closed");
    f.roundtrip(&mut client).expect("a roundtrip");
    assert!(f.state().popup_grab_focus().is_none());
    hand.moves(&mut f, 0, 14.0, 12.0);
    hand.moves(&mut f, 0, 15.0, 12.0);
    hand.up(&mut f, 0);
    let (said, pointer) = told(&mut f, &mut client);
    let expected = [
        Motion(0, 14.0, 12.0),
        Frame,
        Motion(0, 15.0, 12.0),
        Frame,
        Up(0),
        Frame,
    ];
    assert_eq!((said, pointer), (expected.to_vec(), vec![]));
    assert_at_rest(&f);
}

/// A press beside a menu closes it, whoever's it is, and a finger on a client that takes
/// fingers is one all the same: the next one makes a pinch with it.
#[test]
fn a_finger_beside_another_clients_menu_closes_it_and_is_a_finger() {
    let (mut f, mut client, _) = with_panel();
    let (mut other, window) = aware(&mut f);
    let ids = window_ids(&f);
    place_window(&mut f, ids[1], 600.0, 400.0);
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, 612.0, 412.0);
    fingers(&mut f, &mut other);
    let menu = open_menu(&mut f, &mut other, PopupParent::Toplevel(window));
    hand.up(&mut f, 0);
    assert!(f.state().popup_grab_focus().is_some());
    told(&mut f, &mut client);

    hand.down(&mut f, 0, 10.0, 10.0);
    hand.down(&mut f, 1, 30.0, 10.0);
    f.roundtrip(&mut other).expect("a roundtrip");
    assert_eq!(other.popups_done(), [menu]);
    let (said, pointer) = told(&mut f, &mut client);
    assert_eq!((downs(&said), pointer), (2, vec![]), "{said:?}");
    assert_eq!(f.state().windows.focus(), Some(ids[0]));
    hand.up(&mut f, 0);
    hand.up(&mut f, 1);
    assert_at_rest(&f);
}

#[test]
fn a_finger_extends_the_shown_pair_on_release() {
    let (mut f, _client, _) = with_panel();
    let warning = crate::app::input::tests::extension::Warning::present(&mut f);
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, warning.at.x(), warning.at.y());
    warning.unchanged(&mut f);
    hand.up(&mut f, 0);
    warning.renewed(&mut f);
}

#[test]
fn resting_pointer_does_not_hold_back_a_finger() {
    let (mut f, _client, _) = with_panel();
    let overlap = crate::app::input::tests::extension::Overlap::open(&mut f);
    f.pointer_at(840., 92.);
    overlap.release_view(&mut f);
    let mut hand = Hand::new(PANEL);
    hand.down(&mut f, 0, 840., 92.);
    hand.up(&mut f, 0);
    overlap.check(&mut f, true);
}

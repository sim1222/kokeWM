// SPDX-License-Identifier: GPL-3.0-or-later
//! A tool as the pointer: on clients that take no tablet, and on what is kokeWM's own, whose
//! press a client that has the tool loses it for.

use std::time::Duration;

use smithay::input::pointer::CursorIcon;

use koke_policy::contract::{Command, GridCell, GroupDecl, GroupId, PolicyOutputId};
use koke_time::Clock as _;

use super::*;
use crate::app::clock::pinned::Pin;
use crate::app::input::{Origin, handle_from, release_held};
use crate::app::policy::bridge::policy_window;
use crate::config::parse;
use crate::testkit::client::{ClientSurface, DecorationMode, LayerSpec};
use crate::testkit::input_codes::{
    BTN_LEFT, BTN_RIGHT, BTN_STYLUS, BTN_STYLUS2, KEY_A, KEY_LEFTMETA,
};
use smithay::input::pointer::CursorImageStatus;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::KeyboardInteractivity;

const BTN_MIDDLE: u32 = 0x112;

fn button(button: u32, pressed: bool) -> SeatEvent {
    SeatEvent::Button { button, pressed }
}

fn motion(x: f64, y: f64) -> SeatEvent {
    SeatEvent::Motion { x, y }
}

fn origin(f: &Fixture, id: WindowId) -> (f64, f64) {
    let at = f.state().windows.rect(id).expect("a window").origin();
    (at.x(), at.y())
}

/// Whether a client that has the tool lost it within `said`.
fn left(said: &[ToolSaid]) -> bool {
    said.contains(&ToolSaid::ProximityOut)
}

#[test]
fn a_client_without_tablets_gets_a_mouse() {
    let (mut f, mut client, window) = without_support();
    let mut pen = Hand::pen();
    pen.comes(&mut f, 10.0, 20.0);
    pen.tip(&mut f, true);
    pen.moves(&mut f, 12.0, 20.0);
    pen.tip(&mut f, false);
    pen.button(&mut f, BTN_STYLUS, true);
    pen.button(&mut f, BTN_STYLUS, false);
    pen.button(&mut f, BTN_STYLUS2, true);
    pen.button(&mut f, BTN_STYLUS2, false);
    pen.goes(&mut f);
    let (said, pointer) = told(&mut f, &mut client);
    assert_eq!(said, []);
    assert_eq!(
        pointer,
        [
            SeatEvent::PointerEnter {
                surface: Some(window),
                x: 10.0,
                y: 20.0
            },
            button(BTN_LEFT, true),
            motion(12.0, 20.0),
            button(BTN_LEFT, false),
            button(BTN_RIGHT, true),
            button(BTN_RIGHT, false),
            button(BTN_MIDDLE, true),
            button(BTN_MIDDLE, false),
        ]
    );
}

#[test]
fn the_pens_buttons_are_the_configurations_and_a_wheel_scrolls() {
    let (mut f, mut client, _) = without_support();
    let text = "[input.tablet]\nbuttons = ['middle', 'none', 'forward']";
    f.use_config(parse(text).expect("valid"));
    let mut pen = Hand::pen();
    pen.comes(&mut f, 10.0, 20.0);
    told(&mut f, &mut client);
    for code in [BTN_STYLUS, BTN_STYLUS2, 0x149, 0x100] {
        pen.button(&mut f, code, true);
        pen.button(&mut f, code, false);
    }
    pen.wheel = (15.0, 1);
    pen.does(&mut f, ToolAction::Axis);
    let (_, pointer) = told(&mut f, &mut client);
    assert_eq!(
        pointer[..4],
        [
            button(BTN_MIDDLE, true),
            button(BTN_MIDDLE, false),
            button(0x114, true),
            button(0x114, false),
        ]
    );
    assert!(
        pointer.contains(&SeatEvent::Axis {
            horizontal: false,
            value: 15.0
        }),
        "{pointer:?}"
    );
}

#[test]
fn a_mouse_takes_the_pointer_back_but_not_from_a_stroke() {
    let (mut f, mut client, window) = with_tablet();
    let mut pen = Hand::pen();
    pen.comes(&mut f, 10.0, 20.0);
    told(&mut f, &mut client);
    f.pointer_at(30.0, 30.0);
    f.button(BTN_LEFT, true);
    f.button(BTN_LEFT, false);
    let (said, pointer) = told(&mut f, &mut client);
    assert_eq!(said, [], "the pen stays where it hovers");
    assert_eq!(
        pointer[pointer.len() - 3..],
        [
            motion(30.0, 30.0),
            button(BTN_LEFT, true),
            button(BTN_LEFT, false)
        ]
    );

    // An axis alone leaves the pointer to the mouse; a movement takes it.
    pen.axes.distance = Some(0.25);
    pen.does(&mut f, ToolAction::Axis);
    assert_eq!(f.state().pointer_location(), Point::new(30.0, 30.0));
    pen.moves(&mut f, 11.0, 20.0);
    let (_, pointer) = told(&mut f, &mut client);
    let leaves = SeatEvent::PointerLeave {
        surface: Some(window),
    };
    assert_eq!(pointer, [leaves]);
    assert_eq!(f.state().pointer_location(), Point::new(11.0, 20.0));

    pen.tip(&mut f, true);
    told(&mut f, &mut client);
    f.pointer_by(5.0, 5.0);
    f.button(BTN_RIGHT, true);
    f.button(BTN_LEFT, true);
    f.button(BTN_RIGHT, false);
    pen.moves(&mut f, 12.0, 20.0);
    f.button(BTN_LEFT, false);
    let (said, pointer) = told(&mut f, &mut client);
    assert_eq!(said, [ToolSaid::Motion(12.0, 20.0), ToolSaid::Frame]);
    assert_eq!(pointer, [], "the mouse's presses in a stroke are nobody's");
    pen.tip(&mut f, false);
    let (said, pointer) = told(&mut f, &mut client);
    assert!(said.contains(&ToolSaid::Up) && !left(&said));
    assert_eq!(pointer, []);
    assert!(f.state().input.buttons().is_empty());
    assert!(!f.state().seat.pointer.is_grabbed());
}

#[test]
fn a_tip_drags_and_resizes_by_the_decoration_kokewm_draws() {
    let mut f = Fixture::new().expect("a fixture");
    plug(&mut f, tablet(TABLET, "a tablet"));
    let mut client = f.connect().expect("a client");
    client.take_tablets().expect("the tablets");
    let window = client.create_toplevel_without_commit().expect("a toplevel");
    client
        .decorate(window, Some(DecorationMode::Server))
        .expect("a decoration");
    client.commit(window).expect("committed");
    f.roundtrip(&mut client).expect("a roundtrip");
    client.ack_configure_and_attach(window).expect("mapped");
    f.roundtrip(&mut client).expect("a roundtrip");
    let id = window_ids(&f)[0];
    let start = origin(&f, id);
    let mut pen = Hand::pen();

    // On the client's part the client has the pen, on the title bar kokeWM.
    pen.comes(&mut f, start.0 + 30.0, start.1 + 50.0);
    assert!(!left(&told(&mut f, &mut client).0));
    pen.moves(&mut f, start.0 + 8.0, start.1 + 10.0);
    assert!(left(&told(&mut f, &mut client).0));
    pen.tip(&mut f, true);
    pen.moves(&mut f, start.0 + 108.0, start.1 + 60.0);
    pen.tip(&mut f, false);
    assert_eq!(origin(&f, id), (start.0 + 100.0, start.1 + 50.0));
    let (said, pointer) = told(&mut f, &mut client);
    assert_eq!((said, pointer), (vec![], vec![]), "all of it was kokeWM's");

    let size = f.state().windows.rect(id).expect("a window").size();
    let corner = (
        start.0 + 100.0 + size.w() - 1.0,
        start.1 + 50.0 + size.h() - 1.0,
    );
    pen.moves(&mut f, corner.0, corner.1);
    assert!(
        matches!(f.state().cursor_shown(), CursorImageStatus::Named(shape) if shape != CursorIcon::Default),
        "the edge's cursor"
    );
    pen.tip(&mut f, true);
    assert!(f.state().interactive.is_active());
    pen.tip(&mut f, false);
    assert!(!f.state().interactive.is_active());
}

#[test]
fn mod_and_the_tip_move_the_window_of_a_client_that_had_the_pen() {
    let (mut f, mut client, window) = with_tablet();
    let id = window_ids(&f)[0];
    let mut pen = Hand::pen();
    pen.comes(&mut f, 10.0, 20.0);
    told(&mut f, &mut client);
    f.key(KEY_LEFTMETA, true);
    pen.tip(&mut f, true);
    pen.moves(&mut f, 60.0, 70.0);
    f.key(KEY_LEFTMETA, false);
    let (said, pointer) = told(&mut f, &mut client);
    assert!(left(&said) && !said.contains(&ToolSaid::Down), "{said:?}");
    assert_eq!(pointer, []);
    pen.tip(&mut f, false);
    assert_eq!(origin(&f, id), (50.0, 50.0));
    let (said, pointer) = told(&mut f, &mut client);
    let back = ToolSaid::ProximityIn(Some(ClientSurface::Toplevel(window)), 0);
    assert_eq!(said[0], back, "it gets the pen again after it");
    assert_eq!(pointer, []);
}

#[test]
fn an_overview_mode_has_the_pen_while_it_is_open() {
    let (mut f, mut client, _) = with_tablet();
    f.bypass_trial_markers();
    let grid = (0..2).map(|column| GroupDecl {
        id: GroupId(column + 1),
        name: format!("{column}"),
        output: None,
        cell: Some(GridCell { column, row: 0 }),
    });
    let output = PolicyOutputId(f.output_id().0);
    let window = policy_window(window_ids(&f)[0]);
    f.state_mut().apply_commands(
        vec![
            Command::DeclareGroups(grid.collect()),
            Command::SetGroup {
                id: window,
                group: Some(GroupId(1)),
            },
            Command::ActivateGroup {
                output,
                group: GroupId(1),
                transition: None,
            },
        ],
        2,
    );
    let mut pen = Hand::pen();
    pen.comes(&mut f, 10.0, 20.0);
    pen.tip(&mut f, true);
    told(&mut f, &mut client);
    f.state_mut().open_expo();
    assert!(f.state().mode_owns_pointer(), "the expo is open");
    let (said, pointer) = told(&mut f, &mut client);
    assert!(said.contains(&ToolSaid::Up) && left(&said), "{said:?}");
    pen.moves(&mut f, 11.0, 20.0);
    pen.tip(&mut f, false);
    pen.tip(&mut f, true);
    pen.tip(&mut f, false);
    assert_eq!(pointer, []);
    let (said, pointer) = told(&mut f, &mut client);
    assert_eq!((said, pointer), (vec![], vec![]));
}

#[test]
fn a_panel_gets_the_pen_as_a_window_does() {
    let mut f = Fixture::new().expect("a fixture");
    plug(&mut f, tablet(TABLET, "a tablet"));
    for takes in [true, false] {
        let mut client = f.connect().expect("a client");
        if takes {
            client.take_tablets().expect("the tablets");
        }
        let mut spec = LayerSpec::top_panel(Layer::Top, 30);
        spec.keyboard = KeyboardInteractivity::OnDemand;
        let panel = client.create_layer_surface(&spec).expect("a panel");
        f.roundtrip(&mut client).expect("a roundtrip");
        client.ack_layer_and_attach(panel).expect("drawn");
        f.roundtrip(&mut client).expect("a roundtrip");
        told(&mut f, &mut client);
        let mut pen = Hand::pen();
        pen.comes(&mut f, 400.0, 10.0);
        pen.tip(&mut f, true);
        pen.tip(&mut f, false);
        pen.goes(&mut f);
        let (said, pointer) = told(&mut f, &mut client);
        assert_eq!(said.contains(&ToolSaid::Down), takes, "{said:?}");
        assert_eq!(pointer.contains(&button(BTN_LEFT, true)), !takes);
        assert_eq!(
            client.keyboard_focus(),
            Some(ClientSurface::Layer(panel)),
            "as by a click"
        );
        f.disconnect(client).expect("gone");
    }
}

#[test]
fn the_lock_gets_the_pointer_alone_and_the_desktop_nothing() {
    let (mut f, mut client, _) = with_tablet();
    let mut pen = Hand::pen();
    pen.comes(&mut f, 10.0, 20.0);
    pen.tip(&mut f, true);
    told(&mut f, &mut client);
    let mut locker = lock(&mut f);
    let (said, pointer) = told(&mut f, &mut client);
    assert!(said.contains(&ToolSaid::Up) && left(&said), "{said:?}");
    assert_eq!(pointer, []);

    pen.tip(&mut f, false);
    pen.moves(&mut f, 100.0, 100.0);
    pen.tip(&mut f, true);
    pen.tip(&mut f, false);
    let (said, pointer) = told(&mut f, &mut locker);
    assert_eq!(said, [], "though it takes tablets");
    assert_eq!(
        pointer[pointer.len() - 3..],
        [
            motion(100.0, 100.0),
            button(BTN_LEFT, true),
            button(BTN_LEFT, false)
        ]
    );
    let (said, pointer) = told(&mut f, &mut client);
    assert_eq!((said, pointer), (vec![], vec![]));

    unlock(&mut f, &mut locker);
    pen.moves(&mut f, 12.0, 20.0);
    let (said, _) = told(&mut f, &mut client);
    assert!(said.contains(&ToolSaid::Motion(12.0, 20.0)), "{said:?}");
}

#[test]
fn what_an_agent_has_gets_nothing_of_the_pen() {
    for desktop in [false, true] {
        for takes in [true, false] {
            let (mut f, mut client, _) = if takes {
                with_tablet()
            } else {
                without_support()
            };
            let id = window_ids(&f)[0];
            place_window(&mut f, id, 500.0, 400.0);
            let mut pen = Hand::pen();
            pen.comes(&mut f, 510.0, 420.0);
            told(&mut f, &mut client);
            assert!(!f.state().agent_input_busy(), "a pen that hovers is no use");
            let scope = if desktop {
                Scope::Desktop
            } else {
                Scope::Window(id)
            };
            delegate(&mut f, scope);
            let (said, _) = told(&mut f, &mut client);
            assert_eq!(left(&said), takes, "it leaves as the agent gets it");
            pen.moves(&mut f, 511.0, 420.0);
            pen.tip(&mut f, true);
            pen.moves(&mut f, 520.0, 420.0);
            pen.tip(&mut f, false);
            pen.button(&mut f, BTN_STYLUS, true);
            pen.button(&mut f, BTN_STYLUS, false);
            pen.wheel = (15.0, 1);
            pen.does(&mut f, ToolAction::Axis);
            pen.goes(&mut f);
            let (said, pointer) = told(&mut f, &mut client);
            assert_eq!((said, pointer), (vec![], vec![]), "{desktop} {takes}");
            assert!(!f.state().agent_input_busy(), "no press is left");
        }
    }
}

#[test]
fn the_pen_works_an_agents_panel_whatever_the_policy_does() {
    for waits in [false, true] {
        let (mut f, mut client, _) = with_tablet();
        let id = window_ids(&f)[0];
        place_window(&mut f, id, 500.0, 400.0);
        delegate(&mut f, Scope::Window(id));
        let take = take_back(&f);
        let mut pen = Hand::pen();
        pen.comes(&mut f, take.x() - 1.0, take.y());
        let awaited = waits.then(|| f.state_mut().policy.pretend_awaiting());
        // The tip comes down a little beside where the pen was.
        pen.aims(take.x(), take.y()).tip(&mut f, true);
        assert!(!f.state().agent_blocked(id), "taken back at once: {waits}");
        pen.tip(&mut f, false);
        assert!(!f.state().agent_input_busy(), "no press is left");
        if let Some(awaited) = awaited {
            f.state_mut().policy.pretend_answered(awaited);
        }
        let (said, pointer) = told(&mut f, &mut client);
        assert_eq!((said, pointer), (vec![], vec![]));
    }
}

#[test]
fn a_mouses_button_and_a_remote_one_leave_the_pen_its_own_press() {
    let (mut f, mut client, _) = with_tablet();
    let mut other = f.connect().expect("a client");
    f.map_toplevel(&mut other).expect("a window");
    let [id, agents] = window_ids(&f)[..] else {
        panic!("two windows")
    };
    place_window(&mut f, id, 0.0, 0.0);
    place_window(&mut f, agents, 500.0, 400.0);
    delegate(&mut f, Scope::Window(agents));
    // The mouse's is held on what the agent has, where the controls took it.
    f.pointer_at(510.0, 420.0);
    f.button(BTN_LEFT, true);
    let mut pen = Hand::pen();
    pen.comes(&mut f, 10.0, 20.0);
    told(&mut f, &mut client);
    pen.tip(&mut f, true);
    pen.tip(&mut f, false);
    let (said, _) = told(&mut f, &mut client);
    assert!(said.contains(&ToolSaid::Down) && !left(&said), "{said:?}");
    f.button(BTN_LEFT, false);
    assert!(!f.state().agent_input_busy());

    // A remote pointer's keeps the user's pen from no panel.
    let remote = |f: &mut Fixture, pressed| {
        let event = InputEvent::VirtualButton {
            pointer: 5,
            button: BTN_LEFT,
            pressed,
            time_us: 0,
        };
        handle_from(f.state_mut(), event, Origin::VirtualPointer);
    };
    remote(&mut f, true);
    assert_eq!(f.state().input.buttons(), [BTN_LEFT]);
    let take = take_back(&f);
    pen.comes(&mut f, take.x(), take.y());
    pen.tip(&mut f, true);
    assert!(!f.state().agent_blocked(agents), "taken back");
    pen.tip(&mut f, false);
    remote(&mut f, false);
    assert!(!f.state().agent_input_busy());
}

#[test]
fn a_press_that_waited_for_the_policy_approves_nothing() {
    let (mut f, _client, _) = with_tablet();
    let id = window_ids(&f)[0];
    place_window(&mut f, id, 500.0, 400.0);
    let peer = f.state_mut().agent_connect(200).expect("an agent");
    f.state_mut()
        .agent_propose(peer, Scope::Window(id))
        .expect("asked");
    show_controls(&mut f);
    let allow = find(|at| {
        (f.state().agent_button_at(at)).is_some_and(|(_, d)| matches!(d, Decision::Allow))
    });
    let beside = find(|at| f.state().agent_panel_at(at) && f.state().agent_button_at(at).is_none());
    let armed = f.state().clock.now().checked_add(Duration::from_secs(1));
    let _armed = Pin::at(armed.expect("a time"));
    let mut pen = Hand::pen();
    pen.comes(&mut f, allow.x(), allow.y());
    pen.tip(&mut f, true);
    assert!(f.state().agent_cued().is_some_and(|(_, cue)| cue.pressed));
    // A key waits, and behind it the way off the button, the release and the next press.
    let awaited = f.state_mut().policy.pretend_awaiting();
    f.key(KEY_A, true);
    pen.moves(&mut f, beside.x(), beside.y());
    pen.tip(&mut f, false);
    pen.tip(&mut f, true);
    f.state_mut().policy.pretend_answered(awaited);
    release_held(f.state_mut());
    f.key(KEY_A, false);
    pen.moves(&mut f, allow.x(), allow.y());
    pen.tip(&mut f, false);
    assert!(!f.state().agent_blocked(id), "it began beside the button");
    assert!(!f.state().agent_input_busy());

    pen.tip(&mut f, true);
    pen.tip(&mut f, false);
    assert!(f.state().agent_blocked(id), "a whole tap on it approves");
}

#[test]
fn a_pen_that_hovers_does_not_disturb_what_a_mouse_holds() {
    let (mut f, mut client, window) = with_tablet();
    let id = window_ids(&f)[0];
    let mut pen = Hand::pen();
    pen.comes(&mut f, 600.0, 400.0);
    f.pointer_at(10.0, 20.0);
    f.button(BTN_LEFT, true);
    f.roundtrip(&mut client).expect("a roundtrip");
    client.request_move(window).expect("a move");
    f.roundtrip(&mut client).expect("a roundtrip");
    let before = origin(&f, id);
    f.pointer_at(20.0, 20.0);
    pen.moves(&mut f, 601.0, 400.0);
    pen.tip(&mut f, true);
    pen.moves(&mut f, 602.0, 400.0);
    pen.tip(&mut f, false);
    assert_eq!(origin(&f, id), (before.0 + 10.0, before.1));
    assert_eq!(f.state().input.buttons(), [BTN_LEFT], "the mouse's");
    f.button(BTN_LEFT, false);
    pen.moves(&mut f, 603.0, 400.0);
    assert_eq!(f.state().pointer_location(), Point::new(603.0, 400.0));
}

#[test]
fn a_stroke_keeps_agents_waiting() {
    let (mut f, _client, _) = with_tablet();
    let mut pen = Hand::pen();
    pen.comes(&mut f, 10.0, 20.0);
    pen.button(&mut f, 0x149, true);
    assert!(f.state().agent_input_busy());
    pen.button(&mut f, 0x149, false);
    assert!(!f.state().agent_input_busy());
    let client = f.state().agent_pending_pointer();
    assert!(client.is_some(), "the client under the pen is the user's");
}

#[test]
fn events_held_for_the_policys_answer_come_in_order_and_the_axes_as_one() {
    let (mut f, mut client, _) = with_tablet();
    let mut pen = Hand::pen();
    pen.comes(&mut f, 10.0, 20.0);
    told(&mut f, &mut client);
    let awaited = f.state_mut().policy.pretend_awaiting();
    pen.moves(&mut f, 11.0, 20.0);
    pen.moves(&mut f, 12.0, 20.0);
    pen.tip(&mut f, true);
    pen.moves(&mut f, 13.0, 20.0);
    pen.moves(&mut f, 14.0, 20.0);
    pen.tip(&mut f, false);
    assert_eq!(told(&mut f, &mut client).0, []);
    f.state_mut().policy.pretend_answered(awaited);
    release_held(f.state_mut());
    let (said, _) = told(&mut f, &mut client);
    let said: Vec<_> = said
        .into_iter()
        .filter(|s| !matches!(s, ToolSaid::Pressure(_)))
        .collect();
    assert_eq!(
        said,
        [
            ToolSaid::Motion(12.0, 20.0),
            ToolSaid::Frame,
            ToolSaid::Down,
            ToolSaid::Frame,
            ToolSaid::Motion(14.0, 20.0),
            ToolSaid::Frame,
            ToolSaid::Up,
            ToolSaid::Motion(14.0, 20.0),
            ToolSaid::Frame,
        ]
    );
}

#[test]
fn a_wheel_waits_for_the_policys_answer_where_a_motion_does_not() {
    let (mut f, mut client, _) = without_support();
    let mut other = f.connect().expect("a client");
    f.map_toplevel(&mut other).expect("a window");
    let [id, agents] = window_ids(&f)[..] else {
        panic!("two windows")
    };
    place_window(&mut f, id, 0.0, 0.0);
    place_window(&mut f, agents, 500.0, 400.0);
    delegate(&mut f, Scope::Window(agents));
    let mut pen = Hand::pen();
    pen.comes(&mut f, 10.0, 20.0);
    told(&mut f, &mut client);
    let awaited = f.state_mut().policy.pretend_awaiting();
    pen.moves(&mut f, 11.0, 20.0);
    assert_eq!(told(&mut f, &mut client).1, [motion(11.0, 20.0)]);
    pen.wheel = (15.0, 1);
    pen.does(&mut f, ToolAction::Axis);
    assert_eq!(told(&mut f, &mut client).1, []);
    f.state_mut().policy.pretend_answered(awaited);
    release_held(f.state_mut());
    assert_ne!(told(&mut f, &mut client).1, [], "it scrolls");
}

#[test]
fn a_paused_session_lets_go_of_the_pen() {
    let (mut f, mut client, _) = with_tablet();
    let mut pen = Hand::pen();
    pen.comes(&mut f, 10.0, 20.0);
    pen.tip(&mut f, true);
    told(&mut f, &mut client);
    f.inject(InputEvent::PointerReset);
    let (said, _) = told(&mut f, &mut client);
    assert!(said.contains(&ToolSaid::Up) && left(&said), "{said:?}");
    assert!(f.state().input.buttons().is_empty());
    assert!(!f.state().agent_input_busy());
    // What it held goes up late, or comes again.
    pen.tip(&mut f, false);
    let (said, _) = told(&mut f, &mut client);
    assert!(!said.contains(&ToolSaid::Up), "{said:?}");
    pen.tip(&mut f, true);
    let (said, _) = told(&mut f, &mut client);
    assert!(said.contains(&ToolSaid::Down), "{said:?}");
}

#[test]
fn a_pen_extends_the_shown_pair_on_release() {
    let (mut f, _client, _) = with_tablet();
    let warning = crate::app::input::tests::extension::Warning::present(&mut f);
    let mut pen = Hand::pen();
    pen.comes(&mut f, warning.at.x(), warning.at.y());
    pen.tip(&mut f, true);
    warning.unchanged(&mut f);
    pen.tip(&mut f, false);
    warning.renewed(&mut f);
}

#[test]
fn resting_pointer_from_a_hovering_pen_must_reenter_extend() {
    let (mut f, _client, _) = with_tablet();
    let overlap = crate::app::input::tests::extension::Overlap::open(&mut f);
    let mut pen = Hand::pen();
    pen.comes(&mut f, 840., 92.);
    overlap.release_view(&mut f);
    pen.tip(&mut f, true);
    pen.tip(&mut f, false);
    overlap.check(&mut f, false);
    pen.moves(&mut f, 10., 10.);
    pen.moves(&mut f, 840., 92.);
    pen.tip(&mut f, true);
    pen.tip(&mut f, false);
    overlap.check(&mut f, true);
}

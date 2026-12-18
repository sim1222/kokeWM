// SPDX-License-Identifier: GPL-3.0-or-later
use koke_geom::Point;
use smithay::reexports::wayland_server::protocol::wl_seat::Capability;
use wayland_client::protocol::wl_pointer::{Axis, AxisRelativeDirection, AxisSource};

use super::*;
use crate::testkit::client::{ClientToplevel, SeatEvent, TestClient};
use crate::testkit::fixture::Fixture;
use crate::testkit::input_codes::{BTN_LEFT, BTN_RIGHT};

fn map(fixture: &mut Fixture, client: &mut TestClient) -> (ClientToplevel, Target) {
    let top = fixture.map_toplevel(client).unwrap();
    let state = fixture.state();
    let id = state.windows.world().stack[0];
    let surface = state.agent_root(id).unwrap();
    client.take_seat_events();
    (
        top,
        Target {
            id,
            surface,
            at: Point::new(30., 23.),
            origin: Point::new(24., 15.),
        },
    )
}

#[test]
fn changes_surface_before_scrolling_and_preserves_the_user_pointer() {
    let mut fixture = Fixture::new().unwrap();
    let mut client = fixture.connect_with_seat_version(9).unwrap();
    let (back, first) = map(&mut fixture, &mut client);
    let (front, second) = map(&mut fixture, &mut client);
    let state = fixture.state();
    let user = &state.seat.pointer;
    let before = (user.current_location(), user.current_focus());
    state
        .client_compositor_state(&first.surface.client().unwrap())
        .set_client_scale(2.);
    let mut pointer = Pointer::default();
    pointer.motion(state, &first).unwrap();
    pointer.scroll(state, &second, 0., -1.25).unwrap();
    pointer.clear();
    assert_eq!((user.current_location(), user.current_focus()), before);
    fixture.roundtrip(&mut client).unwrap();
    assert_eq!(
        client.seat_events(),
        [
            SeatEvent::PointerEnter {
                surface: Some(back),
                x: 12.,
                y: 16.
            },
            SeatEvent::PointerLeave {
                surface: Some(back)
            },
            SeatEvent::PointerEnter {
                surface: Some(front),
                x: 12.,
                y: 16.
            },
            SeatEvent::AxisSource(AxisSource::Continuous),
            SeatEvent::AxisRelativeDirection(
                Axis::VerticalScroll,
                AxisRelativeDirection::Identical
            ),
            SeatEvent::Axis {
                horizontal: false,
                value: -2.5
            },
            SeatEvent::AxisSource(AxisSource::Continuous),
            SeatEvent::AxisStop(Axis::VerticalScroll),
            SeatEvent::PointerLeave {
                surface: Some(front)
            },
        ]
    );
}

#[test]
fn a_rebound_legacy_pointer_gets_an_enter_before_its_first_axis() {
    let mut fixture = Fixture::new().unwrap();
    let mut client = fixture.connect_with_seat_version(4).unwrap();
    let (top, target) = map(&mut fixture, &mut client);
    let mut pointer = Pointer::default();
    pointer.motion(fixture.state(), &target).unwrap();
    let seat = fixture
        .state()
        .seat
        .seat
        .client_seats(&target.surface.client().unwrap())
        .pop()
        .unwrap();
    seat.capabilities(Capability::Keyboard);
    for _ in 0..2 {
        fixture.roundtrip(&mut client).unwrap();
    }
    assert!(pointer.motion(fixture.state(), &target).is_err());
    seat.capabilities(Capability::Keyboard | Capability::Pointer);
    for _ in 0..2 {
        fixture.roundtrip(&mut client).unwrap();
    }
    client.take_seat_events();
    pointer.scroll(fixture.state(), &target, 2., 0.).unwrap();
    fixture.roundtrip(&mut client).unwrap();
    assert_eq!(
        client.seat_events(),
        [
            SeatEvent::PointerEnter {
                surface: Some(top),
                x: 6.,
                y: 8.
            },
            SeatEvent::Axis {
                horizontal: true,
                value: 2.
            },
        ]
    );
}

#[test]
fn a_pointer_rebound_mid_chord_only_gets_releases_for_its_own_presses() {
    let mut fixture = Fixture::new().unwrap();
    let mut client = fixture.connect_with_seat_version(9).unwrap();
    let (top, target) = map(&mut fixture, &mut client);
    let mut pointer = Pointer::default();
    let state = fixture.state();
    pointer.button(state, &target, BTN_LEFT, true).unwrap();
    let seat = state
        .seat
        .seat
        .client_seats(&target.surface.client().unwrap())
        .pop()
        .unwrap();
    seat.capabilities(Capability::Keyboard);
    for _ in 0..2 {
        fixture.roundtrip(&mut client).unwrap();
    }
    seat.capabilities(Capability::Keyboard | Capability::Pointer);
    for _ in 0..2 {
        fixture.roundtrip(&mut client).unwrap();
    }
    client.take_seat_events();

    let state = fixture.state();
    pointer.button(state, &target, BTN_RIGHT, true).unwrap();
    pointer.button(state, &target, BTN_LEFT, false).unwrap();
    assert_eq!(pointer.held(), Some((target.id, target.surface.clone())));
    pointer.button(state, &target, BTN_RIGHT, false).unwrap();
    assert!(pointer.held().is_none());
    fixture.roundtrip(&mut client).unwrap();
    assert_eq!(
        client.seat_events(),
        [
            SeatEvent::PointerEnter {
                surface: Some(top),
                x: 6.,
                y: 8.
            },
            SeatEvent::Button {
                button: BTN_RIGHT,
                pressed: true
            },
            SeatEvent::Button {
                button: BTN_RIGHT,
                pressed: false
            },
        ]
    );
}

#[test]
fn releasing_a_grab_survives_an_unrepresentable_origin_change() {
    let mut f = Fixture::new().unwrap();
    let mut c = f.connect().unwrap();
    let (_, mut t) = map(&mut f, &mut c);
    let mut p = Pointer::default();
    p.button(f.state(), &t, BTN_LEFT, true).unwrap();
    t.origin = Point::new(-9_000_000., 0.);
    assert!(p.motion(f.state(), &t).is_err());
    p.button(f.state(), &t, BTN_LEFT, false).unwrap();
    f.roundtrip(&mut c).unwrap();
    assert!(c.seat_events().contains(&SeatEvent::Button {
        button: BTN_LEFT,
        pressed: false
    }));
}

#[test]
fn rejects_bad_input_before_enter_and_cancels_a_chord_without_releasing_it() {
    let mut fixture = Fixture::new().unwrap();
    let mut client = fixture.connect().unwrap();
    let (top, mut target) = map(&mut fixture, &mut client);
    let mut pointer = Pointer::default();
    let state = fixture.state();
    assert!(pointer.button(state, &target, BTN_LEFT, false).is_err());
    assert!(pointer.button(state, &target, 0x120, true).is_err());
    assert!(pointer.scroll(state, &target, 0., 0.).is_err());
    assert!(pointer.scroll(state, &target, f64::NAN, 0.).is_err());
    assert!(pointer.scroll(state, &target, 0., 4_194_304.).is_err());
    target.origin = Point::new(f64::INFINITY, 0.);
    assert!(pointer.motion(state, &target).is_err());
    assert!(pointer.held().is_none());
    fixture.roundtrip(&mut client).unwrap();
    assert!(client.take_seat_events().is_empty());

    let state = fixture.state();
    target.origin = Point::new(24., 15.);
    pointer.button(state, &target, BTN_LEFT, true).unwrap();
    assert!(pointer.button(state, &target, BTN_LEFT, true).is_err());
    target.origin = Point::new(25., 14.);
    pointer.button(state, &target, BTN_RIGHT, true).unwrap();
    pointer.button(state, &target, BTN_LEFT, false).unwrap();
    assert_eq!(pointer.held(), Some((target.id, target.surface.clone())));
    assert!(!state.seat.pointer.is_grabbed());
    pointer.clear();
    pointer.clear();
    assert!(pointer.held().is_none());
    fixture.roundtrip(&mut client).unwrap();
    assert_eq!(
        client.seat_events(),
        [
            SeatEvent::PointerEnter {
                surface: Some(top),
                x: 6.,
                y: 8.
            },
            SeatEvent::Button {
                button: BTN_LEFT,
                pressed: true
            },
            SeatEvent::Motion { x: 5., y: 9. },
            SeatEvent::Button {
                button: BTN_RIGHT,
                pressed: true
            },
            SeatEvent::Button {
                button: BTN_LEFT,
                pressed: false
            },
            SeatEvent::PointerLeave { surface: Some(top) },
        ]
    );
}

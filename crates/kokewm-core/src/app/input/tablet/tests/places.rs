// SPDX-License-Identifier: GPL-3.0-or-later
//! Where a tablet is on the desktop (`[input.tablet]`, the outputs' places, scales and
//! transforms), and where a tool is on a surface that is moved, turned or part of another.

use koke_geom::OutputFrame;

use super::*;
use crate::app::outputs::MirrorView;
use crate::app::shell::heads::served::outputs_snapshot;
use crate::app::shell::heads::{HeadView, Snapshot};
use crate::config::parse;
use crate::input::{Integration, OutputId};
use crate::testkit::client::{ClientSurface, ShmContents};
use crate::wm::Desk;

/// Uses `text` as `[input.tablet]`.
fn configure(f: &mut Fixture, text: &str) {
    let config = parse(&format!("[input.tablet]\n{text}\n")).expect("valid");
    f.use_config(config);
}

/// Where the pointer is once a pen is at `at` of its tablet.
fn pointed(f: &mut Fixture, at: [f64; 2]) -> (f64, f64) {
    let mut pen = Hand::pen();
    pen.at = at;
    pen.does(f, ToolAction::Axis);
    let at = f.state().pointer_location();
    (at.x(), at.y())
}

fn near(a: (f64, f64), b: (f64, f64)) -> bool {
    (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3
}

fn name(f: &Fixture, id: OutputId) -> String {
    let (_, entry) = (f.state().outputs.iter())
        .find(|(output, _)| *output == id)
        .expect("an output");
    entry.output.name()
}

/// Two outputs of 1280x800 side by side, the first at scale 1.5, and a tablet.
fn two() -> Fixture {
    let mut f = Fixture::two_outputs().expect("a fixture");
    plug(&mut f, tablet(TABLET, "a tablet"));
    f
}

#[test]
fn a_pen_enters_extend_on_the_other_output_in_one_motion() {
    let mut f = two();
    let overlap = crate::app::input::tests::extension::Overlap::open(&mut f);
    let mut pen = Hand::pen();
    pen.at = [840. / 2560., 92. / 800.];
    pen.does(&mut f, ToolAction::ProximityIn);
    overlap.release_view(&mut f);
    pen.tip(&mut f, true);
    pen.tip(&mut f, false);
    overlap.check(&mut f, false);

    pen.at = [2120. / 2560., 92. / 800.];
    pen.does(&mut f, ToolAction::Axis);
    pen.tip(&mut f, true);
    pen.tip(&mut f, false);
    overlap.check(&mut f, true);
}

#[test]
fn a_tablet_spans_the_layout_or_the_output_it_is_told_to() {
    let mut f = two();
    assert_eq!(pointed(&mut f, [0.5, 0.5]), (1280.0, 400.0));
    assert_eq!(pointed(&mut f, [0.75, 0.25]), (1920.0, 200.0));

    let second = f.output_ids()[1];
    let config = format!("output = '{}'", name(&f, second));
    configure(&mut f, &config);
    assert_eq!(pointed(&mut f, [0.5, 0.5]), (1920.0, 400.0));
    assert_eq!(pointed(&mut f, [0.0, 0.0]), (1280.0, 0.0));
    let edge = pointed(&mut f, [1.0, 1.0]);
    let last = |at: f64, end: f64| at < end && end - at < 0.01;
    assert!(last(edge.0, 2560.0) && last(edge.1, 800.0), "{edge:?}");

    configure(&mut f, "output = 'DP-99'");
    assert_eq!(pointed(&mut f, [0.75, 0.25]), (1920.0, 200.0), "it is away");
    f.remove_output(second);
    assert_eq!(pointed(&mut f, [0.5, 0.5]), (640.0, 400.0));
}

/// A tablet whose own screen mirrors an output (ADR-041) is on no output of the desktop: a
/// pen points at what the mirror shows under it, whatever the shapes and the turns of both.
#[test]
fn a_pen_points_at_what_a_mirror_shows_under_it() {
    let mut f = two();
    let source = f.output_ids()[1];
    let id = f.state_mut().reserve_output_id();
    let shows = |f: &mut Fixture, size, turn, source| {
        let view = MirrorView {
            connector: "DP-9".into(),
            source,
            frame: frame(0, size, 120, turn),
            pictured: f.state().output_frame(source),
        };
        f.state_mut().mirror_shows(id, Some(view));
    };
    configure(&mut f, "output = 'DP-9'\ndisplay = true");
    // 1280x800 in the middle of 1280x1000: a tenth of the height is black above and below.
    shows(&mut f, (1280, 1000), Transform::Normal, source);
    assert!(near(pointed(&mut f, [0.0, 0.1]), (1280.0, 0.0)));
    assert!(near(pointed(&mut f, [0.25, 0.3]), (1600.0, 200.0)));
    assert!(
        near(pointed(&mut f, [0.25, 0.0]), (1600.0, 0.0)),
        "on a bar"
    );

    // The mirror's own turn counts, not its source's.
    let turned = frame(1280, (1280, 800), 120, Transform::_180);
    f.state_mut().output_changed(source, turned);
    assert!(near(pointed(&mut f, [0.25, 0.3]), (1600.0, 200.0)));
    shows(&mut f, (1280, 1000), Transform::_180, source);
    assert!(near(pointed(&mut f, [0.75, 0.7]), (1600.0, 200.0)));

    // A tablet without a screen has no bars to leave out.
    configure(&mut f, "output = 'DP-9'\ndisplay = false");
    assert!(near(pointed(&mut f, [0.25, 0.25]), (1600.0, 200.0)));

    f.state_mut().mirror_gone(id);
    assert_eq!(pointed(&mut f, [0.75, 0.25]), (1920.0, 200.0), "the layout");
}

/// A pen at the last of its output, or beyond the part of the tablet in use, is on its own
/// output, whatever begins where that ends.
#[test]
fn a_pen_at_the_edge_of_its_output_presses_nothing_on_the_next() {
    // Beside each other, and one above the other.
    for (beside, edges) in [
        ((1280, 0), [[1.0, 0.5], [1.2, 0.5], [0.9, 0.5]]),
        ((0, 800), [[0.5, 1.0], [0.5, 1.2], [0.5, 0.9]]),
    ] {
        // Told by name, a part of the tablet, found by itself, and a mirror with black around.
        for how in ["name", "area", "auto", "mirror"] {
            for lit in [true, false] {
                let what = format!("{how}, {beside:?}, lit: {lit}");
                let mut f = Fixture::two_outputs().expect("two outputs");
                plug(&mut f, cintiq());
                let [first, second] = f.output_ids()[..] else {
                    panic!("two outputs");
                };
                let at = |(x, y)| {
                    let size = koke_geom::Size::new(1280, 800).expect("a mode");
                    let scale = koke_geom::Scale120::ONE;
                    let frame = OutputFrame::new(Point::new(x, y), size, scale, Transform::Normal);
                    frame.expect("a frame")
                };
                f.change_outputs(&[(first, at((0, 0))), (second, at(beside))]);
                let mut own = f.connect().expect("a client");
                let mut others = f.connect().expect("a client");
                for (client, (x, y)) in [(&mut own, (0, 0)), (&mut others, beside)] {
                    let contents = ShmContents::White {
                        width: 1280,
                        height: 800,
                    };
                    let window = f.map_toplevel_with(client, contents, |_, _| Ok(()));
                    window.expect("a window");
                    let id = *window_ids(&f).last().expect("a window");
                    place_window(&mut f, id, f64::from(x), f64::from(y));
                }
                match how {
                    "name" => {
                        let text = format!("output = '{}'", name(&f, first));
                        configure(&mut f, &text);
                    }
                    "area" => {
                        let text = format!(
                            "output = '{}'\narea = [0.0, 0.0, 0.8, 0.8]",
                            name(&f, first)
                        );
                        configure(&mut f, &text);
                    }
                    "auto" => {
                        let mut heads = with_a_cintiq(&f);
                        heads.swap(0, 1);
                        let connector = heads[1].identity.connector.clone();
                        heads[1].identity.connector = heads[0].identity.connector.clone();
                        heads[0].identity.connector = connector;
                        monitors(&mut f, heads);
                        assert_eq!(spans(&f), (Some(name(&f, first)), "own-model"));
                    }
                    _ => {
                        let id = f.state_mut().reserve_output_id();
                        let size = if beside.0 == 0 {
                            (1280, 1000)
                        } else {
                            (1600, 800)
                        };
                        let view = MirrorView {
                            connector: "DP-9".into(),
                            source: first,
                            frame: frame(0, size, 120, Transform::Normal),
                            pictured: f.state().output_frame(first),
                        };
                        f.state_mut().mirror_shows(id, Some(view));
                        configure(&mut f, "output = 'DP-9'");
                    }
                }
                f.state_mut().set_output_lit(second, lit);
                for edge in edges {
                    told(&mut f, &mut own);
                    told(&mut f, &mut others);
                    let mut pen = Hand::pen();
                    pen.at = edge;
                    pen.tip(&mut f, true);
                    pen.tip(&mut f, false);
                    pen.goes(&mut f);
                    let (_, pointer) = told(&mut f, &mut own);
                    let clicked = |event: &SeatEvent| matches!(event, SeatEvent::Button { .. });
                    assert_eq!(pointer.iter().filter(|e| clicked(e)).count(), 2, "{what}");
                    assert_eq!(told(&mut f, &mut others), (vec![], vec![]), "{what}");
                }
            }
        }
    }
}

/// By its way, a tool crosses to the next output as a mouse does.
#[test]
fn a_pen_that_moves_as_a_mouse_crosses_the_outputs() {
    let mut f = two();
    let first = name(&f, f.output_ids()[0]);
    configure(&mut f, &format!("output = '{first}'\nrelative = true"));
    f.pointer_at(1270.0, 400.0);
    let mut pen = Hand::pen();
    pen.does(&mut f, ToolAction::ProximityIn);
    pen.delta = [30.0, 0.0];
    pen.does(&mut f, ToolAction::Axis);
    assert_eq!(f.state().pointer_location(), Point::new(1300.0, 400.0));
}

/// The pen of a Cintiq 16, which has its picture under it.
fn cintiq() -> DeviceInfo {
    DeviceInfo {
        name: DeviceInfo::new(TABLET, "Wacom Cintiq 16 Pen").name,
        usb_id: Some((0x056a, 0x0390)),
        integration: Integration::External,
        ..pen_display(TABLET, true)
    }
}

/// The monitors of the two outputs, the second a Cintiq 16.
fn with_a_cintiq(f: &Fixture) -> Vec<HeadView> {
    let mut heads = outputs_snapshot(&f.state().outputs).heads().to_vec();
    let own = &mut heads[1].identity;
    (own.make, own.model) = ("WAC".into(), "Cintiq 16".into());
    heads
}

fn monitors(f: &mut Fixture, heads: Vec<HeadView>) {
    f.state_mut().heads_are(Snapshot::new(heads), None);
}

/// What the tablet spans, and why, as `kokectl input-devices` tells it.
fn spans(f: &Fixture) -> (Option<String>, &'static str) {
    let report = f.state().tablet_report(TABLET).expect("a tablet");
    (report.output, report.why)
}

#[test]
fn a_pen_display_spans_its_own_monitor_while_that_is_one() {
    let mut f = Fixture::two_outputs().expect("two outputs");
    plug(&mut f, cintiq());
    assert_eq!(pointed(&mut f, [0.5, 0.5]), (1280.0, 400.0));
    assert_eq!(spans(&f), (None, "own-unknown"));

    let second = f.output_ids()[1];
    let own = name(&f, second);
    let heads = with_a_cintiq(&f);
    monitors(&mut f, heads.clone());
    assert_eq!(pointed(&mut f, [0.5, 0.5]), (1920.0, 400.0));
    assert_eq!(spans(&f), (Some(own.clone()), "own-model"));

    // What the user says goes before it.
    configure(&mut f, "output = 'layout'");
    assert_eq!(pointed(&mut f, [0.5, 0.5]), (1280.0, 400.0));
    assert_eq!(spans(&f), (None, "configured"));
    configure(&mut f, "display = false");
    assert_eq!(pointed(&mut f, [0.5, 0.5]), (1280.0, 400.0));
    assert_eq!(spans(&f), (None, "no-screen"));
    configure(&mut f, "");

    // Another of the same model: which is meant is not sure. Once that went, it is if the pen came
    // down here before.
    let mut two = heads.clone();
    two[0].identity.make = two[1].identity.make.clone();
    two[0].identity.model = two[1].identity.model.clone();
    for worked in [false, true] {
        if worked {
            let mut pen = Hand::pen();
            pen.tip(&mut f, true);
            pen.tip(&mut f, false);
        }
        monitors(&mut f, two.clone());
        assert_eq!(pointed(&mut f, [0.5, 0.5]), (1280.0, 400.0));
        assert_eq!(spans(&f), (None, "own-ambiguous"));
        monitors(&mut f, heads.clone());
        if worked {
            assert_eq!(spans(&f), (Some(own.clone()), "own-model"));
        } else {
            assert_eq!(spans(&f), (None, "own-ambiguous"));
            unplug(&mut f, TABLET);
            plug(&mut f, cintiq());
        }
    }

    // Its own, but off: not the other monitor.
    f.remove_output(second);
    let mut off = heads.clone();
    off[1].shown = None;
    monitors(&mut f, off);
    assert_eq!(spans(&f), (None, "own-off"));
    monitors(&mut f, heads[..1].to_vec());
    assert_eq!(spans(&f), (None, "own-off"), "not connected");
}

/// Another of the maker's monitors is no other's picture, as long as the tablet stays: a pen
/// display whose video is unplugged is on every output.
#[test]
fn a_pen_display_whose_monitor_went_takes_no_other_for_its_own() {
    let mut f = Fixture::two_outputs().expect("two outputs");
    plug(&mut f, cintiq());
    let mut heads = with_a_cintiq(&f);
    let own = heads[1].identity.connector.clone();
    (heads[0].identity.make, heads[0].identity.model) = ("WAC".into(), "0x3A5B".into());
    monitors(&mut f, heads.clone());
    assert_eq!(spans(&f), (Some(own), "own-model"));
    monitors(&mut f, heads[..1].to_vec());
    assert_eq!(spans(&f), (None, "own-off"));
    assert_eq!(pointed(&mut f, [0.5, 0.5]), (1280.0, 400.0));
    // On the other's connector, it is the same monitor.
    let mut moved = heads[1].clone();
    moved.identity.connector = heads[0].identity.connector.clone();
    let connector = moved.identity.connector.clone();
    monitors(&mut f, vec![moved]);
    assert_eq!(spans(&f), (Some(connector), "own-model"));
    // Plugged in again, it knows nothing of before.
    monitors(&mut f, heads[..1].to_vec());
    unplug(&mut f, TABLET);
    plug(&mut f, cintiq());
    let connector = heads[0].identity.connector.clone();
    assert_eq!(spans(&f), (Some(connector), "own-maker"));
}

/// Which of two monitors a pen display is on is no surer once one of them went.
#[test]
fn a_pen_display_that_may_be_on_either_monitor_is_not_on_the_one_left() {
    let mut f = Fixture::two_outputs().expect("two outputs");
    let mut heads = with_a_cintiq(&f);
    for (head, model) in heads.iter_mut().zip(["0x3A5B", "0x3A5C"]) {
        (head.identity.make, head.identity.model) = ("WAC".into(), model.into());
    }
    monitors(&mut f, heads.clone());
    plug(&mut f, cintiq());
    assert_eq!(spans(&f), (None, "own-ambiguous"));
    monitors(&mut f, heads[..1].to_vec());
    assert_eq!(spans(&f), (None, "own-ambiguous"));
    // A pen is on every output meanwhile, as before.
    assert_eq!(pointed(&mut f, [0.5, 0.5]), (1280.0, 400.0));
    unplug(&mut f, TABLET);
    plug(&mut f, cintiq());
    let left = heads[0].identity.connector.clone();
    assert_eq!(spans(&f), (Some(left), "own-maker"));
}

#[test]
fn a_tablet_without_a_picture_stays_on_the_layout() {
    let mut f = Fixture::two_outputs().expect("two outputs");
    let info = DeviceInfo {
        tablet: Some(TabletInfo::default()),
        ..cintiq()
    };
    plug(&mut f, info);
    let heads = with_a_cintiq(&f);
    monitors(&mut f, heads);
    assert_eq!(pointed(&mut f, [0.5, 0.5]), (1280.0, 400.0));
    assert_eq!(spans(&f), (None, "no-screen"));
    // The kernel does not tell every display from the others.
    configure(&mut f, "display = true");
    assert_eq!(pointed(&mut f, [0.5, 0.5]), (1920.0, 400.0));
}

#[test]
fn a_pen_display_follows_its_monitor_as_it_turns_and_mirrors_but_not_in_a_stroke() {
    let mut f = Fixture::two_outputs().expect("two outputs");
    plug(&mut f, cintiq());
    let heads = with_a_cintiq(&f);
    let [first, second] = f.output_ids()[..] else {
        panic!("two outputs");
    };
    monitors(&mut f, heads.clone());
    let turned = frame(1280, (1280, 800), 120, Transform::_180);
    f.state_mut().output_changed(second, turned);
    assert!(near(pointed(&mut f, [0.25, 0.25]), (2240.0, 600.0)));

    // Its monitor becomes another's in a stroke, which ends where it began.
    let mut pen = Hand::pen();
    pen.at = [0.25, 0.25];
    pen.tip(&mut f, true);
    monitors(&mut f, heads[..1].to_vec());
    pen.does(&mut f, ToolAction::Axis);
    let at = f.state().pointer_location();
    assert!(near((at.x(), at.y()), (2240.0, 600.0)), "{at:?}");
    pen.tip(&mut f, false);
    assert_eq!(pointed(&mut f, [0.25, 0.25]), (640.0, 200.0));

    // It shows the first's image: 1280x800 in the middle of 1280x1000.
    f.remove_output(second);
    let id = f.state_mut().reserve_output_id();
    let view = MirrorView {
        connector: heads[1].identity.connector.clone(),
        source: first,
        frame: frame(0, (1280, 1000), 120, Transform::Normal),
        pictured: f.state().output_frame(first),
    };
    f.state_mut().mirror_shows(id, Some(view));
    let mut mirrored = heads.clone();
    mirrored[1].shown = None;
    monitors(&mut f, mirrored);
    assert!(near(pointed(&mut f, [0.25, 0.3]), (320.0, 200.0)));
    let own = heads[1].identity.connector.clone();
    assert_eq!(spans(&f), (Some(own), "own-model"));
}

#[test]
fn a_focused_tablet_follows_the_focus_but_not_during_a_stroke() {
    let mut f = two();
    configure(&mut f, "output = 'focused'");
    let mut client = f.connect().expect("a client");
    f.map_toplevel(&mut client).expect("a window");
    let first = window_ids(&f)[0];
    place_window(&mut f, first, 0.0, 0.0);
    f.map_toplevel(&mut client).expect("a window");
    let second = (window_ids(&f).into_iter())
        .find(|id| *id != first)
        .expect("another");
    place_window(&mut f, second, 1300.0, 0.0);
    focus(&mut f, first);
    assert_eq!(pointed(&mut f, [0.5, 0.5]), (640.0, 400.0));
    focus(&mut f, second);
    assert_eq!(pointed(&mut f, [0.5, 0.5]), (1920.0, 400.0));

    let mut pen = Hand::pen();
    pen.at = [0.5, 0.5];
    pen.tip(&mut f, true);
    focus(&mut f, first);
    pen.at = [0.25, 0.5];
    pen.does(&mut f, ToolAction::Axis);
    assert_eq!(f.state().pointer_location(), Point::new(1600.0, 400.0));
    pen.tip(&mut f, false);
    pen.does(&mut f, ToolAction::Axis);
    assert_eq!(f.state().pointer_location(), Point::new(320.0, 400.0));
}

/// Each tablet has its own settings, and those of a reload once nothing touches it.
#[test]
fn an_entry_for_one_tablet_leaves_the_others_as_they_are() {
    let mut f = Fixture::two_outputs().expect("two outputs");
    let other = DeviceId(8);
    let on_one = |name: &str| {
        let text = format!(
            "[[input.device]]\nname = 'the first'\n\
             tablet = {{ output = '{name}', relative = false, pressure_range = [0.5, 1.0] }}"
        );
        parse(&text).expect("valid")
    };
    let names: Vec<String> = (f.output_ids().iter()).map(|&id| name(&f, id)).collect();
    f.use_config(on_one(&names[1]));
    plug(&mut f, tablet(TABLET, "the first"));
    plug(&mut f, tablet(other, "the second"));
    let whole = f.state().areas_of(Desk::Monitors);
    let mut first = Hand::pen();
    let mut second = Hand::new(other, tool(TabletToolType::Pen, 0xbeef));
    let at = |f: &mut Fixture, hand: &mut Hand| {
        hand.at = [0.0, 0.0];
        hand.does(f, ToolAction::Axis);
        let at = f.state().pointer_location();
        hand.goes(f);
        (at.x(), at.y())
    };
    assert_eq!(at(&mut f, &mut first), (whole[1].left(), whole[1].top()));
    assert_eq!(at(&mut f, &mut second), (whole[0].left(), whole[0].top()));

    f.use_config(on_one(&names[0]));
    assert_eq!(at(&mut f, &mut first), (whole[0].left(), whole[0].top()));
    f.use_config(on_one("layout"));
    f.use_config(on_one(&names[1]));
    first.at = [0.0, 0.0];
    first.does(&mut f, ToolAction::Axis);
    first.tip(&mut f, true);
    f.use_config(crate::config::Config::default());
    first.does(&mut f, ToolAction::Axis);
    assert_eq!(
        f.state().pointer_location().x(),
        whole[1].left(),
        "a stroke"
    );
    first.tip(&mut f, false);
    first.does(&mut f, ToolAction::Axis);
    assert_eq!(f.state().pointer_location().x(), whole[0].left(), "over");
}

#[test]
fn the_part_in_use_the_aspect_and_the_left_hand_are_the_configurations() {
    let mut f = Fixture::new().expect("a fixture");
    let info = DeviceInfo {
        // Twice as wide as the output's shape.
        size_mm: Some([320.0, 100.0]),
        ..tablet(TABLET, "a tablet")
    };
    plug(&mut f, info);
    configure(&mut f, "area = [0.5, 0.5, 0.5, 0.5]");
    assert_eq!(pointed(&mut f, [0.75, 0.75]), (640.0, 400.0));
    assert_eq!(pointed(&mut f, [0.1, 0.1]), (0.0, 0.0), "its edge");
    configure(&mut f, "keep_aspect = true");
    assert_eq!(pointed(&mut f, [0.5, 0.5]), (640.0, 400.0));
    assert!(near(pointed(&mut f, [0.375, 0.5]), (320.0, 400.0)));
    configure(&mut f, "left_handed = true");
    assert!(near(pointed(&mut f, [0.25, 0.25]), (960.0, 600.0)));
    configure(&mut f, "area = [0.0, 0.0, 0.5, 1.0]\nleft_handed = true");
    assert!(near(pointed(&mut f, [0.75, 0.75]), (640.0, 200.0)));
}

#[test]
fn a_tablet_on_a_scaled_and_turned_output_points_where_it_shows() {
    // Right on the panel is down on its picture, a quarter turned.
    for (display, tilt) in [(false, (30.0, 0.0)), (true, (0.0, 30.0))] {
        let mut f = Fixture::new().expect("a fixture");
        plug(&mut f, pen_display(TABLET, display));
        // 1200x800 at 1.5 (800x533.3), a quarter turned: 533.3x800 upright.
        let frame: OutputFrame = frame(0, (1200, 800), 180, Transform::_90);
        f.change_output(frame);
        let shown = frame.logical_rect().to_f64();
        let mut client = f.connect().expect("a client");
        client.take_tablets().expect("the tablets");
        let contents = ShmContents::White {
            width: 300,
            height: 300,
        };
        let window = f
            .map_toplevel_with(&mut client, contents, |_, _| Ok(()))
            .expect("a window");
        let id = window_ids(&f)[0];
        let left = if display { 200.0 } else { 0.0 };
        place_window(&mut f, id, left, 0.0);
        told(&mut f, &mut client);
        let mut pen = Hand::pen();
        pen.at = [0.1, 0.2];
        pen.axes.tilt = Some([30.0, 0.0]);
        pen.does(&mut f, ToolAction::Axis);
        let expected = if display {
            ((1.0 - 0.2) * shown.width(), 0.1 * shown.height())
        } else {
            (0.1 * shown.width(), 0.2 * shown.height())
        };
        let seen = f.state().pointer_location();
        assert!(
            near((seen.x(), seen.y()), expected),
            "{seen:?} {expected:?}"
        );
        let (said, _) = told(&mut f, &mut client);
        assert!(said.contains(&ToolSaid::ProximityIn(Some(window.into()), 0)));
        assert!(said.contains(&ToolSaid::Tilt(tilt.0, tilt.1)), "{said:?}");
        let (x, y) = last_motion(&said).expect("a motion");
        // wl_fixed has 1/256.
        let close = (x - (expected.0 - left)).abs() < 0.005 && (y - expected.1).abs() < 0.005;
        assert!(close, "{x} {y} {expected:?}");
    }
}

#[test]
fn a_pressure_range_spreads_what_is_in_it() {
    let (mut f, mut client, _) = with_tablet();
    configure(&mut f, "pressure_range = [0.2, 0.6]");
    let mut pen = Hand::pen();
    pen.comes(&mut f, 10.0, 10.0);
    pen.tip(&mut f, true);
    told(&mut f, &mut client);
    let pressures: Vec<_> = [0.1, 0.4, 0.6, 0.9]
        .into_iter()
        .filter_map(|raw| {
            pen.axes.pressure = Some(raw);
            pen.does(&mut f, ToolAction::Axis);
            told(&mut f, &mut client).0.first().cloned()
        })
        .collect();
    assert_eq!(pressures[0], ToolSaid::Pressure(0));
    let ToolSaid::Pressure(half) = pressures[1] else {
        panic!("{pressures:?}");
    };
    assert!((32766..=32768).contains(&half), "{half}");
    assert_eq!(pressures[2], ToolSaid::Pressure(65535));
    assert_eq!(pressures.len(), 3, "full is full: {pressures:?}");
}

#[test]
fn a_tablets_mouse_and_a_relative_tablet_move_the_pointer_by_their_way() {
    let (mut f, mut client, window) = with_tablet();
    f.pointer_at(20.0, 20.0);
    let mut mouse = Hand::new(TABLET, tool(TabletToolType::Mouse, 9));
    mouse.delta = [5.0, -3.0];
    mouse.does(&mut f, ToolAction::Axis);
    assert_eq!(f.state().pointer_location(), Point::new(25.0, 17.0));
    let (said, _) = told(&mut f, &mut client);
    assert!(said.contains(&ToolSaid::ProximityIn(Some(window.into()), 0)));
    assert!(said.contains(&ToolSaid::Motion(25.0, 17.0)));
    mouse.delta = [-1000.0, 0.0];
    mouse.does(&mut f, ToolAction::Axis);
    mouse.delta = [5.0, 0.0];
    mouse.does(&mut f, ToolAction::Axis);
    assert_eq!(
        f.state().pointer_location(),
        Point::new(5.0, 17.0),
        "from the edge"
    );
    mouse.goes(&mut f);

    configure(&mut f, "relative = true");
    let mut pen = Hand::pen();
    pen.delta = [2.0, 2.0];
    pen.does(&mut f, ToolAction::Axis);
    assert_eq!(f.state().pointer_location(), Point::new(7.0, 19.0));
    configure(&mut f, "relative = false");
    mouse.at = [0.5, 0.5];
    mouse.does(&mut f, ToolAction::Axis);
    assert_eq!(f.state().pointer_location(), Point::new(640.0, 400.0));
}

#[test]
fn a_tablets_mouse_pushed_against_the_edge_still_moves_relatively() {
    let (mut f, mut client, _) = without_support();
    let id = window_ids(&f)[0];
    place_window(&mut f, id, SCREEN.0 - 64.0, 0.0);
    client
        .create_relative_pointer()
        .expect("a relative pointer");
    f.pointer_at(SCREEN.0 - 10.0, 20.0);
    f.roundtrip(&mut client).expect("a roundtrip");
    let mut mouse = Hand::new(TABLET, tool(TabletToolType::Mouse, 9));
    for _ in 0..3 {
        mouse.delta = [20.0, 0.0];
        mouse.does(&mut f, ToolAction::Axis);
    }
    mouse.does(&mut f, ToolAction::Axis);
    f.roundtrip(&mut client).expect("a roundtrip");
    let moved: Vec<_> = (client.relative_motions().iter())
        .map(|m| (m.dx, m.dy))
        .collect();
    assert_eq!(moved, [(20.0, 0.0); 3]);
}

/// The last place a tool was told to be on its surface.
fn last_motion(said: &[ToolSaid]) -> Option<(f64, f64)> {
    said.iter().rev().find_map(|said| match said {
        ToolSaid::Motion(x, y) => Some((*x, *y)),
        _ => None,
    })
}

#[test]
fn a_turned_window_gets_the_stroke_where_it_shows_it() {
    let mut f = Fixture::new().expect("a fixture");
    plug(&mut f, tablet(TABLET, "a tablet"));
    let mut client = f.connect().expect("a client");
    client.take_tablets().expect("the tablets");
    let contents = ShmContents::White {
        width: 200,
        height: 100,
    };
    f.map_toplevel_with(&mut client, contents, |_, _| Ok(()))
        .expect("a window");
    let id = window_ids(&f)[0];
    place_window(&mut f, id, 100.0, 100.0);
    let quarter = std::f64::consts::FRAC_PI_2;
    f.state_mut().fx_mut().set_rotation(id, quarter);
    told(&mut f, &mut client);

    // The window's box at rest, but not where it is drawn.
    let mut pen = Hand::pen();
    pen.comes(&mut f, 120.0, 150.0);
    assert_eq!(told(&mut f, &mut client).0, []);
    pen.moves(&mut f, 200.0, 210.0);
    let (said, pointer) = told(&mut f, &mut client);
    assert_eq!(last_motion(&said), Some((160.0, 50.0)));
    assert_eq!(pointer, []);
    pen.tip(&mut f, true);
    pen.moves(&mut f, 215.5, 205.25);
    let (said, _) = told(&mut f, &mut client);
    assert!(said.contains(&ToolSaid::Down));
    assert_eq!(last_motion(&said), Some((155.25, 34.5)));
    // Off the window, held.
    pen.moves(&mut f, 120.0, 150.0);
    let (said, _) = told(&mut f, &mut client);
    assert_eq!(last_motion(&said), Some((100.0, 130.0)));
    pen.tip(&mut f, false);
    let (said, pointer) = told(&mut f, &mut client);
    assert!(said.contains(&ToolSaid::Up) && said.contains(&ToolSaid::ProximityOut));
    assert_eq!(pointer, []);

    // Tilted out of the screen, a tool is where its picture shows it too.
    f.state_mut().fx_mut().set_rotation(id, 0.0);
    let tilt = crate::fx::Tilt::default().rotated(0.8, -0.3);
    f.state_mut().fx_mut().set_tilt(id, tilt);
    let output = f.output_id();
    let scene = f.state_mut().scene_for(output);
    let plane = scene.windows[0]
        .visual
        .as_ref()
        .expect("a visual")
        .projection();
    let shown = plane.map(Point::new(130.0, 160.0)).expect("a point");
    pen.moves(&mut f, shown.x(), shown.y());
    pen.tip(&mut f, true);
    let (said, _) = told(&mut f, &mut client);
    let (x, y) = last_motion(&said).expect("a motion");
    assert!(
        (x - 30.0).abs() < 0.01 && (y - 60.0).abs() < 0.01,
        "{x} {y}"
    );
    assert!(said.contains(&ToolSaid::Down));
    pen.tip(&mut f, false);
}

#[test]
fn a_subsurface_gets_the_tool_in_its_own_place() {
    let (mut f, mut client, window) = with_tablet();
    let child = client.create_subsurface(window, (20, 16)).expect("a child");
    let contents = ShmContents::White {
        width: 16,
        height: 16,
    };
    client
        .attach_subsurface_shm(child, contents)
        .expect("drawn");
    client.commit(window).expect("committed");
    f.roundtrip(&mut client).expect("a roundtrip");
    let mut pen = Hand::pen();
    pen.comes(&mut f, 10.0, 10.0);
    pen.moves(&mut f, 24.0, 20.0);
    let (said, _) = told(&mut f, &mut client);
    let child = ClientSurface::Subsurface(child);
    let into = |surface| ToolSaid::ProximityIn(Some(surface), 0);
    let ins: Vec<_> = (said.iter())
        .filter(|said| matches!(said, ToolSaid::ProximityIn(..)))
        .cloned()
        .collect();
    assert_eq!(ins, [into(window.into()), into(child)]);
    assert_eq!(last_motion(&said), Some((4.0, 4.0)));
    pen.tip(&mut f, true);
    pen.moves(&mut f, 10.0, 10.0);
    let (said, _) = told(&mut f, &mut client);
    assert_eq!(last_motion(&said), Some((-10.0, -6.0)), "the stroke's");
    pen.tip(&mut f, false);
    let (said, _) = told(&mut f, &mut client);
    assert!(said.contains(&into(window.into())));
}

#[test]
fn an_output_that_goes_during_a_stroke_leaves_the_tool_on_the_rest() {
    let mut f = two();
    let mut pen = Hand::pen();
    pen.at = [0.75, 0.5];
    pen.tip(&mut f, true);
    assert_eq!(f.state().pointer_location(), Point::new(1920.0, 400.0));
    let second = f.output_ids()[1];
    f.remove_output(second);
    pen.at = [0.8, 0.5];
    pen.does(&mut f, ToolAction::Axis);
    let at = f.state().pointer_location();
    assert!(at.x() < 1280.0, "{at:?}");
    pen.tip(&mut f, false);
    pen.at = [0.5, 0.5];
    pen.does(&mut f, ToolAction::Axis);
    assert_eq!(f.state().pointer_location(), Point::new(640.0, 400.0));
}

#[test]
fn a_tablet_whose_output_changes_goes_along() {
    let (mut f, mut client, _) = with_tablet();
    let mut pen = Hand::pen();
    pen.comes(&mut f, 640.0, 400.0);
    f.change_output(frame(0, (1920, 1200), 120, Transform::Normal));
    pen.does(&mut f, ToolAction::Axis);
    assert_eq!(f.state().pointer_location(), Point::new(960.0, 600.0));
    told(&mut f, &mut client);
}

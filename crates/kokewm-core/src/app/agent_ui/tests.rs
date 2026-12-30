// SPDX-License-Identifier: GPL-3.0-or-later

use super::layout::Look;
use super::*;
use crate::app::agent::{Access, Grant};
use crate::wm::WindowId;
use koke_geom::{Scale120, Size, Transform};
use smithay::backend::renderer::element::Element;

const NOW: FrameTime = FrameTime {
    now: MonoTime::ORIGIN,
    target: MonoTime::ORIGIN,
};

#[test]
fn controls_are_drawn_on_each_output_and_confirmation_waits_for_its_own_presentation() {
    use crate::output::FrameId;
    use crate::testkit::fixture::Fixture;

    let mut fixture = Fixture::two_outputs().unwrap();
    let ids = fixture.output_ids();
    let state = fixture.state_mut();
    let peer = state.agent_connect(142).unwrap();
    state.agent_propose(peer, Scope::Desktop).unwrap();
    let revision = state.agent_revision();
    for id in ids {
        assert!(!state.agent_ui_ready(id));
        let scene = state.scene_for(id);
        assert!(!scene.scanout_panels.is_empty());
        assert!(scene.indicator.is_none() && scene.scanout_shapes.is_empty());
        assert!(state.agent_ui_ready(id));
        let card = &state.agent_ui.outputs[&id].layout.bitmap().cards[0];
        let allow = card
            .buttons
            .iter()
            .find(|b| b.decision == Decision::Allow)
            .unwrap()
            .rect
            .origin();
        assert!(state.agent_panel_at(allow));
        assert_eq!(state.agent_button_at(allow), None);
        state.agent_submitted(id, FrameId(1));
        assert_eq!(state.agent_button_at(allow), None);
        state.agent_shown(id, FrameId(1));
        assert_eq!(
            state.agent_button_at(allow),
            Some((revision, Decision::Allow))
        );
    }
    state.agent_decide(revision, Decision::Allow);
    assert!(state.agent_desktop());
    for id in fixture.output_ids() {
        let state = fixture.state_mut();
        assert!(!state.agent_ui_ready(id));
        assert!(state.scene_for(id).scanout_panels.len() >= 2);
        let point = state.agent_ui.outputs[&id].layout.bitmap().cards[0].buttons[0]
            .rect
            .origin();
        assert_eq!(state.agent_button_at(point), None);
        state.agent_submitted(id, FrameId(2));
        state.agent_shown(id, FrameId(1));
        assert_eq!(state.agent_button_at(point), None);
        state.agent_shown(id, FrameId(2));
        assert_eq!(
            state.agent_button_at(point),
            Some((
                state.agent_revision(),
                Decision::Take(state.agent_panel().active[0].id)
            ))
        );
    }
}

#[test]
fn changing_the_pending_app_label_cannot_reuse_a_presented_confirmation() {
    let mut ui = AgentUi::default();
    let id = OutputId(1);
    let mut view = view();
    ui.prepare(id, view.clone(), NOW).unwrap();
    view.windows.get_mut(&WindowId::from_parts(7, 3)).unwrap().0 = "NewTarget".into();
    assert!(ui.prepare(id, view, NOW).is_none());
}

impl Controls {
    fn bitmap(&self) -> &Layout {
        match &self.face {
            Face::Bitmap(layout) => layout,
            other => panic!("not in the built-in font: {other:?}"),
        }
    }
}

fn output() -> OutputFrame {
    OutputFrame::new(
        Point::new(-1050, 51),
        Size::new(1200, 1575).unwrap(),
        Scale120::from_wire(180).unwrap(),
        Transform::_90,
    )
    .unwrap()
}

fn grant(peer: u64, scope: Scope) -> Grant {
    Grant {
        id: 10 + peer,
        peer,
        scope,
        access: Access::Input(crate::app::agent::SeatMode::Separate),
        fallback: false,
        epoch: 1,
        sole: false,
        terms: crate::app::agent::Terms::for_scope(&Default::default(), scope, false),
        pair: None,
        label: format!("Agent #{peer} · PID 142"),
    }
}

fn view() -> View {
    let window = Scope::Window(WindowId::from_parts(7, 3));
    let panel = Panel {
        revision: 5,
        pending: Some(grant(1, window)),
        active: vec![
            grant(2, window),
            grant(3, Scope::Window(WindowId::from_parts(2, 0))),
        ],
        ..Panel::default()
    };
    View::new(output(), panel, |_| "org.example.Editor".into(), |_| None)
}

#[test]
fn pending_and_hidden_windows_share_the_displayed_hit_rectangles() {
    let view = view();
    let layout = Layout::new(&view).unwrap();
    let panel = &layout.cards[0];
    assert!(
        panel
            .labels
            .iter()
            .any(|l| l.text.contains("org.example.Editor"))
    );
    assert!(
        panel
            .labels
            .iter()
            .any(|l| l.text.contains("Agent #1 · PID 142"))
    );
    assert!(panel.labels.iter().any(|l| l.text.contains("7.3")));
    assert!(
        panel
            .labels
            .iter()
            .any(|l| l.text.contains("30s") && !l.text.contains("300s"))
    );
    assert_eq!(
        panel
            .labels
            .iter()
            .filter(|l| l.text.contains("Ends"))
            .count(),
        1
    );
    for decision in [
        Decision::Allow,
        Decision::Deny,
        Decision::Take(12),
        Decision::Take(13),
        Decision::TakeAll,
    ] {
        let button = panel
            .buttons
            .iter()
            .find(|b| b.decision == decision)
            .unwrap();
        let p = button.rect.origin();
        assert!(view.frame.logical_rect().to_f64().contains_point(p));
        assert_eq!(layout.decision(p), Some(decision));
        assert_ne!(
            layout.decision(Point::new(button.rect.right(), p.y())),
            Some(decision)
        );
    }
    assert!(layout.contains(panel.rect.origin()));
    assert_eq!(layout.decision(panel.rect.origin()), None);
}

#[test]
fn desktop_has_a_gold_frame_and_only_its_own_take_back() {
    let mut view = view();
    view.panel.active = vec![grant(1, Scope::Desktop)];
    view.panel.pending = None;
    let layout = Layout::new(&view).unwrap();
    assert_eq!(layout.cards.len(), 1);
    assert_eq!(layout.cards[0].buttons.len(), 1);
    assert_eq!(layout.cards[0].buttons[0].decision, Decision::Take(11));
    assert!(
        layout
            .marks
            .borders
            .iter()
            .any(|(r, c)| *r == view.frame.logical_rect().to_f64() && *c)
    );
}

#[test]
fn a_view_asks_for_the_screen_and_leaves_the_window_to_its_controller() {
    let mut view = view();
    let window = Scope::Window(WindowId::from_parts(7, 3));
    view.windows.get_mut(&WindowId::from_parts(7, 3)).unwrap().1 =
        Some(Rect::from_edges(-1000., 700., -600., 920.).unwrap());
    let screen = |peer, scope| Grant {
        access: Access::Screen,
        ..grant(peer, scope)
    };
    let allow = |view: &View| {
        let layout = Layout::new(view).unwrap();
        let buttons = &layout.cards[0].buttons;
        let allow = buttons.iter().find(|b| b.decision == Decision::Allow);
        allow.unwrap().text
    };
    view.panel.active = vec![grant(2, window)];
    view.panel.pending = Some(grant(1, Scope::Window(WindowId::from_parts(2, 0))));
    view.windows
        .insert(WindowId::from_parts(2, 0), ("Other".into(), None));
    assert_eq!(allow(&view), "Allow control");
    view.panel.pending = Some(screen(1, window));
    assert_eq!(allow(&view), "Allow screen access");
    let layout = Layout::new(&view).unwrap();
    let labels: Vec<_> = layout.cards[0].labels.iter().map(|l| &l.text).collect();
    assert!(labels.iter().any(|l| l.contains("viewing")), "{labels:?}");
    assert!(!labels.iter().any(|l| l.contains("Ends")), "{labels:?}");

    view.panel.pending = None;
    view.panel.active = vec![screen(1, window), screen(2, Scope::Desktop)];
    let layout = Layout::new(&view).unwrap();
    assert!(layout.marks.borders.is_empty() && layout.marks.edges.is_empty());
    assert_eq!(
        layout.cards.len(),
        1,
        "no banner on a window nobody controls"
    );
    let decisions: Vec<_> = layout.cards[0].buttons.iter().map(|b| b.decision).collect();
    let rows = [Decision::Take(11), Decision::Take(12)];
    assert_eq!(decisions, [[Decision::TakeAll].as_slice(), &rows].concat());
}

#[test]
fn approval_includes_the_complete_server_target_even_for_a_long_app_id() {
    let view = view();
    let target = format!("a1234567.2 org.example.{}.Editor", "a".repeat(40));
    let view = View::new(view.frame, view.panel, |_| target.clone(), |_| None);
    let layout = Layout::new(&view).unwrap();
    let labels = layout.cards[0]
        .labels
        .iter()
        .map(|l| l.text.as_str())
        .collect::<String>();
    assert!(labels.contains(&target));
}

#[test]
fn a_covered_window_never_places_a_button_above_another_app() {
    let mut view = view();
    let id = WindowId::from_parts(7, 3);
    let rect = Rect::from_edges(-1000., 500., -600., 720.).unwrap();
    view.windows.get_mut(&id).unwrap().1 = Some(rect);
    view.occluders.insert(id, vec![rect]);
    let layout = Layout::new(&view).unwrap();
    assert_eq!(layout.cards.len(), 1);
    assert!(layout.marks.borders.is_empty());
    assert!(!layout.contains(Location::new(-730., 520.)));
}

#[test]
fn the_visible_window_has_its_own_button_and_teal_frame() {
    let old = view();
    let rect = Rect::from_edges(-1000., 500., -600., 720.).unwrap();
    let view = View::new(
        old.frame,
        old.panel,
        |_| "Editor".into(),
        |w| (w.parts().0 == 7).then_some(rect),
    );
    let layout = Layout::new(&view).unwrap();
    assert!(layout.marks.borders.contains(&(rect, false)));
    assert_eq!(layout.cards.len(), 2);
    let button = &layout.cards[1].buttons[0];
    assert_eq!(
        layout.decision(button.rect.origin()),
        Some(Decision::Take(12))
    );
}

#[test]
fn whole_and_clipped_frames_have_the_declared_accents() {
    use crate::elements::effect::SdfShape;

    let rect = Rect::from_edges(-1000., 500., -600., 720.).unwrap();
    let marks = layout::Marks {
        borders: vec![(rect, false), (rect, true)],
        edges: vec![rect],
        spots: vec![],
    };
    let accents = &template::PANEL.accents;
    let shapes = marks.shapes(view().frame).unwrap().concat();
    let colors = shapes.iter().map(|shape| match shape {
        SdfShape::Border { color, .. } | SdfShape::Fill { color, .. } => {
            color.components().map(|v| (v * 255.).round() as u8)
        }
        other => panic!("{other:?}"),
    });
    assert_eq!(
        colors.collect::<Vec<_>>(),
        [accents.control, accents.desktop, accents.control].map(|c| c.rgba())
    );
}

#[test]
fn an_unreadable_output_fails_closed() {
    let mut view = view();
    view.frame = OutputFrame::new(
        Point::new(0, 0),
        Size::new(100, 60).unwrap(),
        Scale120::ONE,
        Transform::Normal,
    )
    .unwrap();
    assert!(Layout::new(&view).is_none());
}

#[test]
fn only_a_new_view_replaces_the_damage_identity_even_if_the_text_is_identical() {
    let mut ui = AgentUi::default();
    let id = OutputId(1);
    let mut view = view();
    let first = ui.prepare(id, view.clone(), NOW).unwrap().elements[0]
        .id()
        .clone();
    assert_eq!(
        ui.prepare(id, view.clone(), NOW).unwrap().elements[0].id(),
        &first
    );
    view.panel.revision += 1;
    assert_ne!(ui.prepare(id, view, NOW).unwrap().elements[0].id(), &first);
}

#[test]
fn a_moving_window_changes_hits_only_when_the_new_frame_is_shown() {
    let mut frames = PanelFrames::default();
    let panel = |left: f64| {
        let mut v = view();
        let rect = Rect::from_edges(left, 500., left + 400., 720.).unwrap();
        v.windows.get_mut(&WindowId::from_parts(7, 3)).unwrap().1 = Some(rect);
        Rc::new(Controls {
            revision: v.panel.revision,
            request: None,
            face: Face::Bitmap(Layout::new(&v).unwrap()),
        })
    };
    let old = panel(-1000.);
    let new = panel(-550.);
    let at = old.bitmap().cards[1].buttons[0].rect.origin();
    let next = new.bitmap().cards[1].buttons[0].rect.origin();
    let submitted = |layout| Submitted {
        layout,
        confirms: true,
    };
    frames.submit(FrameId(1), submitted(old));
    assert!(frames.show(FrameId(1)));
    frames.submit(FrameId(2), submitted(new.clone()));
    frames.submit(FrameId(3), submitted(new));
    assert!(frames.screen.as_ref().unwrap().contains(at));
    assert!(!frames.screen.as_ref().unwrap().contains(next));
    assert!(frames.show(FrameId(3)));
    assert!(!frames.show(FrameId(2)));
    assert!(!frames.screen.as_ref().unwrap().contains(at));
    assert!(frames.screen.as_ref().unwrap().contains(next));
}

#[test]
fn idle_client_needs_no_panel_lookup_before_or_after_a_prompt() {
    let mut f = crate::testkit::fixture::Fixture::two_outputs().unwrap();
    let ids = f.output_ids();
    let s = f.state_mut();
    let peer = s.agent_connect(44).unwrap();
    assert!(!s.agent_ui.has_regions());
    s.agent_propose(peer, Scope::Desktop).unwrap();
    s.scene_for(ids[0]);
    assert!(s.agent_ui.has_regions());
    s.agent_decide(s.agent_revision(), Decision::Deny);
    // The old panel must still shield the window while it may be on screen.
    assert!(s.agent_ui.has_regions());
    s.scene_for(ids[0]);
    assert!(!s.agent_ui.has_regions());
    assert!(!s.agent_panel_at(Point::new(20., 20.)));
}

#[test]
fn a_frame_the_panel_outgrew_moves_the_hits_but_confirms_nothing() {
    use crate::testkit::fixture::Fixture;

    // The app renames itself before, or after, the frame naming it is submitted.
    for submitted_first in [false, true] {
        let mut f = Fixture::new().unwrap();
        let output = f.output_id();
        let mut client = f.connect().unwrap();
        let top = f.map_toplevel(&mut client).unwrap();
        let s = f.state_mut();
        s.publish_toplevels();
        let window = s.windows.world().stack[0];
        let (first, next) = (s.agent_connect(1).unwrap(), s.agent_connect(2).unwrap());
        s.agent_propose(first, Scope::Window(window)).unwrap();
        s.agent_propose(next, Scope::Desktop).unwrap();
        assert!(!s.agent_panels(output).is_empty());
        let drawn = s.agent_ui.outputs[&output].layout.clone();
        if submitted_first {
            s.agent_submitted(output, FrameId(1));
        }
        client.set_app_id(top, "Renamed").unwrap();
        client.commit(top).unwrap();
        f.roundtrip(&mut client).unwrap();
        let s = f.state_mut();
        s.publish_toplevels();
        if !submitted_first {
            s.agent_submitted(output, FrameId(1));
        }
        s.agent_tick();
        s.agent_shown(output, FrameId(1));
        let screen = |s: &State| s.agent_ui.frames.get(&output)?.screen.clone();
        assert!(Rc::ptr_eq(&screen(s).expect("the shown layout"), &drawn));
        assert!(!s.agent_visible(output) && !s.agent_allow_armed());
        assert_eq!(s.agent_panel().pending.unwrap().peer, next);

        // Late feedback for an older frame changes neither the hits nor the confirmation.
        s.agent_submitted(output, FrameId(2));
        assert!(!s.agent_panels(output).is_empty());
        let current = s.agent_ui.outputs[&output].layout.clone();
        s.agent_submitted(output, FrameId(3));
        s.agent_shown(output, FrameId(3));
        assert!(s.agent_visible(output));
        s.agent_shown(output, FrameId(2));
        assert!(Rc::ptr_eq(&screen(s).unwrap(), &current));
        assert!(s.agent_visible(output));
    }
}

#[test]
fn a_refused_view_marks_the_old_controls_as_not_drawn() {
    let mut ui = AgentUi::default();
    let id = OutputId(1);
    let mut v = view();
    assert!(ui.prepare(id, v.clone(), NOW).unwrap().is_drawn());
    let old = v.windows[&WindowId::from_parts(7, 3)].0.clone();
    let name = |v: &mut View, name: &str| {
        v.windows.get_mut(&WindowId::from_parts(7, 3)).unwrap().0 = name.into();
    };
    name(&mut v, "Other");
    assert!(ui.prepare(id, v.clone(), NOW).is_none());
    assert!(!ui.outputs[&id].is_drawn());
    // Confirmed anew, the new name is shown.
    v.panel.revision += 1;
    assert!(ui.prepare(id, v.clone(), NOW).unwrap().is_drawn());
    name(&mut v, &old);
    assert!(ui.prepare(id, v, NOW).is_none());
}

#[test]
fn a_panel_with_nothing_to_show_leaves_no_controls_behind() {
    let mut ui = AgentUi::default();
    let id = OutputId(1);
    let mut v = view();
    ui.prepare(id, v.clone(), NOW).unwrap();
    ui.submitted(id, FrameId(1), true);
    assert!(ui.shown(id, FrameId(1)));
    let rects = ui.consent_rects(id).unwrap();
    assert!(!rects[0].intersects(&rects[1]));
    let screen = |ui: &AgentUi| ui.frames[&id].screen.clone().unwrap();
    let deny = rects[0].origin();
    assert_eq!(screen(&ui).decision(deny), Some(Decision::Deny));

    v.panel = Panel {
        revision: 6,
        ..Panel::default()
    };
    assert!(ui.prepare(id, v, NOW).unwrap().elements.is_empty());
    ui.submitted(id, FrameId(2), true);
    assert!(ui.shown(id, FrameId(2)));
    assert!(!screen(&ui).contains(deny));
    assert_eq!(ui.consent_rects(id), None);
}

#[test]
fn the_time_left_the_pointer_and_arming_move_no_control() {
    use crate::app::agent::Remaining;

    let mut v = view();
    let rects = |v: &View| -> Vec<_> {
        let layout = Layout::new(v).unwrap();
        let buttons = layout.cards.iter().flat_map(|c| &c.buttons);
        buttons.map(|b| (b.decision, b.rect)).collect()
    };
    let look = |v: &View, decision| {
        let layout = Layout::new(v).unwrap();
        let mut buttons = layout.cards.iter().flat_map(|c| &c.buttons);
        buttons.find(|b| b.decision == decision).unwrap().look
    };
    let before = rects(&v);
    assert_eq!(look(&v, Decision::Allow), Look::Asleep);
    v.panel.armed = true;
    v.panel.left.insert(11, Remaining { secs: 7, total: 30 });
    for (pressed, seen) in [(false, Look::Hover), (true, Look::Pressed)] {
        let decision = Decision::Allow;
        v.cue = Some(Cue { decision, pressed });
        assert_eq!(look(&v, decision), seen);
        assert_eq!(look(&v, Decision::Deny), Look::Rest);
        assert_eq!(rects(&v), before);
    }
    let layout = Layout::new(&v).unwrap();
    let mut labels = layout.cards[0].labels.iter();
    assert!(labels.any(|l| l.text.contains("7s to decide")));
}

#[test]
fn a_way_back_works_on_an_older_frame_and_an_answer_does_not() {
    use crate::testkit::fixture::Fixture;

    let mut f = Fixture::new().unwrap();
    let id = f.output_id();
    let s = f.state_mut();
    let peers = [s.agent_connect(1).unwrap(), s.agent_connect(2).unwrap()];
    let show = |s: &mut State, frame| {
        s.agent_panels(id);
        s.agent_submitted(id, FrameId(frame));
        s.agent_shown(id, FrameId(frame));
    };
    s.agent_propose(peers[0], Scope::Desktop).unwrap();
    show(s, 1);
    s.agent_decide(s.agent_revision(), Decision::Allow);
    show(s, 2);
    s.agent_propose(peers[1], Scope::Desktop).unwrap();
    show(s, 3);
    let on_screen = s.agent_ui.frames[&id].screen.clone().unwrap();
    let at = |decision| {
        let buttons = on_screen.buttons();
        let (_, rect) = *buttons.iter().find(|(d, _)| *d == decision).unwrap();
        Location::new(rect.left() + 9., rect.top() + 9.)
    };
    let shown = s.agent_revision();
    let answer = Some((shown, Decision::Allow));
    assert_eq!(s.agent_button_at(at(Decision::Allow)), answer);

    // The prompt ends before another frame.
    s.agent_decide(shown, Decision::Deny);
    assert_ne!(s.agent_revision(), shown);
    assert_eq!(s.agent_button_at(at(Decision::Allow)), None);
    assert_eq!(s.agent_button_at(at(Decision::Deny)), None);
    let take = Decision::Take(s.agent_panel().active[0].id);
    assert_eq!(s.agent_button_at(at(take)), Some((shown, take)));
}

/// The rich panel, in the bundled fonts.
mod in_fonts {
    use super::*;
    use std::time::Duration;

    const ID: OutputId = OutputId(1);

    fn ui() -> AgentUi {
        AgentUi {
            language: Some(Language::English),
            ..AgentUi::default()
        }
    }

    /// Asks again until `done`, while the worker answers.
    fn soon(mut done: impl FnMut() -> bool) {
        for _ in 0..10_000 {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("the worker did not answer");
    }

    /// Prepares `view` until `done`, as frames would.
    fn until(ui: &mut AgentUi, view: &View, done: impl Fn(&Prepared) -> bool) {
        soon(|| {
            ui.typography.poll();
            ui.prepare(ID, view.clone(), NOW).is_some_and(&done)
        });
    }

    #[test]
    fn bundled_fonts_can_show_the_request_and_list() {
        let rich = Rich::new(&asked(), Language::English).unwrap();
        super::super::preview::set(&mut Typography::default(), rich.set()).unwrap();
    }

    fn asked() -> View {
        let mut v = view();
        v.frame = OutputFrame::new(
            Point::new(0, 0),
            Size::new(1920, 1080).unwrap(),
            Scale120::ONE,
            Transform::Normal,
        )
        .unwrap();
        v.panel.armed = true;
        v
    }

    #[test]
    fn agent_move_uses_only_the_badge_body_in_both_fonts() {
        let mut ui = ui();
        let mut v = asked();
        let id = WindowId::from_parts(7, 3);
        v.windows.get_mut(&id).unwrap().1 = Some(Rect::from_edges(10., 500., 620., 830.).unwrap());
        let fallback = Prepared::bitmap(v.clone()).unwrap();
        until(&mut ui, &v, Prepared::is_rich);
        for panel in [&fallback, &ui.outputs[&ID]] {
            let controls = &panel.layout;
            assert_eq!(controls.badge_at(Location::new(50., 524.)), Some(id));
            for (_, button) in controls.buttons() {
                assert_eq!(controls.badge_at(button.origin()), None);
            }
        }
    }

    #[test]
    fn a_panel_starts_in_the_built_in_font_and_is_upgraded_when_nothing_is_pressed() {
        let mut ui = ui();
        let mut v = asked();
        assert!(!ui.prepare(ID, v.clone(), NOW).unwrap().is_rich());
        v.cue = Some(Cue {
            decision: Decision::Allow,
            pressed: true,
        });
        v.pressed = true;
        soon(|| ui.typography.poll() && !ui.typography.settling());
        assert!(!ui.prepare(ID, v.clone(), NOW).unwrap().is_rich());
        // The other outputs wait for the release too.
        let other = OutputId(2);
        let mut beside = v.clone();
        (beside.cue, beside.pressed) = (None, false);
        let bitmap = Prepared::bitmap(beside.clone()).unwrap();
        ui.outputs.insert(other, bitmap);
        beside.pressed = true;
        assert!(!ui.prepare(other, beside.clone(), NOW).unwrap().is_rich());
        beside.pressed = false;
        assert!(ui.prepare(other, beside, NOW).unwrap().is_rich());
        (v.cue, v.pressed) = (None, false);
        until(&mut ui, &v, Prepared::is_rich);
        // Its hits are of the panel that was drawn.
        for (decision, rect) in ui.outputs[&ID].layout.buttons() {
            let middle = Location::new(
                (rect.left() + rect.right()) / 2.,
                (rect.top() + rect.bottom()) / 2.,
            );
            assert_eq!(ui.outputs[&ID].layout.decision(middle), Some(decision));
        }
    }

    #[test]
    fn a_second_less_and_a_hover_stay_in_fonts_and_repaint_only_themselves() {
        use crate::app::agent::Remaining;

        let mut ui = ui();
        let mut v = asked();
        v.panel.left.insert(
            11,
            Remaining {
                secs: 30,
                total: 30,
            },
        );
        until(&mut ui, &v, Prepared::is_rich);
        let ids = |ui: &AgentUi| -> Vec<_> {
            let elements = ui.outputs[&ID].elements.iter();
            elements.map(|e| e.id().clone()).collect()
        };
        let changed = |a: &[_], b: &[_]| a.iter().zip(b).filter(|(a, b)| a != b).count();
        let first = ids(&ui);
        assert!(ui.prepare(ID, v.clone(), NOW).unwrap().is_rich());
        assert_eq!(ids(&ui), first);

        v.panel.left.insert(11, Remaining { secs: 9, total: 30 });
        assert!(ui.prepare(ID, v.clone(), NOW).unwrap().is_rich());
        let second = ids(&ui);
        assert_eq!(second.len(), first.len());
        assert_eq!(changed(&first, &second), 2, "the bar and the seconds");

        v.cue = Some(Cue {
            decision: Decision::Deny,
            pressed: false,
        });
        assert!(ui.prepare(ID, v, NOW).unwrap().is_rich());
        assert_eq!(changed(&second, &ids(&ui)), 1, "the button");
    }

    #[test]
    fn with_the_fonts_there_the_next_panel_never_shows_the_built_in_font() {
        let mut ui = ui();
        let mut v = asked();
        until(&mut ui, &v, Prepared::is_rich);
        v.panel.revision += 1;
        v.panel.pending.as_mut().unwrap().label = "Agent #9 PID 77".into();
        let revision = v.panel.revision;
        // Until its texts are there the panel before stays, and says it is of before.
        let kept = ui.prepare(ID, v.clone(), NOW).unwrap();
        assert!(kept.is_rich() && kept.view.panel.revision < revision);
        until(&mut ui, &v, |p| {
            assert!(p.is_rich());
            p.view.panel.revision == revision
        });

        // The first panel after a pause: nothing, then the panel.
        ui.clear();
        v.panel.active.clear();
        v.panel.pending.as_mut().unwrap().label = "Agent #10 PID 78".into();
        let waiting = ui.prepare(ID, v.clone(), NOW).unwrap();
        assert!(waiting.interim && waiting.elements.is_empty());
        until(&mut ui, &v, |p| {
            assert!(p.is_rich() || p.interim);
            p.is_rich()
        });
    }

    #[test]
    fn a_name_that_comes_while_the_first_texts_are_made_ends_nothing() {
        let mut ui = ui();
        let mut v = asked();
        until(&mut ui, &v, Prepared::is_rich);
        ui.clear();
        v.panel.active.clear();
        v.panel.pending.as_mut().unwrap().label = "Agent #10 PID 78".into();
        assert!(ui.prepare(ID, v.clone(), NOW).unwrap().interim);
        let window = WindowId::from_parts(7, 3);
        v.windows.get_mut(&window).unwrap().0 = "First.Name".into();
        assert!(
            ui.prepare(ID, v.clone(), NOW).is_some(),
            "nobody saw the old one"
        );
        until(&mut ui, &v, Prepared::is_rich);
        v.windows.get_mut(&window).unwrap().0 = "Second.Name".into();
        assert!(ui.prepare(ID, v, NOW).is_none());
    }

    #[test]
    fn an_empty_panel_is_not_kept_once_a_grant_lives() {
        let mut ui = ui();
        let mut v = asked();
        until(&mut ui, &v, Prepared::is_rich);
        ui.clear();
        let active = std::mem::take(&mut v.panel.active);
        v.panel.pending.as_mut().unwrap().label = "Agent #10 PID 78".into();
        assert!(ui.prepare(ID, v.clone(), NOW).unwrap().interim);
        v.panel.revision += 1;
        v.panel.pending = None;
        v.panel.active = active;
        v.panel.active[0].label = "Agent #11 PID 79".into();
        let next = ui.prepare(ID, v, NOW).unwrap();
        assert!(!next.interim && !next.elements.is_empty());
    }

    /// Shows the panel of `id` in fonts, then fails to upload its texts.
    fn fail_uploads(s: &mut State, id: OutputId) {
        use crate::elements::overlay::{OverlayCache, output_elements};
        use crate::testkit::recording::RecordingRenderer;

        let mut scene = None;
        soon(|| {
            s.agent_ui.typography.poll();
            scene = Some(s.scene_for(id));
            s.agent_ui.outputs[&id].is_rich()
        });
        let scene = scene.unwrap();
        assert!(s.agent_ui.outputs[&id].is_drawn());
        let mut renderer = RecordingRenderer::new();
        renderer.fail_imports(true);
        let frame = s.output_frame(id).unwrap();
        let mut cache = OverlayCache::new();
        output_elements(&mut renderer, &scene, &frame, &mut cache).unwrap();
    }

    #[test]
    fn a_frame_with_a_failed_upload_ends_every_request_and_grant() {
        use crate::testkit::fixture::Fixture;

        // On the current panel, and on one that a refusal has outdated.
        for outdated in [false, true] {
            let mut f = Fixture::new().unwrap();
            let id = f.output_id();
            let s = f.state_mut();
            s.agent_ui.language = Some(Language::English);
            let peers = [s.agent_connect(1).unwrap(), s.agent_connect(2).unwrap()];
            s.agent_propose(peers[0], Scope::Desktop).unwrap();
            s.agent_panels(id);
            s.agent_submitted(id, FrameId(1));
            s.agent_shown(id, FrameId(1));
            s.agent_decide(s.agent_revision(), Decision::Allow);
            s.agent_panels(id);
            s.agent_submitted(id, FrameId(2));
            s.agent_shown(id, FrameId(2));
            s.agent_propose(peers[1], Scope::Desktop).unwrap();
            fail_uploads(s, id);
            if outdated {
                s.agent_decide(s.agent_revision(), Decision::Deny);
            }
            assert!(!s.agent_ui_ready(id) && !s.agent_ui_outdated(id));
            assert!(s.agent_controls());
            s.agent_submitted(id, FrameId(3));
            assert!(!s.agent_controls());

            // The next panel does not try again.
            s.scene_for(id);
            assert!(s.agent_ui.plain && s.agent_ui.outputs.is_empty());
        }
    }

    #[test]
    fn a_pointers_name_comes_when_it_is_ready_and_a_failed_upload_of_it_costs_nothing_else() {
        use crate::app::redraw::{DamageCause, DamageCauses};
        use crate::elements::overlay::{OverlayCache, output_elements};
        use crate::elements::scene::SceneSnapshot;
        use crate::testkit::fixture::Fixture;
        use crate::testkit::recording::RecordingRenderer;
        use serde_json::{Value, json};

        fn tell(s: &mut State, peer: u64, mut command: Value) {
            command["id"] = 1.into();
            let reply = s
                .agent_command(peer, command)
                .expect("a reply at once")
                .body;
            assert_eq!(reply["ok"], true, "{reply}");
        }

        let mut f = Fixture::new().unwrap();
        let mut client = f.connect().unwrap();
        f.map_toplevel(&mut client).unwrap();
        let id = f.output_id();
        let s = f.state_mut();
        s.agent_ui.language = Some(Language::English);
        let peer = s.agent_connect(142).unwrap();
        tell(s, peer, json!({"op":"hello","version":2,"name":"Claude"}));
        s.agent_propose(peer, Scope::Desktop).unwrap();
        s.agent_panels(id);
        s.agent_submitted(id, FrameId(1));
        s.agent_shown(id, FrameId(1));
        s.agent_decide(s.agent_revision(), Decision::Allow);
        soon(|| {
            s.agent_ui.typography.poll();
            s.scene_for(id);
            s.agent_ui.outputs[&id].is_rich()
        });
        s.agent_submitted(id, FrameId(2));
        s.agent_shown(id, FrameId(2));
        let panels = s.scene_for(id).scanout_panels.len();
        let epoch = s.agent_panel().active[0].epoch;
        let window = s.windows.world().stack[0];
        let window = s.windows.rect(window).unwrap();
        let point = |dx: f64| {
            let (x, y) = (window.left() + 10. + dx, window.top() + 10.);
            json!({"op":"move","epoch":epoch,"x":x,"y":y})
        };

        tell(s, peer, point(0.));
        let number = s.scene_for(id);
        assert_eq!(number.scanout_panels.len(), panels + 1, "until it is ready");
        assert!(s.agent_ui_ready(id) && !s.agent_ui.typography.settling());
        soon(|| s.agent_ui.typography.poll());
        let named = s.scene_for(id);
        assert_eq!(named.scanout_panels.len(), panels + 2);
        let ids = |scene: &SceneSnapshot| -> Vec<_> {
            scene
                .scanout_panels
                .iter()
                .map(|e| e.id().clone())
                .collect()
        };
        assert_eq!(ids(&named)[..panels], ids(&number)[..panels]);
        assert_eq!(
            ids(&s.scene_for(id)),
            ids(&named),
            "nothing is painted again"
        );

        // The panel's texts are uploaded, then the name comes and cannot be.
        let frame = s.output_frame(id).unwrap();
        let (mut renderer, mut cache) = (RecordingRenderer::new(), OverlayCache::new());
        let mut drawn = |scene: &SceneSnapshot, fail| {
            renderer.fail_imports(fail);
            let placed = output_elements(&mut renderer, scene, &frame, &mut cache);
            placed.unwrap().elements.len()
        };
        let before = drawn(&number, false);
        assert_eq!(drawn(&named, true), before);
        assert!(s.agent_ui_ready(id));
        // The pointer was painted for its name: one more frame has it as without.
        s.take_redraw();
        s.agent_submitted(id, FrameId(3));
        let asked = s.take_redraw().causes();
        assert_eq!(asked, DamageCauses::from([DamageCause::Scanout]));
        for dx in [0., 5.] {
            tell(s, peer, point(dx));
            assert_eq!(
                s.scene_for(id).scanout_panels.len(),
                panels + 1,
                "not again"
            );
        }
        assert!(s.agent_ui_ready(id) && !s.agent_ui.plain);
        assert!(s.agent_ui.outputs[&id].is_rich());
        s.take_redraw();
        s.agent_submitted(id, FrameId(4));
        assert_eq!(s.take_redraw().causes(), DamageCauses::default());
        assert!(s.agent_desktop(), "the grant lives");
    }

    fn ms(t: u64) -> MonoTime {
        MonoTime::from_since_origin(Duration::from_millis(t))
    }

    /// A frame made at `now` ms that shows 8 ms later.
    fn frame(now: u64) -> FrameTime {
        FrameTime {
            now: ms(now),
            target: ms(now + 8),
        }
    }

    fn cue(decision: Decision) -> Option<Cue> {
        Some(Cue {
            decision,
            pressed: false,
        })
    }

    #[test]
    fn a_hover_moves_one_button_of_the_same_view_and_then_draws_nothing_new() {
        let mut ui = ui();
        ui.animated = true;
        let mut v = asked();
        until(&mut ui, &v, Prepared::is_rich);
        v.cue = cue(Decision::Deny);
        ui.prepare(ID, v.clone(), frame(1000)).unwrap();
        assert!(ui.moves(ID, frame(1000).target));

        let mut before = ui.outputs.remove(&ID).unwrap();
        let kept = |p: &Prepared| (p.layout.clone(), p.texts.as_ref().unwrap().lines.clone());
        let ids = |p: &Prepared| -> Vec<_> { p.elements.iter().map(|e| e.id().clone()).collect() };
        let (layout, lines) = kept(&before);
        let buttons = layout.buttons();
        for now in [1016, 1032, 1048, 1092] {
            let drawn = ids(&before);
            ui.outputs.insert(ID, before);
            ui.prepare(ID, v.clone(), frame(now)).unwrap();
            before = ui.outputs.remove(&ID).unwrap();
            let next = ids(&before);
            assert_eq!(next.len(), drawn.len());
            let changed = next.iter().zip(&drawn).filter(|(a, b)| a != b).count();
            assert_eq!(changed, 1, "the button alone at {now}");
            let (same_layout, same_lines) = kept(&before);
            assert!(Rc::ptr_eq(&same_layout, &layout));
            assert!((same_lines.iter().zip(&lines)).all(|(a, b)| Rc::ptr_eq(a, b)));
            assert_eq!(same_layout.buttons(), buttons);
        }
        assert!(!ui.moves(ID, frame(1092).target), "its last frame");
        assert_eq!(before.paints, ButtonPaints::default());

        let settled = ids(&before);
        ui.outputs.insert(ID, before);
        ui.prepare(ID, v.clone(), frame(5000)).unwrap();
        assert_eq!(ids(&ui.outputs[&ID]), settled);
        assert!(!ui.moves(ID, frame(5000).target));
    }

    #[test]
    fn nothing_moves_without_animations_in_the_built_in_font_or_once_the_panel_is_gone() {
        let mut v = asked();
        let mut still = ui();
        until(&mut still, &v, Prepared::is_rich);
        v.cue = cue(Decision::Deny);
        still.prepare(ID, v.clone(), frame(1000)).unwrap();
        assert!(!still.moves(ID, ms(1000)));

        let mut ui = ui();
        ui.animated = true;
        v.cue = None;
        until(&mut ui, &v, Prepared::is_rich);
        v.cue = cue(Decision::Deny);
        ui.prepare(ID, v.clone(), frame(1000)).unwrap();
        assert!(ui.moves(ID, ms(1010)));
        ui.plain = true;
        v.cue = cue(Decision::Allow);
        assert!(!ui.prepare(ID, v.clone(), frame(1010)).unwrap().is_rich());
        assert!(!ui.moves(ID, ms(1010)));

        ui.plain = false;
        until(&mut ui, &v, Prepared::is_rich);
        v.cue = cue(Decision::Deny);
        ui.prepare(ID, v, frame(2000)).unwrap();
        assert!(ui.moves(ID, ms(2010)));
        ui.clear();
        assert!(!ui.moves(ID, ms(2010)));
    }

    #[test]
    fn a_panel_kept_or_refused_midway_rests_in_its_declared_colors() {
        /// A panel in fonts whose Deny is on its way to the hovered color.
        fn midway() -> (AgentUi, View) {
            let mut ui = ui();
            ui.animated = true;
            let mut v = asked();
            until(&mut ui, &v, Prepared::is_rich);
            v.cue = cue(Decision::Deny);
            ui.prepare(ID, v.clone(), frame(1000)).unwrap();
            assert!(ui.moves(ID, ms(1026)));
            assert_ne!(ui.outputs[&ID].paints, ButtonPaints::default());
            (ui, v)
        }
        let rests = |ui: &AgentUi| {
            assert!(!ui.moves(ID, ms(1026)), "asks for no frame");
            let kept = &ui.outputs[&ID];
            assert_eq!(kept.paints, ButtonPaints::default());
            let Face::Rich(rich) = &kept.layout.face else {
                panic!("kept in fonts");
            };
            let lines = &kept.texts.as_ref().unwrap().lines;
            let still = rich.items(kept.view.frame, lines, &ButtonPaints::default());
            for (layer, still) in kept.layers.iter().zip(&still.unwrap()) {
                assert!(paints_alike(&layer.items, still));
            }
        };

        // Another panel, whose texts are being made.
        let (mut ui, mut v) = midway();
        v.panel.revision += 1;
        v.panel.pending.as_mut().unwrap().label = "Agent #9 PID 77".into();
        let kept = ui.prepare(ID, v.clone(), frame(1018)).unwrap();
        assert!(kept.view.panel.revision < v.panel.revision);
        rests(&ui);
        let revision = v.panel.revision;
        until(&mut ui, &v, |p| p.view.panel.revision == revision);
        assert!(!ui.moves(ID, NOW.target), "a new panel is there at once");

        // Texts that change under a press.
        let (mut ui, mut v) = midway();
        v.cue.as_mut().unwrap().pressed = true;
        v.pressed = true;
        v.panel.pending.as_mut().unwrap().label = "Agent #9 PID 77".into();
        let kept = ui.prepare(ID, v, frame(1018)).unwrap();
        assert!(!kept.view.pressed);
        rests(&ui);

        // An app that goes by another name: nothing of the panel is drawn.
        let (mut ui, mut v) = midway();
        let window = WindowId::from_parts(7, 3);
        v.windows.get_mut(&window).unwrap().0 = "Second.Name".into();
        assert!(ui.prepare(ID, v, frame(1018)).is_none());
        assert!(!ui.moves(ID, ms(1026)));
    }

    #[test]
    fn a_hover_asks_for_frames_until_it_settles_and_an_answer_counts_meanwhile() {
        use crate::app::clock::pinned::Pin;
        use crate::app::presentation::Redraw;
        use crate::app::redraw::DamageCauses;
        use crate::output::FrameId;
        use crate::testkit::fixture::Fixture;

        /// Whether the frame made at `now` asks for another, and that no capture is told.
        fn asks(f: &mut Fixture, pin: &Pin, id: OutputId, now: u64, redraw: Redraw) -> bool {
            pin.set(ms(now));
            let s = f.state_mut();
            let _ = s.scene_at(id, frame(now).target);
            let _ = s.take_redraw();
            s.animation_frame_drawn(id, redraw);
            if redraw == Redraw::Unchanged {
                let asked = s.take_redraw();
                assert!(asked.animating.is_empty(), "not again for the same refresh");
                assert_eq!(
                    asked.frame_callbacks.contains(&id),
                    s.agent_ui_moves(id, frame(now).target)
                );
                s.animation_tick(id);
            }
            let asked = s.take_redraw();
            assert_eq!(asked.causes(), DamageCauses::default());
            asked.animating.contains(&id)
        }

        const DRAWN: Redraw = Redraw::Submitted(FrameId(2));
        let pin = Pin::at(ms(0));
        let mut f = Fixture::new().unwrap();
        let id = f.output_id();
        let s = f.state_mut();
        s.agent_ui.animated = true;
        s.agent_ui.language = Some(Language::English);
        let peer = s.agent_connect(142).unwrap();
        s.agent_propose(peer, Scope::Desktop).unwrap();
        soon(|| {
            s.agent_ui.typography.poll();
            let _ = s.scene_for(id);
            s.agent_ui.outputs[&id].is_rich()
        });
        s.agent_submitted(id, FrameId(1));
        s.agent_shown(id, FrameId(1));
        let [deny, _] = s.agent_ui.consent_rects(id).unwrap();
        let (x, y) = (
            (deny.left() + deny.right()) / 2.,
            (deny.top() + deny.bottom()) / 2.,
        );
        assert!(!asks(&mut f, &pin, id, 1000, DRAWN), "at rest");

        f.pointer_at(x, y);
        for now in [1100, 1116, 1150, 1191] {
            assert!(asks(&mut f, &pin, id, now, DRAWN), "{now}");
            assert!(f.state().agent_visible(id) && f.state().agent_ui_ready(id));
        }
        assert!(!asks(&mut f, &pin, id, 1192, DRAWN), "the last frame of it");
        assert!(!asks(&mut f, &pin, id, 1300, DRAWN));

        // The color of a frame can round to that of the one before.
        f.pointer_at(1., 700.);
        assert!(asks(&mut f, &pin, id, 1310, DRAWN));
        for now in [1326, 1342, 1441] {
            assert!(asks(&mut f, &pin, id, now, Redraw::Unchanged), "{now}");
        }
        assert!(!asks(&mut f, &pin, id, 1442, Redraw::Unchanged));
        let shown = &f.state().agent_ui.outputs[&id];
        assert_eq!(shown.paints, ButtonPaints::default(), "the last color");

        f.pointer_at(x, y);
        assert!(asks(&mut f, &pin, id, 1500, DRAWN));
        f.click(x, y);
        assert!(f.state().agent_panel().pending.is_none(), "denied midway");
    }

    #[test]
    fn a_configuration_without_animations_stills_the_buttons() {
        use crate::config::{AnimationsConfig, Config};
        use crate::testkit::fixture::Fixture;

        let mut f = Fixture::new().unwrap();
        let s = f.state_mut();
        s.animate_as_configured();
        assert!(s.agent_ui.animated);
        s.use_config(Config {
            animations: AnimationsConfig::AT_ONCE,
            ..Config::default()
        });
        assert!(!s.agent_ui.animated);
    }
}

#[test]
fn bitmap_fits_sixteen_rows_with_extension_and_a_joint_prompt() {
    use crate::app::agent::{Closing, EndsBy, Remaining};
    let mut view = view();
    view.frame = OutputFrame::new(
        Point::new(0, 0),
        Size::new(640, 511).unwrap(),
        Scale120::ONE,
        Transform::Normal,
    )
    .unwrap();
    let panel = &mut view.panel;
    panel.pending.as_mut().unwrap().pair = Some(333);
    panel.active = (2..=17)
        .map(|peer| Grant {
            access: Access::Screen,
            ..grant(peer, Scope::Desktop)
        })
        .collect();
    for g in &panel.active {
        panel.closing.insert(
            g.id,
            Closing {
                by: EndsBy::Unused,
                left: Remaining {
                    secs: 55,
                    total: 300,
                },
                extendable: true,
            },
        );
    }
    let layout = Layout::new(&view).unwrap();
    let card = &layout.cards[0];
    assert!(
        card.buttons
            .iter()
            .any(|b| b.text == "Allow viewing and control")
    );
    for grant in &view.panel.active {
        for decision in [Decision::Take(grant.id), Decision::Extend(grant.id)] {
            let b = card
                .buttons
                .iter()
                .find(|b| b.decision == decision)
                .unwrap();
            assert_eq!(layout.decision(b.rect.origin()), Some(decision));
            assert!(
                card.buttons
                    .iter()
                    .all(|other| other.decision == decision || !b.rect.intersects(&other.rect))
            );
        }
    }
    assert!(
        card.labels
            .iter()
            .any(|l| l.text.contains("Unused") && l.text.contains("0:55"))
    );
}

#[test]
fn an_extension_is_hit_only_while_the_warning_is_on_screen() {
    use crate::app::agent::{Closing, EndsBy, Remaining};
    let mut ui = AgentUi::default();
    let mut v = view();
    let id = OutputId(1);
    let shown = |ui: &AgentUi| ui.frames[&id].screen.clone().unwrap();
    ui.prepare(id, v.clone(), NOW).unwrap();
    ui.submitted(id, FrameId(1), true);
    assert!(ui.shown(id, FrameId(1)));
    let consent = ui.consent_rects(id).unwrap();
    v.panel.closing.insert(
        12,
        Closing {
            by: EndsBy::Limit,
            left: Remaining {
                secs: 300,
                total: 1800,
            },
            extendable: true,
        },
    );
    let layout = &ui.prepare(id, v.clone(), NOW).unwrap().layout;
    let extend = Decision::Extend(12);
    let point = layout
        .buttons()
        .into_iter()
        .find(|(d, _)| *d == extend)
        .unwrap()
        .1
        .origin();
    ui.submitted(id, FrameId(2), true);
    assert_eq!(shown(&ui).decision(point), None);
    assert!(ui.shown(id, FrameId(2)));
    assert_eq!(ui.consent_rects(id), Some(consent));
    assert_eq!(shown(&ui).decision(point), Some(extend));
    v.panel.closing.clear();
    ui.prepare(id, v, NOW).unwrap();
    ui.submitted(id, FrameId(3), true);
    assert_eq!(shown(&ui).decision(point), Some(extend));
    assert!(ui.shown(id, FrameId(3)));
    assert_eq!(shown(&ui).decision(point), None);
}

impl State {
    /// Submit the real rich hit regions without waiting for asynchronous font rasterization.
    pub(in crate::app) fn submit_japanese_controls(&mut self, id: OutputId, frame: FrameId) {
        let view = View::new(
            self.output_frame(id).unwrap(),
            self.agent_panel(),
            |scope| self.agent_target_label(scope),
            |_| None,
        );
        let rich = Rich::new(&view, Language::Japanese).unwrap();
        self.agent_ui
            .outputs
            .insert(id, Prepared::new(view, Face::Rich(rich)));
        self.agent_submitted(id, frame);
    }
}

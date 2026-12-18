// SPDX-License-Identifier: GPL-3.0-or-later

use super::layout::{GOLD, TEAL};
use super::*;
use crate::app::agent::Grant;
use crate::wm::WindowId;
use koke_geom::{Scale120, Size, Transform};
use smithay::backend::renderer::element::Element;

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
        let card = &state.agent_ui.outputs[&id].layout.cards[0];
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
        let point = state.agent_ui.outputs[&id].layout.cards[0].buttons[0]
            .rect
            .origin();
        assert_eq!(state.agent_button_at(point), None);
        state.agent_submitted(id, FrameId(2));
        state.agent_shown(id, FrameId(1));
        assert_eq!(state.agent_button_at(point), None);
        state.agent_shown(id, FrameId(2));
        assert_eq!(
            state.agent_button_at(point),
            Some((state.agent_revision(), Decision::TakeAll))
        );
    }
}

#[test]
fn changing_the_pending_app_label_cannot_reuse_a_presented_confirmation() {
    let mut ui = AgentUi::default();
    let id = OutputId(1);
    let mut view = view();
    ui.prepare(id, view.clone()).unwrap();
    view.windows.get_mut(&WindowId::from_parts(7, 3)).unwrap().0 = "NewTarget".into();
    assert!(ui.prepare(id, view).is_none());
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
        peer,
        scope,
        epoch: 1,
        seat: crate::app::agent::SeatMode::Separate,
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
        notice: None,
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
            .any(|l| l.text.contains("30s") && l.text.contains("300s"))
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
        Decision::Take(2),
        Decision::Take(3),
        Decision::TakeAll,
    ] {
        let button = panel
            .buttons
            .iter()
            .find(|b| b.decision == decision)
            .unwrap();
        let p = button.rect.origin();
        assert!(view.frame.logical_rect().to_f64().contains_point(p));
        assert_eq!(layout.decision(p, true), Some(decision));
        assert_ne!(
            layout.decision(Point::new(button.rect.right(), p.y()), true),
            Some(decision)
        );
        assert_eq!(layout.decision(p, false), None);
    }
    assert!(layout.contains(panel.rect.origin()));
    assert_eq!(layout.decision(panel.rect.origin(), true), None);
}

#[test]
fn desktop_has_a_gold_frame_and_only_a_global_take_back() {
    let mut view = view();
    view.panel.active = vec![grant(1, Scope::Desktop)];
    view.panel.pending = None;
    let layout = Layout::new(&view).unwrap();
    assert_eq!(layout.cards.len(), 1);
    assert_eq!(layout.cards[0].buttons.len(), 1);
    assert_eq!(layout.cards[0].buttons[0].decision, Decision::TakeAll);
    assert!(
        layout
            .borders
            .iter()
            .any(|(r, c)| *r == view.frame.logical_rect().to_f64() && *c == GOLD)
    );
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
    assert!(layout.borders.is_empty());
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
    assert!(layout.borders.contains(&(rect, TEAL)));
    assert_eq!(layout.cards.len(), 2);
    let button = &layout.cards[1].buttons[0];
    assert_eq!(
        layout.decision(button.rect.origin(), true),
        Some(Decision::Take(2))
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
    let first = ui.prepare(id, view.clone()).unwrap().elements[0]
        .id()
        .clone();
    assert_eq!(
        ui.prepare(id, view.clone()).unwrap().elements[0].id(),
        &first
    );
    view.panel.revision += 1;
    assert_ne!(ui.prepare(id, view).unwrap().elements[0].id(), &first);
}

#[test]
fn a_moving_window_changes_hits_only_when_the_new_frame_is_shown() {
    let mut frames = PanelFrames::default();
    let panel = |left: f64| {
        let mut v = view();
        let rect = Rect::from_edges(left, 500., left + 400., 720.).unwrap();
        v.windows.get_mut(&WindowId::from_parts(7, 3)).unwrap().1 = Some(rect);
        Rc::new(Layout::new(&v).unwrap())
    };
    let old = panel(-1000.);
    let new = panel(-550.);
    let at = old.cards[1].buttons[0].rect.origin();
    let next = new.cards[1].buttons[0].rect.origin();
    frames.submit(FrameId(1), old);
    assert!(frames.show(FrameId(1)));
    frames.submit(FrameId(2), new.clone());
    frames.submit(FrameId(3), new);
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

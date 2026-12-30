// SPDX-License-Identifier: GPL-3.0-or-later
//! A physical release renews both halves of the grant shown on screen.

use serde_json::{Value, json};

use super::{
    BTN_LEFT, Fixture, GlobalLogical, InputEvent, Point, at_ms, control_at, show_controls,
};
use crate::app::agent::{Access, Decision, SeatMode};
use crate::app::clock::pinned::Pin;
use crate::app::input::remote::SenderInput;

pub(in crate::app::input) struct Warning {
    pin: Pin,
    peer: u64,
    ids: [u64; 2],
    epochs: [u64; 2],
    pub(in crate::app::input) at: Point<f64, GlobalLogical>,
}

fn command(f: &mut Fixture, peer: u64, request: Value) -> Value {
    let reply = f.state_mut().agent_command(peer, request).unwrap().body;
    assert_eq!(reply["ok"], true, "{reply}");
    reply
}

fn connect(f: &mut Fixture) -> u64 {
    let peer = f.state_mut().agent_connect(200).unwrap();
    command(f, peer, json!({"id":1,"op":"hello","version":2}));
    peer
}

fn approve(f: &mut Fixture, peer: u64) -> [u64; 2] {
    let reply = command(
        f,
        peer,
        json!({"id":2,"op":"request","desktop":true,"access":"both"}),
    );
    show_controls(f);
    let revision = f.state().agent_revision();
    f.state_mut().agent_decide(revision, Decision::Allow);
    show_controls(f);
    // The first frame activates the pair. Only the next one carries the warning.
    show_controls(f);
    ["grant", "screen_grant"].map(|key| reply[key].as_u64().unwrap())
}

// The one-minute limit is earlier than either inactivity deadline throughout these clicks.
fn epochs_at_limit(f: &mut Fixture, peer: u64, ids: [u64; 2], deadline_ms: u64) -> [u64; 2] {
    use koke_time::{Clock, MonoTime};

    let status = command(f, peer, json!({"id":3,"op":"status"}));
    let grants = status["grants"].as_array().unwrap();
    assert_eq!(grants.len(), 2);
    let now = f
        .state()
        .clock
        .now()
        .saturating_duration_since(MonoTime::ORIGIN);
    ids.map(|id| {
        let grant = grants.iter().find(|g| g["grant"] == id).unwrap();
        assert_eq!(grant["state"], "active");
        assert_eq!(grant["ends_by"], "limit");
        let left = grant["expires_ms"].as_u64().unwrap();
        assert_eq!(now.as_millis() as u64 + left, deadline_ms);
        grant["epoch"].as_u64().unwrap()
    })
}

impl Warning {
    pub(in crate::app::input) fn present(f: &mut Fixture) -> Self {
        let mut config = f.state().config().clone();
        config.agent.control = true;
        config.agent.desktop.limit_minutes = Some(1);
        f.use_config(config);
        let pin = Pin::at(at_ms(0));
        let peer = connect(f);
        let ids = approve(f, peer);
        pin.set(at_ms(10_000));
        let epochs = epochs_at_limit(f, peer, ids, 60_000);
        let at = control_at(f, Decision::Extend(ids[0]));
        Self {
            pin,
            peer,
            ids,
            epochs,
            at,
        }
    }

    pub(in crate::app::input) fn unchanged(&self, f: &mut Fixture) {
        assert_eq!(epochs_at_limit(f, self.peer, self.ids, 60_000), self.epochs);
    }

    pub(in crate::app::input) fn renewed(&self, f: &mut Fixture) {
        assert_eq!(epochs_at_limit(f, self.peer, self.ids, 70_000), self.epochs);
    }

    fn press(&self, f: &mut Fixture) {
        f.pointer_at(self.at.x(), self.at.y());
        f.button(BTN_LEFT, true);
        self.unchanged(f);
    }
}

#[test]
fn mouse_release_extends_the_shown_pair() {
    let mut f = Fixture::new().unwrap();
    let warning = Warning::present(&mut f);
    warning.press(&mut f);
    f.button(BTN_LEFT, false);
    warning.renewed(&mut f);
}

#[test]
fn virtual_and_remote_clicks_cannot_extend_even_over_the_physical_pointer() {
    use wayland_client::protocol::wl_pointer::ButtonState::{Pressed, Released};

    let mut f = Fixture::new().unwrap();
    let warning = Warning::present(&mut f);
    f.pointer_at(warning.at.x(), warning.at.y());
    let mut client = f.connect().unwrap();
    let pointer = client.virtual_pointer(None).unwrap();
    pointer.button(0, BTN_LEFT, Pressed);
    pointer.button(0, BTN_LEFT, Released);
    f.roundtrip(&mut client).unwrap();
    warning.unchanged(&mut f);

    f.pointer_at(warning.at.x(), warning.at.y());
    let sender = f.state_mut().open_sender();
    for pressed in [true, false] {
        f.state_mut().sender_acts(
            sender,
            SenderInput::Button {
                code: BTN_LEFT,
                pressed,
            },
        );
    }
    f.state_mut().close_sender(sender);
    warning.unchanged(&mut f);
}

#[test]
fn release_after_expiry_cannot_bring_back_either_epoch() {
    let mut f = Fixture::new().unwrap();
    let warning = Warning::present(&mut f);
    warning.press(&mut f);
    warning.pin.set(at_ms(60_001));
    f.button(BTN_LEFT, false);
    let status = command(&mut f, warning.peer, json!({"id":4,"op":"status"}));
    assert!(status["grants"].as_array().unwrap().is_empty());
    for id in warning.ids {
        assert!(
            status["ended"]
                .as_array()
                .unwrap()
                .iter()
                .any(|g| { g["grant"] == id && g["reason"] == "expired" })
        );
    }
}

#[test]
fn a_late_release_cannot_extend_the_replacement_in_the_same_place() {
    let mut f = Fixture::new().unwrap();
    let warning = Warning::present(&mut f);
    warning.press(&mut f);
    f.state_mut().agent_disconnect(warning.peer);
    // A new approval needs a free seat. The old device goes away before its last release.
    f.inject(InputEvent::PointerReset);
    let peer = connect(&mut f);
    let ids = approve(&mut f, peer);
    assert_ne!(ids, warning.ids);
    assert_eq!(control_at(&f, Decision::Extend(ids[0])), warning.at);
    warning.pin.set(at_ms(20_000));
    let epochs = epochs_at_limit(&mut f, peer, ids, 70_000);
    f.pointer_at(warning.at.x(), warning.at.y());
    f.button(BTN_LEFT, false);
    assert_eq!(epochs_at_limit(&mut f, peer, ids, 70_000), epochs);
}

#[test]
fn taking_a_desktop_pair_leaves_an_unrelated_request_pending() {
    let mut f = Fixture::new().unwrap();
    let warning = Warning::present(&mut f);
    let other = connect(&mut f);
    let reply = command(
        &mut f,
        other,
        json!({"id":2,"op":"request","access":"screen","desktop":true}),
    );
    show_controls(&mut f);
    let at = control_at(&f, Decision::Take(warning.ids[0]));
    f.click(at.x(), at.y());
    let panel = f.state().agent_panel();
    assert!(panel.active.is_empty());
    assert_eq!(panel.pending.unwrap().id, reply["grant"].as_u64().unwrap());
}

fn present_rich(f: &mut Fixture) {
    let frame = crate::output::FrameId(f.state().agent_revision());
    for id in f.output_ids() {
        f.state_mut().submit_japanese_controls(id, frame);
        f.state_mut().agent_shown(id, frame);
        assert!(f.state().agent_visible(id));
    }
}

fn desktop_row(f: &mut Fixture, access: Access) -> (u64, u64) {
    let peer = connect(f);
    let mut request = json!({"id":2,"op":"request","desktop":true});
    if access == Access::Screen {
        request["access"] = json!("screen");
    }
    let reply = command(f, peer, request);
    present_rich(f);
    let revision = f.state().agent_revision();
    f.state_mut().agent_decide(revision, Decision::Allow);
    present_rich(f);
    (peer, reply["grant"].as_u64().unwrap())
}

fn click_in_place(f: &mut Fixture) {
    f.button(BTN_LEFT, true);
    f.button(BTN_LEFT, false);
}

#[test]
fn resting_pointer_cannot_switch_from_row_six_to_allow() {
    let mut f = Fixture::with_outputs(&[super::OutputSpec {
        mode: (1280, 1080),
        scale: 120,
    }])
    .unwrap();
    let mut app = f.connect().unwrap();
    f.map_toplevel(&mut app).unwrap();
    f.state_mut().publish_toplevels();
    let list = f.state().toplevel_list();
    let name = list.identifier(list.id_of(super::front(&f)).unwrap());
    let pin = Pin::at(at_ms(0));
    desktop_row(&mut f, Access::Input(SeatMode::Existing));
    for _ in 0..4 {
        desktop_row(&mut f, Access::Screen);
    }
    let (_, last) = desktop_row(&mut f, Access::Screen);
    let rev = f.state().agent_revision();
    f.state_mut().agent_decide(rev, Decision::ToggleList);
    present_rich(&mut f);
    let at = Point::new(840., 450.);
    f.pointer_at(at.x(), at.y());
    assert_eq!(
        f.state().agent_button_at(at).unwrap().1,
        Decision::Take(last)
    );
    let peer = connect(&mut f);
    let request = command(
        &mut f,
        peer,
        json!({"id":2,"op":"request","window":name,"seat":"separate"}),
    );
    present_rich(&mut f);
    pin.set(at_ms(1000));
    assert!(f.state().agent_allow_armed());
    assert_eq!(f.state().agent_button_at(at).unwrap().1, Decision::Allow);
    click_in_place(&mut f);
    assert!(f.state().agent_panel().pending.is_some());
    assert_eq!(f.state().agent_cue(f.output_id()), None);
    f.pointer_at(10., 10.);
    f.pointer_at(at.x(), at.y());
    click_in_place(&mut f);
    assert!(
        f.state()
            .agent_panel()
            .active
            .iter()
            .any(|g| Some(g.id) == request["grant"].as_u64())
    );
}

pub(in crate::app::input) struct Overlap {
    _pin: Pin,
    owner: u64,
    peer: u64,
    view: u64,
    grant: u64,
}

impl Overlap {
    pub(in crate::app::input) fn open(f: &mut Fixture) -> Self {
        let mut config = f.state().config().clone();
        config.agent.desktop.limit_minutes = Some(1);
        f.use_config(config);
        let pin = Pin::at(at_ms(0));
        let (owner, grant) = desktop_row(f, Access::Input(SeatMode::Existing));
        let (peer, view) = desktop_row(f, Access::Screen);
        pin.set(at_ms(10_000));
        present_rich(f);
        Self {
            _pin: pin,
            owner,
            peer,
            view,
            grant,
        }
    }

    pub(in crate::app::input) fn release_view(&self, f: &mut Fixture) {
        let at = f.state().pointer_location();
        let old = Decision::Take(self.grant);
        assert_eq!(f.state().agent_button_at(at).unwrap().1, old);
        command(
            f,
            self.peer,
            json!({"id":3,"op":"release","grant":self.view}),
        );
        let frame = crate::output::FrameId(f.state().agent_revision());
        for id in f.output_ids() {
            f.state_mut().submit_japanese_controls(id, frame);
            if id == f.output_id() {
                assert_eq!(f.state().agent_cue(id).unwrap().decision, old);
            }
            f.state_mut().agent_shown(id, frame);
        }
        assert_eq!(
            f.state().agent_button_at(at).unwrap().1,
            Decision::Extend(self.grant)
        );
    }

    pub(in crate::app::input) fn check(&self, f: &mut Fixture, renewed: bool) {
        let status = command(f, self.owner, json!({"id":3,"op":"status"}));
        assert_eq!(
            status["grants"][0]["expires_ms"],
            if renewed { 60_000 } else { 50_000 }
        );
    }
}

#[test]
fn resting_pointer_cannot_extend_in_place_of_take_back() {
    let mut f = Fixture::new().unwrap();
    let overlap = Overlap::open(&mut f);
    f.pointer_at(840., 92.);
    overlap.release_view(&mut f);
    f.pointer_by(1., 0.);
    click_in_place(&mut f);
    overlap.check(&mut f, false);
    assert_eq!(f.state().agent_cue(f.output_id()), None);
    f.pointer_at(10., 10.);
    f.pointer_at(840., 92.);
    click_in_place(&mut f);
    overlap.check(&mut f, true);
}

#[test]
fn resting_pointer_over_an_app_needs_only_the_arming_delay() {
    let mut f = Fixture::new().unwrap();
    let pin = Pin::at(at_ms(0));
    let mut client = f.connect().unwrap();
    f.map_toplevel(&mut client).unwrap();
    f.key(super::KEY_LEFTMETA, true);
    f.drag((30., 20.), (800., 115.));
    f.key(super::KEY_LEFTMETA, false);
    assert!(
        f.state()
            .windows
            .rect(super::front(&f))
            .unwrap()
            .contains_point(f.state().pointer_location())
    );
    super::agent_request(&mut f, super::Scope::Desktop);
    assert_eq!(
        f.state()
            .agent_button_at(f.state().pointer_location())
            .unwrap()
            .1,
        Decision::Allow
    );
    pin.set(at_ms(501));
    click_in_place(&mut f);
    assert!(f.state().agent_desktop());
}

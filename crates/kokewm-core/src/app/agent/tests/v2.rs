// SPDX-License-Identifier: GPL-3.0-or-later
//! L2: version 2 of the wire through the State, on a fixture's clients and fake drawers.
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use koke_geom::{Framebuffer, Size};
use koke_render::OffscreenUse;
use serde_json::json;
use smithay::utils::{Physical, Rectangle};

use super::*;
use crate::app::clock::pinned::Pin;
use crate::app::screenshot::{Due, ShotLook};
use crate::app::wake::SuspendWatch;
use crate::elements::layer::layer_geometry;
use crate::output::capture::HostImage;
use crate::testkit::client::{ClientToplevel, SeatEvent, TestClient};
use crate::testkit::fake_capture::FakeCaptureDrawer;
use crate::testkit::fixture::Fixture;
use crate::testkit::input_codes::{BTN_LEFT, KEY_A};

mod image_fd;
mod scroll;
mod seats;
mod shell;

struct Rig {
    f: Fixture,
    frame: u64,
    request: u32,
}

impl Rig {
    fn new() -> Self {
        Self {
            f: Fixture::new().unwrap(),
            frame: 0,
            request: 0,
        }
    }

    fn state(&mut self) -> &mut State {
        self.f.state_mut()
    }

    fn agent(&mut self) -> u64 {
        let peer = self.state().agent_connect(70).unwrap();
        let hello = self.ask(peer, json!({"op":"hello","version":2}));
        assert_eq!(hello["ok"], true, "{hello}");
        peer
    }

    fn send(&mut self, peer: u64, mut command: Value) -> Option<Value> {
        self.request += 1;
        command["id"] = self.request.into();
        let reply = self.state().agent_command(peer, command)?;
        assert!(reply.fd.is_none(), "{reply:?}");
        Some(reply.body)
    }

    fn ask(&mut self, peer: u64, command: Value) -> Value {
        let reply = self.send(peer, command).expect("a reply at once");
        assert_eq!(reply["id"], self.request);
        reply
    }

    fn code(&mut self, peer: u64, command: Value) -> String {
        let reply = self.ask(peer, command);
        assert_eq!(reply["ok"], false, "{reply}");
        assert!(reply["error"].is_string());
        reply["code"].as_str().unwrap().to_owned()
    }

    fn done(&mut self, peer: u64, command: Value) {
        let reply = self.ask(peer, command);
        assert_eq!(reply["ok"], true, "{reply}");
    }

    fn show(&mut self) {
        self.frame += 1;
        let frame = FrameId(self.frame);
        for id in self.f.output_ids() {
            let s = self.state();
            assert!(!s.agent_panels(id).is_empty());
            s.agent_submitted(id, frame);
            s.agent_shown(id, frame);
        }
    }

    /// The user's click once it is armed; what it brings is not on screen yet.
    fn allow_only(&mut self) {
        self.show();
        let s = self.state();
        s.agent_decide(s.agent_revision(), Decision::Allow);
    }

    fn allow(&mut self) {
        self.allow_only();
        self.show();
    }

    /// The epoch of a new grant the user allowed.
    fn granted(&mut self, peer: u64, request: Value) -> u64 {
        let reply = self.ask(peer, request);
        let grant = reply["grant"].as_u64().unwrap_or_else(|| panic!("{reply}"));
        self.allow();
        self.epoch(peer, grant).expect("an active grant")
    }

    fn epoch(&mut self, peer: u64, grant: u64) -> Option<u64> {
        let status = self.ask(peer, json!({"op":"status"}));
        let grants = status["grants"].as_array().unwrap();
        grants.iter().find(|g| g["grant"] == grant)?["epoch"].as_u64()
    }

    fn window(&mut self) -> (TestClient, ClientToplevel, WindowId, String) {
        let mut client = self.f.connect().unwrap();
        let toplevel = self.f.map_toplevel(&mut client).unwrap();
        let s = self.state();
        s.publish_toplevels();
        let id = s.windows.world().stack[0];
        let list = s.toplevel_list();
        let name = list.identifier(list.id_of(id).unwrap());
        (client, toplevel, id, name)
    }

    /// The app calls itself something else, as the runtime learns of it between frames.
    fn rename(&mut self, client: &mut TestClient, toplevel: ClientToplevel, app_id: &str) {
        client.set_app_id(toplevel, app_id).unwrap();
        client.commit(toplevel).unwrap();
        self.f.roundtrip(client).unwrap();
        self.state().publish_toplevels();
    }

    fn draw_window(&mut self) {
        draw_windows(&mut self.f);
    }

    /// The reply that came after its command.
    fn later(&mut self) -> Value {
        for _ in 0..10_000 {
            self.state().refresh_published();
            if let Some((_, reply)) = self.state().agent_replies().pop() {
                return reply;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("no later reply");
    }

    fn observe(&mut self, peer: u64, epoch: u64) -> Value {
        assert_eq!(self.send(peer, json!({"op":"observe","epoch":epoch})), None);
        let request = self.request;
        self.draw_window();
        let reply = self.later();
        assert_eq!(reply["id"], request);
        assert_eq!(reply["ok"], true, "{reply}");
        reply
    }

    fn events(&mut self, client: &mut TestClient) -> Vec<SeatEvent> {
        self.f.roundtrip(client).unwrap();
        client.take_seat_events()
    }
}

/// Draws the window images asked for, as the runtime does, and lets them settle.
pub(super) fn draw_windows(f: &mut Fixture) {
    let mut drawer = FakeCaptureDrawer::new();
    let now = f.state_mut().clock.now();
    f.state_mut().window_shots_step_begins();
    for job in f.state_mut().window_shot_jobs() {
        let s = f.state_mut();
        if s.window_shot_due(&job, ShotLook::Raw, now) != Due::Draw {
            continue;
        }
        let geometry = layer_geometry(job.window.geometry(), job.scale);
        let bbox = job.window.bbox_with_popups();
        let edge = |v: i32| (f64::from(v) * job.scale.as_f64()).round() as i32;
        let rect = Rectangle::<i32, Physical>::new(
            (edge(bbox.loc.x), edge(bbox.loc.y)).into(),
            (edge(bbox.size.w), edge(bbox.size.h)).into(),
        )
        .merge(geometry);
        let roomy = OffscreenUse {
            in_use: 0,
            budget: 1 << 30,
        };
        let admitted = s
            .window_shot_admit(&job, rect.size, roomy, 0, None)
            .unwrap();
        s.window_shot_drawn(job.n, rect, geometry);
        let encode = s.window_shot_encode(admitted).unwrap();
        let (w, h) = (rect.size.w, rect.size.h);
        drawer.paint(HostImage {
            size: Size::<i32, Framebuffer>::new(w, h).unwrap(),
            stride: w as usize * 4,
            bytes: vec![255; (w * h * 4) as usize],
        });
        drawer.draw(vec![encode]);
        drawer.complete();
    }
}

fn presses(events: &[SeatEvent]) -> Vec<(u32, bool)> {
    events
        .iter()
        .filter_map(|e| match *e {
            SeatEvent::Button { button, pressed } => Some((button, pressed)),
            SeatEvent::Key { key, pressed } => Some((key, pressed)),
            _ => None,
        })
        .collect()
}

#[test]
fn version_2_starts_with_hello_and_numbers_every_reply() {
    let mut rig = Rig::new();
    let peer = rig.state().agent_connect(1).unwrap();
    let v1 = rig.state().agent_answer(peer, json!({"op":"status"}));
    assert_eq!(v1["state"], "idle");
    let screen = json!({"op":"request","desktop":true,"access":"screen"});
    let v1 = rig.state().agent_answer(peer, screen);
    assert_eq!(v1, json!({"ok":false,"error":"invalid command"}));
    assert_eq!(
        rig.code(peer, json!({"op":"hello","version":3})),
        "unsupported"
    );
    let hello = rig.ask(peer, json!({"op":"hello","version":2}));
    assert_eq!(hello["environment"], "host");
    assert_eq!(
        (&hello["peer"], &hello["version"]),
        (&json!(peer), &json!(2))
    );
    assert_eq!(hello["max_request"], 16384);
    assert_eq!(hello["max_reply"], 65536);
    let unnumbered = rig.state().agent_answer(peer, json!({"op":"status"}));
    assert_eq!(unnumbered["code"], "invalid_request");
    assert!(unnumbered["id"].is_null());
    for wrong in [
        json!({"op":"hello","version":2}),
        json!({"op":"allow"}),
        json!({"op":"status","extra":1}),
        json!({"op":"request","desktop":true,"access":"screen","seat":"existing"}),
        json!({"op":"release"}),
        json!({"op":"wait","for":"change"}),
        json!({"op":"wait","for":"grant","quiet_ms":300}),
        json!({"op":"wait","for":"grant","timeout_ms":30_001}),
    ] {
        assert_eq!(rig.code(peer, wrong.clone()), "invalid_request", "{wrong}");
    }
    assert_eq!(
        rig.code(peer, json!({"op":"request","window":"nothing"})),
        "target_unavailable"
    );
}

#[test]
fn hello_names_the_agent_for_the_list_and_the_panel_alone() {
    let mut rig = Rig::new();
    let peer = rig.state().agent_connect(41).unwrap();
    // A refused name leaves the connection as it was: it can say hello without one.
    for name in [
        "",
        " ",
        "#",
        "a\nb",
        "\u{202E}a",
        "abcdefghijklmnopqrstuvwxy",
    ] {
        let hello = json!({"op":"hello","version":2,"name":name});
        assert_eq!(rig.code(peer, hello), "invalid_request", "{name:?}");
    }
    let hello = json!({"op":"hello","version":2,"name":"  調査   担当 "});
    let reply = rig.ask(peer, hello);
    assert_eq!(reply["ok"], true, "{reply}");
    let unnamed = rig.agent();
    let silent = rig.state().agent_connect(43).unwrap();
    rig.done(silent, json!({"op":"hello","version":2,"name":null}));

    let cli = rig.state().agent_connect(44).unwrap();
    let listed = rig.state().agent_answer(cli, json!({"op":"list"}));
    assert_eq!(
        listed["peers"],
        json!([{"peer":peer, "pid":41, "name":"調査 担当", "state":"idle"},
               {"peer":unnamed, "pid":70, "name":null, "state":"idle"},
               {"peer":silent, "pid":43, "name":null, "state":"idle"}])
    );
    let listed = rig.ask(unnamed, json!({"op":"list"}));
    assert_eq!(listed["peers"][0]["name"], "調査 担当");

    assert!(
        rig.state().agent_panel().agents.is_empty(),
        "nothing to show"
    );
    rig.done(peer, json!({"op":"request","desktop":true}));
    let panel = rig.state().agent_panel();
    let agent = &panel.agents[&peer];
    assert_eq!(
        (agent.pid, agent.name.as_ref().unwrap().as_str()),
        (41, "調査 担当")
    );
    assert_eq!(panel.agents.len(), 1);
    // Of the simple display, which shows the number alone.
    let label = panel.pending.unwrap().label;
    assert_eq!(label, format!("Agent #{peer} · PID 41 · existing seat"));
    // A name on the panel stays: it is said once, before any request.
    let again = json!({"op":"hello","version":2,"name":"Other"});
    assert_eq!(rig.code(peer, again), "invalid_request");
    assert_eq!(rig.state().agent_panel().agents, panel.agents);
}

#[test]
fn a_name_once_a_request_was_made_is_refused() {
    let mut rig = Rig::new();
    let peer = rig.state().agent_connect(1).unwrap();
    let request = json!({"op":"request","desktop":true});
    rig.state().agent_answer(peer, request);
    let hello = json!({"op":"hello","version":2,"name":"Claude"});
    assert_eq!(rig.code(peer, hello), "invalid_request");
    assert_eq!(rig.state().agent_panel().agents[&peer].name, None);
}

#[test]
fn a_connection_that_asked_in_version_1_stays_in_it() {
    let mut rig = Rig::new();
    let peer = rig.state().agent_connect(1).unwrap();
    let request = json!({"op":"request","desktop":true});
    assert_eq!(rig.state().agent_answer(peer, request)["state"], "pending");
    assert_eq!(
        rig.code(peer, json!({"op":"hello","version":2})),
        "invalid_request"
    );
    let offerer = rig.agent();
    let offer = json!({"op":"offer","peer":peer,"desktop":true,"access":"screen"});
    assert_eq!(rig.code(offerer, offer), "unsupported");
}

#[test]
fn seeing_and_controlling_take_a_click_each() {
    let mut rig = Rig::new();
    let (_client, _, _, name) = rig.window();
    let peer = rig.agent();
    let screen = rig.granted(
        peer,
        json!({"op":"request","window":name,"access":"screen"}),
    );
    assert!(!rig.state().agent_desktop());
    let window = rig.state().windows.world().stack[0];
    assert!(
        !rig.state().agent_blocked(window),
        "the user keeps the input"
    );
    for op in [
        json!({"op":"move","epoch":screen,"x":5,"y":5}),
        json!({"op":"click","epoch":screen,"x":5,"y":5,"button":BTN_LEFT,"count":1}),
    ] {
        assert_eq!(rig.code(peer, op), "access_not_granted");
    }
    let request = json!({"op":"request","window":name,"seat":"existing"});
    let reply = rig.ask(peer, request);
    let states: Vec<_> = reply["grants"].as_array().unwrap().iter().collect();
    assert_eq!(states.len(), 2);
    assert_eq!(states[0]["state"], "active");
    assert_eq!(states[1]["state"], "pending");
    assert_eq!(states[1]["seat"], "existing");
    assert_eq!(states[1]["target"], json!({"window":name}));
    assert!(states[1]["epoch"].is_null());
    rig.allow();
    let input = rig.epoch(peer, reply["grant"].as_u64().unwrap()).unwrap();
    assert!(rig.state().agent_blocked(window));
    assert_eq!(
        rig.code(peer, json!({"op":"observe","epoch":input})),
        "access_not_granted"
    );
    // Each ends alone.
    rig.done(peer, json!({"op":"release","epoch":screen}));
    assert_eq!(
        rig.code(peer, json!({"op":"observe","epoch":screen})),
        "inactive_grant"
    );
    assert!(rig.state().agent_blocked(window));
}

#[test]
fn a_connection_withdraws_its_own_request_only() {
    let mut rig = Rig::new();
    let (first, second) = (rig.agent(), rig.agent());
    let desktop = json!({"op":"request","desktop":true});
    let shown = rig.ask(first, desktop.clone())["grant"].clone();
    let queued = rig.ask(second, desktop.clone());
    assert_eq!(queued["grants"][0]["state"], "queued");
    assert_eq!(rig.code(second, desktop), "busy");
    assert_eq!(
        rig.code(second, json!({"op":"release","grant":shown})),
        "inactive_grant"
    );
    rig.done(first, json!({"op":"release","grant":shown}));
    let status = rig.ask(second, json!({"op":"status"}));
    assert_eq!(status["grants"][0]["state"], "pending");
}

#[test]
fn agent_cursor_is_an_independent_scanout_element_on_either_seat() {
    use crate::app::policy::bridge::Effect;
    use crate::app::redraw::{DamageCause, DamageCauses};
    use crate::wm::ops::WmOp;
    use koke_geom::{Point, Rect};
    use smithay::backend::renderer::element::Element;

    for seat in ["existing", "separate"] {
        let mut rig = Rig::new();
        if seat == "separate" {
            let s = rig.state();
            s.display
                .disable_global::<State>(s.seat.seat.global().unwrap());
        }
        let (mut client, _, window, name) = rig.window();
        let size = rig.state().windows.rect(window).unwrap().size();
        let place = Rect::new(Point::new(480., 410.), size).unwrap();
        rig.state()
            .apply_effect(Effect::Wm(WmOp::Place(window, place)));
        let peer = rig.agent();
        let request = json!({"op":"request","window":name,"seat":seat});
        let grant = rig.ask(peer, request)["grant"].as_u64().unwrap();
        rig.allow();
        for _ in 0..3 {
            rig.events(&mut client);
        }
        let epoch = rig.epoch(peer, grant).expect(seat);
        let output = rig.f.output_id();
        let s = rig.state();
        let revision = s.agent_revision();
        let user = s.pointer_location();
        let controls = s.scene_for(output).scanout_panels;
        s.take_redraw();
        let point = |x| json!({"op":"move","epoch":epoch,"x":x,"y":25});
        rig.done(peer, point(18));
        let s = rig.state();
        assert_eq!(
            s.take_redraw().causes(),
            DamageCauses::from([DamageCause::Scanout])
        );
        assert_eq!(s.pointer_location(), user);
        let drawn = s.scene_for(output).scanout_panels;
        assert_eq!(drawn.len(), controls.len() + 1, "{seat}");
        let marker = drawn.last().unwrap();
        let same = s.scene_for(output).scanout_panels;
        assert_eq!(same.last().unwrap().id(), marker.id());
        assert!(s.agent_ui_ready(output));
        assert_eq!(s.agent_revision(), revision);

        rig.done(peer, point(36));
        let moved = rig.state().scene_for(output).scanout_panels;
        let next = moved.last().unwrap();
        assert_ne!(marker.id(), next.id());
        assert_eq!(
            next.geometry(1.0.into()).loc.x - marker.geometry(1.0.into()).loc.x,
            18
        );
        assert_eq!(rig.state().agent_revision(), revision);
        assert!(rig.state().agent_visible(output));
        if seat == "separate" {
            rig.f.pointer_at(place.left() + 40., place.top() + 29.);
            let scene = rig.state().scene_for(output);
            assert_eq!(scene.scanout_panels.len(), moved.len() + 1);
            assert_eq!(scene.scanout_panels.last().unwrap().id(), next.id());
            assert!(
                scene.scanout_panels[0]
                    .geometry(1.0.into())
                    .contains((520, 439))
            );
        }
        rig.done(peer, json!({"op":"release","epoch":epoch}));
        assert!(
            rig.state()
                .scene_for(output)
                .scanout_panels
                .iter()
                .all(|e| e.id() != next.id())
        );
    }
}

#[test]
fn an_accepted_click_fades_out_even_where_the_last_one_was() {
    use crate::app::policy::bridge::Effect;
    use crate::app::redraw::DamageCause;
    use crate::wm::ops::WmOp;
    use koke_geom::{Point, Rect};
    use smithay::backend::renderer::element::Element;

    let mut rig = Rig::new();
    let start = rig.state().clock.now();
    let pin = Pin::at(start);
    let at = |ms: u64| start.checked_add(Duration::from_millis(ms)).unwrap();
    let (mut client, _, window, name) = rig.window();
    let size = rig.state().windows.rect(window).unwrap().size();
    let place = Rect::new(Point::new(480., 410.), size).unwrap();
    rig.state()
        .apply_effect(Effect::Wm(WmOp::Place(window, place)));
    let peer = rig.agent();
    let epoch = rig.granted(
        peer,
        json!({"op":"request","window":name,"seat":"existing"}),
    );
    for _ in 0..3 {
        rig.events(&mut client);
    }
    let output = rig.f.output_id();
    let click = |x: i32| {
        json!({"op":"click","epoch":epoch,"x":x,"y":25,
            "button":BTN_LEFT,"count":1})
    };
    // Draws the frame of `ms` and tells whether it asks for another.
    let moves = |rig: &mut Rig, ms: u64| {
        pin.set(at(ms));
        let s = rig.state();
        s.scene_at(output, at(ms));
        s.agent_ui_moves(output, at(ms))
    };

    rig.state().agent_ui.set_animated(true);
    let revision = rig.state().agent_revision();
    let user = rig.state().pointer_location();
    assert!(!moves(&mut rig, 0), "nothing else moves");

    // Press and release come in one command: no frame ever shows the button down.
    for clicked in [1000, 2000] {
        assert!(!moves(&mut rig, clicked), "at rest before {clicked}");
        rig.state().take_redraw();
        rig.done(peer, click(18));
        let asked = rig.state().take_redraw().causes();
        assert!(asked.contains(DamageCause::Scanout), "{clicked}");
        assert!(moves(&mut rig, clicked), "{clicked}");
        assert!(moves(&mut rig, clicked + 60), "{clicked}");
        assert!(!moves(&mut rig, clicked + 300), "{clicked}");
        assert_eq!(rig.state().pointer_location(), user);
        assert_eq!(rig.state().agent_revision(), revision);
    }

    assert_eq!(rig.code(peer, click(5000)), "outside_target");
    assert!(!moves(&mut rig, 2400), "a refused click shows nothing");

    rig.state().agent_ui.set_animated(false);
    assert!(!moves(&mut rig, 3000));
    rig.done(peer, click(18));
    let [first, later] = [3000, 3060].map(|ms| {
        assert!(!moves(&mut rig, ms), "without motion");
        let drawn = rig.state().scene_at(output, at(ms)).scanout_panels;
        drawn.last().unwrap().id().clone()
    });
    assert_eq!(first, later);
}

#[test]
fn a_click_or_a_chord_arrives_whole_or_not_at_all_on_either_seat() {
    for seat in ["existing", "separate"] {
        let mut rig = Rig::new();
        if seat == "separate" {
            // The fixture client binds the first advertised seat.
            let s = rig.state();
            s.display
                .disable_global::<State>(s.seat.seat.global().unwrap());
        }
        let (mut client, _, _, name) = rig.window();
        let mut other = rig.f.connect().unwrap();
        rig.f.map_toplevel(&mut other).unwrap();
        let peer = rig.agent();
        let request = json!({"op":"request","window":name,"seat":seat});
        let grant = rig.ask(peer, request)["grant"].as_u64().unwrap();
        rig.allow();
        for _ in 0..3 {
            rig.events(&mut client);
        }
        let epoch = rig.epoch(peer, grant).expect(seat);
        let click = |x: i32, count: u32| {
            json!({"op":"click","epoch":epoch,"x":x,"y":5,
            "button":BTN_LEFT,"count":count})
        };
        assert_eq!(rig.code(peer, click(5000, 1)), "outside_target");
        assert_eq!(rig.code(peer, click(5, 0)), "invalid_request");
        let chord = |codes: &[u32]| json!({"op":"chord","epoch":epoch,"codes":codes});
        for codes in [&[][..], &[KEY_A, KEY_A], &[KEY_A, 0x300]] {
            assert_eq!(rig.code(peer, chord(codes)), "invalid_request");
        }
        let nothing = rig.events(&mut client);
        assert_eq!(nothing, [], "{seat}");

        rig.done(peer, click(5, 2));
        let events = rig.events(&mut client);
        let once = [(BTN_LEFT, true), (BTN_LEFT, false)];
        assert_eq!(presses(&events), [once, once].concat(), "{seat}");
        rig.done(peer, chord(&[KEY_A, KEY_A + 1]));
        let events = rig.events(&mut client);
        assert_eq!(
            presses(&events),
            [
                (KEY_A, true),
                (KEY_A + 1, true),
                (KEY_A + 1, false),
                (KEY_A, false)
            ]
        );
        rig.done(
            peer,
            json!({"op":"scroll_at","epoch":epoch,"x":6,"y":6,"dx":0,"dy":15}),
        );

        rig.done(
            peer,
            json!({"op":"key","epoch":epoch,"code":KEY_A,"pressed":true}),
        );
        rig.events(&mut client);
        assert_eq!(rig.code(peer, click(5, 1)), "input_held");
        assert_eq!(rig.code(peer, chord(&[KEY_A + 1])), "input_held");
        let text = json!({"op":"text","epoch":epoch,"text":"a"});
        assert_eq!(rig.code(peer, text), "input_held");
        assert_eq!(presses(&rig.events(&mut client)), []);
        assert_eq!(presses(&rig.events(&mut other)), []);
    }
}

#[test]
fn a_pixel_of_an_observation_is_clicked_only_while_it_still_holds() {
    let mut rig = Rig::new();
    let (mut client, toplevel, _, name) = rig.window();
    let peer = rig.agent();
    let input = rig.granted(
        peer,
        json!({"op":"request","window":name,"seat":"existing"}),
    );
    let click = |observation: &Value, strict: bool| {
        json!({"op":"click","epoch":input,"x":10,"y":12,"button":BTN_LEFT,"count":1,
               "observation":observation,"require_revision":strict})
    };
    assert_eq!(
        rig.code(peer, click(&json!("o-0"), false)),
        "access_not_granted"
    );
    let screen = rig.granted(
        peer,
        json!({"op":"request","window":name,"access":"screen"}),
    );
    let seen = rig.observe(peer, screen);
    assert_eq!(seen["target"], json!({"window":name}));
    assert_eq!(seen["windows"][0]["window"], name);
    assert_eq!(seen["mapping"]["scale_120"], 120);

    let mut png = Vec::new();
    let mut offset = json!(0);
    while !offset.is_null() {
        let piece = rig.ask(
            peer,
            json!({"op":"image_read","observation":seen["observation"],"offset":offset}),
        );
        png.extend(
            BASE64_STANDARD
                .decode(piece["data"].as_str().unwrap())
                .unwrap(),
        );
        offset = piece["next"].clone();
    }
    assert_eq!(png.len() as u64, seen["image"]["bytes"].as_u64().unwrap());
    assert!(png.starts_with(b"\x89PNG"));
    let other = rig.agent();
    let foreign = json!({"op":"image_read","observation":seen["observation"],"offset":0});
    assert_eq!(rig.code(other, foreign), "inactive_grant");

    rig.events(&mut client);
    rig.done(peer, click(&seen["observation"], true));
    let events = rig.events(&mut client);
    assert_eq!(presses(&events), [(BTN_LEFT, true), (BTN_LEFT, false)]);
    assert!(events.iter().any(
        |e| matches!(e, SeatEvent::PointerEnter { x, y, .. } if (*x, *y) == (10.0, 12.0))
            || matches!(e, SeatEvent::Motion { x, y } if (*x, *y) == (10.0, 12.0))
    ));
    assert_eq!(
        rig.code(peer, click(&json!("o-0"), false)),
        "stale_observation"
    );
    let bare = json!({"op":"move","epoch":input,"x":1,"y":1,"require_revision":true});
    assert_eq!(rig.code(peer, bare), "invalid_request");

    client
        .attach_shm(toplevel, crate::testkit::client::ShmContents::Pattern)
        .unwrap();
    rig.events(&mut client);
    assert_eq!(
        rig.code(peer, click(&seen["observation"], true)),
        "stale_observation"
    );
    assert_eq!(presses(&rig.events(&mut client)), []);
    rig.done(peer, click(&seen["observation"], false));
}

#[test]
fn an_observation_revoked_while_it_is_taken_shows_nothing() {
    let mut rig = Rig::new();
    let (_client, _, _, name) = rig.window();
    let peer = rig.agent();
    let screen = rig.granted(
        peer,
        json!({"op":"request","window":name,"access":"screen"}),
    );
    let observe = json!({"op":"observe","epoch":screen});
    assert_eq!(rig.send(peer, observe.clone()), None);
    let first = rig.request;
    assert_eq!(rig.code(peer, observe), "busy");
    rig.draw_window();
    let s = rig.state();
    s.agent_decide(s.agent_revision(), Decision::TakeAll);
    s.agent_tick();
    let replies = s.agent_replies();
    let [(owner, reply)] = &replies[..] else {
        panic!("one reply, not {replies:?}");
    };
    assert_eq!(*owner, peer);
    assert_eq!(reply["id"], first);
    assert_eq!(reply["code"], "inactive_grant");
    assert!(reply["observation"].is_null());
}

#[test]
fn waits_end_on_their_own_subject_while_other_commands_go_on() {
    let mut rig = Rig::new();
    let start = rig.state().clock.now();
    let pin = Pin::at(start);
    let at = |ms: u64| start.checked_add(Duration::from_millis(ms)).unwrap();
    let (mut client, toplevel, _, name) = rig.window();
    let (peer, other) = (rig.agent(), rig.agent());

    assert_eq!(
        rig.send(peer, json!({"op":"wait","for":"grant","timeout_ms":100})),
        None
    );
    assert_eq!(rig.code(peer, json!({"op":"wait","for":"grant"})), "busy");
    rig.done(other, json!({"op":"request","desktop":true}));
    rig.state().agent_tick();
    assert!(
        rig.state().agent_replies().is_empty(),
        "nobody else's state"
    );
    pin.set(at(100));
    rig.state().agent_tick();
    assert_eq!(rig.later()["reason"], "timeout");
    rig.state().agent_disconnect(other);

    let screen = rig.granted(
        peer,
        json!({"op":"request","window":name,"access":"screen"}),
    );
    let change = json!({"op":"wait","for":"change","epoch":screen,"timeout_ms":5000});
    assert_eq!(rig.send(peer, change.clone()), None);
    client
        .attach_shm(toplevel, crate::testkit::client::ShmContents::Pattern)
        .unwrap();
    rig.f.roundtrip(&mut client).unwrap();
    let changed = rig.later();
    assert_eq!(changed["reason"], "changed");
    let mut stale = change.clone();
    stale["since"] = (changed["revision"].as_u64().unwrap() - 1).into();
    assert_eq!(rig.ask(peer, stale)["reason"], "changed");

    let quiet = json!({"op":"wait","for":"quiet","epoch":screen,"quiet_ms":300});
    assert_eq!(rig.send(peer, quiet), None);
    pin.set(at(399));
    rig.state().agent_tick();
    assert!(rig.state().agent_replies().is_empty());
    pin.set(at(400));
    rig.state().agent_tick();
    assert_eq!(rig.later()["reason"], "quiet");

    assert_eq!(rig.send(peer, change), None);
    rig.done(peer, json!({"op":"release","epoch":screen}));
    rig.state().agent_tick();
    assert_eq!(rig.later()["reason"], "ended");
}

#[test]
fn an_owned_session_needs_no_click_but_everything_else() {
    let mut rig = Rig::new();
    rig.state().agent_dedicate(Authority::Owner);
    let (mut client, _, _, name) = rig.window();
    let peer = rig.agent();
    let hello = rig.state().agent_connect(3).unwrap();
    let hello = rig.ask(hello, json!({"op":"hello","version":2}));
    assert_eq!(hello["environment"], "dedicated");

    let request = json!({"op":"request","window":name,"seat":"existing"});
    let reply = rig.ask(peer, request);
    assert_eq!(reply["grants"][0]["state"], "presenting", "{reply}");
    assert!(reply["grants"][0]["epoch"].is_null());
    let grant = reply["grant"].as_u64().unwrap();
    // Waits for the first to be shown, then follows without a click.
    let other = rig.agent();
    let view = rig.ask(
        other,
        json!({"op":"request","desktop":true,"access":"screen"}),
    );
    assert_eq!(view["grants"][0]["state"], "queued");
    for overlapping in [
        json!({"op":"request","desktop":true}),
        json!({"op":"request","window":name}),
    ] {
        assert_eq!(rig.code(peer, overlapping), "busy");
    }
    rig.show();
    let epoch = rig.epoch(peer, grant).expect("shown");
    rig.show();
    assert!(rig.epoch(other, view["grant"].as_u64().unwrap()).is_some());
    let third = rig.agent();
    assert_eq!(
        rig.code(third, json!({"op":"request","desktop":true})),
        "busy"
    );
    rig.done(
        peer,
        json!({"op":"click","epoch":epoch,"x":5,"y":5,"button":BTN_LEFT,"count":1}),
    );
    assert_eq!(presses(&rig.events(&mut client)).len(), 2);
}

#[test]
fn a_dedicated_session_for_a_person_still_asks() {
    let mut rig = Rig::new();
    rig.state().agent_dedicate(Authority::Physical);
    let peer = rig.agent();
    let reply = rig.ask(peer, json!({"op":"request","desktop":true}));
    assert_eq!(reply["grants"][0]["state"], "pending");
    rig.show();
    rig.state().agent_tick();
    assert!(!rig.state().agent_desktop());
    rig.allow();
    assert!(rig.state().agent_desktop());
}

/// Two more windows of one client, by name.
fn siblings(rig: &mut Rig) -> (TestClient, [String; 2]) {
    let (mut client, _, _, first) = rig.window();
    rig.f.map_toplevel(&mut client).unwrap();
    let s = rig.state();
    s.publish_toplevels();
    let id = s.windows.world().stack[0];
    let list = s.toplevel_list();
    let second = list.identifier(list.id_of(id).unwrap());
    (client, [first, second])
}

fn existing(window: &str) -> Value {
    json!({"op":"request","window":window,"seat":"existing"})
}

#[test]
fn a_version_1_agent_moves_to_a_sibling_window_of_its_own_client() {
    let mut rig = Rig::new();
    let (_client, [first, second]) = siblings(&mut rig);
    rig.state().agent_connect(1).unwrap();
    let peer = rig.state().agent_connect(2).unwrap();
    rig.state().agent_answer(peer, existing(&first));
    rig.allow();
    let held = grant_of(&rig.state().agent, peer).id;
    assert_ne!(held, peer);
    let moved = rig.state().agent_answer(peer, existing(&second));
    assert_eq!(moved["ok"], true, "{moved}");
    rig.allow();
    let status = rig.state().agent_answer(peer, json!({"op":"status"}));
    assert_eq!(status["state"], "active");
    assert_eq!(status["target"]["window"], second);
}

#[test]
fn a_sibling_of_a_delegated_window_is_refused_before_anyone_is_asked() {
    let mut rig = Rig::new();
    let (_client, [first, second]) = siblings(&mut rig);
    let (holder, other) = (rig.agent(), rig.agent());
    let withdrawn = rig.ask(holder, existing(&first))["grant"].clone();
    rig.done(holder, json!({"op":"release","grant":withdrawn}));
    let epoch = rig.granted(holder, existing(&first));
    // The holder's grant has the other's peer number.
    assert_eq!(grant_of(&rig.state().agent, holder).id, other);
    assert_eq!(rig.code(other, existing(&second)), "busy");
    assert_eq!(rig.code(holder, existing(&second)), "busy", "two windows");
    assert!(rig.state().agent_panel().pending.is_none());
    let held = grant_of(&rig.state().agent, holder).id;
    assert_eq!(rig.epoch(holder, held), Some(epoch), "undisturbed");
}

#[test]
fn a_seat_taken_while_a_request_waited_costs_only_that_request() {
    let mut rig = Rig::new();
    let (_client, [first, second]) = siblings(&mut rig);
    let (_other, _, _, elsewhere) = rig.window();
    let old = rig.state().agent_connect(1).unwrap();
    rig.state().agent_answer(old, existing(&elsewhere));
    rig.allow();
    let holder = rig.agent();
    let grant = rig.ask(holder, existing(&first))["grant"].as_u64().unwrap();
    let queued = rig.state().agent_answer(old, existing(&second));
    assert_eq!(queued["ok"], true, "{queued}");
    rig.allow();
    let epoch = rig.epoch(holder, grant).unwrap();
    rig.state().agent_tick();
    rig.allow();
    let status = rig.state().agent_answer(old, json!({"op":"status"}));
    assert_eq!(status["target"]["window"], elsewhere, "{status}");
    rig.done(holder, json!({"op":"move","epoch":epoch,"x":5,"y":5}));
}

#[test]
fn a_target_that_became_ineligible_ends_its_own_request_alone() {
    for authority in [Authority::Physical, Authority::Owner] {
        let mut rig = Rig::new();
        rig.state().agent_dedicate(authority);
        let (_first, _, _, held) = rig.window();
        let (mut client, toplevel, _, asked) = rig.window();
        let screen = |window: &str| json!({"op":"request","window":window,"access":"screen"});
        let (a, b, c) = (rig.agent(), rig.agent(), rig.agent());
        let grant = rig.ask(a, existing(&held))["grant"].as_u64().unwrap();
        if authority == Authority::Physical {
            rig.allow();
        } else {
            rig.show();
            // Its panel is awaited, so the next request has to queue.
            let presenting = rig.agent();
            rig.ask(presenting, screen(&held));
        }
        let epoch = rig.epoch(a, grant).unwrap();
        rig.ask(b, existing(&asked));
        let next = rig.ask(c, screen(&held));
        assert_eq!(next["grants"][0]["state"], "queued");
        client.set_title(toplevel, "Customer portal").unwrap();
        rig.f.roundtrip(&mut client).unwrap();
        if authority == Authority::Physical {
            rig.allow_only();
        } else {
            rig.show();
        }
        rig.state().agent_tick();
        let refused = rig.ask(b, json!({"op":"status"}));
        assert_eq!(refused["grants"], json!([]), "{authority:?}");
        rig.done(a, json!({"op":"move","epoch":epoch,"x":5,"y":5}));
        let next = rig.ask(c, json!({"op":"status"}));
        let state = match authority {
            Authority::Physical => "pending",
            Authority::Owner => "presenting",
        };
        assert_eq!(next["grants"][0]["state"], state, "{authority:?}");
    }
}

#[test]
fn an_app_without_privileges_is_a_target_only_in_a_session_made_for_agents() {
    use crate::app::client::ClientCaps;
    let mut rig = Rig::new();
    let (served, stream) = std::os::unix::net::UnixStream::pair().unwrap();
    rig.state()
        .insert_client_with(served, ClientCaps::NONE)
        .unwrap();
    let mut client = TestClient::new(stream).unwrap();
    for _ in 0..2 {
        rig.f.roundtrip(&mut client).unwrap();
    }
    rig.f.map_toplevel(&mut client).unwrap();
    let id = rig.state().windows.world().stack[0];
    assert!(!rig.state().agent_eligible(id));
    rig.state().agent_dedicate(Authority::Owner);
    assert!(rig.state().agent_eligible(id));
}

#[test]
fn a_nested_kokewm_is_neither_seen_nor_operated_through_its_window() {
    use crate::app::agent_delivery::protected;
    for name in ["kokewm", "kokewm (deleted)", "kokewm-nested"] {
        assert!(protected(name), "{name}");
    }
    for name in ["kokeWM", "kokewm - Editor", "kokewm-nested.md"] {
        assert!(!protected(name), "{name}");
    }

    let mut rig = Rig::new();
    let (mut client, toplevel, id, name) = rig.window();
    let peer = rig.agent();
    let input = rig.granted(peer, json!({"op":"request","desktop":true}));
    let screen = rig.granted(
        peer,
        json!({"op":"request","desktop":true,"access":"screen"}),
    );
    let rect = rig.state().windows.rect(id).unwrap();
    let at = (rect.left() + 10., rect.top() + 10.);
    let click = json!({"op":"click","epoch":input,"x":at.0,"y":at.1,"button":BTN_LEFT,"count":1});
    rig.done(peer, click.clone());
    assert_eq!(presses(&rig.events(&mut client)).len(), 2);

    client.set_app_id(toplevel, "kokewm-nested").unwrap();
    rig.f.roundtrip(&mut client).unwrap();
    client.take_seat_events();
    assert_eq!(rig.code(peer, click), "target_unavailable");
    assert_eq!(presses(&rig.events(&mut client)), []);
    assert_eq!(
        rig.code(peer, json!({"op":"observe","epoch":screen})),
        "protected_content"
    );
    for access in ["input", "screen"] {
        let request = json!({"op":"request","window":name,"access":access});
        assert_eq!(rig.code(peer, request), "target_unavailable", "{access}");
    }
}

#[test]
fn an_app_that_changes_its_name_costs_nobody_else_a_grant() {
    let mut rig = Rig::new();
    let (mut held, held_top, _, first) = rig.window();
    let (mut asked, asked_top, _, second) = rig.window();
    let (a, b) = (rig.agent(), rig.agent());
    let grant = rig.ask(a, existing(&first))["grant"].as_u64().unwrap();
    rig.allow();
    let epoch = rig.epoch(a, grant).unwrap();
    let state = |rig: &mut Rig| rig.ask(b, json!({"op":"status"}))["grants"][0]["state"].clone();

    // The prompt names the holder too, so it is confirmed anew.
    rig.ask(b, existing(&second));
    rig.show();
    let before = rig.state().agent_revision();
    rig.rename(&mut held, held_top, "Renamed");
    rig.show();
    assert_ne!(rig.state().agent_revision(), before);
    rig.done(a, json!({"op":"move","epoch":epoch,"x":5,"y":5}));
    assert_eq!(state(&mut rig), "pending");
    assert_eq!(rig.epoch(a, grant), Some(epoch));

    // A request never passes to what its target calls itself now.
    rig.rename(&mut asked, asked_top, "Impostor");
    rig.show();
    assert_eq!(state(&mut rig), Value::Null);
    assert_eq!(rig.epoch(a, grant), Some(epoch));

    // Renamed after the frame was assembled: that frame confirms nothing.
    rig.ask(b, existing(&second));
    let output = rig.f.output_id();
    assert!(!rig.state().agent_panels(output).is_empty());
    rig.rename(&mut asked, asked_top, "Late");
    rig.state().agent_submitted(output, FrameId(100));
    rig.state().agent_shown(output, FrameId(100));
    assert_eq!(state(&mut rig), Value::Null);
    assert_eq!(rig.epoch(a, grant), Some(epoch));
}

#[test]
fn a_renamed_app_is_followed_without_another_frame_and_keeps_its_take_back() {
    let mut rig = Rig::new();
    let (mut client, toplevel, _, name) = rig.window();
    let (a, b) = (rig.agent(), rig.agent());
    let epoch = rig.granted(a, existing(&name));
    let output = rig.f.output_id();
    rig.rename(&mut client, toplevel, "Renamed");
    // The frame on its way names the app as it was: it stays, and one that names it follows.
    rig.state().agent_submitted(output, FrameId(100));
    assert!(!rig.state().agent_ui_ready(output));
    rig.done(a, json!({"op":"move","epoch":epoch,"x":5,"y":5}));
    rig.frame = 100;
    rig.show();
    assert!(rig.state().agent_ui_ready(output));
    let view = json!({"op":"request","window":name,"access":"screen"});
    rig.ask(b, view);
    rig.show();
    rig.rename(&mut client, toplevel, "Again");
    // No redraw: the clock alone ends what the prompt no longer names.
    let revision = rig.state().agent_revision();
    rig.state().agent_decide(revision, Decision::Allow);
    assert_eq!(rig.ask(b, json!({"op":"status"}))["grants"], json!([]));
    rig.done(a, json!({"op":"move","epoch":epoch,"x":5,"y":5}));
}

#[test]
fn a_frame_without_the_controls_still_ends_every_grant() {
    let mut rig = Rig::new();
    let (_client, _, _, name) = rig.window();
    let output = rig.f.output_id();
    let (a, b) = (rig.agent(), rig.agent());
    rig.ask(a, existing(&name));
    // Assembled before the request: nothing on it can take control back.
    rig.state().agent_submitted(output, FrameId(1));
    assert!(!rig.state().agent_controls());

    let epoch = rig.granted(a, existing(&name));
    rig.ask(b, json!({"op":"request","desktop":true,"access":"screen"}));
    rig.show();
    // Too small for the panel.
    let small = koke_geom::OutputFrame::new(
        koke_geom::Point::new(0, 0),
        Size::new(100, 60).unwrap(),
        koke_geom::Scale120::ONE,
        koke_geom::Transform::Normal,
    )
    .unwrap();
    rig.f.change_output(small);
    rig.state().agent_panels(output);
    rig.state().agent_submitted(output, FrameId(101));
    assert!(!rig.state().agent_controls());
    let held = json!({"op":"key","epoch":epoch,"code":KEY_A,"pressed":true});
    assert_eq!(rig.code(a, held), "inactive_grant");
}

#[test]
fn a_rename_between_frame_and_click_stops_an_approval_but_no_take_back() {
    let mut rig = Rig::new();
    let (mut held, held_top, _, first) = rig.window();
    let (_asked, _, _, second) = rig.window();
    let (a, b) = (rig.agent(), rig.agent());
    let grant = rig.ask(a, existing(&first))["grant"].as_u64().unwrap();
    rig.allow();
    let view = json!({"op":"request","window":second,"access":"screen"});
    rig.ask(b, view);
    rig.show();
    let state = |rig: &mut Rig| rig.ask(b, json!({"op":"status"}))["grants"][0]["state"].clone();

    let revision = rig.state().agent_revision();
    rig.rename(&mut held, held_top, "Renamed");
    rig.state().agent_decide(revision, Decision::Allow);
    assert_ne!(rig.state().agent_revision(), revision);
    assert_eq!(state(&mut rig), "pending");

    rig.show();
    let revision = rig.state().agent_revision();
    rig.rename(&mut held, held_top, "Again");
    rig.state().agent_decide(revision, Decision::Take(grant));
    assert_eq!(rig.epoch(a, grant), None);
    assert_eq!(state(&mut rig), "pending");
}

#[test]
fn a_name_changed_while_queued_is_confirmed_as_the_panel_first_shows_it() {
    let mut rig = Rig::new();
    let (_client, _, _, first) = rig.window();
    let (mut waiting, waiting_top, _, second) = rig.window();
    let (a, b) = (rig.agent(), rig.agent());
    let ahead = rig.ask(a, existing(&first))["grant"].as_u64().unwrap();
    rig.ask(b, existing(&second));
    rig.show();
    let revision = rig.state().agent_revision();
    rig.rename(&mut waiting, waiting_top, "Renamed");
    rig.done(a, json!({"op":"release","grant":ahead}));
    rig.state().agent_decide(revision, Decision::Allow);
    let output = rig.f.output_id();
    assert!(!rig.state().agent_visible(output));
    rig.show();
    assert!(rig.state().agent_ui_ready(output));
    assert!(!rig.state().agent_allow_armed());
    let status = rig.ask(b, json!({"op":"status"}));
    assert_eq!(status["grants"][0]["state"], "pending");
}

#[test]
fn a_rename_that_ends_the_last_request_leaves_no_panel() {
    let mut rig = Rig::new();
    let (mut client, toplevel, _, name) = rig.window();
    let peer = rig.agent();
    rig.ask(peer, existing(&name));
    rig.show();
    rig.rename(&mut client, toplevel, "Renamed");
    let output = rig.f.output_id();
    assert!(rig.state().agent_panels(output).is_empty());
    assert!(!rig.state().agent_controls());
    assert!(!rig.state().agent_ui_present());
}

#[test]
fn lease_terms_are_fixed_at_request_even_across_reload() {
    use crate::config::{CONFIG_FILE, ModContext};
    let dir = tempfile::tempdir().unwrap();
    let write = |text: &str| std::fs::write(dir.path().join(CONFIG_FILE), text).unwrap();
    let mut rig = Rig::new();
    write("[agent.window]\naway_minutes=0\n[agent.desktop]\nunused_minutes=120\n");
    rig.state()
        .start_config(Some(dir.path().to_owned()), ModContext::Tty);
    let (_client, _, _, name) = rig.window();
    let (a, b) = (rig.agent(), rig.agent());
    rig.done(a, json!({"op":"request","window":name,"access":"screen"}));
    rig.done(b, json!({"op":"request","desktop":true,"access":"screen"}));
    let minutes = |n: u64| Duration::from_secs(n * 60);
    let window = Terms {
        unused: minutes(10),
        away: None,
        limit: None,
    };
    let desktop = Terms {
        unused: minutes(120),
        away: Some(minutes(10)),
        limit: Some(minutes(30)),
    };
    assert_eq!(rig.state().agent_panel().pending.unwrap().terms, window);
    write("[agent.desktop]\nlimit_minutes=0\n");
    rig.state().reload_config().unwrap();
    rig.allow();
    rig.state().agent_tick();
    let panel = rig.state().agent_panel();
    assert_eq!(panel.active[0].terms, window);
    assert_eq!(panel.pending.unwrap().terms, desktop);
    rig.allow();
    assert_eq!(rig.state().agent_panel().active[1].terms, desktop);
    rig.done(a, json!({"op":"request","desktop":true,"access":"screen"}));
    let new = rig.state().agent_panel().pending.unwrap().terms;
    assert_eq!(new.limit, None);
    assert_eq!(new.unused, minutes(5));
}

#[test]
fn a_completed_observation_cannot_cross_suspend_in_the_reply_queue() {
    let mut rig = Rig::new();
    let sleep = crate::testkit::fake_sleep::FakeSleep::default();
    rig.state().agent.suspend = SuspendWatch::new(Box::new(sleep.clone()));
    let (_app, _, _, name) = rig.window();
    let peer = rig.agent();
    let epoch = rig.granted(
        peer,
        json!({"op":"request","window":name,"access":"screen"}),
    );
    assert!(
        rig.send(peer, json!({"op":"observe","epoch":epoch}))
            .is_none()
    );
    rig.draw_window();
    for _ in 0..10_000 {
        rig.state().refresh_published();
        if rig.state().agent.waits.is_idle() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(rig.state().agent.waits.is_idle());
    sleep.sleep(Duration::from_secs(60));
    let replies = rig.state().agent_replies();
    assert_eq!(replies.len(), 1);
    let (owner, reply) = &replies[0];
    assert_eq!(*owner, peer);
    assert_eq!(reply["id"], rig.request);
    assert_eq!(reply["code"], "inactive_grant");
    assert!(reply.get("observation").is_none());
}

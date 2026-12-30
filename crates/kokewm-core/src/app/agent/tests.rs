// SPDX-License-Identifier: GPL-3.0-or-later
use super::ledger::SHOW_TTL;
use super::*;

#[cfg(feature = "testkit")]
mod interop;
mod ledger;
#[cfg(feature = "testkit")]
mod v2;

const NOW: MonoTime = MonoTime::ORIGIN;
const A: OutputId = OutputId(1);
const B: OutputId = OutputId(2);

#[test]
fn default_terms_distinguish_desktop_from_window() {
    let settings = Default::default();
    assert_eq!(Terms::for_scope(&settings, window(1), false).limit, None);
    assert_eq!(
        Terms::for_scope(&settings, Scope::Desktop, false).limit,
        Some(Duration::from_secs(1800))
    );
}

fn window(slot: u32) -> Scope {
    Scope::Window(WindowId::from_parts(slot, 1))
}

fn controls() -> Control {
    let mut c = Control::default();
    assert_eq!(c.connect(100), Some(1));
    assert_eq!(c.connect(200), Some(2));
    c
}

fn ask(c: &mut Control, peer: u64, scope: Scope, seat: SeatMode) -> Result<Grant, &'static str> {
    c.request(peer, scope, Access::Input(seat), NOW)
}

fn grant_of(c: &Control, peer: u64) -> &Grant {
    &c.active
        .values()
        .find(|l| l.grant.peer == peer)
        .unwrap()
        .grant
}

fn allow(c: &mut Control, peer: u64, scope: Scope) -> u64 {
    let epoch = ask(c, peer, scope, SeatMode::Existing).unwrap().epoch;
    c.approve(NOW);
    c.visible.insert(A);
    c.activate([A]);
    epoch
}

impl State {
    /// The reply to a command that is answered at once.
    pub(super) fn agent_answer(&mut self, peer: u64, value: Value) -> Value {
        let reply = self.agent_command(peer, value).expect("a reply at once");
        assert!(reply.fd.is_none(), "{reply:?}");
        reply.body
    }
}

#[test]
fn a_new_grant_needs_its_own_frame_on_every_output() {
    let mut c = controls();
    let epoch = ask(&mut c, 1, window(1), SeatMode::Separate).unwrap().epoch;
    assert!(!c.authorized(1, epoch));
    c.visible.insert(A);
    c.approve(NOW);
    assert!(!c.visible(A));
    c.visible.insert(A);
    c.activate([A, B]);
    assert!(!c.authorized(1, epoch));
    c.visible.insert(B);
    c.activate([A, B]);
    assert!(c.authorized(1, epoch));
    assert!(!c.authorized(2, epoch));
    assert!(!c.authorized(1, epoch + 1));
}

#[test]
fn independent_grants_do_not_revive_after_a_desktop_switch() {
    let mut c = controls();
    let first = allow(&mut c, 1, window(1));
    allow(&mut c, 2, window(2));
    assert_eq!(c.active.len(), 2);
    ask(&mut c, 2, Scope::Desktop, SeatMode::Existing).unwrap();
    assert_eq!(c.active.len(), 2);
    c.approve(NOW);
    assert_eq!(c.active.len(), 1);
    assert_eq!(grant_of(&c, 2).scope, Scope::Desktop);
    c.visible.insert(A);
    c.activate([A]);
    let replacement = allow(&mut c, 1, window(1));
    assert_ne!(first, replacement);
    assert_eq!(c.active.len(), 1);
    let id = grant_of(&c, 1).id;
    c.take(Some(id), Ending::Returned, NOW);
    assert!(c.active.is_empty());
    assert!(c.pending.is_none());
}

#[test]
fn a_changed_conflict_invalidates_the_confirmation() {
    let mut c = controls();
    let first = allow(&mut c, 1, window(1));
    ask(&mut c, 2, window(1), SeatMode::Separate).unwrap();
    let revision = c.revision;
    let id = grant_of(&c, 1).id;
    c.take(Some(id), Ending::Disconnected, NOW);
    assert!(c.pending.is_none());
    assert_ne!(c.revision, revision);
    assert!(!c.authorized(1, first));
    assert!(ask(&mut c, 99, Scope::Desktop, SeatMode::Existing).is_err());
}

#[test]
fn approval_and_presentation_have_separate_deadlines() {
    let mut c = controls();
    ask(&mut c, 1, window(1), SeatMode::Separate).unwrap();
    c.expire(NOW.checked_add(REQUEST_TTL).unwrap());
    assert!(c.pending.is_none());
    ask(&mut c, 1, window(1), SeatMode::Separate).unwrap();
    c.approve(NOW);
    let shown = NOW.checked_add(SHOW_TTL).unwrap();
    assert_eq!(c.awaited().unwrap().awaiting, Some(shown));
    c.take(None, Ending::DisplayUnavailable, NOW);
    let epoch = allow(&mut c, 2, Scope::Desktop);
    c.visible.insert(A);
    c.activate([A]);
    assert!(c.authorized(2, epoch));
    c.expire(NOW.checked_add(Duration::from_secs(300)).unwrap());
    assert!(c.active.is_empty());
}

#[cfg(feature = "testkit")]
#[test]
fn json_cannot_self_authorize_or_replay_a_lease() {
    use serde_json::json;
    let mut fixture = crate::testkit::fixture::Fixture::new().unwrap();
    let s = fixture.state_mut();
    let peer = s.agent_connect(52).unwrap();
    let status = s.agent_answer(peer, json!({"op":"request","desktop":true}));
    assert_eq!(status["state"], "pending", "{status}");
    assert_eq!(status["seat"], "existing");
    let rev = s.agent_revision();
    assert_eq!(s.agent_answer(peer, json!({"op":"allow"}))["ok"], false);
    s.agent_decide(rev, Decision::Allow);
    assert!(s.agent.active.is_empty(), "unpresented prompt");
    let outputs: Vec<_> = s.outputs.iter().map(|(id, _)| id).collect();
    for id in &outputs {
        s.agent_panels(*id);
        s.agent_submitted(*id, FrameId(1));
        s.agent_shown(*id, FrameId(1));
    }
    s.agent_decide(rev, Decision::Allow);
    assert!(s.agent_desktop());
    assert_eq!(
        s.agent_answer(peer, json!({"op":"status"}))["state"],
        "presenting"
    );
    for id in &outputs {
        s.agent_panels(*id);
        s.agent_submitted(*id, FrameId(2));
        s.agent_shown(*id, FrameId(2));
    }
    let status = s.agent_answer(peer, json!({"op":"status"}));
    assert_eq!(status["state"], "active");
    let epoch = status["epoch"].as_u64().unwrap();
    assert_eq!(
        s.agent_answer(peer, json!({"op":"release","epoch":epoch+1}))["ok"],
        false
    );
    assert!(s.agent_desktop());
    s.agent_disconnect(peer);
    assert!(!s.agent_desktop());
    assert_eq!(
        s.agent_answer(peer, json!({"op":"move","epoch":epoch,"x":5,"y":6}))["ok"],
        false
    );
}

#[cfg(feature = "testkit")]
#[test]
fn user_offers_are_pending_and_do_not_delegate_to_the_cli() {
    use serde_json::json;
    let mut fixture = crate::testkit::fixture::Fixture::new().unwrap();
    let s = fixture.state_mut();
    let peer = s.agent_connect(81).unwrap();
    let cli = s.agent_connect(82).unwrap();
    let listed = s.agent_answer(cli, json!({"op":"list"}));
    assert_eq!(
        listed["peers"],
        json!([{"peer":peer, "pid":81, "name":null, "state":"idle"}])
    );
    let offer = json!({"op":"offer","peer":peer,"desktop":true});
    s.agent_no_presentation();
    assert_eq!(s.agent_answer(cli, offer.clone())["ok"], false);
    s.agent.no_presentation = false;
    assert_eq!(s.agent_answer(cli, offer.clone()), json!({"ok":true}));
    assert_eq!(s.agent_answer(cli, offer)["ok"], false);
    s.agent_disconnect(cli);
    assert_eq!(s.agent_panel().pending.unwrap().peer, peer);
    assert!(!s.agent_desktop());
    assert!(s.agent_answer(peer, json!({"op":"status"}))["epoch"].is_null());
    s.agent_display_failed();
    assert!(!s.agent_controls());
}

#[cfg(feature = "testkit")]
#[test]
fn a_lock_revokes_live_control_before_the_lock_client_draws() {
    use serde_json::json;
    let mut f = crate::testkit::fixture::Fixture::two_outputs().unwrap();
    let mut locker = f.connect().unwrap();
    let ids = f.output_ids();
    let s = f.state_mut();
    let peer = s.agent_connect(53).unwrap();
    s.agent_propose(peer, Scope::Desktop).unwrap();
    for frame in [FrameId(1), FrameId(2)] {
        for &id in &ids {
            assert!(!s.agent_panels(id).is_empty());
            s.agent_submitted(id, frame);
            s.agent_shown(id, frame);
        }
        if frame == FrameId(1) {
            s.agent_decide(s.agent_revision(), Decision::Allow);
        }
    }
    let status = s.agent_answer(peer, json!({"op":"status"}));
    assert_eq!(status["state"], "active");
    assert_eq!(status["target"], json!({"desktop":true}));
    locker.lock_session().unwrap();
    f.roundtrip(&mut locker).unwrap();
    assert!(f.state().session_locked());
    assert!(!f.state().agent_controls());
    assert!(f.state_mut().agent_connect(54).is_none());
}

#[cfg(feature = "testkit")]
#[test]
fn offered_window_gets_only_post_presentation_input_until_reclaimed() {
    use crate::testkit::{fixture::Fixture, input_codes::KEY_A};
    use serde_json::json;
    let mut f = Fixture::new().unwrap();
    // The fixture client binds the first advertised seat.
    let s = f.state();
    s.display
        .disable_global::<State>(s.seat.seat.global().unwrap());
    let mut client = f.connect().unwrap();
    f.map_toplevel(&mut client).unwrap();
    let id = f.output_id();
    let s = f.state_mut();
    s.publish_toplevels();
    let list = s.toplevel_list();
    let window = list.identifier(list.list()[0].id);
    let peer = s.agent_connect(71).unwrap();
    let cli = s.agent_connect(72).unwrap();
    let offer = json!({"op":"offer","peer":peer,"window":window,"seat":"separate"});
    let offer = s.agent_answer(cli, offer);
    assert_eq!(offer["ok"], true, "{offer}");
    s.agent_disconnect(cli);
    let show = |s: &mut State, n| {
        assert!(!s.agent_panels(id).is_empty());
        s.agent_submitted(id, FrameId(n));
        s.agent_shown(id, FrameId(n));
    };
    show(s, 1);
    s.agent_decide(s.agent_revision(), Decision::Allow);
    let before = s.agent_answer(peer, json!({"op":"status"}));
    assert_eq!(before["state"], "presenting");
    assert_eq!(before["seat"], "separate");
    assert!(before["epoch"].is_null());
    let epoch = grant_of(&s.agent, peer).epoch;
    let down = json!({"op":"key","epoch":epoch,"code":KEY_A,"pressed":true});
    assert_eq!(s.agent_answer(peer, down.clone())["ok"], false);
    show(s, 2);
    assert_eq!(
        s.agent_answer(peer, json!({"op":"status"}))["state"],
        "presenting",
        "presented but devices not yet bound"
    );
    for _ in 0..3 {
        f.roundtrip(&mut client).unwrap();
    }
    let s = f.state_mut();
    let status = s.agent_answer(peer, json!({"op":"status"}));
    assert_eq!(status["target"]["window"], window);
    assert_eq!(status["epoch"], epoch);
    assert_eq!(s.agent_answer(peer, down.clone())["ok"], true);
    let id = grant_of(&s.agent, peer).id;
    s.agent_decide(s.agent_revision(), Decision::Take(id));
    assert_eq!(s.agent_answer(peer, down)["ok"], false);
    f.roundtrip(&mut client).unwrap();
    assert_eq!(client.keys(), [(KEY_A, true)]);
    assert!(client.keyboard_focus().is_none());
}

#[cfg(feature = "testkit")]
mod existing {
    use super::*;
    use crate::testkit::{
        client::SeatEvent,
        fixture::Fixture,
        input_codes::{BTN_LEFT, KEY_A},
    };
    use serde_json::json;

    fn consent(f: &mut Fixture, peer: u64) -> u64 {
        let output = f.output_id();
        let s = f.state_mut();
        for n in 1..=2 {
            assert!(!s.agent_panels(output).is_empty());
            s.agent_submitted(output, FrameId(n));
            s.agent_shown(output, FrameId(n));
            if n == 1 {
                s.agent_decide(s.agent_revision(), Decision::Allow);
                assert!(s.agent_answer(peer, json!({"op":"status"}))["epoch"].is_null());
            }
        }
        let status = s.agent_answer(peer, json!({"op":"status"}));
        assert_eq!(status["seat"], "existing");
        assert_eq!(status["state"], "active", "{status}");
        status["epoch"].as_u64().unwrap()
    }

    #[test]
    fn desktop_lends_bound_devices_without_touching_the_physical_handles() {
        let mut f = Fixture::new().unwrap();
        let mut c = f.connect().unwrap();
        f.map_toplevel(&mut c).unwrap();
        let s = f.state_mut();
        let peer = s.agent_connect(10).unwrap();
        assert_eq!(
            s.agent_answer(peer, json!({"op":"request","desktop":true}))["ok"],
            true
        );
        let epoch = consent(&mut f, peer);
        f.roundtrip(&mut c).unwrap();
        c.take_seat_events();
        let s = f.state_mut();
        let position = s.pointer_location();
        assert!(s.seat.keyboard.current_focus().is_none());
        for message in [
            json!({"op":"move","epoch":epoch,"x":40,"y":40}),
            json!({"op":"button","epoch":epoch,"button":BTN_LEFT,"pressed":true}),
            json!({"op":"key","epoch":epoch,"code":KEY_A,"pressed":true}),
        ] {
            let result = s.agent_answer(peer, message);
            assert_eq!(result["ok"], true, "{result}");
        }
        assert_eq!(position, s.pointer_location());
        assert!(!s.seat.pointer.is_grabbed());
        assert!(s.seat.keyboard.pressed_keys().is_empty());
        assert!(s.seat.keyboard.current_focus().is_none());
        s.agent_decide(s.agent_revision(), Decision::TakeAll);
        assert!(!s.agent_desktop());
        f.roundtrip(&mut c).unwrap();
        assert_eq!(c.keys(), [(KEY_A, true)]);
        let events = c.take_seat_events();
        assert!(events.contains(&SeatEvent::Button {
            button: BTN_LEFT,
            pressed: true
        }));
        assert!(!events.contains(&SeatEvent::Button {
            button: BTN_LEFT,
            pressed: false
        }));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, SeatEvent::KeyboardLeave { .. }))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, SeatEvent::PointerLeave { .. }))
        );
    }

    #[test]
    fn rejected_drag_motion_keeps_release_and_a_click_pins_keyboard_input() {
        let mut f = Fixture::new().unwrap();
        let mut first = f.connect().unwrap();
        f.map_toplevel(&mut first).unwrap();
        let s = f.state_mut();
        let peer = s.agent_connect(10).unwrap();
        s.agent_propose(peer, Scope::Desktop).unwrap();
        let epoch = consent(&mut f, peer);
        let move_to = |x: i32| json!({"op":"move","epoch":epoch,"x":x,"y":40});
        let button =
            |pressed| json!({"op":"button","epoch":epoch,"button":BTN_LEFT,"pressed":pressed});
        let s = f.state_mut();
        assert_eq!(s.agent_answer(peer, move_to(40))["ok"], true);
        assert_eq!(s.agent_answer(peer, button(true))["ok"], true);
        assert_eq!(s.agent_answer(peer, move_to(i32::MAX))["ok"], false);
        assert_eq!(s.agent_answer(peer, button(false))["ok"], true);
        let mut second = f.connect().unwrap();
        f.map_toplevel(&mut second).unwrap();
        let s = f.state_mut();
        assert_eq!(s.agent_answer(peer, move_to(42))["ok"], true);
        let key = |pressed| json!({"op":"key","epoch":epoch,"code":KEY_A,"pressed":pressed});
        assert_eq!(s.agent_answer(peer, key(true))["ok"], true);
        assert_eq!(s.agent_answer(peer, button(true))["ok"], true);
        assert_eq!(
            s.agent_answer(
                peer,
                json!({"op":"key","epoch":epoch,"code":KEY_A+1,"pressed":true})
            )["ok"],
            false
        );
        assert_eq!(s.agent_answer(peer, key(false))["ok"], true);
        assert_eq!(s.agent_answer(peer, key(true))["ok"], true);
        f.roundtrip(&mut first).unwrap();
        f.roundtrip(&mut second).unwrap();
        assert_eq!(first.keys(), [(KEY_A, true), (KEY_A, false)]);
        assert_eq!(second.keys(), [(KEY_A, true)]);
    }

    #[test]
    fn agent_move_keeps_an_existing_seat_drag_over_a_sibling() {
        use crate::testkit::input_codes::KEY_LEFTMETA;
        let mut f = Fixture::new().unwrap();
        let mut c = f.connect().unwrap();
        f.map_toplevel(&mut c).unwrap();
        f.map_toplevel(&mut c).unwrap();
        let s = f.state_mut();
        let id = s.windows.world().stack[0];
        s.publish_toplevels();
        let list = s.toplevel_list();
        let name = list.identifier(list.id_of(id).unwrap());
        let peer = s.agent_connect(20).unwrap();
        let request = json!({"op":"request","window":name,"seat":"existing"});
        assert_eq!(s.agent_answer(peer, request)["ok"], true);
        let epoch = consent(&mut f, peer);
        let motion = |x| json!({"op":"move","epoch":epoch,"x":x,"y":20});
        let button =
            |pressed| json!({"op":"button","epoch":epoch,"button":BTN_LEFT,"pressed":pressed});
        f.roundtrip(&mut c).unwrap();
        c.take_seat_events();
        for msg in [motion(10), button(true)] {
            let reply = f.state_mut().agent_answer(peer, msg);
            assert_eq!(reply["ok"], true, "{reply}");
        }
        f.pointer_at(42., 42.);
        f.key(KEY_LEFTMETA, true);
        f.button(BTN_LEFT, true);
        f.pointer_at(25., 25.);
        assert!(f.state().interactive.is_active());
        for msg in [motion(20), button(false)] {
            let reply = f.state_mut().agent_answer(peer, msg);
            assert_eq!(reply["ok"], true, "{reply}");
        }
        f.button(BTN_LEFT, false);
        f.key(KEY_LEFTMETA, false);
        f.roundtrip(&mut c).unwrap();
        let buttons: Vec<_> = c
            .seat_events()
            .iter()
            .filter_map(|event| match event {
                SeatEvent::Button { pressed, .. } => Some(*pressed),
                _ => None,
            })
            .collect();
        assert_eq!(buttons, [true, false]);
        assert!(c.keys().is_empty());
        assert!(f.state().agent_blocked(id));
    }

    #[test]
    fn window_offer_uses_only_the_existing_devices_of_one_client() {
        let mut f = Fixture::new().unwrap();
        let mut c = f.connect().unwrap();
        f.map_toplevel(&mut c).unwrap();
        let s = f.state_mut();
        s.publish_toplevels();
        let l = s.toplevel_list();
        let name = l.identifier(l.list()[0].id);
        let mut observer = f.connect().unwrap();
        f.map_toplevel(&mut observer).unwrap();
        let s = f.state_mut();
        let cli = s.agent_connect(10).unwrap();
        let peer = s.agent_connect(20).unwrap();
        assert_eq!(
            s.agent_answer(
                cli,
                json!({"op":"offer","peer":peer,"window":name,"seat":"other"})
            )["ok"],
            false
        );
        let offer = s.agent_answer(
            cli,
            json!({"op":"offer","peer":peer,"window":name,"seat":"existing"}),
        );
        assert_eq!(offer["ok"], true, "{offer}");
        let epoch = consent(&mut f, peer);
        let s = f.state_mut();
        let original = s.seat.keyboard.current_focus();
        for message in [
            json!({"op":"move","epoch":epoch,"x":20,"y":20}),
            json!({"op":"text","epoch":epoch,"text":"あ"}),
            json!({"op":"key","epoch":epoch,"code":KEY_A,"pressed":true}),
        ] {
            let result = s.agent_answer(peer, message);
            assert_eq!(result["ok"], true, "{result}");
        }
        assert_eq!(original, s.seat.keyboard.current_focus());
        s.agent_disconnect(peer);
        f.roundtrip(&mut c).unwrap();
        f.roundtrip(&mut observer).unwrap();
        assert_eq!(c.keys().len(), 3);
        assert_eq!(c.keys().last(), Some(&(KEY_A, true)));
        assert!(observer.keys().is_empty());
    }

    #[test]
    fn starting_a_pick_cancels_pressed_input_before_another_agent_command() {
        use koke_dbus::{
            Reply,
            mutter::{PickId, PickKind, PickRequest},
        };
        let mut f = Fixture::new().unwrap();
        let mut c = f.connect().unwrap();
        f.map_toplevel(&mut c).unwrap();
        let s = f.state_mut();
        let peer = s.agent_connect(10).unwrap();
        s.agent_propose(peer, Scope::Desktop).unwrap();
        let epoch = consent(&mut f, peer);
        let s = f.state_mut();
        for cmd in [
            json!({"op":"move","epoch":epoch,"x":40,"y":40}),
            json!({"op":"key","epoch":epoch,"code":KEY_A,"pressed":true}),
            json!({"op":"button","epoch":epoch,"button":BTN_LEFT,"pressed":true}),
        ] {
            assert_eq!(s.agent_answer(peer, cmd)["ok"], true);
        }
        f.roundtrip(&mut c).unwrap();
        c.take_seat_events();
        let (answer, _reply) = Reply::channel();
        f.state_mut().begin_pick(
            PickRequest {
                id: PickId::from_raw(1),
                kind: PickKind::Screenshot,
            },
            answer,
        );
        f.roundtrip(&mut c).unwrap();
        let events = c.take_seat_events();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, SeatEvent::KeyboardLeave { .. }))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, SeatEvent::PointerLeave { .. }))
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, SeatEvent::Key { .. } | SeatEvent::Button { .. }))
        );
    }

    #[test]
    fn a_keymap_reload_immediately_reports_the_agent_modifiers() {
        use crate::testkit::input_codes::KEY_CAPSLOCK;
        let mut f = Fixture::new().unwrap();
        let mut c = f.connect().unwrap();
        f.map_toplevel(&mut c).unwrap();
        let s = f.state_mut();
        let peer = s.agent_connect(10).unwrap();
        s.agent_propose(peer, Scope::Desktop).unwrap();
        let epoch = consent(&mut f, peer);
        let s = f.state_mut();
        assert_eq!(
            s.agent_answer(peer, json!({"op":"move","epoch":epoch,"x":40,"y":40}))["ok"],
            true
        );
        assert_eq!(
            s.agent_answer(
                peer,
                json!({"op":"key","epoch":epoch,"code":KEY_CAPSLOCK,"pressed":true})
            )["ok"],
            true
        );
        f.roundtrip(&mut c).unwrap();
        c.take_seat_events();
        f.state_mut()
            .set_xkb(&crate::config::KeyboardConfig {
                layout: "us".into(),
                options: "ctrl:nocaps".into(),
                ..Default::default()
            })
            .unwrap();
        f.roundtrip(&mut c).unwrap();
        assert!(
            c.seat_events()
                .contains(&SeatEvent::Modifiers { depressed: 4 })
        );
    }

    #[test]
    fn a_temporary_device_gap_does_not_drop_the_agent_chord() {
        use smithay::reexports::wayland_server::{Resource, protocol::wl_seat::Capability};
        let mut f = Fixture::new().unwrap();
        let mut c = f.connect().unwrap();
        f.map_toplevel(&mut c).unwrap();
        let s = f.state_mut();
        let surface = s.seat.keyboard.current_focus().unwrap();
        let seat = s
            .seat
            .seat
            .client_seats(&surface.client().unwrap())
            .pop()
            .unwrap();
        let peer = s.agent_connect(10).unwrap();
        s.publish_toplevels();
        let l = s.toplevel_list();
        let name = l.identifier(l.list()[0].id);
        assert_eq!(
            s.agent_answer(
                peer,
                json!({"op":"request","window":name,"seat":"existing"})
            )["ok"],
            true
        );
        let epoch = consent(&mut f, peer);
        let key = |pressed| json!({"op":"key","epoch":epoch,"code":KEY_A,"pressed":pressed});
        assert_eq!(f.state_mut().agent_answer(peer, key(true))["ok"], true);
        seat.capabilities(Capability::Pointer);
        for _ in 0..2 {
            f.roundtrip(&mut c).unwrap();
        }
        assert_eq!(f.state_mut().agent_answer(peer, key(false))["ok"], false);
        seat.capabilities(Capability::Pointer | Capability::Keyboard);
        for _ in 0..3 {
            f.roundtrip(&mut c).unwrap();
        }
        assert_eq!(f.state_mut().agent_answer(peer, key(false))["ok"], true);
        f.roundtrip(&mut c).unwrap();
        assert_eq!(c.keys(), [(KEY_A, true), (KEY_A, false)]);
    }

    #[test]
    fn entering_a_sibling_cancels_agent_input_before_user_focus() {
        use crate::testkit::client::TokenSpec;
        use smithay::wayland::xdg_activation::XdgActivationHandler;
        let mut f = Fixture::new().unwrap();
        let mut c = f.connect().unwrap();
        let delegated = f.map_toplevel(&mut c).unwrap();
        let s = f.state_mut();
        s.publish_toplevels();
        let l = s.toplevel_list();
        let name = l.identifier(l.list()[0].id);
        let peer = s.agent_connect(10).unwrap();
        let request = json!({"op":"request","window":name,"seat":"existing"});
        assert_eq!(s.agent_answer(peer, request)["ok"], true);
        let epoch = consent(&mut f, peer);
        let key = |pressed| json!({"op":"key","epoch":epoch,"code":KEY_A,"pressed":pressed});
        assert_eq!(f.state_mut().agent_answer(peer, key(true))["ok"], true);
        f.roundtrip(&mut c).unwrap();
        c.request_activation_token(TokenSpec {
            surface: None,
            serial: true,
        })
        .unwrap();
        f.roundtrip(&mut c).unwrap();
        assert_eq!(f.state_mut().activation_state().tokens().count(), 0);
        c.take_seat_events();
        let sibling = f.map_toplevel(&mut c).unwrap();
        let events = c.take_seat_events();
        let leave = events
            .iter()
            .position(|e| matches!(e,SeatEvent::KeyboardLeave{surface:Some(id)} if *id==delegated))
            .unwrap();
        let enter=events.iter().position(|e|matches!(e,SeatEvent::KeyboardEnter{surface:Some(id),keys} if *id==sibling && keys.is_empty())).unwrap();
        assert!(leave < enter);
        assert!(!events.iter().any(|e| matches!(e, SeatEvent::Key { .. })));
        assert_eq!(f.state_mut().agent_answer(peer, key(false))["ok"], false);
        assert_eq!(f.state_mut().agent_answer(peer, key(true))["ok"], false);
        f.key(KEY_A, true);
        f.roundtrip(&mut c).unwrap();
        c.request_activation_token(TokenSpec {
            surface: Some(sibling.into()),
            serial: true,
        })
        .unwrap();
        f.roundtrip(&mut c).unwrap();
        assert_eq!(f.state_mut().activation_state().tokens().count(), 1);
    }

    #[test]
    fn sibling_windows_cannot_share_existing_devices_with_another_peer() {
        let mut f = Fixture::new().unwrap();
        let mut c = f.connect().unwrap();
        f.map_toplevel(&mut c).unwrap();
        f.map_toplevel(&mut c).unwrap();
        let s = f.state_mut();
        s.publish_toplevels();
        let list = s.toplevel_list();
        let names: Vec<_> = list.list().iter().map(|t| list.identifier(t.id)).collect();
        let peer = s.agent_connect(10).unwrap();
        let other = s.agent_connect(20).unwrap();
        let request = |n: usize| json!({"op":"request","window":names[n],"seat":"existing"});
        assert_eq!(s.agent_answer(peer, request(0))["ok"], true);
        consent(&mut f, peer);
        let other_status = f.state_mut().agent_answer(other, request(1));
        assert_eq!(other_status["ok"], false, "{other_status}");
    }
}

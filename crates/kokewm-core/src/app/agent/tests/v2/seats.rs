// SPDX-License-Identifier: GPL-3.0-or-later
//! Which seat a grant uses, for apps that take the seats in different ways, and what a
//! connection reads of a grant that ended.
use super::*;
use crate::testkit::client::SeatChoice;

/// A rig whose clock only [`Seats::pass`] moves.
struct Seats {
    rig: Rig,
    now: MonoTime,
    pin: Pin,
}

struct App {
    client: TestClient,
    window: WindowId,
    name: String,
}

impl Seats {
    fn new() -> Self {
        let mut rig = Rig::new();
        let now = rig.state().clock.now();
        Self {
            rig,
            now,
            pin: Pin::at(now),
        }
    }

    fn pass(&mut self, ms: u64) {
        self.now = self.now.checked_add(Duration::from_millis(ms)).unwrap();
        self.pin.set(self.now);
        self.rig.state().agent_tick();
    }

    fn app(&mut self, choice: SeatChoice) -> App {
        let mut client = self.rig.f.connect_choosing(choice).unwrap();
        let (window, name) = self.map(&mut client);
        App {
            client,
            window,
            name,
        }
    }

    fn map(&mut self, client: &mut TestClient) -> (WindowId, String) {
        self.rig.f.map_toplevel(client).unwrap();
        let s = self.rig.state();
        s.publish_toplevels();
        let window = s.windows.world().stack[0];
        let list = s.toplevel_list();
        (window, list.identifier(list.id_of(window).unwrap()))
    }

    /// The app hears of its new devices and binds them.
    fn settle(&mut self, app: &mut App) {
        for _ in 0..3 {
            self.rig.f.roundtrip(&mut app.client).unwrap();
        }
        self.rig.state().agent_tick();
    }

    fn ask(&mut self, peer: u64, request: Value) -> u64 {
        let reply = self.rig.ask(peer, request);
        reply["grant"].as_u64().unwrap_or_else(|| panic!("{reply}"))
    }

    fn separate(&mut self, peer: u64, name: &str) -> u64 {
        self.ask(peer, separate(name))
    }

    fn grant(&mut self, peer: u64, grant: u64) -> Value {
        let status = self.rig.ask(peer, json!({"op":"status"}));
        let grants = status["grants"].as_array().unwrap();
        let found = grants.iter().find(|g| g["grant"] == grant);
        found.unwrap_or_else(|| panic!("{status}")).clone()
    }

    /// (state, seat, seat_fallback) as the connection reads them.
    fn seat(&mut self, peer: u64, grant: u64) -> (String, String, bool) {
        let grant = self.grant(peer, grant);
        let text = |key: &str| grant[key].as_str().unwrap().to_owned();
        let fallback = grant["seat_fallback"].as_bool();
        (text("state"), text("seat"), fallback.expect("a bool"))
    }

    fn ended(&mut self, peer: u64) -> Vec<(u64, String)> {
        let status = self.rig.ask(peer, json!({"op":"status"}));
        let ended = status["ended"].as_array().expect("a list");
        ended
            .iter()
            .map(|e| {
                let reason = e["reason"].as_str().unwrap().to_owned();
                (e["grant"].as_u64().unwrap(), reason)
            })
            .collect()
    }

    fn release(&mut self, peer: u64, grant: u64) {
        self.rig.done(peer, json!({"op":"release","grant":grant}));
    }

    /// How many agent seats a client that connects now finds.
    fn made(&mut self) -> usize {
        let client = self.rig.f.connect().unwrap();
        client.announced_globals("wl_seat") - 1
    }

    fn keys(&mut self, app: &mut App) -> Vec<(u32, bool)> {
        presses(&self.rig.events(&mut app.client))
    }

    fn press(&mut self, peer: u64, grant: u64) {
        let epoch = self.rig.epoch(peer, grant).expect("an active grant");
        self.rig
            .done(peer, json!({"op":"chord","epoch":epoch,"codes":[KEY_A]}));
    }

    /// The user sees the prompt and allows it; its outcome is not on screen yet.
    fn allow(&mut self) {
        self.rig.show();
        self.pass(500);
        let s = self.rig.state();
        s.agent_decide(s.agent_revision(), Decision::Allow);
    }

    fn decide(&mut self, decision: Decision) {
        let s = self.rig.state();
        s.agent_decide(s.agent_revision(), decision);
    }

    /// The app goes without a keyboard on the user's seat until it is told of one again.
    fn drop_keyboard(&mut self, app: &mut App) {
        use smithay::reexports::wayland_server::protocol::wl_seat::Capability;
        let s = self.rig.state();
        let owner = s.client_of(app.window);
        for seat in s.seat.seat.client_seats(&owner) {
            seat.capabilities(Capability::Pointer);
        }
        self.settle(app);
    }
}

fn separate(name: &str) -> Value {
    json!({"op":"request","window":name,"seat":"separate"})
}

fn read(state: &str, seat: &str, fallback: bool) -> (String, String, bool) {
    (state.into(), seat.into(), fallback)
}

const PRESSED: [(u32, bool); 2] = [(KEY_A, true), (KEY_A, false)];

#[test]
fn a_window_asked_for_without_a_seat_uses_the_users_and_makes_none() {
    let mut s = Seats::new();
    let mut app = s.app(SeatChoice::Each);
    let peer = s.rig.agent();
    let request = json!({"op":"request","window":app.name});
    let reply = s.rig.ask(peer, request);
    assert_eq!(reply["grants"][0]["seat"], "existing");
    assert_eq!(reply["grants"][0]["seat_fallback"], false);
    let grant = reply["grant"].as_u64().unwrap();
    s.allow();
    s.rig.show();
    assert_eq!(s.seat(peer, grant), read("active", "existing", false));
    s.press(peer, grant);
    assert_eq!(s.keys(&mut app), PRESSED);
    assert_eq!(s.made(), 0);

    // An offer, and version 1, have the same default; a view has no seat.
    let old = s.rig.state().agent_connect(1).unwrap();
    s.release(peer, grant);
    let offer = json!({"op":"offer","peer":old,"window":app.name});
    s.rig.done(peer, offer);
    let status = s.rig.state().agent_answer(old, json!({"op":"status"}));
    assert_eq!(status["seat"], "existing");
    assert!(status.get("ended").is_none() && status.get("seat_fallback").is_none());
    s.decide(Decision::Deny);
    s.pass(3_000);
    let view = json!({"op":"request","window":app.name,"access":"screen"});
    let view = s.ask(peer, view);
    let view = s.grant(peer, view);
    assert!(view.get("seat").is_none() && view.get("seat_fallback").is_none());
}

#[test]
fn only_an_allowed_separate_seat_is_made_and_it_stays_for_the_next() {
    let mut s = Seats::new();
    let mut app = s.app(SeatChoice::Each);
    let peer = s.rig.agent();
    s.separate(peer, &app.name);
    assert_eq!(s.made(), 0, "a request makes none");
    s.rig.show();
    s.decide(Decision::Deny);
    assert_eq!(s.made(), 0, "nor a refusal");
    s.pass(3_000);

    for _ in 0..2 {
        let grant = s.separate(peer, &app.name);
        s.allow();
        s.rig.show();
        s.settle(&mut app);
        assert_eq!(s.seat(peer, grant), read("active", "separate", false));
        s.press(peer, grant);
        assert_eq!(s.keys(&mut app), PRESSED);
        s.release(peer, grant);
        assert_eq!(s.made(), 1);
    }
}

#[test]
fn an_app_that_ignores_a_late_seat_gets_the_users_after_half_a_second() {
    for choice in [SeatChoice::First, SeatChoice::Shared] {
        let mut s = Seats::new();
        let mut app = s.app(choice);
        let peer = s.rig.agent();
        let grant = s.separate(peer, &app.name);
        assert_eq!(s.seat(peer, grant), read("pending", "separate", false));
        s.allow();
        s.rig.show();
        s.settle(&mut app);
        s.pass(400);
        assert_eq!(s.seat(peer, grant), read("presenting", "separate", false));
        let revision = s.rig.state().agent_revision();
        s.pass(200);
        assert_eq!(s.seat(peer, grant), read("presenting", "existing", true));
        let panel = s.rig.state().agent_panel();
        assert_ne!(
            panel.revision, revision,
            "the panel shows it before any input"
        );
        assert!(panel.active[0].label.ends_with("existing seat"));
        assert!(s.rig.epoch(peer, grant).is_none());
        s.rig.show();
        assert_eq!(s.seat(peer, grant), read("active", "existing", true));
        s.press(peer, grant);
        assert_eq!(s.keys(&mut app), PRESSED, "{choice:?}");
        assert_eq!(s.ended(peer), []);

        // The next one is known to end so: it is asked for as such, and nothing waits.
        s.release(peer, grant);
        let next = s.separate(peer, &app.name);
        assert_eq!(s.seat(peer, next), read("pending", "existing", true));
        let asked = s.rig.state().agent_panel().pending.unwrap();
        assert!(asked.label.ends_with("existing seat"));
        s.allow();
        s.rig.show();
        assert_eq!(s.seat(peer, next), read("active", "existing", true));
        assert_eq!(s.made(), 1);
    }
}

#[test]
fn a_fallback_that_would_take_another_agents_devices_is_none() {
    let mut s = Seats::new();
    let mut app = s.app(SeatChoice::First);
    let (_, sibling) = s.map(&mut app.client);
    let (first, second) = (s.rig.agent(), s.rig.agent());
    let held = s.rig.granted(first, existing(&sibling));
    let grant = s.separate(second, &app.name);
    s.allow();
    s.rig.show();
    s.settle(&mut app);
    s.pass(500);
    assert_eq!(s.ended(second), [(grant, "seat_unsupported".to_owned())]);
    let panel = s.rig.state().agent_panel();
    assert_eq!(panel.notice.map(|n| n.text), Some("Agent seat unavailable"));
    assert_eq!(s.ended(first), []);
    assert!(s.rig.state().agent.own(first, held).is_ok());

    // Known by now, so nobody is asked.
    assert_eq!(s.rig.code(second, separate(&app.name)), "busy");
}

#[test]
fn an_app_without_devices_on_either_seat_is_unsupported_not_undisplayed() {
    let mut s = Seats::new();
    let mut app = s.app(SeatChoice::First);
    s.drop_keyboard(&mut app);
    let peer = s.rig.agent();
    let first = s.separate(peer, &app.name);
    s.allow();
    s.rig.show();
    s.pass(500);
    let unsupported = |grant| (grant, "seat_unsupported".to_owned());
    assert_eq!(s.ended(peer), [unsupported(first)]);
    assert_eq!(s.rig.code(peer, separate(&app.name)), "seat_unsupported");

    let second = s.ask(peer, existing(&app.name));
    s.allow();
    s.rig.show();
    s.pass(4_900);
    assert_eq!(s.grant(peer, second)["state"], "presenting");
    s.pass(100);
    assert_eq!(s.ended(peer), [unsupported(first), unsupported(second)]);

    let third = s.ask(peer, existing(&app.name));
    s.allow();
    s.pass(5_000);
    let last = s.ended(peer).pop().unwrap();
    assert_eq!(last, (third, "display_unavailable".to_owned()));
}

#[test]
fn a_seat_the_app_has_already_is_taken_before_another() {
    let mut s = Seats::new();
    let mut early = s.app(SeatChoice::First);
    let mut each = s.app(SeatChoice::Each);
    let (one, two) = (s.rig.agent(), s.rig.agent());
    let (_, sibling) = s.map(&mut each.client);
    let first = s.separate(one, &each.name);
    s.allow();
    s.rig.show();
    s.settle(&mut each);
    let second = s.separate(two, &sibling);
    s.allow();
    s.rig.show();
    s.settle(&mut each);
    assert_eq!(s.seat(two, second), read("active", "separate", false));
    assert_eq!(s.made(), 2, "one for each that works at once");
    let late = s.app(SeatChoice::Newest);
    s.release(two, second);
    s.release(one, first);
    let third = s.separate(one, &late.name);
    s.allow();
    s.rig.show();
    assert_eq!(s.seat(one, third), read("active", "separate", false));
    s.press(one, third);
    assert_eq!(s.made(), 2);
    let other = s.separate(two, &early.name);
    assert_eq!(s.seat(two, other), read("pending", "existing", true));
    assert_eq!(s.keys(&mut early), []);
}

#[test]
fn a_fifth_agent_falls_back_to_the_users_seat() {
    let mut s = Seats::new();
    let mut app = s.app(SeatChoice::Each);
    let mut names = vec![app.name.clone()];
    for _ in 0..4 {
        names.push(s.map(&mut app.client).1);
    }
    for (n, name) in names.iter().enumerate() {
        let peer = s.rig.agent();
        let grant = s.separate(peer, name);
        s.allow();
        s.rig.show();
        s.settle(&mut app);
        let expected = if n < 4 {
            read("active", "separate", false)
        } else {
            read("active", "existing", true)
        };
        assert_eq!(s.seat(peer, grant), expected, "{n}");
        s.press(peer, grant);
        assert_eq!(s.keys(&mut app), PRESSED);
    }
    assert_eq!(s.made(), 4);
}

#[test]
fn a_queued_request_is_judged_when_its_turn_comes() {
    let mut s = Seats::new();
    let mut app = s.app(SeatChoice::First);
    let mut other = s.app(SeatChoice::Each);
    let (_, sibling) = s.map(&mut app.client);
    let (one, two, three) = (s.rig.agent(), s.rig.agent(), s.rig.agent());
    let shown = s.ask(one, existing(&sibling));
    let queued = s.separate(two, &app.name);
    let last = s.separate(three, &other.name);
    s.allow();
    s.rig.show();
    assert_eq!(s.seat(one, shown), read("active", "existing", false));
    s.pass(200);
    assert_eq!(s.seat(two, queued), read("pending", "separate", false));
    s.rig.show();
    s.decide(Decision::Deny);
    s.pass(3_000);
    s.allow();
    s.rig.show();
    s.settle(&mut other);
    assert_eq!(s.seat(three, last), read("active", "separate", false));
    s.release(three, last);

    // By now a seat exists that the app does not take, and its own devices are lent out.
    s.ask(
        three,
        json!({"op":"request","desktop":true,"access":"screen"}),
    );
    let request = separate(&app.name);
    assert_eq!(s.rig.code(two, request.clone()), "busy");
    s.release(one, shown);
    let shown = s.ask(one, existing(&sibling));
    let queued = s.ask(two, request);
    s.allow();
    s.rig.show();
    s.pass(200);
    s.allow();
    s.rig.show();
    s.pass(200);
    assert_eq!(s.grant(one, shown)["state"], "active");
    assert_eq!(
        s.ended(two).pop().unwrap(),
        (queued, "seat_unavailable".to_owned())
    );
}

#[test]
fn an_approval_that_can_give_no_seat_ends_no_other_grant() {
    let mut s = Seats::new();
    let mut app = s.app(SeatChoice::Each);
    let (_, sibling) = s.map(&mut app.client);
    let (one, two, three) = (s.rig.agent(), s.rig.agent(), s.rig.agent());
    let held = s.separate(one, &app.name);
    s.allow();
    s.rig.show();
    s.settle(&mut app);
    s.rig.granted(two, existing(&sibling));
    let asked = s.separate(three, &app.name);
    assert_eq!(s.seat(three, asked), read("pending", "separate", false));
    s.rig.show();
    s.pass(500);
    let state = s.rig.state();
    let owner = state.client_of(app.window);
    for seat in state.agent_seat_of(held).client_seats(&owner) {
        use smithay::reexports::wayland_server::protocol::wl_seat::Capability;
        seat.capabilities(Capability::Pointer);
    }
    s.settle(&mut app);
    s.decide(Decision::Allow);
    assert_eq!(s.ended(three), [(asked, "seat_unavailable".to_owned())]);
    assert_eq!(s.ended(one), []);
    assert_eq!(s.grant(one, held)["state"], "active");
}

#[test]
fn a_connection_reads_why_each_of_its_grants_ended() {
    let mut s = Seats::new();
    let app = s.app(SeatChoice::Each);
    let (one, two) = (s.rig.agent(), s.rig.agent());
    let mut expected: Vec<(u64, &str)> = Vec::new();
    let request = existing(&app.name);

    let denied = s.ask(one, request.clone());
    s.rig.show();
    s.decide(Decision::Deny);
    expected.push((denied, "denied"));
    s.pass(3_000);

    let withdrawn = s.ask(one, request.clone());
    s.release(one, withdrawn);
    expected.push((withdrawn, "returned"));

    let unanswered = s.ask(one, request.clone());
    s.pass(30_000);
    expected.push((unanswered, "unanswered"));

    let held = s.ask(one, request.clone());
    s.allow();
    s.rig.show();
    let renewed = s.ask(one, request.clone());
    s.allow();
    s.rig.show();
    expected.push((held, "replaced"));

    let waiting = s.ask(two, request.clone());
    let queued = s.ask(one, json!({"op":"request","desktop":true}));
    s.decide(Decision::Take(renewed));
    expected.push((renewed, "taken_back"));
    assert_eq!(s.ended(two), [(waiting, "prompt_outdated".to_owned())]);
    s.pass(200);
    s.allow();
    s.rig.show();
    let more = s.ask(two, request.clone());
    s.decide(Decision::TakeAll);
    expected.push((queued, "taken_back"));
    assert_eq!(s.ended(two)[1], (more, "denied".to_owned()));
    s.pass(3_000);

    let long = s.ask(one, request.clone());
    s.allow();
    s.rig.show();
    s.pass(600_000);
    expected.push((long, "unused"));

    let unseen = s.ask(one, request.clone());
    s.rig.state().agent_display_failed();
    expected.push((unseen, "display_unavailable"));

    let gone = s.ask(one, request);
    s.allow();
    s.rig.show();
    s.rig.f.disconnect(app.client).unwrap();
    expected.push((gone, "target_unavailable"));

    let expected: Vec<_> = expected
        .into_iter()
        .map(|(grant, reason)| (grant, reason.to_owned()))
        .collect();
    assert_eq!(s.ended(one), expected);
}

#[test]
fn a_connection_reads_its_own_last_sixteen_ends() {
    let mut s = Seats::new();
    let app = s.app(SeatChoice::First);
    let (one, two) = (s.rig.agent(), s.rig.agent());
    let mut grants = Vec::new();
    for _ in 0..20 {
        let before = s.rig.ask(one, json!({"op":"status"}))["revision"].clone();
        let grant = s.ask(one, existing(&app.name));
        s.release(one, grant);
        assert!(s.rig.ask(one, json!({"op":"status"}))["revision"].as_u64() > before.as_u64());
        grants.push(grant);
    }
    let read: Vec<_> = s.ended(one).into_iter().map(|(grant, _)| grant).collect();
    assert_eq!(read, grants[4..]);
    assert_eq!(s.ended(two), []);
    let reply = s.rig.ask(one, existing(&app.name));
    assert_eq!(reply["ended"].as_array().unwrap().len(), 16);
}

#[test]
fn a_renamed_app_and_a_long_queue_name_their_ends() {
    let mut s = Seats::new();
    let mut client = s.rig.f.connect().unwrap();
    let toplevel = s.rig.f.map_toplevel(&mut client).unwrap();
    let state = s.rig.state();
    state.publish_toplevels();
    let list = state.toplevel_list();
    let name = list.identifier(list.list()[0].id);
    let (one, two) = (s.rig.agent(), s.rig.agent());
    let asked = s.ask(one, existing(&name));
    s.rig.show();
    s.rig.rename(&mut client, toplevel, "org.example.Other");
    s.pass(0);
    assert_eq!(s.ended(one), [(asked, "prompt_outdated".to_owned())]);

    let mut others: Vec<u64> = (0..5).map(|_| s.rig.agent()).collect();
    for &peer in &others {
        s.ask(peer, existing(&name));
    }
    let last = s.ask(two, existing(&name));
    for _ in 0..4 {
        s.pass(30_000);
    }
    assert_eq!(s.ended(two), [(last, "unanswered".to_owned())]);
    let first = others.remove(0);
    assert_eq!(s.ended(first)[0].1, "unanswered");
}

#[test]
fn hello_tells_what_this_version_has() {
    let mut rig = Rig::new();
    let peer = rig.state().agent_connect(1).unwrap();
    let hello = rig.ask(peer, json!({"op":"hello","version":2}));
    let capabilities = hello["capabilities"].as_array().unwrap();
    for named in [
        "observe",
        "wait",
        "compound_input",
        "seat_fallback",
        "end_reasons",
        "scroll_notches",
        "agent_names",
        "image_fd",
        "joint_request",
    ] {
        assert!(capabilities.contains(&json!(named)), "{named}");
    }
}

/// Nobody could move the user's focus away there.
#[test]
fn another_window_of_the_app_does_not_stop_an_agent_in_its_own_session() {
    let mut s = Seats::new();
    s.rig.state().agent_dedicate(Authority::Owner);
    let mut app = s.app(SeatChoice::First);
    let peer = s.rig.agent();
    let grant = s.ask(peer, existing(&app.name));
    s.rig.show();
    s.press(peer, grant);
    let (sibling, _) = s.map(&mut app.client);
    let over = s.rig.state().windows.rect(sibling).unwrap();
    s.rig.f.pointer_at(over.left() + 9., over.top() + 9.);
    s.press(peer, grant);
    s.release(peer, grant);
    assert!(s.rig.state().seat.keyboard.current_focus().is_some());
}

/// The other window had the focus before the grant borrowed the user's seat.
#[test]
fn a_fallback_takes_the_focus_off_the_apps_other_window_in_a_session_of_its_own() {
    let mut s = Seats::new();
    s.rig.state().agent_dedicate(Authority::Owner);
    let mut app = s.app(SeatChoice::First);
    let (sibling, _) = s.map(&mut app.client);
    let over = s.rig.state().windows.rect(sibling).unwrap();
    s.rig.f.pointer_at(over.left() + 9., over.top() + 9.);
    let peer = s.rig.agent();
    let grant = s.separate(peer, &app.name);
    s.rig.show();
    s.settle(&mut app);
    s.pass(500);
    s.rig.show();
    assert_eq!(s.seat(peer, grant), read("active", "existing", true));
    s.keys(&mut app);
    s.press(peer, grant);
    assert_eq!(s.keys(&mut app), PRESSED);
    s.release(peer, grant);
    assert!(s.rig.state().seat.keyboard.current_focus().is_some());
}

#[test]
fn a_target_that_becomes_protected_after_its_approval_is_unavailable_not_unsupported() {
    for kind in ["separate", "existing", "screen"] {
        for title in ["Customer portal", "Customer list"] {
            let mut s = Seats::new();
            let (mut client, toplevel, _, name) = s.rig.window();
            let peer = s.rig.agent();
            let request = match kind {
                "screen" => json!({"op":"request","window":name,"access":"screen"}),
                seat => json!({"op":"request","window":name,"seat":seat}),
            };
            let grant = s.ask(peer, request);
            s.allow();
            client.set_title(toplevel, title).unwrap();
            client.commit(toplevel).unwrap();
            s.rig.f.roundtrip(&mut client).unwrap();
            s.pass(200);
            if title == "Customer list" {
                assert_eq!(s.ended(peer), [], "{kind}");
                assert_eq!(s.grant(peer, grant)["state"], "presenting");
                s.pass(300);
                s.rig.show();
                assert_eq!(s.grant(peer, grant)["state"], "active", "{kind}");
                continue;
            }
            let ended = (grant, "target_unavailable".to_owned());
            assert_eq!(s.ended(peer), [ended], "{kind}");
            let notice = s.rig.state().agent_panel().notice;
            assert_eq!(notice.map(|n| n.text), Some("Target unavailable"));
        }
    }
}

#[test]
fn only_screen_waits_refresh_at_admission_and_reply() {
    let mut s = Seats::new();
    let peer = s.rig.agent();
    let id = s.ask(
        peer,
        json!({"op":"request","access":"screen","desktop":true}),
    );
    s.rig.allow();
    let epoch = s.rig.epoch(peer, id).unwrap();
    s.pass(200_000);
    s.rig
        .done(peer, json!({"op":"wait","for":"grant","timeout_ms":0}));
    s.rig.code(
        peer,
        json!({"op":"wait","for":"change","epoch":epoch,"timeout_ms":30001}),
    );
    assert_eq!(s.grant(peer, id)["expires_ms"], 100_000);
    s.rig.done(
        peer,
        json!({"op":"wait","for":"change","epoch":epoch,"timeout_ms":0}),
    );
    assert_eq!(s.grant(peer, id)["expires_ms"], 300_000);
    s.pass(50_000);
    assert!(
        s.rig
            .send(
                peer,
                json!({"op":"wait","for":"quiet","epoch":epoch,"timeout_ms":1000,"quiet_ms":500})
            )
            .is_none()
    );
    assert_eq!(s.grant(peer, id)["expires_ms"], 300_000);
    s.pass(1000);
    assert_eq!(s.grant(peer, id)["expires_ms"], 300_000);
    for _ in 0..3 {
        s.pass(100_000);
        s.rig.done(peer, json!({"op":"status"}));
    }
    assert_eq!(s.ended(peer), [(id, "unused".into())]);
}

#[test]
fn only_physical_activity_keeps_the_user_present() {
    for physical in [false, true] {
        let mut s = Seats::new();
        let app = s.app(SeatChoice::Each);
        let peer = s.rig.agent();
        let id = s.ask(peer, existing(&app.name));
        s.rig.allow();
        let rev = s.rig.state().agent_revision();
        s.decide(Decision::ToggleList);
        assert!(s.rig.state().agent_panel().expanded);
        assert_eq!(s.rig.state().agent_revision(), rev);
        for _ in 0..4 {
            s.pass(400_000);
            s.press(peer, id);
            if physical {
                s.rig.f.pointer_at(14., 20.);
            }
        }
        assert_eq!(
            s.grant(peer, id)["ends_by"],
            if physical { "unused" } else { "away" }
        );
        s.pass(200_000);
        if physical {
            s.release(peer, id);
        } else {
            assert_eq!(s.ended(peer), [(id, "away".into())]);
        }
        assert!(!s.rig.state().agent_panel().expanded);
    }
}

#[test]
fn both_dedicated_modes_apply_only_unused() {
    for authority in [Authority::Physical, Authority::Owner] {
        let mut s = Seats::new();
        s.rig.state().agent_dedicate(authority);
        let peer = s.rig.agent();
        let id = s.ask(
            peer,
            json!({"op":"request","access":"screen","desktop":true}),
        );
        if authority == Authority::Physical {
            s.rig.allow_only();
        }
        s.rig.show();
        let terms = s.rig.state().agent_panel().active[0].terms;
        assert_eq!((terms.away, terms.limit), (None, None));
        assert_eq!(s.grant(peer, id)["ends_by"], "unused");
    }
}

#[test]
fn sleep_ends_grants_and_prompts_before_the_outputs_change() {
    let mut s = Seats::new();
    let (peer, other) = (s.rig.agent(), s.rig.agent());
    let screen = json!({"op":"request","access":"screen","desktop":true});
    s.ask(peer, screen.clone());
    s.rig.allow();
    s.ask(other, screen.clone());
    s.rig
        .state()
        .prepare_for_sleep(koke_dbus::logind::SleepDelay::empty());
    assert!(!s.rig.state().agent.holds_any());
    s.rig.code(peer, screen);
}

#[test]
fn v1_reports_rounded_seconds_and_rejects_joint_access() {
    let mut s = Seats::new();
    let peer = s.rig.state().agent_connect(7).unwrap();
    let status = json!({"op":"status"});
    assert_eq!(
        s.rig.state().agent_answer(peer, status.clone())["lease_seconds"],
        600
    );
    assert_eq!(
        s.rig
            .state()
            .agent_answer(peer, json!({"op":"request","desktop":true,"access":"both"}))["ok"],
        false
    );
    assert_eq!(
        s.rig
            .state()
            .agent_answer(peer, json!({"op":"request","desktop":true}))["ok"],
        true
    );
    s.rig.allow();
    s.pass(1501);
    assert_eq!(
        s.rig.state().agent_answer(peer, status)["lease_seconds"],
        299
    );
}

fn both(name: &str) -> Value {
    json!({"op":"request","window":name,"access":"both","seat":"separate"})
}

fn ids(reply: &Value) -> [u64; 2] {
    ["grant", "screen_grant"].map(|key| reply[key].as_u64().unwrap_or_else(|| panic!("{reply}")))
}

#[test]
fn joint_approval_waits_for_fallback_and_a_new_frame_then_survives_a_partial_return() {
    let mut s = Seats::new();
    let mut app = s.app(SeatChoice::First);
    let peer = s.rig.agent();
    let reply = s.rig.ask(peer, both(&app.name));
    let [input, view] = ids(&reply);
    assert_eq!(reply["grants"].as_array().unwrap().len(), 2);
    assert_eq!(
        s.rig.state().agent_panel().pending.unwrap().pair,
        Some(view)
    );
    s.allow();
    s.rig.show();
    s.settle(&mut app);
    s.pass(499);
    for id in [input, view] {
        assert_eq!(s.grant(peer, id)["state"], "presenting");
        assert!(s.rig.epoch(peer, id).is_none());
    }
    s.pass(1);
    assert_eq!(s.seat(peer, input), read("presenting", "existing", true));
    assert!(s.rig.epoch(peer, view).is_none());
    s.rig.show();
    let epochs = [input, view].map(|id| s.rig.epoch(peer, id).unwrap());
    assert_ne!(epochs[0], epochs[1]);
    s.release(peer, input);
    assert_eq!(s.rig.epoch(peer, view), Some(epochs[1]));
    s.decide(Decision::Take(input));
    assert_eq!(
        s.ended(peer),
        [(input, "returned".into()), (view, "taken_back".into())]
    );
}

#[test]
fn a_joint_request_always_ends_together_until_activated() {
    for reason in ["denied", "unanswered", "returned", "late", "presenting"] {
        let mut s = Seats::new();
        let peer = s.rig.agent();
        let reply = s
            .rig
            .ask(peer, json!({"op":"request","access":"both","desktop":true}));
        let pair = ids(&reply);
        let expected = match reason {
            "denied" => {
                s.decide(Decision::Deny);
                reason
            }
            "unanswered" => {
                s.pass(30_000);
                reason
            }
            "returned" => {
                s.release(peer, pair[1]);
                reason
            }
            "presenting" => {
                s.allow();
                s.release(peer, pair[1]);
                "returned"
            }
            _ => {
                s.allow();
                s.pin.set(deadline(s.now, Duration::from_secs(5)));
                s.rig.show();
                "display_unavailable"
            }
        };
        assert_eq!(s.ended(peer), pair.map(|id| (id, expected.to_owned())));
        assert!(s.rig.state().agent.active.is_empty());
    }
}

#[test]
fn a_joint_offer_requires_v2_and_owner_does_not_steal_control() {
    let mut s = Seats::new();
    s.rig.state().agent_dedicate(Authority::Owner);
    let sender = s.rig.agent();
    let peer = s.rig.state().agent_connect(22).unwrap();
    let offer = json!({"op":"offer","peer":peer,"desktop":true,"access":"both"});
    s.rig.code(sender, offer.clone());
    let hello = s.rig.ask(peer, json!({"op":"hello","version":2}));
    assert!(
        hello["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("joint_request"))
    );
    let reply = s.rig.ask(sender, offer);
    let pair = ids(&reply);
    assert!(reply.get("grants").is_none());
    s.rig.show();
    for id in pair {
        assert!(s.rig.epoch(peer, id).is_some());
    }
    assert_eq!(
        s.rig.code(
            sender,
            json!({"op":"request","access":"both","desktop":true})
        ),
        "busy"
    );
    s.pass(300_000);
    assert_eq!(s.ended(peer), pair.map(|id| (id, "unused".into())));
}

#[test]
fn seat_failure_leaves_neither_half_of_a_joint_request() {
    let mut s = Seats::new();
    let mut app = s.app(SeatChoice::First);
    s.drop_keyboard(&mut app);
    let peer = s.rig.agent();
    let pair = ids(&s.rig.ask(peer, both(&app.name)));
    s.allow();
    s.rig.show();
    s.pass(500);
    assert_eq!(
        s.ended(peer),
        pair.map(|id| (id, "seat_unsupported".into()))
    );
}

#[test]
fn an_image_credits_only_its_matching_view_and_controller() {
    let mut s = Seats::new();
    let app = s.app(SeatChoice::Each);
    let peer = s.rig.agent();
    let desktop = s.ask(
        peer,
        json!({"op":"request","desktop":true,"access":"screen"}),
    );
    s.rig.allow();
    let [input, view] = ids(&s.rig.ask(
        peer,
        json!({
            "op":"request", "window":app.name, "access":"both"
        }),
    ));
    s.rig.allow();
    let epoch = s.rig.epoch(peer, view).unwrap();
    let panel = s.rig.state().agent_panel();
    s.pass(20_000);
    let seen = s.rig.observe(peer, epoch);
    for id in [input, view] {
        assert_eq!(s.grant(peer, id)["expires_ms"], 600_000);
    }
    s.pass(100);
    let read = json!({"op":"image_read","observation":seen["observation"],"offset":0});
    s.rig.done(peer, read);
    assert_eq!(s.grant(peer, input)["expires_ms"], 600_000);
    s.pass(100);
    let fd = json!({"op":"image_fd","id":900,"observation":seen["observation"]});
    assert!(s.rig.state().agent_command(peer, fd).unwrap().fd.is_some());
    assert_eq!(s.grant(peer, view)["expires_ms"], 600_000);
    s.pass(100);
    s.rig.code(
        peer,
        json!({"op":"image_read","observation":"missing","offset":0}),
    );
    assert_eq!(s.grant(peer, input)["expires_ms"], 599_900);
    assert_eq!(s.grant(peer, desktop)["expires_ms"], 279_700);
    assert_eq!(s.rig.state().agent_panel(), panel);
}

#[test]
fn the_agent_tick_detects_sleep_without_a_backend_callback() {
    for authority in [None, Some(Authority::Physical), Some(Authority::Owner)] {
        let mut s = Seats::new();
        if let Some(authority) = authority {
            s.rig.state().agent_dedicate(authority);
        }
        let sleep = crate::testkit::fake_sleep::FakeSleep::default();
        s.rig.state().agent.suspend = SuspendWatch::new(Box::new(sleep.clone()));
        let (peer, other, third) = (s.rig.agent(), s.rig.agent(), s.rig.agent());
        let request = json!({"op":"request","desktop":true,"access":"screen"});
        let id = s.ask(peer, request.clone());
        if authority != Some(Authority::Owner) {
            s.rig.allow_only();
        }
        s.rig.show();
        sleep.sleep(Duration::from_millis(1));
        assert_eq!(s.grant(peer, id)["state"], "active");
        let pending = s.ask(other, request.clone());
        let queued = s.ask(third, request.clone());
        sleep.sleep(Duration::from_secs(3600));
        assert_eq!(s.ended(peer), [(id, "display_unavailable".into())]);
        assert_eq!(s.ended(other), [(pending, "display_unavailable".into())]);
        assert_eq!(s.ended(third), [(queued, "display_unavailable".into())]);
        assert!(!s.rig.state().agent.holds_any());
        s.ask(peer, request);
        s.rig.state().agent_tick();
        assert!(s.rig.state().agent.holds_any());
    }
}

#[test]
fn away_tracks_device_input_but_not_virtual_devices_or_remote_senders() {
    use crate::app::input::remote::SenderInput;
    use crate::config::{CONFIG_FILE, ModContext};
    use crate::input::tablet::{TabletInfo, ToolAction, ToolAxes, ToolEvent};
    use crate::input::touch::FingerAction;
    use crate::input::{DeviceId, DeviceInfo, InputEvent};
    use smithay::backend::input::{TabletToolCapabilities, TabletToolDescriptor, TabletToolType};

    let mut s = Seats::new();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(CONFIG_FILE),
        "[agent.desktop]\naway_minutes = 1\n",
    )
    .unwrap();
    s.rig
        .state()
        .start_config(Some(dir.path().to_owned()), ModContext::Tty);
    let mut client = s.rig.f.connect().unwrap();
    let pointer = client.virtual_pointer(None).unwrap();
    client.start_virtual_keyboard().unwrap();
    s.rig.f.roundtrip(&mut client).unwrap();
    let sender = s.rig.state().open_sender();
    let touch = DeviceId(5);
    let tablet = DeviceId(7);
    s.rig.f.plug_touch_screen(touch);
    s.rig.f.inject(InputEvent::DeviceAdded(DeviceInfo {
        tablet: Some(TabletInfo::default()),
        ..DeviceInfo::new(tablet, "a pen tablet")
    }));

    let peer = s.rig.agent();
    let id = s.ask(
        peer,
        json!({"op":"request","desktop":true,"access":"screen"}),
    );
    s.rig.allow();
    let remaining = |s: &mut Seats| {
        let grant = s.grant(peer, id);
        assert_eq!(grant["ends_by"], "away");
        grant["expires_ms"].as_u64().unwrap()
    };
    assert_eq!(remaining(&mut s), 60_000);

    s.pass(10_000);
    pointer.motion_absolute(0, 300, 650, 1280, 800);
    s.rig.f.roundtrip(&mut client).unwrap();
    assert_eq!(remaining(&mut s), 50_000);

    s.pass(10_000);
    client.virtual_key(KEY_A, true).unwrap();
    client.virtual_key(KEY_A, false).unwrap();
    s.rig.f.roundtrip(&mut client).unwrap();
    assert_eq!(remaining(&mut s), 40_000);

    s.pass(10_000);
    s.rig
        .state()
        .sender_acts(sender, SenderInput::Motion { dx: 4., dy: 2. });
    for pressed in [true, false] {
        s.rig.state().sender_acts(
            sender,
            SenderInput::Key {
                code: KEY_A,
                pressed,
            },
        );
    }
    s.rig.state().close_sender(sender);
    assert_eq!(remaining(&mut s), 30_000);

    s.rig.f.pointer_at(500., 600.);
    assert_eq!(remaining(&mut s), 60_000);

    s.pass(10_000);
    s.rig.f.key(KEY_A, true);
    s.rig.f.key(KEY_A, false);
    assert_eq!(remaining(&mut s), 60_000);

    s.pass(10_000);
    s.rig.f.finger(touch, FingerAction::Down([0.75, 0.75]));
    s.rig.f.finger(touch, FingerAction::Up);
    assert_eq!(remaining(&mut s), 60_000);

    s.pass(10_000);
    s.rig.f.inject(InputEvent::Tablet(Box::new(ToolEvent {
        tablet,
        tool: TabletToolDescriptor {
            tool_type: TabletToolType::Pen,
            hardware_serial: 1234,
            hardware_id_wacom: 0x802,
            capabilities: TabletToolCapabilities::all(),
        },
        action: ToolAction::ProximityIn,
        at: [0.6, 0.75],
        delta: [0., 0.],
        axes: ToolAxes::default(),
        wheel: (0., 0),
        time_us: 1_000_000,
    })));
    assert_eq!(remaining(&mut s), 60_000);

    s.pin.set(deadline(s.now, Duration::from_secs(60)));
    s.rig.f.pointer_at(600., 600.);
    assert_eq!(s.ended(peer), [(id, "away".into())]);
}

#[test]
fn a_request_or_offer_needs_a_reliable_sleep_baseline() {
    for slept in [Duration::ZERO, Duration::from_secs(3600)] {
        let mut s = Seats::new();
        s.rig.state().agent_dedicate(Authority::Owner);
        let sleep = crate::testkit::fake_sleep::FakeSleep::default();
        s.rig.state().agent.suspend = SuspendWatch::new(Box::new(sleep.clone()));
        let (peer, sender) = (s.rig.agent(), s.rig.agent());
        let request = json!({"op":"request","desktop":true,"access":"screen"});
        let id = s.ask(peer, request.clone());
        s.rig.show();
        let pending = s.ask(sender, request.clone());

        sleep.miss_samples(3);
        assert_eq!(
            s.rig.code(peer, request.clone()),
            "presentation_unavailable"
        );
        assert!(!s.rig.state().agent.holds_any());
        sleep.sleep(slept);
        if !slept.is_zero() {
            sleep.miss_samples(3);
            let offer = json!({"op":"offer","peer":peer,"desktop":true,"access":"screen"});
            assert_eq!(s.rig.code(sender, offer), "presentation_unavailable");
            assert!(!s.rig.state().agent.holds_any());
        }

        let fresh = s.ask(peer, request);
        s.rig.show();
        assert_eq!(s.grant(peer, fresh)["state"], "active");
        assert_eq!(s.ended(peer), [(id, "display_unavailable".into())]);
        assert_eq!(s.ended(sender), [(pending, "display_unavailable".into())]);
    }
}

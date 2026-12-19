// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

const NOW: MonoTime = MonoTime::ORIGIN;
const A: OutputId = OutputId(1);
const B: OutputId = OutputId(2);

fn window(slot: u32) -> Scope {
    Scope::Window(WindowId::from_parts(slot, 1))
}

fn controls() -> Control {
    let mut c = Control::default();
    assert_eq!(c.connect(100), Some(1));
    assert_eq!(c.connect(200), Some(2));
    c
}

fn allow(c: &mut Control, peer: u64, scope: Scope) -> u64 {
    let epoch = c.request(peer, scope, NOW).unwrap();
    c.approve(NOW);
    c.visible.insert(A);
    c.activate([A]);
    epoch
}

#[test]
fn a_new_grant_needs_its_own_frame_on_every_output() {
    let mut c = controls();
    let epoch = c.request(1, window(1), NOW).unwrap();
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
    c.request(2, Scope::Desktop, NOW).unwrap();
    assert_eq!(c.active.len(), 2);
    c.approve(NOW);
    assert_eq!(c.active.len(), 1);
    assert_eq!(c.active[&2].grant.scope, Scope::Desktop);
    c.visible.insert(A);
    c.activate([A]);
    let replacement = allow(&mut c, 1, window(1));
    assert_ne!(first, replacement);
    assert_eq!(c.active.len(), 1);
    c.take(Some(1), "Returned", NOW);
    assert!(c.active.is_empty());
    assert!(c.pending.is_none());
}

#[test]
fn a_changed_conflict_invalidates_the_confirmation() {
    let mut c = controls();
    let first = allow(&mut c, 1, window(1));
    c.request(2, window(1), NOW).unwrap();
    let revision = c.revision;
    c.take(Some(1), "Disconnected", NOW);
    assert!(c.pending.is_none());
    assert_ne!(c.revision, revision);
    assert!(!c.authorized(1, first));
    assert!(c.request(99, Scope::Desktop, NOW).is_err());
}

#[test]
fn approval_and_presentation_have_separate_deadlines() {
    let mut c = controls();
    c.request(1, window(1), NOW).unwrap();
    c.expire(NOW.checked_add(REQUEST_TTL).unwrap());
    assert!(c.pending.is_none());
    c.request(1, window(1), NOW).unwrap();
    c.approve(NOW);
    c.expire(NOW.checked_add(SHOW_TTL).unwrap());
    assert!(c.active.is_empty());
    let epoch = allow(&mut c, 2, Scope::Desktop);
    c.visible.insert(A);
    c.activate([A]);
    assert!(c.authorized(2, epoch));
    c.expire(NOW.checked_add(LEASE_TTL).unwrap());
    assert!(c.active.is_empty());
}

#[cfg(feature = "testkit")]
#[test]
fn json_cannot_self_authorize_or_replay_a_lease() {
    use serde_json::json;
    let mut fixture = crate::testkit::fixture::Fixture::new().unwrap();
    let s = fixture.state_mut();
    let peer = s.agent_connect(52).unwrap();
    let status = s.agent_command(peer, json!({"op":"request","desktop":true}));
    assert_eq!(status["state"], "pending", "{status}");
    let rev = s.agent_revision();
    assert_eq!(s.agent_command(peer, json!({"op":"allow"}))["ok"], false);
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
        s.agent_command(peer, json!({"op":"status"}))["state"],
        "presenting"
    );
    for id in &outputs {
        s.agent_panels(*id);
        s.agent_submitted(*id, FrameId(2));
        s.agent_shown(*id, FrameId(2));
    }
    let status = s.agent_command(peer, json!({"op":"status"}));
    assert_eq!(status["state"], "active");
    let epoch = status["epoch"].as_u64().unwrap();
    assert_eq!(
        s.agent_command(peer, json!({"op":"release","epoch":epoch+1}))["ok"],
        false
    );
    assert!(s.agent_desktop());
    s.agent_disconnect(peer);
    assert!(!s.agent_desktop());
    assert_eq!(
        s.agent_command(peer, json!({"op":"move","epoch":epoch,"x":5,"y":6}))["ok"],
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
    let listed = s.agent_command(cli, json!({"op":"list"}));
    assert_eq!(
        listed["peers"],
        json!([{"peer":peer, "pid":81, "state":"idle"}])
    );
    let offer = json!({"op":"offer","peer":peer,"desktop":true});
    s.agent_no_presentation();
    assert_eq!(s.agent_command(cli, offer.clone())["ok"], false);
    s.agent.no_presentation = false;
    assert_eq!(s.agent_command(cli, offer.clone()), json!({"ok":true}));
    assert_eq!(s.agent_command(cli, offer)["ok"], false);
    s.agent_disconnect(cli);
    assert_eq!(s.agent_panel().pending.unwrap().peer, peer);
    assert!(!s.agent_desktop());
    assert!(s.agent_command(peer, json!({"op":"status"}))["epoch"].is_null());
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
    let status = s.agent_command(peer, json!({"op":"status"}));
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
    let offer = s.agent_command(cli, json!({"op":"offer","peer":peer,"window":window}));
    assert_eq!(offer["ok"], true, "{offer}");
    s.agent_disconnect(cli);
    let show = |s: &mut State, n| {
        assert!(!s.agent_panels(id).is_empty());
        s.agent_submitted(id, FrameId(n));
        s.agent_shown(id, FrameId(n));
    };
    show(s, 1);
    s.agent_decide(s.agent_revision(), Decision::Allow);
    let before = s.agent_command(peer, json!({"op":"status"}));
    assert_eq!(before["state"], "presenting");
    assert!(before["epoch"].is_null());
    let epoch = s.agent.active[&peer].grant.epoch;
    let down = json!({"op":"key","epoch":epoch,"code":KEY_A,"pressed":true});
    assert_eq!(s.agent_command(peer, down.clone())["ok"], false);
    show(s, 2);
    assert_eq!(
        s.agent_command(peer, json!({"op":"status"}))["state"],
        "presenting",
        "presented but devices not yet bound"
    );
    for _ in 0..3 {
        f.roundtrip(&mut client).unwrap();
    }
    let s = f.state_mut();
    let status = s.agent_command(peer, json!({"op":"status"}));
    assert_eq!(status["target"]["window"], window);
    assert_eq!(status["epoch"], epoch);
    assert_eq!(s.agent_command(peer, down.clone())["ok"], true);
    s.agent_decide(s.agent_revision(), Decision::Take(peer));
    assert_eq!(s.agent_command(peer, down)["ok"], false);
    f.roundtrip(&mut client).unwrap();
    assert_eq!(client.keys(), [(KEY_A, true)]);
    assert!(client.keyboard_focus().is_none());
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! An observation's image handed over as a file, through the agent socket itself.
use std::io::Write as _;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;

use calloop::EventLoop;
use rustix::fs::{SealFlags, fcntl_get_seals, fstat};
use rustix::io::pread;

use super::*;
use crate::app::agent_transport::{AgentServer, tests::receive};

/// An agent on a real connection that may see a window, and what it saw of it.
struct Seeing {
    rig: Rig,
    events: EventLoop<'static, Fixture>,
    server: AgentServer,
    client: UnixStream,
    peer: u64,
    epoch: u64,
    seen: Value,
    _app: TestClient,
}

impl Seeing {
    fn new() -> Self {
        let mut rig = Rig::new();
        let (app, _, _, name) = rig.window();
        let events: EventLoop<'static, Fixture> = EventLoop::try_new().unwrap();
        let server = AgentServer::private();
        let (client, served) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        server.adopt(&events.handle(), served, &mut rig.f);
        let peer = *rig.state().agent.peers.keys().next().unwrap();
        rig.done(peer, json!({"op":"hello","version":2}));
        let screen = json!({"op":"request","window":name,"access":"screen"});
        let epoch = rig.granted(peer, screen);
        let seen = rig.observe(peer, epoch);
        Self {
            rig,
            events,
            server,
            client,
            peer,
            epoch,
            seen,
            _app: app,
        }
    }

    /// Sends `command` on the socket: the whole reply, and what came with it.
    fn ask(&mut self, command: &Value) -> (Value, Vec<OwnedFd>) {
        writeln!(self.client, "{command}").unwrap();
        self.events
            .dispatch(Some(Duration::ZERO), &mut self.rig.f)
            .unwrap();
        let (line, fds) = receive(&self.client, 65536);
        assert!(line.ends_with(b"\n"));
        (serde_json::from_slice(&line).unwrap(), fds)
    }

    fn image_fd(&self) -> Value {
        json!({"op":"image_fd","id":900,"epoch":self.epoch,
               "observation":self.seen["observation"]})
    }

    /// The code `command` is refused with, no file beside it.
    fn refused(&mut self, command: &Value) -> String {
        let (reply, fds) = self.ask(command);
        assert_eq!(reply["ok"], false, "{reply}");
        assert!(reply["fd"].is_null() && fds.is_empty());
        reply["code"].as_str().unwrap().to_owned()
    }

    fn in_pieces(&mut self) -> Vec<u8> {
        let (mut png, mut offset) = (Vec::new(), json!(0));
        while !offset.is_null() {
            let (piece, fds) = self.ask(&json!({"op":"image_read","id":901,
                "observation":self.seen["observation"],"offset":offset}));
            assert!(fds.is_empty());
            let data = piece["data"].as_str().unwrap();
            png.extend(BASE64_STANDARD.decode(data).unwrap());
            offset = piece["next"].clone();
        }
        png
    }
}

#[test]
fn an_image_is_handed_over_whole_as_a_sealed_file() {
    let mut s = Seeing::new();
    let mut unnamed = s.image_fd();
    unnamed.as_object_mut().unwrap().remove("epoch");
    let bytes = s.seen["image"]["bytes"].as_u64().unwrap();
    let pieces = s.in_pieces();
    for command in [s.image_fd(), unnamed] {
        let (reply, fds) = s.ask(&command);
        assert_eq!(reply, json!({"ok":true,"id":900,"bytes":bytes,"fd":true}));
        let [fd] = &fds[..] else {
            panic!("one file, not {fds:?}");
        };
        assert_eq!(fstat(fd).unwrap().st_size as u64, bytes);
        let seals = SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE | SealFlags::SEAL;
        assert!(fcntl_get_seals(fd).unwrap().contains(seals));
        let mut png = vec![0; bytes as usize];
        assert_eq!(pread(fd, &mut png, 0).unwrap(), png.len());
        assert_eq!(png, pieces);
    }
    s.server.close(&s.events.handle());
}

#[test]
fn no_file_goes_out_but_to_the_grant_that_took_the_image() {
    let mut s = Seeing::new();
    let mut extra = s.image_fd();
    extra["offset"] = 0.into();
    assert_eq!(s.refused(&extra), "invalid_request");
    let mut unknown = s.image_fd();
    unknown["observation"] = "o-0".into();
    assert_eq!(s.refused(&unknown), "stale_observation");
    let mut foreign = s.image_fd();
    foreign["epoch"] = (s.epoch + 1).into();
    assert_eq!(s.refused(&foreign), "inactive_grant");

    let other = s.rig.agent();
    let mut theirs = s.image_fd();
    theirs.as_object_mut().unwrap().remove("epoch");
    assert_eq!(s.rig.code(other, theirs), "inactive_grant");

    let grant = *s.rig.state().agent.active.keys().next().unwrap();
    let revision = s.rig.state().agent_revision();
    (s.rig.state()).agent_decide(revision, Decision::Take(grant));
    assert_eq!(s.refused(&s.image_fd()), "inactive_grant");
}

#[test]
fn a_lock_hands_out_no_more_files() {
    let mut s = Seeing::new();
    assert_eq!(s.ask(&s.image_fd()).1.len(), 1);
    let mut locker = s.rig.f.connect().unwrap();
    locker.lock_session().unwrap();
    s.rig.f.dispatch_requests(&locker).unwrap();
    assert_eq!(s.refused(&s.image_fd()), "locked");
}

/// The view that has the image says why it gives none, whichever of the agent's views is
/// asked last.
#[test]
fn past_the_limit_the_reply_says_so_and_the_pieces_are_still_there() {
    let mut s = Seeing::new();
    let desktop = json!({"op":"request","desktop":true,"access":"screen"});
    s.rig.granted(s.peer, desktop);
    let mut unnamed = s.image_fd();
    unnamed.as_object_mut().unwrap().remove("epoch");
    while s.ask(&unnamed).0["ok"] == true {}
    assert_eq!(s.refused(&unnamed), "limit");
    assert_eq!(s.refused(&s.image_fd()), "limit");
    let bytes = s.seen["image"]["bytes"].as_u64().unwrap();
    assert_eq!(s.in_pieces().len() as u64, bytes);
}

#[test]
fn the_first_socket_command_after_a_suspend_cannot_take_a_file() {
    let mut s = Seeing::new();
    let sleep = crate::testkit::fake_sleep::FakeSleep::default();
    s.rig.state().agent.suspend = SuspendWatch::new(Box::new(sleep.clone()));
    let request = s.image_fd();
    writeln!(s.client, "{request}").unwrap();
    sleep.sleep(Duration::from_secs(3600));
    s.events
        .dispatch(Some(Duration::ZERO), &mut s.rig.f)
        .unwrap();
    let (line, fds) = receive(&s.client, 65536);
    let reply: Value = serde_json::from_slice(&line).unwrap();
    assert_eq!(reply["code"], "inactive_grant");
    assert!(fds.is_empty());
    assert!(!s.rig.state().agent.holds_any());
}

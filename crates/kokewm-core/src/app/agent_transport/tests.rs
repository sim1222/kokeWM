// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use calloop::EventLoop;
use serde_json::{Value, json};

use super::{AgentServer, Endpoint, LINE_LIMIT, MAX_PEERS};

#[derive(Default)]
struct Session {
    pids: Vec<u32>,
    commands: Vec<(u64, Value)>,
    disconnected: Vec<u64>,
    ticks: usize,
    notice: bool,
}

impl Endpoint for Session {
    fn connect(&mut self, pid: u32) -> Option<u64> {
        self.pids.push(pid);
        Some(self.pids.len() as u64)
    }

    fn command(&mut self, peer: u64, request: Value) -> Value {
        self.commands.push((peer, request));
        json!({"peer":peer})
    }

    fn disconnect(&mut self, peer: u64) {
        self.disconnected.push(peer);
    }

    fn tick(&mut self) -> bool {
        self.ticks += 1;
        self.notice
    }
}

struct Harness {
    session: Session,
    events: EventLoop<'static, Session>,
    server: AgentServer,
    dir: tempfile::TempDir,
}

impl Harness {
    fn start() -> Self {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        let dir = tempfile::tempdir_in(base.canonicalize().unwrap()).unwrap();
        let events = EventLoop::try_new().unwrap();
        let server = AgentServer::listen(&events.handle(), &dir.path().join("k.sock")).unwrap();
        Self {
            session: Session::default(),
            events,
            server,
            dir,
        }
    }

    fn connect(&self) -> UnixStream {
        let stream = UnixStream::connect(self.dir.path().join("k.sock.agent")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        stream
    }

    fn dispatch(&mut self) {
        self.events
            .dispatch(Some(Duration::ZERO), &mut self.session)
            .unwrap();
    }
}

#[test]
fn split_and_coalesced_lines_use_connection_identity_and_eof_revokes_only_that_peer() {
    let mut h = Harness::start();
    let mut first = h.connect();
    let mut second = h.connect();
    h.dispatch();
    assert_eq!(h.session.pids, [std::process::id(); 2]);
    first.write_all(b"{\"peer\":").unwrap();
    h.dispatch();
    assert!(h.session.commands.is_empty());
    first.write_all(b"2}\n{}\n").unwrap();
    h.dispatch();
    assert_eq!(h.session.commands, [(1, json!({"peer":2})), (1, json!({}))]);
    let mut replies = [0; 22];
    first.read_exact(&mut replies).unwrap();
    assert_eq!(&replies, b"{\"peer\":1}\n{\"peer\":1}\n");
    first.shutdown(Shutdown::Write).unwrap();
    second.write_all(b"{}\n").unwrap();
    h.dispatch();
    assert_eq!(h.session.disconnected, [1]);
    assert_eq!(h.session.commands.last(), Some(&(2, json!({}))));
    h.server.close(&h.events.handle());
    assert!(!h.dir.path().join("k.sock.agent").exists());
    assert_eq!(second.read(&mut replies).unwrap(), 11);
    assert_eq!(second.read(&mut replies).unwrap(), 0);
}

#[test]
fn half_close_discards_queued_requests_and_bad_input_disconnects_immediately() {
    let mut h = Harness::start();
    let mut gone = h.connect();
    let mut broken = h.connect();
    let mut huge = h.connect();
    h.dispatch();
    gone.write_all(b"{\"op\":\"request\"}\n").unwrap();
    gone.shutdown(Shutdown::Write).unwrap();
    broken.write_all(b"not json\n").unwrap();
    huge.write_all(&vec![b'x'; LINE_LIMIT]).unwrap();
    for _ in 0..10 {
        h.dispatch();
    }
    assert!(h.session.commands.is_empty());
    h.session.disconnected.sort_unstable();
    assert_eq!(h.session.disconnected, [1, 2, 3]);
}

#[test]
fn connection_slots_are_bounded_and_reusable() {
    let mut h = Harness::start();
    let clients: Vec<_> = (0..=MAX_PEERS).map(|_| h.connect()).collect();
    h.dispatch();
    h.dispatch();
    assert_eq!(h.session.pids.len(), MAX_PEERS);
    clients[0].shutdown(Shutdown::Both).unwrap();
    h.dispatch();
    let _new = h.connect();
    h.dispatch();
    assert_eq!(h.session.pids.len(), MAX_PEERS + 1);
}

#[test]
fn timer_runs_through_the_final_notice_then_stops() {
    let mut h = Harness::start();
    let peer = h.connect();
    h.dispatch();
    h.session.notice = true;
    peer.shutdown(Shutdown::Both).unwrap();
    h.dispatch();
    assert_eq!(h.session.disconnected, [1]);
    for notice in [true, false] {
        h.session.notice = notice;
        let before = h.session.ticks;
        h.events
            .dispatch(Some(Duration::from_secs(1)), &mut h.session)
            .unwrap();
        assert_eq!(h.session.ticks, before + 1);
        assert_eq!(h.server.peers.borrow().timer.is_some(), notice);
    }
}

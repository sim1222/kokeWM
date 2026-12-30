// SPDX-License-Identifier: GPL-3.0-or-later
//! Agent control turned on and off while the session runs: the public socket, what the
//! agents held, and the notice that outlives them. The fixture's State stands for the
//! runtime's.

use std::ffi::OsStr;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use calloop::EventLoop;
use koke_ipc::{Request, Response};
use koke_time::{Clock as _, MonoTime};
use serde_json::{Value, json};
use tracing::Level;

use super::{AgentEntrance, ClientSockets, agent_control_forced};
use crate::app::State;
use crate::app::agent::Decision;
use crate::app::clock::pinned::Pin;
use crate::app::deferred::AppData;
use crate::config::{CONFIG_FILE, ModContext};
use crate::output::FrameId;
use crate::testkit::fixture::Fixture;
use crate::testkit::log_capture::capture;
use crate::testkit::own_process::{own_dirs, run_alone_with};

struct Session(Fixture);

impl AppData for Session {
    fn state_mut(&mut self) -> &mut State {
        self.0.state_mut()
    }
}

struct Rig {
    events: EventLoop<'static, Session>,
    session: Session,
    sockets: Option<ClientSockets>,
    frame: u64,
}

impl Rig {
    fn new(control: bool) -> Self {
        let events: EventLoop<'static, Session> = EventLoop::try_new().expect("an event loop");
        let sockets = ClientSockets::listen(
            &events.handle(),
            Some("kokewm-test-control"),
            |_: &mut Session, _| unreachable!("no client connects"),
            |_: &mut Session, _: Request| -> Response { unreachable!("no request") },
            AgentEntrance::Public(control),
        )
        .expect("the session listens");
        Self {
            events,
            session: Session(Fixture::new().expect("a fixture")),
            sockets: Some(sockets),
            frame: 0,
        }
    }

    fn state(&mut self) -> &mut State {
        self.session.0.state_mut()
    }

    fn sockets(&mut self) -> &mut ClientSockets {
        self.sockets.as_mut().expect("the session listens")
    }

    fn path(&mut self) -> PathBuf {
        self.sockets().ipc_path().with_added_extension("agent")
    }

    /// What the runtime does once a loop iteration.
    fn follow(&mut self, on: bool) {
        let handle = self.events.handle();
        let state = self.session.0.state_mut();
        let sockets = self.sockets.as_mut().expect("the session listens");
        sockets.follow_agent_control(&handle, on, state);
    }

    fn turn(&mut self) {
        for _ in 0..4 {
            self.events
                .dispatch(Some(Duration::ZERO), &mut self.session)
                .expect("a dispatch");
        }
    }

    /// The timer's next tick.
    fn tick(&mut self) {
        self.events
            .dispatch(Some(Duration::from_secs(1)), &mut self.session)
            .expect("a dispatch");
    }

    fn connect(&mut self) -> UnixStream {
        let stream = UnixStream::connect(self.path()).expect("a connection");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        self.turn();
        stream
    }

    fn send(&mut self, stream: &UnixStream, command: &Value) {
        writeln!(&mut &*stream, "{command}").unwrap();
        self.turn();
    }

    fn ask(&mut self, stream: &UnixStream, command: &Value) -> Value {
        self.send(stream, command);
        reply(stream)
    }

    fn agent(&mut self) -> UnixStream {
        let stream = self.connect();
        let hello = self.ask(&stream, &json!({"id":1,"op":"hello","version":2}));
        assert_eq!(hello["ok"], true, "{hello}");
        stream
    }

    fn show(&mut self) {
        self.frame += 1;
        let frame = FrameId(self.frame);
        for id in self.session.0.output_ids() {
            let state = self.state();
            assert!(!state.agent_panels(id).is_empty());
            state.agent_submitted(id, frame);
            state.agent_shown(id, frame);
        }
    }

    /// Gives `stream` the whole desktop, with the user's consent.
    fn grant(&mut self, stream: &UnixStream) {
        let asked = self.ask(stream, &json!({"id":2,"op":"request","desktop":true}));
        assert_eq!(asked["grants"][0]["state"], "pending", "{asked}");
        self.show();
        let state = self.state();
        state.agent_decide(state.agent_revision(), Decision::Allow);
        self.show();
        assert!(self.state().agent_desktop());
    }
}

fn reply(stream: &UnixStream) -> Value {
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
}

fn alone(test: &str, body: impl FnOnce()) {
    let (_dir, vars) = own_dirs();
    let vars: Vec<(&str, &OsStr)> = vars.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
    run_alone_with(module_path!(), test, &vars, body);
}

fn later(start: MonoTime, ms: u64) -> MonoTime {
    start.checked_add(Duration::from_millis(ms)).unwrap()
}

#[test]
fn only_one_and_zero_override_the_configuration() {
    let forced = |value: Option<&str>| {
        let (forced, log) = capture(|| agent_control_forced(value.map(OsStr::new)));
        (forced, log.at_or_above(Level::WARN).len())
    };
    assert_eq!(forced(None), (None, 0));
    assert_eq!(forced(Some("1")), (Some(true), 0));
    assert_eq!(forced(Some("0")), (Some(false), 0));
    for other in ["", "true", "off", "01"] {
        assert_eq!(forced(Some(other)), (None, 1), "{other:?}");
    }
}

#[test]
fn agents_find_a_socket_only_while_control_is_on() {
    alone("agents_find_a_socket_only_while_control_is_on", || {
        for start in [false, true] {
            let mut rig = Rig::new(start);
            let path = rig.path();
            assert_eq!(path.exists(), start);
            for on in [true, true, false, false, true] {
                rig.follow(on);
                assert_eq!(path.exists(), on);
            }
            let _agent = rig.agent();
            let handle = rig.events.handle();
            rig.sockets.take().unwrap().close(&handle);
            assert!(!path.exists());
        }
    });
}

#[test]
fn turning_control_off_ends_everything_and_says_so_for_three_seconds() {
    alone(
        "turning_control_off_ends_everything_and_says_so_for_three_seconds",
        || {
            let mut rig = Rig::new(true);
            let start = rig.state().clock.now();
            let pin = Pin::at(start);
            let (holder, waiting) = (rig.agent(), rig.agent());
            rig.grant(&holder);
            let asked = rig.ask(
                &waiting,
                &json!({"id":2,"op":"request","desktop":true,"access":"screen"}),
            );
            assert_eq!(asked["ok"], true, "{asked}");
            rig.send(&waiting, &json!({"id":3,"op":"wait","for":"grant"}));

            rig.follow(false);
            assert!(!rig.path().exists());
            let panel = rig.state().agent_panel();
            assert_eq!(
                panel.notice.map(|n| n.text),
                Some("Agent control turned off")
            );
            assert!(panel.active.is_empty() && panel.pending.is_none());
            assert!(!rig.state().agent_desktop());
            for stream in [&holder, &waiting] {
                assert_eq!((&*stream).read(&mut [0; 64]).unwrap(), 0, "a closed stream");
            }

            pin.set(later(start, 2_900));
            rig.tick();
            assert!(rig.state().agent_controls(), "the notice still shows");
            pin.set(later(start, 3_000));
            rig.tick();
            assert!(!rig.state().agent_controls());
            assert_eq!(rig.state().agent_panel().notice, None);

            // The same path serves again, replies that come later included.
            rig.follow(true);
            let again = rig.agent();
            let wait = json!({"id":4,"op":"wait","for":"grant","timeout_ms":100});
            rig.send(&again, &wait);
            pin.set(later(start, 3_100));
            rig.tick();
            rig.turn();
            assert_eq!(reply(&again)["reason"], "timeout");
            rig.grant(&again);
        },
    );
}

#[test]
fn control_turned_on_again_during_the_notice_leaves_no_source_behind() {
    alone(
        "control_turned_on_again_during_the_notice_leaves_no_source_behind",
        || {
            let mut rig = Rig::new(true);
            let holder = rig.agent();
            rig.grant(&holder);
            rig.follow(false);
            assert!(rig.state().agent_controls(), "the notice still shows");
            rig.follow(true);
            let _again = rig.agent();
            rig.follow(false);
            let handle = rig.events.handle();
            rig.sockets.take().unwrap().close(&handle);
            let weak = handle.downgrade();
            drop(handle);
            drop(rig);
            assert!(weak.expired(), "the dropped loop went with its sources");
        },
    );
}

#[test]
fn turning_control_off_without_a_grant_or_request_shows_nothing() {
    alone(
        "turning_control_off_without_a_grant_or_request_shows_nothing",
        || {
            let mut rig = Rig::new(true);
            let agent = rig.agent();
            rig.follow(false);
            assert!(!rig.state().agent_controls());
            assert_eq!((&agent).read(&mut [0; 64]).unwrap(), 0, "a closed stream");
        },
    );
}

#[test]
fn a_socket_that_cannot_listen_is_told_once_and_costs_only_the_agents() {
    alone(
        "a_socket_that_cannot_listen_is_told_once_and_costs_only_the_agents",
        || {
            let run = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
            let ipc = koke_ipc::address::socket_path(
                Some(run.as_os_str()),
                OsStr::new("kokewm-test-control"),
            )
            .unwrap();
            let blocking = ipc.with_added_extension("agent");
            std::fs::write(&blocking, "not a socket").unwrap();
            let (mut rig, log) = capture(|| Rig::new(true));
            assert_eq!(log.at_or_above(Level::WARN).len(), 1, "{log:?}");
            assert!(ipc.exists(), "the session runs");
            let ((), log) = capture(|| {
                rig.follow(true);
                rig.follow(true);
            });
            assert!(log.at_or_above(Level::WARN).is_empty(), "{log:?}");
            assert!(blocking.is_file(), "the file is left alone");

            rig.follow(false);
            std::fs::remove_file(&blocking).unwrap();
            rig.follow(true);
            let _agent = rig.agent();
        },
    );
}

#[test]
fn a_reload_changes_control_and_a_bad_one_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let write = |text: &str| std::fs::write(dir.path().join(CONFIG_FILE), text).unwrap();
    let mut fixture = Fixture::new().unwrap();
    let state = fixture.state_mut();
    write("");
    state.start_config(Some(dir.path().to_owned()), ModContext::Tty);
    assert!(!state.config().agent.control, "off unless asked for");
    write("[agent]\ncontrol = true\n");
    state.reload_config().unwrap();
    assert!(state.config().agent.control);
    for bad in [
        "[agent]\ncontrol = \"yes\"\n",
        "[agent]\ncontrols = false\n",
        "[agent.window]\nunused_minutes = 0",
        "[agent.desktop]\nunused_minutes = 121",
        "[agent.window]\naway_minutes = 481",
        "[agent.desktop]\nlimit_minutes = 1441",
        "[agent.desktop]\nlimit_minutes = -1",
        "[agent.window]\ntypo = 1",
        "[agent]\nwindow = [1, 2, 3]",
    ] {
        write(bad);
        assert!(state.reload_config().is_err(), "{bad}");
        assert!(state.config().agent.control, "{bad}");
    }
    write("[agent]\ncontrol = false\n");
    state.reload_config().unwrap();
    assert!(!state.config().agent.control);
}

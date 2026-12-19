// SPDX-License-Identifier: GPL-3.0-or-later
//! The sockets clients connect to (W11#1): the Wayland display's listening socket, with the
//! timer that resumes accepting after a failed accept, and kokeWM's IPC socket of the same
//! name. With KOKEWM_AGENT_CONTROL=1 a separate listener serves agent connections.
//!
//! - They listen together or not at all ([`ClientSockets::listen`]).
//! - [`ClientSockets::close`] removes every source they put in the loop. Their callbacks hold
//!   the loop's handle, so a source left behind would keep the loop, and every source in it
//!   (the session's signal source too), alive after its owner dropped it.

use std::cell::Cell;
use std::ffi::OsStr;
use std::io;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use koke_ipc::{Request, Response};
use smithay::reexports::wayland_server::{BindError, ListeningSocket};

use super::clients::admit_waiting;
use crate::app::agent_transport::AgentServer;
use crate::app::deferred::AppData;
use crate::app::entry::{LaunchError, LaunchErrorKind};
use crate::app::ipc::IpcServer;

/// How long accepting clients pauses after it failed (e.g. out of fds), instead of spinning
/// on the still-readable socket.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);
/// As in Smithay, leave wayland-0 to clients' implicit fallback.
fn bind_auto_display() -> Result<ListeningSocket, BindError> {
    let runtime = std::env::var_os(koke_ipc::address::RUNTIME_DIR_ENV)
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or(BindError::RuntimeDirNotSet)?;
    for n in 1..=32 {
        let name = format!("wayland-{n}");
        let path = runtime.join(&name);
        // wayland-server can truncate a pre-existing lock file and unlink an
        // unlocked socket. Neither belongs to us in a shared runtime directory.
        if occupied(&path)? || occupied(&path.with_extension("lock"))? {
            continue;
        }
        match ListeningSocket::bind(&name) {
            Err(BindError::AlreadyInUse) => continue,
            result => return result,
        }
    }
    Err(BindError::AlreadyInUse)
}

fn occupied(path: &Path) -> Result<bool, BindError> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(BindError::Io(e)),
    }
}

/// The Wayland display's listening socket and the IPC socket of its name, listening in one
/// loop.
#[derive(Debug)]
pub(crate) struct ClientSockets {
    name: String,
    accepting: Rc<Accepting>,
    ipc: IpcServer,
    agents: Option<AgentServer>,
}

/// The loop's registrations of the listening socket's source and of the timer that resumes
/// it after a failed accept, until the timer fires (shared with the source's callback, which
/// sets the timer), for the close to remove.
#[derive(Debug, Default)]
struct Accepting {
    listener: Cell<Option<RegistrationToken>>,
    resume: Cell<Option<RegistrationToken>>,
}

impl ClientSockets {
    /// Listens on `name` (in `XDG_RUNTIME_DIR`), or on the first free `wayland-N`, giving
    /// `admit` each client that connects, [`super::clients::ACCEPTS_PER_WAKE`] (32) at most a
    /// wake (the next wake admits the next ones); a failed accept pauses accepting for
    /// [`ACCEPT_BACKOFF`]. Then listens on the IPC socket of that name, whose requests
    /// `answer` answers.
    pub(crate) fn listen<D: AppData + 'static>(
        handle: &LoopHandle<'static, D>,
        name: Option<&str>,
        mut admit: impl FnMut(&mut D, UnixStream) + 'static,
        answer: impl Fn(&mut D, Request) -> Response + Copy + 'static,
    ) -> Result<Self, LaunchError> {
        let socket = match name {
            Some(name) => ListeningSocket::bind(name),
            None => bind_auto_display(),
        }
        .map_err(bind_error)?;
        let name = socket
            .socket_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let accepting = Rc::new(Accepting::default());
        let paused = Rc::clone(&accepting);
        let loop_handle = handle.clone();
        let listener = handle
            .insert_source(
                Generic::new(socket, Interest::READ, Mode::Level),
                move |_, socket, data| {
                    let admitted = admit_waiting(socket, |stream| admit(data, stream));
                    if let Err(e) = admitted {
                        tracing::warn!(%e, "cannot accept clients; pausing");
                        paused.resume_later(&loop_handle);
                        return Ok(PostAction::Disable);
                    }
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| LaunchErrorKind::EventLoop(e.error))?;
        accepting.listener.set(Some(listener));
        let ipc = IpcServer::listen(
            std::env::var_os(koke_ipc::address::RUNTIME_DIR_ENV).as_deref(),
            OsStr::new(&name),
            rustix::process::getuid(),
            handle,
            answer,
        )
        .map_err(|e| {
            // Both or neither: the Wayland listener's callback holds the loop's handle.
            handle.remove(listener);
            LaunchErrorKind::Ipc(e)
        })?;
        let agents = if std::env::var_os("KOKEWM_AGENT_CONTROL").as_deref() == Some(OsStr::new("1"))
        {
            match AgentServer::listen(handle, ipc.path()) {
                Ok(server) => Some(server),
                Err(e) => {
                    ipc.close(handle);
                    handle.remove(listener);
                    return Err(LaunchErrorKind::Ipc(e).into());
                }
            }
        } else {
            None
        };
        Ok(Self {
            name,
            accepting,
            ipc,
            agents,
        })
    }

    /// The Wayland display's name.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// The IPC socket's path.
    pub(crate) fn ipc_path(&self) -> &Path {
        self.ipc.path()
    }

    /// Stops listening (at exit): the IPC socket goes before the Wayland listener, which
    /// holds the Wayland socket's lock (`<name>.lock`): until the IPC socket is removed, the
    /// lock keeps another kokeWM of the same name from binding at its path.
    pub(crate) fn close<D>(self, handle: &LoopHandle<'static, D>) {
        if let Some(agents) = self.agents {
            agents.close(handle);
        }
        self.ipc.close(handle);
        if let Some(token) = self.accepting.listener.take() {
            handle.remove(token);
        }
        if let Some(token) = self.accepting.resume.take() {
            handle.remove(token);
        }
    }

    /// Pauses accepting as a failed accept does. Tests only.
    #[cfg(test)]
    pub(crate) fn pause_accepting<D: 'static>(&self, handle: &LoopHandle<'static, D>) {
        self.accepting.resume_later(handle);
    }
}

impl Accepting {
    /// Enables the listening socket's source again after [`ACCEPT_BACKOFF`].
    fn resume_later<D: 'static>(self: &Rc<Self>, handle: &LoopHandle<'static, D>) {
        let Some(token) = self.listener.get() else {
            return;
        };
        let resume = handle.clone();
        let accepting = Rc::downgrade(self);
        let timer = handle.insert_source(Timer::from_duration(ACCEPT_BACKOFF), move |_, _, _| {
            // The timer goes as it fires: the close must not remove its registration, whose
            // slot the loop may give to another source by then.
            if let Some(accepting) = accepting.upgrade() {
                accepting.resume.set(None);
            }
            if let Err(e) = resume.enable(&token) {
                tracing::error!(%e, "cannot accept clients any more");
            }
            TimeoutAction::Drop
        });
        match timer {
            Ok(timer) => self.resume.set(Some(timer)),
            Err(e) => tracing::error!(error = %e.error, "cannot accept clients any more"),
        }
    }
}

fn bind_error(e: BindError) -> LaunchError {
    LaunchErrorKind::Io(io::Error::other(e)).into()
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::PathBuf;

    use calloop::EventLoop;
    use calloop::signals::Signals;
    use koke_ipc::{Request, Response};
    use nix::sys::signal::{Signal, raise};
    use tracing::Level;

    use super::ClientSockets;
    use crate::app::State;
    use crate::app::deferred::AppData;
    use crate::app::stop::{SIGNALS, SessionSignals, SessionStop};
    use crate::testkit::log_capture::capture;
    use crate::testkit::own_process::{alone_now, own_dirs, run_alone_with};

    /// The display the tests listen on.
    const NAME: &str = "kokewm-test-sockets";

    /// Loop data of a loop never dispatched: the tests only put sources in it and drop it.
    struct Undispatched;

    impl AppData for Undispatched {
        fn state_mut(&mut self) -> &mut State {
            unreachable!("the loop is never dispatched")
        }
    }

    fn stop_of(_: &mut Undispatched) -> &mut SessionStop {
        unreachable!("the loop is never dispatched")
    }

    fn listen(
        handle: &calloop::LoopHandle<'static, Undispatched>,
        name: Option<&str>,
    ) -> Result<ClientSockets, crate::app::entry::LaunchError> {
        ClientSockets::listen(
            handle,
            name,
            |_: &mut Undispatched, _| unreachable!("the loop is never dispatched"),
            |_: &mut Undispatched, _: Request| -> Response {
                unreachable!("the loop is never dispatched")
            },
        )
    }

    /// The test's runtime directory (its own: `own_dirs`).
    fn runtime_dir() -> PathBuf {
        assert!(alone_now(), "only a test run alone has its own directories");
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("the test's runtime directory"))
    }

    #[test]
    fn agent_listener_requires_explicit_opt_in_and_closes_with_ipc() {
        for enabled in ["0", "true", "1"] {
            let (_dir, vars) = own_dirs();
            let mut vars: Vec<(&str, &OsStr)> =
                vars.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
            vars.push(("KOKEWM_AGENT_CONTROL", OsStr::new(enabled)));
            run_alone_with(
                module_path!(),
                "agent_listener_requires_explicit_opt_in_and_closes_with_ipc",
                &vars,
                || {
                    let event_loop = EventLoop::try_new().unwrap();
                    let handle = event_loop.handle();
                    let sockets = listen(&handle, Some(NAME)).unwrap();
                    let path = sockets.ipc_path().with_added_extension("agent");
                    assert_eq!(
                        path.exists(),
                        std::env::var("KOKEWM_AGENT_CONTROL").unwrap() == "1"
                    );
                    sockets.close(&handle);
                    assert!(!path.exists());
                },
            );
            if alone_now() {
                break;
            }
        }
    }

    #[test]
    fn automatic_displays_use_free_wayland_names_and_matching_ipc_sockets() {
        let (_dir, vars) = own_dirs();
        let vars: Vec<(&str, &OsStr)> = vars.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
        run_alone_with(
            module_path!(),
            "automatic_displays_use_free_wayland_names_and_matching_ipc_sockets",
            &vars,
            || {
                let run = runtime_dir();
                let event_loop = EventLoop::try_new().expect("an event loop");
                let handle = event_loop.handle();
                let first = listen(&handle, None).unwrap();
                assert_eq!(first.name(), "wayland-1");
                let second = listen(&handle, None).unwrap();
                assert_eq!(second.name(), "wayland-2");
                assert_eq!(second.ipc_path(), run.join("kokewm-wayland-2.sock"));
                for name in ["wayland-1", "wayland-2", "kokewm-wayland-2.sock"] {
                    std::os::unix::net::UnixStream::connect(run.join(name)).unwrap();
                }
                second.close(&handle);
                first.close(&handle);
                let custom = listen(&handle, Some("kokewm-0")).unwrap();
                assert_eq!(custom.name(), "kokewm-0");
                custom.close(&handle);
            },
        );
    }

    #[test]
    fn automatic_displays_leave_existing_paths_without_wayland_locks_alone() {
        let (_dir, vars) = own_dirs();
        let vars: Vec<(&str, &OsStr)> = vars.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
        run_alone_with(
            module_path!(),
            "automatic_displays_leave_existing_paths_without_wayland_locks_alone",
            &vars,
            || {
                let run = runtime_dir();
                let host = std::os::unix::net::UnixListener::bind(run.join("wayland-1")).unwrap();
                std::fs::write(run.join("wayland-2.lock"), b"reserved").unwrap();
                let event_loop = EventLoop::try_new().expect("an event loop");
                let handle = event_loop.handle();
                let sockets = listen(&handle, None).unwrap();
                assert_eq!(sockets.name(), "wayland-3");
                sockets.close(&handle);
                assert_eq!(
                    std::fs::read(run.join("wayland-2.lock")).unwrap(),
                    b"reserved"
                );
                host.set_nonblocking(true).unwrap();
                let _client =
                    std::os::unix::net::UnixStream::connect(run.join("wayland-1")).unwrap();
                host.accept()
                    .expect("the original socket is still reachable");
            },
        );
    }

    /// W11#1 (J-12162): the Wayland socket listens and the IPC socket of its name cannot (a
    /// file that is not a socket holds its path). The listen fails having taken its Wayland
    /// listener out of the loop, whose callback holds the loop's handle: the loop dropped
    /// after the failed start goes with every source in it, and the session's signal source
    /// logs the SIGHUP pending then (a logout during a failing start). Run alone: its own
    /// runtime directory, its thread's signal mask.
    #[test]
    fn a_failed_ipc_bind_leaves_no_wayland_listener_behind() {
        let (_dir, vars) = own_dirs();
        let vars: Vec<(&str, &OsStr)> = vars.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
        run_alone_with(
            module_path!(),
            "a_failed_ipc_bind_leaves_no_wayland_listener_behind",
            &vars,
            || {
                let run = runtime_dir();
                let blocking =
                    koke_ipc::address::socket_path(Some(run.as_os_str()), OsStr::new(NAME))
                        .expect("the IPC socket's path");
                std::fs::write(&blocking, "not a socket").expect("a file at the IPC path");
                let event_loop: EventLoop<'static, Undispatched> =
                    EventLoop::try_new().expect("an event loop");
                let handle = event_loop.handle();
                let signals = Signals::new(&SIGNALS).expect("a signal source");
                SessionStop::insert_sources(
                    &handle,
                    SessionSignals::new(signals),
                    None,
                    stop_of,
                    |_| unreachable!("the loop is never dispatched"),
                )
                .expect("the signal source");

                let failed = listen(&handle, Some(NAME));

                let e = failed.expect_err("the IPC socket cannot listen over a file");
                assert!(blocking.exists(), "the premise: the file stays ({e})");
                assert!(!run.join(NAME).exists(), "the Wayland socket is gone");
                let weak = handle.downgrade();
                drop(handle);
                raise(Signal::SIGHUP).expect("SIGHUP is raised on this thread");
                let ((), log) = capture(|| drop(event_loop));
                assert!(weak.expired(), "the dropped loop went with its sources");
                let lines = log.lines("a stop signal came as the session ended; the exit goes on");
                let [line] = lines[..] else {
                    panic!("one line for the pending SIGHUP, not {lines:?}");
                };
                assert_eq!(line.level, Level::INFO);
                assert_eq!(line.field("signal"), Some("SIGHUP"));
            },
        );
    }

    /// Loop data that counts the clients the Wayland socket admitted.
    #[derive(Default)]
    struct Admitting {
        admitted: usize,
    }

    impl AppData for Admitting {
        fn state_mut(&mut self) -> &mut State {
            unreachable!("only the Wayland socket's source is dispatched")
        }
    }

    /// The listening socket's callback (moved into `ClientSockets` by W11#1) admits a client
    /// that connected, then the close goes with every source. Run alone: its own runtime
    /// directory.
    #[test]
    fn a_client_that_connects_is_admitted() {
        let (_dir, vars) = own_dirs();
        let vars: Vec<(&str, &OsStr)> = vars.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
        run_alone_with(
            module_path!(),
            "a_client_that_connects_is_admitted",
            &vars,
            || {
                let run = runtime_dir();
                let mut event_loop: EventLoop<'static, Admitting> =
                    EventLoop::try_new().expect("an event loop");
                let handle = event_loop.handle();
                let sockets = ClientSockets::listen(
                    &handle,
                    Some(NAME),
                    |data: &mut Admitting, _| data.admitted += 1,
                    |_: &mut Admitting, _: Request| -> Response {
                        unreachable!("no IPC connection")
                    },
                )
                .expect("both sockets listen");
                let _client = std::os::unix::net::UnixStream::connect(run.join(NAME))
                    .expect("a connection to the Wayland socket");
                let mut data = Admitting::default();

                event_loop
                    .dispatch(Some(std::time::Duration::ZERO), &mut data)
                    .expect("a dispatch");

                assert_eq!(data.admitted, 1, "the waiting connection is admitted");
                sockets.close(&handle);
                let weak = handle.downgrade();
                drop(handle);
                drop(event_loop);
                assert!(weak.expired(), "the dropped loop went with its sources");
            },
        );
    }

    /// W11#1 (T2): the sockets' close takes the timer that resumes accepting after a failed
    /// accept, which holds the loop's handle, though it has not fired: the loop dropped after
    /// the close goes with every source in it. Run alone: its own runtime directory.
    #[test]
    fn a_closed_listener_takes_its_resume_timer() {
        let (_dir, vars) = own_dirs();
        let vars: Vec<(&str, &OsStr)> = vars.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
        run_alone_with(
            module_path!(),
            "a_closed_listener_takes_its_resume_timer",
            &vars,
            || {
                let run = runtime_dir();
                let event_loop: EventLoop<'static, Undispatched> =
                    EventLoop::try_new().expect("an event loop");
                let handle = event_loop.handle();
                let sockets = listen(&handle, Some(NAME)).expect("both sockets listen");
                sockets.pause_accepting(&handle);

                sockets.close(&handle);

                assert!(!run.join(NAME).exists(), "the Wayland socket is gone");
                let weak = handle.downgrade();
                drop(handle);
                drop(event_loop);
                assert!(weak.expired(), "the dropped loop went with its sources");
            },
        );
    }
}

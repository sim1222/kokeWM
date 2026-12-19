// SPDX-License-Identifier: GPL-3.0-or-later
//! kokeWM's IPC server (m2-plan 3.38, 4.9): the Unix socket that kokectl talks to in JSON
//! lines (`koke-ipc`), at `$XDG_RUNTIME_DIR/kokewm-<WAYLAND_DISPLAY>.sock`.
//!
//! - There is no socket without a runtime directory (no fallback to `/run/user/<uid>`). A
//!   socket left by a kokeWM that ended without removing it is taken over; one that still
//!   listens (even with its backlog full, as a kokeWM whose loop is stuck), or a file that
//!   is no socket, is left alone and fails the start.
//! - Only the user kokeWM runs as may connect (`SO_PEERCRED`); another user's connection is
//!   closed unanswered.
//! - Each connection is answered in order, through `answer` (the product's is [`answer`]:
//!   from the compositor state, and through the loop data, an [`IpcTarget`], for what
//!   acts); one that does not read its answers is cut off at
//!   [`OUTPUT_CAP`], one that sends a line over [`MAX_LINE`] is answered so and closed.
//! - A connection that subscribes (m6-plan 3 の 42, 4.7) becomes a stream of events: the
//!   state's [`Subscriptions`] write it, and its client is never cut off for not reading (its
//!   stream lags instead). Once a loop iteration the backend calls [`publish_events`], which
//!   observes the state of the kinds subscribed to and hands it to the subscriptions. A
//!   subscriber is dropped when its client hangs up or a write to it fails.
//! - The listening socket and the connections are edge-triggered calloop sources. One
//!   wake-up accepts, or answers and reads, within a budget ([`ACCEPT_BUDGET`],
//!   [`CONNECTION_BUDGET`]), and writes until the socket would block; a source with work
//!   left goes on in the next iteration of the loop, after the other sources, so that no
//!   client holds the loop. Dropping the listening source (at exit) removes the socket,
//!   unless another socket replaced it.

mod answer;
// What a backend hands `effects status` of each output's blur (`IpcTarget::blur_status`).
pub(crate) mod blur_status;
mod connection;
// What `debug ui` reads of the decorations (`IpcTarget::decorations`).
pub(crate) mod decorations;
mod observe;
mod observed;
// kokectl's toplevel and workspace commands (m6-plan I4), which the policy's L2 drives too.
pub(crate) mod shaders;
pub(crate) mod shell;
mod subscriptions;
#[cfg(test)]
mod tests;

use std::ffi::OsStr;
use std::fs;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use koke_ipc::address::AddressError;
use koke_ipc::event::EventKind;
use koke_ipc::{MAX_LINE, Request, Response};
use rustix::io::Errno;
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use rustix::process::Uid;

pub(crate) use answer::{IpcTarget, answer};
use connection::{Budget, Connection, Handler, Status};
pub(crate) use subscriptions::Subscriptions;
use subscriptions::{ConnectionKey, Flushed};

use crate::app::deferred::AppData;
use crate::app::shell::heads::served::ShowsHeads;

/// The answers a connection may hold for a client that does not read them before it is cut
/// off (the kernel's socket buffer holds more).
const OUTPUT_CAP: usize = 1 << 20;
/// What one wake-up of a connection does at most before the loop's other sources have their
/// turn: the requests it answers, and the bytes it reads (lines of white space are read and
/// not answered).
const CONNECTION_BUDGET: Budget = Budget {
    requests: 32,
    bytes: 64 << 10,
};
/// The connections one wake-up of the listening socket accepts at most.
const ACCEPT_BUDGET: usize = 16;

/// The IPC socket could not be set up.
#[derive(Debug, thiserror::Error)]
pub(crate) enum IpcSetupError {
    /// The runtime directory is missing (or not absolute), or the display has no name.
    #[error("cannot place the IPC socket: {0}")]
    Address(#[from] AddressError),
    /// Another kokeWM listens on the socket.
    #[error("another kokeWM listens on the IPC socket {}", .0.display())]
    InUse(PathBuf),
    /// Something that is no socket is where the socket goes.
    #[error("{} is in the way of the IPC socket and is no socket", .0.display())]
    NotASocket(PathBuf),
    /// The socket cannot be created (no such directory, a path too long).
    #[error("cannot listen on the IPC socket {}: {source}", path.display())]
    Bind {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    /// The event loop does not take the socket.
    #[error("cannot add the IPC socket to the event loop: {0}")]
    EventLoop(calloop::Error),
}

/// The listening IPC socket, a source of the event loop.
#[derive(Debug)]
pub(crate) struct IpcServer {
    path: PathBuf,
    token: RegistrationToken,
}

impl IpcServer {
    /// Listens on the socket of the Wayland display `display` in `runtime_dir`
    /// (`XDG_RUNTIME_DIR`), accepting the connections of user `uid` only, and answers each
    /// request of a connection with `answer`; a subscription goes to the state's
    /// [`Subscriptions`].
    pub(crate) fn listen<D: AppData + 'static>(
        runtime_dir: Option<&OsStr>,
        display: &OsStr,
        uid: Uid,
        handle: &LoopHandle<'static, D>,
        answer: impl Fn(&mut D, Request) -> Response + Copy + 'static,
    ) -> Result<Self, IpcSetupError> {
        let path = koke_ipc::address::socket_path(runtime_dir, display)?;
        let listening = bind(&path)?;
        let connections = handle.clone();
        let token = handle
            .insert_source(
                Generic::new(listening, Interest::READ, Mode::Edge),
                move |_, listening, _| {
                    for _ in 0..ACCEPT_BUDGET {
                        match listening.accept() {
                            Ok(stream) => admit(stream, uid, &connections, answer),
                            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                                return Ok(PostAction::Continue);
                            }
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    ErrorKind::Interrupted | ErrorKind::ConnectionAborted
                                ) => {}
                            // The rest of the backlog waits for the next connection.
                            Err(e) => {
                                tracing::warn!(%e, "cannot accept an IPC connection");
                                return Ok(PostAction::Continue);
                            }
                        }
                    }
                    // Registering the socket again wakes it (EPOLL_CTL_MOD) if connections
                    // are left: the next iteration accepts them.
                    Ok(PostAction::Reregister)
                },
            )
            .map_err(|e| IpcSetupError::EventLoop(e.error))?;
        Ok(Self { path, token })
    }

    /// The socket's path.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Stops listening and removes the socket (at exit). The connections still open are
    /// served until they close or the loop ends.
    pub(crate) fn close<D>(self, handle: &LoopHandle<'static, D>) {
        handle.remove(self.token);
    }
}

/// The listening socket, which removes its path when dropped, unless another socket
/// replaced it there.
#[derive(Debug)]
pub(super) struct Listening {
    listener: UnixListener,
    path: PathBuf,
    /// The socket file's device and inode, which tell it from one that replaced it.
    dev: u64,
    ino: u64,
}

impl Listening {
    pub(super) fn accept(&self) -> io::Result<UnixStream> {
        self.listener.accept().map(|(stream, _)| stream)
    }
}

impl AsFd for Listening {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.listener.as_fd()
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        let ours = fs::symlink_metadata(&self.path)
            .is_ok_and(|meta| meta.dev() == self.dev && meta.ino() == self.ino);
        if !ours {
            tracing::debug!(
                path = %self.path.display(),
                "not removing an IPC socket that replaced ours"
            );
            return;
        }
        if let Err(e) = fs::remove_file(&self.path) {
            tracing::warn!(%e, path = %self.path.display(), "cannot remove the IPC socket");
        }
    }
}

/// A non-blocking socket listening at `path`, which takes over a socket nobody listens on
/// any more (left by a kokeWM that ended without removing it).
pub(super) fn bind(path: &Path) -> Result<Listening, IpcSetupError> {
    let bind_error = |source| IpcSetupError::Bind {
        path: path.into(),
        source,
    };
    let listener = match UnixListener::bind(path) {
        Err(e) if e.kind() == ErrorKind::AddrInUse => {
            remove_stale(path)?;
            UnixListener::bind(path)
        }
        bound => bound,
    }
    .map_err(bind_error)?;
    let file = fs::symlink_metadata(path).map_err(bind_error)?;
    let listening = Listening {
        listener,
        path: path.into(),
        dev: file.dev(),
        ino: file.ino(),
    };
    listening
        .listener
        .set_nonblocking(true)
        .map_err(bind_error)?;
    Ok(listening)
}

/// Removes the socket at `path` if nobody listens on it. The probe does not wait: a live
/// socket whose backlog is full (a kokeWM whose loop is stuck) refuses it at once with
/// `EAGAIN`, and is in use.
fn remove_stale(path: &Path) -> Result<(), IpcSetupError> {
    let bind_error = |source| IpcSetupError::Bind {
        path: path.into(),
        source,
    };
    if !fs::symlink_metadata(path)
        .map_err(bind_error)?
        .file_type()
        .is_socket()
    {
        return Err(IpcSetupError::NotASocket(path.into()));
    }
    let probe = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )
    .map_err(|e| bind_error(e.into()))?;
    let address = SocketAddrUnix::new(path).map_err(|e| bind_error(e.into()))?;
    match rustix::net::connect(&probe, &address) {
        Ok(()) | Err(Errno::AGAIN) => Err(IpcSetupError::InUse(path.into())),
        Err(Errno::CONNREFUSED) => {
            tracing::info!(path = %path.display(), "taking over a stale IPC socket");
            fs::remove_file(path).map_err(bind_error)
        }
        Err(e) => Err(bind_error(e.into())),
    }
}

/// Serves `stream` if its peer is user `uid`, and closes it otherwise.
fn admit<D: AppData + 'static>(
    stream: UnixStream,
    uid: Uid,
    handle: &LoopHandle<'static, D>,
    answer: impl Fn(&mut D, Request) -> Response + Copy + 'static,
) {
    match rustix::net::sockopt::socket_peercred(&stream) {
        Ok(peer) if peer.uid == uid => {}
        Ok(peer) => {
            tracing::warn!(
                uid = peer.uid.as_raw(),
                "refused an IPC connection of another user"
            );
            return;
        }
        Err(e) => {
            tracing::warn!(%e, "cannot tell the user of an IPC connection; refused");
            return;
        }
    }
    if let Err(e) = stream.set_nonblocking(true) {
        tracing::warn!(%e, "cannot serve an IPC connection");
        return;
    }
    let key = ConnectionKey::next();
    let mut connection = Connection::new(MAX_LINE, OUTPUT_CAP, CONNECTION_BUDGET);
    let inserted = handle.insert_source(
        Generic::new(stream, Interest::BOTH, Mode::Edge),
        move |_, stream, data| {
            let mut peer = Peer {
                data: &mut *data,
                key,
                stream,
                answer,
            };
            let mut status = connection.serve(stream, &mut peer);
            let subscriptions = &mut data.state_mut().ipc_events;
            if connection.streams()
                && status != Status::Closed
                && subscriptions.flush(key) == Flushed::Gone
            {
                status = Status::Closed;
            }
            if status == Status::Closed {
                subscriptions.unsubscribe(key);
            }
            Ok(match status {
                Status::Open => PostAction::Continue,
                // Registering the socket again wakes it (EPOLL_CTL_MOD) if it can be read or
                // written: the next iteration serves the rest.
                Status::Busy => PostAction::Reregister,
                Status::Closed => PostAction::Remove,
            })
        },
    );
    if let Err(e) = inserted {
        tracing::warn!(error = %e.error, "cannot serve an IPC connection");
    }
}

/// What one connection's requests are answered with: `answer`, and the state's
/// subscriptions.
struct Peer<'a, D, A> {
    data: &'a mut D,
    key: ConnectionKey,
    stream: &'a UnixStream,
    answer: A,
}

impl<D: AppData, A: Fn(&mut D, Request) -> Response> Handler for Peer<'_, D, A> {
    fn answer(&mut self, request: Request) -> Response {
        (self.answer)(self.data, request)
    }

    fn subscribe(&mut self, kinds: &[EventKind]) -> Result<(), Response> {
        self.data
            .state_mut()
            .ipc_events
            .subscribe(self.key, kinds, self.stream)
            .map_err(|refused| {
                tracing::info!(%refused, "an IPC subscription was refused");
                refused.answer()
            })
    }
}

/// Tells the subscribers what changed in `app` (once a loop iteration, after
/// `State::refresh_published`): observes the state of the kinds they picked and hands it to
/// the [`Subscriptions`], which send the events, the snapshots due, and write each
/// subscriber until its socket would block. Nothing is observed while nobody subscribes.
pub(crate) fn publish_events<A: IpcTarget + ShowsHeads>(app: &mut A) {
    let wanted = app.state_mut().ipc_events.wanted();
    if wanted.is_empty() {
        return;
    }
    let now = observe::observe(app, &wanted);
    app.state_mut().ipc_events.publish(now);
}

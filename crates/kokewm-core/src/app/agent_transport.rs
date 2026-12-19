// SPDX-License-Identifier: GPL-3.0-or-later
//! Each agent's authority lives only as long as its dedicated socket connection.

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use koke_ipc::LineCodec;
use rustix::event::{PollFd, PollFlags, Timespec};
use serde_json::Value;

use super::deferred::AppData;
use super::ipc::{self, IpcSetupError};

const MAX_PEERS: usize = 16;
const LINE_LIMIT: usize = 16 * 1024;
const COMMANDS_PER_WAKE: usize = 16;
const TICK: Duration = Duration::from_millis(200);

pub(super) trait Endpoint {
    fn connect(&mut self, pid: u32) -> Option<u64>;
    fn command(&mut self, peer: u64, request: Value) -> Value;
    fn disconnect(&mut self, peer: u64);
    /// Whether notices still need ticking even if the last peer has gone.
    fn tick(&mut self) -> bool;
}

impl<D: AppData> Endpoint for D {
    fn connect(&mut self, pid: u32) -> Option<u64> {
        self.state_mut().agent_connect(pid)
    }

    fn command(&mut self, peer: u64, request: Value) -> Value {
        self.state_mut().agent_command(peer, request)
    }

    fn disconnect(&mut self, peer: u64) {
        self.state_mut().agent_disconnect(peer);
    }

    fn tick(&mut self) -> bool {
        let state = self.state_mut();
        state.agent_tick();
        state.agent_controls()
    }
}

#[derive(Debug, Default)]
struct Peers {
    sources: HashMap<u64, RegistrationToken>,
    timer: Option<RegistrationToken>,
}

#[derive(Debug)]
pub(super) struct AgentServer {
    listener: RegistrationToken,
    peers: Rc<RefCell<Peers>>,
}

impl AgentServer {
    pub(super) fn listen<D: Endpoint + 'static>(
        handle: &LoopHandle<'static, D>,
        ipc_path: &Path,
    ) -> Result<Self, IpcSetupError> {
        let socket = ipc::bind(&ipc_path.with_added_extension("agent"))?;
        let peers = Rc::new(RefCell::new(Peers::default()));
        let connections = peers.clone();
        let weak = handle.downgrade();
        let listener = handle
            .insert_source(
                Generic::new(socket, Interest::READ, Mode::Edge),
                move |_, socket, data| {
                    let Some(handle) = weak.upgrade() else {
                        return Ok(PostAction::Remove);
                    };
                    for _ in 0..MAX_PEERS {
                        match socket.accept() {
                            Ok(stream) => admit(stream, &handle, &connections, data),
                            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                                return Ok(PostAction::Continue);
                            }
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    ErrorKind::Interrupted | ErrorKind::ConnectionAborted
                                ) => {}
                            Err(e) => {
                                tracing::warn!(%e, "cannot accept an agent connection");
                                return Ok(PostAction::Continue);
                            }
                        }
                    }
                    Ok(PostAction::Reregister)
                },
            )
            .map_err(|e| IpcSetupError::EventLoop(e.error))?;
        Ok(Self { listener, peers })
    }

    /// Remove all registrations when the compositor exits.
    pub(super) fn close<D>(self, handle: &LoopHandle<'static, D>) {
        handle.remove(self.listener);
        let mut peers = self.peers.borrow_mut();
        if let Some(timer) = peers.timer.take() {
            handle.remove(timer);
        }
        for (_, token) in peers.sources.drain() {
            handle.remove(token);
        }
    }
}

fn ensure_timer<D: Endpoint + 'static>(
    handle: &LoopHandle<'static, D>,
    peers: &Rc<RefCell<Peers>>,
) -> Result<(), calloop::Error> {
    if peers.borrow().timer.is_some() {
        return Ok(());
    }
    let ticking = peers.clone();
    let timer = handle
        .insert_source(Timer::from_duration(TICK), move |_, _, data| {
            if data.tick() || !ticking.borrow().sources.is_empty() {
                TimeoutAction::ToDuration(TICK)
            } else {
                ticking.borrow_mut().timer = None;
                TimeoutAction::Drop
            }
        })
        .map_err(|e| e.error)?;
    peers.borrow_mut().timer = Some(timer);
    Ok(())
}

fn admit<D: Endpoint + 'static>(
    stream: UnixStream,
    handle: &LoopHandle<'static, D>,
    peers: &Rc<RefCell<Peers>>,
    data: &mut D,
) {
    if peers.borrow().sources.len() >= MAX_PEERS {
        return;
    }
    let Ok(cred) = rustix::net::sockopt::socket_peercred(&stream) else {
        return;
    };
    if cred.uid != rustix::process::getuid() || stream.set_nonblocking(true).is_err() {
        return;
    }
    if let Err(e) = ensure_timer(handle, peers) {
        tracing::warn!(%e, "cannot start agent expiry timer");
        return;
    }
    let Some(peer) = data.connect(cred.pid.as_raw_pid() as u32) else {
        return;
    };
    let connected = peers.clone();
    let mut lines = LineCodec::new(LINE_LIMIT - 1);
    let source = handle.insert_source(
        Generic::new(stream, Interest::BOTH, Mode::Edge),
        move |_, stream, data| {
            if let Some(action) =
                exchange(stream, &mut lines, |request| data.command(peer, request))
            {
                return Ok(action);
            }
            let _ = stream.shutdown(Shutdown::Both);
            connected.borrow_mut().sources.remove(&peer);
            data.disconnect(peer);
            Ok(PostAction::Remove)
        },
    );
    match source {
        Ok(token) => {
            peers.borrow_mut().sources.insert(peer, token);
        }
        Err(e) => {
            data.disconnect(peer);
            tracing::warn!(error = %e.error, "cannot watch an agent connection");
        }
    }
}

/// Stop on EOF even when requests remain in the kernel or the decoder. A client that
/// cannot take a reply immediately loses the connection instead of queuing more input.
fn exchange(
    mut stream: &UnixStream,
    lines: &mut LineCodec,
    mut command: impl FnMut(Value) -> Value,
) -> Option<PostAction> {
    let mut remaining = COMMANDS_PER_WAKE;
    let mut budget = LINE_LIMIT;
    let mut buf = [0; 4096];
    loop {
        while remaining > 0 {
            let Some(request) = lines.next_value().ok()? else {
                break;
            };
            let mut poll = [PollFd::new(stream, PollFlags::RDHUP)];
            if rustix::event::poll(&mut poll, Some(&Timespec::default())).ok()? != 0 {
                return None;
            }
            let reply = lines.encode(&command(request)).ok()?;
            stream.write_all(&reply).ok()?;
            remaining -= 1;
        }
        if remaining == 0 || budget == 0 {
            // An edge on writability wakes buffered lines even when no unread bytes remain.
            return Some(PostAction::Reregister);
        }
        let room = budget.min(buf.len());
        match stream.read(&mut buf[..room]) {
            Ok(0) => return None,
            Ok(n) => {
                budget -= n;
                lines.push(&buf[..n]);
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Some(PostAction::Continue),
            Err(_) => return None,
        }
    }
}

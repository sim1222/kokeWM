// SPDX-License-Identifier: GPL-3.0-or-later
//! The process `agent open` leaves behind. It holds one connection to kokeWM, and with it the
//! grants, and carries out what later kokectl processes send to its socket, one at a time in
//! the order received. A wait holds up none of the others: it is answered when it is over.
//! Closing the handle overtakes everything: it cuts the connection at once.
//!
//! The broker ends, and its socket goes, when the handle is closed, when no grant is left or
//! when kokeWM's connection ends. It never asks for a grant again that ended. Why no grant is
//! left it writes down for the commands that come later (see [`last_words`]).

#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::fs::Permissions;
use std::io::{BufReader, ErrorKind, Read as _, Write as _};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, ensure};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use koke_ipc::{LineCodec, Value};

use super::connection::{
    CallError, Connection, IMAGE_FD, MAX_REPLY, MAX_REQUEST, object, read_message,
};
use super::end_reason;
use super::endpoint::Endpoint;
use super::last_words;
use super::private_dir::PrivateDir;
use super::sealed;
use crate::now;

/// How often the broker looks at its grants, and how often while a command waits for them.
const POLL: Duration = Duration::from_millis(500);
const WAITING_POLL: Duration = Duration::from_millis(100);
/// How long a request that kokeWM is too busy for is tried again.
const BUSY_LIMIT: Duration = Duration::from_secs(60);
/// How long a client may take to write its one line.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
/// How long kokeWM may take for an observation.
const OBSERVE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a window may have to be quiet, in milliseconds, as kokeWM limits it.
const QUIET: std::ops::RangeInclusive<u64> = 200..=5_000;
/// How many commands may be queued, and how many may wait.
const QUEUE: usize = 32;
const MAX_PICTURE: usize = 16 << 20;
/// A drag's moves between its ends, and the time between them.
const DRAG_STEPS: u32 = 10;
const DRAG_PACE: Duration = Duration::from_millis(16);

/// One request to make: its access, and the whole request.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Wanted {
    pub(crate) access: &'static str,
    pub(crate) request: Value,
}

/// A command and where its answer goes.
struct Job {
    request: Value,
    client: UnixStream,
}

/// A client's wait. kokeWM keeps one at a time on a connection and cannot be told to drop it,
/// so the broker only asks it for the revision now, and decides for each wait itself.
struct Waiter {
    client: UnixStream,
    until: Instant,
    event: Event,
}

/// What a wait is for.
enum Event {
    /// Every grant asked for is active.
    Active,
    /// The revision is past this one.
    Change(u64),
    /// The revision stays the same for `still`: the one last seen, and since when.
    Quiet {
        still: Duration,
        seen: Option<(u64, Instant)>,
    },
}

impl Event {
    /// The reply to a wait for it, if that is over now that the view has `revision` (`None`:
    /// the grant to see it ended).
    fn over(&mut self, revision: Option<u64>, now: Instant) -> Option<Value> {
        let Some(revision) = revision else {
            return Some(ended("ended"));
        };
        let reason = match self {
            Self::Active => return None,
            Self::Change(since) => (revision > *since).then_some("changed"),
            Self::Quiet { still, seen } => match seen {
                Some((last, from)) if *last == revision => {
                    (now.saturating_duration_since(*from) >= *still).then_some("quiet")
                }
                _ => {
                    *seen = Some((revision, now));
                    None
                }
            },
        };
        let mut reply = ended(reason?);
        reply["revision"] = revision.into();
        Some(reply)
    }
}

/// What a command is answered with: a line, then a picture's bytes if there is one.
struct Answer {
    line: Value,
    picture: Vec<u8>,
}

impl From<Value> for Answer {
    fn from(line: Value) -> Self {
        Self {
            line,
            picture: Vec::new(),
        }
    }
}

/// What is known once commands can come.
pub(crate) struct Opened<'a> {
    pub(crate) handle: &'a str,
    /// Why kokeWM did not take the agent's name, if it did not.
    pub(crate) unnamed: Option<&'a str>,
    /// Whether input goes through the user's seat though a separate one was asked for.
    pub(crate) seat_fallback: bool,
}

/// Connects to `endpoint` as an agent that calls itself `name`, asks for the first of
/// `wanted`, and tells `ready` the handle once commands can come; then serves them until the
/// end. The connection is made here, so that the process kokeWM shows to the user is this one.
pub(crate) fn run(
    endpoint: &Endpoint,
    name: Option<&str>,
    wanted: impl FnOnce(bool) -> Vec<Wanted>,
    ready: impl FnOnce(&Opened<'_>) -> anyhow::Result<()>,
) -> Result<(), Failure> {
    let stream = endpoint.connect().map_err(Failure::Unreachable)?;
    let connection = Connection::open(stream, endpoint.environment(), name)
        .map_err(|e| Failure::Refused(e.into()))?;
    let wanted = wanted(connection.supports_joint_request());
    let joint = wanted.first().is_some_and(|w| w.access == "both");
    let mut grants = Grants::new(connection, wanted);
    match grants.ask_next() {
        Err(CallError::Refused { code, .. }) if joint && code == "busy" => {
            grants.busy_since = Some(now())
        }
        Err(e) => return Err(Failure::Refused(e.into())),
        Ok(()) => {}
    }
    let (socket, commands) = Socket::listen(&grants.connection).map_err(Failure::Refused)?;
    ready(&Opened {
        handle: &socket.handle,
        unnamed: grants.connection.unnamed(),
        seat_fallback: grants.seat_fallback(),
    })
    .map_err(Failure::Refused)?;
    if let Some(why) = grants.serve(&commands) {
        // Before the socket goes, so that a command that finds none finds this.
        last_words::leave(&socket.dir, &socket.handle, &why);
    }
    Ok(())
}

/// Why there is no broker.
pub(crate) enum Failure {
    Unreachable(anyhow::Error),
    Refused(anyhow::Error),
}

/// The directory of the brokers' sockets.
pub(super) fn directory() -> anyhow::Result<std::path::PathBuf> {
    let runtime = std::env::var_os(koke_ipc::address::RUNTIME_DIR_ENV)
        .map(std::path::PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .context("XDG_RUNTIME_DIR is not set to an absolute path")?;
    Ok(runtime.join("kokewm-agents"))
}

pub(super) fn file_name(handle: &str) -> String {
    format!("{handle}.sock")
}

/// The broker's socket, removed when dropped.
struct Socket {
    handle: String,
    dir: Arc<PrivateDir>,
}

impl Socket {
    fn listen(connection: &Connection) -> anyhow::Result<(Self, Receiver<Job>)> {
        let dir = Arc::new(PrivateDir::create(&directory()?)?);
        last_words::forget_old(&dir);
        let mut random = [0; 16];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
        let handle = format!("{:032x}", u128::from_ne_bytes(random));
        let path = dir.entry(&file_name(&handle));
        let listener = UnixListener::bind(&path).context("cannot make the handle's socket")?;
        let socket = Self { handle, dir };
        std::fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        let (sender, commands) = sync_channel(QUEUE);
        let kokewm = connection.stream()?;
        let closed = socket.dir.clone();
        thread::Builder::new().spawn(move || {
            for client in listener.incoming().flatten() {
                let (sender, kokewm, dir, path) = (
                    sender.clone(),
                    kokewm.try_clone(),
                    closed.clone(),
                    path.clone(),
                );
                // A client that takes its time holds up no other.
                let _ = thread::Builder::new().spawn(move || {
                    let close = || {
                        let _ = std::fs::remove_file(&path);
                        if let Ok(kokewm) = &kokewm {
                            let _ = kokewm.shutdown(Shutdown::Both);
                        }
                    };
                    receive(client, &sender, close);
                    drop(dir);
                });
            }
        })?;
        Ok((socket, commands))
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.dir.entry(&file_name(&self.handle)));
    }
}

/// Takes the one command of `client`: queues it, or calls `close` if it closes the handle.
fn receive(client: UnixStream, queue: &SyncSender<Job>, close: impl FnOnce()) {
    let Ok(request) = accept(&client) else {
        return;
    };
    if request["op"] == "close" {
        close();
        answer(client, &done().into());
        return;
    }
    if let Err(full) = queue.try_send(Job { request, client }) {
        use std::sync::mpsc::TrySendError::{Disconnected, Full};
        let (Full(job) | Disconnected(job)) = full;
        answer(
            job.client,
            &refused("busy", "too many commands wait").into(),
        );
    }
}

/// The command `client` sent, if it is this user's.
fn accept(client: &UnixStream) -> anyhow::Result<Value> {
    let peer = rustix::net::sockopt::socket_peercred(client)?;
    ensure!(
        admits(peer.uid, rustix::process::geteuid()),
        "another user's process"
    );
    client.set_read_timeout(Some(REQUEST_TIMEOUT))?;
    client.set_write_timeout(Some(crate::TIMEOUT))?;
    read_message(&mut BufReader::new(client), MAX_REQUEST)?.context("no command")
}

fn admits(peer: rustix::process::Uid, own: rustix::process::Uid) -> bool {
    peer == own
}

fn answer(mut client: UnixStream, answer: &Answer) {
    // A client that went, or does not read, only loses its own answer.
    if let Ok(line) = LineCodec::new(MAX_REPLY - 1).encode(&answer.line) {
        let _ = client
            .write_all(&line)
            .and_then(|()| client.write_all(&answer.picture));
    }
}

fn done() -> Value {
    object([("ok", true.into())])
}

fn refused(code: &str, message: &str) -> Value {
    object([
        ("ok", false.into()),
        ("code", code.into()),
        ("error", message.into()),
    ])
}

/// Whether `client` has gone, and so expects nothing to happen anymore.
fn gone(client: &UnixStream) -> bool {
    let mut stream = client;
    let gone = client.set_nonblocking(true).is_err()
        || match stream.read(&mut [0]) {
            Ok(_) => true,
            Err(e) => e.kind() != ErrorKind::WouldBlock,
        };
    gone || client.set_nonblocking(false).is_err()
}

/// A refusal's code and message.
type Refusal = (String, String);

/// A grant that was asked for.
struct Asked {
    access: &'static str,
    /// Its number, by which kokeWM tells why it ended.
    grant: u64,
}

/// The connection and the grants it holds.
struct Grants {
    connection: Connection,
    /// What was not asked for yet. The next is asked for once all before it are active: the
    /// user sees one request at a time, and a denial ends the rest.
    wanted: VecDeque<Wanted>,
    asked: Vec<Asked>,
    /// The grants that have not ended, and why others have, as kokeWM last told them.
    live: Vec<Value>,
    ended: Vec<Value>,
    /// Why not everything wanted can be active anymore.
    failed: Option<Refusal>,
    busy_since: Option<Instant>,
    /// The revision of the last observation, from which a wait for a change starts.
    observed: Option<u64>,
    waiters: Vec<Waiter>,
}

impl Grants {
    fn new(connection: Connection, wanted: Vec<Wanted>) -> Self {
        Self {
            connection,
            wanted: wanted.into(),
            asked: Vec::new(),
            live: Vec::new(),
            ended: Vec::new(),
            failed: None,
            busy_since: None,
            observed: None,
            waiters: Vec::new(),
        }
    }

    /// Carries out `commands` until the end. If that is the end of the grants, tells why they
    /// ended, as far as kokeWM did.
    fn serve(mut self, commands: &Receiver<Job>) -> Option<String> {
        let mut due = now();
        loop {
            if now() >= due {
                if self.refresh().is_err() || self.settle_waiters().is_err() {
                    return None;
                }
                if self.ended() {
                    return self.last_words();
                }
                let pause = if self.waiters.is_empty() {
                    POLL
                } else {
                    WAITING_POLL
                };
                due = now() + pause;
            }
            let job = match commands.recv_timeout(due.saturating_duration_since(now())) {
                Ok(job) if gone(&job.client) => continue,
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return None,
            };
            let done = if job.request["op"] == "wait" {
                match self.event(&job.request) {
                    Ok(event) => {
                        self.waiters.push(Waiter {
                            client: job.client,
                            until: now() + wait_time(&job.request),
                            event,
                        });
                        due = now();
                        continue;
                    }
                    Err(e) => Err(e),
                }
            } else {
                self.carry_out(job.request)
            };
            match done {
                Ok(done) => answer(job.client, &done),
                Err(CallError::Refused { code, message }) => {
                    answer(job.client, &refused(&code, &message).into());
                }
                Err(CallError::Lost(e)) => {
                    let message = format!("{e:#}; whether the command took effect is unknown");
                    answer(job.client, &refused("connection_lost", &message).into());
                    return None;
                }
            }
        }
    }

    /// Answers the waits that are over, and forgets those whose client went. An error is the
    /// end of the connection.
    fn settle_waiters(&mut self) -> anyhow::Result<()> {
        self.waiters.retain(|waiter| !gone(&waiter.client));
        let watched = |waiter: &Waiter| !matches!(waiter.event, Event::Active);
        let revision = if self.waiters.iter().any(watched) {
            self.revision()?
        } else {
            None
        };
        let consent = match &self.failed {
            Some((code, message)) => Some(refused(code, message)),
            None if self.wanted.is_empty() && self.all_asked_are_active() => {
                let mut done = done();
                done["seat_fallback"] = self.seat_fallback().into();
                Some(done)
            }
            None => None,
        };
        let now = now();
        for mut waiter in std::mem::take(&mut self.waiters) {
            let (over, late) = if watched(&waiter) {
                let mut over = waiter.event.over(revision, now);
                if revision.is_none()
                    && self.has_ended("screen")
                    && let Some(over) = &mut over
                {
                    over["error"] = self.why_ended("screen").into();
                }
                (over, ended("timeout"))
            } else {
                let late = refused("timeout", "not every grant is active");
                (consent.clone(), late)
            };
            match over.or_else(|| (now >= waiter.until).then_some(late)) {
                Some(line) => answer(waiter.client, &line.into()),
                None => self.waiters.push(waiter),
            }
        }
        Ok(())
    }

    /// The revision of what may be seen now, or `None` without an active grant to see it. A
    /// wait without time tells it at once.
    fn revision(&mut self) -> anyhow::Result<Option<u64>> {
        let told = self.epoch("screen").and_then(|epoch| {
            let request = object([
                ("op", "wait".into()),
                ("for", "change".into()),
                ("epoch", epoch),
                ("since", 0.into()),
                ("timeout_ms", 0.into()),
            ]);
            self.act("screen", request, crate::TIMEOUT)
        });
        match told {
            Ok(told) => Ok(told["revision"].as_u64()),
            Err(CallError::Refused { .. }) => Ok(None),
            Err(CallError::Lost(e)) => Err(e),
        }
    }

    fn ended(&self) -> bool {
        self.live.is_empty() && self.wanted.is_empty()
    }

    fn state(&self, access: &str) -> Option<&Value> {
        self.live.iter().find(|g| g["access"] == access)
    }

    fn all_asked_are_active(&self) -> bool {
        self.asked
            .iter()
            .all(|a| self.state(a.access).is_some_and(|g| g["state"] == "active"))
    }

    /// See [`Opened::seat_fallback`]. kokeWM knows it once the user has approved.
    fn seat_fallback(&self) -> bool {
        self.state("input")
            .is_some_and(|g| g["seat_fallback"] == true)
    }

    fn ask_next(&mut self) -> Result<(), CallError> {
        if let Some(Wanted { access, request }) = self.wanted.front().cloned() {
            let mut reply = self.connection.call(request, crate::TIMEOUT)?;
            let grant = reply["grant"].as_u64().context("missing grant number")?;
            if access == "both" {
                let screen = reply["screen_grant"]
                    .as_u64()
                    .context("missing screen_grant number")?;
                if screen == grant {
                    return Err(CallError::refused("protocol", "duplicate grant number"));
                }
                self.asked.push(Asked {
                    access: "screen",
                    grant: screen,
                });
                self.asked.push(Asked {
                    access: "input",
                    grant,
                });
            } else {
                self.asked.push(Asked { access, grant });
            }
            self.learn(&mut reply);
            if access == "both"
                && self
                    .asked
                    .iter()
                    .any(|a| self.state(a.access).is_none() && self.told_end(a).is_none())
            {
                self.live.clear();
                return Err(CallError::refused(
                    "protocol",
                    "missing joint grant in request status",
                ));
            }
            self.wanted.pop_front();
        }
        Ok(())
    }

    /// Track only requested numbers. Offers may give the same access to a different target.
    fn learn(&mut self, status: &mut Value) {
        if let Some(grants) = status.get_mut("grants").and_then(Value::as_array_mut) {
            grants.retain(|g| {
                g["state"] != "ended"
                    && self
                        .asked
                        .iter()
                        .any(|a| g["grant"] == a.grant && g["access"] == a.access)
            });
            self.live.clone_from(grants);
        } else {
            self.live.clear();
        }
        // The compositor's history is shared with unrelated offers and can roll over.
        for end in status["ended"].as_array().into_iter().flatten() {
            if self.asked.iter().any(|a| end["grant"] == a.grant)
                && !self.ended.iter().any(|e| e["grant"] == end["grant"])
            {
                self.ended.push(end.clone());
            }
        }
        if !self.ended.is_empty() || status.get("ended").is_some() {
            status["ended"] = self.ended.clone().into();
        }
    }

    /// Whether the grant for `access` was asked for and is over.
    fn has_ended(&self, access: &str) -> bool {
        self.asked.iter().any(|a| a.access == access) && self.state(access).is_none()
    }

    /// Why there is no grant for `access` anymore, for people.
    fn why_ended(&self, access: &str) -> String {
        self.asked
            .iter()
            .filter(|asked| asked.access == access)
            .find_map(|asked| self.told_end(asked))
            .unwrap_or_else(|| {
                format!("the {access} grant was denied, taken back, returned or expired")
            })
    }

    /// Why the grant `asked` for ended, if kokeWM tells.
    fn told_end(&self, asked: &Asked) -> Option<String> {
        let ended = self.ended.iter().find(|e| e["grant"] == asked.grant)?;
        let reason = end_reason::describe(ended["reason"].as_str()?);
        Some(format!("the {} grant ended: {reason}", asked.access))
    }

    /// All that is known of why no grant is left.
    fn last_words(&self) -> Option<String> {
        let refusal = self
            .failed
            .iter()
            .filter(|(code, _)| code != "inactive_grant")
            .map(|(code, message)| format!("{code}: {message}"));
        let ends = self.asked.iter().filter_map(|asked| self.told_end(asked));
        let words: Vec<_> = refusal.chain(ends).collect();
        (!words.is_empty()).then(|| words.join("; "))
    }

    fn fail(&mut self, code: String, message: String) {
        self.wanted.clear();
        self.failed.get_or_insert((code, message));
    }

    /// Learns the grants' states, and asks for the next one if it is its turn. An error is
    /// the end of the connection.
    fn refresh(&mut self) -> anyhow::Result<Value> {
        let status = object([("op", "status".into())]);
        let mut status = match self.connection.call(status, crate::TIMEOUT) {
            Ok(status) => status,
            Err(CallError::Lost(e)) => return Err(e),
            // A locked kokeWM tells nothing, and has ended every grant.
            Err(CallError::Refused { code, message }) => {
                self.live.clear();
                self.fail(code, message);
                return Ok(Value::Null);
            }
        };
        self.learn(&mut status);
        if let Some(over) = self.asked.iter().find(|a| self.state(a.access).is_none()) {
            let why = self.why_ended(over.access);
            self.fail("inactive_grant".into(), why);
        } else if self.all_asked_are_active() {
            self.ask_in_turn()?;
        }
        // The epochs are of use on this connection only.
        for grant in status["grants"].as_array_mut().into_iter().flatten() {
            if let Some(grant) = grant.as_object_mut() {
                grant.remove("epoch");
            }
        }
        Ok(status)
    }

    fn ask_in_turn(&mut self) -> anyhow::Result<()> {
        match self.ask_next() {
            Ok(()) => self.busy_since = None,
            Err(CallError::Refused { code, .. })
                if code == "busy"
                    && self.busy_since.get_or_insert_with(now).elapsed() < BUSY_LIMIT => {}
            Err(CallError::Lost(e)) => return Err(e),
            Err(CallError::Refused { code, message }) => self.fail(code, message),
        }
        Ok(())
    }

    /// The epoch of the active grant for `access`.
    fn epoch(&mut self, access: &str) -> Result<Value, CallError> {
        let active = |grants: &Self| {
            let grant = grants.state(access).filter(|g| g["state"] == "active")?;
            Some(grant["epoch"].clone()).filter(Value::is_u64)
        };
        if let Some(epoch) = active(self) {
            return Ok(epoch);
        }
        self.refresh()?;
        active(self).ok_or_else(|| {
            let message = format!("there is no active {access} grant");
            self.explain(access, CallError::refused("access_not_granted", &message))
        })
    }

    /// `refusal`, or why the grant for `access` ended if it did.
    fn explain(&self, access: &str, refusal: CallError) -> CallError {
        if self.has_ended(access) {
            CallError::refused("inactive_grant", &self.why_ended(access))
        } else {
            refusal
        }
    }

    /// Sends `request`, which needs the grant for `access`. If that ended since the broker
    /// last looked, the refusal says why.
    fn act(
        &mut self,
        access: &str,
        request: Value,
        patience: Duration,
    ) -> Result<Value, CallError> {
        self.act_fd(access, request, patience)
            .map(|(reply, _)| reply)
    }

    /// [`Self::act`] for a request whose reply may bring a file.
    fn act_fd(
        &mut self,
        access: &str,
        request: Value,
        patience: Duration,
    ) -> Result<(Value, Option<OwnedFd>), CallError> {
        let answer = self.connection.call_fd(request, patience);
        if !matches!(&answer, Err(CallError::Refused { code, .. }) if code == "inactive_grant") {
            return answer;
        }
        self.refresh()?;
        answer.map_err(|refusal| self.explain(access, refusal))
    }

    fn carry_out(&mut self, mut request: Value) -> Result<Answer, CallError> {
        match request["op"].as_str() {
            Some("status") => Ok(self.refresh()?.into()),
            Some("observe") => self.observe(),
            Some("click" | "move" | "scroll_at" | "chord" | "text") => {
                request["epoch"] = self.epoch("input")?;
                self.act("input", request, crate::TIMEOUT)?;
                Ok(done().into())
            }
            Some("drag") => {
                let epoch = self.epoch("input")?;
                self.drag(&request, &epoch)?;
                Ok(done().into())
            }
            _ => Err(CallError::refused("unsupported", "unknown command")),
        }
    }

    /// What the client's wait `request` is for.
    fn event(&mut self, request: &Value) -> Result<Event, CallError> {
        let invalid = |message| CallError::refused("invalid_request", message);
        if self.waiters.len() >= QUEUE {
            return Err(CallError::refused("busy", "too many commands wait"));
        }
        if request["for"] == "active" {
            return Ok(Event::Active);
        }
        self.epoch("screen")?;
        if request["for"] == "change" {
            let since = request["since"].as_u64().or(self.observed);
            return since
                .map(Event::Change)
                .ok_or_else(|| invalid("observe first, or give a revision to wait from"));
        }
        let still = request["quiet_ms"]
            .as_u64()
            .filter(|ms| request["for"] == "quiet" && QUIET.contains(ms))
            .ok_or_else(|| invalid("a window is quiet for 200 to 5000 ms"))?;
        Ok(Event::Quiet {
            still: Duration::from_millis(still),
            seen: None,
        })
    }

    fn observe(&mut self) -> Result<Answer, CallError> {
        let epoch = self.epoch("screen")?;
        let request = object([("op", "observe".into()), ("epoch", epoch.clone())]);
        let seen = self.act("screen", request, OBSERVE_TIMEOUT)?;
        let picture = self.picture(&epoch, &seen)?;
        self.observed = seen["revision"].as_u64();
        Ok(Answer {
            line: seen,
            picture,
        })
    }

    /// The picture of the observation `seen`: the file kokeWM keeps it in, or else read piece
    /// by piece. Nothing else of this connection comes between, which would replace it.
    fn picture(&mut self, epoch: &Value, seen: &Value) -> Result<Vec<u8>, CallError> {
        let size = seen["image"]["bytes"]
            .as_u64()
            .and_then(|size| usize::try_from(size).ok())
            .filter(|size| (1..=MAX_PICTURE).contains(size) && seen["image"]["format"] == "png")
            .context("kokeWM told of a picture kokectl cannot take")?;
        if let Some(picture) = self.handed_picture(epoch, seen, size)? {
            return Ok(picture);
        }
        let mut picture = Vec::with_capacity(size);
        while picture.len() < size {
            let request = object([
                ("op", "image_read".into()),
                ("epoch", epoch.clone()),
                ("observation", seen["observation"].clone()),
                ("offset", picture.len().into()),
            ]);
            let piece = self.act("screen", request, crate::TIMEOUT)?;
            let data = piece["data"]
                .as_str()
                .and_then(|data| BASE64_STANDARD.decode(data).ok())
                .filter(|data| !data.is_empty() && data.len() <= size - picture.len())
                .context("kokeWM sent a piece that does not fit the picture")?;
            picture.extend(data);
        }
        Ok(picture)
    }

    /// The picture from the file kokeWM hands over; `None` if it has to be read piece by piece:
    /// kokeWM gives no file, or none came that is sealed and has `size` bytes.
    fn handed_picture(
        &mut self,
        epoch: &Value,
        seen: &Value,
        size: usize,
    ) -> Result<Option<Vec<u8>>, CallError> {
        if !self.connection.supports_image_fd() {
            return Ok(None);
        }
        let request = object([
            ("op", IMAGE_FD.into()),
            ("epoch", epoch.clone()),
            ("observation", seen["observation"].clone()),
        ]);
        let (reply, file) = match self.act_fd("screen", request, crate::TIMEOUT) {
            Err(CallError::Refused { code, .. })
                if matches!(code.as_str(), "limit" | "unsupported" | "invalid_command") =>
            {
                return Ok(None);
            }
            answer => answer?,
        };
        Ok(file
            .filter(|_| reply["bytes"] == size)
            .and_then(|file| sealed::read(file, size)))
    }

    /// Presses at the start and releases at the end. If it fails in between, input is given
    /// back instead: that takes the button from the application without a drop where the
    /// pointer happens to be.
    fn drag(&mut self, request: &Value, epoch: &Value) -> Result<(), CallError> {
        let ends = ["x", "y", "to_x", "to_y"].map(|name| request[name].as_f64());
        let [Some(x), Some(y), Some(to_x), Some(to_y)] = ends else {
            return Err(CallError::refused("invalid_request", "a drag has two ends"));
        };
        let of = |op: &str| object([("op", op.into()), ("epoch", epoch.clone())]);
        let to = |step: u32| {
            let part = f64::from(step) / f64::from(DRAG_STEPS);
            let mut to = of("move");
            to["x"] = (x + (to_x - x) * part).into();
            to["y"] = (y + (to_y - y) * part).into();
            if !request["observation"].is_null() {
                to["observation"] = request["observation"].clone();
            }
            to
        };
        let button = |pressed: bool| {
            let mut button = of("button");
            button["button"] = request["button"].clone();
            button["pressed"] = pressed.into();
            button
        };
        self.act("input", to(0), crate::TIMEOUT)?;
        self.act("input", button(true), crate::TIMEOUT)?;
        let mut dropped = Ok(());
        for step in 1..=DRAG_STEPS {
            thread::sleep(DRAG_PACE);
            dropped = self.act("input", to(step), crate::TIMEOUT).map(drop);
            if dropped.is_err() {
                break;
            }
        }
        dropped = dropped.and_then(|()| self.act("input", button(false), crate::TIMEOUT).map(drop));
        if let Err(CallError::Refused { code, message }) = dropped {
            // Refused only if the grant has ended already, which has the same effect.
            if let Err(lost @ CallError::Lost(_)) =
                self.connection.call(of("release"), crate::TIMEOUT)
            {
                return Err(lost);
            }
            return Err(CallError::Refused {
                code,
                message: format!("{message}; the drag was given up and input is not held anymore"),
            });
        }
        dropped
    }
}

/// The reply to a wait that is over for this reason.
fn ended(reason: &str) -> Value {
    object([("ok", true.into()), ("reason", reason.into())])
}

fn wait_time(request: &Value) -> Duration {
    Duration::from_millis(request["timeout_ms"].as_u64().unwrap_or(0))
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! One exchange with kokeWM: connect, send a request, read its answer, all within a timeout;
//! or a conversation of requests on one connection, each made of the answer before, within
//! one; or connect and subscribe within one, and read the stream for as long as it runs.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use anyhow::{Context, bail};
use koke_ipc::{LineCodec, Request, Response};

/// Sends `request` to the kokeWM listening at `path` and reads its answer, giving up once the
/// whole exchange, connecting included, has taken `timeout`.
pub(crate) fn ask(path: &Path, request: &Request, timeout: Duration) -> anyhow::Result<Response> {
    let line = LineCodec::default().encode(request)?;
    within(timeout, move |path| exchange(&path, &line, timeout), path)
}

/// Requests on one connection, each made of the answer to the one before.
pub(crate) trait Conversation: Send + 'static {
    /// What the conversation ends with.
    type Outcome: Send + 'static;

    /// Takes kokeWM's `answer` to the last request: the next request to send, or the outcome.
    fn answer(&mut self, answer: Response) -> Result<Request, Self::Outcome>;
}

/// Sends `first` to the kokeWM listening at `path`, then on the same connection each request
/// `conversation` makes of an answer, until it ends; gives up once the whole conversation,
/// connecting included, has taken `timeout`.
pub(crate) fn converse<C: Conversation>(
    path: &Path,
    first: &Request,
    mut conversation: C,
    timeout: Duration,
) -> anyhow::Result<C::Outcome> {
    let mut line = LineCodec::default().encode(first)?;
    within(
        timeout,
        move |path| {
            let mut stream = connect(&path)?;
            stream.set_read_timeout(Some(timeout))?;
            stream.set_write_timeout(Some(timeout))?;
            let mut codec = LineCodec::default();
            loop {
                stream
                    .write_all(&line)
                    .context("cannot send the request to kokeWM")?;
                let answer = read_answer(&mut stream, &mut codec)?;
                match conversation.answer(answer) {
                    Ok(next) => line = LineCodec::default().encode(&next)?,
                    Err(outcome) => return Ok(outcome),
                }
            }
        },
        path,
    )
}

/// Sends `request` (a subscription) to the kokeWM listening at `path`, giving up once
/// connecting and sending have taken `timeout`, and hands over the connection, which then
/// waits for kokeWM's lines without a timeout (m6-plan 4.7: a stream ends when interrupted).
pub(crate) fn subscribe(
    path: &Path,
    request: &Request,
    timeout: Duration,
) -> anyhow::Result<UnixStream> {
    let line = LineCodec::default().encode(request)?;
    within(
        timeout,
        move |path| {
            let mut stream = connect(&path)?;
            stream.set_write_timeout(Some(timeout))?;
            stream
                .write_all(&line)
                .context("cannot send the request to kokeWM")?;
            stream.set_write_timeout(None)?;
            Ok(stream)
        },
        path,
    )
}

/// Connects to the dedicated agent socket, bounded even with a full listen backlog.
pub(crate) fn agent(path: &Path, timeout: Duration) -> anyhow::Result<UnixStream> {
    within(
        timeout,
        |path| connect(&path),
        &path.with_added_extension("agent"),
    )
}

/// Runs `talk` with `path` on a thread of its own, giving up once it has taken `timeout`:
/// std cannot bound the connect, which waits for as long as the backlog of a kokeWM that does
/// not accept stays full. A thread still waiting ends with the process.
fn within<T: Send + 'static>(
    timeout: Duration,
    talk: impl FnOnce(std::path::PathBuf) -> anyhow::Result<T> + Send + 'static,
    path: &Path,
) -> anyhow::Result<T> {
    let path = path.to_owned();
    let (sender, answered) = mpsc::channel();
    thread::Builder::new()
        .name("ask".into())
        .spawn(move || sender.send(talk(path)))
        .context("cannot start asking kokeWM")?;
    match answered.recv_timeout(timeout) {
        Ok(answer) => answer,
        Err(RecvTimeoutError::Timeout) => {
            bail!("kokeWM did not take the request and answer within {timeout:?}")
        }
        Err(RecvTimeoutError::Disconnected) => bail!("asking kokeWM failed without an answer"),
    }
}

/// A connection to the kokeWM at `path`.
fn connect(path: &Path) -> anyhow::Result<UnixStream> {
    UnixStream::connect(path)
        .with_context(|| format!("cannot connect to kokeWM at {}", path.display()))
}

/// Connects to `path`, sends `line` and reads the answer, waiting at most `timeout` for each
/// read and write.
fn exchange(path: &Path, line: &[u8], timeout: Duration) -> anyhow::Result<Response> {
    let mut stream = connect(path)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream
        .write_all(line)
        .context("cannot send the request to kokeWM")?;
    read_answer(&mut stream, &mut LineCodec::default())
}

/// The next answer on `stream`, read through `codec` (which keeps what comes after it).
fn read_answer(stream: &mut UnixStream, codec: &mut LineCodec) -> anyhow::Result<Response> {
    let mut buf = [0; 4096];
    loop {
        if let Some(response) = codec
            .next_value::<Response>()
            .context("kokeWM's answer is not understood")?
        {
            return Ok(response);
        }
        let read = stream.read(&mut buf).context("no answer from kokeWM")?;
        if read == 0 {
            bail!("kokeWM closed the connection without an answer");
        }
        codec.push(&buf[..read]);
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use koke_ipc::Request;
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
    use tempfile::TempDir;

    use super::{ask, subscribe};

    /// A directory of its own under the workspace's `target/` (short, for `sun_path`).
    fn private_dir() -> TempDir {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/kokectl-tests");
        std::fs::create_dir_all(&base).expect("the base directory");
        let base = base.canonicalize().expect("an absolute base directory");
        tempfile::Builder::new()
            .prefix("k-")
            .tempdir_in(base)
            .expect("a directory")
    }

    /// A kokeWM at `path` that takes no connections, its backlog full (its loop is stuck):
    /// the listener, and the connection that fills the backlog.
    fn stuck_kokewm(path: &Path) -> (OwnedFd, UnixStream) {
        let listener = rustix::net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .expect("a socket");
        let address = SocketAddrUnix::new(path).expect("a socket address");
        rustix::net::bind(&listener, &address).expect("the socket is bound");
        // A backlog of 0 is full with one connection waiting.
        rustix::net::listen(&listener, 0).expect("the socket listens");
        let waiting = UnixStream::connect(path).expect("a connection that fills the backlog");
        (listener, waiting)
    }

    /// `kokectl events` (m6-plan 4.7): the subscription is sent within the timeout, and its
    /// stream then waits for kokeWM's lines without one.
    #[test]
    fn a_subscription_is_sent_and_its_stream_waits_without_a_timeout() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::net::UnixListener;

        let dir = private_dir();
        let path = dir.path().join("k.sock");
        let listener = UnixListener::bind(&path).expect("a socket");

        let stream = subscribe(
            &path,
            &Request::Subscribe { events: vec![] },
            Duration::from_secs(5),
        )
        .expect("subscribed");

        assert_eq!(stream.read_timeout().expect("its read timeout"), None);
        let (server, _) = listener.accept().expect("kokectl's connection");
        let mut line = String::new();
        BufReader::new(server)
            .read_line(&mut line)
            .expect("the request");
        assert_eq!(line, "{\"request\":\"subscribe\",\"events\":[]}\n");
    }

    #[test]
    fn a_subscription_gives_up_on_a_kokewm_that_takes_no_connections() {
        let dir = private_dir();
        let path = dir.path().join("k.sock");
        let (listener, waiting) = stuck_kokewm(&path);

        let subscribed = subscribe(
            &path,
            &Request::Subscribe { events: vec![] },
            Duration::from_millis(200),
        );
        drop((listener, waiting));

        let e = format!("{:#}", subscribed.expect_err("gave up"));
        assert!(e.contains("kokeWM") && e.contains("200ms"), "{e}");
    }

    #[test]
    fn ask_gives_up_on_a_kokewm_that_takes_no_connections() {
        let dir = private_dir();
        let path = dir.path().join("k.sock");
        let (listener, waiting) = stuck_kokewm(&path);

        let (sender, asked) = mpsc::channel();
        let asking = thread::spawn({
            let path = path.clone();
            move || {
                let answer = ask(&path, &Request::Version, Duration::from_millis(200));
                sender.send(answer.map_err(|e| format!("{e:#}")))
            }
        });
        let asked = asked.recv_timeout(Duration::from_secs(5));
        // Wakes a connect that waits for room in the backlog.
        drop((listener, waiting));
        let _sent = asking.join().expect("ask ran");

        let Ok(Err(e)) = &asked else {
            panic!("ask did not give up: {asked:?}")
        };
        assert!(e.contains("kokeWM") && e.contains("200ms"), "{e}");
    }
}

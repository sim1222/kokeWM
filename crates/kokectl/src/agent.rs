// SPDX-License-Identifier: GPL-3.0-or-later
//! The agent gets two pipes. Only kokectl holds the compositor connection.

#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;

use anyhow::{Context, bail};
use koke_ipc::{LineCodec, Value};

const MAX_LINE: usize = 16 * 1024;

#[derive(Debug, PartialEq)]
pub(crate) enum AgentCommand {
    Run(Vec<OsString>),
    List,
    Offer {
        peer: u64,
        window: Option<String>,
        seat: Option<&'static str>,
    },
}

impl AgentCommand {
    pub(crate) fn execute(self, mut stream: UnixStream) -> anyhow::Result<()> {
        let mut request = Value::Null;
        match self {
            Self::Run(argv) => {
                let child = sandbox(&argv)
                    .spawn()
                    .context("cannot start the isolated agent with /usr/bin/bwrap")?;
                return mediate(child, stream);
            }
            Self::List => request["op"] = "list".into(),
            Self::Offer { peer, window, seat } => {
                request["op"] = "offer".into();
                request["peer"] = peer.into();
                if let Some(seat) = seat {
                    request["seat"] = seat.into();
                }
                if let Some(window) = window {
                    request["window"] = window.into();
                } else {
                    request["desktop"] = true.into();
                }
            }
        }
        stream.set_write_timeout(Some(crate::TIMEOUT))?;
        stream.set_read_timeout(Some(crate::TIMEOUT))?;
        stream.write_all(&LineCodec::new(MAX_LINE - 1).encode(&request)?)?;
        let reply = read_message(&mut BufReader::new(stream))?.context("agent socket closed")?;
        if reply["ok"] != true {
            bail!(
                "agent request failed: {}",
                reply["error"].as_str().unwrap_or("bad reply")
            );
        }
        if request["op"] == "list" {
            let peers = reply["peers"].as_array().context("missing peer list")?;
            println!("PEER\tPID\tSTATE");
            for peer in peers {
                let id = peer["peer"].as_u64().context("missing peer number")?;
                let pid = peer["pid"].as_u64().context("missing process ID")?;
                let state = peer["state"].as_str().context("missing state")?;
                println!("{id}\t{pid}\t{state}");
            }
        } else {
            println!("Control proposed. Waiting for physical approval.");
        }
        Ok(())
    }
}

fn sandbox(argv: &[OsString]) -> Command {
    let mut command = Command::new("/usr/bin/bwrap");
    command
        .env_clear()
        .current_dir("/")
        .args([
            "--unshare-user",
            "--disable-userns",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-net",
            "--unshare-uts",
            "--new-session",
            "--die-with-parent",
            "--cap-drop",
            "ALL",
            "--clearenv",
            "--setenv",
            "PATH",
            "/usr/bin",
            "--ro-bind",
            "/usr/bin",
            "/usr/bin",
            "--ro-bind",
            "/usr/lib",
            "/usr/lib",
            "--ro-bind-try",
            "/usr/lib64",
            "/usr/lib64",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--dev-bind",
            "/dev/null",
            "/dev/null",
            "--tmpfs",
            "/tmp",
            "--chdir",
            "/tmp",
            "--",
        ])
        .args(argv)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command
}

fn mediate(mut child: Child, stream: UnixStream) -> anyhow::Result<()> {
    let result = relay(&mut child, &stream);
    let _ = stream.shutdown(Shutdown::Both);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().context("cannot wait for the isolated agent")?;
    result?;
    if !status.success() {
        bail!("bubblewrap or the isolated agent failed ({status})");
    }
    Ok(())
}

/// End on the first EOF in either direction. Even if the other pipe is blocked, closing
/// the connection immediately revokes any outstanding request or grant.
fn relay(child: &mut Child, stream: &UnixStream) -> anyhow::Result<()> {
    let requests = child.stdout.take().context("no agent stdout")?;
    let mut replies = child.stdin.take().context("no agent stdin")?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream.try_clone()?);
    writer.set_write_timeout(Some(crate::TIMEOUT))?;
    let (ended, first) = mpsc::channel();
    let agent = ended.clone();
    thread::Builder::new().spawn(move || {
        let result = forward_requests(requests, &mut writer);
        let _ = agent.send(result);
    })?;
    thread::Builder::new().spawn(move || {
        let result = (|| {
            while let Some(reply) = read_message(&mut reader)? {
                replies.write_all(&LineCodec::new(MAX_LINE - 1).encode(&reply)?)?;
            }
            bail!("agent connection closed")
        })();
        let _ = ended.send(result);
    })?;
    first.recv()?.context("agent relay failed")
}

/// Only re-encode the parsed value. Never pass the original, potentially ambiguous
/// spelling of an operation across the sandbox boundary.
fn forward_requests(input: impl Read, output: &mut impl Write) -> anyhow::Result<()> {
    let mut input = BufReader::new(input);
    while let Some(request) = read_message(&mut input)? {
        match request["op"].as_str() {
            Some(
                "request" | "status" | "release" | "move" | "button" | "scroll" | "key" | "text",
            ) => {}
            _ => bail!("operation unavailable to isolated agents"),
        }
        output.write_all(&LineCodec::new(MAX_LINE - 1).encode(&request)?)?;
    }
    Ok(())
}

fn read_message(input: &mut impl BufRead) -> anyhow::Result<Option<Value>> {
    let mut line = Vec::new();
    if input.take(MAX_LINE as u64).read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    if !line.ends_with(b"\n") {
        bail!("oversized or incomplete agent message");
    }
    let mut codec = LineCodec::new(MAX_LINE - 1);
    codec.push(&line);
    Ok(Some(codec.next_value()?.context("empty agent message")?))
}

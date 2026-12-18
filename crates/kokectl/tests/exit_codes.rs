// SPDX-License-Identifier: GPL-3.0-or-later
//! kokectl's exit codes and output against a fake kokeWM: a socket in a fresh directory
//! under the target directory, answering the first request with a canned line. kokectl runs
//! with a cleared environment, so it can only find the fake.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use tempfile::TempDir;

/// How often, and how many times, the fake looks for kokectl's connection (10 s in all).
const ACCEPT_POLL: Duration = Duration::from_millis(5);
const ACCEPT_POLLS: u32 = 2000;
/// How often, and how many times, a test looks whether kokectl ended (20 s in all: twice
/// kokectl's timeout).
const EXIT_POLL: Duration = Duration::from_millis(50);
const EXIT_POLLS: u32 = 400;

/// A directory of its own, under the target directory.
fn private_dir() -> TempDir {
    tempfile::Builder::new()
        .prefix("kokectl-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("a directory under the target directory")
}

/// A kokeWM that answers the first line of the first connection with `answer` (closing
/// without an answer if `None`), and reports the line.
struct FakeKokewm {
    thread: JoinHandle<Option<String>>,
}

impl FakeKokewm {
    fn listen(path: &Path, answer: Option<&'static str>) -> Self {
        let listener = UnixListener::bind(path).expect("the fake's socket");
        listener
            .set_nonblocking(true)
            .expect("a non-blocking socket");
        let thread = thread::spawn(move || {
            let mut polls = 0;
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == ErrorKind::WouldBlock && polls < ACCEPT_POLLS => {
                        polls += 1;
                        thread::sleep(ACCEPT_POLL);
                    }
                    Err(_) => return None,
                }
            };
            stream.set_nonblocking(false).expect("a blocking stream");
            let mut line = String::new();
            BufReader::new(&stream)
                .read_line(&mut line)
                .expect("the request");
            if let Some(answer) = answer {
                (&stream)
                    .write_all(format!("{answer}\n").as_bytes())
                    .expect("the answer is sent");
            }
            Some(line)
        });
        Self { thread }
    }

    /// The request line kokectl sent, if it connected.
    fn request(self) -> Option<String> {
        self.thread.join().expect("the fake ran")
    }
}

/// Runs kokectl with `args`, and only the environment `env`.
fn kokectl(args: &[&str], env: &[(&str, &Path)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kokectl"))
        .args(args)
        .env_clear()
        .envs(env.iter().map(|&(k, v)| (k, v)))
        .output()
        .expect("kokectl runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// kokectl run with `args` against a fake at `KOKEWM_SOCKET` that answers `answer`: its
/// output and the request it sent.
fn against_fake(args: &[&str], answer: Option<&'static str>) -> (Output, Option<String>) {
    let dir = private_dir();
    let path: PathBuf = dir.path().join("k.sock");
    let fake = FakeKokewm::listen(&path, answer);
    let output = kokectl(args, &[("KOKEWM_SOCKET", &path)]);
    (output, fake.request())
}

#[test]
fn agent_list_and_offer_use_only_the_dedicated_socket() {
    use serde_json::json;
    for (args, request, reply, expected) in [
        (
            &["agent", "list"][..],
            json!({"op":"list"}),
            r#"{"ok":true,"peers":[{"peer":5,"pid":42,"state":"idle","seat":null},{"peer":6,"pid":43,"state":"active","seat":"separate"}]}"#,
            "PEER\tPID\tSTATE\n5\t42\tidle\n6\t43\tactive\n",
        ),
        (
            &["agent", "offer", "5", "--window", "00000001.1"],
            json!({"op":"offer","peer":5,"window":"00000001.1"}),
            r#"{"ok":true}"#,
            "approval",
        ),
        (
            &["agent", "offer", "5", "--desktop"],
            json!({"op":"offer","peer":5,"desktop":true}),
            r#"{"ok":true}"#,
            "approval",
        ),
        (
            &[
                "agent",
                "offer",
                "5",
                "--window",
                "00000001.1",
                "--seat",
                "existing",
            ],
            json!({"op":"offer","peer":5,"window":"00000001.1","seat":"existing"}),
            r#"{"ok":true}"#,
            "approval",
        ),
        (
            &["agent", "offer", "5", "--desktop", "--seat", "separate"],
            json!({"op":"offer","peer":5,"desktop":true,"seat":"separate"}),
            r#"{"ok":true}"#,
            "approval",
        ),
        (
            &["agent", "offer", "5", "--seat=existing", "--desktop"],
            json!({"op":"offer","peer":5,"desktop":true,"seat":"existing"}),
            r#"{"ok":true}"#,
            "approval",
        ),
    ] {
        let dir = private_dir();
        let path = dir.path().join("k.sock");
        let fake = FakeKokewm::listen(&path.with_added_extension("agent"), Some(reply));
        let output = kokectl(args, &[("KOKEWM_SOCKET", &path)]);
        assert!(output.status.success(), "{output:?}");
        assert!(stdout(&output).contains(expected), "{output:?}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&fake.request().unwrap()).unwrap(),
            request
        );
    }
}

#[test]
fn agent_offer_needs_one_peer_and_one_target_and_reports_refusal() {
    for args in [
        &["agent", "offer", "5"][..],
        &["agent", "offer", "0", "--desktop"],
        &["agent", "offer", "5", "--window"],
        &["agent", "offer", "z", "--desktop"],
        &["agent", "offer", "5", "--window", "--desktop"],
        &["agent", "offer", "5", "--desktop", "--window", "00000001.1"],
        &["agent", "offer", "5", "--seat", "existing"],
        &["agent", "offer", "5", "--desktop", "--seat"],
        &[
            "agent",
            "offer",
            "5",
            "--window",
            "00000001.1",
            "--seat",
            "auto",
        ],
        &[
            "agent",
            "offer",
            "5",
            "--seat",
            "existing",
            "--desktop",
            "--seat=separate",
        ],
    ] {
        assert_eq!(kokectl(args, &[]).status.code(), Some(2), "{args:?}");
    }
    let dir = private_dir();
    let path = dir.path().join("k.sock");
    let fake = FakeKokewm::listen(
        &path.with_added_extension("agent"),
        Some(r#"{"ok":false,"error":"seat unavailable"}"#),
    );
    let output = kokectl(
        &["agent", "offer", "7", "--seat", "separate", "--desktop"],
        &[("KOKEWM_SOCKET", &path)],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("seat unavailable"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&fake.request().unwrap()).unwrap(),
        serde_json::json!({"op":"offer","peer":7,"desktop":true,"seat":"separate"})
    );
}

#[test]
fn agent_run_requires_a_command_after_the_separator() {
    for args in [
        &["agent", "run", "--"][..],
        &["agent", "run", "true"],
        &["agent", "run", "--", ""],
    ] {
        assert_eq!(kokectl(args, &[]).status.code(), Some(2));
    }
    let help = kokectl(&["help", "agent"], &[]);
    assert!(stdout(&help).contains("agent run -- COMMAND [ARG ...]"));
    assert!(stdout(&help).contains("agent offer PEER --window WINDOW [--seat existing|separate]"));
    assert!(stdout(&help).contains("agent offer PEER --desktop [--seat existing|separate]"));
}

#[test]
fn agent_run_never_uses_regular_ipc_or_runs_the_command_without_a_transport() {
    let dir = private_dir();
    let path = dir.path().join("k.sock");
    let ipc = UnixListener::bind(&path).unwrap();
    ipc.set_nonblocking(true).unwrap();
    let output = kokectl(
        &["agent", "run", "--", "true", "--help"],
        &[("KOKEWM_SOCKET", &path)],
    );
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert!(stderr(&output).contains("k.sock.agent"));
    assert_eq!(ipc.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn help_exits_0_with_the_synopsis() {
    let output = kokectl(&["help"], &[]);
    assert_eq!(output.status.code(), Some(0));
    assert!(stdout(&output).starts_with("usage: kokectl"), "{output:?}");
}

#[test]
fn a_usage_error_exits_2() {
    for args in [&["output", "DP-2", "scale", "big"][..], &[], &["reboot"]] {
        let output = kokectl(args, &[]);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(stderr(&output).contains("usage: kokectl"), "{output:?}");
    }
}

#[test]
fn without_a_socket_to_find_it_exits_3() {
    let output = kokectl(&["version"], &[]);
    assert_eq!(output.status.code(), Some(3));
    assert!(stderr(&output).contains("XDG_RUNTIME_DIR"), "{output:?}");
}

#[test]
fn a_socket_nobody_listens_at_exits_3() {
    let dir = private_dir();
    let output = kokectl(
        &["version"],
        &[("KOKEWM_SOCKET", &dir.path().join("no.sock"))],
    );
    assert_eq!(output.status.code(), Some(3));
    assert!(stderr(&output).contains("no.sock"), "{output:?}");
}

#[test]
fn an_answer_exits_0_and_is_printed() {
    let (output, request) = against_fake(
        &["version"],
        Some(r#"{"ok":{"compositor":"9.9.9","protocol":1}}"#),
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(stdout(&output).contains("kokewm 9.9.9"), "{output:?}");
    assert_eq!(request.as_deref(), Some("{\"request\":\"version\"}\n"));
}

#[test]
fn a_refusal_exits_1_with_kokewms_message() {
    let (output, request) = against_fake(
        &["output", "DP-2", "scale", "1.5", "--save"],
        Some(r#"{"error":{"code":"unsupported","message":"not before stage 5"}}"#),
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(stderr(&output).contains("not before stage 5"), "{output:?}");
    assert_eq!(
        request.as_deref(),
        Some("{\"request\":\"output_scale\",\"output\":\"DP-2\",\"scale\":1.5,\"save\":true}\n")
    );
}

#[test]
fn no_answer_or_garbage_exits_3() {
    for answer in [None, Some("garbage"), Some(r#"{"ok":{"kinds":7}}"#)] {
        let (output, request) = against_fake(&["debug", "census"], answer);
        assert_eq!(output.status.code(), Some(3), "{answer:?}: {output:?}");
        assert!(request.is_some(), "kokectl connected");
    }
}

#[test]
fn the_socket_is_found_from_the_runtime_dir_and_the_display() {
    let dir = private_dir();
    let fake = FakeKokewm::listen(
        &dir.path().join("kokewm-test-0.sock"),
        Some(r#"{"ok":null}"#),
    );
    let output = kokectl(
        &["output", "*", "power", "off"],
        &[
            ("XDG_RUNTIME_DIR", dir.path()),
            ("WAYLAND_DISPLAY", Path::new("test-0")),
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stdout(&output), "");
    assert_eq!(
        fake.request().as_deref(),
        Some("{\"request\":\"output_power\",\"output\":\"*\",\"on\":false}\n")
    );
}

/// m2-plan O3: each command that acts sends its request; kokeWM's `null` exits 0 and prints
/// nothing, and its refusal exits 1 with its code and reason.
#[test]
fn the_commands_that_act_exit_0_when_done_and_1_with_the_reason_when_refused() {
    let table: [(&[&str], &str); 6] = [
        (
            &["output", "DP-2", "scale", "2"],
            r#"{"request":"output_scale","output":"DP-2","scale":2.0,"save":false}"#,
        ),
        (
            &["output", "DP-2", "scale", "1.25", "--save"],
            r#"{"request":"output_scale","output":"DP-2","scale":1.25,"save":true}"#,
        ),
        (
            &["output", "*", "power", "off"],
            r#"{"request":"output_power","output":"*","on":false}"#,
        ),
        (
            &["output", "DP-4", "power", "on"],
            r#"{"request":"output_power","output":"DP-4","on":true}"#,
        ),
        (&["ime", "restart"], r#"{"request":"ime_restart"}"#),
        (&["policy", "restart"], r#"{"request":"policy_restart"}"#),
    ];
    for (args, line) in table {
        let (done, request) = against_fake(args, Some(r#"{"ok":null}"#));
        assert_eq!(done.status.code(), Some(0), "{args:?}: {done:?}");
        assert_eq!(stdout(&done), "", "{args:?}");
        assert_eq!(request, Some(format!("{line}\n")), "{args:?}");

        let (refused, _) = against_fake(
            args,
            Some(r#"{"error":{"code":"not_found","message":"kokeWM runs no such thing"}}"#),
        );
        assert_eq!(refused.status.code(), Some(1), "{args:?}: {refused:?}");
        let said = stderr(&refused);
        assert!(
            said.contains("not_found") && said.contains("kokeWM runs no such thing"),
            "{args:?}: {said}"
        );
    }
}

/// A kokeWM that takes no connections, its backlog full (its loop is stuck): kokectl gives
/// up once its timeout (10 s) is over and exits 3, though its connect never completes.
#[test]
fn a_kokewm_that_takes_no_connections_exits_3() {
    let dir = private_dir();
    let path = dir.path().join("k.sock");
    let listener = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )
    .expect("a socket");
    let address = SocketAddrUnix::new(&path).expect("a socket address");
    rustix::net::bind(&listener, &address).expect("the socket is bound");
    // A backlog of 0 is full with one connection waiting.
    rustix::net::listen(&listener, 0).expect("the socket listens");
    let _waiting = UnixStream::connect(&path).expect("a connection that fills the backlog");

    let mut child = Command::new(env!("CARGO_BIN_EXE_kokectl"))
        .arg("version")
        .env_clear()
        .env("KOKEWM_SOCKET", &path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("kokectl runs");
    let mut status = None;
    for _ in 0..EXIT_POLLS {
        status = child.try_wait().expect("kokectl's status");
        if status.is_some() {
            break;
        }
        thread::sleep(EXIT_POLL);
    }
    if status.is_none() {
        child.kill().expect("kokectl is killed");
    }
    let output = child.wait_with_output().expect("kokectl's output");

    assert_eq!(status.and_then(|s| s.code()), Some(3), "{output:?}");
    assert!(
        stderr(&output).contains("did not take the request"),
        "{output:?}"
    );
}

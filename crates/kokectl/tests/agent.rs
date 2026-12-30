// SPDX-License-Identifier: GPL-3.0-or-later
//! The one-shot agent commands against a fake kokeWM: `agent open` leaves a broker that holds
//! one version 2 agent connection, and later kokectl processes act through it by its handle.
//! The grants end with the connection, and nothing else is ever connected to.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use base64::prelude::{BASE64_STANDARD, Engine as _};
use serde_json::{Value, json};
use tempfile::TempDir;

const PATIENCE: Duration = Duration::from_secs(20);
const PICTURE: &[u8] = b"\x89PNG\r\n\x1a\nthe fake's observation, in several pieces";
const PIECE: usize = 16;
const REVISION: u64 = 41;

#[expect(clippy::disallowed_methods, reason = "the test's own patience")]
fn now() -> Instant {
    Instant::now()
}

#[derive(Default)]
struct Seen {
    /// What the window's changes add to its first revision, and whether it never rests.
    changes: u64,
    restless: bool,
    joint: bool,
    omit: Option<&'static str>,
    connections: usize,
    open: usize,
    /// The process that made the first connection.
    broker: Option<i32>,
    requests: Vec<Value>,
    grants: Vec<Value>,
    /// What the user ended or denied, as kokeWM tells it.
    ended: Vec<Value>,
    /// The application takes no seat but the user's, which kokeWM learns once a separate one
    /// was approved.
    no_separate_seat: bool,
    /// Whatever is asked for is approved at once, as in a session of the agent's own.
    unattended: bool,
    streams: Vec<UnixStream>,
    /// Refuse this operation with this code, this many times.
    refuse: Option<(&'static str, &'static str, usize)>,
}

impl Seen {
    fn ops(&self) -> Vec<&str> {
        self.requests
            .iter()
            .filter_map(|r| r["op"].as_str())
            .filter(|op| !matches!(*op, "hello" | "status"))
            .collect()
    }

    fn answer(&mut self, request: &Value, environment: &str) -> Value {
        let op = request["op"].as_str().unwrap();
        if let Some((refused, code, times)) = &mut self.refuse
            && *refused == op
            && *times > 0
        {
            *times -= 1;
            return json!({"ok":false,"code":*code,"error":"the fake refuses"});
        }
        // Whatever acts by a grant needs it to be active.
        if let Some(epoch) = request["epoch"].as_u64()
            && !self.grants.iter().any(|g| g["epoch"] == epoch)
        {
            return json!({"ok":false,"code":"inactive_grant","error":"inactive grant"});
        }
        match op {
            "hello" => json!({"ok":true,"version":2,"peer":5,"environment":environment,
                "max_request":16384,"max_reply":65536,"capabilities":if self.joint {vec!["joint_request"]} else {vec![]}}),
            "request" if request["access"] == "both" => {
                let mut single = request.clone();
                single["access"] = "screen".into();
                let screen = self.answer(&single, environment);
                single["access"] = "input".into();
                let mut reply = self.answer(&single, environment);
                reply["screen_grant"] = screen["grant"].clone();
                if let Some(field) = self.omit {
                    reply.as_object_mut().unwrap().remove(field);
                }
                reply
            }
            "request" => {
                let number = self.grants.len() + self.ended.len() + 12;
                let mut grant = json!({"grant":number,"access":request["access"],
                    "state":"pending","epoch":null,"target":{"window":request["window"]}});
                if request["access"] == "input" {
                    grant["seat"] = request["seat"].clone();
                    grant["seat_fallback"] = false.into();
                }
                self.grants.push(grant);
                if self.unattended {
                    self.approve(request["access"].as_str().unwrap());
                }
                let mut reply = self.status();
                reply["grant"] = number.into();
                reply
            }
            "status" => self.status(),
            "observe" => json!({"ok":true,"observation":"o-1","revision":REVISION,
                "image":{"format":"png","width":3,"height":2,"bytes":PICTURE.len()},
                "mapping":{"scale_120":180,"origin_px":[0,0],"logical_size":[2,1]},"windows":[]}),
            "image_read" => {
                let from = request["offset"].as_u64().unwrap() as usize;
                let to = (from + PIECE).min(PICTURE.len());
                json!({"ok":true,"data":BASE64_STANDARD.encode(&PICTURE[from..to]),
                    "next":(to < PICTURE.len()).then_some(to)})
            }
            "wait" => {
                self.changes += u64::from(self.restless);
                let revision = REVISION + self.changes;
                let reason = if request["for"] == "quiet" {
                    "quiet"
                } else if revision > request["since"].as_u64().unwrap() {
                    "changed"
                } else {
                    "timeout"
                };
                json!({"ok":true,"reason":reason,"revision":revision})
            }
            _ => json!({"ok":true}),
        }
    }

    fn approve(&mut self, access: &str) {
        for grant in self.grants.iter_mut().filter(|g| g["access"] == access) {
            grant["state"] = "active".into();
            grant["expires_ms"] = 599000.into();
            grant["ends_by"] = "unused".into();
            grant["epoch"] = if access == "screen" { 123 } else { 456 }.into();
            if self.no_separate_seat && grant["seat"] == "separate" {
                grant["seat"] = "existing".into();
                grant["seat_fallback"] = true.into();
            }
        }
    }

    fn status(&self) -> Value {
        json!({"ok":true,"revision":9,"grants":self.grants,"ended":self.ended})
    }
}

/// A kokeWM whose user answers when the test says so.
struct Fake {
    dir: TempDir,
    seen: Arc<(Mutex<Seen>, Condvar)>,
}

impl Fake {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("kokectl-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap();
        let fake = Self {
            dir,
            seen: Arc::default(),
        };
        fake.serve(&fake.socket().with_added_extension("agent"), "host");
        fake
    }

    fn socket(&self) -> PathBuf {
        self.dir.path().join("k.sock")
    }

    fn serve(&self, path: &Path, environment: &'static str) {
        let listener = UnixListener::bind(path).unwrap();
        let seen = self.seen.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                let pid = rustix::net::sockopt::socket_peercred(&stream).unwrap().pid;
                {
                    let mut seen = seen.0.lock().unwrap();
                    seen.connections += 1;
                    seen.open += 1;
                    seen.broker.get_or_insert(pid.as_raw_nonzero().get());
                    seen.streams.push(stream.try_clone().unwrap());
                }
                let seen = seen.clone();
                thread::spawn(move || {
                    converse(&stream, &seen, environment);
                    seen.0.lock().unwrap().open -= 1;
                    seen.1.notify_all();
                });
            }
        });
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kokectl"));
        command
            .args(args)
            .env_clear()
            .env("KOKEWM_SOCKET", self.socket())
            .env("XDG_RUNTIME_DIR", self.dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn start(&self, args: &[&str]) -> Child {
        self.command(args).spawn().unwrap()
    }

    fn run(&self, args: &[&str]) -> Output {
        self.start(args).wait_with_output().unwrap()
    }

    /// Runs `args`, which must succeed, and gives its output without the line's end.
    fn done(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim_end().into()
    }

    /// Runs `args`, which must exit with `code`, and gives what it said.
    fn fails(&self, args: &[&str], code: i32) -> String {
        let output = self.run(args);
        assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
        String::from_utf8(output.stderr).unwrap()
    }

    fn change(&self, change: impl FnOnce(&mut Seen)) {
        change(&mut self.seen.0.lock().unwrap());
        self.seen.1.notify_all();
    }

    fn until(&self, what: &str, ready: impl Fn(&Seen) -> bool) {
        let end = now() + PATIENCE;
        let mut seen = self.seen.0.lock().unwrap();
        while !ready(&seen) {
            let left = end.saturating_duration_since(now());
            assert!(!left.is_zero(), "never: {what}; {:?}", seen.requests);
            seen = self.seen.1.wait_timeout(seen, left).unwrap().0;
        }
    }

    /// The user approves the grant for `access`, once it was asked for.
    fn approve(&self, access: &str) {
        self.until(access, |s| s.grants.iter().any(|g| g["access"] == access));
        self.change(|s| s.approve(access));
    }

    /// The user takes back, or denies, the grant for `access`.
    fn end(&self, access: &str) {
        self.until(access, |s| s.grants.iter().any(|g| g["access"] == access));
        self.change(|s| s.grants.retain(|g| g["access"] != access));
    }

    /// The same, and kokeWM tells `reason` for it.
    fn end_because(&self, access: &str, reason: &str) {
        self.until(access, |s| s.grants.iter().any(|g| g["access"] == access));
        self.change(|s| {
            let ended = s.grants.extract_if(.., |g| g["access"] == access);
            let ended = ended.map(|g| json!({"grant":g["grant"],"reason":reason}));
            s.ended.extend(ended.collect::<Vec<_>>());
        });
    }

    /// A handle whose grants are both active.
    fn opened(&self) -> String {
        let handle = self.done(&["agent", "open", "--window", "1.1", "--screen", "--input"]);
        self.approve("screen");
        self.approve("input");
        self.done(&["agent", "wait", &handle, "--for", "active"]);
        handle
    }

    fn requests(&self, op: &str) -> Vec<Value> {
        let seen = self.seen.0.lock().unwrap();
        seen.requests
            .iter()
            .filter(|r| r["op"] == op)
            .cloned()
            .map(|mut request| {
                request.as_object_mut().unwrap().remove("id");
                request
            })
            .collect()
    }

    fn gone(&self) {
        self.until("the connection closes", |s| s.open == 0);
        let agents = self.dir.path().join("kokewm-agents");
        let end = now() + PATIENCE;
        let is_socket = |file: fs::DirEntry| file.path().extension().is_some_and(|e| e == "sock");
        while fs::read_dir(&agents).is_ok_and(|left| left.flatten().any(is_socket)) {
            assert!(now() < end, "the handle's socket stays");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Fake {
    /// Ends every broker the test left.
    fn drop(&mut self) {
        if let Ok(seen) = self.seen.0.lock() {
            for stream in &seen.streams {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
    }
}

fn converse(stream: &UnixStream, seen: &(Mutex<Seen>, Condvar), environment: &str) {
    let mut last = 0;
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        let request: Value = serde_json::from_str(&line).unwrap();
        let id = request["id"].as_u64().expect("every request has an id");
        assert!(id > last, "ids do not repeat");
        last = id;
        let mut reply = {
            let mut seen = seen.0.lock().unwrap();
            seen.requests.push(request.clone());
            seen.answer(&request, environment)
        };
        seen.1.notify_all();
        // kokeWM keeps a wait with time left until its subject changes, which none here does.
        if reply["reason"] == "timeout" && request["timeout_ms"] != 0 {
            continue;
        }
        reply["id"] = id.into();
        if (&*stream)
            .write_all(format!("{reply}\n").as_bytes())
            .is_err()
        {
            return;
        }
    }
}

#[test]
fn separate_processes_act_on_one_connection_until_the_handle_is_closed() {
    let fake = Fake::new();
    let handle = fake.done(&[
        "agent", "open", "--window", "1.1", "--screen", "--input", "--seat", "existing",
    ]);
    assert!(handle.len() == 32 && handle.bytes().all(|b| b.is_ascii_hexdigit()));
    // Consent to see comes first, and input is asked for only once it was given.
    fake.until("screen", |s| s.ops() == ["request"]);
    let early = fake.fails(&["agent", "click", &handle, "1", "2"], 1);
    assert!(early.contains("access_not_granted"), "{early}");
    fake.approve("screen");
    fake.approve("input");
    fake.done(&["agent", "wait", &handle, "--for", "active"]);
    assert_eq!(
        fake.requests("request"),
        [
            json!({"op":"request","window":"1.1","access":"screen"}),
            json!({"op":"request","window":"1.1","access":"input","seat":"existing"}),
        ]
    );

    fake.done(&[
        "agent",
        "click",
        &handle,
        "--observation",
        "o-1",
        "420",
        "180",
    ]);
    fake.done(&["agent", "scroll", &handle, "5", "6", "0", "-10.5"]);
    fake.done(&["agent", "type", &handle, "--hello"]);
    fake.done(&["agent", "chord", &handle, "ctrl+l"]);
    assert_eq!(
        fake.requests("click"),
        [
            json!({"op":"click","epoch":456,"observation":"o-1","x":420.0,"y":180.0,
            "button":272,"count":1})
        ]
    );
    assert_eq!(
        fake.requests("scroll_at"),
        [json!({"op":"scroll_at","epoch":456,"x":5.0,"y":6.0,"dx":0.0,"dy":-10.5})]
    );
    assert_eq!(
        fake.requests("text"),
        [json!({"op":"text","epoch":456,"text":"--hello"})]
    );
    assert_eq!(
        fake.requests("chord"),
        [json!({"op":"chord","epoch":456,"codes":[29,38]})]
    );
    let status = fake.done(&["agent", "status", &handle, "--json"]);
    let status: Value = serde_json::from_str(&status).unwrap();
    assert_eq!(status["grants"][1]["access"], "input");
    assert!(!status.to_string().contains("epoch"), "{status}");

    fake.done(&["agent", "close", &handle]);
    fake.gone();
    assert_eq!(fake.seen.0.lock().unwrap().connections, 1);
    let error = fake.fails(&["agent", "click", &handle, "1", "2"], 1);
    assert!(error.contains("handle"), "{error}");
    assert_eq!(
        fake.seen.0.lock().unwrap().connections,
        1,
        "never reconnects"
    );
}

#[test]
fn only_the_user_reaches_the_brokers_socket() {
    let fake = Fake::new();
    let handle = fake.opened();
    let dir = fake.dir.path().join("kokewm-agents");
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&dir.join(format!("{handle}.sock"))), 0o600);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    fake.fails(&["agent", "click", &handle, "1", "2"], 1);
    assert!(fake.requests("click").is_empty());
}

#[test]
fn a_denied_screen_request_is_not_repeated_or_followed_by_one_for_input() {
    let fake = Fake::new();
    let handle = fake.done(&["agent", "open", "--desktop", "--input", "--screen"]);
    let waiting = fake.start(&["agent", "wait", &handle, "--for", "active"]);
    fake.end("screen");
    fake.gone();
    assert_eq!(waiting.wait_with_output().unwrap().status.code(), Some(1));
    assert_eq!(
        fake.requests("request"),
        [json!({"op":"request","desktop":true,"access":"screen"})]
    );
}

#[test]
fn a_busy_kokewm_is_asked_for_input_again_but_a_refusal_is_final() {
    let fake = Fake::new();
    let handle = fake.done(&["agent", "open", "--window", "1.1", "--screen", "--input"]);
    fake.change(|s| s.refuse = Some(("request", "busy", 1)));
    fake.approve("screen");
    fake.approve("input");
    fake.done(&["agent", "wait", &handle, "--for", "active"]);
    assert_eq!(fake.requests("request").len(), 3);

    let fake = Fake::new();
    fake.change(|s| s.refuse = Some(("request", "target_unavailable", 1)));
    let error = fake.fails(&["agent", "open", "--window", "1.1", "--screen"], 1);
    assert!(error.contains("target_unavailable"), "{error}");
    fake.gone();
}

#[test]
fn an_observation_is_written_whole_and_its_revision_starts_the_next_wait() {
    let fake = Fake::new();
    let handle = fake.opened();
    let file = fake.dir.path().join("window.png");
    let path = file.to_str().unwrap();
    assert_eq!(fake.done(&["agent", "observe", &handle, "-o", path]), "o-1");
    assert_eq!(fs::read(&file).unwrap(), PICTURE);
    let read = fake.requests("image_read");
    assert_eq!(read.len(), PICTURE.len().div_ceil(PIECE));
    assert_eq!(
        read[1],
        json!({"op":"image_read","epoch":123,"observation":"o-1","offset":PIECE})
    );
    let told = fake.done(&["agent", "observe", &handle, "--json", "-o", path]);
    let told: Value = serde_json::from_str(&told).unwrap();
    assert_eq!(told["mapping"]["scale_120"], 180);

    let output = fake.run(&["agent", "observe", &handle, "-o", "-"]);
    assert_eq!(output.stdout, PICTURE);
    assert_eq!(output.stderr, b"o-1\n");

    // What changed since the observation counts, though it was before the wait.
    fake.change(|s| s.changes = 2);
    let changed = fake.done(&["agent", "wait", &handle, "--for", "change"]);
    assert_eq!(changed, "43");
}

#[test]
fn a_failed_observation_leaves_the_file_as_it_was() {
    let fake = Fake::new();
    let handle = fake.opened();
    let file = fake.dir.path().join("window.png");
    fs::write(&file, "the user's").unwrap();
    fake.change(|s| s.refuse = Some(("image_read", "inactive_grant", 1)));
    let error = fake.fails(
        &["agent", "observe", &handle, "-o", file.to_str().unwrap()],
        1,
    );
    assert!(error.contains("inactive_grant"), "{error}");
    assert_eq!(fs::read(&file).unwrap(), b"the user's");
}

#[test]
fn a_stale_click_is_refused_once_and_the_grants_stay() {
    let fake = Fake::new();
    let handle = fake.opened();
    fake.change(|s| s.refuse = Some(("click", "stale_observation", 1)));
    let click = ["agent", "click", &handle, "1", "2", "--observation", "o-1"];
    let error = fake.fails(&click, 1);
    assert!(error.contains("stale_observation"), "{error}");
    assert_eq!(fake.requests("click").len(), 1, "never tried again");
    fake.done(&click);
}

#[test]
fn a_drag_that_fails_midway_returns_control_instead_of_dropping() {
    let fake = Fake::new();
    let handle = fake.opened();
    let drag = [
        "agent", "drag", &handle, "0", "0", "80", "40", "--button", "right",
    ];
    fake.done(&drag);
    let buttons = fake.requests("button");
    assert_eq!(
        buttons,
        [
            json!({"op":"button","epoch":456,"button":273,"pressed":true}),
            json!({"op":"button","epoch":456,"button":273,"pressed":false}),
        ]
    );
    let moves = fake.requests("move");
    assert_eq!((&moves[0]["x"], &moves[0]["y"]), (&json!(0.0), &json!(0.0)));
    let last = moves.last().unwrap();
    assert_eq!((&last["x"], &last["y"]), (&json!(80.0), &json!(40.0)));

    fake.change(|s| s.requests.clear());
    let dragging = fake.start(&drag);
    fake.until("the press", |s| s.ops().contains(&"button"));
    fake.change(|s| s.refuse = Some(("move", "outside_target", 1)));
    let output = dragging.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(fake.requests("button").len(), 1, "no release is delivered");
    assert_eq!(
        fake.requests("release"),
        [json!({"op":"release","epoch":456})]
    );
}

#[test]
fn commands_given_at_once_are_carried_out_one_after_another() {
    let fake = Fake::new();
    let handle = fake.opened();
    let clicks: Vec<Child> = (0..8)
        .map(|x| fake.start(&["agent", "click", &handle, &x.to_string(), "0"]))
        .collect();
    for click in clicks {
        assert!(click.wait_with_output().unwrap().status.success());
    }
    let mut at: Vec<_> = fake
        .requests("click")
        .iter()
        .map(|r| r["x"].as_f64().unwrap() as u32)
        .collect();
    at.sort_unstable();
    assert_eq!(at, (0..8).collect::<Vec<_>>());
    assert_eq!(fake.seen.0.lock().unwrap().connections, 1);
}

/// How long a command may take that nothing has to hold up.
const PROMPT: Duration = Duration::from_secs(5);

#[test]
fn a_wait_for_consent_holds_up_no_other_command_even_if_its_client_went() {
    let fake = Fake::new();
    let handle = fake.done(&["agent", "open", "--window", "1.1", "--screen", "--input"]);
    let wait = [
        "agent",
        "wait",
        &handle,
        "--for",
        "active",
        "--timeout-ms",
        "120000",
    ];
    let mut abandoned = fake.start(&wait);
    let waiting = fake.start(&wait);
    thread::sleep(Duration::from_millis(300));
    let before = now();
    assert!(fake.done(&["agent", "status", &handle]).contains("pending"));
    abandoned.kill().unwrap();
    abandoned.wait().unwrap();
    assert!(fake.done(&["agent", "status", &handle]).contains("pending"));
    assert!(before.elapsed() < PROMPT, "{:?}", before.elapsed());
    fake.approve("screen");
    fake.approve("input");
    let output = waiting.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// Starts a wait for a change that does not come, for as long as kokectl takes one.
fn long_wait(fake: &Fake, handle: &str) -> Child {
    let since = (REVISION + 5).to_string();
    let waiting = fake.start(&[
        "agent",
        "wait",
        handle,
        "--for",
        "change",
        "--since",
        &since,
        "--timeout-ms",
        "30000",
    ]);
    fake.until("the wait", |s| s.ops().contains(&"wait"));
    waiting
}

#[test]
fn an_abandoned_wait_takes_nothing_from_the_next_one() {
    let fake = Fake::new();
    let handle = fake.opened();
    let mut abandoned = long_wait(&fake, &handle);
    abandoned.kill().unwrap();
    abandoned.wait().unwrap();
    let before = now();
    fake.done(&[
        "agent",
        "wait",
        &handle,
        "--for",
        "quiet",
        "--timeout-ms",
        "3000",
    ]);
    assert!(before.elapsed() < PROMPT, "{:?}", before.elapsed());
}

#[test]
fn waits_and_other_commands_go_on_beside_each_other() {
    let fake = Fake::new();
    let handle = fake.opened();
    let waiting = long_wait(&fake, &handle);
    let file = fake.dir.path().join("window.png");
    fake.done(&["agent", "click", &handle, "1", "2"]);
    fake.done(&[
        "agent",
        "wait",
        &handle,
        "--for",
        "quiet",
        "--timeout-ms",
        "3000",
    ]);
    fake.done(&["agent", "observe", &handle, "-o", file.to_str().unwrap()]);
    // Neither the other commands nor a change up to its revision end the first wait.
    fake.change(|s| s.changes = 5);
    fake.done(&[
        "agent",
        "wait",
        &handle,
        "--for",
        "change",
        "--timeout-ms",
        "3000",
    ]);
    fake.change(|s| s.changes = 6);
    let output = waiting.wait_with_output().unwrap();
    assert_eq!(output.stdout, b"47\n", "{output:?}");
}

#[test]
fn a_restless_window_is_never_quiet_and_a_still_one_not_before_its_time() {
    let fake = Fake::new();
    let handle = fake.opened();
    fake.change(|s| s.restless = true);
    let quiet = |timeout| {
        [
            "agent",
            "wait",
            &handle,
            "--for",
            "quiet",
            "--quiet-ms",
            "600",
            "--timeout-ms",
            timeout,
        ]
    };
    assert!(fake.fails(&quiet("1200"), 1).contains("timeout"));
    fake.change(|s| s.restless = false);
    let before = now();
    fake.done(&quiet("5000"));
    assert!(before.elapsed() >= Duration::from_millis(600));
}

#[test]
fn a_wait_ends_with_the_grant_it_sees_by() {
    let fake = Fake::new();
    let handle = fake.opened();
    let waiting = long_wait(&fake, &handle);
    fake.end("screen");
    let output = waiting.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("ended"));
}

#[test]
fn close_ends_a_wait_and_its_connection() {
    let fake = Fake::new();
    let handle = fake.opened();
    let waiting = fake.start(&[
        "agent", "wait", &handle, "--for", "change", "--since", "999",
    ]);
    fake.until("the wait", |s| s.ops().contains(&"wait"));
    let before = now();
    fake.done(&["agent", "close", &handle]);
    assert!(before.elapsed() < Duration::from_secs(5));
    assert_eq!(waiting.wait_with_output().unwrap().status.code(), Some(1));
    fake.gone();
}

#[test]
fn the_connection_ends_with_the_broker_and_the_broker_with_its_grants() {
    let fake = Fake::new();
    let handle = fake.opened();
    let broker = fake.seen.0.lock().unwrap().broker.unwrap();
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(broker).unwrap(),
        rustix::process::Signal::KILL,
    )
    .unwrap();
    fake.until("the connection closes", |s| s.open == 0);
    fake.fails(&["agent", "status", &handle], 1);

    let fake = Fake::new();
    fake.opened();
    fake.end("screen");
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(fake.seen.0.lock().unwrap().open, 1, "input is still held");
    fake.end("input");
    fake.gone();
}

#[test]
fn a_bad_handle_connects_to_nothing() {
    let fake = Fake::new();
    for handle in ["0123456789abcdef0123456789abcdef", "../k", "x"] {
        fake.fails(&["agent", "click", handle, "1", "2"], 1);
    }
    assert_eq!(fake.seen.0.lock().unwrap().connections, 0);
}

#[test]
fn another_environment_or_protocol_is_refused_before_anything_is_requested() {
    let fake = Fake::new();
    let path = fake.dir.path().join("d.sock");
    fake.serve(&path.with_added_extension("agent"), "dedicated");
    let output = fake
        .command(&["agent", "open", "--desktop", "--screen"])
        .env("KOKEWM_SOCKET", &path)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("dedicated"));
    assert!(fake.requests("request").is_empty());

    fake.change(|s| s.refuse = Some(("hello", "invalid_request", 1)));
    fake.fails(&["agent", "open", "--desktop", "--screen"], 1);
    assert!(fake.requests("request").is_empty());

    let output = fake
        .command(&["agent", "open", "--desktop", "--screen"])
        .env("KOKEWM_SOCKET", fake.dir.path().join("none"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        error.contains("none.agent") && error.contains("[agent] control = true"),
        "{error}"
    );
}

#[test]
fn an_agents_name_is_told_in_the_greeting_of_its_broker() {
    let fake = Fake::new();
    let output = fake.run(&[
        "agent",
        "open",
        "--window",
        "1.1",
        "--screen",
        "--name",
        "Claude Code",
    ]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        fake.requests("hello"),
        [json!({"op":"hello","version":2,"name":"Claude Code"})]
    );
}

#[test]
fn a_kokewm_that_refuses_the_name_is_greeted_again_without_it() {
    let open = ["agent", "open", "--desktop", "--screen", "--name", "Claude"];
    let fake = Fake::new();
    fake.change(|s| s.refuse = Some(("hello", "invalid_request", 1)));
    let output = fake.run(&open);
    assert!(output.status.success(), "{output:?}");
    let said = String::from_utf8(output.stderr).unwrap();
    assert_eq!(said.lines().count(), 1, "{said}");
    assert!(
        said.contains("name") && said.contains("the fake refuses"),
        "{said}"
    );
    assert_eq!(
        fake.requests("hello"),
        [
            json!({"op":"hello","version":2,"name":"Claude"}),
            json!({"op":"hello","version":2}),
        ]
    );
    assert_eq!(fake.seen.0.lock().unwrap().connections, 1);

    // Only the name can be at fault, and only once.
    for (code, times, hellos) in [("invalid_request", 2, 2), ("locked", 1, 1)] {
        let fake = Fake::new();
        fake.change(|s| s.refuse = Some(("hello", code, times)));
        assert!(fake.fails(&open, 1).contains(code));
        assert_eq!(fake.requests("hello").len(), hellos, "{code}");
        assert!(fake.requests("request").is_empty());
    }
}

/// What a command that succeeds says besides its output, which must be `lines` lines.
fn says(fake: &Fake, args: &[&str], lines: usize) -> (String, String) {
    let output = fake.run(args);
    assert!(output.status.success(), "{output:?}");
    let said = String::from_utf8(output.stderr).unwrap();
    assert_eq!(said.lines().count(), lines, "{args:?}: {said}");
    (String::from_utf8(output.stdout).unwrap(), said)
}

#[test]
fn input_is_asked_for_through_the_users_seat_unless_a_separate_one_is_named() {
    for (options, target, seat) in [
        (
            &["--window", "1.1"][..],
            json!({"window":"1.1"}),
            "existing",
        ),
        (&["--desktop"], json!({"desktop":true}), "existing"),
        (
            &["--window", "1.1", "--seat", "separate"],
            json!({"window":"1.1"}),
            "separate",
        ),
    ] {
        let fake = Fake::new();
        fake.done(&[&["agent", "open", "--input"], options].concat());
        let mut expected = json!({"op":"request","access":"input","seat":seat});
        for (field, value) in target.as_object().unwrap() {
            expected[field] = value.clone();
        }
        assert_eq!(fake.requests("request"), [expected]);
    }
}

#[test]
fn a_separate_seat_that_falls_back_to_the_users_is_said_as_soon_as_it_is_known() {
    let open = [
        "agent", "open", "--window", "1.1", "--input", "--seat", "separate",
    ];
    let wait = |fake: &Fake, handle: &str, lines| {
        says(fake, &["agent", "wait", handle, "--for", "active"], lines).1
    };
    let fake = Fake::new();
    fake.change(|s| s.no_separate_seat = true);
    let (handle, _) = says(&fake, &open, 0);
    let handle = handle.trim_end();
    fake.approve("input");
    assert!(wait(&fake, handle, 1).contains("existing"));
    let status = fake.done(&["agent", "status", handle, "--json"]);
    let status: Value = serde_json::from_str(&status).unwrap();
    let input = &status["grants"][0];
    assert_eq!(
        (&input["seat"], &input["seat_fallback"]),
        (&json!("existing"), &json!(true))
    );

    let fake = Fake::new();
    fake.change(|s| (s.no_separate_seat, s.unattended) = (true, true));
    let (handle, said) = says(&fake, &open, 1);
    assert!(said.contains("existing"), "{said}");
    assert_eq!(
        handle.trim_end().len(),
        32,
        "the output is the handle alone"
    );

    // One that can be had is nothing to speak of.
    let fake = Fake::new();
    let (handle, _) = says(&fake, &open, 0);
    fake.approve("input");
    wait(&fake, handle.trim_end(), 0);
}

#[test]
fn a_command_whose_grant_ended_says_why() {
    let fake = Fake::new();
    let handle = fake.opened();
    fake.end_because("input", "taken_back");
    // Before the broker has looked again, and after.
    for _ in 0..2 {
        for action in [
            &["agent", "click", &handle, "1", "2"][..],
            &["agent", "drag", &handle, "1", "2", "3", "4"],
        ] {
            let error = fake.fails(action, 1);
            assert!(
                error.contains("inactive_grant") && error.contains("taken_back"),
                "{error}"
            );
        }
        thread::sleep(Duration::from_millis(600));
    }
    let status = fake.done(&["agent", "status", &handle, "--json"]);
    let status: Value = serde_json::from_str(&status).unwrap();
    assert_eq!(status["ended"], json!([{"grant":13,"reason":"taken_back"}]));
    let status = fake.done(&["agent", "status", &handle]);
    assert!(
        status.contains("13") && status.contains("taken_back"),
        "{status}"
    );

    let waiting = long_wait(&fake, &handle);
    fake.end_because("screen", "a_new_reason");
    let output = waiting.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("a_new_reason"), "{error}");
}

#[test]
fn a_wait_for_consent_says_why_there_will_be_none() {
    for reason in ["denied", "seat_unsupported"] {
        let fake = Fake::new();
        let handle = fake.done(&[
            "agent", "open", "--window", "1.1", "--screen", "--input", "--seat", "separate",
        ]);
        fake.approve("screen");
        let waiting = fake.start(&["agent", "wait", &handle, "--for", "active"]);
        fake.end_because("input", reason);
        let output = waiting.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(
            error.contains(&format!("the input grant ended: {reason} (")),
            "{error}"
        );
    }
}

#[test]
fn a_handle_that_ended_with_its_grants_still_says_why() {
    let fake = Fake::new();
    let open = ["agent", "open", "--window", "1.1", "--input"];
    let handle = fake.done(&open);
    fake.approve("input");
    fake.done(&["agent", "wait", &handle, "--for", "active"]);
    fake.end_because("input", "taken_back");
    fake.gone();
    for command in [
        &["agent", "click", &handle, "1", "2"][..],
        &["agent", "status", &handle],
        &["agent", "wait", &handle, "--for", "active"],
    ] {
        let error = fake.fails(command, 1);
        assert!(
            error.contains("the input grant ended: taken_back ("),
            "{error}"
        );
        assert_eq!(error.lines().count(), 1, "{error}");
    }

    let fake = Fake::new();
    let handle = fake.opened();
    fake.end_because("input", "expired");
    fake.end_because("screen", "taken_back");
    fake.gone();
    let error = fake.fails(&["agent", "status", &handle], 1);
    assert!(
        error.contains("expired") && error.contains("taken_back"),
        "{error}"
    );

    // Neither what kokeWM does not tell nor what the agent closed is given a reason.
    let fake = Fake::new();
    let handle = fake.done(&open);
    fake.end("input");
    fake.gone();
    let error = fake.fails(&["agent", "status", &handle], 1);
    assert!(error.contains("may have ended"), "{error}");
    let handle = fake.done(&open);
    fake.done(&["agent", "close", &handle]);
    fake.gone();
    let error = fake.fails(&["agent", "status", &handle], 1);
    assert!(error.contains("may have ended"), "{error}");
}

#[test]
fn a_scroll_by_notches_names_its_unit() {
    let fake = Fake::new();
    let handle = fake.opened();
    fake.done(&["agent", "scroll", &handle, "5", "6", "0", "-3", "--notches"]);
    assert_eq!(
        fake.requests("scroll_at"),
        [json!({"op":"scroll_at","epoch":456,"x":5.0,"y":6.0,"dx":0,"dy":-3,"unit":"notch"})]
    );
}

#[test]
fn a_missing_session_never_falls_back_to_the_host() {
    let fake = Fake::new();
    let id = "0123456789abcdef0123456789abcdef";
    let error = fake.fails(
        &["agent", "open", "--desktop", "--screen", "--session", id],
        3,
    );
    assert!(!error.contains("config.toml"), "{error}");
    fake.fails(&["agent", "run", "--session", id, "--", "true"], 3);
    fake.fails(&["agent", "run", "--session", "../x", "--", "true"], 2);
    assert_eq!(fake.seen.0.lock().unwrap().connections, 0);
}

#[test]
fn an_offer_names_its_access_only_on_a_version_2_connection() {
    let fake = Fake::new();
    for access in ["screen", "input"] {
        fake.done(&["agent", "offer", "5", "--window", "1.1", "--access", access]);
    }
    let hello = json!({"op":"hello","version":2});
    assert_eq!(fake.requests("hello"), [hello.clone(), hello]);
    assert_eq!(
        fake.requests("offer"),
        [
            // Seeing takes no seat.
            json!({"op":"offer","peer":5,"window":"1.1","access":"screen"}),
            json!({"op":"offer","peer":5,"window":"1.1","access":"input","seat":"existing"}),
        ]
    );
}

#[test]
fn joint_open_retries_busy_and_keeps_only_its_own_grants() {
    let fake = Fake::new();
    fake.change(|s| {
        s.joint = true;
        s.refuse = Some(("request", "busy", 1));
    });
    let handle = fake.opened();
    assert_eq!(
        fake.requests("request"),
        vec![json!({"op":"request","window":"1.1","seat":"existing","access":"both"}); 2]
    );
    fake.end_because("input", "away");
    fake.change(|s| {
        s.grants
            .push(json!({"grant":99,"access":"input","epoch":999,"state":"active"}));
        s.ended.push(json!({"grant":98,"reason":"expired"}));
    });
    let status = fake.done(&["agent", "status", &handle, "--json"]);
    let status: Value = serde_json::from_str(&status).unwrap();
    assert_eq!(status["grants"].as_array().unwrap().len(), 1);
    assert_eq!(status["grants"][0]["grant"], 12);
    assert_eq!(status["ended"], json!([{"grant":13,"reason":"away"}]));
    fake.change(|s| {
        s.ended = (100..116)
            .map(|grant| json!({"grant":grant,"reason":"denied"}))
            .collect();
    });
    let later = fake.done(&["agent", "status", &handle, "--json"]);
    let later: Value = serde_json::from_str(&later).unwrap();
    assert_eq!(later["ended"], status["ended"]);
    let status = fake.done(&["agent", "status", &handle]);
    assert!(
        status.contains("ENDS_BY")
            && status.contains("599\t1.1\tunused")
            && status.contains("away (")
            && !status.lines().any(|line| line.starts_with("99\t"))
            && !status.contains("grant 98 ended"),
        "{status}"
    );
    assert!(
        fake.fails(&["agent", "type", &handle, "x"], 1)
            .contains("away")
    );
    fake.done(&[
        "agent",
        "observe",
        &handle,
        "-o",
        fake.dir.path().join("seen.png").to_str().unwrap(),
    ]);
    fake.end_because("screen", "unused");
    fake.gone();
    let last = fake.fails(&["agent", "status", &handle], 1);
    assert!(
        last.contains("unused (") && last.contains("away ("),
        "{last}"
    );
}

#[test]
fn a_joint_request_never_downgrades() {
    for omit in [Some("screen_grant"), Some("grants"), None] {
        let fake = Fake::new();
        fake.change(|s| {
            s.joint = true;
            s.omit = omit;
            if omit.is_none() {
                s.refuse = Some(("request", "locked", 1));
            }
        });
        fake.fails(&["agent", "open", "--desktop", "--screen", "--input"], 1);
        assert_eq!(fake.requests("request").len(), 1);
        assert_eq!(fake.requests("request")[0]["access"], "both");
    }
}

#[test]
fn a_joint_offer_needs_the_capability() {
    let args = ["agent", "offer", "8", "--desktop", "--access", "both"];
    let fake = Fake::new();
    assert!(fake.fails(&args, 1).contains("joint_request"));
    assert!(fake.requests("offer").is_empty());
    let fake = Fake::new();
    fake.change(|s| s.joint = true);
    fake.done(&args);
    assert_eq!(
        fake.requests("offer"),
        [json!({"op":"offer","peer":8,"desktop":true,"access":"both","seat":"existing"})]
    );
}

#[test]
fn joint_denial_leaves_no_pending_retry() {
    let fake = Fake::new();
    fake.change(|s| s.joint = true);
    let handle = fake.done(&["agent", "open", "--desktop", "--screen", "--input"]);
    fake.end_because("screen", "denied");
    fake.end_because("input", "denied");
    fake.gone();
    let error = fake.fails(&["agent", "status", &handle], 1);
    assert!(
        error.contains("screen grant ended: denied") && error.contains("input grant ended: denied"),
        "{error}"
    );
    assert_eq!(fake.requests("request").len(), 1);
}

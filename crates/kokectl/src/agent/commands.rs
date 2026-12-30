// SPDX-License-Identifier: GPL-3.0-or-later
//! The agent commands: their arguments, and what each prints. Those that take a handle send
//! one command to its broker; they never connect to a kokeWM themselves.

#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::io::{self, BufReader, Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail, ensure};
use koke_ipc::{LineCodec, Value};

use super::broker::{self, Failure, Wanted};
use super::connection::{
    CallError, Connection, MAX_REPLY, MAX_REQUEST, object, read_message, refusal,
};
use super::end_reason;
use super::endpoint::{Endpoint, is_token};
use super::keys;
use super::last_words;
use super::private_dir::PrivateDir;
use super::session::{self, SessionCommand};
use crate::Outcome;
use crate::shot::ShotOutput;
use crate::table;

/// The hidden command that `agent open` runs as the handle's broker.
const BROKER: &str = "__broker";
/// How long a command may take besides its own wait: those queued before it come first.
const PATIENCE: Duration = Duration::from_secs(60);
/// The longest wait kokeWM takes, and the longest for the user's consent.
const MAX_WAIT: u64 = 30_000;
const MAX_CONSENT_WAIT: u64 = 120_000;
/// The seat of input when none is named. It is always told: an older kokeWM takes input to a
/// window without one as input through a separate seat.
const DEFAULT_SEAT: &str = "existing";
/// The most notches of a wheel in one scroll, each way.
const MAX_NOTCHES: i64 = 64;

#[derive(Debug, PartialEq)]
pub(crate) enum AgentCommand {
    Run {
        endpoint: Endpoint,
        dotnet: bool,
        argv: Vec<OsString>,
    },
    Session(SessionCommand),
    List,
    Offer {
        request: Value,
    },
    /// Leave a broker that asks for these grants, and print its handle.
    Open(Open),
    /// Be that broker.
    Broker(Open),
    /// Send `request` to the broker of `handle`.
    Act {
        handle: String,
        request: Value,
        show: Show,
    },
}

#[derive(Debug, PartialEq)]
pub(crate) struct Open {
    endpoint: Endpoint,
    window: Option<String>,
    screen: bool,
    input: bool,
    seat: Option<&'static str>,
    name: Option<String>,
}

/// What an answered command prints.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Show {
    Nothing,
    /// The revision a wait ended at. One that ended for another reason failed.
    Wait,
    Status {
        json: bool,
    },
    /// The observation, its picture written to `to`.
    Observation {
        to: ShotOutput,
        json: bool,
    },
}

/// The command of the arguments after `agent`; `None` if there is no such command, and an
/// error if its arguments are wrong. `run` and `session` take words that are not Unicode.
fn parse_program(args: &[OsString]) -> Option<Result<AgentCommand, String>> {
    match args.first()?.to_str()? {
        "session" if !asks_for_help(args) => {
            Some(session::parse(&args[1..]).map(AgentCommand::Session))
        }
        "run" => {
            let separator = args.iter().position(|a| a == "--")?;
            Some(parse_run(&args[1..separator], &args[separator + 1..]))
        }
        _ => None,
    }
}

fn asks_for_help(args: &[OsString]) -> bool {
    !args.iter().any(|a| a == "--") && args.last().is_some_and(|a| a == "--help" || a == "-h")
}

fn parse_run(options: &[OsString], argv: &[OsString]) -> Result<AgentCommand, String> {
    if argv.first().is_none_or(|program| program.is_empty()) {
        return Err("agent run needs a command after --".into());
    }
    let options = options
        .iter()
        .map(|o| o.to_str().ok_or_else(|| format!("{o:?} is not Unicode")))
        .collect::<Result<Vec<_>, _>>()?;
    let given = Arguments::split(&options, &["--session"], &["--dotnet"])?;
    given.values::<0>("agent run", "options before --")?;
    Ok(AgentCommand::Run {
        endpoint: given.endpoint()?,
        dotnet: given.has("--dotnet"),
        argv: argv.to_vec(),
    })
}

/// The command of the words after `agent`.
fn parse(words: &[&str]) -> Result<AgentCommand, String> {
    match words {
        ["list"] => Ok(AgentCommand::List),
        ["offer", rest @ ..] => parse_offer(rest),
        ["open", rest @ ..] => parse_open(rest).map(AgentCommand::Open),
        [BROKER, rest @ ..] => parse_open(rest).map(AgentCommand::Broker),
        [op, handle, rest @ ..] => parse_act(op, rest).map(|(request, show)| AgentCommand::Act {
            handle: (*handle).into(),
            request,
            show,
        }),
        _ => Err(format!(
            "unknown command {:?}",
            format!("agent {}", words.join(" "))
        )),
    }
}

fn parse_offer(rest: &[&str]) -> Result<AgentCommand, String> {
    let given = Arguments::split(rest, &["--window", "--seat", "--access"], &["--desktop"])?;
    let [peer] = given.values("agent offer", "a peer number")?;
    let peer = peer
        .parse::<u64>()
        .ok()
        .filter(|&n| n != 0)
        .ok_or("agent offer needs a positive peer number")?;
    let mut request = object([("op", "offer".into()), ("peer", peer.into())]);
    target(&mut request, given.window("agent offer")?.as_deref());
    let access = given.one_of("--access", &table::ACCESSES)?;
    let seat = given
        .one_of("--seat", &table::SEATS)?
        .or((access != Some("screen")).then_some(DEFAULT_SEAT));
    for (field, value) in [("seat", seat), ("access", access)] {
        if let Some(value) = value {
            request[field] = value.into();
        }
    }
    Ok(AgentCommand::Offer { request })
}

fn parse_open(rest: &[&str]) -> Result<Open, String> {
    let given = Arguments::split(
        rest,
        &["--window", "--seat", "--session", "--name"],
        &["--desktop", "--screen", "--input"],
    )?;
    given.values::<0>("agent open", "options only")?;
    let open = Open {
        endpoint: given.endpoint()?,
        window: given.window("agent open")?,
        screen: given.has("--screen"),
        input: given.has("--input"),
        seat: given.one_of("--seat", &table::SEATS)?,
        name: given.get("--name").map(Into::into),
    };
    if !open.screen && !open.input {
        return Err("agent open needs --screen, --input or both".into());
    }
    if open.seat.is_some() && !open.input {
        return Err("--seat is for --input".into());
    }
    Ok(open)
}

/// The request to a broker, and what to print of its answer.
fn parse_act(op: &str, rest: &[&str]) -> Result<(Value, Show), String> {
    let name = format!("agent {op}");
    let point = |given: &Arguments<'_>, op: &str, names: &[&str], values: &[&str]| {
        let mut request = object([("op", op.into())]);
        for (name, value) in names.iter().zip(values) {
            request[*name] = number(value)?.into();
        }
        if let Some(observation) = given.get("--observation") {
            request["observation"] = observation.into();
        }
        Ok::<_, String>(request)
    };
    let request = match op {
        "status" => {
            let given = Arguments::split(rest, &[], &["--json"])?;
            given.values::<0>(&name, "a handle")?;
            let json = given.has("--json");
            return Ok((object([("op", op.into())]), Show::Status { json }));
        }
        "observe" => {
            let given = Arguments::split(rest, &["-o"], &["--json"])?;
            given.values::<0>(&name, "a handle")?;
            let json = given.has("--json");
            let to = match given.get("-o") {
                Some("-") if json => return Err("--json needs -o FILE, not -o -".into()),
                Some("-") => ShotOutput::Stdout,
                Some(file) if !file.starts_with('-') => ShotOutput::File(file.into()),
                _ => return Err("agent observe needs -o FILE (or -o -)".into()),
            };
            return Ok((object([("op", op.into())]), Show::Observation { to, json }));
        }
        "wait" => return Ok((parse_wait(rest)?, Show::Wait)),
        "close" => {
            Arguments::split(rest, &[], &[])?.values::<0>(&name, "a handle")?;
            object([("op", op.into())])
        }
        "type" => match rest {
            [text] if !text.is_empty() => object([("op", "text".into()), ("text", (*text).into())]),
            _ => return Err("agent type needs a handle and one text".into()),
        },
        "chord" => {
            let given = Arguments::split(rest, &[], &[])?;
            let [keys] = given.values(&name, "a handle and KEY[+KEY...]")?;
            let codes = keys::chord(keys)
                .ok_or_else(|| format!("agent chord: {keys:?} is not KEY[+KEY...]"))?;
            object([("op", op.into()), ("codes", codes.into())])
        }
        "move" => {
            let given = Arguments::split(rest, &["--observation"], &[])?;
            let at = given.values::<2>(&name, "a handle, X and Y")?;
            point(&given, op, &["x", "y"], &at)?
        }
        "click" => {
            let given = Arguments::split(rest, &["--observation", "--button", "--count"], &[])?;
            let at = given.values::<2>(&name, "a handle, X and Y")?;
            let mut request = point(&given, op, &["x", "y"], &at)?;
            request["button"] = given.button()?.into();
            request["count"] = given.whole("--count")?.unwrap_or(1).into();
            request
        }
        "scroll" => {
            let given = Arguments::split(rest, &["--observation"], &["--notches"])?;
            let [x, y, dx, dy] = given.values(&name, "a handle, X, Y, DX and DY")?;
            if given.has("--notches") {
                let mut request = point(&given, "scroll_at", &["x", "y"], &[x, y])?;
                request["dx"] = notches(dx)?.into();
                request["dy"] = notches(dy)?.into();
                request["unit"] = "notch".into();
                request
            } else {
                point(
                    &given,
                    "scroll_at",
                    &["x", "y", "dx", "dy"],
                    &[x, y, dx, dy],
                )?
            }
        }
        "drag" => {
            let given = Arguments::split(rest, &["--observation", "--button"], &[])?;
            let ends = given.values::<4>(&name, "a handle, X1, Y1, X2 and Y2")?;
            let mut request = point(&given, op, &["x", "y", "to_x", "to_y"], &ends)?;
            request["button"] = given.button()?.into();
            request
        }
        _ => return Err(format!("unknown command {name:?}")),
    };
    Ok((request, Show::Nothing))
}

fn parse_wait(rest: &[&str]) -> Result<Value, String> {
    let given = Arguments::split(
        rest,
        &["--for", "--since", "--quiet-ms", "--timeout-ms"],
        &[],
    )?;
    given.values::<0>("agent wait", "a handle")?;
    let what = given
        .one_of("--for", &table::WAITS)?
        .ok_or("agent wait needs --for active, change or quiet")?;
    let mut request = object([("op", "wait".into()), ("for", what.into())]);
    let (longest, usual) = if what == "active" {
        (MAX_CONSENT_WAIT, 70_000)
    } else {
        (MAX_WAIT, 10_000)
    };
    let timeout = given.whole("--timeout-ms")?.unwrap_or(usual);
    if timeout > longest {
        return Err(format!("--timeout-ms is at most {longest} for {what}"));
    }
    request["timeout_ms"] = timeout.into();
    match (what, given.whole("--quiet-ms")?) {
        ("quiet", quiet) => request["quiet_ms"] = quiet.unwrap_or(400).into(),
        (_, Some(_)) => return Err("--quiet-ms is for --for quiet".into()),
        _ => {}
    }
    if let Some(since) = given.get("--since") {
        if what != "change" {
            return Err("--since is for --for change".into());
        }
        let since = since
            .parse::<u64>()
            .map_err(|_| "--since needs a revision")?;
        request["since"] = since.into();
    }
    Ok(request)
}

fn number(text: &str) -> Result<f64, String> {
    text.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .ok_or_else(|| format!("{text:?} is not a number"))
}

fn notches(text: &str) -> Result<i64, String> {
    text.parse::<i64>()
        .ok()
        .filter(|n| (-MAX_NOTCHES..=MAX_NOTCHES).contains(n))
        .ok_or_else(|| {
            format!("{text:?} is not a whole number of notches, {MAX_NOTCHES} at most each way")
        })
}

fn target(request: &mut Value, window: Option<&str>) {
    match window {
        Some(window) => request["window"] = window.into(),
        None => request["desktop"] = true.into(),
    }
}

/// A command's words, told apart: values, options with a value (`--name VALUE` or
/// `--name=VALUE`), and switches, each at most once and in any order.
struct Arguments<'a> {
    values: Vec<&'a str>,
    options: Vec<(&'a str, &'a str)>,
    switches: Vec<&'a str>,
}

impl<'a> Arguments<'a> {
    fn split(words: &[&'a str], options: &[&str], switches: &[&str]) -> Result<Self, String> {
        let mut given = Self {
            values: Vec::new(),
            options: Vec::new(),
            switches: Vec::new(),
        };
        let mut words = words.iter();
        while let Some(&word) = words.next() {
            let (name, inline) = match word.split_once('=') {
                Some((name, value)) if name.starts_with("--") => (name, Some(value)),
                _ => (word, None),
            };
            if given.has(name) || given.get(name).is_some() {
                return Err(format!("{name} is given twice"));
            }
            if options.contains(&name) {
                let value = inline
                    .or_else(|| words.next().copied())
                    .filter(|value| !value.is_empty() && !value.starts_with("--"))
                    .ok_or_else(|| format!("{name} needs a value"))?;
                given.options.push((name, value));
            } else if switches.contains(&word) {
                given.switches.push(word);
            } else if word.starts_with("--") || word == "-o" {
                return Err(format!("unexpected {word:?}"));
            } else {
                given.values.push(word);
            }
        }
        Ok(given)
    }

    fn get(&self, name: &str) -> Option<&'a str> {
        let (_, value) = self.options.iter().find(|(n, _)| *n == name)?;
        Some(value)
    }

    fn has(&self, switch: &str) -> bool {
        self.switches.contains(&switch)
    }

    fn values<const N: usize>(&self, command: &str, needs: &str) -> Result<[&'a str; N], String> {
        self.values
            .as_slice()
            .try_into()
            .map_err(|_| format!("{command} needs {needs}"))
    }

    fn one_of(&self, name: &str, all: &[&'static str]) -> Result<Option<&'static str>, String> {
        self.get(name)
            .map(|value| {
                all.iter()
                    .copied()
                    .find(|&one| one == value)
                    .ok_or_else(|| format!("{name} needs one of {}", all.join(", ")))
            })
            .transpose()
    }

    /// A whole number above 0.
    fn whole(&self, name: &str) -> Result<Option<u64>, String> {
        self.get(name)
            .map(|value| {
                value
                    .parse()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("{name} needs a whole number above 0"))
            })
            .transpose()
    }

    fn button(&self) -> Result<u32, String> {
        Ok(match self.one_of("--button", &table::BUTTONS)? {
            Some("right") => 273,
            Some("middle") => 274,
            _ => 272,
        })
    }

    /// The one target: a window, or none for the desktop.
    fn window(&self, command: &str) -> Result<Option<String>, String> {
        match (self.get("--window"), self.has("--desktop")) {
            (Some(id), false) if !id.starts_with('-') => Ok(Some(id.into())),
            (None, true) => Ok(None),
            _ => Err(format!("{command} needs --window WINDOW or --desktop")),
        }
    }

    fn endpoint(&self) -> Result<Endpoint, String> {
        let Some(id) = self.get("--session") else {
            return Ok(Endpoint::Host);
        };
        Endpoint::session(id).ok_or_else(|| format!("{id:?} is not a session's identifier"))
    }
}

impl AgentCommand {
    /// See [`parse_program`].
    pub(crate) fn parse_program(args: &[OsString]) -> Option<Result<Self, String>> {
        parse_program(args)
    }

    /// See [`parse`].
    pub(crate) fn parse(words: &[&str]) -> Result<Self, String> {
        parse(words)
    }

    /// Carries out the command and prints its outcome.
    pub(crate) fn execute(self) -> Outcome {
        let done = match self {
            // It tells its own failures.
            Self::Session(command) => {
                return if command.execute() {
                    Outcome::Done
                } else {
                    Outcome::Refused
                };
            }
            Self::Broker(open) => return serve(&open),
            Self::Open(open) => return start(&open),
            Self::Run {
                endpoint,
                dotnet,
                argv,
            } => connected(&endpoint).and_then(|stream| {
                // Checked on this very connection, once the agent greets it.
                let environment =
                    matches!(endpoint, Endpoint::Session(_)).then(|| endpoint.environment());
                super::run_isolated(&argv, dotnet, stream, environment).map_err(Failure::Refused)
            }),
            Self::List => {
                connected(&Endpoint::Host).and_then(|stream| list(stream).map_err(Failure::Refused))
            }
            Self::Offer { request } => connected(&Endpoint::Host)
                .and_then(|stream| offer(stream, &request).map_err(Failure::Refused)),
            Self::Act {
                handle,
                request,
                show,
            } => act(&handle, &request, &show).map_err(Failure::Refused),
        };
        match done {
            Ok(()) => Outcome::Done,
            Err(failure) => {
                let (outcome, why) = told(failure);
                eprintln!("kokectl: {why:#}");
                outcome
            }
        }
    }
}

fn told(failure: Failure) -> (Outcome, anyhow::Error) {
    match failure {
        Failure::Unreachable(why) => (Outcome::Unreachable, why),
        Failure::Refused(why) => (Outcome::Refused, why),
    }
}

/// A connection to `endpoint` on which nothing was sent.
fn connected(endpoint: &Endpoint) -> Result<UnixStream, Failure> {
    endpoint.connect().map_err(Failure::Unreachable)
}

/// One request and its reply on `stream`, as version 1 has them.
fn ask_plain(mut stream: UnixStream, request: &Value) -> anyhow::Result<Value> {
    stream.set_write_timeout(Some(crate::TIMEOUT))?;
    stream.set_read_timeout(Some(crate::TIMEOUT))?;
    stream.write_all(&LineCodec::new(MAX_REQUEST - 1).encode(request)?)?;
    let reply =
        read_message(&mut BufReader::new(stream), MAX_REQUEST)?.context("agent socket closed")?;
    if reply["ok"] != true {
        bail!(
            "agent request failed: {}",
            reply["error"].as_str().unwrap_or("bad reply")
        );
    }
    Ok(reply)
}

fn list(stream: UnixStream) -> anyhow::Result<()> {
    let reply = ask_plain(stream, &object([("op", "list".into())]))?;
    let peers = reply["peers"].as_array().context("missing peer list")?;
    println!("PEER\tPID\tSTATE\tNAME");
    for peer in peers {
        let id = peer["peer"].as_u64().context("missing peer number")?;
        let pid = peer["pid"].as_u64().context("missing process ID")?;
        let state = peer["state"].as_str().context("missing state")?;
        // A name is the agent's own word: nothing in it may reach the terminal as a command.
        let name = peer["name"].as_str().unwrap_or("-").escape_debug();
        let name = name.to_string().replace("\\'", "'");
        println!("{id}\t{pid}\t{state}\t{name}");
    }
    Ok(())
}

fn offer(stream: UnixStream, request: &Value) -> anyhow::Result<()> {
    if request["access"].is_null() {
        ask_plain(stream, request)?;
    } else {
        let mut connection = Connection::open(stream, Endpoint::Host.environment(), None)?;
        if request["access"] == "both" && !connection.supports_joint_request() {
            anyhow::bail!("this kokeWM does not support joint_request for --access both");
        }
        connection.call(request.clone(), crate::TIMEOUT)?;
    }
    let access = match request["access"].as_str() {
        Some("both") => "Viewing and control",
        Some("screen") => "Viewing",
        _ => "Control",
    };
    println!("{access} proposed. Waiting for physical approval.");
    Ok(())
}

impl Open {
    /// Its grants, seeing before acting.
    fn wanted(&self, joint: bool) -> Vec<Wanted> {
        let wanted = |access: &'static str| {
            let mut request = object([("op", "request".into()), ("access", access.into())]);
            target(&mut request, self.window.as_deref());
            if access != "screen" {
                request["seat"] = self.seat.unwrap_or(DEFAULT_SEAT).into();
            }
            Wanted { access, request }
        };
        if joint && self.screen && self.input {
            return vec![wanted("both")];
        }
        let screen = self.screen.then(|| wanted("screen"));
        screen
            .into_iter()
            .chain(self.input.then(|| wanted("input")))
            .collect()
    }

    /// The arguments that name it.
    fn arguments(&self) -> Vec<&str> {
        let mut arguments = match &self.window {
            Some(window) => vec!["--window", window],
            None => vec!["--desktop"],
        };
        arguments.extend(self.screen.then_some("--screen"));
        arguments.extend(self.input.then_some("--input"));
        if let Some(seat) = self.seat {
            arguments.extend(["--seat", seat]);
        }
        if let Endpoint::Session(id) = &self.endpoint {
            arguments.extend(["--session", id]);
        }
        if let Some(name) = &self.name {
            arguments.extend(["--name", name]);
        }
        arguments
    }
}

/// `agent open`: starts the broker, and waits for what it reports.
fn start(open: &Open) -> Outcome {
    let report = (|| {
        let mut broker = Command::new(std::env::current_exe()?)
            .args(["agent", BROKER])
            .args(open.arguments())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut report = BufReader::new(broker.stdout.take().context("no broker output")?);
        read_message(&mut report, MAX_REQUEST)?.context("the broker ended as it started")
    })();
    match report {
        Ok(report) if report["ok"] == true => {
            println!("{}", report["handle"].as_str().unwrap_or_default());
            if let Some(why) = report["unnamed"].as_str() {
                eprintln!("kokectl: kokeWM shows the agent's number alone, not its name: {why}");
            }
            tell_seat_fallback(&report);
            Outcome::Done
        }
        Ok(report) => {
            let CallError::Refused { code, message } = refusal(&report) else {
                return Outcome::Refused;
            };
            eprintln!("kokectl: {message}");
            if code == "unreachable" {
                Outcome::Unreachable
            } else {
                Outcome::Refused
            }
        }
        Err(e) => {
            eprintln!("kokectl: cannot start the handle's broker: {e:#}");
            Outcome::Refused
        }
    }
}

fn tell_seat_fallback(answer: &Value) {
    if answer["seat_fallback"] == true {
        eprintln!(
            "kokectl: this window could not have a separate seat; input goes through the user's \
             (existing) one"
        );
    }
}

/// The broker itself: reports one line, then serves until its grants or connection end.
fn serve(open: &Open) -> Outcome {
    // Apart from the terminal and its signals; a failure leaves it where it is.
    let _ = rustix::process::setsid();
    let report = |line: &Value| -> anyhow::Result<()> {
        let mut out = io::stdout().lock();
        out.write_all(&LineCodec::new(MAX_REQUEST - 1).encode(line)?)?;
        Ok(out.flush()?)
    };
    let ended = broker::run(
        &open.endpoint,
        open.name.as_deref(),
        |joint| open.wanted(joint),
        |opened| {
            // It holds on to no directory of the caller's.
            std::env::set_current_dir("/")?;
            report(&object([
                ("ok", true.into()),
                ("handle", opened.handle.into()),
                ("unnamed", opened.unnamed.into()),
                ("seat_fallback", opened.seat_fallback.into()),
            ]))
        },
    );
    let Err(failure) = ended else {
        return Outcome::Done;
    };
    let (outcome, why) = told(failure);
    let code = if outcome == Outcome::Unreachable {
        "unreachable"
    } else {
        "refused"
    };
    let _ = report(&object([
        ("ok", false.into()),
        ("code", code.into()),
        ("error", format!("{why:#}").into()),
    ]));
    outcome
}

/// Sends `request` to the broker of `handle` and prints its answer.
fn act(handle: &str, request: &Value, show: &Show) -> anyhow::Result<()> {
    ensure!(is_token(handle), "{handle:?} is not a handle of agent open");
    let ended = || format!("the handle {handle} is not open (its grants may have ended)");
    let dir = PrivateDir::open(&broker::directory()?).with_context(ended)?;
    let stream = UnixStream::connect(dir.entry(&broker::file_name(handle)));
    let mut stream = match stream {
        Ok(stream) => stream,
        Err(e) => {
            return Err(match last_words::of(&dir, handle) {
                Some(why) => anyhow!("the handle {handle} is not open anymore: {why}"),
                None => anyhow::Error::new(e).context(ended()),
            });
        }
    };
    let wait = Duration::from_millis(request["timeout_ms"].as_u64().unwrap_or(0));
    stream.set_read_timeout(Some(PATIENCE + wait))?;
    stream.set_write_timeout(Some(crate::TIMEOUT))?;
    stream.write_all(&LineCodec::new(MAX_REQUEST - 1).encode(request)?)?;
    let mut stream = BufReader::new(stream);
    let answer = read_message(&mut stream, MAX_REPLY);
    if request["op"] == "close" && matches!(answer, Ok(None)) {
        // The broker ended before it could say so.
        return Ok(());
    }
    let answer = answer
        .and_then(|answer| answer.context("the handle was closed"))
        .context("no answer, so whether the command took effect is unknown")?;
    if answer["ok"] != true {
        return Err(refusal(&answer).into());
    }
    match show {
        Show::Nothing => Ok(()),
        Show::Wait => match answer["reason"].as_str() {
            None => {
                tell_seat_fallback(&answer);
                Ok(())
            }
            Some("changed" | "quiet") => {
                println!("{}", answer["revision"]);
                Ok(())
            }
            Some(reason) => bail!(
                "the wait ended: {}",
                answer["error"].as_str().unwrap_or(reason)
            ),
        },
        Show::Status { json: true } => {
            println!("{answer}");
            Ok(())
        }
        Show::Status { json: false } => {
            print_status(&answer);
            Ok(())
        }
        Show::Observation { to, json } => {
            let size = answer["image"]["bytes"].as_u64().context("no picture")?;
            let mut picture = Vec::new();
            stream.take(size).read_to_end(&mut picture)?;
            ensure!(picture.len() as u64 == size, "the picture was cut short");
            let id = answer["observation"].as_str().context("no observation")?;
            match to {
                ShotOutput::File(file) => {
                    crate::shot::replace(file, &mut picture.as_slice())?;
                    if *json {
                        println!("{answer}");
                    } else {
                        println!("{id}");
                    }
                }
                ShotOutput::Stdout => {
                    let mut out = io::stdout().lock();
                    out.write_all(&picture).and_then(|()| out.flush())?;
                    eprintln!("{id}");
                }
            }
            Ok(())
        }
    }
}

fn print_status(answer: &Value) {
    println!("GRANT\tACCESS\tSTATE\tSECONDS\tTARGET\tENDS_BY");
    for grant in answer["grants"].as_array().into_iter().flatten() {
        let seconds = grant["expires_ms"]
            .as_u64()
            .map_or("-".into(), |ms| (ms / 1000).to_string());
        println!(
            "{}\t{}\t{}\t{seconds}\t{}\t{}",
            grant["grant"],
            grant["access"].as_str().unwrap_or("-"),
            grant["state"].as_str().unwrap_or("-"),
            grant["target"]["window"].as_str().unwrap_or("desktop"),
            grant["ends_by"].as_str().unwrap_or("-"),
        );
    }
    for ended in answer["ended"].as_array().into_iter().flatten() {
        let reason = ended["reason"].as_str().unwrap_or("-");
        println!(
            "grant {} ended: {}",
            ended["grant"],
            end_reason::describe(reason)
        );
    }
}

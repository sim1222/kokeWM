// SPDX-License-Identifier: GPL-3.0-or-later
//! kokectl's arguments: one command, which is one request to kokeWM.

use std::ffi::OsString;
use std::fmt;

use koke_ipc::event::EventKind;
use koke_ipc::reply::Mode;
use koke_ipc::{FlickerMitigationMode, OutputSelector, OutputTestChange, Request, VrrMode};

use crate::agent::AgentCommand;
use crate::completions::Shell;
use crate::shot::ShotOutput;
use crate::table;

/// What the arguments ask for.
#[derive(Debug, PartialEq)]
pub(crate) enum Command {
    Agent(AgentCommand),
    /// Print the synopsis of the commands that start with these words (every command for
    /// none).
    Help(Vec<String>),
    /// Send this request and print its answer.
    Request(Request),
    /// Subscribe to these kinds of events (every kind for none) and print the stream.
    Events(Vec<EventKind>),
    /// Print this shell's completion script.
    Completions(Shell),
    /// Print what may complete the last of these words, the one being typed (what the
    /// completion scripts ask).
    Complete(Vec<String>),
    /// Ask for this window's screenshot (`Request::ScreenshotWindow`), wait for it, and copy
    /// it to `to`.
    ScreenshotWindow {
        request: Request,
        to: ShotOutput,
    },
}

/// The arguments are not a command.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UsageError(String);

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The command of `args` (without the program name).
pub(crate) fn parse(args: &[OsString]) -> Result<Command, UsageError> {
    if let [agent, run, separator, command, ..] = args
        && agent == "agent"
        && run == "run"
        && separator == "--"
        && !command.is_empty()
    {
        return Ok(Command::Agent(AgentCommand::Run(args[3..].to_vec())));
    }
    let words = args
        .iter()
        .map(|arg| {
            arg.to_str()
                .ok_or_else(|| UsageError(format!("{arg:?} is not Unicode")))
        })
        .collect::<Result<Vec<&str>, _>>()?;
    let own = |words: &[&str]| words.iter().map(|&w| w.to_owned()).collect::<Vec<_>>();
    let request = match words.as_slice() {
        ["__complete", "--", typed @ ..] => return Ok(Command::Complete(own(typed))),
        ["help" | "--help" | "-h"] => return Ok(Command::Help(vec![])),
        ["help", topic @ ..] | [topic @ .., "--help" | "-h"] => {
            if table::topic(topic).is_empty() {
                return Err(UsageError(format!(
                    "no command starts with {:?}",
                    topic.join(" ")
                )));
            }
            return Ok(Command::Help(own(topic)));
        }
        ["agent", "list"] => return Ok(Command::Agent(AgentCommand::List)),
        ["agent", "offer", peer, flags @ ..] => return agent_offer(peer, flags),
        ["events", flags @ ..] => return Ok(Command::Events(event_kinds(flags)?)),
        ["screenshot", "window", flags @ ..] => return screenshot_window(flags),
        ["completions", shell] => {
            return Shell::from_name(shell)
                .map(Command::Completions)
                .ok_or_else(|| {
                    UsageError(format!("completions: {shell:?} is not bash, zsh or fish"))
                });
        }
        ["outputs"] => Request::Outputs,
        ["output", "status"] => Request::OutputStatus,
        ["output", "test", changes @ ..] => Request::OutputTest {
            changes: changes
                .iter()
                .map(|change| output_test_change(change))
                .collect::<Result<_, _>>()?,
        },
        ["output", name, rest @ ..] => output(name, rest)?,
        ["ime", "restart"] => Request::ImeRestart,
        ["policy", "restart"] => Request::PolicyRestart,
        ["config", "reload"] => Request::ConfigReload,
        ["toplevel", "list"] => Request::ToplevelList,
        ["toplevel", "activate", id] if !id.starts_with('-') => Request::ToplevelActivate {
            id: (*id).to_owned(),
        },
        ["toplevel", "close", id] if !id.starts_with('-') => Request::ToplevelClose {
            id: (*id).to_owned(),
        },
        ["workspace", "list"] => Request::WorkspaceList,
        ["workspace", "activate", id] => Request::WorkspaceActivate {
            id: id.parse().map_err(|_| {
                UsageError(format!(
                    "workspace activate: {id:?} is no workspace's identifier (a number of \
                     workspace list)"
                ))
            })?,
        },
        ["debug", "census"] => Request::DebugCensus,
        ["debug", "frames"] => Request::DebugFrames,
        ["debug", "vrr"] => Request::DebugVrr,
        ["debug", "capture"] => Request::DebugCapture,
        ["debug", "surfaces"] => Request::DebugSurfaces,
        ["debug", "gpu-lost"] => Request::DebugGpuLost,
        ["debug", "scheduler", "predictive", state] => Request::DebugSchedulerPredictive {
            on: on_off("predictive", state)?,
        },
        ["debug", "toplevels"] => Request::DebugToplevels { focused: false },
        ["debug", "toplevels", "--focused"] => Request::DebugToplevels { focused: true },
        ["debug", "ui"] => Request::DebugUi {
            window: None,
            text_page: None,
        },
        ["debug", "ui", window] if !window.starts_with('-') => Request::DebugUi {
            window: Some((*window).to_owned()),
            text_page: None,
        },
        ["effects", "status"] => Request::EffectsStatus,
        ["effects", "reset"] => Request::EffectsReset { effect: None },
        ["effects", "reset", effect] => Request::EffectsReset {
            effect: Some((*effect).to_owned()),
        },
        ["version"] => Request::Version,
        [] => return Err(UsageError("no command".into())),
        _ => return Err(UsageError(format!("unknown command {:?}", words.join(" ")))),
    };
    Ok(Command::Request(request))
}

fn agent_offer(peer: &str, flags: &[&str]) -> Result<Command, UsageError> {
    let peer = peer
        .parse::<u64>()
        .ok()
        .filter(|&n| n != 0)
        .ok_or_else(|| UsageError("agent offer needs a positive peer number".into()))?;
    let (window, rest) = match flags {
        ["--desktop", rest @ ..] | [rest @ .., "--desktop"] => (None, rest),
        ["--window", id, rest @ ..] | [rest @ .., "--window", id]
            if !id.is_empty() && !id.starts_with('-') =>
        {
            (Some((*id).to_owned()), rest)
        }
        _ => {
            return Err(UsageError(
                "agent offer needs --window WINDOW or --desktop".into(),
            ));
        }
    };
    let invalid_seat =
        || UsageError("agent offer accepts one optional --seat existing|separate".into());
    let seat = match rest {
        [] => None,
        ["--seat", value] => Some(*value),
        [flag] => Some(flag.strip_prefix("--seat=").ok_or_else(invalid_seat)?),
        _ => return Err(invalid_seat()),
    };
    let seat = seat
        .map(|value| {
            table::SEATS
                .into_iter()
                .find(|&s| s == value)
                .ok_or_else(invalid_seat)
        })
        .transpose()?;
    Ok(Command::Agent(AgentCommand::Offer { peer, window, seat }))
}

/// `screenshot window`'s flags, in any order: exactly one of `--focused` and `--id WINDOW`
/// (or `--id=WINDOW`), `--no-shadow` at most once, and `-o FILE` (`-o -`: the standard
/// output), required. A value may not start with `-` (but `-o -`).
fn screenshot_window(flags: &[&str]) -> Result<Command, UsageError> {
    let mut focused = false;
    let mut window: Option<&str> = None;
    let mut shadow = true;
    let mut to: Option<ShotOutput> = None;
    let mut flags = flags.iter();
    let unexpected = |flag: &str| {
        UsageError(format!(
            "screenshot window: unexpected or repeated {flag:?}"
        ))
    };
    while let Some(&flag) = flags.next() {
        match flag.split_once('=') {
            Some(("--id", id)) if window.is_none() => window = Some(id),
            None if flag == "--id" && window.is_none() => {
                window = Some(
                    flags
                        .next()
                        .copied()
                        .ok_or_else(|| UsageError("--id needs a window".into()))?,
                );
            }
            None if flag == "--focused" && !focused => focused = true,
            None if flag == "--no-shadow" && shadow => shadow = false,
            None if flag == "-o" && to.is_none() => {
                let file = flags.next().copied().ok_or_else(|| {
                    UsageError("-o needs a file, or - for the standard output".into())
                })?;
                to = Some(match file {
                    "-" => ShotOutput::Stdout,
                    _ if file.is_empty() || file.starts_with('-') => {
                        return Err(UsageError(format!(
                            "screenshot window: {file:?} is no file (write ./{file} for a file of that name)"
                        )));
                    }
                    _ => ShotOutput::File(file.into()),
                });
            }
            _ => return Err(unexpected(flag)),
        }
    }
    if window.is_some_and(|id| id.is_empty() || id.starts_with('-')) {
        return Err(UsageError(
            "--id needs a window (an identifier of debug toplevels)".into(),
        ));
    }
    let window = match (focused, window) {
        (true, None) => None,
        (false, Some(id)) => Some(id.to_owned()),
        _ => {
            return Err(UsageError(
                "screenshot window takes one of --focused and --id WINDOW".into(),
            ));
        }
    };
    let to = to.ok_or_else(|| UsageError("screenshot window needs -o FILE (or -o -)".into()))?;
    Ok(Command::ScreenshotWindow {
        request: Request::ScreenshotWindow { window, shadow },
        to,
    })
}

/// The kinds the flags of `events` name: `--kind KIND[,KIND…]` or `--kind=KIND[,KIND…]`, as
/// often as wanted, in the order first named; none for every kind.
fn event_kinds(flags: &[&str]) -> Result<Vec<EventKind>, UsageError> {
    let mut kinds = Vec::new();
    let mut flags = flags.iter();
    while let Some(&flag) = flags.next() {
        let names = match flag.split_once('=') {
            Some(("--kind", names)) => names,
            None if flag == "--kind" => flags
                .next()
                .copied()
                .ok_or_else(|| UsageError("--kind needs a kind".into()))?,
            _ => return Err(UsageError(format!("events: unexpected {flag:?}"))),
        };
        for name in names.split(',') {
            let kind = EventKind::ALL
                .into_iter()
                .find(|&kind| kind_name(kind) == name)
                .ok_or_else(|| {
                    let all: Vec<&str> = EventKind::ALL.into_iter().map(kind_name).collect();
                    UsageError(format!(
                        "events: {name:?} is no kind of event ({})",
                        all.join(", ")
                    ))
                })?;
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
    }
    Ok(kinds)
}

/// The name of `kind`, as `--kind` and the subscription's JSON give it.
pub(crate) fn kind_name(kind: EventKind) -> &'static str {
    match kind {
        EventKind::Outputs => "outputs",
        EventKind::Toplevels => "toplevels",
        EventKind::Focus => "focus",
        EventKind::Groups => "groups",
        EventKind::Capture => "capture",
        EventKind::Policy => "policy",
        EventKind::Config => "config",
        EventKind::Effects => "effects",
    }
}

/// `output NAME …`: what `rest` asks of output `name`.
fn output(name: &str, rest: &[&str]) -> Result<Request, UsageError> {
    match rest {
        ["scale", scale, flags @ ..] => {
            let flags = OutputFlags::parse(flags, false)?;
            Ok(Request::OutputScale {
                output: one_output(name, "scale")?,
                scale: positive("scale", scale)?,
                save: flags.save,
            })
        }
        ["hdr", "toggle", flags @ ..] => {
            let flags = OutputFlags::parse(flags, true)?;
            Ok(Request::OutputHdrToggle {
                output: one_output(name, "hdr")?,
                sdr_white: flags.sdr_white,
                peak: flags.peak,
                min: flags.min,
                save: flags.save,
            })
        }
        ["color"] => Ok(Request::OutputColor {
            output: one_output(name, "color")?,
        }),
        ["hdr", state, flags @ ..] => {
            let flags = OutputFlags::parse(flags, true)?;
            Ok(Request::OutputHdr {
                output: one_output(name, "hdr")?,
                on: on_off("hdr", state)?,
                sdr_white: flags.sdr_white,
                peak: flags.peak,
                min: flags.min,
                save: flags.save,
            })
        }
        ["power", state] => Ok(Request::OutputPower {
            output: OutputSelector::from(name.to_owned()),
            on: on_off("power", state)?,
        }),
        ["vrr", mode, flags @ ..] => {
            let flags = OutputFlags::parse(flags, false)?;
            Ok(Request::OutputVrr {
                output: one_output(name, "vrr")?,
                mode: vrr_mode(mode)?,
                save: flags.save,
            })
        }
        ["pacing", flags @ ..] => {
            let flags = PacingFlags::parse(flags)?;
            Ok(Request::OutputVrrPacing {
                output: one_output(name, "pacing")?,
                limiter: flags.limiter,
                max_fps: flags.max_fps,
                headroom_hz: flags.headroom_hz,
                lfc_compensation: flags.lfc_compensation,
                flicker: flags.flicker,
                save: flags.save,
            })
        }
        [] => Err(UsageError(format!(
            "output {name} needs scale, hdr, color, power, vrr or pacing"
        ))),
        _ => Err(UsageError(format!(
            "unknown output command {:?}",
            rest.join(" ")
        ))),
    }
}

/// One change of `output test`: `NAME=SETTING[,SETTING…]`, each setting `off` or `on`, `hdr`
/// or `sdr`, or a mode `WIDTHxHEIGHT[@HZ]`, at most one of each kind.
fn output_test_change(word: &str) -> Result<OutputTestChange, UsageError> {
    let (name, settings) = word
        .split_once('=')
        .filter(|(name, settings)| !name.is_empty() && !settings.is_empty())
        .ok_or_else(|| UsageError(format!("output test: {word:?} is not NAME=SETTING")))?;
    let mut change = OutputTestChange {
        output: one_output(name, "output test")?,
        enabled: None,
        mode: None,
        hdr: None,
    };
    for setting in settings.split(',') {
        let repeated = match setting {
            "off" | "on" => change.enabled.replace(setting == "on").is_some(),
            "hdr" | "sdr" => change.hdr.replace(setting == "hdr").is_some(),
            mode => change.mode.replace(test_mode(mode)?).is_some(),
        };
        if repeated {
            return Err(UsageError(format!(
                "output test: {word:?} sets {setting:?}'s kind twice"
            )));
        }
    }
    Ok(change)
}

/// `WIDTHxHEIGHT` or `WIDTHxHEIGHT@HZ` (as `outputs.toml` names a mode): sides of 1 to 65535
/// pixels, a refresh above 0 and up to 1000 Hz.
fn test_mode(text: &str) -> Result<Mode, UsageError> {
    let refused = || {
        UsageError(format!(
            "output test: {text:?} is not off, on, hdr, sdr or WIDTHxHEIGHT[@HZ]"
        ))
    };
    let (size, refresh) = match text.split_once('@') {
        Some((size, refresh)) => (size, Some(refresh)),
        None => (text, None),
    };
    let (width, height) = size.split_once('x').ok_or_else(refused)?;
    let side = |side: &str| {
        side.parse::<u16>()
            .ok()
            .filter(|&side| side > 0)
            .map(i32::from)
            .ok_or_else(refused)
    };
    let refresh_mhz = refresh
        .map(|hz| {
            hz.parse::<f64>()
                .ok()
                .filter(|hz| *hz > 0.0 && *hz <= 1000.0)
                .map(|hz| {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "within 1 mHz and 1000 Hz"
                    )]
                    let mhz = (hz * 1000.0).round() as u32;
                    mhz
                })
                .ok_or_else(refused)
        })
        .transpose()?;
    Ok(Mode {
        width: side(width)?,
        height: side(height)?,
        refresh_mhz,
    })
}

/// The flags after `output NAME scale|hdr|vrr VALUE`.
#[derive(Default)]
struct OutputFlags {
    save: bool,
    sdr_white: Option<f64>,
    peak: Option<f64>,
    min: Option<f64>,
}

impl OutputFlags {
    /// `--save`, and if `hdr` (the flags of `hdr on|off`) `--sdr-white N`, `--peak N` and
    /// `--min N` (or `--FLAG=N`); each at most once. The minimum may be 0.
    fn parse(flags: &[&str], hdr: bool) -> Result<Self, UsageError> {
        let mut parsed = Self::default();
        let mut flags = flags.iter();
        while let Some(&flag) = flags.next() {
            let (name, inline) = match flag.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (flag, None),
            };
            match name {
                "--save" if inline.is_none() && !parsed.save => parsed.save = true,
                "--sdr-white" if hdr && parsed.sdr_white.is_none() => {
                    let value = inline
                        .or_else(|| flags.next().copied())
                        .ok_or_else(|| UsageError("--sdr-white needs a value".into()))?;
                    parsed.sdr_white = Some(positive("--sdr-white", value)?);
                }
                "--peak" if hdr && parsed.peak.is_none() => {
                    let value = inline
                        .or_else(|| flags.next().copied())
                        .ok_or_else(|| UsageError("--peak needs a value".into()))?;
                    parsed.peak = Some(positive("--peak", value)?);
                }
                "--min" if hdr && parsed.min.is_none() => {
                    let value = inline
                        .or_else(|| flags.next().copied())
                        .ok_or_else(|| UsageError("--min needs a value".into()))?;
                    parsed.min = Some(non_negative("--min", value)?);
                }
                _ => return Err(UsageError(format!("unexpected or repeated {flag:?}"))),
            }
        }
        Ok(parsed)
    }
}

/// `name`, which must name one output for `what`.
fn one_output(name: &str, what: &str) -> Result<String, UsageError> {
    match OutputSelector::from(name.to_owned()) {
        OutputSelector::Named(name) => Ok(name),
        OutputSelector::All => Err(UsageError(format!("{what} takes one output, not {name}"))),
    }
}

/// `value` as a finite number over 0.
fn positive(what: &str, value: &str) -> Result<f64, UsageError> {
    value
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| UsageError(format!("{what}: {value:?} is not a number over 0")))
}

/// `value` as a finite number of 0 or more.
fn non_negative(what: &str, value: &str) -> Result<f64, UsageError> {
    value
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .ok_or_else(|| UsageError(format!("{what}: {value:?} is not a number of 0 or more")))
}

/// `off`, `on-demand` or `always`.
fn vrr_mode(value: &str) -> Result<VrrMode, UsageError> {
    match value {
        "off" => Ok(VrrMode::Off),
        "on-demand" => Ok(VrrMode::OnDemand),
        "always" => Ok(VrrMode::Always),
        _ => Err(UsageError(format!(
            "vrr: {value:?} is not off, on-demand or always"
        ))),
    }
}

/// Flags after `output NAME pacing`.
#[derive(Default)]
struct PacingFlags {
    limiter: Option<bool>,
    max_fps: Option<f64>,
    headroom_hz: Option<f64>,
    lfc_compensation: Option<bool>,
    flicker: Option<FlickerMitigationMode>,
    save: bool,
}

impl PacingFlags {
    fn parse(args: &[&str]) -> Result<Self, UsageError> {
        let mut parsed = Self::default();
        for &arg in args {
            if arg == "--save" {
                if parsed.save {
                    return Err(UsageError("unexpected or repeated \"--save\"".into()));
                }
                parsed.save = true;
                continue;
            }
            let Some((key, value)) = arg.split_once('=') else {
                return Err(UsageError(format!(
                    "pacing: {arg:?} is not KEY=VALUE (limiter, max-fps, headroom, lfc, flicker)"
                )));
            };
            match key {
                "limiter" if parsed.limiter.is_none() => {
                    parsed.limiter = Some(on_off("limiter", value)?);
                }
                "max-fps" if parsed.max_fps.is_none() => {
                    parsed.max_fps = Some(positive("max-fps", value)?);
                }
                "headroom" if parsed.headroom_hz.is_none() => {
                    parsed.headroom_hz = Some(non_negative("headroom", value)?);
                }
                "lfc" if parsed.lfc_compensation.is_none() => {
                    parsed.lfc_compensation = Some(on_off("lfc", value)?);
                }
                "flicker" if parsed.flicker.is_none() => {
                    parsed.flicker = Some(flicker_mode(value)?);
                }
                _ => return Err(UsageError(format!("unexpected or repeated {arg:?}"))),
            }
        }
        if parsed.limiter.is_none()
            && parsed.max_fps.is_none()
            && parsed.headroom_hz.is_none()
            && parsed.lfc_compensation.is_none()
            && parsed.flicker.is_none()
        {
            return Err(UsageError(
                "pacing needs at least one of limiter, max-fps, headroom, lfc or flicker".into(),
            ));
        }
        Ok(parsed)
    }
}

/// `off`, `clamp` or `hold-fixed`.
fn flicker_mode(value: &str) -> Result<FlickerMitigationMode, UsageError> {
    match value {
        "off" => Ok(FlickerMitigationMode::Off),
        "clamp" => Ok(FlickerMitigationMode::Clamp),
        "hold-fixed" => Ok(FlickerMitigationMode::HoldFixed),
        _ => Err(UsageError(format!(
            "--flicker: {value:?} is not off, clamp or hold-fixed"
        ))),
    }
}

/// `on` or `off`.
fn on_off(what: &str, value: &str) -> Result<bool, UsageError> {
    match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(UsageError(format!("{what}: {value:?} is not on or off"))),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    use koke_ipc::reply::Mode;
    use koke_ipc::{FlickerMitigationMode, OutputSelector, OutputTestChange, Request, VrrMode};

    use super::{Command, parse};
    use crate::table;

    fn args(line: &str) -> Vec<OsString> {
        line.split_whitespace().map(OsString::from).collect()
    }

    fn request(line: &str) -> Request {
        match parse(&args(line)) {
            Ok(Command::Request(request)) => request,
            other => panic!("{line:?}: {other:?}"),
        }
    }

    fn scale(output: &str, scale: f64, save: bool) -> Request {
        Request::OutputScale {
            output: output.into(),
            scale,
            save,
        }
    }

    fn hdr(on: bool, sdr_white: Option<f64>, save: bool) -> Request {
        hdr_display(on, sdr_white, None, None, save)
    }

    fn hdr_display(
        on: bool,
        sdr_white: Option<f64>,
        peak: Option<f64>,
        min: Option<f64>,
        save: bool,
    ) -> Request {
        Request::OutputHdr {
            output: "DP-2".into(),
            on,
            sdr_white,
            peak,
            min,
            save,
        }
    }

    fn toggle(sdr_white: Option<f64>, save: bool) -> Request {
        Request::OutputHdrToggle {
            output: "DP-2".into(),
            sdr_white,
            peak: None,
            min: None,
            save,
        }
    }

    fn power(output: OutputSelector, on: bool) -> Request {
        Request::OutputPower { output, on }
    }

    #[test]
    fn every_command_makes_its_request() {
        let table = [
            ("outputs", Request::Outputs),
            ("output DP-2 scale 1.5", scale("DP-2", 1.5, false)),
            ("output DP-2 scale 2 --save", scale("DP-2", 2.0, true)),
            ("output HDMI-A-2 scale 1.25", scale("HDMI-A-2", 1.25, false)),
            ("output DP-2 hdr on", hdr(true, None, false)),
            ("output DP-2 hdr toggle", toggle(None, false)),
            (
                "output DP-2 hdr toggle --sdr-white 250 --save",
                toggle(Some(250.0), true),
            ),
            (
                "output DP-2 color",
                Request::OutputColor {
                    output: "DP-2".into(),
                },
            ),
            ("output DP-2 hdr off --save", hdr(false, None, true)),
            (
                "output DP-2 hdr on --sdr-white 203 --save",
                hdr(true, Some(203.0), true),
            ),
            (
                "output DP-2 hdr on --save --sdr-white 250.5",
                hdr(true, Some(250.5), true),
            ),
            (
                "output DP-2 hdr off --sdr-white=180",
                hdr(false, Some(180.0), false),
            ),
            (
                "output DP-2 hdr on --peak 600 --min 0.05",
                hdr_display(true, None, Some(600.0), Some(0.05), false),
            ),
            (
                "output DP-2 hdr on --min 0 --peak=1200 --sdr-white 203 --save",
                hdr_display(true, Some(203.0), Some(1200.0), Some(0.0), true),
            ),
            (
                "output DP-2 hdr off --min=0",
                hdr_display(false, None, None, Some(0.0), false),
            ),
            (
                "output DP-4 power off",
                power(OutputSelector::Named("DP-4".into()), false),
            ),
            ("output * power on", power(OutputSelector::All, true)),
            ("output status", Request::OutputStatus),
            (
                "output DP-2 vrr always",
                Request::OutputVrr {
                    output: "DP-2".into(),
                    mode: VrrMode::Always,
                    save: false,
                },
            ),
            (
                "output DP-2 vrr on-demand --save",
                Request::OutputVrr {
                    output: "DP-2".into(),
                    mode: VrrMode::OnDemand,
                    save: true,
                },
            ),
            (
                "output DP-4 vrr off",
                Request::OutputVrr {
                    output: "DP-4".into(),
                    mode: VrrMode::Off,
                    save: false,
                },
            ),
            (
                "output DP-2 pacing limiter=on max-fps=141 headroom=3 lfc=on flicker=clamp --save",
                Request::OutputVrrPacing {
                    output: "DP-2".into(),
                    limiter: Some(true),
                    max_fps: Some(141.0),
                    headroom_hz: Some(3.0),
                    lfc_compensation: Some(true),
                    flicker: Some(FlickerMitigationMode::Clamp),
                    save: true,
                },
            ),
            ("debug vrr", Request::DebugVrr),
            ("ime restart", Request::ImeRestart),
            ("policy restart", Request::PolicyRestart),
            ("config reload", Request::ConfigReload),
            ("debug census", Request::DebugCensus),
            ("debug frames", Request::DebugFrames),
            ("debug capture", Request::DebugCapture),
            ("debug surfaces", Request::DebugSurfaces),
            ("debug gpu-lost", Request::DebugGpuLost),
            (
                "debug scheduler predictive on",
                Request::DebugSchedulerPredictive { on: true },
            ),
            (
                "debug scheduler predictive off",
                Request::DebugSchedulerPredictive { on: false },
            ),
            (
                "debug toplevels",
                Request::DebugToplevels { focused: false },
            ),
            (
                "debug toplevels --focused",
                Request::DebugToplevels { focused: true },
            ),
            (
                "debug ui",
                Request::DebugUi {
                    window: None,
                    text_page: None,
                },
            ),
            (
                "debug ui 0000002a.7",
                Request::DebugUi {
                    window: Some("0000002a.7".into()),
                    text_page: None,
                },
            ),
            ("toplevel list", Request::ToplevelList),
            (
                "toplevel activate 0000002a.7",
                Request::ToplevelActivate {
                    id: "0000002a.7".into(),
                },
            ),
            (
                "toplevel close 0000002a.8",
                Request::ToplevelClose {
                    id: "0000002a.8".into(),
                },
            ),
            ("workspace list", Request::WorkspaceList),
            (
                "workspace activate 12",
                Request::WorkspaceActivate { id: 12 },
            ),
            ("version", Request::Version),
            ("effects status", Request::EffectsStatus),
            ("effects reset", Request::EffectsReset { effect: None }),
            (
                "effects reset zap",
                Request::EffectsReset {
                    effect: Some("zap".into()),
                },
            ),
        ];
        for (line, expected) in table {
            assert_eq!(request(line), expected, "{line:?}");
            assert!(
                table::find(&words(line)).is_some(),
                "{line:?} is in the table"
            );
            assert_eq!(
                command_of(&expected),
                table::find(&words(line)).map(|s| s.synopsis())
            );
        }
    }

    fn words(line: &str) -> Vec<&str> {
        line.split_whitespace().collect()
    }

    /// The synopsis of the command of each request: a match without a wildcard, so that a
    /// request added to koke-ipc needs its command here and in the table. `None`: a request
    /// no command asks alone (`screenshot_status`, asked inside `screenshot window`'s
    /// conversation).
    fn command_of(request: &Request) -> Option<String> {
        let synopsis = match request {
            Request::Outputs => "outputs",
            Request::OutputScale { .. } => "output NAME scale SCALE [--save]",
            Request::OutputHdr { .. } | Request::OutputHdrToggle { .. } => {
                "output NAME hdr on|off|toggle [--sdr-white N] [--peak N] [--min N] [--save]"
            }
            Request::OutputColor { .. } => "output NAME color",
            Request::OutputPower { .. } => "output NAME|* power on|off",
            Request::OutputStatus => "output status",
            Request::OutputVrr { .. } => "output NAME vrr off|on-demand|always [--save]",
            Request::OutputVrrPacing { .. } => "output NAME pacing [SETTING ...] [--save]",
            Request::OutputTest { .. } => "output test [NAME=SETTING[,SETTING...] ...]",
            Request::ImeRestart => "ime restart",
            Request::PolicyRestart => "policy restart",
            Request::ConfigReload => "config reload",
            Request::DebugCensus => "debug census",
            Request::DebugGpuLost => "debug gpu-lost",
            Request::DebugFrames => "debug frames",
            Request::DebugVrr => "debug vrr",
            Request::DebugCapture => "debug capture",
            Request::DebugSurfaces => "debug surfaces",
            Request::DebugSchedulerPredictive { .. } => "debug scheduler predictive on|off",
            Request::DebugToplevels { .. } => "debug toplevels [--focused]",
            Request::DebugUi { .. } => "debug ui [WINDOW]",
            Request::ToplevelList => "toplevel list",
            Request::ToplevelActivate { .. } => "toplevel activate WINDOW",
            Request::ToplevelClose { .. } => "toplevel close WINDOW",
            Request::WorkspaceList => "workspace list",
            Request::WorkspaceActivate { .. } => "workspace activate WORKSPACE",
            Request::Version => "version",
            Request::EffectsStatus => "effects status",
            Request::EffectsReset { .. } => "effects reset [EFFECT]",
            Request::Subscribe { .. } => "events [--kind KIND[,KIND...]]...",
            Request::ScreenshotStatus { .. } => return None,
            Request::ScreenshotWindow { .. } => {
                "screenshot window [--focused] [--id WINDOW] [--no-shadow] [-o FILE|-]"
            }
        };
        Some(synopsis.to_owned())
    }

    /// The L1 argument table (m6-plan I3): every command of the table parses its example,
    /// into the request of its own command, or into kokectl's own commands.
    #[test]
    fn every_command_of_the_table_parses_its_example() {
        for spec in table::COMMANDS {
            match parse(&args(spec.example)) {
                Ok(Command::Request(request)) => {
                    assert_eq!(
                        command_of(&request),
                        Some(spec.synopsis()),
                        "{}",
                        spec.example
                    );
                }
                Ok(Command::Events(_)) => assert_eq!(
                    command_of(&Request::Subscribe { events: vec![] }),
                    Some(spec.synopsis())
                ),
                Ok(Command::ScreenshotWindow { request, .. }) => {
                    assert_eq!(command_of(&request), Some(spec.synopsis()));
                }
                Ok(Command::Completions(_) | Command::Help(_) | Command::Agent(_)) => {}
                other => panic!("{}: {other:?}", spec.example),
            }
        }
    }

    /// judgment-log 149 (D21): `screenshot window` takes exactly one of `--focused` and `--id
    /// WINDOW`, `-o FILE` (`-` for the standard output), and `--no-shadow` at most once, in
    /// any order.
    #[test]
    fn screenshot_window_takes_one_target_a_file_and_maybe_no_shadow() {
        use std::path::PathBuf;

        use crate::shot::ShotOutput;

        let shot = |window: Option<&str>, shadow: bool, to: ShotOutput| Command::ScreenshotWindow {
            request: Request::ScreenshotWindow {
                window: window.map(Into::into),
                shadow,
            },
            to,
        };
        let file = |path: &str| ShotOutput::File(PathBuf::from(path));
        let table = [
            (
                "screenshot window --focused -o shot.png",
                shot(None, true, file("shot.png")),
            ),
            (
                "screenshot window -o - --focused",
                shot(None, true, ShotOutput::Stdout),
            ),
            (
                "screenshot window --id 0000002a.7 -o /srv/shots/b.png",
                shot(Some("0000002a.7"), true, file("/srv/shots/b.png")),
            ),
            (
                "screenshot window --id=0000002a.7 --no-shadow -o -",
                shot(Some("0000002a.7"), false, ShotOutput::Stdout),
            ),
            (
                "screenshot window --no-shadow -o shot.png --focused",
                shot(None, false, file("shot.png")),
            ),
        ];
        for (line, command) in table {
            assert_eq!(parse(&args(line)), Ok(command), "{line:?}");
        }
        for line in [
            "screenshot",
            "screenshot window",
            "screenshot output --focused -o shot.png",
            "screenshot window -o shot.png",
            "screenshot window --no-shadow -o shot.png",
            "screenshot window --focused",
            "screenshot window --focused -o",
            "screenshot window --focused --id 0000002a.7 -o shot.png",
            "screenshot window --id 0000002a.7 --id 0000002a.8 -o shot.png",
            "screenshot window --focused --focused -o shot.png",
            "screenshot window --id",
            "screenshot window --id -o shot.png",
            "screenshot window --id= -o shot.png",
            "screenshot window --focused -o a.png -o b.png",
            "screenshot window --focused --no-shadow --no-shadow -o shot.png",
            "screenshot window --focused -o shot.png extra",
            "screenshot window --focused -o --no-shadow",
            "screenshot window --focused -o=shot.png",
            "screenshot window --focused=yes -o shot.png",
            "screenshot window --focused --no-shadow=yes -o shot.png",
            "screenshot window --pick -o shot.png",
        ] {
            assert!(parse(&args(line)).is_err(), "{line:?}");
        }
        let empty = ["screenshot", "window", "--focused", "-o", ""].map(OsString::from);
        assert!(parse(&empty).is_err(), "an empty file name");
    }

    /// m6-plan 4.7: `events` subscribes to the kinds of its `--kind`s (`--kind K,K` or
    /// `--kind=K`, again and again), all without one.
    #[test]
    fn events_take_their_kinds() {
        use koke_ipc::event::EventKind;

        let table = [
            ("events", vec![]),
            ("events --kind outputs", vec![EventKind::Outputs]),
            (
                "events --kind toplevels,focus --kind=capture --kind focus",
                vec![EventKind::Toplevels, EventKind::Focus, EventKind::Capture],
            ),
            ("events --kind=effects", vec![EventKind::Effects]),
        ];
        for (line, kinds) in table {
            assert_eq!(parse(&args(line)), Ok(Command::Events(kinds)), "{line:?}");
        }
        for kind in EventKind::ALL {
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                super::kind_name(kind),
                "the subscription's name"
            );
        }
        for line in [
            "events extra",
            "events --kind",
            "events --kind weather",
            "events --kind outputs,,focus",
            "events --kind=",
            "events --focused",
        ] {
            assert!(parse(&args(line)).is_err(), "{line:?}");
        }
    }

    /// kokectl's own commands: the completion scripts, `help` of a topic, and what the
    /// scripts ask.
    #[test]
    fn kokectls_own_commands() {
        use crate::completions::Shell;

        let table = [
            ("completions bash", Command::Completions(Shell::Bash)),
            ("completions zsh", Command::Completions(Shell::Zsh)),
            ("completions fish", Command::Completions(Shell::Fish)),
            ("help output", Command::Help(vec!["output".into()])),
            (
                "help debug ui",
                Command::Help(vec!["debug".into(), "ui".into()]),
            ),
            ("output --help", Command::Help(vec!["output".into()])),
            (
                "debug ui -h",
                Command::Help(vec!["debug".into(), "ui".into()]),
            ),
            (
                "__complete -- output DP",
                Command::Complete(vec!["output".into(), "DP".into()]),
            ),
            ("__complete --", Command::Complete(vec![])),
        ];
        for (line, command) in table {
            assert_eq!(parse(&args(line)), Ok(command), "{line:?}");
        }
        for line in [
            "completions",
            "completions tcsh",
            "completions bash zsh",
            "help reboot",
        ] {
            assert!(parse(&args(line)).is_err(), "{line:?}");
        }
        // The shells pass an empty word being typed.
        let typed = [OsString::from("__complete"), "--".into(), "".into()];
        assert_eq!(parse(&typed), Ok(Command::Complete(vec![String::new()])));
    }

    fn change(output: &str) -> OutputTestChange {
        OutputTestChange {
            output: output.into(),
            enabled: None,
            mode: None,
            hdr: None,
        }
    }

    /// m5a-plan X2: `output test` TESTs the outputs as kokeWM wants them, with the changes
    /// it names (`NAME=SETTING[,SETTING…]`: `off`, `on`, `hdr`, `sdr`, `WxH[@HZ]`).
    #[test]
    fn output_test_names_its_changes() {
        let uhd_144 = Mode {
            width: 3840,
            height: 2160,
            refresh_mhz: Some(144_000),
        };
        let table = [
            ("output test", vec![]),
            (
                "output test DP-2=3840x2160@144,hdr DP-4=off",
                vec![
                    OutputTestChange {
                        mode: Some(uhd_144),
                        hdr: Some(true),
                        ..change("DP-2")
                    },
                    OutputTestChange {
                        enabled: Some(false),
                        ..change("DP-4")
                    },
                ],
            ),
            (
                "output test HDMI-A-2=on,1920x1080,sdr",
                vec![OutputTestChange {
                    enabled: Some(true),
                    mode: Some(Mode {
                        width: 1920,
                        height: 1080,
                        refresh_mhz: None,
                    }),
                    hdr: Some(false),
                    ..change("HDMI-A-2")
                }],
            ),
            (
                "output test DP-2=1920x1080@59.94",
                vec![OutputTestChange {
                    mode: Some(Mode {
                        width: 1920,
                        height: 1080,
                        refresh_mhz: Some(59_940),
                    }),
                    ..change("DP-2")
                }],
            ),
        ];
        for (line, changes) in table {
            assert_eq!(request(line), Request::OutputTest { changes }, "{line:?}");
        }
        for line in [
            "output test DP-2",
            "output test DP-2=",
            "output test =off",
            "output test DP-2=dim",
            "output test DP-2=3840x",
            "output test DP-2=0x2160",
            "output test DP-2=3840x2160@0",
            "output test DP-2=3840x2160@fast",
            "output test DP-2=off,on",
            "output test DP-2=hdr,sdr",
            "output test DP-2=1920x1080,3840x2160",
            "output test *=off",
            "output test DP-2=off --save",
        ] {
            assert!(parse(&args(line)).is_err(), "{line:?}");
        }
    }

    #[test]
    fn help_asks_for_the_synopsis() {
        for line in ["help", "--help", "-h"] {
            assert_eq!(parse(&args(line)), Ok(Command::Help(vec![])), "{line:?}");
        }
    }

    #[test]
    fn what_is_not_a_command_is_a_usage_error() {
        let table = [
            "",
            "reboot",
            "outputs extra",
            "version --save",
            "output",
            "output DP-2",
            "output DP-2 rotate 90",
            "output DP-2 scale",
            "output DP-2 scale big",
            "output DP-2 scale 0",
            "output DP-2 scale -1",
            "output DP-2 scale inf",
            "output DP-2 scale NaN",
            "output DP-2 scale 1.5 --save --save",
            "output DP-2 vrr",
            "output DP-2 vrr on",
            "output DP-2 vrr always --sdr-white 200",
            "output * vrr always",
            "output status extra",
            "output DP-2 scale 1.5 --sdr-white 203",
            "output DP-2 scale 1.5 extra",
            "output * scale 1.5",
            "output DP-2 hdr",
            "output DP-2 hdr yes",
            "output DP-2 hdr on --sdr-white",
            "output DP-2 hdr on --sdr-white bright",
            "output DP-2 hdr on --sdr-white 0",
            "output DP-2 hdr on --sdr-white 203 --sdr-white 250",
            "output DP-2 hdr on --peak",
            "output DP-2 hdr on --peak 0",
            "output DP-2 hdr on --peak bright",
            "output DP-2 hdr on --peak 600 --peak 700",
            "output DP-2 hdr on --min",
            "output DP-2 hdr on --min -1",
            "output DP-2 hdr on --min NaN",
            "output DP-2 hdr on --min inf",
            "output DP-2 hdr on --min 0 --min 1",
            "output DP-2 scale 1.5 --peak 600",
            "output DP-2 vrr always --min 0",
            "output DP-2 hdr on --verbose",
            "output * hdr on",
            "output DP-2 power",
            "output DP-2 power standby",
            "output DP-2 power off --save",
            "ime",
            "ime start",
            "policy",
            "config",
            "config edit",
            "debug",
            "debug census extra",
            "debug capture extra",
            "debug surfaces extra",
            "debug toplevels extra",
            "debug toplevels --focused --focused",
            "debug toplevels --titles",
            "debug ui a b",
            "debug ui --focused",
            "debug scheduler",
            "debug scheduler predictive",
            "debug scheduler predictive yes",
            "debug scheduler predictive on off",
            "effects",
            "effects status extra",
            "effects reset zap expo",
            "toplevel",
            "toplevel list extra",
            "toplevel activate",
            "toplevel activate a b",
            "toplevel activate --focused",
            "toplevel close",
            "toplevel minimize 0000002a.7",
            "workspace",
            "workspace list extra",
            "workspace activate",
            "workspace activate two",
            "workspace activate -1",
            "workspace activate 2 3",
        ];
        for line in table {
            assert!(parse(&args(line)).is_err(), "{line:?}");
        }
    }

    #[test]
    fn arguments_that_are_not_unicode_are_a_usage_error() {
        let name = OsString::from_vec(b"DP-\xff".to_vec());
        let args = [
            OsString::from("output"),
            name,
            OsString::from("power"),
            OsString::from("on"),
        ];
        assert!(parse(&args).is_err());
    }

    #[test]
    fn a_usage_error_says_what_is_wrong() {
        let error = parse(&args("output DP-2 scale big")).unwrap_err();
        assert!(error.to_string().contains("big"), "{error}");
        let error = parse(&args("reboot")).unwrap_err();
        assert!(error.to_string().contains("reboot"), "{error}");
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! kokectl: asks a running kokeWM to do one thing over its IPC socket (m2-plan 4.9), and
//! prints its answer; or streams kokeWM's events (`events`, m6-plan 4.7).
//!
//! | Module | One sentence |
//! |---|---|
//! | `table` | every command's words, values, flags and what it does: the synopsis, the man page and the completions are made from it |
//! | `cli` | the arguments as a command |
//! | `client` | one exchange with kokeWM within a timeout, a conversation of them on one connection, or a subscription's connection |
//! | `agent` | peer listings, offers and an isolated command's filtered JSON exchange on the agent socket |
//! | `print` | kokeWM's answers for people |
//! | `events` | the event stream relayed as JSON lines, a snapshot's chunks joined |
//! | `ui_pages` | `debug ui WINDOW`'s text form asked for page by page and joined |
//! | `shot` | a window's screenshot asked for, waited for, and copied whole to its file or the standard output |
//! | `completions` | the shells' scripts, and what completes the word being typed |
//! | `man` (tests) | the man page, `data/man/kokectl.1` |
//!
//! Exit codes: 0 done, 1 kokeWM refused or the screenshot or agent command failed, 2
//! usage error, 3 kokeWM cannot be reached (no socket, no answer, an answer kokectl does not
//! understand, or the end of an event stream).

mod agent;
mod cli;
mod client;
mod completions;
mod events;
#[cfg(test)]
mod man;
mod print;
mod shot;
mod table;
mod ui_pages;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use cli::Command;
use events::Ended;
use koke_ipc::{ErrorCode, Request, Response, address, reply};

/// How long kokectl waits for kokeWM to take its request, and then to answer.
const TIMEOUT: Duration = Duration::from_secs(10);
/// How long a completion waits for kokeWM's names (a shell waits on it).
const COMPLETION_TIMEOUT: Duration = Duration::from_millis(500);

/// How kokectl ended.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Outcome {
    Done,
    /// kokeWM refused, or a screenshot failed or could not be written.
    Refused,
    Usage,
    Unreachable,
}

impl Outcome {
    fn code(self) -> u8 {
        match self {
            Self::Done => 0,
            Self::Refused => 1,
            Self::Usage => 2,
            Self::Unreachable => 3,
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let command = match cli::parse(&args) {
        Ok(command) => command,
        Err(e) => {
            let all: Vec<_> = table::COMMANDS.iter().collect();
            eprintln!("kokectl: {e}\n\n{}", table::usage(&all));
            return ExitCode::from(Outcome::Usage.code());
        }
    };
    ExitCode::from(run(command).code())
}

/// Carries out `command`: prints the synopsis or a completion, or asks kokeWM and prints its
/// answer, or relays its events, or copies a window's screenshot.
fn run(command: Command) -> Outcome {
    let request = match command {
        Command::Agent(command) => {
            let path = match socket() {
                Ok(path) => path,
                Err(outcome) => return outcome,
            };
            let stream = match client::agent(&path, TIMEOUT) {
                Ok(stream) => stream,
                Err(e) => {
                    eprintln!("kokectl: {e:#}");
                    return Outcome::Unreachable;
                }
            };
            return match command.execute(stream) {
                Ok(()) => Outcome::Done,
                Err(e) => {
                    eprintln!("kokectl: {e:#}");
                    Outcome::Refused
                }
            };
        }
        Command::Help(topic) => {
            let topic: Vec<&str> = topic.iter().map(String::as_str).collect();
            println!("{}", table::usage(&table::topic(&topic)));
            return Outcome::Done;
        }
        Command::Completions(shell) => {
            print!("{}", shell.script());
            return Outcome::Done;
        }
        Command::Complete(typed) => {
            let names = KokewmNames {
                path: socket().ok(),
            };
            for candidate in completions::candidates(&typed, &names) {
                println!("{candidate}");
            }
            return Outcome::Done;
        }
        Command::Events(events) => return stream_events(events),
        Command::ScreenshotWindow { request, to } => return screenshot_window(&request, &to),
        Command::Request(request) => request,
    };
    let path = match socket() {
        Ok(path) => path,
        Err(outcome) => return outcome,
    };
    let answered = match &request {
        Request::DebugUi {
            window: Some(window),
            text_page: None,
        } => {
            let pages = ui_pages::UiPages::of(window.clone());
            client::converse(&path, &pages.first(), pages, TIMEOUT).and_then(|end| match end {
                ui_pages::UiPagesEnd::Answer(answer) => Ok(answer),
                ui_pages::UiPagesEnd::Malformed(why) => {
                    Err(anyhow::anyhow!("kokeWM's answer is not understood: {why}"))
                }
            })
        }
        _ => client::ask(&path, &request, TIMEOUT),
    };
    match answered {
        Ok(Response::Ok(payload)) => match print::reply(&request, payload) {
            Ok(text) => {
                print!("{text}");
                Outcome::Done
            }
            Err(e) => {
                eprintln!("kokectl: kokeWM's answer is not understood: {e}");
                Outcome::Unreachable
            }
        },
        Ok(Response::Error { code, message }) => {
            eprintln!("kokectl: kokeWM refused ({code}): {message}");
            Outcome::Refused
        }
        Err(e) => {
            eprintln!("kokectl: {e:#}");
            Outcome::Unreachable
        }
    }
}

/// `events`: subscribes to `events` (every kind for none) and relays the stream to the
/// standard output until kokeWM ends it, or the reader of the output goes (done).
fn stream_events(events: Vec<koke_ipc::event::EventKind>) -> Outcome {
    let path = match socket() {
        Ok(path) => path,
        Err(outcome) => return outcome,
    };
    let stream = match client::subscribe(&path, &Request::Subscribe { events }, TIMEOUT) {
        Ok(stream) => stream,
        Err(e) => {
            eprintln!("kokectl: {e:#}");
            return Outcome::Unreachable;
        }
    };
    match events::relay(stream, std::io::stdout().lock()) {
        Ended::OutputGone => Outcome::Done,
        Ended::Refused(why) => {
            eprintln!("kokectl: {why}");
            Outcome::Refused
        }
        Ended::Closed => {
            eprintln!("kokectl: kokeWM ended the event stream");
            Outcome::Unreachable
        }
        Ended::Malformed(why) => {
            eprintln!("kokectl: kokeWM's event stream is not understood: {why}");
            Outcome::Unreachable
        }
    }
}

/// `screenshot window`: asks kokeWM for the window's picture, waits for it, and copies it to
/// `to` (said on the standard error otherwise, as are its notes).
fn screenshot_window(request: &Request, to: &shot::ShotOutput) -> Outcome {
    let path = match socket() {
        Ok(path) => path,
        Err(outcome) => return outcome,
    };
    let ended = client::converse(&path, request, shot::ShotConversation::default(), TIMEOUT);
    match ended {
        Ok(shot::ShotEnd::Written { ticket, picture }) => match picture.deliver(&ticket, to) {
            Ok(()) => {
                for note in picture.notes() {
                    eprintln!("kokectl: {note}");
                }
                Outcome::Done
            }
            Err(e) => {
                eprintln!("kokectl: the screenshot cannot be written: {e:#}");
                Outcome::Refused
            }
        },
        Ok(shot::ShotEnd::Refused {
            code: ErrorCode::Failed,
            message,
        }) => {
            eprintln!("kokectl: the screenshot failed: {message}");
            Outcome::Refused
        }
        Ok(shot::ShotEnd::Refused { code, message }) => {
            eprintln!("kokectl: kokeWM refused ({code}): {message}");
            Outcome::Refused
        }
        Ok(shot::ShotEnd::Malformed(why)) => {
            eprintln!("kokectl: kokeWM's answer is not understood: {why}");
            Outcome::Unreachable
        }
        Err(e) => {
            eprintln!("kokectl: {e:#}");
            Outcome::Unreachable
        }
    }
}

/// Where kokeWM listens, or (said on the standard error) that it cannot be found.
fn socket() -> Result<PathBuf, Outcome> {
    let var = std::env::var_os;
    address::client_socket_path(
        var(address::SOCKET_ENV).as_deref(),
        var(address::RUNTIME_DIR_ENV).as_deref(),
        var(address::DISPLAY_ENV).as_deref(),
    )
    .map_err(|e| {
        eprintln!(
            "kokectl: cannot find kokeWM: {e} (kokectl looks at $KOKEWM_SOCKET, or at \
             $XDG_RUNTIME_DIR/kokewm-$WAYLAND_DISPLAY.sock)"
        );
        Outcome::Unreachable
    })
}

/// The names completions ask kokeWM for, each in a short exchange; none when it cannot be
/// reached or answers otherwise.
struct KokewmNames {
    path: Option<PathBuf>,
}

impl KokewmNames {
    /// The payload of kokeWM's answer to `request`, if it answered it.
    fn ask(&self, request: &Request) -> Option<koke_ipc::Value> {
        let path = self.path.as_ref()?;
        match client::ask(path, request, COMPLETION_TIMEOUT).ok()? {
            Response::Ok(payload) => Some(payload),
            Response::Error { .. } => None,
        }
    }
}

impl completions::Names for KokewmNames {
    fn outputs(&self) -> Vec<String> {
        self.ask(&Request::Outputs)
            .and_then(|v| reply::decode::<reply::Outputs>(v).ok())
            .map(|o| o.outputs.into_iter().map(|o| o.name).collect())
            .unwrap_or_default()
    }

    fn windows(&self) -> Vec<String> {
        self.ask(&Request::DebugToplevels { focused: false })
            .and_then(|v| reply::decode::<reply::Toplevels>(v).ok())
            .map(|t| t.toplevels.into_iter().map(|t| t.id).collect())
            .unwrap_or_default()
    }

    fn effects(&self) -> Vec<String> {
        self.ask(&Request::EffectsStatus)
            .and_then(|v| reply::decode::<reply::Effects>(v).ok())
            .map(|e| e.effects.into_iter().map(|e| e.name).collect())
            .unwrap_or_default()
    }

    fn workspaces(&self) -> Vec<String> {
        self.ask(&Request::WorkspaceList)
            .and_then(|v| reply::decode::<reply::Workspaces>(v).ok())
            .map(|w| w.workspaces.into_iter().map(|w| w.id.to_string()).collect())
            .unwrap_or_default()
    }
}

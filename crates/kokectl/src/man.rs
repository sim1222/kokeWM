// SPDX-License-Identifier: GPL-3.0-or-later
//! kokectl's man page (m6-plan I3), in roff, made from the command table: kokectl's tests
//! check that `data/man/kokectl.1` is this page (and write it with `KOKECTL_BLESS=1`).

#[cfg(test)]
mod tests;

use crate::table::{COMMANDS, Spec, Tail, Value, Word};

/// The page, as installed at `data/man/kokectl.1`.
pub(crate) fn page() -> String {
    let mut page = String::from(HEAD);
    for spec in COMMANDS {
        page += &format!(".TP\n{}\n{}\n", synopsis(spec), text(spec.about));
    }
    page += TAIL;
    page
}

const HEAD: &str = r#".\" SPDX-License-Identifier: GPL-3.0-or-later
.\" Made from kokectl's command table (crates/kokectl/src/table.rs); kokectl's tests check it,
.\" and KOKECTL_BLESS=1 cargo test -p kokectl writes it again.
.TH KOKECTL 1 "" "kokeWM" "kokeWM Manual"
.SH NAME
kokectl \- ask a running kokeWM to do one thing, or stream its events
.SH SYNOPSIS
.B kokectl
.I COMMAND
.RI [ ARGUMENTS ]
.SH DESCRIPTION
kokectl talks to the kokeWM of the session over its IPC socket, in JSON lines.
Each command is one request: kokectl sends it, waits up to 10 seconds for kokeWM to take
it and answer, and prints the answer for people, or, with
.BR \-\-json ,
as kokeWM sent it: one line of JSON,
.B null
if there is nothing to tell.
If the request fails, nothing goes to standard output, with
.B \-\-json
neither: the reason goes to standard error as text, and the exit status tells the failures
apart (only
.B agent session
prints an object with "ok" false).
.B events
instead streams kokeWM's events as JSON lines, without a timeout, until it is interrupted
or kokeWM ends the stream.
.B agent run
uses a separate socket and keeps it open for the isolated command.
.B agent open
leaves a process that keeps one, for the commands that take its handle.
Only
.B agent observe
tells what a window shows; with
.B \-\-json
also the titles of the windows seen.
.SH COMMANDS
"#;

const TAIL: &str = r#".PP
.B \-\-save
also keeps the change in
.IR outputs.toml .
.SH EVENTS
The first line of
.B events
is a
.B sync
line: the state of the kinds subscribed to, with the
.B revision
it was made at.
Each change follows as a line of its own (such as
.BR toplevel_added ,
.B focus
or
.BR capture ).
A subscriber that did not read in time gets a
.B lagged
line with the number of changes it missed, then a
.B sync
line again.
Every line has
.BR seq ,
the number of the line in kokeWM's stream; a snapshot that kokeWM sends in chunks is
printed as one
.B sync
line with the
.B seq
of its last chunk.
kokeWM may add fields and events; a reader ignores those it does not know.
.SH AGENT CONTROL
kokeWM lets agents connect to a dedicated socket, at the IPC path with
.B .agent
appended, if its
.I config.toml
has
.EX
[agent]
control = true
.EE
Without it there is no such socket.
.B KOKEWM_AGENT_CONTROL
in kokeWM's environment, if set to
.B 1
or
.BR 0 ,
decides instead.
.PP
.B kokectl agent run \-\- COMMAND
requires
.I /usr/bin/bwrap
and permission to create isolated user, PID, IPC and network namespaces.
There is no fallback if sandbox setup fails.
The command runs in a private /tmp with a clean environment, read\-only
/usr/bin and runtime libraries, and no host terminal, home, Wayland or IPC socket.
Its standard error is discarded.
Pass a script as an argument to an installed interpreter, for example
.BR "python3 \-c" .
This example checks that the agent can get its status and exits silently on success.
.EX
kokectl agent run \-\- python3 \-c '
import json
print(json.dumps({"op":"status"}), flush=True)
raise SystemExit(0 if json.loads(input())["ok"] else 1)'
.EE
.PP
Add
.B \-\-dotnet
to share /usr/share/dotnet read\-only and give the sandbox a /proc of its own
processes, which the .NET runtime needs.
.PP
The compositor identifies the connecting process (kokectl) by its PID.
Other programs running as the same user can connect directly.
A PID does not prove sandbox isolation.
.PP
.B kokectl agent list
shows the peer numbers, process IDs and states of other connections, and their names.
A name is what a program calls itself, and proves nothing.
.B kokectl agent offer
proposes control for an existing peer. Use
.B \-\-access screen
for viewing alone or
.B \-\-access both
for viewing and control together (requires joint_request).
An offer still requires physical approval.
The isolated command cannot list peers, offer control or grant approval.
.EX
kokectl agent list
kokectl agent offer 5 \-\-window 00000001.1
kokectl agent offer 5 \-\-desktop \-\-seat separate
.EE
.PP
Input goes through the user's seat, as with
.BR "\-\-seat existing" ,
unless
.B \-\-seat separate
asks for a pointer and keyboard apart from the user's, with which the user and the agent can
work in the same application at once.
JSON requests choose alike by their "seat".
Some applications take no second seat.
If that of a window takes none within half a second of the approval, or all such seats are in
use, its input goes through the user's seat after all, without asking again: the prompt says
beforehand that this may happen.
If it cannot, the grant ends for the reason "seat_unsupported".
Control of the desktop never changes its seat.
Every application but those of X11 sees a separate seat, from the first approval that needs
one until the session ends.
Those that act on the newest seat only may stop taking the user's input, and GTK takes no seat
added after an application has started.
.PP
Write one JSON request per line to stdout, flush, and read one reply from stdin.
Keep each line within 16384 bytes including the newline.
Malformed JSON, excessive output, or disconnect ends the connection and
withdraws its requests and control.
Only the user can approve a request.
Use a window identifier from
.B debug toplevels
or request the entire desktop.
The optional "seat" field accepts "existing" or "separate".
.EX
{"op":"request","window":"00000001.1"}
{"op":"request","window":"00000001.1","seat":"existing"}
{"op":"request","desktop":true}
{"op":"status"}
.EE
After requesting control, poll status while pending or presenting.
Control is ready when the reply has
.B "ok"
true and
.B "state"
equal to "active".
The "idle" state means there is no current request or grant.
Check "target" and "seat" before sending input, including after an offer.
The "seat" field is null when idle.
Use the active reply's numeric epoch for input and release.
An unsuccessful reply has "ok" false and an "error" string.
For example, for epoch 1, with Linux input button and key codes and logical coordinates
relative to the window or global for the desktop, the operations are
.EX
{"op":"move","epoch":1,"x":40,"y":30}
{"op":"button","epoch":1,"button":272,"pressed":true}
{"op":"button","epoch":1,"button":272,"pressed":false}
{"op":"scroll","epoch":1,"x":0,"y":10}
{"op":"key","epoch":1,"code":30,"pressed":true}
{"op":"key","epoch":1,"code":30,"pressed":false}
{"op":"text","epoch":1,"text":"hello"}
{"op":"release","epoch":1}
.EE
Control does not include seeing.
A request with "access" "screen" asks for that alone, and needs a physical approval of its own.
Start a connection with
{"op":"hello","version":2,"id":1}
to use it, and give every request an "id" of its own; replies then have up to 65536 bytes.
Besides the operations above, "observe", "image_read", "click", "scroll_at", "chord" and
"wait" are available.
"hello" takes an optional "name" of 1 to 24 characters, which kokeWM shows beside the
number of the connection.
"scroll" and "scroll_at" take "unit" "notch" to turn a mouse wheel by whole notches, 64 each
way at most, instead of scrolling by logical pixels.
Pixels arrive in steps of 15 or fewer, of which there are 64 at most: a longer way takes longer
steps.
Each grant of input tells its "seat", which is the one in use once it is active, and by
"seat_fallback" whether that took the place of a separate one.
The reply to "status" lists the connection's last grants and requests that ended, with their
"reason", in "ended".
.SS One command at a time
.B kokectl agent open
prints a handle, and leaves a process that holds the connection to kokeWM.
Later commands act through it, one after another.
kokeWM shows the PID of that process, not of the program that runs the commands.
.EX
h=$(kokectl agent open \-\-window 00000001.1 \-\-screen \-\-input \-\-name 'My agent')
kokectl agent wait "$h" \-\-for active
seen=$(kokectl agent observe "$h" \-o window.png)
kokectl agent click "$h" 420 180 \-\-observation "$seen"
kokectl agent type "$h" 'hello'
kokectl agent wait "$h" \-\-for quiet
kokectl agent close "$h"
.EE
One approval grants both viewing and control. Older versions ask first to view, then to control.
If the first is denied, the second is not asked for.
If input goes through the user's seat though a separate one was asked for,
.B agent open
or
.B agent wait \-\-for active
says so on the standard error, as soon as it is known.
With
.BR \-\-observation ,
coordinates are pixels of that picture, and nothing is sent if what is at the point has
moved or changed since; observe again then.
Without it they are logical, as in JSON requests.
Success means that the input was delivered, not that the application acted on it.
How far an application scrolls for an amount is up to it, too.
A command whose grant has ended gives the reason when known:
.BR denied ,
.B unanswered
(in time),
.BR taken_back ,
.BR returned ,
.B expired
(time limit reached),
.B unused
(no use by the agent),
.B away
(no physical input by the user),
.B replaced
(by a request the user allowed instead),
.B prompt_outdated
(what the user was asked had changed),
.BR target_unavailable ,
.BR seat_unavailable ,
.B seat_unsupported
or
.BR display_unavailable .
.B agent status
keeps each reason it learns while another grant of the handle remains.
A reason can fall out of kokeWM's recent history before the handle learns it.
The handle ends when its last grant ends. Close it when done.
By default a window grant ends after 10 minutes without use or 30 minutes without user input.
For the desktop the defaults are 5 and 10 minutes, with a 30 minute limit
the user can extend by clicking. All three settings are configurable.
Dedicated sessions apply only the timeout for disuse.
For active grants SECONDS estimates the time left without further use or user input.
ENDS_BY names the earliest condition (unused, away or limit), or a dash if unknown.
Checking status does not count as use.
Its commands then fail with what ended them, for an hour at least.
Nothing asks for them again: open a new one.
Any program of the same user can use a handle; it is no proof of who runs a command.
.SS Dedicated sessions
.B kokectl agent session create
starts a kokeWM that is not the user's desktop.
Name it with
.B \-\-session ID
in
.B agent open
and
.BR "agent run" ,
which never connect to the desktop instead.
In a headless one the program that made it owns the grants, so no physical approval is
needed; in a nested one the user approves in its window.
Its programs run in bubblewrap without the network, the GPU and the user's files.
The session's kokeWM itself is an ordinary process of the user.
.EX
s=$(kokectl agent session create \-\-headless \-\-size 1280x800)
kokectl agent session launch "$s" \-\- foot
h=$(kokectl agent open \-\-session "$s" \-\-desktop \-\-screen \-\-input)
kokectl agent session close "$s"
.EE
.SH ENVIRONMENT
.TP
.B KOKEWM_SOCKET
The path of kokeWM's IPC socket.
.TP
.BR XDG_RUNTIME_DIR ", " WAYLAND_DISPLAY
Without
.BR KOKEWM_SOCKET ,
kokectl finds kokeWM at
.IR $XDG_RUNTIME_DIR/kokewm\-$WAYLAND_DISPLAY.sock .
The sockets of handles are in
.IR $XDG_RUNTIME_DIR/kokewm\-agents .
.SH EXIT STATUS
.TP
.B 0
Done.
.TP
.B 1
kokeWM refused the request (or the subscription) and said why,
or a window screenshot failed or could not be written.
Also returned if the sandbox, relay or isolated command fails, a handle is not open, or
.B agent wait
ended for another reason than the one waited for.
.TP
.B 2
The arguments are no command.
.TP
.B 3
kokeWM cannot be reached: no socket, no answer, an answer kokectl does not understand, or
the end of an event stream.
.SH EXAMPLES
.EX
kokectl output DP\-2 hdr toggle
kokectl output test DP\-2=3840x2160@144,hdr DP\-4=off
kokectl events \-\-kind toplevels,focus
kokectl screenshot window \-\-focused \-o shot.png
grim \-T "$(kokectl debug toplevels \-\-focused)"
.EE
.SH FILES
The shells' completions:
.IR data/completions/kokectl.bash ,
.I data/completions/_kokectl
and
.I data/completions/kokectl.fish
of kokeWM's tree (also printed by
.BR "kokectl completions" ).
"#;

/// `spec`'s synopsis in roff: its words bold, its values italic.
fn synopsis(spec: &Spec) -> String {
    let bold = |word: &str| format!("\\fB{}\\fR", escape(word));
    let italic = |value: Value| format!("\\fI{}\\fR", escape(value.placeholder()));
    let mut parts: Vec<String> = spec
        .words
        .iter()
        .map(|word| match *word {
            Word::Literal(word) => bold(word),
            Word::OneOf(words) => words.iter().map(|w| bold(w)).collect::<Vec<_>>().join("|"),
            Word::Value(value) => italic(value),
        })
        .collect();
    match spec.tail {
        Tail::Nothing => {}
        Tail::Optional(value) => parts.push(format!("[{}]", italic(value))),
        Tail::Repeated(value) => parts.push(format!("[{} ...]", italic(value))),
    }
    for flag in spec.flags {
        let value = flag
            .value
            .map(|v| format!(" {}", italic(v)))
            .unwrap_or_default();
        let repeats = if flag.repeats { "..." } else { "" };
        parts.push(format!("[{}{value}]{repeats}", bold(flag.name)));
    }
    parts.join(" ")
}

/// `text` as a line of roff text.
fn text(text: &str) -> String {
    let text = escape(text);
    if text.starts_with(['.', '\'']) {
        format!("\\&{text}")
    } else {
        text
    }
}

/// `text` with roff's escapes: a backslash, and a hyphen as a minus (what is typed).
fn escape(text: &str) -> String {
    text.replace('\\', "\\e").replace('-', "\\-")
}

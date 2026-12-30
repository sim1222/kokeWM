// SPDX-License-Identifier: GPL-3.0-or-later
//! kokectl's commands as one table (m6-plan I3): each command's words, the values and flags
//! it takes, and what it does. The synopsis of `help`, the man page and the shells'
//! completions are made from it, and the parser (`cli`) takes the commands it lists (the L1
//! argument table: every command parses, every example names a command of the table).

#[cfg(test)]
mod tests;

/// A word of a command.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Word {
    /// This word.
    Literal(&'static str),
    /// One of these words.
    OneOf(&'static [&'static str]),
    /// A value the user gives.
    Value(Value),
}

/// A kind of value a command takes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Value {
    /// An output's connector name.
    Output,
    /// The connector name of an output that shows the desktop, not of a mirror.
    DesktopOutput,
    /// An output's connector name, or `*` for all of them.
    OutputOrAll,
    /// The connector name of the output to mirror, or `off` for none.
    MirrorSource,
    /// A number, named by its placeholder.
    Number(&'static str),
    /// A change of `output test`: `NAME=SETTING[,SETTING...]`.
    TestChange,
    /// A mapped toplevel's identifier (`debug toplevels`').
    Window,
    /// The same, or [`FOCUSED`] for the window with the focus.
    WindowOrFocused,
    /// The connector name of an output that shows the desktop, or [`FOCUSED`] for the one
    /// with the window that has the focus.
    OutputOrFocused,
    Seat,
    /// A workspace's identifier (`workspace list`').
    Workspace,
    /// A heavy effect's name.
    Effect,
    /// Kinds of events, separated by commas.
    Kinds,
    /// A file to write, or `-` for the standard output. It completes to nothing: the shells'
    /// scripts hand every word to kokectl and fall back to no file names.
    File,
    /// A setting of `output NAME pacing`: `limiter=on|off`, `max-fps=HZ`, `headroom=HZ`,
    /// `lfc=on|off`, or `flicker=off|clamp|hold-fixed`.
    PacingSetting,
    /// The first words of a command (for `help`).
    Topic,
    Program,
    Argument,
    /// What only the user knows, named by its placeholder. It completes to nothing.
    Text(&'static str),
    /// One of these, named by its placeholder.
    Choice {
        name: &'static str,
        of: &'static [&'static str],
    },
}

impl Value {
    /// How the synopsis names it.
    pub(crate) fn placeholder(self) -> &'static str {
        match self {
            Self::Output | Self::DesktopOutput => "NAME",
            Self::OutputOrAll => "NAME|*",
            Self::MirrorSource => "SOURCE|off",
            Self::Number(name) => name,
            Self::TestChange => "NAME=SETTING[,SETTING...]",
            Self::Window => "WINDOW",
            Self::WindowOrFocused => "WINDOW|--focused",
            Self::OutputOrFocused => "NAME|--focused",
            Self::Seat => "existing|separate",
            Self::Workspace => "WORKSPACE",
            Self::Effect => "EFFECT",
            Self::Kinds => "KIND[,KIND...]",
            Self::File => "FILE|-",
            Self::PacingSetting => "SETTING",
            Self::Topic | Self::Program => "COMMAND",
            Self::Argument => "ARG",
            Self::Text(name) | Self::Choice { name, .. } => name,
        }
    }

    /// Whether `arg`, which starts as a flag does, may be it all the same.
    fn takes_flag(self, arg: &str) -> bool {
        match self {
            Self::Argument => true,
            Self::WindowOrFocused | Self::OutputOrFocused => arg == FOCUSED,
            _ => false,
        }
    }
}

/// What names the window with the focus where a command takes a window, and its output where
/// one takes an output.
pub(crate) const FOCUSED: &str = "--focused";

/// A flag of a command, after its words.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Flag {
    /// Its name, its dashes included.
    pub(crate) name: &'static str,
    /// The value it takes (`--flag VALUE` or `--flag=VALUE`), if any.
    pub(crate) value: Option<Value>,
    /// Whether it may be given more than once.
    pub(crate) repeats: bool,
}

/// What may follow a command's words, besides its flags.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Tail {
    /// Nothing.
    Nothing,
    /// At most one value.
    Optional(Value),
    /// Any number of values.
    Repeated(Value),
}

/// One command.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Spec {
    /// Its words.
    pub(crate) words: &'static [Word],
    /// What may follow them.
    pub(crate) tail: Tail,
    /// Its flags.
    pub(crate) flags: &'static [Flag],
    /// What it does: one or more sentences, without a line break.
    pub(crate) about: &'static str,
    /// Its arguments in an example that parses.
    pub(crate) example: &'static str,
}

const fn flag(name: &'static str) -> Flag {
    Flag {
        name,
        value: None,
        repeats: false,
    }
}

const fn flag_of(name: &'static str, value: Value) -> Flag {
    Flag {
        name,
        value: Some(value),
        repeats: false,
    }
}

use Word::{Literal as L, OneOf, Value as V};

const SAVE: Flag = flag("--save");
pub(crate) const SEATS: [&str; 2] = ["existing", "separate"];
const SEAT: Flag = flag_of("--seat", Value::Seat);
pub(crate) const ACCESSES: [&str; 3] = ["input", "screen", "both"];
pub(crate) const BUTTONS: [&str; 3] = ["left", "right", "middle"];
pub(crate) const WAITS: [&str; 3] = ["active", "change", "quiet"];
const ACCESS: Flag = flag_of(
    "--access",
    Value::Choice {
        name: "ACCESS",
        of: &ACCESSES,
    },
);
const BUTTON: Flag = flag_of(
    "--button",
    Value::Choice {
        name: "BUTTON",
        of: &BUTTONS,
    },
);
const OBSERVATION: Flag = flag_of("--observation", Value::Text("ID"));
const JSON: Flag = flag("--json");
const OPEN: &[Flag] = &[
    flag("--screen"),
    flag("--input"),
    flag_of(
        "--seat",
        Value::Choice {
            name: "SEAT",
            of: &SEATS,
        },
    ),
    flag_of("--session", Value::Text("ID")),
    flag_of("--name", Value::Text("NAME")),
];
const SESSION: &[Flag] = &[
    flag_of("--size", Value::Text("WxH")),
    flag_of("--scale", Value::Number("N")),
    flag("--owned"),
    JSON,
];
const HANDLE: Word = V(Value::Text("HANDLE"));
const ON_OFF: Word = OneOf(&["on", "off"]);
const WINDOW: Word = V(Value::WindowOrFocused);
const OUTPUT: Flag = flag_of("--output", Value::DesktopOutput);

/// Every command, in the order of the synopsis.
pub(crate) const COMMANDS: &[Spec] = &[
    Spec {
        words: &[L("outputs")],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "the outputs as kokeWM shows them; --json: kokeWM's answer as a JSON line",
        example: "outputs",
    },
    Spec {
        words: &[
            L("output"),
            V(Value::Output),
            L("scale"),
            V(Value::Number("SCALE")),
        ],
        tail: Tail::Nothing,
        flags: &[SAVE],
        about: "show output NAME at SCALE (such as 1.5)",
        example: "output DP-2 scale 1.5 --save",
    },
    Spec {
        words: &[
            L("output"),
            V(Value::Output),
            L("hdr"),
            OneOf(&["on", "off", "toggle"]),
        ],
        tail: Tail::Nothing,
        flags: &[
            flag_of("--sdr-white", Value::Number("N")),
            flag_of("--peak", Value::Number("N")),
            flag_of("--min", Value::Number("N")),
            SAVE,
        ],
        about: "drive output NAME in HDR10 or SDR (toggle: the other), with SDR white at N \
                cd/m2, and the display's peak and minimum at N cd/m2 over its EDID's; HDR \
                above hdr_max_refresh_hz takes the fastest refresh it allows, and SDR its own \
                mode again",
        example: "output DP-2 hdr on --sdr-white 203 --save",
    },
    Spec {
        words: &[L("output"), V(Value::Output), L("color")],
        tail: Tail::Nothing,
        flags: &[],
        about: "the color output NAME's screen shows, as color-managed clients are told it",
        example: "output DP-2 color",
    },
    Spec {
        words: &[L("output"), V(Value::OutputOrAll), L("power"), ON_OFF],
        tail: Tail::Nothing,
        flags: &[],
        about: "power output NAME, or all of them (*)",
        example: "output * power off",
    },
    Spec {
        words: &[
            L("output"),
            V(Value::Output),
            L("vrr"),
            OneOf(&["off", "on-demand", "always"]),
        ],
        tail: Tail::Nothing,
        flags: &[SAVE],
        about: "run output NAME's VRR never, while its content asks for it, or always",
        example: "output DP-2 vrr on-demand",
    },
    Spec {
        words: &[L("output"), V(Value::Output), L("pacing")],
        tail: Tail::Repeated(Value::PacingSetting),
        flags: &[SAVE],
        about: "configure opt-in VRR pacing on output NAME; SETTING: limiter=on|off, \
                max-fps=HZ, headroom=HZ, lfc=on|off or flicker=off|clamp|hold-fixed",
        example: "output DP-2 pacing limiter=on headroom=3 flicker=clamp",
    },
    Spec {
        words: &[
            L("output"),
            V(Value::Output),
            L("mirror"),
            V(Value::MirrorSource),
        ],
        tail: Tail::Nothing,
        flags: &[SAVE],
        about: "show on output NAME the image of output SOURCE instead of windows of its own, \
                scaled to fit, or (off) its own windows again",
        example: "output HDMI-A-1 mirror DP-2 --save",
    },
    Spec {
        words: &[L("output"), L("status")],
        tail: Tail::Nothing,
        flags: &[],
        about: "each output's VRR: its mode, range, and whether it runs and why",
        example: "output status",
    },
    Spec {
        words: &[L("output"), L("test")],
        tail: Tail::Repeated(Value::TestChange),
        flags: &[],
        about: "TEST the outputs as kokeWM wants them, with these changes, on the whole display \
                without applying anything; SETTING: off, on, hdr, sdr or WIDTHxHEIGHT[@HZ]",
        example: "output test DP-2=3840x2160@144,hdr DP-4=off",
    },
    Spec {
        words: &[L("ime"), L("restart")],
        tail: Tail::Nothing,
        flags: &[],
        about: "restart the input method",
        example: "ime restart",
    },
    Spec {
        words: &[L("input-devices")],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "the input devices, with the name, vendor and product that [[input.device]] in \
                config.toml matches, what each is set to, and the output a drawing tablet \
                spans; --json: kokeWM's answer as a JSON line",
        example: "input-devices",
    },
    Spec {
        words: &[L("policy"), L("restart")],
        tail: Tail::Nothing,
        flags: &[],
        about: "restart the policy process",
        example: "policy restart",
    },
    Spec {
        words: &[L("policy"), L("message"), V(Value::Text("NAME"))],
        tail: Tail::Optional(Value::Text("BODY")),
        flags: &[],
        about: "send the policy the message NAME (up to 64 bytes) with the text BODY (up to 4096 \
                bytes, empty if left out), whose meaning is the policy's own; an error if no \
                policy process that takes messages decides now, or after 64 in a second; to \
                send --help or -h, put -- before policy",
        example: "policy message volume 42",
    },
    Spec {
        words: &[L("config"), L("reload")],
        tail: Tail::Nothing,
        flags: &[],
        about: "read the configuration again",
        example: "config reload",
    },
    Spec {
        words: &[L("shortcuts"), L("list")],
        tail: Tail::Nothing,
        flags: &[],
        about: "the applications' global shortcuts and their keys, each application under its \
                [global_shortcuts] heading and each shortcut by its id, as config.toml takes \
                them",
        example: "shortcuts list",
    },
    Spec {
        words: &[L("toplevel"), L("list")],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "the mapped windows as a taskbar sees them: identifier, app_id, output and \
                states (no titles); an app_id with a space, a control, a quote or a \
                backslash, or of -, shows quoted as a string; --json: a JSON line, with each \
                window's frame (geometry) and workspace too",
        example: "toplevel list --json",
    },
    Spec {
        words: &[L("toplevel"), L("activate"), WINDOW],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "ask to activate window WINDOW (restore it, show its group, raise and focus it) \
                as a taskbar's click does: the policy decides, and while the session is locked \
                it waits for the unlock",
        example: "toplevel activate 0000002a.7",
    },
    Spec {
        words: &[L("toplevel"), L("close"), WINDOW],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "ask to close window WINDOW, or the one with the focus (--focused, wherever a \
                command takes it), as a taskbar's close does: the policy decides, then its \
                client is asked to close it",
        example: "toplevel close --focused",
    },
    Spec {
        words: &[
            L("toplevel"),
            OneOf(&["maximize", "minimize", "fullscreen"]),
            WINDOW,
            OneOf(&["on", "off", "toggle"]),
        ],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "ask to maximize, minimize or fullscreen window WINDOW (toggle: the other than \
                it is) as a taskbar does: the policy decides, and the answer tells that it was \
                asked; while the session is locked a restore waits for the unlock",
        example: "toplevel maximize --focused toggle",
    },
    Spec {
        words: &[
            L("toplevel"),
            L("move"),
            WINDOW,
            V(Value::Number("X")),
            V(Value::Number("Y")),
        ],
        tail: Tail::Nothing,
        flags: &[OUTPUT, JSON],
        about: "put the top left corner of window WINDOW's frame at X Y in the global logical \
                space, or from the top left of output NAME, as if you had dropped it there: on \
                another output it joins the workspace shown there, and at least 32 px of it \
                stay on an output; refused for a maximized or fullscreen window, one you are \
                dragging, and while the session is locked",
        example: "toplevel move 0000002a.7 40 40 --output DP-2",
    },
    Spec {
        words: &[
            L("toplevel"),
            L("resize"),
            WINDOW,
            V(Value::Number("WIDTH")),
            V(Value::Number("HEIGHT")),
        ],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "give window WINDOW's frame WIDTH by HEIGHT logical pixels, within the limits \
                its client set, its top left corner where it is; refused as toplevel move",
        example: "toplevel resize --focused 1280 800",
    },
    Spec {
        words: &[L("toplevel"), L("send"), WINDOW],
        tail: Tail::Nothing,
        flags: &[flag_of("--workspace", Value::Workspace), OUTPUT, JSON],
        about: "send window WINDOW, its parent and its dialogs to workspace WORKSPACE, to the \
                workspace output NAME shows, or to WORKSPACE on NAME (one of the two flags at \
                least), without switching to it; on another output it keeps its offset from \
                the top left inside the usable area, and a maximized or fullscreen window fills \
                that output; refused for a workspace whose monitor is away, for a window too \
                large for that output, for one you are dragging, and while the session is \
                locked",
        example: "toplevel send --focused --workspace 2",
    },
    Spec {
        words: &[L("workspace"), L("list")],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "the workspaces as a taskbar sees them: each group the policy declared, its \
                identifier, name, output and cell, and whether its output shows it; a name \
                with a space, a control, a quote or a backslash, or of -, or empty, shows \
                quoted as a string",
        example: "workspace list",
    },
    Spec {
        words: &[L("workspace"), L("activate"), V(Value::Workspace)],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "ask to show workspace WORKSPACE on its output as a taskbar's activate and \
                commit do: the policy decides, and while the session is locked it waits for \
                the unlock",
        example: "workspace activate 2",
    },
    Spec {
        words: &[L("share"), L("window"), WINDOW],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "show window WINDOW in every switchable share that runs: one you started by \
                picking \"切り替えられる対象\" among the windows of the portal's dialog; a \
                window [[capture.hide]] hides from shares shows black; fails while no such \
                share runs, and is refused while the session is locked",
        example: "share window --focused",
    },
    Spec {
        words: &[L("share"), L("output"), V(Value::OutputOrFocused)],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "show output NAME, or the one with the focused window (without one, the \
                pointer's), in every switchable share that runs, as share window does a \
                window; refused for an output that is off",
        example: "share output DP-2",
    },
    Spec {
        words: &[L("share"), L("none")],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "show black in every switchable share that runs, which goes on (also while the \
                session is locked)",
        example: "share none",
    },
    Spec {
        words: &[L("share"), L("status")],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "what each switchable share that runs shows, a line each: window WINDOW, output \
                NAME, or nothing",
        example: "share status",
    },
    Spec {
        words: &[L("session"), L("exit")],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "end the session as the exit binding pressed twice does, asking nothing (for a \
                logout menu); refused while the session is locked",
        example: "session exit",
    },
    Spec {
        words: &[L("screenshot"), L("window")],
        tail: Tail::Nothing,
        flags: &[
            flag("--focused"),
            flag_of("--id", Value::Window),
            flag("--no-shadow"),
            flag_of("-o", Value::File),
        ],
        about: "a PNG of window WINDOW (--id) or of the focused one (--focused; one of the \
                two), drawn by kokeWM from the window alone with kokeWM's title bar and border \
                and the theme's shadow (--no-shadow: the frame alone) on a transparent \
                background, at its output's scale; -o is required: -o FILE writes FILE (a \
                UTF-8 path; whole or not at all, through .FILE.kokectl-PID beside it, which a \
                kokectl killed meanwhile leaves; made as the umask allows), -o - the standard \
                output (nothing before the picture is written; a copy that fails midway may \
                leave part of it); refused while the session is locked; the capture indicator \
                shows meanwhile (unless turned off)",
        example: "screenshot window --focused -o shot.png",
    },
    Spec {
        words: &[L("events")],
        tail: Tail::Nothing,
        flags: &[Flag {
            name: "--kind",
            value: Some(Value::Kinds),
            repeats: true,
        }],
        about: "stream kokeWM's events of these kinds (all without --kind) as JSON lines until \
                interrupted: a sync line of their state first and again after a lag, then a \
                line a change; KIND: outputs, toplevels, focus, groups, capture, policy, config \
                or effects (with each output's blur; no titles)",
        example: "events --kind toplevels,focus",
    },
    Spec {
        words: &[L("debug"), L("census")],
        tail: Tail::Nothing,
        flags: &[],
        about: "kokeWM's resource counts",
        example: "debug census",
    },
    Spec {
        words: &[L("debug"), L("frames")],
        tail: Tail::Nothing,
        flags: &[],
        about: "the GPU time of each pass of every output's latest frames (the decorations' \
                blur among them), how their starts were planned, and how often each output was \
                asked to draw and what its attempts ended in",
        example: "debug frames",
    },
    Spec {
        words: &[L("debug"), L("vrr")],
        tail: Tail::Nothing,
        flags: &[],
        about: "per-output VRR pacing diagnostics: async flip requests and KMS acceptance, \
                the last_non_repeat reason when available (e.g. accepted or unsupported_modifier), \
                limiter state and measured deadline error, inferred vs observed LFC state, \
                flicker stability policy, and fresh vs repeat counters",
        example: "debug vrr",
    },
    Spec {
        words: &[L("debug"), L("capture")],
        tail: Tail::Nothing,
        flags: &[],
        about: "the capture sessions: who captures what (pid and executable, no titles) and \
                their counts",
        example: "debug capture",
    },
    Spec {
        words: &[L("debug"), L("surfaces")],
        tail: Tail::Nothing,
        flags: &[],
        about: "each window's surfaces with their color: description, representation, format, \
                modifier, composited or not (no titles)",
        example: "debug surfaces",
    },
    Spec {
        words: &[L("debug"), L("toplevels")],
        tail: Tail::Nothing,
        flags: &[flag("--focused")],
        about: "the mapped windows' identifiers and app_ids (no titles); --focused prints the \
                focused window's identifier alone (for grim -T)",
        example: "debug toplevels --focused",
    },
    Spec {
        words: &[L("debug"), L("ui")],
        tail: Tail::Optional(Value::WindowOrFocused),
        flags: &[],
        about: "the decorations: their counts, and what each window shows (its revision, \
                insets and nodes); with WINDOW, that window alone and its decoration's text \
                form (no titles)",
        example: "debug ui 0000002a.7",
    },
    Spec {
        words: &[L("debug"), L("gpu-lost")],
        tail: Tail::Nothing,
        flags: &[],
        about: "inject a GPU device loss (needs --debug-allow-gpu-lost)",
        example: "debug gpu-lost",
    },
    Spec {
        words: &[L("debug"), L("scheduler"), L("predictive"), ON_OFF],
        tail: Tail::Nothing,
        flags: &[],
        about: "start the renders as predicted, or at once, until [scheduler] predictive \
                changes (an A/B of the scheduler)",
        example: "debug scheduler predictive off",
    },
    Spec {
        words: &[L("effects"), L("status")],
        tail: Tail::Nothing,
        flags: &[],
        about: "the heavy effects: their trial markers and what the GPU time budget sent back \
                to its default; the users' shaders: their states and trials; and each output's \
                blur: enabled, fallen back to its tint for a cooling, or probed again, its \
                glasses' blurs and reuses, and those past its blur area (keeping their blur, or \
                drawn as their tint)",
        example: "effects status",
    },
    Spec {
        words: &[L("effects"), L("reset")],
        tail: Tail::Optional(Value::Effect),
        flags: &[],
        about: "take EFFECT (every effect, and every user shader, if none) out of its \
                quarantine and its budget's revert",
        example: "effects reset zap",
    },
    Spec {
        words: &[L("agent"), L("list")],
        tail: Tail::Nothing,
        flags: &[],
        about: "list connected agents by peer number, process ID, state and the name each gave itself (- without one)",
        example: "agent list",
    },
    Spec {
        words: &[
            L("agent"),
            L("offer"),
            V(Value::Number("PEER")),
            L("--window"),
            V(Value::Window),
        ],
        tail: Tail::Nothing,
        flags: &[SEAT, ACCESS],
        about: "propose window control for PEER, viewing with --access screen, or both with --access both, subject to physical approval (default seat: existing)",
        example: "agent offer 1 --window 00000001.1 --seat existing",
    },
    Spec {
        words: &[
            L("agent"),
            L("offer"),
            V(Value::Number("PEER")),
            L("--desktop"),
        ],
        tail: Tail::Nothing,
        flags: &[SEAT, ACCESS],
        about: "propose desktop control for PEER, viewing with --access screen, or both with --access both, subject to physical approval (default seat: existing)",
        example: "agent offer 1 --desktop --seat separate",
    },
    Spec {
        words: &[L("agent"), L("open"), L("--window"), V(Value::Window)],
        tail: Tail::Nothing,
        flags: OPEN,
        about: "ask to see (--screen), to control (--input), or both, one window, and print a handle for the commands below; both share one approval on supporting compositors. Close the handle when done. Grants can expire from disuse, user inactivity or a time limit. Input goes through the user's seat (existing), or with --seat separate through one of its own, unless the window cannot have that, which is then said. kokeWM shows NAME, 24 characters at most, beside the agent's number",
        example: "agent open --window 00000001.1 --screen --input",
    },
    Spec {
        words: &[L("agent"), L("open"), L("--desktop")],
        tail: Tail::Nothing,
        flags: OPEN,
        about: "the same for the entire desktop",
        example: "agent open --desktop --screen",
    },
    Spec {
        words: &[L("agent"), L("status"), HANDLE],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "the state of the grants of HANDLE",
        example: "agent status 0123456789abcdef0123456789abcdef --json",
    },
    Spec {
        words: &[L("agent"), L("observe"), HANDLE, L("-o"), V(Value::File)],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "write a picture of what HANDLE may see to FILE, and print the observation ID (--json: also its size, mapping and windows)",
        example: "agent observe 0123456789abcdef0123456789abcdef -o window.png",
    },
    Spec {
        words: &[
            L("agent"),
            L("click"),
            HANDLE,
            V(Value::Number("X")),
            V(Value::Number("Y")),
        ],
        tail: Tail::Nothing,
        flags: &[OBSERVATION, BUTTON, flag_of("--count", Value::Number("N"))],
        about: "click BUTTON (left, right or middle) N times at the logical point X Y, or at the pixel X Y of the picture of --observation, unless what is there has changed since",
        example: "agent click 0123456789abcdef0123456789abcdef 420 180 --observation o-1",
    },
    Spec {
        words: &[
            L("agent"),
            L("move"),
            HANDLE,
            V(Value::Number("X")),
            V(Value::Number("Y")),
        ],
        tail: Tail::Nothing,
        flags: &[OBSERVATION],
        about: "move the pointer",
        example: "agent move 0123456789abcdef0123456789abcdef 420 180",
    },
    Spec {
        words: &[
            L("agent"),
            L("scroll"),
            HANDLE,
            V(Value::Number("X")),
            V(Value::Number("Y")),
            V(Value::Number("DX")),
            V(Value::Number("DY")),
        ],
        tail: Tail::Nothing,
        flags: &[OBSERVATION, flag("--notches")],
        about: "scroll by DX DY logical pixels at X Y, or with --notches by as many whole notches of a mouse wheel (64 at most); right and down are positive",
        example: "agent scroll 0123456789abcdef0123456789abcdef 420 180 0 -30",
    },
    Spec {
        words: &[
            L("agent"),
            L("drag"),
            HANDLE,
            V(Value::Number("X1")),
            V(Value::Number("Y1")),
            V(Value::Number("X2")),
            V(Value::Number("Y2")),
        ],
        tail: Tail::Nothing,
        flags: &[OBSERVATION, BUTTON],
        about: "drag from X1 Y1 to X2 Y2; if that fails midway nothing is dropped and the input grant is returned",
        example: "agent drag 0123456789abcdef0123456789abcdef 10 10 80 40",
    },
    Spec {
        words: &[
            L("agent"),
            L("chord"),
            HANDLE,
            V(Value::Text("KEY[+KEY...]")),
        ],
        tail: Tail::Nothing,
        flags: &[],
        about: "press the keys together, named by their place on a US keyboard (ctrl, shift, alt, super, enter, esc, tab, f1, a, 1, left ...) or as code:N, a Linux key code",
        example: "agent chord 0123456789abcdef0123456789abcdef ctrl+l",
    },
    Spec {
        words: &[L("agent"), L("type"), HANDLE, V(Value::Text("TEXT"))],
        tail: Tail::Nothing,
        flags: &[],
        about: "type TEXT (247 characters at most)",
        example: "agent type 0123456789abcdef0123456789abcdef hello",
    },
    Spec {
        words: &[
            L("agent"),
            L("wait"),
            HANDLE,
            L("--for"),
            V(Value::Choice {
                name: "EVENT",
                of: &WAITS,
            }),
        ],
        tail: Tail::Nothing,
        flags: &[
            flag_of("--since", Value::Number("N")),
            flag_of("--quiet-ms", Value::Number("N")),
            flag_of("--timeout-ms", Value::Number("N")),
        ],
        about: "wait until every grant asked for is active (active), something changed since the last observation or the revision --since (change), or nothing changed for --quiet-ms (quiet); exits 1 if that did not happen in time",
        example: "agent wait 0123456789abcdef0123456789abcdef --for active",
    },
    Spec {
        words: &[L("agent"), L("close"), HANDLE],
        tail: Tail::Nothing,
        flags: &[],
        about: "return the access of HANDLE, interrupting a command that waits",
        example: "agent close 0123456789abcdef0123456789abcdef",
    },
    Spec {
        words: &[L("agent"), L("run"), L("--"), V(Value::Program)],
        tail: Tail::Repeated(Value::Argument),
        flags: &[],
        about: "run COMMAND in a bubblewrap sandbox with agent JSON requests on stdout and replies on stdin",
        example: "agent run -- sh -c true",
    },
    Spec {
        words: &[
            L("agent"),
            L("run"),
            L("--dotnet"),
            L("--"),
            V(Value::Program),
        ],
        tail: Tail::Repeated(Value::Argument),
        flags: &[],
        about: "the same with the .NET runtime of /usr/share/dotnet",
        example: "agent run --dotnet -- dotnet --info",
    },
    Spec {
        words: &[
            L("agent"),
            L("run"),
            L("--session"),
            V(Value::Text("ID")),
            L("--"),
            V(Value::Program),
        ],
        tail: Tail::Repeated(Value::Argument),
        flags: &[],
        about: "the same with the agent connection of a dedicated session (--dotnet may follow ID)",
        example: "agent run --session 0123456789abcdef0123456789abcdef -- sh -c true",
    },
    Spec {
        words: &[L("agent"), L("session"), L("create"), L("--headless")],
        tail: Tail::Nothing,
        flags: SESSION,
        about: "start a kokeWM apart from the desktop, without a display, and print its ID; it ends after 30 minutes without a connection, or with --owned when the standard input closes",
        example: "agent session create --headless --size 1280x800",
    },
    Spec {
        words: &[L("agent"), L("session"), L("create"), L("--nested")],
        tail: Tail::Nothing,
        flags: SESSION,
        about: "the same in a window of the current Wayland session",
        example: "agent session create --nested --size 1280x800",
    },
    Spec {
        words: &[L("agent"), L("session"), L("list")],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "list the dedicated sessions",
        example: "agent session list",
    },
    Spec {
        words: &[L("agent"), L("session"), L("attach"), V(Value::Text("ID"))],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "check that a dedicated session answers, and print the path of its agent socket",
        example: "agent session attach 0123456789abcdef0123456789abcdef",
    },
    Spec {
        words: &[
            L("agent"),
            L("session"),
            L("launch"),
            V(Value::Text("ID")),
            L("--"),
            V(Value::Program),
        ],
        tail: Tail::Repeated(Value::Argument),
        flags: &[],
        about: "run COMMAND in a dedicated session, without the network, the GPU or the files of the user, and print its process ID (--json may follow ID)",
        example: "agent session launch 0123456789abcdef0123456789abcdef -- foot",
    },
    Spec {
        words: &[L("agent"), L("session"), L("close"), V(Value::Text("ID"))],
        tail: Tail::Nothing,
        flags: &[JSON],
        about: "end a dedicated session and its programs",
        example: "agent session close 0123456789abcdef0123456789abcdef",
    },
    Spec {
        words: &[L("version")],
        tail: Tail::Nothing,
        flags: &[],
        about: "the versions of kokeWM and kokectl",
        example: "version",
    },
    Spec {
        words: &[L("completions"), OneOf(&["bash", "zsh", "fish"])],
        tail: Tail::Nothing,
        flags: &[],
        about: "the completion script of a shell (as installed from data/completions)",
        example: "completions zsh",
    },
    Spec {
        words: &[L("help")],
        tail: Tail::Repeated(Value::Topic),
        flags: &[],
        about: "this text, or the commands that start with COMMAND",
        example: "help output",
    },
];

impl Spec {
    /// Its synopsis: `output NAME hdr on|off|toggle [--sdr-white N] … [--save]`.
    #[cfg(test)]
    pub(crate) fn synopsis(&self) -> String {
        self.synopsis_parts().join(" ")
    }

    /// The parts of its synopsis, each a word or something in brackets.
    fn synopsis_parts(&self) -> Vec<String> {
        let mut parts: Vec<String> = self.words.iter().map(|w| word_text(*w)).collect();
        match self.tail {
            Tail::Nothing => {}
            Tail::Optional(value) => parts.push(format!("[{}]", value.placeholder())),
            Tail::Repeated(value) => parts.push(format!("[{} ...]", value.placeholder())),
        }
        for flag in self.flags {
            let value = flag
                .value
                .map(|v| format!(" {}", v.placeholder()))
                .unwrap_or_default();
            let repeats = if flag.repeats { "..." } else { "" };
            parts.push(format!("[{}{value}]{repeats}", flag.name));
        }
        parts
    }

    #[cfg(test)]
    /// Whether `args`, all of a command's arguments, have this command's shape: its words,
    /// then its flags (with their values) and tail in any order. Values are not checked.
    pub(crate) fn matches(&self, args: &[&str]) -> bool {
        self.after_words(args)
            .is_some_and(|rest| self.rest(rest).is_some_and(|rest| rest.complete))
    }

    /// What may come next after `done`, the arguments before the one being typed; `None`
    /// when `done` is not the start of this command.
    pub(crate) fn next(&self, done: &[&str]) -> Option<Vec<Next>> {
        if let Some(word) = self.words.get(done.len())
            && self.words[..done.len()]
                .iter()
                .zip(done)
                .all(|(w, d)| accepts(*w, d))
        {
            return Some(vec![Next::from_word(*word)]);
        }
        let rest = self.rest(self.after_words(done)?)?;
        if let Some(value) = rest.awaits {
            return Some(vec![Next::Value(value)]);
        }
        let mut next = Vec::new();
        let tail = match self.tail {
            Tail::Nothing => None,
            Tail::Optional(value) => (rest.tail == 0).then_some(value),
            Tail::Repeated(value) => Some(value),
        };
        next.extend(tail.map(Next::Value));
        next.extend(
            self.flags
                .iter()
                .filter(|f| f.repeats || !rest.used.contains(&f.name))
                .map(|f| Next::Word(f.name)),
        );
        Some(next)
    }

    /// How many of `done` this command's words name as words, not values.
    fn literals(&self, done: &[&str]) -> usize {
        self.words
            .iter()
            .zip(done)
            .filter(|(w, _)| !matches!(w, Word::Value(_)))
            .count()
    }

    /// The arguments after this command's words, if `args` starts with them.
    fn after_words<'a, 'b>(&self, args: &'a [&'b str]) -> Option<&'a [&'b str]> {
        let (words, rest) = args.split_at_checked(self.words.len())?;
        self.words
            .iter()
            .zip(words)
            .all(|(w, a)| accepts(*w, a))
            .then_some(rest)
    }

    /// What `rest`, the arguments after the words, holds of the flags and the tail; `None`
    /// for one that is neither.
    fn rest(&self, rest: &[&str]) -> Option<Rest> {
        let mut seen = Rest {
            used: Vec::new(),
            tail: 0,
            awaits: None,
            complete: true,
        };
        let mut args = rest.iter();
        while let Some(&arg) = args.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) if arg.starts_with("--") => (name, Some(value)),
                _ => (arg, None),
            };
            if let Some(flag) = self.flags.iter().find(|f| f.name == name) {
                if seen.used.contains(&flag.name) && !flag.repeats {
                    return None;
                }
                seen.used.push(flag.name);
                if let (Some(value), None) = (flag.value, inline) {
                    if args.next().is_none() {
                        seen.awaits = Some(value);
                        seen.complete = false;
                    }
                } else if flag.value.is_none() && inline.is_some() {
                    return None;
                }
                continue;
            }
            let fits = match self.tail {
                Tail::Nothing => false,
                Tail::Optional(value) => seen.tail == 0 && takes(value, arg),
                Tail::Repeated(value) => takes(value, arg),
            };
            if !fits {
                return None;
            }
            seen.tail += 1;
        }
        Some(seen)
    }
}

/// What the arguments after a command's words held.
struct Rest {
    used: Vec<&'static str>,
    tail: usize,
    /// The value of a flag given last, without it.
    awaits: Option<Value>,
    /// No flag waits for its value.
    complete: bool,
}

/// What may come next in a command.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// This word.
    Word(&'static str),
    /// One of these words.
    OneOf(&'static [&'static str]),
    /// A value.
    Value(Value),
}

impl Next {
    fn from_word(word: Word) -> Self {
        match word {
            Word::Literal(word) => Self::Word(word),
            Word::OneOf(words) => Self::OneOf(words),
            Word::Value(value) => Self::Value(value),
        }
    }
}

/// Whether `arg` may be `value` by how it starts.
fn takes(value: Value, arg: &str) -> bool {
    !arg.starts_with("--") || value.takes_flag(arg)
}

/// Whether `arg` may be `word`.
fn accepts(word: Word, arg: &str) -> bool {
    match word {
        Word::Literal(literal) => arg == literal,
        Word::OneOf(words) => words.contains(&arg),
        Word::Value(value) => !arg.is_empty() && takes(value, arg),
    }
}

/// How the synopsis shows `word`.
fn word_text(word: Word) -> String {
    match word {
        Word::Literal(literal) => literal.into(),
        Word::OneOf(words) => words.join("|"),
        Word::Value(value) => value.placeholder().into(),
    }
}

/// What may come next after `done` in any command, of the commands whose words `done` names
/// most literally: after `output test`, what follows `output test`, not what follows an output
/// named `test`.
pub(crate) fn next(done: &[&str]) -> Vec<Next> {
    let ranked: Vec<(usize, Vec<Next>)> = COMMANDS
        .iter()
        .filter_map(|spec| Some((spec.literals(done), spec.next(done)?)))
        .collect();
    let best = ranked.iter().map(|(rank, _)| *rank).max().unwrap_or(0);
    ranked
        .into_iter()
        .filter(|(rank, _)| *rank == best)
        .flat_map(|(_, next)| next)
        .collect()
}

/// The command `args` (all of its arguments) has the shape of, if any.
#[cfg(test)]
pub(crate) fn find(args: &[&str]) -> Option<&'static Spec> {
    COMMANDS.iter().find(|spec| spec.matches(args))
}

/// The commands that start with the words `topic` (every command for none).
pub(crate) fn topic(topic: &[&str]) -> Vec<&'static Spec> {
    COMMANDS
        .iter()
        .filter(|spec| {
            topic.len() <= spec.words.len()
                && spec.words.iter().zip(topic).all(|(w, t)| accepts(*w, t))
        })
        .collect()
}

/// The first word of every command, once each, in order.
pub(crate) fn first_words() -> Vec<&'static str> {
    let mut words: Vec<&'static str> = Vec::new();
    for spec in COMMANDS {
        if let Some(Word::Literal(word)) = spec.words.first()
            && !words.contains(word)
        {
            words.push(word);
        }
    }
    words
}

/// The synopsis of `specs` for `help`: each command with what it does, wrapped to 80 columns.
pub(crate) fn usage(specs: &[&Spec]) -> String {
    const COLUMN: usize = 47;
    const WIDTH: usize = 80;
    /// Of the lines on which a long synopsis goes on.
    const INDENT: usize = 6;
    let mut text = String::from("usage: kokectl COMMAND\ncommands:\n");
    for spec in specs {
        let parts = spec.synopsis_parts();
        let parts = wrap(parts.iter().map(String::as_str), WIDTH - INDENT);
        let synopsis = format!("  {}", parts.join(&format!("\n{:INDENT$}", "")));
        let mut lines = wrap(spec.about.split_whitespace(), WIDTH - COLUMN).into_iter();
        if synopsis.len() < COLUMN {
            let first = lines.next().unwrap_or_default();
            text += &format!("{synopsis:<COLUMN$}{first}\n");
        } else {
            text += &format!("{synopsis}\n");
        }
        for line in lines {
            text += &format!("{:COLUMN$}{line}\n", "");
        }
    }
    text.push_str(
        "--save also keeps the change in outputs.toml.\n\
         kokectl finds kokeWM at $KOKEWM_SOCKET, or else at\n\
         $XDG_RUNTIME_DIR/kokewm-$WAYLAND_DISPLAY.sock.\n\
         exit codes: 0 done, 1 refused or failed, 2 usage error, 3 cannot reach kokeWM",
    );
    text
}

/// `words` in lines of at most `width` characters (a longer word alone).
fn wrap<'a>(words: impl Iterator<Item = &'a str>, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in words {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! L1: kokectl's completions (m6-plan I3): what completes the word being typed, from the
//! command table and the names kokeWM tells, and the shells' scripts as installed.

use std::cell::Cell;
use std::path::Path;

use super::{Names, Shell, candidates};

/// kokeWM's names, counting how often they were asked for.
#[derive(Default)]
struct Told {
    asked: Cell<usize>,
}

impl Names for Told {
    fn outputs(&self) -> Vec<String> {
        self.asked.set(self.asked.get() + 1);
        vec!["DP-2".into(), "DP-4".into(), "HDMI-A-2".into()]
    }

    fn desktop_outputs(&self) -> Vec<String> {
        self.asked.set(self.asked.get() + 1);
        vec!["DP-2".into(), "HDMI-A-2".into()]
    }

    fn windows(&self) -> Vec<String> {
        self.asked.set(self.asked.get() + 1);
        vec!["0000002a.7".into(), "0000002a.8".into()]
    }

    fn effects(&self) -> Vec<String> {
        self.asked.set(self.asked.get() + 1);
        vec!["zap".into(), "expo".into()]
    }

    fn workspaces(&self) -> Vec<String> {
        self.asked.set(self.asked.get() + 1);
        vec!["1".into(), "2".into(), "13".into()]
    }
}

fn complete(line: &str) -> Vec<String> {
    complete_with(line, &Told::default())
}

/// `line`'s words, the last being typed (a line that ends in a space types an empty word).
fn complete_with(line: &str, names: &Told) -> Vec<String> {
    let mut typed: Vec<String> = line.split(' ').map(Into::into).collect();
    if line.is_empty() {
        typed = vec![String::new()];
    }
    candidates(&typed, names)
}

#[test]
fn the_first_word_is_a_command() {
    let first = complete("");
    assert_eq!(first[..3], ["outputs", "output", "ime"]);
    assert!(first.contains(&"events".to_owned()), "{first:?}");
    assert!(!first.iter().any(|w| w.starts_with("__")), "{first:?}");
    assert_eq!(complete("ou"), ["outputs", "output"]);
    assert_eq!(complete("de"), ["debug"]);
    assert_eq!(complete("reboot "), Vec::<String>::new());
}

#[test]
fn values_come_from_kokewm_and_words_from_the_table() {
    assert_eq!(
        complete("output "),
        ["DP-2", "DP-4", "HDMI-A-2", "*", "status", "test"]
    );
    assert_eq!(complete("output D"), ["DP-2", "DP-4"]);
    assert_eq!(
        complete("output DP-2 "),
        ["scale", "hdr", "color", "power", "vrr", "pacing", "mirror"]
    );
    assert_eq!(complete("output DP-2 hdr "), ["on", "off", "toggle"]);
    assert_eq!(
        complete("output DP-2 hdr on --"),
        ["--sdr-white", "--peak", "--min", "--save"]
    );
    assert_eq!(complete("output DP-2 hdr on --save --p"), ["--peak"]);
    assert_eq!(complete("output DP-2 scale "), Vec::<String>::new());
    assert_eq!(
        complete("output HDMI-A-2 mirror "),
        ["DP-2", "DP-4", "HDMI-A-2", "off"]
    );
    assert_eq!(complete("output HDMI-A-2 mirror off "), ["--save"]);
    assert_eq!(
        complete("debug ui "),
        ["0000002a.7", "0000002a.8", "--focused"]
    );
    assert_eq!(
        complete("share "),
        ["window", "output", "none", "status"],
        "what a switchable share shows"
    );
    assert_eq!(
        complete("share output "),
        ["DP-2", "HDMI-A-2", "--focused"],
        "those that show the desktop"
    );
    assert_eq!(
        complete("agent offer 5 --desktop --access "),
        ["input", "screen", "both"]
    );
    assert_eq!(complete("effects reset e"), ["expo"]);
    assert_eq!(
        complete("agent offer 5 --window 0000002a.7 "),
        ["--seat", "--access"]
    );
    assert_eq!(
        complete("agent offer 5 --desktop --seat "),
        ["existing", "separate"]
    );
    assert_eq!(
        complete("agent offer 5 --desktop --seat existing "),
        ["--access"]
    );
    assert_eq!(
        complete("agent wait HANDLE --for "),
        ["active", "change", "quiet"]
    );
    assert!(complete("agent close ").is_empty(), "handles are not told");
    assert_eq!(complete("completions "), ["bash", "zsh", "fish"]);
    assert_eq!(complete("help de"), ["debug"]);
}

/// m6-plan I4: the windows and workspaces come from kokeWM.
#[test]
fn toplevels_and_workspaces_complete_kokewms_names() {
    assert_eq!(
        complete("toplevel "),
        [
            "list",
            "activate",
            "close",
            "maximize",
            "minimize",
            "fullscreen",
            "move",
            "resize",
            "send"
        ]
    );
    assert_eq!(
        complete("toplevel activate "),
        ["0000002a.7", "0000002a.8", "--focused"]
    );
    assert_eq!(complete("toplevel activate --"), ["--focused"]);
    assert_eq!(complete("toplevel close 0000002a.8 "), ["--json"]);
    assert_eq!(
        complete("toplevel maximize --focused "),
        ["on", "off", "toggle"]
    );
    assert_eq!(complete("toplevel move --focused "), Vec::<String>::new());
    assert_eq!(
        complete("toplevel move --focused 0 0 --output "),
        ["DP-2", "HDMI-A-2"],
        "no mirror"
    );
    assert_eq!(
        complete("toplevel send --focused "),
        ["--workspace", "--output", "--json"]
    );
    assert_eq!(
        complete("toplevel send --focused --workspace 1"),
        ["1", "13"]
    );
    assert_eq!(complete("session "), ["exit"]);
    assert_eq!(complete("workspace "), ["list", "activate"]);
    assert_eq!(complete("workspace activate 1"), ["1", "13"]);
}

/// CP-M6-3 G5-3: `help`'s topic completes the next word of the commands it starts, not the
/// first word again; nothing past a whole command.
#[test]
fn helps_topic_completes_the_next_word_of_its_commands() {
    assert_eq!(complete("help debug u"), ["ui"]);
    assert_eq!(
        complete("help debug "),
        [
            "census",
            "frames",
            "vrr",
            "capture",
            "surfaces",
            "toplevels",
            "ui",
            "gpu-lost",
            "scheduler"
        ]
    );
    assert_eq!(complete("help debug ui "), Vec::<String>::new());
    assert_eq!(complete("help output "), ["status", "test"]);
    assert_eq!(
        complete("help output DP-2 "),
        ["scale", "hdr", "color", "power", "vrr", "pacing", "mirror"]
    );
    assert_eq!(complete("help workspace a"), ["activate"]);
    assert_eq!(complete("help reboot "), Vec::<String>::new());
}

/// judgment-log 149 (D21): `screenshot window`'s flags complete, its window from kokeWM's
/// names, and its file to nothing: the scripts hand every word to kokectl and fall back to no
/// file names.
#[test]
fn a_screenshots_file_completes_to_nothing() {
    assert!(complete("").contains(&"screenshot".to_owned()));
    assert_eq!(complete("screenshot "), ["window"]);
    assert_eq!(
        complete("screenshot window "),
        ["--focused", "--id", "--no-shadow", "-o"]
    );
    assert_eq!(
        complete("screenshot window --id "),
        ["0000002a.7", "0000002a.8"]
    );
    assert_eq!(
        complete("screenshot window --focused -o "),
        Vec::<String>::new()
    );
    assert_eq!(
        complete("screenshot window --focused -o sh"),
        Vec::<String>::new()
    );
}

#[test]
fn lists_complete_after_their_last_comma() {
    assert_eq!(complete("events --kind to"), ["toplevels"]);
    assert_eq!(complete("events --kind outputs,f"), ["outputs,focus"]);
    assert_eq!(complete("events --kind=c"), Vec::<String>::new());
    assert_eq!(complete("events --kind outputs "), ["--kind"]);
    assert_eq!(complete("output test "), ["DP-2=", "DP-4=", "HDMI-A-2="]);
    assert_eq!(complete("output test DP-2=o"), ["DP-2=off", "DP-2=on"]);
    assert_eq!(complete("output test DP-2=off,h"), ["DP-2=off,hdr"]);
}

#[test]
fn kokewm_is_asked_only_for_the_names_a_value_needs() {
    let told = Told::default();
    complete_with("debug ", &told);
    complete_with("output DP-2 hdr ", &told);
    complete_with("events --kind ", &told);
    assert_eq!(told.asked.get(), 0);
    complete_with("output ", &told);
    assert_eq!(told.asked.get(), 1, "once, though two values name outputs");
}

/// The scripts as installed (`data/completions/`) are what `kokectl completions SHELL`
/// prints. `KOKECTL_BLESS=1` writes them again (look at the diff before keeping it).
#[test]
fn the_installed_scripts_are_kokectls() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/completions");
    for shell in [Shell::Bash, Shell::Zsh, Shell::Fish] {
        let path = dir.join(shell.file_name());
        if std::env::var_os("KOKECTL_BLESS").is_some() {
            std::fs::create_dir_all(&dir).expect("the directory");
            std::fs::write(&path, shell.script()).expect("the script is written");
        }
        let installed = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{}: {e} (KOKECTL_BLESS=1 writes it)", path.display()));
        assert_eq!(installed, shell.script(), "{}", path.display());
        assert!(
            shell.script().contains("kokectl __complete --"),
            "{shell:?}"
        );
    }
}

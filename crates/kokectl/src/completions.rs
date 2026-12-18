// SPDX-License-Identifier: GPL-3.0-or-later
//! The shells' completions (m6-plan I3): each shell's script hands the words typed to
//! `kokectl __complete -- WORD...`, which prints what may complete the last of them, a line
//! each: the words of the command table (`table`), and the names of what kokeWM has (its
//! outputs, windows and effects; asked only when a value needs them, and none when kokeWM
//! cannot be reached).

#[cfg(test)]
mod tests;

use std::cell::OnceCell;

use koke_ipc::event::EventKind;

use crate::cli::kind_name;
use crate::table::{self, Next, Value, Word, first_words};

/// A shell kokectl completes in.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Shell {
    Bash,
    Zsh,
    Fish,
}

impl Shell {
    /// The shell named `name`.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "bash" => Some(Self::Bash),
            "zsh" => Some(Self::Zsh),
            "fish" => Some(Self::Fish),
            _ => None,
        }
    }

    /// Its completion script, as installed from `data/completions/`.
    pub(crate) fn script(self) -> &'static str {
        match self {
            Self::Bash => BASH,
            Self::Zsh => ZSH,
            Self::Fish => FISH,
        }
    }

    /// The script's file in `data/completions/`, named as the shell looks for it.
    #[cfg(test)]
    pub(crate) fn file_name(self) -> &'static str {
        match self {
            Self::Bash => "kokectl.bash",
            Self::Zsh => "_kokectl",
            Self::Fish => "kokectl.fish",
        }
    }
}

/// bash's: words split at `=` (bash's word breaks) are not completed past it.
const BASH: &str = r#"# SPDX-License-Identifier: GPL-3.0-or-later
# kokectl's completion for bash (`kokectl completions bash`, data/completions/kokectl.bash):
# kokectl itself tells what completes the word being typed.
_kokectl() {
    mapfile -t COMPREPLY < <(kokectl __complete -- "${COMP_WORDS[@]:1:COMP_CWORD}" 2>/dev/null)
}
complete -o nosort -F _kokectl kokectl
"#;

const ZSH: &str = r#"#compdef kokectl
# SPDX-License-Identifier: GPL-3.0-or-later
# kokectl's completion for zsh (`kokectl completions zsh`, data/completions/_kokectl, for a
# directory of $fpath): kokectl itself tells what completes the word being typed.
local -a candidates open
candidates=("${(@f)$(kokectl __complete -- "${(@)words[2,CURRENT]}" 2>/dev/null)}")
candidates=(${candidates:#})
open=(${(M)candidates:#*=})
candidates=(${candidates:#*=})
compadd -- "${candidates[@]}"
compadd -S '' -- "${open[@]}"
"#;

const FISH: &str = r#"# SPDX-License-Identifier: GPL-3.0-or-later
# kokectl's completion for fish (`kokectl completions fish`, data/completions/kokectl.fish,
# for a directory of $fish_complete_path): kokectl itself tells what completes the word
# being typed.
function __kokectl_complete
    set -l words (commandline -opc)
    set -e words[1]
    set -l current (commandline -ct)
    kokectl __complete -- $words "$current" 2>/dev/null
end
complete -c kokectl -f -a '(__kokectl_complete)'
"#;

/// The names of what kokeWM has that values complete to.
pub(crate) trait Names {
    /// The outputs' connector names.
    fn outputs(&self) -> Vec<String>;
    /// The mapped toplevels' identifiers.
    fn windows(&self) -> Vec<String>;
    /// The heavy effects' names.
    fn effects(&self) -> Vec<String>;
    /// The workspaces' identifiers.
    fn workspaces(&self) -> Vec<String>;
}

/// The settings of a change of `output test` that complete (a mode is typed).
const SETTINGS: [&str; 4] = ["off", "on", "hdr", "sdr"];

/// What may complete the last of `typed` (none typed: an empty word), in the table's order,
/// once each.
pub(crate) fn candidates(typed: &[String], names: &dyn Names) -> Vec<String> {
    let (current, done) = typed
        .split_last()
        .map_or(("", &[][..]), |(c, d)| (c.as_str(), d));
    let done: Vec<&str> = done.iter().map(String::as_str).collect();
    let names = Asked::new(names);
    let mut out: Vec<String> = Vec::new();
    for next in table::next(&done) {
        let words = match next {
            Next::Word(word) => vec![word.to_owned()],
            Next::OneOf(words) => words.iter().map(|&w| w.to_owned()).collect(),
            Next::Value(Value::Topic) => topic_words(&done),
            Next::Value(value) => values(value, current, &names),
        };
        for word in words {
            if word.starts_with(current) && !out.contains(&word) {
                out.push(word);
            }
        }
    }
    out
}

/// What `value` may be while `current` is typed.
fn values(value: Value, current: &str, names: &Asked<'_>) -> Vec<String> {
    match value {
        Value::Output => names.outputs().to_vec(),
        Value::OutputOrAll => {
            let mut all = names.outputs().to_vec();
            all.push("*".into());
            all
        }
        Value::Number(_) => Vec::new(),
        Value::TestChange => match current.rfind([',', '=']) {
            Some(at) if current.contains('=') => listed(&current[..=at], SETTINGS),
            _ => names.outputs().iter().map(|n| format!("{n}=")).collect(),
        },
        Value::Window => names.windows().to_vec(),
        Value::Seat => listed("", table::SEATS),
        Value::Effect => names.effects().to_vec(),
        Value::Workspace => names.workspaces().to_vec(),
        Value::Kinds => {
            let prefix = current.rfind(',').map_or("", |at| &current[..=at]);
            listed(prefix, EventKind::ALL.map(kind_name))
        }
        Value::PacingSetting => listed(
            "",
            [
                "limiter=on",
                "limiter=off",
                "max-fps=",
                "headroom=",
                "lfc=on",
                "lfc=off",
                "flicker=off",
                "flicker=clamp",
                "flicker=hold-fixed",
            ],
        ),
        Value::Topic => first_words().into_iter().map(Into::into).collect(),
        Value::File | Value::Program | Value::Argument => Vec::new(),
    }
}

/// What may follow `help`'s topic in `done` (`help` and the words after it): the next word
/// of each command the topic starts, as the command table has it (a word or one of words; a
/// value is the user's to type), none past a whole command (CP-M6-3 G5-3).
fn topic_words(done: &[&str]) -> Vec<String> {
    let topic = done.get(1..).unwrap_or_default();
    let mut words = Vec::new();
    for spec in table::topic(topic) {
        match spec.words.get(topic.len()) {
            Some(Word::Literal(word)) => words.push((*word).to_owned()),
            Some(Word::OneOf(all)) => words.extend(all.iter().map(|&w| w.to_owned())),
            Some(Word::Value(_)) | None => {}
        }
    }
    words
}

/// `prefix` followed by each of `words`.
fn listed<const N: usize>(prefix: &str, words: [&str; N]) -> Vec<String> {
    words.iter().map(|w| format!("{prefix}{w}")).collect()
}

/// kokeWM's names, each asked for once, when first needed.
struct Asked<'a> {
    names: &'a dyn Names,
    outputs: OnceCell<Vec<String>>,
    windows: OnceCell<Vec<String>>,
    effects: OnceCell<Vec<String>>,
    workspaces: OnceCell<Vec<String>>,
}

impl<'a> Asked<'a> {
    fn new(names: &'a dyn Names) -> Self {
        Self {
            names,
            outputs: OnceCell::new(),
            windows: OnceCell::new(),
            effects: OnceCell::new(),
            workspaces: OnceCell::new(),
        }
    }

    fn outputs(&self) -> &[String] {
        self.outputs.get_or_init(|| self.names.outputs())
    }

    fn windows(&self) -> &[String] {
        self.windows.get_or_init(|| self.names.windows())
    }

    fn effects(&self) -> &[String] {
        self.effects.get_or_init(|| self.names.effects())
    }

    fn workspaces(&self) -> &[String] {
        self.workspaces.get_or_init(|| self.names.workspaces())
    }
}

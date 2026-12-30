// SPDX-License-Identifier: GPL-3.0-or-later
//! The template's texts in the user's language, with the names and numbers of what is shown.

use super::template::{Data, Say};
use super::typography::Phrase;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Language {
    Japanese,
    English,
}

/// What a text can name.
#[derive(Debug, Clone, Default)]
pub(super) struct Values<'a> {
    pub(super) app_name: String,
    pub(super) identity: String,
    pub(super) window_number: String,
    pub(super) requester: &'a str,
    /// Someone else's text, like the app's name: never one of our words' holes.
    pub(super) agent_name: &'a str,
    pub(super) seat: &'static str,
    pub(super) notice: &'a str,
    pub(super) joint: usize,
    pub(super) tight_summary: bool,
    pub(super) controls: usize,
    pub(super) views: usize,
    pub(super) unused: u64,
    pub(super) away: u64,
    pub(super) limit: u64,
    pub(super) minutes: u32,
    pub(super) peer: u64,
    pub(super) pid: u32,
}

impl Values<'_> {
    fn get(&self, data: Data) -> &str {
        match data {
            Data::AppName => &self.app_name,
            Data::Identity => &self.identity,
            Data::WindowNumber => &self.window_number,
            Data::Requester => self.requester,
            Data::AgentName => self.agent_name,
            Data::Seat => self.seat,
            Data::Notice => self.notice,
        }
    }

    /// Only our own words have holes: a name that looks like one stays as it is.
    fn fill(&self, words: &str) -> String {
        let words = if self.tight_summary {
            words.replace(" + ", "+").replace(" 件", "件")
        } else {
            words.to_owned()
        };
        words
            .replace("{Joint}", &self.joint.to_string())
            .replace("{Controls}", &self.controls.to_string())
            .replace("{Views}", &self.views.to_string())
            .replace("{Unused}", &self.unused.to_string())
            .replace("{Away}", &self.away.to_string())
            .replace("{Limit}", &self.limit.to_string())
            .replace("{Minutes}", &self.minutes.to_string())
            .replace("{Peer}", &self.peer.to_string())
            .replace("{Pid}", &self.pid.to_string())
    }
}

/// A text before it is made safe to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Text {
    native: String,
    ascii: String,
    /// All of it is our own.
    ours: bool,
}

const DOT: &str = " · ";

impl Text {
    fn outside(text: &str) -> Self {
        Self {
            native: text.to_owned(),
            ascii: text.to_owned(),
            ours: false,
        }
    }

    /// The dots between names are hyphens where a font has none.
    pub(super) fn phrase(self) -> Phrase {
        if self.ours {
            return Phrase::fixed(self.native, self.ascii);
        }
        Phrase {
            native: Phrase::outside(&self.native).native,
            ascii: Phrase::outside(&self.ascii.replace(DOT, " - ")).ascii,
        }
    }

    /// The whole text in lines of `room` at `size`.
    pub(super) fn lines(&self, room: f64, size: f64) -> Vec<Phrase> {
        let line = |native: String| Self {
            ascii: native.clone(),
            native,
            ours: self.ours,
        };
        (wrap(&self.native, room, size).into_iter())
            .map(|native| line(native).phrase())
            .collect()
    }
}

impl Language {
    pub(super) fn of(locale: &str) -> Self {
        let language = locale.split(['_', '-', '.', '@']).next();
        if language.is_some_and(|l| l.eq_ignore_ascii_case("ja")) {
            Self::Japanese
        } else {
            Self::English
        }
    }

    pub(super) fn say(self, say: &Say, values: &Values<'_>) -> Text {
        let ours = |ja: &str, en: &str| {
            let ascii = values.fill(en);
            Text {
                native: match self {
                    Self::Japanese => values.fill(ja),
                    Self::English => ascii.clone(),
                },
                ascii,
                ours: true,
            }
        };
        match *say {
            Say::Words { ja, en } => ours(ja, en),
            Say::Of(data) => Text::outside(values.get(data)),
            Say::Known(data, table) => {
                let text = values.get(data);
                match table.iter().find(|(en, _)| *en == text) {
                    Some((en, ja)) => ours(ja, en),
                    None => Text::outside(text),
                }
            }
            Say::Join(parts) => {
                let texts: Vec<_> = parts.iter().map(|part| self.say(part, values)).collect();
                let join = |of: fn(&Text) -> &str, separator: &str| {
                    let parts = texts.iter().map(of).filter(|text| !text.is_empty());
                    parts.collect::<Vec<_>>().join(separator)
                };
                Text {
                    native: join(
                        |text| &text.native,
                        if values.tight_summary { "·" } else { DOT },
                    ),
                    ascii: join(
                        |text| &text.ascii,
                        if values.tight_summary { "-" } else { DOT },
                    ),
                    ours: false,
                }
            }
        }
    }
}

/// `text` in lines that fit `room` at `size` in any usual sans-serif, none of it left out.
/// It breaks after a space or a mark where one is near the end.
fn wrap(text: &str, room: f64, size: f64) -> Vec<String> {
    let advance = |c: char| match c {
        'M' | 'W' | 'm' | 'w' | '@' | '%' => 1.0,
        'A'..='Z' | '&' | '+' | '<' | '=' | '>' | '~' | '#' => 0.84,
        ' ' | '.' | ',' | ':' | '\'' | 'f' | 'i' | 'j' | 'l' | 'r' | 't' => 0.44,
        c if c.is_ascii() => 0.66,
        _ => 1.02,
    };
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0.;
    for c in text.chars() {
        let next = advance(c) * size;
        if used + next > room && !line.is_empty() {
            let marks = [' ', '.', '-', '_', '、', '。', 'を'];
            let cut = line.rmatch_indices(marks).next();
            let cut = cut.map(|(i, mark)| i + mark.len());
            let cut = cut.filter(|&i| i < line.len() && i * 2 > line.len());
            let rest = cut.map_or_else(String::new, |i| line.split_off(i));
            lines.push(std::mem::replace(&mut line, rest));
            used = line.chars().map(|c| advance(c) * size).sum();
        }
        line.push(c);
        used += next;
    }
    lines.push(line);
    lines
}

#[cfg(test)]
mod tests;

// SPDX-License-Identifier: GPL-3.0-or-later
//! What is so of a request or a grant, in the template's terms, and what its buttons decide.

use super::View;
use super::rows::{Conflict, Counts, Row, forced, rows};
use super::template::{Act, Color, Fact, Palette};
use super::words::{Language, Values};
use crate::app::agent::{
    Access, Agent, Decision, EndsBy, Grant, Notice, Remaining, Scope, SeatMode,
};

/// Shown while a prompt's time is not known.
const FULL: Remaining = Remaining {
    secs: 30,
    total: 30,
};

/// Everything a part can ask about what it is of.
#[derive(Debug)]
pub(super) struct Subject<'a> {
    of: Of<'a>,
    facts: Vec<Fact>,
    pub(super) accent: Color,
    pub(super) left: Option<Remaining>,
    pub(super) values: Values<'a>,
}

#[derive(Debug, Clone, Copy)]
enum Of<'a> {
    Request,
    /// All the active grants.
    Active,
    /// One of them, in their list.
    Entry(Row<'a>),
    /// One of them, on its window.
    Badge(&'a Grant),
    Notice,
}

/// What `view` shows, as [`Subject`]s.
#[derive(Debug, Clone, Copy)]
pub(super) struct Facts<'a> {
    pub(super) view: &'a View,
    pub(super) language: Language,
    pub(super) narrow: bool,
    pub(super) accents: Palette,
}

impl<'a> Facts<'a> {
    pub(super) fn request(&self, request: &'a Grant) -> Subject<'a> {
        let active = &self.view.panel.active;
        let mut subject = self.of_grant(Of::Request, request);
        let terms = request.terms;
        subject.facts.extend(holding([
            (Fact::Joint, request.pair.is_some()),
            (Fact::HasAway, terms.away.is_some()),
            (Fact::HasLimit, terms.limit.is_some()),
        ]));
        subject.values.unused = terms.unused.as_secs() / 60;
        subject.values.away = terms.away.map_or(0, |d| d.as_secs() / 60);
        subject.values.limit = terms.limit.map_or(0, |d| d.as_secs() / 60);
        if active.iter().any(|g| g.ended_by_request(request)) {
            subject.facts.push(Fact::Conflict);
        }
        // What the same connection has of the other kind of access.
        let mut others = (active.iter())
            .filter(|g| g.peer == request.peer && g.controls() != request.controls())
            .peekable();
        let some = others.peek().is_some();
        if others.any(|g| g.scope == Scope::Desktop || g.scope == request.scope) {
            subject.facts.push(Fact::OtherWhole);
        } else if some && request.scope == Scope::Desktop {
            subject.facts.push(Fact::OtherPart);
        }
        subject.left.get_or_insert(FULL);
        subject
    }

    pub(super) fn active(&self) -> Subject<'a> {
        let mut accents = self.view.panel.active.iter().map(|g| self.accent(g));
        let mut subject = self.subject(Of::Active);
        subject.values.tight_summary = self.narrow
            && subject.values.joint > 0
            && subject.values.controls > 0
            && subject.values.views > 0;
        subject.accent = accents
            .find(|accent| *accent != self.accents.view)
            .unwrap_or(self.accents.view);
        subject
    }

    pub(super) fn entry(&self, row: Row<'a>) -> Subject<'a> {
        let mut subject = self.of_grant(Of::Entry(row), row.grant);
        let panel = &self.view.panel;
        if row.screen.is_some() {
            subject.facts.push(Fact::Joint);
        }
        if let Some(conflict) = row.conflict(panel.pending.as_ref()) {
            subject.facts.push(match conflict {
                Conflict::All => Fact::Ends,
                Conflict::Control => Fact::EndsControl,
                Conflict::Viewing => Fact::EndsViewing,
            });
        }
        if let Some(closing) = panel.closing.get(&row.grant.id) {
            subject.left = Some(closing.left);
            subject.facts.push(reason(closing.by));
            if closing.extendable {
                subject.facts.push(Fact::Extendable);
            }
        }
        subject
    }

    pub(super) fn badge(&self, grant: &'a Grant) -> Subject<'a> {
        self.of_grant(Of::Badge(grant), grant)
    }

    pub(super) fn notice(&self, notice: &'a Notice) -> Subject<'a> {
        let mut subject = self.subject(Of::Notice);
        subject.values.notice = notice.text;
        if let Some((by, minutes)) = notice.expiry {
            subject.facts.push(reason(by));
            subject.values.minutes = minutes;
        }
        subject
    }

    fn accent(&self, grant: &Grant) -> Color {
        match (grant.controls(), grant.scope) {
            (false, _) => self.accents.view,
            (true, Scope::Window(_)) => self.accents.control,
            (true, Scope::Desktop) => self.accents.desktop,
        }
    }

    fn subject(&self, of: Of<'a>) -> Subject<'a> {
        let panel = &self.view.panel;
        let Counts {
            joint,
            controls,
            views,
        } = Counts::of(rows(panel));
        let facts = [
            (Fact::Expanded, panel.expanded || forced(panel)),
            (Fact::Forced, forced(panel)),
            (Fact::Many, joint + controls + views > 1),
            (Fact::AnyJoint, joint > 0),
            (Fact::AnyControls, controls > 0),
            (Fact::AnyViews, views > 0),
            (Fact::Narrow, self.narrow),
            (Fact::Japanese, self.language == Language::Japanese),
        ];
        Subject {
            of,
            facts: holding(facts).collect(),
            accent: self.accents.view,
            left: None,
            values: Values {
                joint,
                controls,
                views,
                ..Values::default()
            },
        }
    }

    fn of_grant(&self, of: Of<'a>, grant: &'a Grant) -> Subject<'a> {
        let mut subject = self.subject(of);
        subject.facts.extend(holding([
            (Fact::Controls, grant.controls()),
            (Fact::Desktop, grant.scope == Scope::Desktop),
            (
                Fact::SeparateSeat,
                grant.access == Access::Input(SeatMode::Separate),
            ),
        ]));
        subject.accent = self.accent(grant);
        subject.left = self.view.panel.left.get(&grant.id).copied();
        subject.values.requester = &grant.label;
        subject.values.peer = grant.peer;
        subject.values.seat = match grant.access {
            Access::Input(SeatMode::Separate) => "separate seat",
            Access::Input(SeatMode::Existing) => "existing seat",
            Access::Screen => "",
        };
        if let Some(Agent { pid, name }) = self.view.panel.agents.get(&grant.peer) {
            subject.values.pid = *pid;
            if let Some(name) = name {
                subject.values.agent_name = name.as_str();
                subject.facts.push(Fact::Named);
            }
        }
        if let Scope::Window(id) = grant.scope {
            let label = &self.view.windows[&id].0;
            let unnamed = *label == format!("Window {id}");
            subject.values.window_number = id.to_string();
            subject.values.identity = if unnamed {
                label.clone()
            } else {
                format!("Window {id}, {label}")
            };
            // The app ID in the target's label (`<identifier> <app ID>`), or the label if it
            // has none.
            subject.values.app_name = match label.split_once(' ') {
                Some((_, app)) if !app.is_empty() && !unnamed => app.to_owned(),
                _ => label.clone(),
            };
        }
        subject
    }
}

fn reason(by: EndsBy) -> Fact {
    match by {
        EndsBy::Unused => Fact::Unused,
        EndsBy::Away => Fact::Away,
        EndsBy::Limit => Fact::Limit,
    }
}

fn holding<const N: usize>(facts: [(Fact, bool); N]) -> impl Iterator<Item = Fact> {
    (facts.into_iter()).filter_map(|(fact, holds)| holds.then_some(fact))
}

impl Subject<'_> {
    pub(super) fn holds(&self, when: &[(Fact, bool)]) -> bool {
        when.iter()
            .all(|(fact, holds)| self.facts.contains(fact) == *holds)
    }

    pub(super) fn is_request(&self) -> bool {
        matches!(self.of, Of::Request)
    }

    pub(super) fn is_active(&self) -> bool {
        matches!(self.of, Of::Active)
    }

    /// What `act` decides here; `None` if it means nothing here.
    pub(super) fn decision(&self, act: Act) -> Option<Decision> {
        match (act, self.of) {
            (Act::Deny, Of::Request) => Some(Decision::Deny),
            (Act::Allow, Of::Request) => Some(Decision::Allow),
            (Act::Take, Of::Entry(row)) => Some(Decision::Take(row.grant.id)),
            (Act::Extend, Of::Entry(row)) if self.facts.contains(&Fact::Extendable) => {
                Some(Decision::Extend(row.grant.id))
            }
            (Act::ToggleList, Of::Active | Of::Entry(_)) if !self.facts.contains(&Fact::Forced) => {
                Some(Decision::ToggleList)
            }
            (Act::Take, Of::Badge(grant)) => Some(Decision::Take(grant.id)),
            (Act::TakeAll, Of::Active) => Some(Decision::TakeAll),
            _ => None,
        }
    }
}

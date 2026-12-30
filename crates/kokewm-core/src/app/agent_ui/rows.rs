// SPDX-License-Identifier: GPL-3.0-or-later
//! One row for each independent decision to return access.

use crate::app::agent::{Grant, Panel};

#[derive(Debug, Clone, Copy)]
pub(super) struct Row<'a> {
    pub(super) grant: &'a Grant,
    pub(super) screen: Option<&'a Grant>,
}

#[derive(Clone, Copy)]
pub(super) enum Conflict {
    All,
    Control,
    Viewing,
}

impl Row<'_> {
    pub(super) fn conflict(self, request: Option<&Grant>) -> Option<Conflict> {
        let next = request?;
        let ends = self.grant.ended_by_request(next);
        match (ends, self.screen.map(|g| g.ended_by_request(next))) {
            (true, Some(false)) => Some(Conflict::Control),
            (false, Some(true)) => Some(Conflict::Viewing),
            (true, _) => Some(Conflict::All),
            _ => None,
        }
    }
}

pub(super) fn rows(panel: &Panel) -> impl Iterator<Item = Row<'_>> {
    panel.active.iter().filter_map(|grant| {
        let partner = grant.pair.and_then(|id| {
            panel.active.iter().find(|other| {
                other.id == id
                    && other.pair == Some(grant.id)
                    && other.scope == grant.scope
                    && other.peer == grant.peer
                    && other.controls() != grant.controls()
            })
        });
        (partner.is_none() || grant.controls()).then_some(Row {
            grant,
            screen: partner,
        })
    })
}

pub(super) fn forced(panel: &Panel) -> bool {
    panel.pending.is_some() || !panel.closing.is_empty()
}

#[derive(Default)]
pub(super) struct Counts {
    pub(super) joint: usize,
    pub(super) controls: usize,
    pub(super) views: usize,
}

impl Counts {
    pub(super) fn of<'a>(rows: impl IntoIterator<Item = Row<'a>>) -> Self {
        let mut counts = Self::default();
        for row in rows {
            if row.screen.is_some() {
                counts.joint += 1;
            } else if row.grant.controls() {
                counts.controls += 1;
            } else {
                counts.views += 1;
            }
        }
        counts
    }

    pub(super) fn english(&self) -> String {
        [
            ("View + control", self.joint),
            ("Control", self.controls),
            ("View", self.views),
        ]
        .into_iter()
        .filter(|&(_, n)| n > 0)
        .map(|(kind, n)| format!("{kind} {n}"))
        .collect::<Vec<_>>()
        .join(" · ")
    }
}

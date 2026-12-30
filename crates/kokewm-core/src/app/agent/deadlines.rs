// SPDX-License-Identifier: GPL-3.0-or-later
//! Independent deadlines of an approved grant.
use super::{Closing, EndsBy, Remaining, Terms, deadline};
use koke_time::MonoTime;
use std::time::Duration;

#[derive(Debug, Clone, Copy)]
pub(super) struct Due {
    pub(super) at: MonoTime,
    pub(super) by: EndsBy,
    pub(super) span: Duration,
}

impl Due {
    fn new(now: MonoTime, by: EndsBy, span: Duration) -> Self {
        Self {
            at: deadline(now, span),
            by,
            span,
        }
    }

    fn near(self, now: MonoTime) -> bool {
        let seconds = if self.by == EndsBy::Limit { 300 } else { 60 };
        self.at.saturating_duration_since(now) <= Duration::from_secs(seconds)
    }

    fn restart(&mut self, now: MonoTime) {
        self.at = deadline(now, self.span);
    }
}

#[derive(Debug)]
pub(super) struct Deadlines {
    unused: Due,
    away: Option<Due>,
    limit: Option<Due>,
}

impl Deadlines {
    pub(super) fn new(now: MonoTime, terms: Terms) -> Self {
        Self {
            unused: Due::new(now, EndsBy::Unused, terms.unused),
            away: terms.away.map(|span| Due::new(now, EndsBy::Away, span)),
            limit: terms.limit.map(|span| Due::new(now, EndsBy::Limit, span)),
        }
    }

    // Earlier entries win ties, even if only some deadlines are displayed.
    fn ordered(&self) -> impl Iterator<Item = Due> {
        [self.limit, self.away, Some(self.unused)]
            .into_iter()
            .flatten()
    }

    pub(super) fn next(&self) -> Due {
        self.ordered()
            .min_by_key(|d| d.at)
            .expect("unused is mandatory")
    }

    pub(super) fn closing(&self, now: MonoTime) -> Option<Closing> {
        let first = self
            .ordered()
            .filter(|d| d.near(now))
            .min_by_key(|d| d.at)?;
        Some(Closing {
            by: first.by,
            left: Remaining::new(now, first.at, first.span),
            extendable: self.limit.is_some_and(|d| d.near(now)),
        })
    }

    pub(super) fn used(&mut self, now: MonoTime) {
        if now < self.next().at {
            self.unused.restart(now);
        }
    }

    pub(super) fn present(&mut self, now: MonoTime) {
        if now < self.next().at
            && let Some(away) = &mut self.away
        {
            away.restart(now);
        }
    }

    pub(super) fn extend(&mut self, now: MonoTime) -> bool {
        if now < self.next().at
            && let Some(limit) = &mut self.limit
            && limit.near(now)
        {
            limit.restart(now);
            return true;
        }
        false
    }
}

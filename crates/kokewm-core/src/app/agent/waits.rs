// SPDX-License-Identifier: GPL-3.0-or-later
//! Replies that come later than their command: at most one wait per connection and one
//! observation per grant. Nothing accumulates for a client that never asks.
use std::collections::BTreeMap;
use std::time::Duration;

use calloop::ping::Ping;
use koke_time::MonoTime;
use serde_json::Value;

use crate::app::agent_observe::ViewChange;

/// What ends a wait besides its deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Until {
    /// The connection's own requests and grants changed.
    Grant { since: u64 },
    /// The view of this grant changed.
    Change { grant: u64, since: u64 },
    /// The view of this grant stayed the same this long.
    Quiet { grant: u64, still: Duration },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reason {
    Changed,
    Quiet,
    Timeout,
    Ended,
}

impl Reason {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Changed => "changed",
            Self::Quiet => "quiet",
            Self::Timeout => "timeout",
            Self::Ended => "ended",
        }
    }
}

#[derive(Debug)]
pub(super) struct Wait {
    pub(super) request: u32,
    pub(super) until: Until,
    pub(super) started: MonoTime,
    pub(super) deadline: MonoTime,
}

impl Wait {
    /// Why the wait is over at `now`, its subject having changed so far (`None`: it ended).
    pub(super) fn over(&self, change: Option<ViewChange>, now: MonoTime) -> Option<Reason> {
        let Some(ViewChange { revision, at }) = change else {
            return Some(Reason::Ended);
        };
        match self.until {
            Until::Grant { since } | Until::Change { since, .. } => {
                if revision > since {
                    return Some(Reason::Changed);
                }
            }
            // Quiet from before the wait does not count: what the client just did may
            // still have to show.
            Until::Quiet { still, .. } => {
                if now.saturating_duration_since(at.max(self.started)) >= still {
                    return Some(Reason::Quiet);
                }
            }
        }
        (now >= self.deadline).then_some(Reason::Timeout)
    }
}

#[derive(Debug, Default)]
pub(crate) struct Waits {
    pub(super) waiting: BTreeMap<u64, Wait>,
    /// The connection and request each grant's running observation answers.
    pub(super) observing: BTreeMap<u64, (u64, u32)>,
    replies: Vec<Ready>,
    wake: Option<Ping>,
}

#[derive(Debug)]
struct Ready {
    peer: u64,
    /// An observation may settle before its grant ends and only be sent afterwards.
    view: Option<u64>,
    body: Value,
}

impl Waits {
    pub(super) fn is_idle(&self) -> bool {
        self.waiting.is_empty() && self.observing.is_empty()
    }

    pub(super) fn wake_with(&mut self, wake: Ping) {
        self.wake = Some(wake);
    }

    pub(super) fn reply(&mut self, peer: u64, view: Option<u64>, body: Value) {
        self.replies.push(Ready { peer, view, body });
        if let Some(wake) = &self.wake {
            wake.ping();
        }
    }

    pub(super) fn take_replies(
        &mut self,
        authorize: impl Fn(u64, Value) -> Value,
    ) -> Vec<(u64, Value)> {
        self.replies
            .drain(..)
            .map(|ready| {
                let body = match ready.view {
                    Some(view) => authorize(view, ready.body),
                    None => ready.body,
                };
                (ready.peer, body)
            })
            .collect()
    }

    pub(super) fn forget(&mut self, peer: u64) {
        self.waiting.remove(&peer);
        self.observing.retain(|_, (owner, _)| *owner != peer);
        self.replies.retain(|ready| ready.peer != peer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZERO: MonoTime = MonoTime::ORIGIN;

    fn at(ms: u64) -> MonoTime {
        ZERO.checked_add(Duration::from_millis(ms)).unwrap()
    }

    fn wait(until: Until) -> Wait {
        Wait {
            request: 1,
            until,
            started: ZERO,
            deadline: at(1000),
        }
    }

    fn changed(revision: u64, ms: u64) -> Option<ViewChange> {
        Some(ViewChange {
            revision,
            at: at(ms),
        })
    }

    #[test]
    fn a_change_wait_ends_on_a_newer_revision_the_deadline_or_the_end_of_its_view() {
        let wait = wait(Until::Change { grant: 1, since: 4 });
        assert_eq!(wait.over(changed(4, 0), at(999)), None);
        assert_eq!(wait.over(changed(5, 0), at(0)), Some(Reason::Changed));
        assert_eq!(wait.over(changed(4, 0), at(1000)), Some(Reason::Timeout));
        assert_eq!(wait.over(None, at(0)), Some(Reason::Ended));
    }

    #[test]
    fn quiet_counts_from_the_later_of_the_wait_and_the_last_change() {
        let mut wait = wait(Until::Quiet {
            grant: 1,
            still: Duration::from_millis(200),
        });
        assert_eq!(wait.over(changed(2, 150), at(349)), None);
        assert_eq!(wait.over(changed(2, 150), at(350)), Some(Reason::Quiet));
        wait.started = at(300);
        assert_eq!(wait.over(changed(2, 150), at(499)), None);
        assert_eq!(wait.over(changed(2, 150), at(500)), Some(Reason::Quiet));
    }
}

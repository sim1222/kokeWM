// SPDX-License-Identifier: GPL-3.0-or-later
//! Who holds which grant. One prompt is shown at a time; each connection's grants end alone.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use koke_time::MonoTime;

use super::{Closing, EndsBy, Notice, Terms, deadlines::Deadlines, request::Request};
use crate::{input::OutputId, wm::WindowId};

pub(super) const REQUEST_TTL: Duration = Duration::from_secs(30);
pub(super) const SHOW_TTL: Duration = Duration::from_secs(5);
/// How long an app has to take the devices of a seat it may not know yet.
const SEAT_WAIT: Duration = Duration::from_millis(500);
/// How long a prompt is on screen before Allow takes a click, so that a double-click already
/// in progress cannot accept it.
const ALLOW_GUARD: Duration = Duration::from_millis(500);
const QUEUE_TTL: Duration = Duration::from_secs(120);
const REFUSAL_PAUSE: Duration = Duration::from_secs(3);
const MAX_PER_ACCESS: usize = 8;
/// The panel has to show a row for each on every output.
const MAX_ACTIVE: usize = 16;
const MAX_ENDED: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Desktop,
    Window(WindowId),
}

impl Scope {
    pub(super) fn overlaps(self, other: Self) -> bool {
        self == other || self == Self::Desktop || other == Self::Desktop
    }
}

/// Whose devices input comes from. A seat of the agents' own is seen by every client from then
/// on, so it is made only when asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SeatMode {
    #[default]
    Existing,
    Separate,
}

/// What a grant permits. Input is exclusive; the screen can be shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    Input(SeatMode),
    Screen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AccessKind {
    Input,
    Screen,
}

impl Access {
    pub(crate) fn kind(self) -> AccessKind {
        match self {
            Self::Input(_) => AccessKind::Input,
            Self::Screen => AccessKind::Screen,
        }
    }

    pub(crate) fn seat(self) -> Option<SeatMode> {
        match self {
            Self::Input(seat) => Some(seat),
            Self::Screen => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Grant {
    /// Public, never reused. The epoch is the secret that authorizes operations.
    pub(crate) id: u64,
    pub(crate) peer: u64,
    pub(crate) label: String,
    pub(crate) scope: Scope,
    pub(crate) access: Access,
    /// It was asked for with a separate seat and has the user's.
    pub(crate) fallback: bool,
    pub(crate) epoch: u64,
    pub(crate) terms: Terms,
    /// The other grant of a joint request. They are one while both live.
    pub(crate) pair: Option<u64>,
    /// As in [`Bid`].
    pub(crate) sole: bool,
}

/// What a request asks for: all that decides which grants its approval ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bid {
    pub(crate) peer: u64,
    pub(crate) scope: Scope,
    pub(crate) access: Access,
    /// A version 1 connection holds a single grant.
    pub(crate) sole: bool,
}

impl Grant {
    pub(crate) fn bid(&self) -> Bid {
        Bid {
            peer: self.peer,
            scope: self.scope,
            access: self.access,
            sole: self.sole,
        }
    }

    /// Whether approving `next` ends this grant.
    pub(crate) fn ended_by(&self, next: Bid) -> bool {
        if self.access.kind() != next.access.kind() {
            return false;
        }
        (self.peer == next.peer && (next.sole || self.scope == next.scope))
            || (self.controls() && self.scope.overlaps(next.scope))
    }

    /// Whether approving the prompt replaces this grant, including either access of a joint request.
    pub(crate) fn ended_by_request(&self, request: &Grant) -> bool {
        let bid = request.bid();
        self.ended_by(bid)
            || (request.pair.is_some()
                && self.ended_by(Bid {
                    access: Access::Screen,
                    ..bid
                }))
    }

    pub(crate) fn controls(&self) -> bool {
        self.access.kind() == AccessKind::Input
    }

    /// Whether it falls back to the user's seat if its app does not take a separate one.
    pub(super) fn may_fall_back(&self) -> bool {
        self.access == Access::Input(SeatMode::Separate) && matches!(self.scope, Scope::Window(_))
    }

    pub(super) fn set_access(&mut self, access: Access, pid: u32) {
        let device = match access {
            Access::Input(SeatMode::Existing) => "existing seat",
            Access::Input(SeatMode::Separate) => "separate seat",
            Access::Screen => "view screen",
        };
        self.access = access;
        self.label = format!("Agent #{} · PID {pid} · {device}", self.peer);
    }
}

/// Why a request or grant ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ending {
    Denied,
    TakenBack,
    Returned,
    Expired(EndsBy),
    Unanswered,
    /// Another grant for the same target was allowed.
    Replaced,
    /// The prompt no longer said what its approval would do.
    PromptOutdated,
    TargetUnavailable,
    WindowClosed,
    SeatUnavailable,
    /// The app has the devices of no seat it could be given.
    SeatUnsupported,
    DisplayUnavailable,
    Disconnected,
    TurnedOff,
}

impl Ending {
    /// The word its connection reads.
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::TakenBack | Self::TurnedOff => "taken_back",
            Self::Returned | Self::Disconnected => "returned",
            Self::Expired(EndsBy::Limit) => "expired",
            Self::Expired(EndsBy::Unused) => "unused",
            Self::Expired(EndsBy::Away) => "away",
            Self::Unanswered => "unanswered",
            Self::Replaced => "replaced",
            Self::PromptOutdated => "prompt_outdated",
            Self::TargetUnavailable | Self::WindowClosed => "target_unavailable",
            Self::SeatUnavailable => "seat_unavailable",
            Self::SeatUnsupported => "seat_unsupported",
            Self::DisplayUnavailable => "display_unavailable",
        }
    }

    /// What the panel tells the user once a grant ended so: `Words.Notice` in
    /// panel/Koke.AgentPanel/Consent/Words.cs has each in Japanese.
    fn notice(self) -> &'static str {
        match self {
            // The other four end requests, or a grant as another starts, and tell nothing.
            Self::TakenBack
            | Self::Denied
            | Self::Unanswered
            | Self::Replaced
            | Self::PromptOutdated => "Control returned",
            Self::Returned => "Agent returned control",
            Self::Expired(_) => "Access expired",
            Self::TargetUnavailable => "Target unavailable",
            Self::WindowClosed => "Window closed",
            Self::SeatUnavailable | Self::SeatUnsupported => "Agent seat unavailable",
            Self::DisplayUnavailable => "Display unavailable",
            Self::Disconnected => "Agent disconnected",
            Self::TurnedOff => "Agent control turned off",
        }
    }
}

/// The time left of a request or grant as the panel shows it, rounded up. It only changes in
/// steps, so that a panel that shows it is not drawn anew at each tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Remaining {
    pub(crate) secs: u32,
    pub(crate) total: u32,
}

impl Remaining {
    pub(super) fn new(now: MonoTime, until: MonoTime, span: Duration) -> Self {
        let left = until.saturating_duration_since(now);
        let secs = left.as_secs() + u64::from(left.subsec_nanos() > 0);
        let step = if secs > 60 { 10 } else { 1 };
        let total = span.as_secs();
        let secs = secs.next_multiple_of(step).clamp(1, total.max(1));
        Self {
            secs: secs as u32,
            total: total as u32,
        }
    }

    /// The part of the whole time that is left, 0 to 1.
    pub(crate) fn fraction(self) -> f64 {
        f64::from(self.secs) / f64::from(self.total.max(1))
    }
}

#[derive(Debug)]
pub(super) struct Lease {
    pub(super) grant: Grant,
    pub(super) deadlines: Deadlines,
    /// Until when it may take to be on screen and have its devices; `None` once it has.
    pub(super) awaiting: Option<MonoTime>,
    /// Until when its app may take the devices of a separate seat.
    pub(super) seat_until: MonoTime,
}

#[derive(Debug)]
pub(super) struct Peer {
    pub(super) pid: u32,
    /// Of version 2 only, and set before the first request.
    pub(super) name: Option<super::AgentName>,
    pub(super) v2: bool,
    /// Counts the changes of this connection's own requests and grants.
    pub(super) revision: u64,
    /// The last of them that ended, the oldest first.
    pub(super) ended: VecDeque<(u64, Ending)>,
}

/// Who consents to a request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Authority {
    /// The user, with a physical click on the presented panel.
    #[default]
    Physical,
    /// Whoever owns the dedicated session: a request is its own consent.
    Owner,
}

#[derive(Debug, Default)]
pub(crate) struct Control {
    pub(super) suspend: crate::app::wake::SuspendWatch,
    /// Set once at the start of a session made for agents.
    pub(super) dedicated: Option<Authority>,
    pub(super) no_presentation: bool,
    pub(super) allow_from: Option<MonoTime>,
    pub(super) quiet_until: Option<MonoTime>,
    next_peer: u64,
    next_grant: u64,
    pub(super) peers: BTreeMap<u64, Peer>,
    pub(super) revision: u64,
    pub(super) pending: Option<(Request, MonoTime)>,
    pub(super) queue: VecDeque<(Request, MonoTime)>,
    pub(super) active: BTreeMap<u64, Lease>,
    pub(super) notice: Option<(Notice, MonoTime)>,
    pub(super) expanded: bool,
    pub(super) outputs: u64,
    pub(super) visible: BTreeSet<OutputId>,
    pub(super) retired: Vec<Grant>,
    pub(super) waits: super::waits::Waits,
    /// The looks a redraw was last asked for.
    pub(super) face: super::Face,
}

pub(super) fn deadline(now: MonoTime, ttl: Duration) -> MonoTime {
    now.checked_add(ttl).unwrap_or(now)
}

impl Control {
    pub(super) fn connect(&mut self, pid: u32) -> Option<u64> {
        if self.peers.len() >= 16 {
            return None;
        }
        self.next_peer = self.next_peer.checked_add(1)?;
        self.peers.insert(
            self.next_peer,
            Peer {
                pid,
                name: None,
                v2: false,
                revision: 0,
                ended: VecDeque::new(),
            },
        );
        Some(self.next_peer)
    }

    /// Several grants and screen access need the version 2 messages that name them.
    pub(super) fn upgrade(&mut self, peer: u64) -> Result<(), &'static str> {
        if self.has_grant(peer) {
            return Err("hello must come first");
        }
        let peer = self.peers.get_mut(&peer).ok_or("unknown peer")?;
        if std::mem::replace(&mut peer.v2, true) {
            return Err("hello must come first");
        }
        Ok(())
    }

    pub(super) fn has_grant(&self, peer: u64) -> bool {
        self.requested(peer).is_some() || self.active.values().any(|l| l.grant.peer == peer)
    }

    /// Whether anyone holds a grant or asked for one.
    pub(super) fn holds_any(&self) -> bool {
        !self.active.is_empty() || self.pending.is_some() || !self.queue.is_empty()
    }

    pub(super) fn authority(&self) -> Authority {
        self.dedicated.unwrap_or_default()
    }

    /// Whether someone controls, or already asked to control, part of `scope`.
    pub(super) fn claimed(&self, scope: Scope) -> bool {
        let requests = self
            .pending
            .iter()
            .chain(&self.queue)
            .map(|(r, _)| &r.primary);
        (self.active.values().map(|l| &l.grant))
            .chain(requests)
            .any(|g| g.controls() && g.scope.overlaps(scope))
    }

    /// The grants that approving `bid` ends.
    pub(super) fn ends(&self, bid: Bid) -> impl Fn(u64) -> bool + '_ {
        move |id| (self.active.get(&id)).is_some_and(|l| l.grant.ended_by(bid))
    }

    /// The connection's request, whether shown or still queued.
    pub(super) fn requested(&self, peer: u64) -> Option<&Grant> {
        self.pending
            .iter()
            .chain(&self.queue)
            .map(|(r, _)| &r.primary)
            .find(|g| g.peer == peer)
    }

    pub(super) fn changed(&mut self) {
        if self.active.is_empty() {
            self.expanded = false;
        }
        self.revision += 1;
        self.visible.clear();
        self.allow_from = None;
    }

    /// Allow takes a click once the prompt, on screen since `now`, was there for a while.
    pub(super) fn arm(&mut self, now: MonoTime) {
        self.allow_from = Some(deadline(now, ALLOW_GUARD));
    }

    pub(super) fn armed(&self, now: MonoTime) -> bool {
        self.allow_from.is_some_and(|at| now >= at)
    }

    /// The time left of the prompt, by its grant number.
    pub(super) fn left(&self, now: MonoTime) -> BTreeMap<u64, Remaining> {
        self.pending
            .iter()
            .map(|(grant, until)| (grant.primary.id, Remaining::new(now, *until, REQUEST_TTL)))
            .collect()
    }

    pub(super) fn closing(&self, now: MonoTime) -> BTreeMap<u64, Closing> {
        self.active
            .iter()
            .filter(|(_, l)| l.awaiting.is_none())
            .filter_map(|(&id, l)| Some((id, l.deadlines.closing(now)?)))
            .collect()
    }

    pub(super) fn used(&mut self, id: u64, now: MonoTime) {
        let Some(source) = self.active.get(&id) else {
            return;
        };
        if source.awaiting.is_some() || now >= source.deadlines.next().at {
            return;
        }
        let (peer, scope) = (source.grant.peer, source.grant.scope);
        for lease in self.active.values_mut() {
            if lease.awaiting.is_none() && lease.grant.peer == peer && lease.grant.scope == scope {
                lease.deadlines.used(now);
            }
        }
    }

    pub(super) fn present(&mut self, now: MonoTime) {
        for lease in self.active.values_mut() {
            lease.deadlines.present(now);
        }
    }

    pub(super) fn extend(&mut self, id: u64, now: MonoTime) {
        let Some(lease) = self.active.get_mut(&id) else {
            return;
        };
        if lease.awaiting.is_none() && lease.deadlines.extend(now) {
            let peer = lease.grant.peer;
            if let Some(pair) = lease.grant.pair
                && let Some(other) = self.active.get_mut(&pair)
            {
                other.deadlines.extend(now);
            }
            self.touch(peer);
        }
    }

    fn touch(&mut self, peer: u64) {
        if let Some(peer) = self.peers.get_mut(&peer) {
            peer.revision += 1;
        }
    }

    /// Tells the connection of `grant`, a request or grant that ended.
    fn ended(&mut self, grant: &Grant, ending: Ending) {
        self.touch(grant.peer);
        if let Some(peer) = self.peers.get_mut(&grant.peer) {
            if peer.ended.len() == MAX_ENDED {
                peer.ended.pop_front();
            }
            peer.ended.push_back((grant.id, ending));
        }
    }

    /// The request shown, or the grant not yet active, uses the user's seat instead of the
    /// separate one it was asked for with. Its time goes on.
    pub(super) fn fall_back(&mut self, id: u64) {
        let pending = self.pending.iter_mut().map(|(r, _)| &mut r.primary);
        let active = self.active.values_mut().map(|lease| &mut lease.grant);
        let Some(grant) = pending.chain(active).find(|g| g.id == id) else {
            return;
        };
        let peer = grant.peer;
        let pid = self.peers.get(&peer).map_or(0, |p| p.pid);
        grant.set_access(Access::Input(SeatMode::Existing), pid);
        grant.fallback = true;
        self.touch(peer);
        self.changed();
    }

    #[cfg(test)]
    pub(super) fn request(
        &mut self,
        peer: u64,
        scope: Scope,
        access: Access,
        now: MonoTime,
    ) -> Result<Grant, &'static str> {
        let terms = Terms::for_scope(&Default::default(), scope, self.dedicated.is_some());
        self.submit(peer, scope, access, false, terms, now)
    }

    pub(super) fn submit(
        &mut self,
        peer: u64,
        scope: Scope,
        access: Access,
        joint: bool,
        terms: Terms,
        now: MonoTime,
    ) -> Result<Grant, &'static str> {
        let &Peer { pid, v2, .. } = self.peers.get(&peer).ok_or("unknown peer")?;
        if self.quiet_until.is_some_and(|until| now < until) || self.requested(peer).is_some() {
            return Err("busy");
        }
        let bid = Bid {
            peer,
            scope,
            access,
            sole: !v2,
        };
        let request = Request::new(self.next_grant, pid, bid, terms, joint)?;
        self.reserve(&request)?;
        let grant = request.primary.clone();
        self.next_grant = grant.pair.unwrap_or(grant.id);
        self.queue.push_back((request, deadline(now, QUEUE_TTL)));
        self.touch(peer);
        self.promote(now);
        Ok(grant)
    }

    /// Each request reserves every slot it could occupy after replacing earlier grants.
    fn reserve(&self, request: &Request) -> Result<(), &'static str> {
        let retained = self
            .active
            .values()
            .map(|lease| &lease.grant)
            .filter(|grant| !grant.ended_by_request(&request.primary));
        let reserved = self
            .pending
            .iter()
            .chain(&self.queue)
            .flat_map(|(earlier, _)| earlier.grants())
            .count();
        if retained.clone().count() + reserved + request.grants().count() > MAX_ACTIVE {
            return Err("grant limit");
        }
        // A peer has at most one outstanding request, so only active grants count here.
        for grant in request.grants() {
            let own_kind = retained
                .clone()
                .filter(|g| g.peer == grant.peer && g.access.kind() == grant.access.kind());
            if own_kind.count() >= MAX_PER_ACCESS {
                return Err("grant limit");
            }
            if self
                .active
                .values()
                .any(|l| l.grant.peer == grant.peer && l.grant.epoch == grant.epoch)
            {
                return Err("cannot create grant");
            }
        }
        Ok(())
    }

    /// Show the next request once nothing else waits for the user or for a frame.
    fn promote(&mut self, now: MonoTime) {
        if self.pending.is_some()
            || self.quiet_until.is_some_and(|until| now < until)
            || self.active.values().any(|l| l.awaiting.is_some())
        {
            return;
        }
        if let Some((request, _)) = self.queue.pop_front() {
            self.touch(request.primary.peer);
            self.pending = Some((request, deadline(now, REQUEST_TTL)));
            self.notice = None;
            self.changed();
        }
    }

    pub(super) fn approve(&mut self, now: MonoTime) {
        let Some((request, _)) = self.pending.take() else {
            return;
        };
        let ended: Vec<u64> = self
            .active
            .iter()
            .filter_map(|(&id, l)| l.grant.ended_by_request(&request.primary).then_some(id))
            .collect();
        for id in ended {
            self.retire(id, Ending::Replaced);
        }
        self.touch(request.primary.peer);
        for grant in request.into_grants() {
            self.active.insert(
                grant.id,
                Lease {
                    deadlines: Deadlines::new(now, grant.terms),
                    grant,
                    awaiting: Some(deadline(now, SHOW_TTL)),
                    seat_until: deadline(now, SEAT_WAIT),
                },
            );
        }
        self.changed();
    }

    pub(super) fn refuse(&mut self, now: MonoTime) {
        self.quiet_until = Some(deadline(now, REFUSAL_PAUSE));
        self.drop_pending(Ending::Denied);
    }

    fn drop_pending(&mut self, ending: Ending) {
        if let Some((request, _)) = self.pending.take() {
            self.end_request(request, ending);
            self.changed();
        }
    }

    fn end_request(&mut self, request: Request, ending: Ending) {
        for grant in request.grants() {
            self.ended(grant, ending);
        }
    }

    fn retire(&mut self, id: u64, ending: Ending) -> Option<Grant> {
        let grant = self.active.remove(&id)?.grant;
        self.ended(&grant, ending);
        self.retired.push(grant.clone());
        Some(grant)
    }

    /// A button in an older frame may still name the returned half of a pair.
    pub(super) fn reclaim(&mut self, id: u64, now: MonoTime) {
        if let Some(lease) = self
            .active
            .values()
            .find(|l| l.grant.id == id || l.grant.pair == Some(id))
        {
            self.take(Some(lease.grant.id), Ending::TakenBack, now);
        }
    }

    /// End one grant, or every grant and request.
    pub(super) fn take(&mut self, only: Option<u64>, ending: Ending, now: MonoTime) {
        let expiry = match ending {
            Ending::Expired(by) => only
                .and_then(|id| self.active.get(&id))
                .map(|lease| (by, (lease.deadlines.next().span.as_secs() / 60) as u32)),
            _ => None,
        };
        if let Some(id) = only {
            let Some(lease) = self.active.get(&id) else {
                return;
            };
            let together = ending != Ending::Returned || lease.awaiting.is_some();
            let mate = lease.grant.pair.filter(|_| together);
            let mut outdated = false;
            let (first, second) = match mate {
                Some(other) if other < id => (other, Some(id)),
                _ => (id, mate),
            };
            for member in std::iter::once(first).chain(second) {
                if let Some(ended) = self.retire(member, ending) {
                    outdated |= self
                        .pending
                        .as_ref()
                        .is_some_and(|(r, _)| ended.ended_by_request(&r.primary));
                }
            }
            if outdated {
                self.drop_pending(Ending::PromptOutdated);
            }
        } else {
            for id in self.active.keys().copied().collect::<Vec<_>>() {
                self.retire(id, ending);
            }
            let asked = match ending {
                Ending::TakenBack => Ending::Denied,
                other => other,
            };
            self.drop_requests(asked, |_| true);
        }
        let until = deadline(now, Duration::from_secs(3));
        let notice = Notice {
            text: ending.notice(),
            expiry,
        };
        self.notice = Some((notice, until));
        self.changed();
    }

    /// Drop the requests, shown or queued, that `gone` selects.
    pub(super) fn drop_requests(&mut self, ending: Ending, gone: impl Fn(&Grant) -> bool) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(r, _)| r.grants().any(&gone))
        {
            self.drop_pending(ending);
        }
        let queue = std::mem::take(&mut self.queue);
        let (ended, kept): (VecDeque<_>, _) =
            queue.into_iter().partition(|(r, _)| r.grants().any(&gone));
        self.queue = kept;
        for (request, _) in ended {
            self.end_request(request, ending);
        }
    }

    /// End a request or grant of `peer`'s own; whether it had one of that number.
    pub(super) fn withdraw(&mut self, peer: u64, id: u64, now: MonoTime) -> bool {
        if self
            .requested(peer)
            .is_some_and(|g| g.id == id || g.pair == Some(id))
        {
            self.drop_requests(Ending::Returned, |g| g.id == id);
            return true;
        }
        let own = self.active.get(&id).is_some_and(|l| l.grant.peer == peer);
        if own {
            self.take(Some(id), Ending::Returned, now);
        }
        own
    }

    /// End everything `gone` selects, one grant at a time.
    pub(super) fn end_where(
        &mut self,
        ending: Ending,
        now: MonoTime,
        gone: impl Fn(&Grant) -> bool,
    ) {
        let ended: Vec<u64> = self
            .active
            .iter()
            .filter_map(|(&id, l)| gone(&l.grant).then_some(id))
            .collect();
        for id in ended {
            self.take(Some(id), ending, now);
        }
        self.drop_requests(ending, gone);
    }

    pub(super) fn expire(&mut self, now: MonoTime) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, until)| now >= *until)
        {
            self.drop_pending(Ending::Unanswered);
        }
        while let Some((request, _)) = self.queue.pop_front_if(|(_, until)| now >= *until) {
            self.end_request(request, Ending::Unanswered);
        }
        if self.notice.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.notice = None;
            self.changed();
        }
        let out = |(&id, l): (&u64, &Lease)| {
            let due = l.deadlines.next();
            (now >= due.at).then_some((id, due.by))
        };
        while let Some((id, by)) = self.active.iter().find_map(out) {
            self.take(Some(id), Ending::Expired(by), now);
        }
        self.promote(now);
    }

    /// The primary of the single approval still preparing its devices and frames.
    pub(super) fn awaited(&self) -> Option<&Lease> {
        self.active
            .values()
            .find(|l| l.awaiting.is_some() && (l.grant.controls() || l.grant.pair.is_none()))
    }

    pub(super) fn activate(&mut self, outputs: impl IntoIterator<Item = OutputId>) {
        let mut outputs = outputs.into_iter().peekable();
        if outputs.peek().is_none() || !outputs.all(|id| self.visible(id)) {
            return;
        }
        if let Some(lease) = self.awaited() {
            let peer = lease.grant.peer;
            let members = [Some(lease.grant.id), lease.grant.pair];
            for id in members.into_iter().flatten() {
                self.active
                    .get_mut(&id)
                    .expect("approval still preparing")
                    .awaiting = None;
            }
            self.touch(peer);
        }
    }

    pub(super) fn visible(&self, id: OutputId) -> bool {
        self.visible.contains(&id)
    }

    /// The live screen grants of `peer`.
    pub(super) fn views_of(&self, peer: u64) -> impl Iterator<Item = &Grant> {
        self.active
            .values()
            .filter(move |l| l.awaiting.is_none())
            .map(|l| &l.grant)
            .filter(move |g| g.peer == peer && g.access == Access::Screen)
    }

    /// The live grant of `peer` that `epoch` names, whatever it permits.
    pub(super) fn own(&self, peer: u64, epoch: u64) -> Result<&Grant, &'static str> {
        self.active
            .values()
            .find(|l| l.grant.peer == peer && l.grant.epoch == epoch && l.awaiting.is_none())
            .map(|l| &l.grant)
            .ok_or("inactive grant")
    }

    /// The live grant of `peer` that `epoch` authorizes for `kind`.
    pub(super) fn lease(
        &self,
        peer: u64,
        epoch: u64,
        kind: AccessKind,
    ) -> Result<&Grant, &'static str> {
        let grant = self.own(peer, epoch)?;
        if grant.access.kind() != kind {
            return Err("access not granted");
        }
        Ok(grant)
    }

    #[cfg(test)]
    pub(super) fn authorized(&self, peer: u64, epoch: u64) -> bool {
        self.lease(peer, epoch, AccessKind::Input).is_ok()
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Physical consent and presentation are separate gates, both owned by the event loop.
use super::State;
use crate::{input::OutputId, output::FrameId, wm::WindowId};
use koke_time::{Clock, MonoTime};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

#[cfg(test)]
mod tests;
mod wire;

const REQUEST_TTL: Duration = Duration::from_secs(30);
const LEASE_TTL: Duration = Duration::from_secs(300);
const SHOW_TTL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Desktop,
    Window(WindowId),
}

impl Scope {
    fn overlaps(self, other: Self) -> bool {
        self == other || self == Self::Desktop || other == Self::Desktop
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SeatMode {
    Existing,
    Separate,
}

impl Scope {
    fn default_seat(self) -> SeatMode {
        match self {
            Self::Desktop => SeatMode::Existing,
            Self::Window(_) => SeatMode::Separate,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Grant {
    pub(crate) peer: u64,
    pub(crate) label: String,
    pub(crate) scope: Scope,
    pub(crate) seat: SeatMode,
    pub(crate) epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Panel {
    pub(crate) revision: u64,
    pub(crate) pending: Option<Grant>,
    pub(crate) active: Vec<Grant>,
    pub(crate) notice: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    Allow,
    Deny,
    Take(u64),
    TakeAll,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Action {
    Move { x: f64, y: f64 },
    Button { button: u32, pressed: bool },
    Scroll { x: f64, y: f64 },
    Key { code: u32, pressed: bool },
    Text(String),
}

#[derive(Debug)]
struct Lease {
    grant: Grant,
    expires: MonoTime,
    awaiting: Option<MonoTime>,
}

#[derive(Debug, Default)]
pub(crate) struct Control {
    no_presentation: bool,
    allow_from: Option<MonoTime>,
    quiet_until: Option<MonoTime>,
    next_peer: u64,
    peers: BTreeMap<u64, u32>,
    revision: u64,
    pending: Option<(Grant, MonoTime)>,
    active: BTreeMap<u64, Lease>,
    notice: Option<(String, MonoTime)>,
    outputs: u64,
    visible: BTreeSet<OutputId>,
    retired: Vec<u64>,
}

fn deadline(now: MonoTime, ttl: Duration) -> MonoTime {
    now.checked_add(ttl).unwrap_or(now)
}

impl Control {
    fn connect(&mut self, pid: u32) -> Option<u64> {
        if self.peers.len() >= 16 {
            return None;
        }
        self.next_peer = self.next_peer.checked_add(1)?;
        self.peers.insert(self.next_peer, pid);
        Some(self.next_peer)
    }

    fn changed(&mut self) {
        self.revision += 1;
        self.visible.clear();
        self.allow_from = None;
    }

    fn request(
        &mut self,
        peer: u64,
        scope: Scope,
        seat: SeatMode,
        now: MonoTime,
    ) -> Result<u64, &'static str> {
        let pid = *self.peers.get(&peer).ok_or("unknown peer")?;
        if self.quiet_until.is_some_and(|until| now < until)
            || self.pending.is_some()
            || self.active.values().any(|l| l.awaiting.is_some())
        {
            return Err("busy");
        }
        // A client can queue commands before consent. Keep the epoch unpredictable
        // until the new panel has been presented and exact in JSON numbers.
        let mut bytes = [0; 8];
        if rustix::rand::getrandom(&mut bytes, rustix::rand::GetRandomFlags::empty())
            != Ok(bytes.len())
        {
            return Err("cannot create grant");
        }
        let epoch = u64::from_ne_bytes(bytes) >> 11;
        self.changed();
        let device = match seat {
            SeatMode::Existing => "existing seat",
            SeatMode::Separate => "separate seat",
        };
        let grant = Grant {
            peer,
            seat,
            label: format!("Agent #{peer} · PID {pid} · {device}"),
            scope,
            epoch,
        };
        self.pending = Some((grant, deadline(now, REQUEST_TTL)));
        self.notice = None;
        Ok(epoch)
    }

    fn approve(&mut self, now: MonoTime) {
        let Some((grant, _)) = self.pending.take() else {
            return;
        };
        self.active.retain(|&peer, lease| {
            let replace = peer == grant.peer || lease.grant.scope.overlaps(grant.scope);
            if replace {
                self.retired.push(peer);
            }
            !replace
        });
        self.active.insert(
            grant.peer,
            Lease {
                grant,
                expires: deadline(now, LEASE_TTL),
                awaiting: Some(deadline(now, SHOW_TTL)),
            },
        );
        self.changed();
    }

    fn take(&mut self, only: Option<u64>, reason: &str, now: MonoTime) {
        if let Some(peer) = only {
            if self.active.remove(&peer).is_none() {
                return;
            }
            self.retired.push(peer);
        } else {
            self.retired.extend(self.active.keys().copied());
            self.active.clear();
        }
        // Revocation invalidates any outstanding confirmation of the old owner set.
        self.pending = None;
        self.notice = Some((reason.to_owned(), deadline(now, Duration::from_secs(3))));
        self.changed();
    }

    fn expire(&mut self, now: MonoTime) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, until)| now >= *until)
        {
            self.pending = None;
            self.changed();
        }
        if self.notice.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.notice = None;
            self.changed();
        }
        while let Some(peer) = self.active.iter().find_map(|(&peer, l)| {
            (now >= l.expires || l.awaiting.is_some_and(|until| now >= until)).then_some(peer)
        }) {
            self.take(Some(peer), "Control expired", now);
        }
    }

    fn activate(&mut self, outputs: impl IntoIterator<Item = OutputId>) {
        let mut outputs = outputs.into_iter().peekable();
        if outputs.peek().is_some() && outputs.all(|id| self.visible(id)) {
            for lease in self.active.values_mut() {
                lease.awaiting = None;
            }
        }
    }

    fn visible(&self, id: OutputId) -> bool {
        self.visible.contains(&id)
    }

    fn authorized(&self, peer: u64, epoch: u64) -> bool {
        self.active
            .get(&peer)
            .is_some_and(|lease| lease.grant.epoch == epoch && lease.awaiting.is_none())
    }
}

impl State {
    pub(crate) fn agent_panel(&self) -> Panel {
        Panel {
            revision: self.agent.revision,
            pending: self.agent.pending.as_ref().map(|(g, _)| g.clone()),
            active: self
                .agent
                .active
                .values()
                .map(|l| l.grant.clone())
                .collect(),
            notice: self.agent.notice.as_ref().map(|(s, _)| s.clone()),
        }
    }

    pub(crate) fn agent_target_label(&self, scope: Scope) -> String {
        let Scope::Window(id) = scope else {
            return "All displays".into();
        };
        let list = self.toplevel_list();
        let Some(info) = list.list().iter().find(|t| list.window(t.id) == Some(id)) else {
            return format!("Window {id}");
        };
        let mut label = list.identifier(info.id);
        label.push(' ');
        label.extend(
            info.app_id
                .chars()
                .filter(|c| c.is_ascii_graphic())
                .take(64),
        );
        label
    }

    pub(crate) fn agent_controls(&self) -> bool {
        !self.agent.active.is_empty() || self.agent.pending.is_some() || self.agent.notice.is_some()
    }

    pub(crate) fn agent_revision(&self) -> u64 {
        self.agent.revision
    }

    pub(crate) fn agent_desktop(&self) -> bool {
        if self.agent.active.is_empty() {
            return false;
        }
        self.agent
            .active
            .values()
            .any(|l| l.grant.scope == Scope::Desktop)
    }

    pub(crate) fn agent_blocked(&self, window: WindowId) -> bool {
        if self.agent.active.is_empty() {
            return false;
        }
        self.agent
            .active
            .values()
            .any(|l| l.grant.scope.overlaps(Scope::Window(window)))
    }

    pub(crate) fn agent_visible(&self, id: OutputId) -> bool {
        self.agent.outputs == self.outputs.generation() && self.agent.visible(id)
    }

    pub(super) fn agent_submitted(&mut self, id: OutputId, frame: FrameId) {
        if !self.agent_controls() {
            return;
        }
        if self.agent.outputs != self.outputs.generation() || !self.agent_ui_ready(id) {
            self.agent_display_failed();
        } else {
            self.agent_ui.submitted(id, frame);
        }
    }

    pub(super) fn agent_shown(&mut self, id: OutputId, frame: FrameId) {
        if !self.agent_controls() {
            return;
        }
        if self.agent_ui.shown(id, frame)
            && self.agent.visible.insert(id)
            && self.agent.pending.is_some()
            && self.outputs.iter().all(|(id, _)| self.agent.visible(id))
        {
            // A double-click already in progress must not accept a new prompt.
            self.agent.allow_from = Some(deadline(self.clock.now(), Duration::from_millis(500)));
        }
        self.agent_tick();
    }

    pub(super) fn agent_allow_armed(&self) -> bool {
        self.agent
            .allow_from
            .is_some_and(|at| self.clock.now() >= at)
    }

    pub(crate) fn agent_connect(&mut self, pid: u32) -> Option<u64> {
        if self.session_locked() {
            return None;
        }
        self.agent.connect(pid)
    }

    pub(crate) fn agent_disconnect(&mut self, peer: u64) {
        self.agent.peers.remove(&peer);
        self.agent_end_peer(peer, "Agent disconnected");
    }

    fn agent_end_peer(&mut self, peer: u64, reason: &str) {
        let rev = self.agent_revision();
        if self.agent.active.contains_key(&peer) {
            self.agent.take(Some(peer), reason, self.clock.now());
        } else if self
            .agent
            .pending
            .as_ref()
            .is_some_and(|(g, _)| g.peer == peer)
        {
            self.agent.pending = None;
            self.agent.changed();
        }
        self.agent_sync(rev);
    }

    pub(super) fn agent_window_gone(&mut self, window: WindowId) {
        if !self.agent_controls() {
            return;
        }
        let rev = self.agent_revision();
        let target = Scope::Window(window);
        if let Some(peer) = self
            .agent
            .active
            .iter()
            .find_map(|(&id, l)| (l.grant.scope == target).then_some(id))
        {
            self.agent
                .take(Some(peer), "Window closed", self.clock.now());
        } else if self
            .agent
            .pending
            .as_ref()
            .is_some_and(|(g, _)| g.scope == target)
        {
            self.agent.pending = None;
            self.agent.changed();
        }
        self.agent_sync(rev);
    }

    pub(super) fn agent_no_presentation(&mut self) {
        self.agent.no_presentation = true;
        self.agent_display_failed();
    }

    pub(crate) fn agent_display_failed(&mut self) {
        if !self.agent_controls() {
            return;
        }
        let rev = self.agent_revision();
        self.agent
            .take(None, "Display unavailable", self.clock.now());
        self.agent.notice = None;
        self.agent_sync(rev);
    }

    fn agent_sync(&mut self, rev: u64) {
        if rev == self.agent_revision() {
            return;
        }
        self.agent_ui.revision_changed();
        let changed = !self.agent.retired.is_empty();
        for peer in std::mem::take(&mut self.agent.retired) {
            self.agent_release(peer);
        }
        if changed {
            self.agent_input_changed();
        }
        self.redraw_scene();
    }

    pub(crate) fn agent_tick(&mut self) {
        if !self.agent_controls() {
            return;
        }
        if self.session_locked() || self.agent.outputs != self.outputs.generation() {
            self.agent_display_failed();
            return;
        }
        let rev = self.agent_revision();
        self.agent.expire(self.clock.now());
        // Only one approval can be in flight. A client may bind the new seat
        // after the last presentation, with no further damage to wake us.
        if let Some(lease) = self.agent.active.values().find(|l| l.awaiting.is_some())
            && match lease.grant.scope {
                Scope::Desktop => true,
                Scope::Window(id) => self.agent_devices_ready(lease.grant.peer, id),
            }
        {
            self.agent.activate(self.outputs.iter().map(|(id, _)| id));
        }
        self.agent_sync(rev);
    }

    pub(crate) fn agent_decide(&mut self, revision: u64, decision: Decision) {
        self.agent_tick();
        if !self.agent_controls()
            || (revision != self.agent_revision() && decision != Decision::TakeAll)
        {
            return;
        }
        let now = self.clock.now();
        let rev = self.agent_revision();
        if matches!(decision, Decision::Deny | Decision::TakeAll) {
            self.agent.quiet_until = Some(deadline(now, Duration::from_secs(3)));
        }
        match decision {
            Decision::TakeAll => self.agent.take(None, "Control returned", now),
            Decision::Take(peer) => self.agent.take(Some(peer), "Control returned", now),
            Decision::Deny => {
                if self.agent.pending.take().is_some() {
                    self.agent.changed();
                }
            }
            Decision::Allow => {
                let Some((grant, _)) = self.agent.pending.clone() else {
                    return;
                };
                if self.agent_input_busy()
                    || self.agent.visible.is_empty()
                    || !self.outputs.iter().all(|(id, _)| self.agent.visible(id))
                {
                    return;
                }
                if !self.agent.peers.contains_key(&grant.peer)
                    || !self.agent_scope_available(grant.scope)
                {
                    self.agent_display_failed();
                    return;
                }
                self.agent.approve(now);
                self.agent_sync(rev);
                let prepared = match grant.seat {
                    SeatMode::Separate => self.agent_prepare(grant.peer, grant.scope),
                    SeatMode::Existing => self.agent_prepare_existing(grant.peer, grant.scope),
                };
                if prepared.is_err() {
                    self.agent_end_peer(grant.peer, "Agent seat unavailable");
                } else {
                    self.agent_input_changed();
                }
                return;
            }
        }
        self.agent_sync(rev);
    }

    fn agent_scope_available(&self, scope: Scope) -> bool {
        !self.session_locked()
            && self.outputs.first().is_some()
            && self.outputs.iter().all(|(_, o)| o.lit)
            && match scope {
                Scope::Desktop => true,
                Scope::Window(id) => self.windows.is_mapped(id) && self.agent_eligible(id),
            }
    }
}

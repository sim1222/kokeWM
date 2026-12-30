// SPDX-License-Identifier: GPL-3.0-or-later
//! Physical consent and presentation are separate gates, both owned by the event loop.
use super::State;
use super::agent_observe::Viewer;
use crate::{input::OutputId, output::FrameId, wm::WindowId};
use calloop::ping::Ping;
use koke_time::Clock;
#[cfg(test)]
use koke_time::MonoTime;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

mod deadlines;
mod ledger;
mod name;
mod refusal;
mod request;
#[cfg(test)]
mod tests;
mod views;
mod waits;
mod wire;

pub(crate) use ledger::{Access, Authority, Control, Grant, Remaining, Scope, SeatMode};
use ledger::{AccessKind, Bid, Ending, Peer, REQUEST_TTL, deadline};
pub(crate) use name::AgentName;

/// The limits shown at consent. `None` turns a condition off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Terms {
    pub(crate) unused: Duration,
    pub(crate) away: Option<Duration>,
    pub(crate) limit: Option<Duration>,
}

impl Terms {
    fn window_unused(config: &crate::config::AgentConfig) -> Duration {
        Duration::from_secs(u64::from(config.window.unused_minutes.unwrap_or(10)) * 60)
    }

    pub(crate) fn for_scope(
        config: &crate::config::AgentConfig,
        scope: Scope,
        dedicated: bool,
    ) -> Self {
        let (settings, unused, away, limit) = match scope {
            Scope::Window(_) => (config.window, Self::window_unused(config), 30, 0),
            Scope::Desktop => (
                config.desktop,
                Duration::from_secs(u64::from(config.desktop.unused_minutes.unwrap_or(5)) * 60),
                10,
                30,
            ),
        };
        let minutes = |n: u16| Duration::from_secs(u64::from(n) * 60);
        let optional = |n| (!dedicated && n != 0).then(|| minutes(n));
        Self {
            unused,
            away: optional(settings.away_minutes.unwrap_or(away)),
            limit: optional(settings.limit_minutes.unwrap_or(limit)),
        }
    }
}

/// The condition that ends a grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum EndsBy {
    Unused,
    Away,
    Limit,
}

/// A grant that ends soon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Closing {
    pub(crate) left: Remaining,
    pub(crate) by: EndsBy,
    /// Its limit is near, whichever condition `by` names.
    pub(crate) extendable: bool,
}

/// A brief message after access ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Notice {
    pub(crate) text: &'static str,
    /// The condition that expired and its duration in minutes.
    pub(crate) expiry: Option<(EndsBy, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Panel {
    pub(crate) revision: u64,
    pub(crate) pending: Option<Grant>,
    pub(crate) active: Vec<Grant>,
    pub(crate) notice: Option<Notice>,
    /// Those of `pending` and `active`, by [`Grant::peer`].
    pub(crate) agents: BTreeMap<u64, Agent>,
    /// Active grants that end soon, by [`Grant::id`].
    pub(crate) closing: BTreeMap<u64, Closing>,
    /// The user opened the list of grants.
    pub(crate) expanded: bool,
    /// The time left of the prompt, by [`Grant::id`].
    pub(crate) left: BTreeMap<u64, Remaining>,
    /// Whether Allow takes a click yet.
    pub(crate) armed: bool,
}

/// Who a connection's grants are for. The name is the agent's own word for itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Agent {
    pub(crate) pid: u32,
    pub(crate) name: Option<AgentName>,
}

/// The control the physical pointer is on. It changes only how the control looks: where the
/// controls are must not depend on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cue {
    pub(crate) decision: Decision,
    pub(crate) pressed: bool,
}

/// What changes the looks of the panel without a new revision.
#[derive(Debug, Default, PartialEq, Eq)]
struct Face {
    closing: BTreeMap<u64, Closing>,
    expanded: bool,
    left: BTreeMap<u64, Remaining>,
    armed: bool,
    cue: Option<(OutputId, Cue)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    Allow,
    Deny,
    /// End the grant of this number.
    Take(u64),
    TakeAll,
    /// Count the limit of this grant and its pair anew.
    Extend(u64),
    /// Open or close the list.
    ToggleList,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Action {
    Move {
        x: f64,
        y: f64,
    },
    Button {
        button: u32,
        pressed: bool,
    },
    Scroll(Scroll),
    Key {
        code: u32,
        pressed: bool,
    },
    Text(String),
    /// Move there, then press and release `count` times.
    Click {
        x: f64,
        y: f64,
        button: u32,
        count: u32,
    },
    ScrollAt {
        x: f64,
        y: f64,
        by: Scroll,
    },
    /// Press the keys in order and release them in reverse.
    Chord(Vec<u32>),
}

/// How far to scroll, right and down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Scroll {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) unit: ScrollUnit,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ScrollUnit {
    /// A logical pixel.
    #[default]
    Pixel,
    /// A whole notch of a mouse wheel.
    Notch,
}

impl Grant {
    fn viewer(&self) -> Viewer {
        Viewer {
            grant: self.id,
            scope: self.scope,
        }
    }
}

impl State {
    pub(crate) fn agent_panel(&self) -> Panel {
        let pending = self.agent.pending.as_ref().map(|(r, _)| r.primary.clone());
        let active: Vec<_> = (self.agent.active.values())
            .map(|l| l.grant.clone())
            .collect();
        let agent = |g: &Grant| {
            let Peer { pid, name, .. } = self.agent.peers.get(&g.peer)?;
            let name = name.clone();
            Some((g.peer, Agent { pid: *pid, name }))
        };
        Panel {
            revision: self.agent.revision,
            agents: active.iter().chain(&pending).filter_map(agent).collect(),
            pending,
            active,
            notice: self.agent.notice.map(|(notice, _)| notice),
            closing: self.agent.closing(self.clock.now()),
            expanded: self.agent.expanded,
            left: self.agent.left(self.clock.now()),
            armed: self.agent_allow_armed(),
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
        self.agent.holds_any() || self.agent.notice.is_some()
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
            .any(|l| l.grant.controls() && l.grant.scope == Scope::Desktop)
    }

    /// Whether the user's keyboard and pointer stay off `window`: an agent controls it, or, in
    /// a session without a user, borrows the devices of its app. There nobody could take them
    /// away from another window of the app, which the agent has to wait for.
    pub(crate) fn agent_blocked(&self, window: WindowId) -> bool {
        if self.agent.active.is_empty() {
            return false;
        }
        self.agent
            .active
            .values()
            .any(|l| l.grant.controls() && l.grant.scope.overlaps(Scope::Window(window)))
            || (self.agent.authority() == Authority::Owner && self.agent_borrows_from(window))
    }

    pub(crate) fn agent_visible(&self, id: OutputId) -> bool {
        self.agent.outputs == self.outputs.generation() && self.agent.visible(id)
    }

    /// Whether the user sees the current controls: they are on every monitor, and there is one.
    fn agent_on_every_monitor(&self) -> bool {
        self.outputs.first().is_some()
            && (self.outputs.monitors()).all(|(id, _)| self.agent.visible(id))
    }

    pub(super) fn agent_submitted(&mut self, id: OutputId, frame: FrameId) {
        if !self.agent_controls() || !self.is_monitor(id) {
            return;
        }
        if self.agent.outputs != self.outputs.generation() {
            self.agent_display_failed();
            return;
        }
        if self.agent_ui.pointer_lacks_name(id) {
            self.redraw_scanout();
        }
        self.agent_follow_names();
        if self.agent_ui_ready(id) {
            self.agent_ui.submitted(id, frame, true);
        } else if self.agent_ui_outdated(id) {
            // The frame has controls, but confirms nothing of the current ones.
            self.agent_ui.submitted(id, frame, false);
            self.redraw_scene();
        } else {
            self.agent_display_failed();
        }
    }

    /// An app can rename itself while the current panel names it. A prompt for it ends, so
    /// that a confirmation of the drawn name never passes to the new one; a prompt that names
    /// it beside its own target is confirmed anew. No grant ends. A name changed before the
    /// current revision was drawn, or in the queue, needs nothing: consent is to the window
    /// as the panel then names it, and arms only once that panel is presented.
    pub(super) fn agent_follow_names(&mut self) {
        let renamed = self.agent_ui_renamed();
        if renamed.is_empty() {
            return;
        }
        let rev = self.agent_revision();
        if let Some((prompt, _)) = &self.agent.pending {
            let (id, scope) = (prompt.primary.id, prompt.primary.scope);
            if renamed.iter().any(|&window| scope == Scope::Window(window)) {
                (self.agent).drop_requests(Ending::PromptOutdated, |g| g.id == id);
            } else {
                self.agent.changed();
            }
        }
        self.agent_sync(rev);
        self.redraw_scene();
    }

    pub(super) fn agent_shown(&mut self, id: OutputId, frame: FrameId) {
        if !self.agent_controls() || !self.is_monitor(id) {
            return;
        }
        let badge = |state: &Self| state.agent_badge_at(state.pointer_location());
        let pointed = badge(self);
        let before = self.agent_ui.consent_rects(id);
        let confirms = self.agent_present_controls(id, frame);
        if before != self.agent_ui.consent_rects(id) {
            self.agent_consent_moved();
        }
        if confirms
            && self.agent.visible.insert(id)
            && self.agent.pending.is_some()
            && self.agent_on_every_monitor()
        {
            self.agent.arm(self.clock.now());
        }
        self.agent_tick();
        // A badge follows its window a frame later, under a pointer that may rest by then.
        if badge(self) != pointed {
            self.refresh_pointer();
        }
    }

    pub(super) fn agent_allow_armed(&self) -> bool {
        self.agent.armed(self.clock.now())
    }

    /// Allow and Deny are now elsewhere on screen: a press begun before answers nothing, and
    /// Allow waits as if the prompt were new.
    pub(super) fn agent_consent_moved(&mut self) {
        self.agent_forget_press();
        if self.agent.allow_from.is_some() {
            self.agent.arm(self.clock.now());
        }
    }

    /// Asks for one redraw when the time left, Allow or the control under the pointer looks
    /// different. Called once per loop iteration, before the frames. No capture shows the
    /// panel, so none is told.
    pub(super) fn agent_follow_face(&mut self) {
        if !self.agent_controls() {
            return;
        }
        let face = Face {
            closing: self.agent.closing(self.clock.now()),
            expanded: self.agent.expanded,
            left: self.agent.left(self.clock.now()),
            armed: self.agent_allow_armed(),
            cue: self.agent_cued(),
        };
        if face != self.agent.face {
            self.agent.face = face;
            self.redraw_scanout();
        }
    }

    pub(crate) fn agent_connect(&mut self, pid: u32) -> Option<u64> {
        if self.session_locked() {
            return None;
        }
        let peer = self.agent.connect(pid)?;
        self.agent_ui.typography.prewarm();
        Some(peer)
    }

    pub(crate) fn agent_disconnect(&mut self, peer: u64) {
        self.agent.peers.remove(&peer);
        self.agent_end(Ending::Disconnected, |g| g.peer == peer);
        self.agent.waits.forget(peer);
    }

    /// Agent control was turned off: every request and grant ends, then every connection, whose
    /// stream the transport closes.
    pub(crate) fn agent_turned_off(&mut self) {
        let rev = self.agent_revision();
        if self.agent.holds_any() {
            self.agent.take(None, Ending::TurnedOff, self.clock.now());
        }
        self.agent_sync(rev);
        let peers: Vec<u64> = self.agent.peers.keys().copied().collect();
        for peer in peers {
            self.agent_disconnect(peer);
        }
    }

    /// End each grant and request that `gone` selects.
    fn agent_end(&mut self, ending: Ending, gone: impl Fn(&Grant) -> bool) {
        let rev = self.agent_revision();
        self.agent.end_where(ending, self.clock.now(), gone);
        self.agent_sync(rev);
    }

    pub(super) fn agent_window_gone(&mut self, window: WindowId) {
        if self.agent_controls() {
            self.agent_end(Ending::WindowClosed, |g| g.scope == Scope::Window(window));
        }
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
            .take(None, Ending::DisplayUnavailable, self.clock.now());
        self.agent.notice = None;
        self.agent_sync(rev);
    }

    fn agent_sync(&mut self, rev: u64) {
        if rev == self.agent_revision() {
            return;
        }
        let changed = !self.agent.retired.is_empty();
        for grant in std::mem::take(&mut self.agent.retired) {
            match grant.access {
                Access::Input(_) => self.agent_release(grant.id),
                Access::Screen => self.agent_view_end(grant.id),
            }
        }
        self.agent_foresee_seat();
        self.agent_ui.revision_changed();
        if changed {
            self.agent_input_changed();
        }
        self.redraw_scene();
    }

    /// The access an allowed `bid` would have: with the user's seat where its app takes none
    /// of the agents' seats that are free by then. One that left those alone would leave alone
    /// a new one too, which every other client would see.
    fn agent_access_for(&self, bid: Bid) -> Result<Access, &'static str> {
        let ends = self.agent.ends(bid);
        match bid.access {
            Access::Input(SeatMode::Separate) if self.agent_seat_possible(bid.scope, &ends) => {
                Ok(bid.access)
            }
            Access::Input(SeatMode::Separate) => {
                self.agent_can_fall_back(bid.scope, ends)?;
                Ok(Access::Input(SeatMode::Existing))
            }
            Access::Input(SeatMode::Existing) => {
                self.agent_existing_available(bid.scope, ends)?;
                Ok(bid.access)
            }
            Access::Screen => Ok(bid.access),
        }
    }

    /// A prompt for a separate seat asks for the user's instead once that is what an approval
    /// would give, and ends if it would give none.
    fn agent_foresee_seat(&mut self) {
        let Some((grant, _)) = &self.agent.pending else {
            return;
        };
        let grant = &grant.primary;
        if !grant.may_fall_back() {
            return;
        }
        let (id, asked) = (grant.id, grant.access);
        match self.agent_access_for(grant.bid()) {
            Ok(access) if access == asked => {}
            Ok(_) => self.agent.fall_back(id),
            Err(_) => (self.agent).drop_requests(Ending::SeatUnavailable, |g| g.id == id),
        }
    }

    pub(super) fn agent_user_present(&mut self) {
        if self.agent.active.is_empty() {
            return;
        }
        if self.agent.suspend.interrupted() {
            self.agent_display_failed();
            return;
        }
        let rev = self.agent_revision();
        let now = self.clock.now();
        self.agent.expire(now);
        self.agent.present(now);
        self.agent_sync(rev);
    }

    /// Follows the clock: requests, grants and waits run out, and views settle.
    pub(crate) fn agent_tick(&mut self) {
        if self.agent.suspend.interrupted() {
            self.agent_display_failed();
        } else {
            self.agent_follow_grants();
        }
        self.agent_follow_waits();
    }

    fn agent_follow_grants(&mut self) {
        if !self.agent_controls() {
            return;
        }
        if self.session_locked() || self.agent.outputs != self.outputs.generation() {
            self.agent_display_failed();
            return;
        }
        self.agent_follow_names();
        let rev = self.agent_revision();
        self.agent.expire(self.clock.now());
        self.agent_follow_approval();
        self.agent_sync(rev);
        self.agent_approve_owned();
    }

    /// The last approval becomes active once every output shows it and its app has the
    /// devices, which it may bind after the last presentation, with no damage to wake us. An
    /// app that does not take a separate seat in time gets the user's.
    fn agent_follow_approval(&mut self) {
        let now = self.clock.now();
        let Some(lease) = self.agent.awaited() else {
            return;
        };
        let (id, scope) = (lease.grant.id, lease.grant.scope);
        if !self.agent_target_available(scope) {
            self.agent.take(Some(id), Ending::TargetUnavailable, now);
            return;
        }
        let has_devices = match (lease.grant.access, scope) {
            (Access::Input(_), Scope::Window(window)) => self.agent_devices_ready(id, window),
            _ => true,
        };
        let shown = self.agent_on_every_monitor();
        let ending = if lease.awaiting.is_some_and(|until| now >= until) {
            if shown && !has_devices {
                Ending::SeatUnsupported
            } else {
                Ending::DisplayUnavailable
            }
        } else if has_devices && shown {
            self.agent
                .activate(self.outputs.monitors().map(|(id, _)| id));
            return;
        } else if !has_devices && lease.grant.may_fall_back() && now >= lease.seat_until {
            let fallen = (self.agent_can_fall_back(scope, |other| other == id))
                .and_then(|()| self.agent_prepare_existing(id, scope));
            if fallen.is_ok() {
                self.agent.fall_back(id);
                // It borrows the devices of the app's other windows from now on.
                self.agent_input_changed();
                return;
            }
            Ending::SeatUnsupported
        } else {
            return;
        };
        self.agent.take(Some(id), ending, now);
    }

    pub(crate) fn agent_decide(&mut self, revision: u64, decision: Decision) {
        self.agent_tick();
        // Consent answers one panel. A take-back names a grant whose ID is never reused, so
        // an app that renames itself in between cannot void it.
        let answers = matches!(decision, Decision::Allow | Decision::Deny);
        if !self.agent_controls() || (answers && revision != self.agent_revision()) {
            return;
        }
        let now = self.clock.now();
        let rev = self.agent_revision();
        match decision {
            Decision::Extend(id) => self.agent.extend(id, now),
            Decision::ToggleList => {
                self.agent.expanded = !self.agent.expanded && !self.agent.active.is_empty()
            }
            Decision::TakeAll => {
                self.agent.refuse(now);
                self.agent.take(None, Ending::TakenBack, now);
            }
            Decision::Take(id) => self.agent.reclaim(id, now),
            Decision::Deny => self.agent.refuse(now),
            Decision::Allow => {
                let Some((grant, _)) = self.agent.pending.clone() else {
                    return;
                };
                if self.agent_input_busy() || !self.agent_on_every_monitor() {
                    return;
                }
                self.agent_approve(grant.primary);
                return;
            }
        }
        self.agent_sync(rev);
    }

    /// The pending request, `grant`, has its consent.
    fn agent_approve(&mut self, grant: Grant) {
        if !self.agent_displayable() {
            self.agent_display_failed();
            return;
        }
        // Both may have changed while the request waited; the other grants go on.
        let access = if self.agent_target_available(grant.scope) {
            self.agent_access_for(grant.bid())
                .map_err(|_| Ending::SeatUnavailable)
        } else {
            Err(Ending::TargetUnavailable)
        };
        let access = match access {
            Ok(access) => access,
            Err(ending) => {
                self.agent_end(ending, |g| g.id == grant.id);
                return;
            }
        };
        let rev = self.agent_revision();
        if access != grant.access {
            self.agent.fall_back(grant.id);
        }
        self.agent.approve(self.clock.now());
        self.agent_sync(rev);
        let prepared = match access {
            Access::Input(SeatMode::Separate) => self.agent_prepare(grant.id, grant.scope),
            Access::Input(SeatMode::Existing) => self.agent_prepare_existing(grant.id, grant.scope),
            Access::Screen => {
                self.agent_view_begin(grant.viewer());
                Ok(())
            }
        };
        if prepared.is_err() {
            self.agent_end(Ending::SeatUnavailable, |g| g.id == grant.id);
        } else {
            if let Some(view) = grant.pair {
                self.agent_view_begin(Viewer {
                    grant: view,
                    scope: grant.scope,
                });
            }
            self.agent_input_changed();
        }
    }

    /// In a session its owner answers for, the request shown next needs no click. Its grant
    /// still waits for the panel's frames and the seat like any other.
    fn agent_approve_owned(&mut self) {
        if self.agent.authority() == Authority::Owner
            && let Some((grant, _)) = self.agent.pending.clone()
        {
            self.agent_approve(grant.primary);
        }
    }

    /// Marks the session as one made for agents, whose requests `authority` consents to.
    /// Called once at the start, before any connection; nothing else changes it.
    pub(crate) fn agent_dedicate(&mut self, authority: Authority) {
        self.agent.dedicated = Some(authority);
    }

    /// Whether the session was made for agents. Its apps hold no privilege, sandboxed or not.
    pub(super) fn agent_dedicated(&self) -> bool {
        self.agent.dedicated.is_some()
    }

    /// `wake` tells the transport that [`Self::agent_replies`] has some.
    pub(crate) fn agent_wake_with(&mut self, wake: Ping) {
        self.agent.waits.wake_with(wake);
    }

    /// The replies that follow their commands later, each with its connection.
    pub(crate) fn agent_replies(&mut self) -> Vec<(u64, Value)> {
        self.agent_tick();
        let active = &self.agent.active;
        self.agent.waits.take_replies(|id, body| {
            if active.contains_key(&id) {
                body
            } else {
                wire::reply(body["id"].clone(), Err("inactive grant".into()))
            }
        })
    }

    fn agent_displayable(&self) -> bool {
        !self.session_locked()
            && !self.is_asleep()
            && !self.sleep_is_pending()
            && self.outputs.first().is_some()
            && self.outputs.monitors().all(|(_, o)| o.lit)
    }

    fn agent_scope_available(&self, scope: Scope) -> bool {
        self.agent_displayable() && self.agent_target_available(scope)
    }

    fn agent_target_available(&self, scope: Scope) -> bool {
        match scope {
            Scope::Desktop => true,
            Scope::Window(id) => self.windows.is_mapped(id) && self.agent_eligible(id),
        }
    }
}

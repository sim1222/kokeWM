// SPDX-License-Identifier: GPL-3.0-or-later
//! JSON requests on a single persistent agent connection. Consent is not a wire operation.
use super::{Action, LEASE_TTL, REQUEST_TTL, Scope, SeatMode, State};
use koke_time::Clock;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Status,
    List,
    Offer {
        peer: u64,
        window: Option<String>,
        desktop: Option<bool>,
        seat: Option<SeatMode>,
    },
    Request {
        window: Option<String>,
        desktop: Option<bool>,
        seat: Option<SeatMode>,
    },
    Release {
        epoch: u64,
    },
    Move {
        epoch: u64,
        x: f64,
        y: f64,
    },
    Button {
        epoch: u64,
        button: u32,
        pressed: bool,
    },
    Scroll {
        epoch: u64,
        x: f64,
        y: f64,
    },
    Key {
        epoch: u64,
        code: u32,
        pressed: bool,
    },
    Text {
        epoch: u64,
        text: String,
    },
}

impl State {
    pub(crate) fn agent_command(&mut self, peer: u64, value: Value) -> Value {
        self.agent_tick();
        match self.agent_route(peer, value) {
            Ok(reply) => reply,
            Err(error) => json!({"ok":false,"error":error}),
        }
    }

    fn agent_state(&self, peer: u64) -> (&'static str, Option<u64>) {
        if let Some(lease) = self.agent.active.get(&peer) {
            if lease.awaiting.is_some() {
                ("presenting", None)
            } else {
                ("active", Some(lease.grant.epoch))
            }
        } else if self
            .agent
            .pending
            .as_ref()
            .is_some_and(|(g, _)| g.peer == peer)
        {
            ("pending", None)
        } else {
            ("idle", None)
        }
    }

    fn agent_seat_mode(&self, peer: u64) -> Option<SeatMode> {
        self.agent
            .active
            .get(&peer)
            .map(|l| l.grant.seat)
            .or_else(|| {
                self.agent
                    .pending
                    .as_ref()
                    .filter(|(g, _)| g.peer == peer)
                    .map(|(g, _)| g.seat)
            })
    }

    fn agent_status(&self, peer: u64) -> Value {
        let (state, epoch) = self.agent_state(peer);
        let target = self
            .agent
            .active
            .get(&peer)
            .map(|lease| match lease.grant.scope {
                Scope::Desktop => json!({"desktop":true}),
                Scope::Window(window) => {
                    let list = self.toplevel_list();
                    let name = list
                        .list()
                        .iter()
                        .find(|t| list.window(t.id) == Some(window))
                        .map(|t| list.identifier(t.id));
                    json!({"window":name})
                }
            });
        json!({"ok":true,"target":target,"seat":self.agent_seat_mode(peer),"peer":peer,"state":state,"epoch":epoch,
               "request_seconds":REQUEST_TTL.as_secs(),"lease_seconds":LEASE_TTL.as_secs()})
    }

    pub(super) fn agent_scope(
        &mut self,
        window: Option<&str>,
        desktop: Option<bool>,
    ) -> Result<Scope, &'static str> {
        match (window, desktop) {
            (None, Some(true)) => Ok(Scope::Desktop),
            (Some(name), None) => {
                self.publish_toplevels();
                let list = self.toplevel_list();
                list.list()
                    .iter()
                    .find(|t| list.identifier(t.id) == name)
                    .and_then(|t| list.window(t.id))
                    .map(Scope::Window)
                    .ok_or("unknown window")
            }
            _ => Err("specify window or desktop"),
        }
    }

    #[cfg(test)]
    pub(crate) fn agent_propose(&mut self, peer: u64, scope: Scope) -> Result<(), &'static str> {
        self.agent_request(peer, scope, None)
    }

    fn agent_request(
        &mut self,
        peer: u64,
        scope: Scope,
        seat: Option<SeatMode>,
    ) -> Result<(), &'static str> {
        if self.agent.no_presentation {
            return Err("presentation feedback unavailable");
        }
        if !self.agent_scope_available(scope) {
            return Err("unavailable target");
        }
        let rev = self.agent.revision;
        let seat = seat.unwrap_or_else(|| scope.default_seat());
        if seat == SeatMode::Existing {
            self.agent_existing_available(peer, scope)?;
        }
        self.agent.request(peer, scope, seat, self.clock.now())?;
        self.agent.outputs = self.outputs.generation();
        self.agent_sync(rev);
        Ok(())
    }

    fn agent_route(&mut self, peer: u64, value: Value) -> Result<Value, &'static str> {
        if !self.agent.peers.contains_key(&peer) {
            return Err("unknown peer");
        }
        if self.session_locked() {
            return Err("locked");
        }
        let cmd = serde_json::from_value::<Command>(value).map_err(|_| "invalid command")?;
        let (epoch, action) = match cmd {
            Command::Status => return Ok(self.agent_status(peer)),
            Command::List => {
                let peers: Vec<_> = self
                    .agent
                    .peers
                    .iter()
                    .filter(|&(&id, _)| id != peer)
                    .map(|(&id, &pid)| json!({"peer":id,"pid":pid,"state":self.agent_state(id).0}))
                    .collect();
                return Ok(json!({"ok":true,"peers":peers}));
            }
            Command::Offer {
                peer: recipient,
                window,
                desktop,
                seat,
            } => {
                if recipient == peer {
                    return Err("select another connection");
                }
                let scope = self.agent_scope(window.as_deref(), desktop)?;
                self.agent_request(recipient, scope, seat)?;
                return Ok(json!({"ok":true}));
            }
            Command::Request {
                window,
                desktop,
                seat,
            } => {
                let scope = self.agent_scope(window.as_deref(), desktop)?;
                self.agent_request(peer, scope, seat)?;
                return Ok(self.agent_status(peer));
            }
            Command::Release { epoch } => {
                if !self.agent.authorized(peer, epoch) {
                    return Err("inactive grant");
                }
                self.agent_end_peer(peer, "Agent returned control");
                return Ok(self.agent_status(peer));
            }
            Command::Move { epoch, x, y } => (epoch, Action::Move { x, y }),
            Command::Button {
                epoch,
                button,
                pressed,
            } => (epoch, Action::Button { button, pressed }),
            Command::Scroll { epoch, x, y } => (epoch, Action::Scroll { x, y }),
            Command::Key {
                epoch,
                code,
                pressed,
            } => (epoch, Action::Key { code, pressed }),
            Command::Text { epoch, text } => (epoch, Action::Text(text)),
        };
        if !self.agent.authorized(peer, epoch) {
            return Err("inactive grant");
        }
        let scope = self.agent.active[&peer].grant.scope;
        if !self.agent_scope_available(scope) {
            self.agent_end_peer(peer, "Target unavailable");
            return Err("unavailable target");
        }
        self.agent_deliver(peer, scope, action)?;
        Ok(self.agent_status(peer))
    }
}

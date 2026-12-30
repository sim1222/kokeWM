// SPDX-License-Identifier: GPL-3.0-or-later
//! JSON requests on a single persistent agent connection. Consent is not a wire operation.
//! A connection speaks version 1 (a single input grant) unless it starts with `hello`.
use super::AgentName;
use super::refusal::Refusal;
use super::{Access, AccessKind, Action, Grant, REQUEST_TTL, Scope, SeatMode, State};
use super::{Authority, Bid, Ending, Scroll, ScrollUnit, views::Subject};
use crate::app::agent_transport::AgentReply;
use koke_time::Clock;
use serde::Deserialize;
use serde_json::{Value, json};

const VERSION: u32 = 2;

/// The kinds a single prompt can ask for.
#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Requested {
    Input,
    Screen,
    Both,
}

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

// Struct variants throughout: serde lets unknown fields pass on a tagged unit variant.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum CommandV2 {
    Hello {
        version: u32,
        name: Option<String>,
    },
    Status {},
    List {},
    Offer {
        peer: u64,
        window: Option<String>,
        desktop: Option<bool>,
        access: Option<Requested>,
        seat: Option<SeatMode>,
    },
    Request {
        window: Option<String>,
        desktop: Option<bool>,
        access: Option<Requested>,
        seat: Option<SeatMode>,
    },
    Release {
        epoch: Option<u64>,
        grant: Option<u64>,
    },
    Observe {
        epoch: u64,
    },
    ImageRead {
        epoch: Option<u64>,
        observation: String,
        offset: u64,
    },
    ImageFd {
        epoch: Option<u64>,
        observation: String,
    },
    Wait {
        #[serde(rename = "for")]
        subject: Subject,
        epoch: Option<u64>,
        since: Option<u64>,
        quiet_ms: Option<u64>,
        timeout_ms: Option<u64>,
    },
    Move {
        epoch: u64,
        x: f64,
        y: f64,
        observation: Option<String>,
        #[serde(default)]
        require_revision: bool,
    },
    Click {
        epoch: u64,
        x: f64,
        y: f64,
        button: u32,
        count: u32,
        observation: Option<String>,
        #[serde(default)]
        require_revision: bool,
    },
    ScrollAt {
        epoch: u64,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        #[serde(default)]
        unit: ScrollUnit,
        observation: Option<String>,
        #[serde(default)]
        require_revision: bool,
    },
    Chord {
        epoch: u64,
        codes: Vec<u32>,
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
        #[serde(default)]
        unit: ScrollUnit,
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

/// A point as the client gave it: of an observation's image, or logical.
struct Aim {
    at: (f64, f64),
    observation: Option<String>,
    require_revision: bool,
}

/// The version 2 reply to request `id`, whose outcome holds the reply's own fields.
pub(super) fn reply(id: impl Into<Value>, outcome: Result<Value, Refusal>) -> Value {
    let mut reply = match outcome {
        Ok(mut fields) => {
            fields["ok"] = true.into();
            fields
        }
        Err(Refusal { code, error }) => json!({"ok":false,"code":code,"error":error}),
    };
    reply["id"] = id.into();
    reply
}

impl State {
    /// Answers a command, or returns `None` if its reply follows later.
    pub(in crate::app) fn agent_command(
        &mut self,
        peer: u64,
        mut value: Value,
    ) -> Option<AgentReply> {
        self.agent_tick();
        let v2 = self.agent.peers.get(&peer).is_some_and(|p| p.v2);
        if !v2 && value["op"] != "hello" {
            let reply = match self.agent_route(peer, value) {
                Ok(reply) => reply,
                Err(refusal) => json!({"ok":false,"error":refusal.error}),
            };
            return Some(reply.into());
        }
        let id = (value.as_object_mut())
            .and_then(|fields| fields.remove("id"))
            .and_then(|id| u32::try_from(id.as_u64()?).ok());
        let Some(id) = id else {
            return Some(reply(Value::Null, Err("missing request id".into())).into());
        };
        match self.agent_route_v2(peer, id, value) {
            Ok(None) => None,
            Ok(Some(AgentReply { body, fd })) => Some(AgentReply {
                body: reply(id, Ok(body)),
                fd,
            }),
            Err(refusal) => Some(reply(id, Err(refusal)).into()),
        }
    }

    /// The state of the connection's most advanced input grant or request, for version 1.
    fn agent_state(&self, peer: u64) -> (&'static str, Option<&Grant>) {
        let own = self.agent.active.values().filter(|l| l.grant.peer == peer);
        if let Some(lease) = own.min_by_key(|l| l.awaiting.is_some()) {
            let state = if lease.awaiting.is_some() {
                "presenting"
            } else {
                "active"
            };
            (state, Some(&lease.grant))
        } else if let Some(grant) = self.agent.requested(peer) {
            ("pending", Some(grant))
        } else {
            ("idle", None)
        }
    }

    pub(super) fn agent_target(&self, scope: Scope) -> Value {
        match scope {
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
        }
    }

    fn agent_status(&self, peer: u64) -> Value {
        let (state, grant) = self.agent_state(peer);
        let target = grant
            .filter(|_| state != "pending")
            .map(|g| self.agent_target(g.scope));
        let epoch = grant.filter(|_| state == "active").map(|g| g.epoch);
        let lease = grant.and_then(|g| self.agent.active.get(&g.id));
        let left = match lease {
            Some(l) => l
                .deadlines
                .next()
                .at
                .saturating_duration_since(self.clock.now()),
            None => super::Terms::window_unused(&self.config().agent),
        };
        let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
        json!({"ok":true,"target":target,"seat":grant.and_then(|g| g.access.seat()),
               "peer":peer,"state":state,"epoch":epoch,
               "request_seconds":REQUEST_TTL.as_secs(),"lease_seconds":seconds})
    }

    fn agent_status_v2(&self, peer: u64) -> Value {
        let now = self.clock.now();
        let active = self.agent.active.values().map(|l| {
            let state = if l.awaiting.is_some() {
                "presenting"
            } else {
                "active"
            };
            let due = l.deadlines.next();
            (
                &l.grant,
                state,
                due.at,
                l.awaiting.is_none().then_some(due.by),
            )
        });
        let pending = self
            .agent
            .pending
            .iter()
            .flat_map(|(r, t)| r.grants().map(move |g| (g, "pending", *t, None)));
        let queued = self
            .agent
            .queue
            .iter()
            .flat_map(|(r, t)| r.grants().map(move |g| (g, "queued", *t, None)));
        let grants: Vec<_> = active
            .chain(pending)
            .chain(queued)
            .filter(|(g, ..)| g.peer == peer)
            .map(|(g, state, until, by)| {
                let left = until.saturating_duration_since(now).as_millis() as u64;
                let mut grant = json!({"grant":g.id,"access":g.access.kind(),"state":state,
                    "epoch":(state == "active").then_some(g.epoch),
                    "target":self.agent_target(g.scope),"expires_ms":left});
                if let Some(by) = by {
                    grant["ends_by"] = json!(by);
                }
                if let Some(seat) = g.access.seat() {
                    grant["seat"] = json!(seat);
                    grant["seat_fallback"] = g.fallback.into();
                }
                grant
            })
            .collect();
        let own = self.agent.peers.get(&peer);
        let ended: Vec<_> = own
            .iter()
            .flat_map(|p| &p.ended)
            .map(|(grant, ending)| json!({"grant":grant,"reason":ending.reason()}))
            .collect();
        json!({"revision":own.map(|p| p.revision),"grants":grants,"ended":ended})
    }

    fn agent_list(&self, peer: u64) -> Value {
        let peers: Vec<_> = self
            .agent
            .peers
            .iter()
            .filter(|&(&id, _)| id != peer)
            .map(|(&id, p)| {
                json!({"peer":id,"pid":p.pid,"name":p.name.as_ref().map(AgentName::as_str),
                       "state":self.agent_state(id).0})
            })
            .collect();
        json!({"ok":true,"peers":peers})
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
    pub(crate) fn agent_propose(&mut self, peer: u64, scope: Scope) -> Result<(), String> {
        self.agent_request(peer, scope, Requested::Input, None)
            .map(drop)
            .map_err(|refusal| refusal.error.into_owned())
    }

    /// The primary grant of the request to `peer`.
    fn agent_request(
        &mut self,
        peer: u64,
        scope: Scope,
        access: Requested,
        seat: Option<SeatMode>,
    ) -> Result<Grant, Refusal> {
        let joint = access == Requested::Both;
        let access = match (access, seat) {
            (Requested::Input | Requested::Both, seat) => Access::Input(seat.unwrap_or_default()),
            (Requested::Screen, None) => Access::Screen,
            (Requested::Screen, Some(_)) => return Err("a view has no seat".into()),
        };
        if self.agent.no_presentation || !self.agent.suspend.has_baseline() {
            return Err("presentation feedback unavailable".into());
        }
        if !self.agent_scope_available(scope) {
            return Err("unavailable target".into());
        }
        self.agent_access_for(Bid {
            peer,
            scope,
            access,
            sole: self.agent.peers.get(&peer).is_some_and(|p| !p.v2),
        })?;
        // Nobody is asked before an owner's grant, so it must not end another.
        if self.agent.authority() == Authority::Owner
            && access.kind() == AccessKind::Input
            && self.agent.claimed(scope)
        {
            return Err("busy".into());
        }
        let rev = self.agent.revision;
        let terms = super::Terms::for_scope(&self.config().agent, scope, self.agent_dedicated());
        let grant = self
            .agent
            .submit(peer, scope, access, joint, terms, self.clock.now())?;
        self.agent.outputs = self.outputs.generation();
        self.agent_sync(rev);
        self.agent_approve_owned();
        Ok(grant)
    }

    fn agent_act(&mut self, peer: u64, epoch: u64, action: Action) -> Result<(), Refusal> {
        let grant = self.agent_controller(peer, epoch)?;
        self.agent_deliver(grant.id, grant.scope, action)?;
        self.agent.used(grant.id, self.clock.now());
        Ok(())
    }

    fn agent_act_at(
        &mut self,
        peer: u64,
        epoch: u64,
        aim: Aim,
        action: impl FnOnce(f64, f64) -> Action,
    ) -> Result<(), Refusal> {
        let grant = self.agent_controller(peer, epoch)?;
        let (x, y) = match aim.observation {
            Some(id) => self.agent_seen_point(&grant, &id, aim.at, aim.require_revision)?,
            None if aim.require_revision => return Err("no observation to compare".into()),
            None => aim.at,
        };
        self.agent_deliver(grant.id, grant.scope, action(x, y))?;
        self.agent.used(grant.id, self.clock.now());
        Ok(())
    }

    /// The live input grant `epoch` authorizes, whose target can still take input.
    fn agent_controller(&mut self, peer: u64, epoch: u64) -> Result<Grant, Refusal> {
        let grant = self.agent.lease(peer, epoch, AccessKind::Input)?.clone();
        self.agent_keep_available(&grant)?;
        Ok(grant)
    }

    /// Ends `grant` if its target went.
    pub(super) fn agent_keep_available(&mut self, grant: &Grant) -> Result<(), Refusal> {
        if self.agent_scope_available(grant.scope) {
            return Ok(());
        }
        self.agent_end(Ending::TargetUnavailable, |g| g.id == grant.id);
        Err("unavailable target".into())
    }

    fn agent_admits(&self, peer: u64) -> Result<(), Refusal> {
        if !self.agent.peers.contains_key(&peer) {
            return Err("unknown peer".into());
        }
        if self.session_locked() {
            return Err("locked".into());
        }
        Ok(())
    }

    fn agent_route(&mut self, peer: u64, value: Value) -> Result<Value, Refusal> {
        self.agent_admits(peer)?;
        let cmd = serde_json::from_value::<Command>(value).map_err(|_| "invalid command")?;
        let (epoch, action) = match cmd {
            Command::Status => return Ok(self.agent_status(peer)),
            Command::List => return Ok(self.agent_list(peer)),
            Command::Offer {
                peer: recipient,
                window,
                desktop,
                seat,
            } => {
                if recipient == peer {
                    return Err("select another connection".into());
                }
                let scope = self.agent_scope(window.as_deref(), desktop)?;
                self.agent_request(recipient, scope, Requested::Input, seat)?;
                return Ok(json!({"ok":true}));
            }
            Command::Request {
                window,
                desktop,
                seat,
            } => {
                let scope = self.agent_scope(window.as_deref(), desktop)?;
                self.agent_request(peer, scope, Requested::Input, seat)?;
                return Ok(self.agent_status(peer));
            }
            Command::Release { epoch } => {
                let id = self.agent.lease(peer, epoch, AccessKind::Input)?.id;
                self.agent_end(Ending::Returned, |g| g.id == id);
                return Ok(self.agent_status(peer));
            }
            Command::Move { epoch, x, y } => (epoch, Action::Move { x, y }),
            Command::Button {
                epoch,
                button,
                pressed,
            } => (epoch, Action::Button { button, pressed }),
            Command::Scroll { epoch, x, y } => {
                let unit = ScrollUnit::Pixel;
                (epoch, Action::Scroll(Scroll { x, y, unit }))
            }
            Command::Key {
                epoch,
                code,
                pressed,
            } => (epoch, Action::Key { code, pressed }),
            Command::Text { epoch, text } => (epoch, Action::Text(text)),
        };
        self.agent_act(peer, epoch, action)?;
        Ok(self.agent_status(peer))
    }

    fn agent_route_v2(
        &mut self,
        peer: u64,
        request: u32,
        value: Value,
    ) -> Result<Option<AgentReply>, Refusal> {
        self.agent_admits(peer)?;
        let cmd = serde_json::from_value::<CommandV2>(value).map_err(|_| "invalid command")?;
        match cmd {
            CommandV2::Hello { version, name } => {
                if version != VERSION {
                    return Err("unsupported version".into());
                }
                let name = name.as_deref().map(AgentName::parse).transpose()?;
                self.agent.upgrade(peer)?;
                if let Some(peer) = self.agent.peers.get_mut(&peer) {
                    peer.name = name;
                }
                let environment = if self.agent_dedicated() {
                    "dedicated"
                } else {
                    "host"
                };
                let fields = json!({"version":VERSION,"peer":peer,
                    "environment":environment,
                    "max_request":crate::app::agent_transport::REQUEST_LIMIT,
                    "max_reply":crate::app::agent_transport::REPLY_LIMIT,
                    "capabilities":["observe","wait","compound_input","seat_fallback",
                                    "end_reasons","scroll_notches","agent_names",
                                    "image_fd","joint_request"]});
                return Ok(Some(fields.into()));
            }
            CommandV2::Status {} => return Ok(Some(self.agent_status_v2(peer).into())),
            CommandV2::List {} => return Ok(Some(self.agent_list(peer).into())),
            CommandV2::Offer {
                peer: recipient,
                window,
                desktop,
                access,
                seat,
            } => {
                if recipient == peer {
                    return Err("select another connection".into());
                }
                let access = access.unwrap_or(Requested::Input);
                let v2 = (self.agent.peers.get(&recipient))
                    .ok_or("unknown recipient")?
                    .v2;
                if access != Requested::Input && !v2 {
                    return Err("unsupported recipient".into());
                }
                let scope = self.agent_scope(window.as_deref(), desktop)?;
                let grant = self.agent_request(recipient, scope, access, seat)?;
                if let Some(screen) = grant.pair {
                    return Ok(Some(json!({"grant":grant.id,"screen_grant":screen}).into()));
                }
            }
            CommandV2::Request {
                window,
                desktop,
                access,
                seat,
            } => {
                let scope = self.agent_scope(window.as_deref(), desktop)?;
                let access = access.unwrap_or(Requested::Input);
                let grant = self.agent_request(peer, scope, access, seat)?;
                let mut fields = self.agent_status_v2(peer);
                fields["grant"] = grant.id.into();
                if let Some(screen) = grant.pair {
                    fields["screen_grant"] = screen.into();
                }
                return Ok(Some(fields.into()));
            }
            CommandV2::Release { epoch, grant } => {
                let id = match (epoch, grant) {
                    (Some(epoch), None) => self.agent.own(peer, epoch)?.id,
                    (None, Some(id)) => id,
                    _ => return Err("specify epoch or grant".into()),
                };
                let rev = self.agent_revision();
                if !self.agent.withdraw(peer, id, self.clock.now()) {
                    return Err("inactive grant".into());
                }
                self.agent_sync(rev);
            }
            CommandV2::Observe { epoch } => {
                let fields = self.agent_look(peer, request, epoch)?;
                return Ok(fields.map(AgentReply::from));
            }
            CommandV2::ImageRead {
                epoch,
                observation,
                offset,
            } => {
                return self
                    .agent_read_image(peer, epoch, &observation, offset)
                    .map(|fields| Some(fields.into()));
            }
            CommandV2::ImageFd { epoch, observation } => {
                return self
                    .agent_image_fd_reply(peer, epoch, &observation)
                    .map(Some);
            }
            CommandV2::Wait {
                subject,
                epoch,
                since,
                quiet_ms,
                timeout_ms,
            } => {
                let until = self.agent_wait_until(peer, subject, epoch, since, quiet_ms)?;
                let fields = self.agent_wait(peer, request, until, timeout_ms)?;
                return Ok(fields.map(AgentReply::from));
            }
            CommandV2::Move {
                epoch,
                x,
                y,
                observation,
                require_revision,
            } => {
                let aim = Aim {
                    at: (x, y),
                    observation,
                    require_revision,
                };
                self.agent_act_at(peer, epoch, aim, |x, y| Action::Move { x, y })?;
            }
            CommandV2::Click {
                epoch,
                x,
                y,
                button,
                count,
                observation,
                require_revision,
            } => {
                let aim = Aim {
                    at: (x, y),
                    observation,
                    require_revision,
                };
                self.agent_act_at(peer, epoch, aim, |x, y| Action::Click {
                    x,
                    y,
                    button,
                    count,
                })?;
            }
            CommandV2::ScrollAt {
                epoch,
                x,
                y,
                dx,
                dy,
                unit,
                observation,
                require_revision,
            } => {
                let aim = Aim {
                    at: (x, y),
                    observation,
                    require_revision,
                };
                let by = Scroll { x: dx, y: dy, unit };
                self.agent_act_at(peer, epoch, aim, |x, y| Action::ScrollAt { x, y, by })?;
            }
            CommandV2::Chord { epoch, codes } => {
                self.agent_act(peer, epoch, Action::Chord(codes))?;
            }
            CommandV2::Button {
                epoch,
                button,
                pressed,
            } => self.agent_act(peer, epoch, Action::Button { button, pressed })?,
            CommandV2::Scroll { epoch, x, y, unit } => {
                self.agent_act(peer, epoch, Action::Scroll(Scroll { x, y, unit }))?;
            }
            CommandV2::Key {
                epoch,
                code,
                pressed,
            } => self.agent_act(peer, epoch, Action::Key { code, pressed })?,
            CommandV2::Text { epoch, text } => self.agent_act(peer, epoch, Action::Text(text))?,
        }
        Ok(Some(json!({}).into()))
    }
}

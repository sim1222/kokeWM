// SPDX-License-Identifier: GPL-3.0-or-later
//! The commands of a screen grant, and the replies that wait for a frame or a change.
//! Whatever is about to be told is authorized again at that moment.
use std::time::Duration;

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use koke_time::Clock;
use serde::Deserialize;
use serde_json::{Value, json};

use super::refusal::Refusal;
use super::waits::{Reason, Until, Wait};
use super::wire::reply;
use super::{AccessKind, Grant, State, deadline};
use crate::app::agent_observe::{Observation, ObserveError, Observed, ViewChange, Viewer};
use crate::app::agent_transport::{AgentReply, REPLY_LIMIT};

const QUIET: std::ops::RangeInclusive<u64> = 200..=5_000;
const LONGEST_WAIT_MS: u64 = 30_000;
const TITLE_CHARS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Subject {
    Grant,
    Change,
    Quiet,
}

impl State {
    fn agent_viewed(&mut self, peer: u64, epoch: u64) -> Result<Grant, Refusal> {
        let grant = self.agent.lease(peer, epoch, AccessKind::Screen)?.clone();
        self.agent_keep_available(&grant)?;
        Ok(grant)
    }

    pub(super) fn agent_look(
        &mut self,
        peer: u64,
        request: u32,
        epoch: u64,
    ) -> Result<Option<Value>, Refusal> {
        let grant = self.agent_viewed(peer, epoch)?;
        if self.agent.waits.observing.contains_key(&grant.id) {
            return Err("busy".into());
        }
        let observed = self.agent_observe(grant.viewer())?;
        self.agent.used(grant.id, self.clock.now());
        match observed {
            Observed::Ready(seen) => Ok(Some(self.agent_describe(&grant, &seen))),
            Observed::Pending => {
                self.agent.waits.observing.insert(grant.id, (peer, request));
                Ok(None)
            }
        }
    }

    fn agent_describe(&self, grant: &Grant, seen: &Observation) -> Value {
        let mapping = &seen.mapping;
        let short = |text: &str| text.chars().take(TITLE_CHARS).collect::<String>();
        let mut windows: Vec<Value> = seen
            .windows
            .iter()
            .map(|w| {
                let r = &w.rect;
                json!({"window":w.window,"app_id":short(&w.app_id),"title":short(&w.title),
                       "rect":[r.left(),r.top(),r.width(),r.height()]})
            })
            .collect();
        // Clients choose their titles: many long ones must not cost the agent its connection.
        let mut room = REPLY_LIMIT / 2;
        let fitting = windows.iter().position(|w| {
            let size = w.to_string().len();
            let full = size > room;
            room = room.saturating_sub(size);
            full
        });
        let omitted = fitting.map_or(0, |n| windows.split_off(n).len());
        json!({"observation":seen.id,"revision":seen.revision,
            "target":self.agent_target(grant.scope),
            "image":{"format":"png","width":mapping.image_size.0,"height":mapping.image_size.1,
                     "bytes":seen.bytes},
            "mapping":{"scale_120":mapping.scale.wire(),
                "origin_px":[mapping.origin_px.0,mapping.origin_px.1],
                "logical_size":[mapping.logical_size.0,mapping.logical_size.1]},
            "windows":windows,"windows_omitted":omitted})
    }

    /// The views `peer` may mean by an observation's ID: the one of `epoch`, or all it has.
    fn agent_viewers(&mut self, peer: u64, epoch: Option<u64>) -> Result<Vec<Viewer>, Refusal> {
        Ok(match epoch {
            Some(epoch) => vec![self.agent_viewed(peer, epoch)?.viewer()],
            None => self.agent.views_of(peer).map(Grant::viewer).collect(),
        })
    }

    pub(super) fn agent_read_image(
        &mut self,
        peer: u64,
        epoch: Option<u64>,
        observation: &str,
        offset: u64,
    ) -> Result<Value, Refusal> {
        let mut refusal = Refusal::from("inactive grant");
        for viewer in self.agent_viewers(peer, epoch)? {
            match self.agent_image_read(viewer, observation, offset) {
                Ok(chunk) => {
                    self.agent.used(viewer.grant, self.clock.now());
                    return Ok(json!({"data":BASE64_STANDARD.encode(chunk.data),
                                     "next":chunk.next}));
                }
                // Only the view that holds the image can find fault with the offset.
                Err(e) if e.code() == "invalid_request" => return Err(e.into()),
                Err(e) => refusal = e.into(),
            }
        }
        Err(refusal)
    }

    /// The reply that hands over the file of `observation`'s image. The client is authorized
    /// this once for all of it.
    pub(super) fn agent_image_fd_reply(
        &mut self,
        peer: u64,
        epoch: Option<u64>,
        observation: &str,
    ) -> Result<AgentReply, Refusal> {
        let mut refusal = Refusal::from("inactive grant");
        for viewer in self.agent_viewers(peer, epoch)? {
            match self.agent_image_fd(viewer, observation) {
                Ok((fd, bytes)) => {
                    self.agent.used(viewer.grant, self.clock.now());
                    return Ok(AgentReply {
                        body: json!({"bytes":bytes,"fd":true}),
                        fd: Some(fd),
                    });
                }
                // Only the view that holds the image can be past its limit.
                Err(e @ ObserveError::Limit) => return Err(e.into()),
                Err(e) => refusal = e.into(),
            }
        }
        Err(refusal)
    }

    /// Where input goes for the pixel `at` of `observation`. Seeing and controlling are
    /// separate grants, so the connection needs both for exactly this target.
    pub(super) fn agent_seen_point(
        &mut self,
        input: &Grant,
        observation: &str,
        at: (f64, f64),
        require_revision: bool,
    ) -> Result<(f64, f64), Refusal> {
        let viewer = self
            .agent
            .views_of(input.peer)
            .find(|g| g.scope == input.scope)
            .ok_or("access not granted")?
            .viewer();
        let point = self.agent_observed_point(viewer, observation, at, require_revision)?;
        Ok((point.x(), point.y()))
    }

    /// What a wait with these arguments is for.
    pub(super) fn agent_wait_until(
        &mut self,
        peer: u64,
        subject: Subject,
        epoch: Option<u64>,
        since: Option<u64>,
        quiet_ms: Option<u64>,
    ) -> Result<Until, Refusal> {
        if quiet_ms.is_some() != (subject == Subject::Quiet)
            || epoch.is_some() == (subject == Subject::Grant)
            || (since.is_some() && subject == Subject::Quiet)
        {
            return Err("arguments do not fit the wait".into());
        }
        let Some(epoch) = epoch else {
            let own = self.agent.peers.get(&peer).ok_or("unknown peer")?;
            return Ok(Until::Grant {
                since: since.unwrap_or(own.revision),
            });
        };
        let grant = self.agent_viewed(peer, epoch)?;
        if let Some(ms) = quiet_ms {
            if !QUIET.contains(&ms) {
                return Err("quiet_ms out of range".into());
            }
            return Ok(Until::Quiet {
                grant: grant.id,
                still: Duration::from_millis(ms),
            });
        }
        let since = match since {
            Some(since) => since,
            None => self.agent_view_change(grant.viewer())?.revision,
        };
        Ok(Until::Change {
            grant: grant.id,
            since,
        })
    }

    pub(super) fn agent_wait(
        &mut self,
        peer: u64,
        request: u32,
        until: Until,
        timeout_ms: Option<u64>,
    ) -> Result<Option<Value>, Refusal> {
        let timeout = timeout_ms.unwrap_or(LONGEST_WAIT_MS);
        if timeout > LONGEST_WAIT_MS {
            return Err("timeout_ms out of range".into());
        }
        if self.agent.waits.waiting.contains_key(&peer) {
            return Err("busy".into());
        }
        let now = self.clock.now();
        let wait = Wait {
            request,
            until,
            started: now,
            deadline: deadline(now, Duration::from_millis(timeout)),
        };
        if let Until::Change { grant, .. } | Until::Quiet { grant, .. } = until {
            self.agent.used(grant, now);
        }
        let over = self.agent_wait_over(peer, &wait);
        if over.is_none() {
            self.agent.waits.waiting.insert(peer, wait);
        }
        Ok(over)
    }

    /// The fields of `wait`'s reply once it is over.
    fn agent_wait_over(&mut self, peer: u64, wait: &Wait) -> Option<Value> {
        let now = self.clock.now();
        let change = match wait.until {
            Until::Grant { .. } => self.agent.peers.get(&peer).map(|p| ViewChange {
                revision: p.revision,
                at: now,
            }),
            Until::Change { grant, .. } | Until::Quiet { grant, .. } => {
                let viewer = self.agent.active.get(&grant).map(|l| l.grant.viewer());
                viewer.and_then(|v| self.agent_view_change(v).ok())
            }
        };
        let reason: Reason = wait.over(change, now)?;
        if reason != Reason::Ended
            && let Until::Change { grant, .. } | Until::Quiet { grant, .. } = wait.until
        {
            self.agent.used(grant, now);
        }
        Some(json!({"reason":reason.name(),"revision":change.map(|c| c.revision)}))
    }

    /// Capture can settle before the next timer tick. Recheck grants before sending replies.
    pub(in crate::app) fn agent_settle_waits(&mut self) {
        if !self.agent.waits.is_idle() {
            self.agent_tick();
        }
    }

    /// Replies to the observations that settled and the waits that are over.
    pub(super) fn agent_follow_waits(&mut self) {
        if self.agent.waits.is_idle() {
            return;
        }
        let settled = self.agent_observations_settled();
        for (id, (peer, request)) in std::mem::take(&mut self.agent.waits.observing) {
            let grant = self.agent.active.get(&id).map(|l| l.grant.clone());
            let outcome = match grant {
                None => Err("inactive grant".into()),
                Some(grant) if settled.contains(&id) => match self.agent_observe(grant.viewer()) {
                    Ok(Observed::Ready(seen)) => Ok(self.agent_describe(&grant, &seen)),
                    Ok(Observed::Pending) => {
                        self.agent.waits.observing.insert(id, (peer, request));
                        continue;
                    }
                    Err(e) => Err(e.into()),
                },
                Some(_) => {
                    self.agent.waits.observing.insert(id, (peer, request));
                    continue;
                }
            };
            self.agent
                .waits
                .reply(peer, Some(id), reply(request, outcome));
        }
        for (peer, wait) in std::mem::take(&mut self.agent.waits.waiting) {
            match self.agent_wait_over(peer, &wait) {
                Some(fields) => {
                    let reply = reply(wait.request, Ok(fields));
                    self.agent.waits.reply(peer, None, reply);
                }
                None => {
                    self.agent.waits.waiting.insert(peer, wait);
                }
            }
        }
    }
}

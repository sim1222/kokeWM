// SPDX-License-Identifier: GPL-3.0-or-later
//! One prompt reserves either one grant or an input and a view together.
use super::{Access, Bid, Grant, Terms};

#[derive(Debug, Clone)]
pub(super) struct Request {
    pub(super) primary: Grant,
    screen: Option<Grant>,
}

impl Request {
    pub(super) fn new(
        last: u64,
        pid: u32,
        bid: Bid,
        terms: Terms,
        joint: bool,
    ) -> Result<Self, &'static str> {
        if joint && (bid.sole || bid.access == Access::Screen) {
            return Err("unsupported recipient");
        }
        let mut primary = Grant {
            id: last.checked_add(1).ok_or("grant limit")?,
            peer: bid.peer,
            label: String::new(),
            scope: bid.scope,
            access: bid.access,
            fallback: false,
            epoch: epoch()?,
            sole: bid.sole,
            terms,
            pair: None,
        };
        primary.set_access(bid.access, pid);
        let screen = if joint {
            let mut view = Grant {
                id: primary.id.checked_add(1).ok_or("grant limit")?,
                epoch: epoch()?,
                pair: Some(primary.id),
                ..primary.clone()
            };
            if view.epoch == primary.epoch {
                return Err("cannot create grant");
            }
            view.set_access(Access::Screen, pid);
            primary.pair = Some(view.id);
            Some(view)
        } else {
            None
        };
        Ok(Self { primary, screen })
    }

    pub(super) fn grants(&self) -> impl Iterator<Item = &Grant> {
        std::iter::once(&self.primary).chain(&self.screen)
    }

    pub(super) fn into_grants(self) -> impl Iterator<Item = Grant> {
        std::iter::once(self.primary).chain(self.screen)
    }
}

// Commands can be queued before consent. Keep epochs unpredictable and exact in JSON.
fn epoch() -> Result<u64, &'static str> {
    let mut bytes = [0; 8];
    if rustix::rand::getrandom(&mut bytes, rustix::rand::GetRandomFlags::empty()) != Ok(bytes.len())
    {
        return Err("cannot create grant");
    }
    Ok(u64::from_ne_bytes(bytes) >> 11)
}

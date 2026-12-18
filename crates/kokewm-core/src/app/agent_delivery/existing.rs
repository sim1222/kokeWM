// SPDX-License-Identifier: GPL-3.0-or-later
//! Deliver through one client's already-bound devices, without lending the
//! compositor's focus, modifiers, grabs or user action history.
mod keyboard;
mod pointer;

use super::{Action, Delivery, Position, Scope, State, WindowId, target::Target, valid_delta};
use keyboard::Keyboard;
use pointer::Pointer;
use smithay::reexports::wayland_server::{
    Resource, backend::ClientId, protocol::wl_surface::WlSurface,
};

pub(super) struct Existing {
    scope: Scope,
    client: Option<ClientId>,
    keyboard: Keyboard,
    pointer: Pointer,
    position: Option<Position>,
    clicked: Option<(WindowId, WlSurface)>,
}

impl State {
    fn existing_client(&self, scope: Scope) -> Result<Option<ClientId>, &'static str> {
        match scope {
            Scope::Desktop => Ok(None),
            Scope::Window(id) => self
                .agent_root(id)
                .and_then(|s| s.client())
                .map(|c| Some(c.id()))
                .ok_or("target gone"),
        }
    }

    pub(in crate::app) fn agent_existing_available(&self, peer: u64, scope: Scope) -> Delivery {
        if let Some(client) = self.existing_client(scope)?
            && self.agent_seats.existing.iter().any(|(&other, route)| {
                peer != other && route.scope != scope && route.client.as_ref() == Some(&client)
            })
        {
            return Err("existing seat already delegated for this client");
        }
        Ok(())
    }

    pub(in crate::app) fn agent_prepare_existing(&mut self, peer: u64, scope: Scope) -> Delivery {
        if self.session_locked() {
            return Err("locked");
        }
        self.agent_existing_available(peer, scope)?;
        let client = self.existing_client(scope)?;
        if self
            .agent_seats
            .existing
            .iter()
            .any(|(&other, route)| other != peer && client.as_ref().is_none_or(|id| route.owns(id)))
        {
            return Err("existing seat already delegated");
        }
        self.agent_release(peer);
        self.agent_seats.existing.insert(
            peer,
            Existing {
                scope,
                client,
                keyboard: Keyboard::default(),
                pointer: Pointer::default(),
                position: None,
                clicked: None,
            },
        );
        Ok(())
    }

    // A sibling window may receive ordinary input. End both streams before
    // Smithay sends enter on the same wl_keyboard or wl_pointer resources.
    pub(in crate::app) fn agent_before_user_enter(&mut self, surface: &WlSurface) {
        if self.agent_seats.existing.is_empty() {
            return;
        }
        let Some(client) = surface.client() else {
            return;
        };
        for route in self.agent_seats.existing.values_mut() {
            if route.owns(&client.id()) {
                route.clear();
            }
        }
    }

    pub(in crate::app) fn agent_uses_client(&self, client: &ClientId) -> bool {
        self.agent_seats
            .existing
            .values()
            .any(|route| route.owns(client))
    }
}

impl Existing {
    fn owns(&self, client: &ClientId) -> bool {
        self.client.as_ref().is_none_or(|id| id == client)
    }

    pub(super) fn keymap_changed(&mut self, state: &mut State) {
        if self.keyboard.keymap_changed(state).is_err() {
            self.keyboard.clear();
        }
    }

    pub(super) fn clear(&mut self) {
        self.keyboard.clear();
        self.pointer.clear();
        self.position = None;
        self.clicked = None;
    }

    pub(super) fn ready(&self, state: &State, window: WindowId) -> bool {
        if matches!(self.scope, Scope::Window(id) if id != window) {
            return false;
        }
        state
            .agent_root(window)
            .is_some_and(|surface| self.bound(state, &surface))
    }

    fn bound(&self, state: &State, surface: &WlSurface) -> bool {
        let Some(client) = surface.client() else {
            return false;
        };
        self.owns(&client.id())
            && state
                .seat
                .keyboard
                .client_keyboards(&client)
                .next()
                .is_some()
            && state.seat.pointer.client_pointers(&client).next().is_some()
    }

    fn check(&mut self, state: &State, surface: &WlSurface) -> Delivery {
        if [
            state.seat.pointer.current_focus(),
            state.agent_pending_pointer(),
            state.seat.keyboard.current_focus(),
        ]
        .into_iter()
        .flatten()
        .any(|focus| focus.client() == surface.client())
        {
            self.clear();
            return Err("user is operating this client");
        }
        if !self.bound(state, surface) {
            return Err("existing devices not bound");
        }
        Ok(())
    }

    fn target(&mut self, state: &State) -> Result<Target, &'static str> {
        let hit = state.agent_pointer_target(self.scope, self.position, self.pointer.held())?;
        self.check(state, &hit.surface)?;
        Ok(hit)
    }

    fn keyboard_target(&mut self, state: &State) -> Result<(WindowId, WlSurface), &'static str> {
        let (id, surface) = if let Some(held) = self.keyboard.held() {
            held
        } else {
            match self.scope {
                Scope::Window(id) => {
                    state.windows.shown_at(id).ok_or("window not shown")?;
                    (id, state.agent_root(id).ok_or("ineligible target")?)
                }
                Scope::Desktop => {
                    if let Some((id, surface)) = &self.clicked {
                        state
                            .agent_surface(*id, surface)
                            .ok_or("clicked target unavailable")?;
                        (*id, surface.clone())
                    } else {
                        let hit = self.target(state)?;
                        (hit.id, crate::app::windows::root_surface(&hit.surface))
                    }
                }
            }
        };
        self.check(state, &surface)?;
        Ok((id, surface))
    }

    pub(super) fn deliver(&mut self, state: &mut State, scope: Scope, action: Action) -> Delivery {
        if self.scope != scope {
            return Err("wrong scope");
        }
        for (id, surface) in [self.pointer.held(), self.keyboard.held()]
            .into_iter()
            .flatten()
        {
            if state.agent_surface(id, &surface).is_none() {
                self.clear();
                return Err("held target unavailable");
            }
            self.check(state, &surface)?;
        }
        match action {
            Action::Move { x, y } => {
                if !valid_delta(x, y) {
                    return Err("invalid coordinates");
                }
                let position = Position::new(x, y);
                let held = self.pointer.held();
                let hit = match state.agent_pointer_target(self.scope, Some(position), held.clone())
                {
                    Ok(hit) => hit,
                    Err(error) => {
                        if held.is_none() {
                            self.pointer.clear();
                            self.position = None;
                        }
                        return Err(error);
                    }
                };
                self.check(state, &hit.surface)?;
                self.pointer.motion(state, &hit)?;
                self.position = Some(position);
                Ok(())
            }
            Action::Button { button, pressed } => {
                let hit = self.target(state)?;
                self.pointer.button(state, &hit, button, pressed)?;
                if pressed && self.scope == Scope::Desktop {
                    let root = crate::app::windows::root_surface(&hit.surface);
                    if self.keyboard.held().is_none()
                        && self.clicked.as_ref().is_none_or(|(_, s)| *s != root)
                    {
                        self.keyboard.clear();
                    }
                    self.clicked = Some((hit.id, root));
                }
                Ok(())
            }
            Action::Scroll { x, y } => {
                if !valid_delta(x, y) || (x == 0. && y == 0.) {
                    return Err("invalid scroll");
                }
                let hit = self.target(state)?;
                self.pointer.scroll(state, &hit, x, y)
            }
            Action::Key { code, pressed } => {
                let (id, surface) = self.keyboard_target(state)?;
                if pressed
                    && self
                        .clicked
                        .as_ref()
                        .is_some_and(|(_, root)| *root != surface)
                {
                    return Err("release keys on the previous target first");
                }
                self.keyboard.key(state, id, &surface, code, pressed)
            }
            Action::Text(text) => {
                let (id, surface) = self.keyboard_target(state)?;
                self.keyboard.text(state, id, &surface, text)
            }
        }
    }
}

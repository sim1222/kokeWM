// SPDX-License-Identifier: GPL-3.0-or-later
//! The input method's glue (m2-plan 3.3, 4.8): the seat's `ime::Relay` between the text
//! inputs of the clients (`protocols::text_input_v3`) and the one input method
//! (`protocols::input_method_v2`), told where the keyboard is, and the events it names sent;
//! the input method's keyboard grab (`grab`) and its popup surfaces (`popup`); the virtual
//! keyboards (`virtual_keyboard`).
//!
//! The text inputs follow the surface that has the keyboard, whatever holds it (a window,
//! a popup's grab, a panel; `app::seat` tells every change), except while the screen is
//! locked: the relay is then told that nothing has the focus, so that no input method sees
//! the lock screen's text or keys (m2-plan 3.7). The lock's start and end move the keyboard
//! (`app::lock`), and with it the text inputs.
//!
//! The input method is a client's that holds the input method's privilege
//! (`ClientCaps::INPUT_METHOD`). A second one while it lives is told it is unavailable, and
//! its grabs and popups are ignored. When the input method goes, so do its grab and its
//! popups, whether its client destroyed them or not.
//!
//! The census counts the text inputs, the input methods, the seat's input method's grab
//! and popups, and the virtual keyboards while kokeWM holds them (`app.ime.*`).

mod grab;
#[cfg(all(test, feature = "testkit"))]
mod held_key_tests;
mod popup;
#[cfg(all(test, feature = "testkit"))]
mod tests;
mod virtual_keyboard;

use std::collections::HashMap;

use koke_resource::census::Tracked;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};

use super::State;
use super::census_keys::{IME_INPUT_METHODS, IME_TEXT_INPUTS};
use super::client::ClientCaps;
use crate::ime::relay::{
    Focused, InputMethodEvent, InputMethodId, InputMethodRequest, PopupAnchor, Relay, RelayAction,
    RelayActions, RelayEvent, TextInputId, TextInputRequest,
};
use crate::protocols::input_method_v2::{
    self, InputMethod, InputMethodHandler, InputPopup, InputPopupId, KeyboardGrab, KeyboardGrabId,
};
use crate::protocols::text_input_v3::{self, TextInput, TextInputHandler};

/// Where the relay's events for an input method go: the input-method-v2 shell's object.
pub(crate) trait InputMethodSink {
    /// Sends `event` to the input method. This may run inside Smithay's change of the
    /// keyboard focus (`SeatHandler::focus_changed`), which holds the keyboard: it must not
    /// use the seat's keyboard.
    fn send(&self, event: &InputMethodEvent);
}

impl InputMethodSink for InputMethod {
    fn send(&self, event: &InputMethodEvent) {
        InputMethod::send(self, event);
    }
}

/// The relay, the text inputs and the input methods it speaks to, the input method's
/// keyboard grab and its popups, and the virtual keyboards.
pub(super) struct Ime {
    relay: Relay<ClientId, WlSurface>,
    text_inputs: HashMap<TextInputId, (TextInput, Tracked)>,
    /// The live input methods: the seat's one, and any that is told it is unavailable.
    input_methods: HashMap<InputMethodId, (Box<dyn InputMethodSink>, Tracked)>,
    /// Where the input method's popups show, if they do.
    popup: Option<PopupAnchor<WlSurface>>,
    grab: grab::ImeGrab,
    popups: popup::InputPopups,
    virtual_keyboards: virtual_keyboard::VirtualKeyboards,
}

impl Ime {
    /// Creates the `zwp_text_input_manager_v3` global on `display`, the
    /// `zwp_input_method_manager_v2` global for the clients that hold the input method's
    /// privilege, and the `zwp_virtual_keyboard_manager_v1` global for those that hold the
    /// virtual keyboard's.
    pub(super) fn new(display: &DisplayHandle) -> Self {
        // The globals live as long as the display.
        let _text_inputs = text_input_v3::create_global::<State>(display);
        let _input_methods = input_method_v2::create_global::<State>(
            display,
            ClientCaps::filter(ClientCaps::INPUT_METHOD),
        );
        let _virtual_keyboards = crate::protocols::virtual_keyboard::create_global::<State>(
            display,
            ClientCaps::filter(ClientCaps::VIRTUAL_KEYBOARD),
        );
        Self {
            relay: Relay::default(),
            text_inputs: HashMap::new(),
            input_methods: HashMap::new(),
            popup: None,
            grab: grab::ImeGrab::default(),
            popups: popup::InputPopups::default(),
            virtual_keyboards: virtual_keyboard::VirtualKeyboards::default(),
        }
    }

    /// Sends what the relay's `actions` say.
    fn carry_out(&mut self, actions: RelayActions<WlSurface>) {
        for action in actions {
            match action {
                RelayAction::TextInput { id, event } => {
                    if let Some((text_input, _)) = self.text_inputs.get(&id) {
                        text_input.send(&event);
                    }
                }
                RelayAction::InputMethod { id, event } => {
                    if event == InputMethodEvent::Activate {
                        tracing::debug!("activating the input method");
                    }
                    if let Some((input_method, _)) = self.input_methods.get(&id) {
                        input_method.send(&event);
                    }
                }
                RelayAction::Popup(anchor) => self.popup = anchor,
                RelayAction::Refused { from, error } => {
                    tracing::debug!(?from, %error, "refused the text of a request");
                }
            }
        }
    }

    /// Whether `id` is the seat's input method (not one that is unavailable).
    fn is_seats(&self, id: InputMethodId) -> bool {
        self.relay.input_method() == Some(id)
    }
}

impl State {
    /// Tells the text inputs that `surface` has the keyboard now (none: no surface has
    /// it). While the screen is locked, nothing has the focus for them.
    pub(super) fn text_input_focus(&mut self, surface: Option<&WlSurface>) {
        let focus = surface
            .filter(|_| !self.session_locked() && !self.agent_desktop())
            .filter(|surface| {
                let root = super::windows::root_surface(surface);
                self.window_of(&root)
                    .or_else(|| self.popup_window_of(&root))
                    .is_none_or(|id| !self.agent_blocked(id))
            })
            .and_then(|surface| {
                Some(Focused {
                    client: surface.client()?.id(),
                    surface: surface.clone(),
                })
            });
        self.relay_ime(RelayEvent::Focus(focus));
    }

    /// An input method appeared: `sink` gets its events.
    pub(crate) fn input_method_created(
        &mut self,
        id: InputMethodId,
        sink: Box<dyn InputMethodSink>,
    ) {
        // Before the relay: a second input method is told it is unavailable.
        let tracked = self.census.track(IME_INPUT_METHODS);
        self.ime.input_methods.insert(id, (sink, tracked));
        self.relay_ime(RelayEvent::InputMethodCreated(id));
    }

    /// Where the input method's popups show, if they do: by the cursor rectangle of the
    /// text input it is active for.
    pub(super) fn input_method_popup(&self) -> Option<&PopupAnchor<WlSurface>> {
        self.ime.popup.as_ref()
    }

    /// How many text inputs the state knows.
    #[cfg(test)]
    pub(super) fn text_inputs_known(&self) -> usize {
        self.ime.text_inputs.len()
    }

    /// Passes `event` to the relay, sends what it says, and follows what it changed: the
    /// grab's hold on the keys and the popups' places. An input method about to hear it is
    /// deactivated has its grab's keys released there first (`grab`).
    fn relay_ime(&mut self, event: RelayEvent<ClientId, WlSurface>) {
        let actions = self.ime.relay.handle(event);
        if deactivates(&actions) {
            self.release_grab_keys();
        }
        self.ime.carry_out(actions);
        self.follow_grab(None);
        self.place_input_popups();
    }
}

/// Whether `actions` deactivate the input method (whether or not they activate it again).
fn deactivates(actions: &[RelayAction<WlSurface>]) -> bool {
    actions.iter().any(|action| {
        matches!(
            action,
            RelayAction::InputMethod {
                event: InputMethodEvent::Deactivate,
                ..
            }
        )
    })
}

impl TextInputHandler for State {
    fn new_text_input(&mut self, text_input: TextInput) {
        let id = text_input.id();
        let client = text_input.client().clone();
        let tracked = self.census.track(IME_TEXT_INPUTS);
        self.ime.text_inputs.insert(id, (text_input, tracked));
        self.relay_ime(RelayEvent::TextInputCreated { id, client });
    }

    fn text_input_request(&mut self, id: TextInputId, request: TextInputRequest) {
        self.relay_ime(RelayEvent::TextInput { id, request });
        self.settle_pointer();
    }

    fn text_input_gone(&mut self, id: TextInputId) {
        self.ime.text_inputs.remove(&id);
        self.relay_ime(RelayEvent::TextInputDestroyed(id));
        self.settle_pointer();
    }
}

impl InputMethodHandler for State {
    fn new_input_method(&mut self, input_method: InputMethod) {
        let id = input_method.id();
        self.input_method_created(id, Box::new(input_method));
    }

    fn input_method_request(&mut self, id: InputMethodId, request: InputMethodRequest) {
        self.relay_ime(RelayEvent::InputMethod { id, request });
        self.settle_pointer();
    }

    fn input_method_gone(&mut self, id: InputMethodId) {
        self.ime.input_methods.remove(&id);
        self.forget_grab_of(id);
        self.forget_input_popups_of(id);
        self.relay_ime(RelayEvent::InputMethodDestroyed(id));
        self.settle_pointer();
    }

    fn new_keyboard_grab(&mut self, input_method: InputMethodId, grab: KeyboardGrab) {
        if self.ime.is_seats(input_method) {
            self.start_grab(input_method, grab);
        }
    }

    fn keyboard_grab_gone(&mut self, id: KeyboardGrabId) {
        self.end_grab(id);
    }

    fn new_input_popup(&mut self, input_method: InputMethodId, popup: InputPopup) {
        if self.ime.is_seats(input_method) {
            self.add_input_popup(input_method, popup);
        }
        self.settle_pointer();
    }

    fn input_popup_gone(&mut self, id: InputPopupId) {
        self.remove_input_popup(id);
        self.settle_pointer();
    }
}

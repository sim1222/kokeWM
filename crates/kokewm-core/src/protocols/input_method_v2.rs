// SPDX-License-Identifier: GPL-3.0-or-later
//! input-method-v2 as kokeWM serves it (m2-plan 3.3, 4.8): Smithay's puts the keyboard grab
//! in Smithay's one grab slot and relays to its own text inputs, while kokeWM's grab is the
//! key router's stage 4 and its relay `ime::relay`. This module only speaks the protocol: it
//! hands each input method, its requests (their text checked by `ime::text`), its keyboard
//! grabs and its popup surfaces to the handler, and sends what the handler says through
//! them.
//!
//! The global is for the clients a filter lets see it (the privileged input method); an
//! input method's popup surface gets the [`INPUT_POPUP_ROLE`], which the same surface may
//! take again for a later popup (fcitx5 makes each of its popups on one surface).

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use smithay::input::keyboard::{Keycode, KeymapFile, SerializedMods};
use smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::server::{
    zwp_input_method_keyboard_grab_v2::{self, ZwpInputMethodKeyboardGrabV2},
    zwp_input_method_manager_v2::{self, ZwpInputMethodManagerV2},
    zwp_input_method_v2::{self, ZwpInputMethodV2},
    zwp_input_popup_surface_v2::{self, ZwpInputPopupSurfaceV2},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_keyboard::{KeyState, KeymapFormat};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::utils::Serial;
use smithay::wayland::compositor;
use smithay::wayland::{Dispatch2, GlobalDispatch2};
use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{
    ChangeCause as WireChangeCause, ContentHint, ContentPurpose,
};

use crate::ime::relay::{ChangeCause, InputMethodEvent, InputMethodId, InputMethodRequest};
use crate::ime::text::{Preedit, Text};

/// The version of the global.
const VERSION: u32 = 1;

/// The role of an input method's popup surface.
pub(crate) const INPUT_POPUP_ROLE: &str = "zwp_input_popup_surface_v2";

/// Identifies one keyboard grab while it exists (never reused).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct KeyboardGrabId(u64);

/// Identifies one popup surface of an input method while it exists (never reused).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct InputPopupId(u64);

/// An input method a client created.
#[derive(Clone, Debug)]
pub(crate) struct InputMethod {
    id: InputMethodId,
    resource: ZwpInputMethodV2,
}

impl InputMethod {
    pub(crate) fn id(&self) -> InputMethodId {
        self.id
    }

    /// Sends `event`.
    pub(crate) fn send(&self, event: &InputMethodEvent) {
        let resource = &self.resource;
        match event {
            InputMethodEvent::Activate => resource.activate(),
            InputMethodEvent::Deactivate => resource.deactivate(),
            InputMethodEvent::SurroundingText(surrounding) => resource.surrounding_text(
                surrounding.text().to_owned(),
                surrounding.cursor(),
                surrounding.anchor(),
            ),
            InputMethodEvent::TextChangeCause(cause) => {
                resource.text_change_cause(match cause {
                    ChangeCause::InputMethod => WireChangeCause::InputMethod,
                    ChangeCause::Other => WireChangeCause::Other,
                });
            }
            InputMethodEvent::ContentType(content) => resource.content_type(
                ContentHint::from_bits_retain(content.hint),
                ContentPurpose::try_from(content.purpose).unwrap_or(ContentPurpose::Normal),
            ),
            InputMethodEvent::Done => resource.done(),
            InputMethodEvent::Unavailable => resource.unavailable(),
        }
    }
}

/// A keyboard grab an input method asked for (`grab_keyboard`): what it is sent stands for
/// the seat's keyboard.
#[derive(Clone, Debug)]
pub(crate) struct KeyboardGrab {
    id: KeyboardGrabId,
    resource: ZwpInputMethodKeyboardGrabV2,
}

impl KeyboardGrab {
    pub(crate) fn id(&self) -> KeyboardGrabId {
        self.id
    }

    /// Sends `keymap` (as a sealed file where it can).
    pub(crate) fn keymap(&self, keymap: &KeymapFile) -> io::Result<()> {
        keymap.with_fd(true, |fd, size| {
            // A keymap is far smaller than 4 GiB.
            self.resource.keymap(
                KeymapFormat::XkbV1,
                fd,
                u32::try_from(size).unwrap_or(u32::MAX),
            );
        })
    }

    /// Sends the key repeat: `rate` keys a second after `delay` milliseconds.
    pub(crate) fn repeat_info(&self, rate: i32, delay: i32) {
        self.resource.repeat_info(rate, delay);
    }

    /// Sends the modifiers and the layout.
    pub(crate) fn modifiers(&self, serial: Serial, mods: SerializedMods) {
        self.resource.modifiers(
            serial.into(),
            mods.depressed,
            mods.latched,
            mods.locked,
            mods.layout_effective,
        );
    }

    /// Sends key `code` (an xkb keycode), pressed or released at `time` (milliseconds).
    pub(crate) fn key(&self, serial: Serial, time: u32, code: Keycode, pressed: bool) {
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        // xkb keycodes are evdev codes + 8; the wire carries the evdev code.
        self.resource
            .key(serial.into(), time, code.raw().saturating_sub(8), state);
    }
}

/// A popup surface of an input method (`get_input_popup_surface`).
#[derive(Clone, Debug)]
pub(crate) struct InputPopup {
    id: InputPopupId,
    resource: ZwpInputPopupSurfaceV2,
    surface: WlSurface,
}

impl InputPopup {
    pub(crate) fn id(&self) -> InputPopupId {
        self.id
    }

    /// The surface it shows.
    pub(crate) fn surface(&self) -> &WlSurface {
        &self.surface
    }

    /// Tells the input method where the text input's cursor is, in the popup surface's
    /// coordinates.
    pub(crate) fn text_input_rectangle(&self, x: i32, y: i32, width: i32, height: i32) {
        self.resource.text_input_rectangle(x, y, width, height);
    }
}

/// What the compositor does with the input methods clients create.
pub(crate) trait InputMethodHandler: super::UserSeat {
    /// A client created `input_method` on the seat.
    fn new_input_method(&mut self, input_method: InputMethod);

    /// Input method `id` made `request`.
    fn input_method_request(&mut self, id: InputMethodId, request: InputMethodRequest);

    /// Input method `id` is gone (destroyed, or with its client). Its keyboard grabs and
    /// popup surfaces go with it, whether the client has destroyed them yet or not.
    fn input_method_gone(&mut self, id: InputMethodId);

    /// Input method `input_method` grabbed the keyboard with `grab`.
    fn new_keyboard_grab(&mut self, input_method: InputMethodId, grab: KeyboardGrab);

    /// Keyboard grab `id` is released (or gone with its client).
    fn keyboard_grab_gone(&mut self, id: KeyboardGrabId);

    /// Input method `input_method` made `popup` of a surface of its client.
    fn new_input_popup(&mut self, input_method: InputMethodId, popup: InputPopup);

    /// Popup surface `id` is gone (destroyed, or with its client).
    fn input_popup_gone(&mut self, id: InputPopupId);
}

/// Creates the `zwp_input_method_manager_v2` global on `display`, for the clients that
/// `can_view` lets see it.
pub(crate) fn create_global<D>(
    display: &DisplayHandle,
    can_view: impl Fn(&Client) -> bool + Send + Sync + 'static,
) -> GlobalId
where
    D: GlobalDispatch<ZwpInputMethodManagerV2, ManagerGlobal> + 'static,
{
    display.create_global::<D, ZwpInputMethodManagerV2, _>(
        VERSION,
        ManagerGlobal {
            can_view: Box::new(can_view),
            next: Arc::default(),
        },
    )
}

/// The global's data: who may see it, and where the ids of its objects come from.
pub(crate) struct ManagerGlobal {
    can_view: Box<dyn Fn(&Client) -> bool + Send + Sync>,
    next: Arc<AtomicU64>,
}

/// A bound manager's data.
#[derive(Debug)]
pub(crate) struct Manager {
    next: Arc<AtomicU64>,
}

/// An input method's data.
#[derive(Debug)]
pub(crate) struct InputMethodData {
    active: bool,
    id: InputMethodId,
    next: Arc<AtomicU64>,
}

/// A keyboard grab's data.
#[derive(Debug)]
pub(crate) struct KeyboardGrabData {
    id: KeyboardGrabId,
}

/// A popup surface's data.
#[derive(Debug)]
pub(crate) struct InputPopupData {
    id: InputPopupId,
}

impl<D> GlobalDispatch2<ZwpInputMethodManagerV2, D> for ManagerGlobal
where
    D: Dispatch<ZwpInputMethodManagerV2, Manager> + 'static,
{
    fn bind(
        &self,
        _state: &mut D,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpInputMethodManagerV2>,
        data_init: &mut DataInit<'_, D>,
    ) {
        data_init.init(
            resource,
            Manager {
                next: self.next.clone(),
            },
        );
    }

    fn can_view(&self, client: &Client) -> bool {
        (self.can_view)(client)
    }
}

impl<D> Dispatch2<ZwpInputMethodManagerV2, D> for Manager
where
    D: Dispatch<ZwpInputMethodV2, InputMethodData> + InputMethodHandler + 'static,
{
    fn request(
        &self,
        state: &mut D,
        _client: &Client,
        _resource: &ZwpInputMethodManagerV2,
        request: zwp_input_method_manager_v2::Request,
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            zwp_input_method_manager_v2::Request::GetInputMethod { input_method, seat } => {
                let active = state.user_seat(&seat);
                let id = InputMethodId(self.next.fetch_add(1, Ordering::Relaxed));
                let resource = data_init.init(
                    input_method,
                    InputMethodData {
                        active,
                        id,
                        next: self.next.clone(),
                    },
                );
                if active {
                    state.new_input_method(InputMethod { id, resource });
                } else {
                    resource.unavailable();
                }
            }
            zwp_input_method_manager_v2::Request::Destroy => {}
            _ => unreachable!("zwp_input_method_manager_v2 has no other request"),
        }
    }
}

impl<D> Dispatch2<ZwpInputMethodV2, D> for InputMethodData
where
    D: Dispatch<ZwpInputMethodKeyboardGrabV2, KeyboardGrabData>
        + Dispatch<ZwpInputPopupSurfaceV2, InputPopupData>
        + InputMethodHandler
        + 'static,
{
    fn request(
        &self,
        state: &mut D,
        _client: &Client,
        resource: &ZwpInputMethodV2,
        request: zwp_input_method_v2::Request,
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        let request = match request {
            zwp_input_method_v2::Request::CommitString { text } => {
                InputMethodRequest::CommitString(Text::new(text))
            }
            zwp_input_method_v2::Request::SetPreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => InputMethodRequest::SetPreeditString(Preedit::new(text, cursor_begin, cursor_end)),
            zwp_input_method_v2::Request::DeleteSurroundingText {
                before_length,
                after_length,
            } => InputMethodRequest::DeleteSurroundingText {
                before: before_length,
                after: after_length,
            },
            zwp_input_method_v2::Request::Commit { serial } => {
                InputMethodRequest::Commit { serial }
            }
            zwp_input_method_v2::Request::GrabKeyboard { keyboard } => {
                let id = KeyboardGrabId(self.next.fetch_add(1, Ordering::Relaxed));
                let grab = data_init.init(keyboard, KeyboardGrabData { id });
                if self.active {
                    state.new_keyboard_grab(self.id, KeyboardGrab { id, resource: grab });
                }
                return;
            }
            zwp_input_method_v2::Request::GetInputPopupSurface { id, surface } => {
                if !self.active {
                    let key = InputPopupId(self.next.fetch_add(1, Ordering::Relaxed));
                    data_init.init(id, InputPopupData { id: key });
                    return;
                }
                if compositor::give_role(&surface, INPUT_POPUP_ROLE).is_err()
                    && compositor::get_role(&surface) != Some(INPUT_POPUP_ROLE)
                {
                    // The protocol names no error for it.
                    resource.post_error(0u32, "the surface already has another role");
                    return;
                }
                let key = InputPopupId(self.next.fetch_add(1, Ordering::Relaxed));
                let popup = data_init.init(id, InputPopupData { id: key });
                state.new_input_popup(
                    self.id,
                    InputPopup {
                        id: key,
                        resource: popup,
                        surface,
                    },
                );
                return;
            }
            // The input method is gone once the request is handled (`destroyed`).
            zwp_input_method_v2::Request::Destroy => return,
            _ => unreachable!("zwp_input_method_v2 has no other request"),
        };
        if self.active {
            state.input_method_request(self.id, request);
        }
    }

    fn destroyed(&self, state: &mut D, _client: ClientId, _resource: &ZwpInputMethodV2) {
        if self.active {
            state.input_method_gone(self.id);
        }
    }
}

impl<D> Dispatch2<ZwpInputMethodKeyboardGrabV2, D> for KeyboardGrabData
where
    D: InputMethodHandler + 'static,
{
    fn request(
        &self,
        _state: &mut D,
        _client: &Client,
        _resource: &ZwpInputMethodKeyboardGrabV2,
        request: zwp_input_method_keyboard_grab_v2::Request,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            // The grab ends once the request is handled (`destroyed`).
            zwp_input_method_keyboard_grab_v2::Request::Release => {}
            _ => unreachable!("zwp_input_method_keyboard_grab_v2 has no other request"),
        }
    }

    fn destroyed(
        &self,
        state: &mut D,
        _client: ClientId,
        _resource: &ZwpInputMethodKeyboardGrabV2,
    ) {
        state.keyboard_grab_gone(self.id);
    }
}

impl<D> Dispatch2<ZwpInputPopupSurfaceV2, D> for InputPopupData
where
    D: InputMethodHandler + 'static,
{
    fn request(
        &self,
        _state: &mut D,
        _client: &Client,
        _resource: &ZwpInputPopupSurfaceV2,
        request: zwp_input_popup_surface_v2::Request,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            zwp_input_popup_surface_v2::Request::Destroy => {}
            _ => unreachable!("zwp_input_popup_surface_v2 has no other request"),
        }
    }

    fn destroyed(&self, state: &mut D, _client: ClientId, _resource: &ZwpInputPopupSurfaceV2) {
        state.input_popup_gone(self.id);
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! text-input-v3, advertised at version 1, as kokeWM serves it (m2-plan 3.3, 4.8): Smithay's
//! would relay to its own input method, and kokeWM's relay is `ime::relay`. This module
//! only speaks the protocol: it hands each text input and its requests (their text checked
//! by `ime::text`) to the handler, and sends a text input the events the relay names
//! ([`TextInput::send`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
};
use smithay::wayland::{Dispatch2, GlobalDispatch2};
use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_manager_v3::{
    self, ZwpTextInputManagerV3,
};
use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{self, ZwpTextInputV3};

use crate::ime::relay::{ChangeCause, ContentType, TextInputEvent, TextInputId, TextInputRequest};
use crate::ime::text::SurroundingText;

/// The version of the global: version 2's actions, language and input panel are not
/// served.
const VERSION: u32 = 1;

/// A text input a client created.
#[derive(Clone, Debug)]
pub(crate) struct TextInput {
    id: TextInputId,
    client: ClientId,
    resource: ZwpTextInputV3,
}

impl TextInput {
    pub(crate) fn id(&self) -> TextInputId {
        self.id
    }

    /// The client that created it.
    pub(crate) fn client(&self) -> &ClientId {
        &self.client
    }

    /// Sends `event`. The surface of an `enter` or `leave` must be of this text input's
    /// client: one of another client's is not sent (the protocol cannot name it).
    pub(crate) fn send(&self, event: &TextInputEvent<WlSurface>) {
        let resource = &self.resource;
        match event {
            TextInputEvent::Enter(surface) => {
                if self.owns(surface) {
                    resource.enter(surface);
                }
            }
            TextInputEvent::Leave(surface) => {
                if self.owns(surface) {
                    resource.leave(surface);
                }
            }
            TextInputEvent::PreeditString(preedit) => resource.preedit_string(
                (!preedit.is_empty()).then(|| preedit.text().to_owned()),
                preedit.cursor_begin(),
                preedit.cursor_end(),
            ),
            TextInputEvent::CommitString(text) => {
                resource.commit_string(Some(text.as_str().to_owned()));
            }
            TextInputEvent::DeleteSurroundingText { before, after } => {
                resource.delete_surrounding_text(*before, *after);
            }
            TextInputEvent::Done { serial } => resource.done(*serial),
        }
    }

    fn owns(&self, surface: &WlSurface) -> bool {
        surface.id().same_client_as(&self.resource.id())
    }
}

/// What the compositor does with the text inputs clients create.
pub(crate) trait TextInputHandler: super::UserSeat {
    /// A client created `text_input` on the seat.
    fn new_text_input(&mut self, text_input: TextInput);

    /// Text input `id` made `request`.
    fn text_input_request(&mut self, id: TextInputId, request: TextInputRequest);

    /// Text input `id` is gone (destroyed, or with its client).
    fn text_input_gone(&mut self, id: TextInputId);
}

/// Creates the `zwp_text_input_manager_v3` global on `display`, for every client.
pub(crate) fn create_global<D>(display: &DisplayHandle) -> GlobalId
where
    D: GlobalDispatch<ZwpTextInputManagerV3, ManagerGlobal> + 'static,
{
    display.create_global::<D, ZwpTextInputManagerV3, _>(VERSION, ManagerGlobal::default())
}

/// The global's data: where the ids of the text inputs come from.
#[derive(Debug, Default)]
pub(crate) struct ManagerGlobal {
    next: Arc<AtomicU64>,
}

/// A bound manager's data.
#[derive(Debug)]
pub(crate) struct Manager {
    next: Arc<AtomicU64>,
}

/// A text input's data.
#[derive(Debug)]
pub(crate) struct TextInputData {
    active: bool,
    id: TextInputId,
}

impl<D> GlobalDispatch2<ZwpTextInputManagerV3, D> for ManagerGlobal
where
    D: Dispatch<ZwpTextInputManagerV3, Manager> + 'static,
{
    fn bind(
        &self,
        _state: &mut D,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpTextInputManagerV3>,
        data_init: &mut DataInit<'_, D>,
    ) {
        data_init.init(
            resource,
            Manager {
                next: self.next.clone(),
            },
        );
    }
}

impl<D> Dispatch2<ZwpTextInputManagerV3, D> for Manager
where
    D: Dispatch<ZwpTextInputV3, TextInputData> + TextInputHandler + 'static,
{
    fn request(
        &self,
        state: &mut D,
        client: &Client,
        _resource: &ZwpTextInputManagerV3,
        request: zwp_text_input_manager_v3::Request,
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            zwp_text_input_manager_v3::Request::GetTextInput { id, seat } => {
                let active = state.user_seat(&seat);
                let key = TextInputId(self.next.fetch_add(1, Ordering::Relaxed));
                let resource = data_init.init(id, TextInputData { id: key, active });
                if !active {
                    return;
                }
                state.new_text_input(TextInput {
                    id: key,
                    client: client.id(),
                    resource,
                });
            }
            zwp_text_input_manager_v3::Request::Destroy => {}
            _ => unreachable!("zwp_text_input_manager_v3 has no other request"),
        }
    }
}

impl<D> Dispatch2<ZwpTextInputV3, D> for TextInputData
where
    D: TextInputHandler + 'static,
{
    fn request(
        &self,
        state: &mut D,
        _client: &Client,
        _resource: &ZwpTextInputV3,
        request: zwp_text_input_v3::Request,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        if !self.active {
            return;
        }
        let request = match request {
            zwp_text_input_v3::Request::Enable => TextInputRequest::Enable,
            zwp_text_input_v3::Request::Disable => TextInputRequest::Disable,
            zwp_text_input_v3::Request::SetSurroundingText {
                text,
                cursor,
                anchor,
            } => TextInputRequest::SetSurroundingText(SurroundingText::new(text, cursor, anchor)),
            zwp_text_input_v3::Request::SetTextChangeCause { cause } => {
                TextInputRequest::SetTextChangeCause(match cause {
                    WEnum::Value(zwp_text_input_v3::ChangeCause::InputMethod) => {
                        ChangeCause::InputMethod
                    }
                    _ => ChangeCause::Other,
                })
            }
            zwp_text_input_v3::Request::SetContentType { hint, purpose } => {
                TextInputRequest::SetContentType(ContentType {
                    hint: u32::from(hint),
                    purpose: u32::from(purpose),
                })
            }
            zwp_text_input_v3::Request::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => TextInputRequest::SetCursorRectangle {
                x,
                y,
                width,
                height,
            },
            zwp_text_input_v3::Request::Commit => TextInputRequest::Commit,
            // The text input is gone once the request is handled (`destroyed`).
            zwp_text_input_v3::Request::Destroy => return,
            // Version 2's requests do not reach a version 1 object.
            _ => return,
        };
        state.text_input_request(self.id, request);
    }

    fn destroyed(&self, state: &mut D, _client: ClientId, _resource: &ZwpTextInputV3) {
        if self.active {
            state.text_input_gone(self.id);
        }
    }
}

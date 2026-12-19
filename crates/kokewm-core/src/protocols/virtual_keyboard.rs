// SPDX-License-Identifier: GPL-3.0-or-later
//! virtual-keyboard-unstable-v1 as kokeWM serves it (m2-plan 3.4, 4.8): Smithay's applies a
//! virtual keyboard's keymap and sends its keys straight to the focused client, past the
//! keyboard's filter, its grabs and its pressed keys, while kokeWM's go through the input
//! path. This module only speaks the protocol: it hands each virtual keyboard, the text of
//! its keymaps and its keys (as xkb keycodes) to the handler. Its modifiers are not handed
//! on: kokeWM reads a virtual keyboard's keys with the seat keyboard's state, and the input
//! method's are a copy of what its grab was sent (m2-plan 14.4).
//!
//! The global is for the clients a filter lets see it. A key or modifiers before a keymap
//! are the protocol's `no_keymap` error.

use std::fs::File;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use smithay::input::keyboard::Keycode;
use smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::{
    zwp_virtual_keyboard_manager_v1::{self, ZwpVirtualKeyboardManagerV1},
    zwp_virtual_keyboard_v1::{self, ZwpVirtualKeyboardV1},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_keyboard::KeymapFormat;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::wayland::{Dispatch2, GlobalDispatch2};

/// The version of the global.
const VERSION: u32 = 1;

/// The largest keymap read (a full xkb keymap is about 40 KiB).
const MAX_KEYMAP: usize = 1 << 20;

/// The difference between an xkb keycode and the evdev code the wire carries.
const XKB_KEYCODE_OFFSET: u32 = 8;

/// Identifies one virtual keyboard while it exists (never reused).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct VirtualKeyboardId(u64);

impl VirtualKeyboardId {
    /// The number, as a key source names the virtual keyboard (`input::KeySource`).
    pub(crate) fn raw(self) -> u64 {
        self.0
    }
}

/// What the compositor does with the virtual keyboards clients create.
pub(crate) trait VirtualKeyboardHandler: super::UserSeat {
    /// `client` created virtual keyboard `id` on the seat.
    fn new_virtual_keyboard(&mut self, id: VirtualKeyboardId, client: &Client);

    /// Virtual keyboard `id` gave its keymap: its text (without a terminating NUL), or None
    /// if it is not an xkb keymap that can be read.
    fn virtual_keyboard_keymap(&mut self, id: VirtualKeyboardId, keymap: Option<String>);

    /// Virtual keyboard `id` pressed or released key `code` (an xkb keycode).
    fn virtual_keyboard_key(&mut self, id: VirtualKeyboardId, code: Keycode, pressed: bool);

    /// Virtual keyboard `id` is gone (destroyed, or with its client).
    fn virtual_keyboard_gone(&mut self, id: VirtualKeyboardId);
}

/// Creates the `zwp_virtual_keyboard_manager_v1` global on `display`, for the clients that
/// `can_view` lets see it.
pub(crate) fn create_global<D>(
    display: &DisplayHandle,
    can_view: impl Fn(&Client) -> bool + Send + Sync + 'static,
) -> GlobalId
where
    D: GlobalDispatch<ZwpVirtualKeyboardManagerV1, ManagerGlobal> + 'static,
{
    display.create_global::<D, ZwpVirtualKeyboardManagerV1, _>(
        VERSION,
        ManagerGlobal {
            can_view: Box::new(can_view),
            next: Arc::default(),
        },
    )
}

/// The global's data: who may see it, and where the ids of the virtual keyboards come from.
pub(crate) struct ManagerGlobal {
    can_view: Box<dyn Fn(&Client) -> bool + Send + Sync>,
    next: Arc<AtomicU64>,
}

/// A bound manager's data.
#[derive(Debug)]
pub(crate) struct Manager {
    next: Arc<AtomicU64>,
}

/// A virtual keyboard's data.
#[derive(Debug)]
pub(crate) struct VirtualKeyboardData {
    active: bool,
    id: VirtualKeyboardId,
    /// It gave a keymap (its keys are an error before).
    has_keymap: AtomicBool,
}

impl<D> GlobalDispatch2<ZwpVirtualKeyboardManagerV1, D> for ManagerGlobal
where
    D: Dispatch<ZwpVirtualKeyboardManagerV1, Manager> + 'static,
{
    fn bind(
        &self,
        _state: &mut D,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpVirtualKeyboardManagerV1>,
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

impl<D> Dispatch2<ZwpVirtualKeyboardManagerV1, D> for Manager
where
    D: Dispatch<ZwpVirtualKeyboardV1, VirtualKeyboardData> + VirtualKeyboardHandler + 'static,
{
    fn request(
        &self,
        state: &mut D,
        client: &Client,
        _resource: &ZwpVirtualKeyboardManagerV1,
        request: zwp_virtual_keyboard_manager_v1::Request,
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            zwp_virtual_keyboard_manager_v1::Request::CreateVirtualKeyboard { id, seat } => {
                let active = state.user_seat(&seat);
                let key = VirtualKeyboardId(self.next.fetch_add(1, Ordering::Relaxed));
                data_init.init(
                    id,
                    VirtualKeyboardData {
                        active,
                        id: key,
                        has_keymap: AtomicBool::new(false),
                    },
                );
                if active {
                    state.new_virtual_keyboard(key, client);
                }
            }
            _ => unreachable!("zwp_virtual_keyboard_manager_v1 has no other request"),
        }
    }
}

impl<D> Dispatch2<ZwpVirtualKeyboardV1, D> for VirtualKeyboardData
where
    D: VirtualKeyboardHandler + 'static,
{
    fn request(
        &self,
        state: &mut D,
        _client: &Client,
        resource: &ZwpVirtualKeyboardV1,
        request: zwp_virtual_keyboard_v1::Request,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        if !self.active {
            return;
        }
        match request {
            zwp_virtual_keyboard_v1::Request::Keymap { format, fd, size } => {
                self.has_keymap.store(true, Ordering::Relaxed);
                state.virtual_keyboard_keymap(self.id, read_keymap(format, fd, size));
            }
            zwp_virtual_keyboard_v1::Request::Key {
                key,
                state: key_state,
                ..
            } => {
                if !self.keymap_given(resource) {
                    return;
                }
                // The wire carries wl_keyboard's key_state: 0 released, 1 pressed.
                let pressed = match key_state {
                    0 => false,
                    1 => true,
                    _ => return,
                };
                let code = Keycode::new(key.saturating_add(XKB_KEYCODE_OFFSET));
                state.virtual_keyboard_key(self.id, code, pressed);
            }
            zwp_virtual_keyboard_v1::Request::Modifiers { .. } => {
                self.keymap_given(resource);
            }
            // The virtual keyboard is gone once the request is handled (`destroyed`).
            zwp_virtual_keyboard_v1::Request::Destroy => {}
            _ => unreachable!("zwp_virtual_keyboard_v1 has no other request"),
        }
    }

    fn destroyed(&self, state: &mut D, _client: ClientId, _resource: &ZwpVirtualKeyboardV1) {
        if self.active {
            state.virtual_keyboard_gone(self.id);
        }
    }
}

impl VirtualKeyboardData {
    /// Whether the virtual keyboard gave a keymap; if not, `resource` is sent the error.
    fn keymap_given(&self, resource: &ZwpVirtualKeyboardV1) -> bool {
        let given = self.has_keymap.load(Ordering::Relaxed);
        if !given {
            resource.post_error(
                zwp_virtual_keyboard_v1::Error::NoKeymap,
                "a key or modifiers before a keymap",
            );
        }
        given
    }
}

/// The text of a keymap a client handed over in `fd`, if it is an xkb keymap that can be
/// read (from the start of the file, without blocking: `pread` refuses a pipe).
fn read_keymap(format: u32, fd: OwnedFd, size: u32) -> Option<String> {
    if format != u32::from(KeymapFormat::XkbV1) {
        return None;
    }
    let size = usize::try_from(size)
        .ok()
        .filter(|&size| size <= MAX_KEYMAP)?;
    let mut bytes = vec![0; size];
    File::from(fd).read_exact_at(&mut bytes, 0).ok()?;
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    String::from_utf8(bytes).ok()
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! kokeWM's own implementations of Wayland protocols (m2-plan 4.6), for those Smithay does
//! not serve in a way kokeWM can use. Each speaks its protocol and hands what clients ask to
//! a handler trait the app implements; none refers to another. `protocol_xml` is the tests'
//! reader of the protocols' XML copies and belongs to none (ADR-030 decision 2), and
//! `no_memory` ends a client with wl_display's `no_memory` error for any of them and for the
//! app (judgment-log 135).

pub(crate) mod color_management;
pub(crate) mod color_representation;
pub(crate) mod foreign_toplevel;
pub(crate) mod idle_notify;
pub(crate) mod input_method_v2;
pub(crate) mod no_memory;
pub(crate) mod output_management;
pub(crate) mod output_power;
#[cfg(test)]
pub(crate) mod protocol_xml;
pub(crate) mod tearing_control;
pub(crate) mod text_input_v3;
pub(crate) mod virtual_keyboard;
pub(crate) mod workspace;
pub(crate) mod xdg_foreign;

/// Whether a seat may use protocols associated with the user's devices.
pub(crate) trait UserSeat {
    fn user_seat(
        &self,
        seat: &smithay::reexports::wayland_server::protocol::wl_seat::WlSeat,
    ) -> bool;
}

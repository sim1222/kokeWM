// SPDX-License-Identifier: GPL-3.0-or-later
//! The user seat has one keyboard and one pointer, added when the state is made and never removed
//! (m2-plan 3.8: the keyboard comes before any input method's global, and Smithay's input
//! method panics on a seat without one). The keyboard reads keys with kokeWM's own xkb
//! keymap (the configuration's `[input.keyboard]`), whatever the device's or the nested
//! host's keymap.
//!
//! The keyboard goes to what `app::focus::effective` decides (m2-plan 3.15): while the
//! screen is locked, a lock surface or nothing (`app::lock`); else a layer surface that
//! takes it exclusively, else one the user gave it to (`app::layers`), else the window the
//! policy focused, unless a popup grab of theirs takes it (`app::popups`). The policy's
//! window is shown as activated either way (what the policy focuses while the screen is
//! locked, at the unlock). The clipboard (wl_data_device) offers its selection to
//! the client with the keyboard, and so does the primary selection when the configuration
//! offers it (off by default, m2-plan decision 4; `app::globals::selection`). The text inputs
//! follow the surface with the keyboard, whatever holds it (`app::ime`).

use koke_geom::{GlobalLogical, Point};
use smithay::input::keyboard::{KeyboardHandle, LedState, XkbConfig};
use smithay::input::pointer::{CursorImageStatus, PointerHandle};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::selection::data_device::set_data_device_focus;
use smithay::wayland::selection::primary_selection::set_primary_focus;

use super::State;
use super::focus::{FocusTarget, PopupGrabFocus, effective};
use crate::config::KeyboardConfig;
use crate::geom_bridge::global_point_f64_from_smithay;
use crate::input::device::Leds;
use crate::input::repeat::RepeatInfo;
use crate::wm::WindowId;

/// The name of the user's seat.
const SEAT_NAME: &str = "seat0";

/// The keyboard layout cannot be compiled.
#[derive(Debug, thiserror::Error)]
#[error("the keyboard layout cannot be compiled")]
pub(crate) struct KeymapError;

/// The seat and its devices.
pub(super) struct AppSeat {
    state: SeatState<State>,
    pub(super) seat: Seat<State>,
    pub(super) keyboard: KeyboardHandle<State>,
    pub(super) pointer: PointerHandle<State>,
    /// The window shown as activated.
    activated: Option<WindowId>,
    /// The lock LEDs of the keyboard's state.
    leds: Leds,
}

impl AppSeat {
    /// The seat on `display`, with its keyboard (xkbcommon's default keymap) and pointer.
    pub(super) fn new(display: &DisplayHandle) -> Self {
        let mut state = SeatState::new();
        let mut seat = state.new_wl_seat(display, SEAT_NAME);
        let (delay, rate) = repeat_args(RepeatInfo::default());
        let keyboard = seat
            .add_keyboard(XkbConfig::default(), delay, rate)
            .or_else(|e| {
                tracing::warn!(%e, "xkbcommon's default keymap cannot be compiled; using us");
                seat.add_keyboard(us_layout(), delay, rate)
            })
            .expect("xkeyboard-config has the us layout");
        let pointer = seat.add_pointer();
        Self {
            state,
            seat,
            keyboard,
            pointer,
            activated: None,
            leds: Leds::default(),
        }
    }
}

impl State {
    /// Reads keys with the keymap of `settings` from now on, and repeats them as it says.
    /// A layout that does not compile leaves the keymap as it is (the default one at the
    /// start, the last good one on a reload; m2-plan 3.8), with a WARN. Every client with
    /// the keyboard is sent the repeat, and the keymap if it differs; the xkb state (the
    /// locked modifiers) starts again. So is the input method's keyboard grab (`app::ime`).
    pub(crate) fn set_xkb(&mut self, settings: &KeyboardConfig) -> Result<(), KeymapError> {
        let keyboard = self.seat.keyboard.clone();
        let (delay, rate) = repeat_args(settings.repeat);
        keyboard.change_repeat_info(rate, delay);
        self.input.set_repeat(settings.repeat);
        let applied = keyboard.set_xkb_config(self, settings.xkb());
        if applied.is_ok() {
            self.agent_keymap_changed();
        }
        self.grab_keyboard_configured(settings, applied.is_ok());
        applied.map_err(|e| {
            tracing::warn!(
                %e,
                rules = settings.rules,
                model = settings.model,
                layout = settings.layout,
                variant = settings.variant,
                options = settings.options,
                "the keyboard layout cannot be compiled; keeping the keymap"
            );
            KeymapError
        })
    }

    /// What holds the keyboard now (see `app::focus::effective`).
    pub(super) fn keyboard_owner(&self) -> Option<FocusTarget<WlSurface>> {
        self.keyboard_owner_with(self.popup_grab_focus().as_ref())
    }

    /// What would hold the keyboard with `grab` as the popup grab.
    pub(super) fn keyboard_owner_with(
        &self,
        grab: Option<&PopupGrabFocus<WlSurface>>,
    ) -> Option<FocusTarget<WlSurface>> {
        if self.agent_desktop() && !self.session_locked() {
            return None;
        }
        effective::<WlSurface>(
            &self.lock_focus(),
            self.mode_owns_keyboard(),
            &self.exclusive_layers(),
            grab,
            self.layer_focus().as_ref(),
            self.windows.focus().filter(|&id| !self.agent_blocked(id)),
        )
    }

    /// The lock LEDs the keyboards show: those of the keyboard's state (Caps Lock, Num
    /// Lock, Scroll Lock), which the TTY's devices light (`app::tty::input`).
    pub(crate) fn keyboard_leds(&self) -> Leds {
        self.seat.leds
    }

    /// Where the pointer is on the desktop.
    pub(super) fn pointer_location(&self) -> Point<f64, GlobalLogical> {
        global_point_f64_from_smithay(self.seat.pointer.current_location())
    }

    /// Gives the keyboard to what holds it now (a popup's grab that no longer holds ends
    /// first), and shows the policy's window as activated (while the screen is unlocked:
    /// what the policy focuses while it is locked shows at the unlock).
    pub(super) fn follow_focus(&mut self) {
        self.settle_popup_grab();
        let surface = self
            .keyboard_owner()
            .and_then(|owner| self.surface_of(&owner));
        let keyboard = self.seat.keyboard.clone();
        if keyboard.current_focus() != surface {
            if let Some(next) = &surface {
                self.agent_before_user_enter(next);
            }
            let cleared = surface.is_none();
            keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
            if cleared {
                // Smithay tells `focus_changed` of a new focus only: the clipboard would
                // keep the client that had it.
                set_data_device_focus(&self.display, &self.seat.seat, None);
                set_primary_focus(&self.display, &self.seat.seat, None);
            }
        }
        if !self.session_locked() {
            self.show_activated(self.windows.focus());
        }
        let focused = keyboard.current_focus();
        self.text_input_focus(focused.as_ref());
    }

    /// The surface that gets the keys of `owner`.
    fn surface_of(&self, owner: &FocusTarget<WlSurface>) -> Option<WlSurface> {
        match owner {
            FocusTarget::Window(id) => self
                .windows
                .get(*id)?
                .window()
                .toplevel()
                .map(|toplevel| toplevel.wl_surface().clone()),
            FocusTarget::Popup(surface)
            | FocusTarget::Layer(surface)
            | FocusTarget::Lock(surface)
            | FocusTarget::ImePopup(surface) => Some(surface.clone()),
        }
    }

    /// Shows `window` as the activated one (xdg's `activated` state) instead of the one
    /// shown before.
    fn show_activated(&mut self, window: Option<WindowId>) {
        let before = std::mem::replace(&mut self.seat.activated, window);
        if before == window {
            return;
        }
        // kokeWM's decorations show the activated window.
        self.redraw_scene();
        for (id, active) in [(before, false), (window, true)] {
            let Some(record) = id.and_then(|id| self.windows.get(id)) else {
                continue;
            };
            record.window().set_activated(active);
            if let Some(toplevel) = record.window().toplevel()
                && toplevel.is_initial_configure_sent()
            {
                toplevel.send_pending_configure();
            }
        }
    }
}

impl crate::protocols::UserSeat for State {
    fn user_seat(
        &self,
        seat: &smithay::reexports::wayland_server::protocol::wl_seat::WlSeat,
    ) -> bool {
        self.seat.seat.owns(seat)
    }
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat.state
    }

    /// The client with the keyboard is offered the clipboard's and the primary selection,
    /// and its text inputs follow the keyboard.
    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        if seat != &self.seat.seat {
            return;
        }
        let client = focused.and_then(Resource::client);
        set_data_device_focus(&self.display, seat, client.clone());
        set_primary_focus(&self.display, seat, client);
        self.text_input_focus(focused);
    }

    /// The client under the pointer asked for a cursor (`app::cursor`).
    fn cursor_image(&mut self, seat: &Seat<Self>, image: CursorImageStatus) {
        if seat == &self.seat.seat {
            self.cursor_requested(image);
        }
    }

    /// The keyboard's lock state changed (a lock key, a new keymap): the keyboards' LEDs
    /// follow (an LED the keymap does not have is out).
    fn led_state_changed(&mut self, seat: &Seat<Self>, leds: LedState) {
        if seat != &self.seat.seat {
            return;
        }
        self.seat.leds = Leds {
            caps: leds.caps.unwrap_or(false),
            num: leds.num.unwrap_or(false),
            scroll: leds.scroll.unwrap_or(false),
        };
    }
}

/// The us layout (with xkbcommon's default rules), for when xkbcommon's default keymap
/// does not compile.
pub(crate) fn us_layout() -> XkbConfig<'static> {
    XkbConfig {
        rules: "",
        model: "pc105",
        layout: "us",
        variant: "",
        options: None,
    }
}

/// `info` as Smithay's keyboard takes it: the delay in milliseconds and the rate in Hz.
pub(crate) fn repeat_args(info: RepeatInfo) -> (i32, i32) {
    let RepeatInfo { delay, rate_hz } = info;
    (
        i32::try_from(delay.as_millis()).unwrap_or(i32::MAX),
        i32::try_from(rate_hz).unwrap_or(i32::MAX),
    )
}

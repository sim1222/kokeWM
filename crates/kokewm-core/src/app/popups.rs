// SPDX-License-Identifier: GPL-3.0-or-later
//! xdg popups (m2-plan 3.18, 3.3): Smithay's `PopupManager` tracks them; kokeWM places them
//! and holds their grab. A popup is of a window, or of a layer surface (`app::layers`: the
//! client makes it without a parent and gives it to the layer surface).
//!
//! - A popup goes where its positioner says, flipped, slid or resized as the positioner
//!   allows to stay in the usable area of the output its anchor is on (else of the nearest
//!   output); a layer surface's popup stays on its layer surface's output (all of it). A
//!   nested popup is positioned in its parent popup's coordinates. A reposition request
//!   (xdg_popup v3) places it again, and so does a move of its window or a change of the
//!   outputs if its positioner is reactive.
//! - A window draws and hits its popups in front of itself, and their surfaces are on the
//!   outputs they overlap (`app::windows`): Smithay's `Window` finds them through the
//!   manager. A layer surface does the same with its own (`app::layers`).
//! - A grab needs the serial of one of the latest input events its client got (a button
//!   press, a key's press or release; `app::client::got_user_action`, B6-04), with no time
//!   limit: fast clicks and Qt's drop menus grab on a press long released. Without one, the
//!   popup is dismissed.
//! - A grab holds while it holds the keyboard (`app::focus::effective`): a window's while
//!   the window has the policy's focus, a layer surface's unless another layer surface
//!   takes the keyboard exclusively. The pointer gets Smithay's popup pointer grab, the
//!   keyboard's focus goes to the popup, then the keyboard gets Smithay's popup keyboard
//!   grab. The grab ends, and the keyboard goes back to what holds it then, when the client
//!   closes its grabbing popups or unmaps one with a null buffer (kokeWM notes at each
//!   commit whether a popup has a buffer: Smithay's grab sees only whether it lives; HOVER#2
//!   of chapter 151; as a destroy does, an unmapped top popup takes only its own grab away,
//!   the menu below it keeps the chain's, while an unmapped popup below the top ends the
//!   chain: ELH-R2 of its CP2 review), when a press lands where no surface of the client is
//!   (Smithay's pointer grab dismisses them), or when the grab no longer holds the keyboard
//!   or its window (or layer surface) is no longer shown or another grab takes the pointer
//!   (kokeWM dismisses them). kokeWM settles the grab whenever the focus is followed and
//!   after each press, not at the next key: the keys an input method takes never reach
//!   Smithay's keyboard grab (m2-plan 3.3).
//! - The popups of a window (or layer surface) that unmaps or goes are dismissed
//!   (`popup_done`).
//! - A popup whose parents come back to it (xdg_surface.get_popup takes any xdg_surface as
//!   the parent: the popup's own, or that of a popup below it) ends its client with
//!   `xdg_wm_base.invalid_popup_parent`, before it is tracked: Smithay's walks up a popup's
//!   parents would never end (W6C-1). A popup whose chain of popups (it and its parents up
//!   to the first that is no popup) is longer than `MAX_DEPTH` (64, the depth of subsurface
//!   trees) ends its client with `wl_display.error(no_memory)` (J-11347): Smithay walks a
//!   chain by recursion, so a chain long enough would use up the stack. A popup joins a
//!   tree under its parent's node only when the parent is in it, so the chain counted as
//!   each popup is made bounds Smithay's walks; one longer than the limit is ended as too
//!   deep even if it would come back further up.
//! - A positioner that would put its popup (or the anchor point) outside 32-bit coordinates
//!   ends its client with `xdg_wm_base.invalid_positioner` at `get_popup` or `reposition`,
//!   in Smithay (patch 22, SHOT-A#1): its sums overflowed, and the session build keeps
//!   overflow checks. Smithay computes the placement in 64-bit coordinates.

use std::collections::HashSet;
use std::sync::PoisonError;

use koke_geom::{GlobalLogical, Point, Rect};
use koke_resource::census::Tracked;
use koke_time::Clock;
use smithay::backend::input::InputTime;
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::desktop::{
    PopupGrab, PopupKeyboardGrab, PopupKind, PopupManager, PopupPointerGrab, PopupUngrabStrategy,
    find_popup_root_surface, get_popup_toplevel_coords,
};
use smithay::input::Seat;
use smithay::input::pointer::Focus;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_wm_base;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Rectangle, SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::{get_role, with_states};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, XDG_POPUP_ROLE, XdgPopupSurfaceData,
};

use super::State;
use super::census_keys::POPUPS;
use super::client;
use super::compositor::tree_depth::MAX_DEPTH;
use super::focus::{FocusTarget, PopupGrabFocus};
use super::input::micros;
use super::windows::root_surface;
use crate::geom_bridge::global_rect_to_smithay;
use crate::wm::WindowId;

#[cfg(all(test, feature = "testkit"))]
mod chain_tests;
#[cfg(all(test, feature = "testkit"))]
mod cycle_tests;
#[cfg(all(test, feature = "testkit"))]
mod positioner_tests;
#[cfg(all(test, feature = "testkit"))]
mod tests;

/// The popups, their grab and their count in the census.
#[derive(Default)]
pub(super) struct Popups {
    manager: PopupManager,
    /// The grab of the chain of grabbing popups, while it holds.
    grab: Option<HeldGrab>,
    /// Each popup, until its xdg_popup goes.
    tracked: Vec<TrackedPopup>,
}

/// A popup kokeWM tracks: whether it had a buffer at its last commit, and its count in the
/// census.
struct TrackedPopup {
    surface: PopupSurface,
    mapped: bool,
    _census: Tracked,
}

/// A popup grab and what its popups are of (a window, or a layer surface). It is the grab
/// of the chain's first popup: the keyboard's and the pointer's grabs were set with its
/// serial, and it shares the chain (and so its top popup and its end) with the grabs of the
/// popups after it.
struct HeldGrab {
    parent: FocusTarget<WlSurface>,
    grab: PopupGrab<State>,
}

impl State {
    /// Tracks new popup `surface` and places it as `positioner` says; one whose parents come
    /// back to it, or whose chain is too long, ends its client instead.
    pub(super) fn add_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        match popup_chain(surface.wl_surface()) {
            PopupChain::Ends => {}
            PopupChain::ComesBack => {
                self.end_popup_cycle(&surface);
                return;
            }
            PopupChain::TooDeep { depth } => {
                self.end_popup_chain_too_deep(&surface, depth);
                return;
            }
        }
        self.popups.tracked.push(TrackedPopup {
            surface: surface.clone(),
            mapped: false,
            _census: self.census.track(POPUPS),
        });
        if let Err(e) = self
            .popups
            .manager
            .track_popup(PopupKind::Xdg(surface.clone()))
        {
            tracing::debug!(%e, "a popup went before it was tracked");
        }
        self.place_popup(&surface, positioner);
    }

    /// Ends the client of popup `surface`, whose parents come back to it, with
    /// `xdg_wm_base.invalid_popup_parent` on its surface (as Smithay posts that interface's
    /// `not_the_topmost_popup`: kokeWM is not given the client's xdg_wm_base).
    fn end_popup_cycle(&self, surface: &PopupSurface) {
        let surface = surface.wl_surface();
        tracing::warn!(
            pid = %surface
                .client()
                .and_then(|client| client::ClientProcess::pid_of(&client.id(), &self.display))
                .map_or_else(|| "unknown".to_owned(), |pid| pid.to_string()),
            "a client is ended: a popup's parents come back to it"
        );
        surface.post_error(
            xdg_wm_base::Error::InvalidPopupParent,
            "a popup's parents come back to it",
        );
    }

    /// Ends the client of popup `surface`, whose chain of popups is `depth` popups long,
    /// past [`MAX_DEPTH`], with `wl_display.error(no_memory)`, as kokeWM's other bounds that
    /// the protocol does not have end a client.
    fn end_popup_chain_too_deep(&self, surface: &PopupSurface, depth: usize) {
        let Some(client) = surface.wl_surface().client() else {
            return;
        };
        let client = client.id();
        tracing::warn!(
            pid = %client::ClientProcess::pid_of(&client, &self.display)
                .map_or_else(|| "unknown".to_owned(), |pid| pid.to_string()),
            depth,
            limit = MAX_DEPTH,
            "a client is ended: past the depth of popup chains (no_memory)"
        );
        crate::protocols::no_memory::end_client(
            &self.display,
            &client,
            format!("a popup chain too deep: {depth} popups (limit {MAX_DEPTH})"),
        );
    }

    /// Places popup `surface` again as `positioner` says, and tells its client with
    /// `token`.
    pub(super) fn reposition_popup(
        &mut self,
        surface: &PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        self.place_popup(surface, positioner);
        surface.send_repositioned(token);
    }

    /// Places the reactive popups of window `id` again, as their positioners ask when the
    /// window moved or the outputs changed: those whose place changed are configured again.
    pub(super) fn reconstrain_popups(&self, id: WindowId) {
        let Some(root) = self
            .windows
            .get(id)
            .and_then(|record| record.window().toplevel())
            .map(|toplevel| toplevel.wl_surface().clone())
        else {
            return;
        };
        for (popup, _) in PopupManager::popups_for_surface(&root) {
            let PopupKind::Xdg(popup) = popup else {
                continue;
            };
            let positioner = popup.with_pending_state(|state| state.positioner);
            if positioner.reactive && popup.is_initial_configure_sent() {
                self.place_popup(&popup, positioner);
                // Refused to a client before xdg_popup v3.
                let _sent = popup.send_pending_configure();
            }
        }
    }

    /// Follows the applied commit of `surface`, if it is a popup's or one of its
    /// subsurfaces': the initial commit is answered with the initial configure (after the
    /// popup is told the scale its window, or its layer surface, is drawn at), and the
    /// surfaces of the popup's window are told which outputs they are on (those of a layer
    /// surface's popup enter its output).
    pub(super) fn popup_committed(&mut self, surface: &WlSurface) {
        self.popups.manager.commit(surface);
        let Some(PopupKind::Xdg(popup)) = self.popups.manager.find_popup(&root_surface(surface))
        else {
            return;
        };
        if self.popup_unmapped(&popup) && self.in_held_grab(&popup) {
            // Its client unmapped a popup of the grab's chain with a null buffer: its grab
            // goes, as when it destroys it (J-12208). The top popup goes alone (the menu below
            // a hidden submenu keeps the grab: chapter 151's CP2 review, ELH-R2), with any
            // unmapped popup that is then the top; one below the top ends the whole chain.
            if let Some(held) = self.popups.grab.as_mut() {
                let top = !held.grab.has_ended()
                    && held.grab.current_grab().as_ref() == Some(popup.wl_surface());
                if top {
                    // A chain is no longer than `MAX_DEPTH` (see the module documentation).
                    for _ in 0..=MAX_DEPTH {
                        let _top = held.grab.ungrab(PopupUngrabStrategy::Topmost);
                        match held.grab.current_grab() {
                            Some(next) if !held.grab.has_ended() && !has_buffer(&next) => {}
                            _ => break,
                        }
                    }
                } else {
                    let _top = held.grab.ungrab(PopupUngrabStrategy::All);
                }
            }
            self.follow_focus();
        }
        let window = self.popup_window(&PopupKind::Xdg(popup.clone()));
        if window.is_none() {
            self.layer_popup_committed(&popup);
        }
        if !popup.is_initial_configure_sent() {
            // Its first buffer is drawn at the scale its window's are.
            if let Some(id) = window {
                self.tell_window_scale(id);
            }
            // The initial configure is always allowed.
            let _sent = popup.send_configure();
        }
        if let Some(id) = window {
            self.show_on_outputs(id);
        }
    }

    /// Notes whether `popup` has a buffer after its commit: true if it had one at its commit
    /// before and has none now (its client unmapped it with a null buffer).
    fn popup_unmapped(&mut self, popup: &PopupSurface) -> bool {
        let mapped = has_buffer(popup.wl_surface());
        self.popups
            .tracked
            .iter_mut()
            .find(|tracked| tracked.surface == *popup)
            .is_some_and(|tracked| std::mem::replace(&mut tracked.mapped, mapped) && !mapped)
    }

    /// Whether `popup` is of the held grab's chain: its top popup, or one the top popup is
    /// on (the parent of a grabbing popup grabs too, or is no popup: xdg-shell).
    fn in_held_grab(&self, popup: &PopupSurface) -> bool {
        let mut on = self.popup_grab_focus().map(|focus| focus.top);
        // A chain is no longer than `MAX_DEPTH` (see the module documentation).
        for _ in 0..=MAX_DEPTH {
            let Some(surface) = on else {
                return false;
            };
            if surface == *popup.wl_surface() {
                return true;
            }
            on = match self.popups.manager.find_popup(&surface) {
                Some(PopupKind::Xdg(parent)) => parent.get_parent_surface(),
                _ => None,
            };
        }
        false
    }

    /// Places popup `surface` again as its positioner says: it was just given its parent
    /// (a layer surface's popup).
    pub(super) fn place_popup_again(&self, surface: &PopupSurface) {
        let positioner = surface.with_pending_state(|state| state.positioner);
        self.place_popup(surface, positioner);
    }

    /// The popup whose surface `surface` is.
    pub(super) fn popup_of(&self, surface: &WlSurface) -> Option<PopupKind> {
        self.popups.manager.find_popup(surface)
    }

    /// Follows the end of popup `surface`'s xdg_popup: it leaves the census and the
    /// manager, and the keyboard and the pointer go where they go without it.
    pub(super) fn forget_popup(&mut self, surface: &PopupSurface) {
        self.popups
            .tracked
            .retain(|tracked| tracked.surface != *surface);
        self.popups.manager.cleanup();
        self.follow_focus();
        self.refresh_pointer();
        self.redraw_scene();
    }

    /// Gives popup `surface` the grab its client asked for with `serial` on `seat`, if
    /// `serial` numbers one of the latest input events the client got
    /// (`client::got_user_action`; B6-04), the grab would hold the keyboard (its window has
    /// the focus, or it is of a layer surface that no other one keeps the keyboard from) and
    /// nothing else grabs the keyboard or the pointer; else dismisses the popup.
    pub(super) fn grab_popup(&mut self, surface: PopupSurface, seat: &WlSeat, serial: Serial) {
        let kind = PopupKind::Xdg(surface);
        if !client::got_user_action(kind.wl_surface(), serial) {
            tracing::debug!("refusing a popup's grab on a serial its client did not get");
            dismiss(&kind);
            return;
        }
        let ours = Seat::<State>::from_resource(seat).is_some_and(|s| s == self.seat.seat);
        let parent = self.popup_parent(&kind).filter(|parent| {
            let claim = PopupGrabFocus {
                top: kind.wl_surface().clone(),
                parent: parent.clone(),
            };
            ours && self.keyboard_owner_with(Some(&claim)) == Some(FocusTarget::Popup(claim.top))
        });
        let (Some(parent), Ok(root)) = (parent, find_popup_root_surface(&kind)) else {
            dismiss(&kind);
            return;
        };
        self.agent_before_user_enter(kind.wl_surface());
        let mut grab = match self
            .popups
            .manager
            .grab_popup(root, kind, &self.seat.seat, serial)
        {
            Ok(grab) => grab,
            Err(e) => {
                tracing::debug!(%e, "refusing a popup's grab");
                return;
            }
        };
        let keyboard = self.seat.keyboard.clone();
        let pointer = self.seat.pointer.clone();
        let chain = self
            .popups
            .grab
            .as_ref()
            .filter(|held| held.parent == parent)
            .map(|held| held.grab.serial());
        if chain.is_some_and(|s| keyboard.has_grab(s) && pointer.has_grab(s)) {
            // A popup of the chain held: the chain's grabs follow its top popup. Grabbing
            // the pointer again would unset the keyboard's grab (Smithay's popup pointer
            // grab does when it goes) and send the keyboard to the window first.
            keyboard.set_focus(self, grab.current_grab(), serial);
            return;
        }
        let previous = grab.previous_serial().unwrap_or(serial);
        let keyboard_taken =
            keyboard.is_grabbed() && !(keyboard.has_grab(serial) || keyboard.has_grab(previous));
        let pointer_taken =
            pointer.is_grabbed() && !(pointer.has_grab(serial) || pointer.has_grab(previous));
        if keyboard_taken || pointer_taken {
            let _top = grab.ungrab(PopupUngrabStrategy::All);
            return;
        }
        pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        keyboard.set_focus(self, grab.current_grab(), serial);
        keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        self.popups.grab = Some(HeldGrab { parent, grab });
    }

    /// The surface of the popup a grab gives the keyboard to: the top popup of the chain,
    /// while the grab holds.
    pub(super) fn popup_grab_focus(&self) -> Option<PopupGrabFocus<WlSurface>> {
        let held = self.popups.grab.as_ref()?;
        let top = (!held.grab.has_ended())
            .then(|| held.grab.current_grab())
            .flatten()?;
        Some(PopupGrabFocus {
            top,
            parent: held.parent.clone(),
        })
    }

    /// Ends the popup grab if it ended or no longer holds (it no longer holds the keyboard:
    /// its window lost the focus, a layer surface took the keyboard, the screen locked; its
    /// window or layer surface is no longer shown; or another grab took the keyboard or the
    /// pointer): its popups are dismissed, and the keyboard and the pointer let go of them.
    /// The caller gives the keyboard to what holds it next.
    pub(super) fn settle_popup_grab(&mut self) {
        if self.popups.grab.is_none() {
            return;
        }
        self.popups.manager.cleanup();
        let holds = self.popups.grab.as_ref().is_some_and(|held| {
            let serial = held.grab.serial();
            let shown = match &held.parent {
                FocusTarget::Window(id) => self.windows.shown_at(*id).is_some(),
                FocusTarget::Layer(root) => self.layer_shown(root).is_some(),
                _ => false,
            };
            !held.grab.has_ended()
                && shown
                && matches!(self.keyboard_owner(), Some(FocusTarget::Popup(_)))
                && self.seat.keyboard.has_grab(serial)
                && self.seat.pointer.has_grab(serial)
        });
        if holds {
            return;
        }
        let Some(HeldGrab { mut grab, .. }) = self.popups.grab.take() else {
            return;
        };
        if !grab.has_ended() {
            let _top = grab.ungrab(PopupUngrabStrategy::All);
        }
        let pointer = self.seat.pointer.clone();
        if pointer.has_grab(grab.serial()) {
            let time = InputTime::from_micros(micros(self.clock.now()));
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
        }
        let keyboard = self.seat.keyboard.clone();
        if keyboard.has_grab(grab.serial()) {
            keyboard.unset_grab(self);
        }
        self.redraw_scene();
    }

    /// After a press: if it ended the popup grab (Smithay's pointer grab dismissed the
    /// popups), the keyboard goes back.
    pub(super) fn follow_popup_grab(&mut self) {
        if self.popups.grab.is_some() {
            self.follow_focus();
        }
    }

    /// Dismisses the popups of window toplevel `root`, which unmapped or went.
    pub(super) fn dismiss_popups(&mut self, root: &WlSurface) {
        if !root.is_alive() {
            return;
        }
        for (popup, _) in PopupManager::popups_for_surface(root) {
            // Dismissing a popup dismisses its children, which are then no longer there.
            let _gone = PopupManager::dismiss_popup(root, &popup);
        }
        self.redraw_scene();
    }

    /// Puts popup `surface` where `positioner` says, adjusted to stay on its output, for
    /// its next configure.
    ///
    /// `positioner` passed Smithay's check at `get_popup` or `reposition` (its popup is
    /// inside 32-bit coordinates; patch 22), also when it is a stored one placed again.
    /// Smithay places it in 64-bit coordinates and clamps the result into 32-bit ones, as
    /// it does for a target near their edge.
    fn place_popup(&self, surface: &PopupSurface, positioner: PositionerState) {
        let geometry = match self.popup_area(surface, &positioner) {
            Some(area) => positioner.get_unconstrained_geometry(area),
            None => positioner.get_geometry(),
        };
        surface.with_pending_state(|state| {
            state.geometry = geometry;
            state.positioner = positioner;
        });
    }

    /// The usable area of the output popup `surface` is kept on, in its parent's window
    /// geometry coordinates: for a layer surface's popup, the whole of its layer surface's
    /// output. None if it is of no window nor layer surface, or there is no output.
    ///
    /// The positions are summed in f64, or saturating (`get_popup_toplevel_coords`); the
    /// anchor point comes from Smithay, inside 32-bit coordinates (patch 22).
    fn popup_area(
        &self,
        surface: &PopupSurface,
        positioner: &PositionerState,
    ) -> Option<Rectangle<i32, Logical>> {
        let kind = PopupKind::Xdg(surface.clone());
        let (root, areas) = match self.popup_window(&kind) {
            // A decorated window's frame reaches past its geometry, where its popups' origin
            // is.
            Some(id) => (
                self.geometry_corner(self.windows.get(id)?.window(), self.windows.position(id)?),
                self.outputs.iter().map(|(_, entry)| entry.usable).collect(),
            ),
            None => {
                let (output, at) = self.layer_place(&find_popup_root_surface(&kind).ok()?)?;
                (at, vec![self.outputs.get(output)?.frame.logical_rect()])
            }
        };
        // Where the parent's window geometry is: that of the window (or layer surface), plus
        // the positions of the popups between.
        let between = get_popup_toplevel_coords(&kind);
        let parent = Point::new(
            root.x() + f64::from(between.x),
            root.y() + f64::from(between.y),
        );
        let anchor = positioner.get_anchor_point();
        let anchor = Point::new(
            parent.x() + f64::from(anchor.x),
            parent.y() + f64::from(anchor.y),
        );
        let area = output_area(anchor, areas)?;
        Some(area_from(area, parent))
    }

    /// What popup `kind`'s popups are of: its window, or its layer surface.
    fn popup_parent(&self, kind: &PopupKind) -> Option<FocusTarget<WlSurface>> {
        if let Some(id) = self.popup_window(kind) {
            return Some(FocusTarget::Window(id));
        }
        let root = find_popup_root_surface(kind).ok()?;
        self.layer_place(&root)
            .is_some()
            .then_some(FocusTarget::Layer(root))
    }

    /// The window whose popup `surface` is, if it is a popup's.
    pub(super) fn popup_window_of(&self, surface: &WlSurface) -> Option<WindowId> {
        self.popup_window(&self.popups.manager.find_popup(surface)?)
    }

    /// The window popup `kind` is of.
    fn popup_window(&self, kind: &PopupKind) -> Option<WindowId> {
        self.window_of(&find_popup_root_surface(kind).ok()?)
    }
}

/// What the chain of a new popup is: it and its parents up through the popups.
#[derive(Debug, PartialEq, Eq)]
enum PopupChain {
    /// It ends at a surface that is no popup (or at none), within [`MAX_DEPTH`] popups.
    Ends,
    /// It comes back to a surface passed (to the new popup, whose `get_popup` closes a
    /// cycle).
    ComesBack,
    /// It has `depth` popups, past [`MAX_DEPTH`]; the walk stopped there.
    TooDeep { depth: usize },
}

/// The chain of new popup `surface`. The walk does not recurse and stops past
/// [`MAX_DEPTH`] popups.
fn popup_chain(surface: &WlSurface) -> PopupChain {
    let mut passed = HashSet::from([surface.id()]);
    let mut depth = 1;
    let mut at = surface.clone();
    while get_role(&at) == Some(XDG_POPUP_ROLE) {
        let parent = with_states(&at, |states| {
            states
                .data_map
                .get::<XdgPopupSurfaceData>()
                .and_then(|data| {
                    data.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .parent
                        .clone()
                })
        });
        let Some(parent) = parent else {
            return PopupChain::Ends;
        };
        if !passed.insert(parent.id()) {
            return PopupChain::ComesBack;
        }
        if get_role(&parent) == Some(XDG_POPUP_ROLE) {
            depth += 1;
            if depth > MAX_DEPTH {
                return PopupChain::TooDeep { depth };
            }
        }
        at = parent;
    }
    PopupChain::Ends
}

/// Sends `popup_done` to popup `kind` and its children, whose grab is refused.
fn dismiss(kind: &PopupKind) {
    match find_popup_root_surface(kind) {
        Ok(root) => {
            let _gone = PopupManager::dismiss_popup(&root, kind);
        }
        Err(_) => {
            if let PopupKind::Xdg(popup) = kind {
                popup.send_popup_done();
            }
        }
    }
}

/// The area of `areas` a popup anchored at `anchor` stays in: the one that has the anchor,
/// else the nearest one (the first of the nearest).
fn output_area(
    anchor: Point<f64, GlobalLogical>,
    areas: impl IntoIterator<Item = Rect<i32, GlobalLogical>>,
) -> Option<Rect<i32, GlobalLogical>> {
    let distance = |area: &Rect<i32, GlobalLogical>| {
        let area = area.to_f64();
        let dx = (area.left() - anchor.x())
            .max(anchor.x() - area.right())
            .max(0.0);
        let dy = (area.top() - anchor.y())
            .max(anchor.y() - area.bottom())
            .max(0.0);
        dx.hypot(dy)
    };
    let areas: Vec<_> = areas.into_iter().collect();
    areas
        .iter()
        .find(|area| area.to_f64().contains_point(anchor))
        .or_else(|| {
            areas
                .iter()
                .min_by(|a, b| distance(a).total_cmp(&distance(b)))
        })
        .copied()
}

/// `area` in the coordinates whose origin is at `origin` on the desktop: the whole logical
/// pixels inside it (empty, at its top-left corner, if none is).
fn area_from(
    area: Rect<i32, GlobalLogical>,
    origin: Point<f64, GlobalLogical>,
) -> Rectangle<i32, Logical> {
    let area = area.to_f64();
    // A popup's origin can be about 2^31 plus the desktop's extent from the area (on a parent
    // popup at the edge of i32): the casts saturate, an area too far for i32 shrinks to an
    // edge, and the right and bottom edges are kept at or past the left and top ones.
    let left = (area.left() - origin.x()).ceil() as i32;
    let top = (area.top() - origin.y()).ceil() as i32;
    let right = ((area.right() - origin.x()).floor() as i32).max(left);
    let bottom = ((area.bottom() - origin.y()).floor() as i32).max(top);
    let inside: Rect<i32, GlobalLogical> = Rect::from_edges(left, top, right, bottom)
        .unwrap_or_else(|_| Rect::from_edges(left, top, left, top).expect("an empty rectangle"));
    global_rect_to_smithay(inside)
}

/// Whether `surface` has a buffer.
fn has_buffer(surface: &WlSurface) -> bool {
    with_renderer_surface_state(surface, |state| state.buffer().is_some()).unwrap_or(false)
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Intercept the physical controls before the policy queue and the shared seat.

use std::collections::HashSet;

use koke_geom::{GlobalLogical, Point};
use koke_time::Clock;
use smithay::input::keyboard::Keycode;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

use super::{InputState, Origin, State, TOUCH, physical_mods, run, users_own};
use crate::app::agent::{Cue, Decision};
use crate::app::agent_ui::PresentedButton;
use crate::app::focus::Hit;
use crate::input::binding::{Action, ModKey, Mods};
use crate::input::{InputEvent, KeyInput, KeySource, OutputId, emergency};
use crate::wm::ops::WindowMode;
use crate::wm::{Desk, WindowId};

const LEFT: u32 = 0x110;
type Button = (OutputId, u64, Decision);

#[derive(Default)]
pub(super) struct Control {
    #[cfg(test)]
    pub(super) interceptions: usize,
    #[cfg(test)]
    pub(super) bypass_motion_hooks: bool,
    #[cfg(test)]
    pub(super) panel_queries: std::cell::Cell<usize>,
    pub(super) physical: Option<Point<f64, GlobalLogical>>,
    /// The desk of `physical`.
    pub(super) physical_desk: Option<Desk>,
    pub(super) synthetic: bool,
    /// The physical press belongs to the compositor through release, even after reclaim.
    pub(super) moving: Option<WindowId>,
    confirm: Option<Button>,
    reentry: PointerReentry,
    buttons: HashSet<(Option<u64>, u32)>,
    keys: HashSet<(KeySource, Keycode)>,
}

/// A granting action that replaced another button under a resting pointer.
#[derive(Default)]
struct PointerReentry {
    held: Option<PresentedButton>,
}

impl PointerReentry {
    fn presented(&mut self, before: Option<PresentedButton>, after: Option<PresentedButton>) {
        if before.is_some()
            && before != after
            && matches!(after, Some((_, Decision::Allow | Decision::Extend(_), _)))
        {
            self.held = after;
        }
    }
}

impl Control {
    pub(super) fn withhold(&mut self, code: Keycode) {
        self.keys.insert((KeySource::Physical, code));
    }

    pub(super) fn withheld(&self, code: Keycode) -> bool {
        self.keys.contains(&(KeySource::Physical, code))
    }

    /// The user's key `code` went up elsewhere: nothing waits for it here.
    pub(super) fn forget(&mut self, code: Keycode) {
        self.keys.remove(&(KeySource::Physical, code));
    }

    /// Whether the release of a key's press is waited for.
    pub(super) fn withholds_a_key(&self) -> bool {
        self.physical_keys().next().is_some()
    }

    pub(super) fn forget_remote_keys(&mut self) {
        self.keys
            .retain(|(source, _)| !matches!(source, KeySource::Remote(_)));
    }

    fn click(&mut self, pressed: bool, hit: Option<Button>) -> Option<(u64, Decision)> {
        let started = self.confirm.take();
        let (_, revision, decision) = hit?;
        if pressed {
            if matches!(decision, Decision::Take(_) | Decision::TakeAll) {
                return Some((revision, decision));
            }
            self.confirm = hit;
        } else if started == hit {
            return Some((revision, decision));
        }
        None
    }

    /// Whether the controls took the press of `button` by `source`, and wait for its release.
    pub(super) fn captures(&self, source: Option<u64>, button: u32) -> bool {
        self.buttons.contains(&(source, button))
    }

    /// The user's own key took the pointer to `at` on `desk`: their mouse goes on from there.
    pub(super) fn taken_to(&mut self, (at, desk): (Point<f64, GlobalLogical>, Desk)) {
        (self.physical, self.physical_desk) = (Some(at), Some(desk));
        self.synthetic = false;
    }

    pub(super) fn synthetic_motion(&mut self) {
        self.synthetic = true;
        self.confirm = None;
    }

    pub(super) fn physical_keys(&self) -> impl Iterator<Item = Keycode> + '_ {
        self.keys
            .iter()
            .filter_map(|&(source, code)| (source == KeySource::Physical).then_some(code))
    }
}

impl InputState {
    pub(in crate::app) fn control_keyboard_gone(&mut self, id: u64) {
        self.control.keys.retain(|&(source, _)| {
            !matches!(source, KeySource::Remote(k) | KeySource::Auxiliary(k) if k == id)
        });
    }
}

impl State {
    // Smithay can enter this surface on the last button-up without another motion; one that
    // has a tablet's tool gets the pointer when the tool goes.
    pub(in crate::app) fn agent_pending_pointer(&self) -> Option<WlSurface> {
        self.input.tablets.client().cloned().or_else(|| {
            self.input
                .pointer_given
                .clone()
                .filter(|_| self.seat.pointer.is_grabbed())
        })
    }

    pub(crate) fn agent_input_busy(&self) -> bool {
        let input = &self.input;
        !input.held.is_empty()
            || !input.keys.is_empty()
            || !input.buttons.is_empty()
            || !input.button_sources.is_empty()
            || !input.control.keys.is_empty()
            || !input.control.buttons.is_empty()
            || input.router.virtual_keys_down()
            || self.remote_keys_down()
            || input.senders.keys_down()
            || !self.seat.keyboard.pressed_keys().is_empty()
            || self.seat.keyboard.is_grabbed()
            || self.seat.pointer.is_grabbed()
            || self.drag.is_some()
            || self.interactive.is_active()
            || input.gesture.is_some()
            || input.tablets.touches()
            || input.touches.touches()
            || self.mode_owns_keyboard()
            || self.mode_owns_pointer()
    }

    pub(crate) fn agent_input_changed(&mut self) {
        self.input.control.confirm = None;
        if let Some(window) = self.input.control.moving
            && self.agent_desktop()
        {
            self.cancel_interactive(window);
        }
        self.follow_focus();
        self.refresh_pointer();
    }

    pub(in crate::app) fn agent_keys_blocked(&self) -> bool {
        self.agent_controls()
            && !self.session_locked()
            && (self.agent_desktop()
                || (self
                    .windows
                    .focus()
                    .is_some_and(|id| self.agent_blocked(id))
                    && !self.mode_owns_keyboard()
                    && self.keyboard_owner().is_none()))
    }

    pub(super) fn physical_pointer_here(&self) -> bool {
        self.input.pointer_inside
            && !self.input.touches.pointer_rests()
            && !self.input.control.synthetic
            && self.input.control.physical == Some(self.pointer_location())
    }

    pub(in crate::app) fn agent_present_controls(
        &mut self,
        id: OutputId,
        frame: crate::output::FrameId,
    ) -> bool {
        let at = self
            .input
            .control
            .physical
            .filter(|_| self.input.pointer_inside && !self.input.touches.pointer_rests());
        let before = at.and_then(|p| self.agent_presented_button(p));
        let confirms = self.agent_ui.shown(id, frame);
        let after = at.and_then(|p| self.agent_presented_button(p));
        self.input.control.reentry.presented(before, after);
        confirms
    }

    pub(super) fn agent_pointer_motion(&mut self, to: Point<f64, GlobalLogical>) {
        let Some(held) = self.input.control.reentry.held else {
            return;
        };
        if !self.agent_controls()
            || self.agent_presented_button(to) != Some(held)
            || self
                .input
                .control
                .physical
                .and_then(|at| self.agent_presented_button(at))
                != Some(held)
        {
            self.input.control.reentry.held = None;
        }
    }

    fn control_button(&self, touch: bool) -> Option<Button> {
        if !self.physical_pointer_here() || self.session_locked() {
            return None;
        }
        let output = self.pointer_output()?;
        let (revision, decision) = self.agent_button_at(self.pointer_location())?;
        if !touch
            && let Some(held) = self.input.control.reentry.held
            && self.agent_presented_button(self.pointer_location()) == Some(held)
        {
            return None;
        }
        let answers = || {
            revision == self.agent_revision()
                && self.agent_visible(output)
                && self.agent_ui_ready(output)
        };
        let live = match decision {
            // A grant's number is never reused: an older frame can still end it.
            Decision::Take(_) | Decision::TakeAll | Decision::Extend(_) => true,
            Decision::ToggleList => revision == self.agent_revision(),
            Decision::Deny => answers(),
            Decision::Allow => answers() && self.agent_allow_armed(),
        };
        live.then_some((output, revision, decision))
    }

    /// The control the physical pointer is on, and its output.
    pub(in crate::app) fn agent_cued(&self) -> Option<(OutputId, Cue)> {
        let button = self.control_button(false)?;
        let (output, _, decision) = button;
        let pressed = self.input.control.confirm == Some(button);
        Some((output, Cue { decision, pressed }))
    }

    pub(crate) fn agent_cue(&self, output: OutputId) -> Option<Cue> {
        let (on, cue) = self.agent_cued()?;
        (on == output).then_some(cue)
    }

    pub(in crate::app) fn agent_forget_press(&mut self) {
        self.input.control.confirm = None;
    }

    pub(super) fn agent_pointer_checks(&self) -> bool {
        #[cfg(test)]
        if self.input.control.bypass_motion_hooks {
            return false;
        }
        // A previously presented panel can still shield a client after revocation.
        self.input.control.moving.is_some() || self.agent_controls() || self.agent_ui_present()
    }

    pub(super) fn pointer_over_panel(&self, at: Point<f64, GlobalLogical>) -> bool {
        #[cfg(test)]
        {
            let queries = &self.input.control.panel_queries;
            queries.set(queries.get() + 1);
        }
        self.agent_panel_at(at)
    }

    pub(super) fn pointer_blocked(&self) -> bool {
        if self.input.control.moving.is_some() {
            return true;
        }
        if !self.agent_pointer_checks() || self.session_locked() {
            return false;
        }
        if !self.agent_controls() {
            return self.pointer_over_panel(self.pointer_location());
        }
        let at = self.pointer_location();
        self.agent_desktop()
            || self.pointer_over_panel(at)
            || (!self.mode_owns_pointer() && matches!(self.hit(at), Some(Hit::Cover)))
    }

    fn movable_delegated_window(&self) -> Option<WindowId> {
        if !self.physical_pointer_here()
            || self.agent_desktop()
            || self.session_locked()
            || self.mode_owns_pointer()
            || self.seat.pointer.is_grabbed()
            || self.pointer_constrained()
            || self.input.gesture.is_some()
            || self.drag.is_some()
            || self.interactive.is_active()
            || !self.input.buttons.is_empty()
            || !self.input.button_sources.is_empty()
            || self
                .input
                .control
                .buttons
                .iter()
                .any(|&(source, _)| users_own(source))
            || self.input_waits()
            || !self.input.held.is_empty()
        {
            return None;
        }
        let hit = self.scene_hit(self.pointer_desk(), self.pointer_location())?;
        let id = super::pointer::window_of(hit)?;
        (self.agent_blocked(id)
            && matches!(
                self.windows.mode(id),
                Some(WindowMode::Normal | WindowMode::Maximized)
            ))
        .then_some(id)
    }

    pub(super) fn delegated_handle(&self) -> Option<WindowId> {
        let badge = self.agent_badge_at(self.pointer_location())?;
        self.movable_delegated_window().filter(|&id| id == badge)
    }

    fn delegated_move_target(&mut self) -> Option<WindowId> {
        let at = self.pointer_location();
        if self.pointer_over_panel(at) {
            return self.delegated_handle();
        }
        let id = self.movable_delegated_window()?;
        // A focused delegated window withholds even Mod from the shared keyboard.
        let down: Vec<_> = self
            .input
            .physical_keys()
            .chain(self.input.control.physical_keys())
            .collect();
        let key = self.config_bindings().table.mod_key();
        let expected = Mods {
            logo: key == ModKey::Super,
            alt: key == ModKey::Alt,
            ..Mods::default()
        };
        (physical_mods(self, &down)? == expected).then_some(id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Arrival,
    // A policy answer may have changed the target. Queued events never operate the controls.
    Dispatch,
}

pub(super) fn intercept(
    state: &mut State,
    event: &InputEvent,
    origin: Origin,
    stage: Stage,
) -> bool {
    let control = &state.input.control;
    #[cfg(test)]
    if control.bypass_motion_hooks {
        return false;
    }
    if !state.agent_pointer_checks()
        && control.keys.is_empty()
        && control.buttons.is_empty()
        && !matches!(event, InputEvent::PointerReset | InputEvent::PointerLeft)
    {
        return false;
    }
    #[cfg(test)]
    {
        state.input.control.interceptions += 1;
    }
    match *event {
        InputEvent::Key {
            code,
            pressed,
            source,
            ..
        } => key(state, source, code, pressed, stage),
        InputEvent::KeyboardReset { ref held } => {
            state
                .input
                .control
                .keys
                .retain(|&(source, code)| source != KeySource::Physical || held.contains(&code));
            false
        }
        InputEvent::PointerButton {
            button: code,
            pressed,
            ..
        } => button(state, None, code, pressed, stage),
        InputEvent::VirtualButton {
            pointer,
            button: code,
            pressed,
            ..
        } => button(state, Some(pointer), code, pressed, stage),
        InputEvent::PointerReset | InputEvent::PointerLeft => {
            state.input.control.buttons.clear();
            state.input.control.synthetic_motion();
            false
        }
        InputEvent::PointerAxis(_) => state.pointer_blocked(),
        InputEvent::Gesture(_) | InputEvent::DeviceGesture(..) if state.pointer_blocked() => {
            super::gestures::cancel(state);
            true
        }
        InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. } => {
            origin == Origin::VirtualPointer
                && (state.input.control.moving.is_some()
                    || (state.agent_desktop() && !state.session_locked()))
        }
        _ => false,
    }
}

/// Whether the controls take the press or release of `code` by `source`, a tool or a finger:
/// it is an event of its own only for the pointer, so its arrival is looked at here as well.
pub(super) fn takes_button(
    state: &mut State,
    source: Option<u64>,
    code: u32,
    pressed: bool,
    stage: Stage,
) -> bool {
    #[cfg(test)]
    if state.input.control.bypass_motion_hooks {
        return false;
    }
    let mut takes = |stage| {
        (state.agent_pointer_checks() || !state.input.control.buttons.is_empty())
            && button(state, source, code, pressed, stage)
    };
    (stage == Stage::Arrival && takes(Stage::Arrival)) || takes(Stage::Dispatch)
}

/// The press of `code` by `source` is taken back: whether the controls had it, which it then
/// does not work.
pub(super) fn forget_button(state: &mut State, source: Option<u64>, code: u32) -> bool {
    let control = &mut state.input.control;
    let had = control.buttons.remove(&(source, code));
    if had {
        control.confirm = None;
    }
    had
}

/// Whether the controls took a finger's press, and wait for its release.
pub(super) fn pressed_by_touch(state: &State) -> bool {
    state.input.control.captures(TOUCH, LEFT)
}

fn button(state: &mut State, source: Option<u64>, code: u32, pressed: bool, stage: Stage) -> bool {
    let id = (source, code);
    let users_left = users_own(source) && code == LEFT;
    if users_left && stage == Stage::Dispatch {
        // A press or release that waited, or that the controls did not take, confirms nothing.
        state.input.control.confirm = None;
    }
    let capture = &mut state.input.control.buttons;
    // Until an earlier motion is dispatched the current hit may be a different button.
    if stage == Stage::Arrival
        && (state.input.held.pointer_motion_pending()
            || (state.input.control.moving.is_some() && !state.input.held.is_empty()))
    {
        if users_left {
            state.input.control.confirm = None;
        }
        return if pressed {
            capture.contains(&id)
        } else {
            capture.remove(&id)
        };
    }
    if pressed {
        if state.input.control.moving.is_some() {
            if !state.input.button_sources.contains(&id) {
                capture.insert(id);
            }
            return true;
        }
        if capture.contains(&id) {
            return true;
        }
        if state.input.button_sources.contains(&id) || !state.pointer_blocked() {
            return false;
        }
        if users_left && let Some(window) = state.delegated_move_target() {
            state.input.control.confirm = None;
            if stage == Stage::Arrival {
                return false;
            }
            if state.begin_delegated_move(window) {
                state.input.control.moving = Some(window);
                return false;
            }
        }
        state.input.control.buttons.insert(id);
    } else if !capture.remove(&id) {
        return false;
    }
    if stage == Stage::Arrival && users_left {
        let hit = state.control_button(source == TOUCH);
        if let Some((revision, decision)) = state.input.control.click(pressed, hit) {
            state.agent_decide(revision, decision);
        }
    }
    true
}

fn key(state: &mut State, source: KeySource, code: Keycode, pressed: bool, stage: Stage) -> bool {
    let id = (source, code);
    if !pressed {
        return state.input.control.keys.remove(&id);
    }
    if state.input.control.keys.contains(&id) {
        return true;
    }
    let blocked = state.agent_keys_blocked();
    if stage == Stage::Dispatch {
        if blocked {
            let live = match source {
                KeySource::Physical => true,
                KeySource::Remote(id) | KeySource::Auxiliary(id) => state.remote_keyboard_lives(id),
            };
            if live {
                state.input.control.keys.insert(id);
            }
        }
        return blocked;
    }
    let physical = source == KeySource::Physical;
    let reclaim = physical && emergency::reclaim_code(code) && state.agent_controls() && {
        let panel = state.agent_panel();
        panel.pending.is_some() || !panel.active.is_empty()
    };
    if !blocked && !reclaim {
        return false;
    }
    if physical {
        let down = state.input.held.keys_down(
            state
                .input
                .physical_keys()
                .chain(state.input.control.physical_keys()),
        );
        if down.contains(&code) {
            return true;
        }
        let mods = physical_mods(state, &down).unwrap_or_default();
        if reclaim && state.input.router.reclaim_mods() == mods {
            state.input.control.keys.insert(id);
            state.agent_decide(state.agent_revision(), Decision::TakeAll);
            return true;
        }
        if !blocked {
            return false;
        }
        state.input.control.keys.insert(id);
        if let Some(action) = state.input.router.emergency(code, mods) {
            run(state, Action::Emergency(action));
        } else if let Some(action) = lock_binding(state, code, mods) {
            run(state, action);
        }
    } else {
        state.input.control.keys.insert(id);
    }
    true
}

fn lock_binding(
    state: &mut State,
    code: Keycode,
    mods: crate::input::binding::Mods,
) -> Option<Action> {
    let syms = state.seat.keyboard.clone().with_xkb_state(state, |cx| {
        let xkb = cx.xkb().lock().ok()?;
        Some(
            xkb.raw_syms_for_key_in_layout(code, xkb.active_layout())
                .to_vec(),
        )
    })?;
    let key = KeyInput {
        code,
        pressed: true,
        mods,
        syms: &syms,
        raw_syms: &syms,
        time: state.clock.now(),
    };
    let action = &state.config_bindings().table.find(&key, |_| true)?.action;
    match action {
        Action::Lock => Some(action.clone()),
        Action::Spawn(args)
            if args
                .first()
                .is_some_and(|cmd| std::path::Path::new(cmd).ends_with("swaylock")) =>
        {
            Some(action.clone())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmation_requires_the_original_output_button_and_revision() {
        let allow = (OutputId(1), 9, Decision::Allow);
        for end in [
            None,
            Some((OutputId(2), 9, Decision::Allow)),
            Some((OutputId(1), 10, Decision::Allow)),
            Some((OutputId(1), 9, Decision::Deny)),
            Some(allow),
        ] {
            let mut control = Control::default();
            assert_eq!(control.click(true, Some(allow)), None);
            let expected = (end == Some(allow)).then_some((9, Decision::Allow));
            assert_eq!(control.click(false, end), expected);
            assert_eq!(control.click(false, end), None);
        }
    }

    #[test]
    fn extending_and_toggling_require_a_matching_release() {
        for decision in [Decision::Extend(42), Decision::ToggleList] {
            let mut control = Control::default();
            let hit = Some((OutputId(1), 9, decision));
            assert_eq!(control.click(true, hit), None);
            assert_eq!(
                control.click(false, Some((OutputId(1), 9, Decision::Extend(43)))),
                None
            );
            assert_eq!(control.click(true, hit), None);
            assert_eq!(control.click(false, hit), Some((9, decision)));
        }
    }

    #[test]
    fn reclaim_runs_on_press_and_never_confirms_on_release() {
        for take in [Decision::TakeAll, Decision::Take(4)] {
            let mut control = Control::default();
            assert_eq!(
                control.click(true, Some((OutputId(2), 4, take))),
                Some((4, take))
            );
            assert_eq!(
                control.click(false, Some((OutputId(2), 4, Decision::Allow))),
                None
            );
        }
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Intercept the physical controls before the policy queue and the shared seat.

use std::collections::HashSet;

use koke_geom::{GlobalLogical, Point};
use koke_time::Clock;
use smithay::input::keyboard::Keycode;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

use super::{InputState, Origin, State, physical_mods, run};
use crate::app::agent::Decision;
use crate::app::focus::Hit;
use crate::input::binding::Action;
use crate::input::{InputEvent, KeyInput, KeySource, OutputId, emergency};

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
    pub(super) synthetic: bool,
    confirm: Option<Button>,
    buttons: HashSet<(Option<u64>, u32)>,
    keys: HashSet<(KeySource, Keycode)>,
}

impl Control {
    pub(super) fn withhold(&mut self, code: Keycode) {
        self.keys.insert((KeySource::Physical, code));
    }

    pub(super) fn withheld(&self, code: Keycode) -> bool {
        self.keys.contains(&(KeySource::Physical, code))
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
    // Smithay can enter this surface on the last button-up without another motion.
    pub(in crate::app) fn agent_pending_pointer(&self) -> Option<WlSurface> {
        self.input
            .pointer_given
            .clone()
            .filter(|_| self.seat.pointer.is_grabbed())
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
            || !self.seat.keyboard.pressed_keys().is_empty()
            || self.seat.keyboard.is_grabbed()
            || self.seat.pointer.is_grabbed()
            || self.drag.is_some()
            || self.interactive.is_active()
            || input.gesture.is_some()
            || self.mode_owns_keyboard()
            || self.mode_owns_pointer()
    }

    pub(crate) fn agent_input_changed(&mut self) {
        self.input.control.confirm = None;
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
            && !self.input.control.synthetic
            && self.input.control.physical == Some(self.pointer_location())
    }

    fn control_button(&self) -> Option<Button> {
        if !self.physical_pointer_here() || self.session_locked() {
            return None;
        }
        let output = self.pointer_output()?;
        if !self.agent_visible(output) || !self.agent_ui_ready(output) {
            return None;
        }
        let (revision, decision) = self.agent_button_at(self.pointer_location())?;
        if decision == Decision::Allow && !self.agent_allow_armed() {
            return None;
        }
        (revision == self.agent_revision()).then_some((output, revision, decision))
    }

    pub(super) fn agent_pointer_checks(&self) -> bool {
        #[cfg(test)]
        if self.input.control.bypass_motion_hooks {
            return false;
        }
        // A previously presented panel can still shield a client after revocation.
        self.agent_controls() || self.agent_ui_present()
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
            origin == Origin::VirtualPointer && state.agent_desktop() && !state.session_locked()
        }
        _ => false,
    }
}

fn button(state: &mut State, source: Option<u64>, code: u32, pressed: bool, stage: Stage) -> bool {
    let id = (source, code);
    let capture = &mut state.input.control.buttons;
    // Until an earlier motion is dispatched the current hit may be a different button.
    if stage == Stage::Arrival && state.input.held.pointer_motion_pending() {
        if source.is_none() && code == LEFT {
            state.input.control.confirm = None;
        }
        return if pressed {
            capture.contains(&id)
        } else {
            capture.remove(&id)
        };
    }
    if pressed {
        if capture.contains(&id) {
            return true;
        }
        if state.input.button_sources.contains(&id) || !state.pointer_blocked() {
            return false;
        }
        state.input.control.buttons.insert(id);
    } else if !capture.remove(&id) {
        return false;
    }
    if stage == Stage::Arrival && source.is_none() && code == LEFT {
        let hit = state.control_button();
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
                KeySource::Remote(id) | KeySource::Auxiliary(id) => {
                    state.virtual_keyboard_lives(id)
                }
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

// SPDX-License-Identifier: GPL-3.0-or-later
//! The one input path (m2-plan 3.1, 3.2, 4.2): libinput's, the nested host's and the
//! testkit's [`InputEvent`]s all go through [`handle`].
//!
//! Keys go through Smithay's keyboard (whose xkb state follows them) with a filter that asks
//! the key router where each goes: to the client with the keyboard, to the input method's
//! keyboard grab while it takes the keys (`app::ime`), or nowhere (a binding, an emergency
//! combination, the release of a press the router took). The grab is told of every change
//! of the modifiers, whatever key made it, and so is the client with the keyboard: a key
//! the client did not get tells it of the new modifiers (it hears none from the input
//! method, whose virtual keyboard's modifiers are not taken). The policy's bindings and the
//! configuration's reload are carried out here at once; what a binding asks of the backend
//! (a VT switch, the exit) waits in the state for the loop, which carries it out after the
//! dispatch (`app::actions`). When every modifier is released, the policy is told (Alt+Tab
//! ends there). A client with the keyboard may inhibit the shortcuts (`shortcuts`). The
//! applications' global shortcuts a physical key sets off, and their releases, are told to
//! their portal (`app::global_shortcuts`).
//!
//! Each button press and key that reaches a client is noted with its client
//! (`client::note_user_action`): the requests a client makes on a user action (a popup's
//! grab, a drag) must name one of the latest it got (B6-04).
//!
//! While an overview mode owns the keyboard (`app::overview`), the router hands it every
//! press but an emergency combination's (the client has no keyboard then), and the mode
//! hears of a key the client had that goes up meanwhile (the switcher's modifier); the
//! pointer is on no client while the mode owns it (`State::hit`): until its closing ends,
//! also when a mode of windows gave the keyboard back before (judgment-log 142).
//!
//! Ordinary virtual keyboards use the same routing, except for emergency combinations
//! and locked bindings. Only the input method's virtual keyboards bypass bindings and the input
//! method's grab: the router places each press (m2-plan 3.4, 14.4), and the key goes to the
//! client with the keyboard past Smithay's keyboard state (`input_forward`, for a key whose
//! press the router took from the seat: the input method hands it back), into that state as
//! the virtual keyboard's own source (`input_from_source`, for a key the seat does not
//! hold), or nowhere; its release goes where its press went. A virtual keyboard that goes
//! has its keys released the same ways.
//!
//! While an answer of the policy is awaited (`State::input_waits`: a binding's, that of the
//! activation of a window the user picked in a switcher or an overview, so that the keys
//! typed right after Alt+Tab's release go to the window chosen: judgment-log 142, or that of
//! the switch of a group a mode of windows asked for, its send's `follow`), input waits in the
//! hold queue, raw, before Smithay's keyboard sees it (so that xkb's state and the modifiers
//! the keys go out with stay right), and goes on in order once the answer is in (or the
//! fallback's in its stead at the deadline, or the window went or unmapped); only the
//! emergency combinations go first. Their modifiers are those held once the held input goes
//! on (a Ctrl pressed while input waits counts, one released then does not), as the keys down
//! then give them by the seat's keymap; the router takes the combination's key as pressed
//! with them, and the held modifier keys reach the client later, in order. The built-in
//! policy answers within the call, so nothing waits with it. Held input never crosses the
//! session lock's boundary: the lock and the unlock let it go on first, without the answer
//! ([`let_held_go`]), so that it goes where it was made (the desktop, or the lock). Nor does
//! it wait past a reset (the session's pause, the nested host's keyboard): a reset is never
//! held, the held input goes on first, without the answer, then the reset lets its keys and
//! buttons go. The session's pause lets it go before the overview and the window pick end
//! (`State::session_pausing`), so that it goes to the mode it was made for, not to the window
//! under the mode's cover.
//!
//! The pointer goes to the surface under it (`pointer`), as far as that surface's lock or
//! confinement lets it (`constraint`), and a press there focuses and raises its window; a
//! device's motion moves it from where it is, within the outputs. A surface that shows,
//! moves or hides under a pointer that does not move takes it or gives it back (after each
//! commit, each change of the windows, and each input method's popup that followed its text
//! cursor). While a client drags, the pointer is its drag's (`app::dnd`). Gestures go to
//! Smithay's pointer. A reset (the TTY's pause) lets the buttons down go up, and the
//! release of a button that is not down is nothing. A drawing tablet's tool goes to the
//! client under it that takes tools, else it stands in for the pointer (`tablet`); so does
//! the first finger on a touch screen, and the others go to the clients alone (`touch`).
//!
//! The exit binding ends the session only on its second press within 2 s (`input::exit`):
//! the first is logged, and the loop is asked to exit on the second.
//!
//! The policy hears of the window under the pointer when it changes (`hover`).

mod aim;
pub(super) mod capture;
mod constraint;
mod contacts;
mod control;
mod gestures;
mod hover;
mod mapping;
mod pointer;
pub(super) mod remote;
pub(super) mod report;
mod shortcuts;
mod tablet;
#[cfg(all(test, feature = "testkit"))]
mod tests;
mod touch;
mod virtual_pointer;
// The window under the pointer as the policy hears of it (judgment-log 147).
#[cfg(all(test, feature = "testkit"))]
mod hover_tests;

use std::collections::HashSet;
use std::time::Duration;

use koke_time::{Clock, MonoTime};
use smithay::backend::input::{InputTime, KeyState};
use smithay::input::keyboard::{
    FilterResult, KeyboardHandle, KeyboardSource, Keycode, ModifiersState,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{SERIAL_COUNTER, Serial};

use super::State;
use super::client::{self, UserAction};
use super::input_capture::CaptureEnd;
use super::overview::{End, ModeKey};
use super::screenshot::Abort;
use crate::input::binding::{Action, EmergencyAction, ModKey, Mods};
use crate::input::constraint::{Motion, RelativeMotion};
use crate::input::exit::{ExitConfirm, ExitPress};
use crate::input::hold::{HoldQueue, Origin};
use crate::input::keys::{KeyRoute, KeyRouter, RouteContext, VirtualRoute};
use crate::input::repeat::RepeatInfo;
use crate::input::shortcut_keys::ShortcutKeys;
use crate::input::table::BindingTable;
use crate::input::{DeviceId, InputEvent, KeyInput, KeySource};
use crate::wm::{Desk, WindowId};

/// The source of the buttons that a tablet's tools hold, beside the virtual pointers' IDs. The
/// button holds and the controls' captures both name a press by it, so that no other device's
/// release is taken for a tool's.
const TOOLS: Option<u64> = Some(u64::MAX);

/// The source of the button that a finger on a touch screen holds.
const TOUCH: Option<u64> = Some(u64::MAX - 1);

/// Whether the buttons of `source` are the user's own: a mouse's, a touchpad's, a tool's or a
/// finger's.
fn users_own(source: Option<u64>) -> bool {
    source.is_none() || source == TOOLS || source == TOUCH
}

/// What the user pressed on, and beside what: the windows that were mapped then.
#[derive(Default)]
struct Pressed {
    on: Option<WindowId>,
    among: Vec<WindowId>,
}

/// The input path's state: the key router, the input held for the policy's answer, the
/// exit binding's first press, what the loop carries out next, the pointer's held
/// buttons, and what the policy was told of the window under the pointer.
pub(super) struct InputState {
    control: control::Control,
    gesture: Option<gestures::Stream>,
    router: KeyRouter,
    /// Dispatched holds, excluding IME handback. Smithay merges equal keys across sources.
    keys: Vec<(KeyboardSource, Keycode)>,
    held: HoldQueue<aim::Aims>,
    exit: ExitConfirm,
    /// What the input (or the policy) asked of the backend, for the loop.
    actions: Vec<Action>,
    /// The pointer's buttons that are down, in the order they went down.
    buttons: Vec<u32>,
    /// Button holds by virtual pointer ID (`None` for the backend, [`TOOLS`] for a tablet's
    /// tools, [`TOUCH`] for the fingers) and button code.
    button_sources: HashSet<(Option<u64>, u32)>,
    /// The press that was the first of those down now: what a press begins of a mode or a pick
    /// is of this one.
    first_press: Option<(Option<u64>, u32)>,
    virtual_pointers: virtual_pointer::Pointers,
    senders: remote::Senders,
    user_down: capture::UserDown,
    /// The pointer is on an output (it moved there and did not leave).
    pointer_inside: bool,
    /// The desk that the motion the pointer went with last took it to ([`State::pointer_desk`]).
    pointer_desk: Desk,
    /// What the user holds since the first button went down.
    pressed: Pressed,
    /// What is under the pointer may have changed where it could not be looked at then
    /// (`pointer::settle_pointer`).
    pointer_stale: bool,
    /// The surface the pointer was last given (a drag's grab takes it as the drag's target,
    /// and the pointer itself has none then).
    pointer_given: Option<WlSurface>,
    /// The origin sent for a turned surface, which can change under a still pointer.
    turned_origin: Option<koke_geom::Point<f64, koke_geom::GlobalLogical>>,
    /// The decoration and part the pointer was last on, and its point in the window's
    /// decoration as the seat hits it (`pointer::refresh_pointer` tells the decorations when
    /// any of them changes under a still pointer, and sets kokeWM's shape again: J-4838,
    /// J-4865 (c)).
    decoration_given: Option<(
        crate::wm::WindowId,
        crate::decor::Part,
        Option<crate::app::ui::pointer::HitPoint>,
    )>,
    /// What the policy was told of the window under the pointer (`hover`).
    hover: hover::Hover,
    contacts: contacts::Contacts,
    tablets: tablet::Tablets,
    touches: touch::Touches,
    /// A tablet or a touch screen may be set otherwise than the configuration says by now.
    placed_devices_behind: bool,
}

impl Default for InputState {
    /// Without bindings, Mod being Super.
    fn default() -> Self {
        Self {
            control: Default::default(),
            gesture: None,
            router: KeyRouter::new(ModKey::Super),
            keys: Vec::new(),
            held: HoldQueue::default(),
            exit: ExitConfirm::default(),
            actions: Vec::new(),
            buttons: Vec::new(),
            button_sources: Default::default(),
            first_press: None,
            virtual_pointers: Default::default(),
            senders: Default::default(),
            user_down: Default::default(),
            pointer_inside: false,
            pointer_desk: Desk::Monitors,
            pressed: Pressed::default(),
            pointer_stale: false,
            pointer_given: None,
            turned_origin: None,
            decoration_given: None,
            hover: hover::Hover::default(),
            contacts: contacts::Contacts::default(),
            tablets: tablet::Tablets::default(),
            touches: touch::Touches::default(),
            placed_devices_behind: false,
        }
    }
}

impl InputState {
    fn physical_keys(&self) -> impl Iterator<Item = Keycode> + '_ {
        self.keys
            .iter()
            .filter_map(|&(source, code)| (source == KeyboardSource::MAIN).then_some(code))
    }

    /// Routes keys with `table` from now on.
    pub(super) fn set_bindings(&mut self, table: BindingTable) {
        self.router.set_bindings(table);
    }

    /// The bindings keys are routed with.
    pub(super) fn bindings(&self) -> &BindingTable {
        self.router.bindings()
    }

    /// The applications' global shortcuts (`app::global_shortcuts`).
    pub(super) fn shortcut_keys(&mut self) -> &mut ShortcutKeys {
        self.router.shortcuts()
    }

    /// Repeats bindings as `info` says from now on.
    pub(super) fn set_repeat(&mut self, info: RepeatInfo) {
        self.router.set_repeat(info);
    }

    /// The pointer is on an output: it moved there and did not leave.
    pub(super) fn pointer_inside(&self) -> bool {
        self.pointer_inside
    }

    /// The pointer's buttons that are down (input event codes), in the order they went down.
    pub(super) fn buttons(&self) -> &[u32] {
        &self.buttons
    }

    /// Forgets a first press of the exit binding (the screen locks): after it, the exit
    /// takes two presses again.
    pub(super) fn forget_exit_press(&mut self) {
        self.exit.disarm();
    }

    /// Gives up the presses the input method's grab took, which no longer takes the keys:
    /// their keys, for the releases the grab is sent (see `KeyRouter::im_released`).
    pub(super) fn im_released(&mut self) -> Vec<Keycode> {
        self.router.im_released()
    }
}

/// Handles `event`: see the module documentation. What it asks of the backend waits in
/// [`State::take_actions`].
pub(crate) fn handle(state: &mut State, event: InputEvent) {
    handle_from(state, event, Origin::Backend);
}

fn handle_from(state: &mut State, mut event: InputEvent, origin: Origin) {
    state.input.contacts.follow(&event);
    if let InputEvent::Touch(frame) = &event
        && !touch::uses(state, frame.screen)
    {
        return;
    }
    state.input.user_down.follow(&event, origin);
    if origin == Origin::Backend
        && matches!(
            event,
            InputEvent::Key {
                source: KeySource::Physical,
                ..
            } | InputEvent::PointerMotion { .. }
                | InputEvent::PointerRelative { .. }
                | InputEvent::PointerMotionAbsolute { .. }
                | InputEvent::PointerButton { .. }
                | InputEvent::PointerAxis(_)
                | InputEvent::Tablet(_)
                | InputEvent::Touch(_)
                | InputEvent::Gesture(_)
                | InputEvent::DeviceGesture(..)
        )
    {
        state.agent_user_present();
    }
    state.idle_input(&event);
    if let InputEvent::Touch(frame) = &mut event {
        touch::leave_out_unseen(state, frame);
    }
    state.redraw_input();
    state.end_drag_without_source();
    let crossing = capture::crossed(state, &event, origin);
    if !remote::take_back(state, &event)
        && !capture::intercept(state, &event, origin)
        && !control::intercept(state, &event, origin, control::Stage::Arrival)
    {
        release_held(state);
        hold_or_dispatch(state, event, origin);
    }
    if let Some(crossing) = crossing {
        capture::start(state, crossing);
    }
    state.settle_pointer();
    state.settle_live_cursors();
}

/// Holds `event` while an answer of the policy is awaited (`State::input_waits`), unless it
/// presses an emergency combination or is a reset; else hands it on.
fn hold_or_dispatch(state: &mut State, event: InputEvent, origin: Origin) {
    let aims = aim::Aims::of(state, &event);
    let moves = match &event {
        InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. } => true,
        InputEvent::Tablet(event) => event.only_moves(),
        InputEvent::Touch(frame) => frame.only_moves() && !touch::may_begin(state),
        _ => false,
    };
    // What fingers that may yet begin something do shows only from their whole way.
    let whole = matches!(&event, InputEvent::Touch(_)) && touch::may_begin(state);
    let direct = match &event {
        InputEvent::Tablet(event) => tablet::touches_panel(state, event),
        InputEvent::Touch(frame) => touch::touches_panel(state, frame),
        // The backend set it by now, and what touches it next is its input: the app knows it, by
        // the same configuration.
        InputEvent::DeviceAdded(_) => true,
        _ => false,
    };
    if direct
        || !state.input_waits()
        || (state.agent_controls() && state.input.held.is_empty() && moves)
    {
        match event {
            InputEvent::Tablet(event) => tablet::handle(state, &event, control::Stage::Arrival),
            InputEvent::Touch(frame) => {
                touch::handle(state, &frame, aims, control::Stage::Arrival);
            }
            event => dispatch(state, event, origin, aims),
        }
        return;
    }
    // The input held before a reset goes on first, where it was made, then the reset lets its
    // keys and buttons go at once (M8 R2 F1-5).
    if matches!(
        event,
        InputEvent::KeyboardReset { .. } | InputEvent::PointerReset
    ) {
        let_held_go(state);
        dispatch(state, event, origin, aims);
        return;
    }
    if let InputEvent::Key {
        code,
        pressed: true,
        time_us,
        source: KeySource::Physical,
    } = event
        && let Some(mods) = emergency_mods(state, code)
    {
        key(state, KeyboardSource::MAIN, code, true, time_us, Some(mods));
        return;
    }
    if matches!(
        event,
        InputEvent::Key {
            pressed: true,
            source: KeySource::Physical,
            ..
        } | InputEvent::PointerButton { pressed: true, .. }
            | InputEvent::VirtualButton { pressed: true, .. }
    ) || matches!(&event, InputEvent::Tablet(event) if event.presses())
        || matches!(&event, InputEvent::Touch(frame) if frame.presses())
    {
        state.activation_input_went_down();
    }
    let held = &mut state.input.held;
    if whole {
        held.push_apart(event, origin, aims);
    } else {
        held.push_from(event, origin, aims);
    }
    if held.is_too_long() {
        tracing::warn!("too much input waits for the policy's answer; letting it go");
        let_held_go(state);
    }
}

/// Lets the held input go on, in order, once no answer of the policy is awaited. [`handle`]
/// does this first; the loop does it once the policy answered (M2 stage 6, W2).
pub(crate) fn release_held(state: &mut State) {
    let_go_while(state, |state| !state.input_waits());
}

/// Lets all the held input go on now, in order, whether an answer of the policy is awaited
/// or not: the screen is about to lock or unlock (`app::lock`), and the input goes where it
/// was made, before the change, ahead of the answer it waited for. A binding it sets off
/// runs then.
pub(super) fn let_held_go(state: &mut State) {
    let_go_while(state, |_| true);
}

/// Lets the held input go on, in order, while it `may`. A finger or a pen that was put down on
/// something else than is there by then does nothing (`aim`).
fn let_go_while(state: &mut State, may: impl Fn(&State) -> bool) {
    if !may(state) {
        return;
    }
    aim::look(state, None);
    while may(state)
        && let Some((event, origin, aims)) = state.input.held.pop()
    {
        let touched = match &event {
            InputEvent::Touch(frame) => Some(frame.screen),
            _ => None,
        };
        dispatch(state, event, origin, aims);
        aim::look(state, touched);
    }
}

/// Lets every key the seat's own keyboard holds go up now, each the way its release goes
/// (the router swallows those of the presses it took): the screen is about to unlock, and no
/// key pressed on the lock is held into the desktop. Their own releases, later, are nothing.
/// Only the input method's handback keys have a separate lifetime.
pub(super) fn release_keys(state: &mut State) {
    release_remote_keys(state, None);
    reset_keyboard(state, &[]);
}

/// Release via the original route, including the grab and swallowed shortcuts.
/// None marks a lock boundary: forget the translations of all previous presses.
pub(super) fn release_remote_keys(state: &mut State, keyboard: Option<u64>) {
    if keyboard.is_none() {
        state.forget_remote_presses();
        state.input.senders.forget_presses();
        state.input.control.forget_remote_keys();
    }
    let time_us = micros(state.clock.now());
    for (source, code) in state.input.keys.clone() {
        if let KeyboardSource::Auxiliary(id) = source
            && keyboard.is_none_or(|k| k == id)
        {
            key(state, source, code, false, time_us, None);
        }
    }
}

/// Virtual keyboard `keyboard` went: the keys it holds are released, each the way its press
/// went (the client with the keyboard has them: it got their presses, or its enter listed
/// them). Its keys that still wait for the policy's answer go nowhere then.
pub(super) fn release_virtual_keys(state: &mut State, keyboard: u64) {
    let seat_keyboard = state.seat.keyboard.clone();
    let time = InputTime::from_micros(micros(state.clock.now()));
    for code in state.input.router.virtual_keyboard_gone(keyboard) {
        let serial = SERIAL_COUNTER.next_serial();
        seat_keyboard.input_forward(state, code, KeyState::Released, serial, time, false);
        note_key(&seat_keyboard, false, serial);
    }
    seat_keyboard.release_source(state, KeyboardSource::Auxiliary(keyboard));
    state.send_grab_modifiers(&seat_keyboard.modifier_state());
}

/// Carries out the repeat of the binding held down, if one is due by `now`, moves an overview
/// mode on whose opening or closing ended by then with no frame to do it, and does what a
/// finger that stayed long enough does (see [`State::input_deadline`]).
pub(crate) fn repeat(state: &mut State, now: MonoTime) {
    state.overview_due(now);
    if touch::stays(state, micros(now)) {
        state.settle_pointer();
        state.settle_live_cursors();
    }
    let cx = state.route_context();
    if let Some(action) = state.input.router.repeat_due(now, &cx) {
        run(state, action);
    }
}

impl State {
    /// The configuration changed: a touch screen that is to be out of use is at once. All else
    /// that it says of the tablets and the touch screens waits for
    /// [`Self::follow_placed_devices`].
    pub(crate) fn placed_devices_configured(&mut self) {
        touch::put_out_of_use(self);
        self.input.placed_devices_behind = true;
    }

    /// Sets each drawing tablet and touch screen as the configuration says by now, once
    /// nothing touches it. The loop does this at the end of an iteration, with libinput's
    /// settings: no touch may begin between the two.
    pub(crate) fn follow_placed_devices(&mut self) {
        if self.input.placed_devices_behind {
            let tablets = tablet::follow_config(self);
            let touches = touch::follow_config(self);
            self.input.placed_devices_behind = !(tablets && touches);
        }
    }

    /// The connected monitors changed: the devices with a picture under them find their own.
    pub(crate) fn monitors_changed(&mut self) {
        tablet::monitors_changed(self);
        touch::monitors_changed(self);
    }

    /// What device `id` is as a drawing tablet, if it is one.
    pub(crate) fn tablet_report(&self, id: DeviceId) -> Option<report::PlaceReport> {
        tablet::report(self, id)
    }

    /// What device `id` is as a touch screen, if it is one.
    pub(crate) fn touch_report(&self, id: DeviceId) -> Option<report::PlaceReport> {
        touch::report(self, id)
    }

    /// What the input (and the policy's `Spawn`) asked of the backend since the last call,
    /// in order: the loop carries it out after each iteration (`app::actions`).
    pub(crate) fn take_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.input.actions)
    }

    /// Asks the loop to carry out `action` after this iteration, as a binding does.
    pub(super) fn ask_backend(&mut self, action: Action) {
        self.input.actions.push(action);
    }

    /// The session is about to pause (the TTY's VT leaves): the input held for an answer of
    /// the policy goes on first, without the answer ([`let_held_go`]), to the overview mode or
    /// the window pick it was made for; then the overview and the pick end (W8-R2#8: a press
    /// held on a mode's cover is not replayed onto the window under it). The backend resets
    /// the input after it (`InputEvent::KeyboardReset`, `InputEvent::PointerReset`). No
    /// global shortcut stays held.
    pub(crate) fn session_pausing(&mut self) {
        self.end_capture(CaptureEnd::Interrupted);
        let_held_go(self);
        self.release_global_shortcuts();
        gestures::cancel(self);
        self.end_overview(End::VtLeft);
        self.end_pick(Abort::VtLeft);
    }

    /// When [`repeat`] has something to do next (a binding's repeat, an overview mode to
    /// move on, a finger that stays), a paste waited long enough for its remote desktop session, which the
    /// iteration lets go, or an EI connection's client is sent the rest: the loop's input
    /// timer.
    pub(crate) fn input_deadline(&self) -> Option<MonoTime> {
        let due = [
            self.input.router.next_repeat(),
            self.overview_deadline(),
            self.paste_deadline(),
            self.ei_deadline(),
            touch::stays_until_us(self)
                .map(|us| MonoTime::from_since_origin(Duration::from_micros(us))),
        ];
        due.into_iter().flatten().min()
    }

    /// Whether remote keyboard `id` (a virtual keyboard, or a sender of `remote`) lives.
    fn remote_keyboard_lives(&self, id: u64) -> bool {
        self.input.senders.lives(id) || self.virtual_keyboard_lives(id)
    }

    /// What the routing of keys depends on: the session lock, whether the client with the
    /// keyboard inhibits the shortcuts (`shortcuts`), and whether the input method's grab
    /// takes the keys (`app::ime`).
    fn route_context(&self) -> RouteContext {
        RouteContext {
            locked: self.session_locked(),
            shortcuts_inhibited: self.shortcuts_inhibited(),
            im_grab: self.input_method_grabs_keys(),
            overview: self.mode_owns_keyboard(),
            escape_cancels_drag: self.drags_toplevels(),
        }
    }
}

/// The modifiers that make a press of key `code` an emergency combination while input
/// waits for the policy's answer, if they do: those held once the held input goes on (CP-M2-1
/// N2), as the seat's keymap gives the keys down then (`Mods::held_by`).
fn emergency_mods(state: &mut State, code: Keycode) -> Option<Mods> {
    let down = state.input.held.keys_down(
        state
            .input
            .physical_keys()
            .chain(state.input.control.physical_keys()),
    );
    let mods = physical_mods(state, &down)?;
    state.input.router.emergency(code, mods).map(|_| mods)
}

fn physical_mods(state: &mut State, down: &[Keycode]) -> Option<Mods> {
    let keyboard = state.seat.keyboard.clone();
    keyboard.with_xkb_state(state, |context| {
        let xkb = context.xkb().lock().ok()?;
        let layout = xkb.active_layout();
        Some(Mods::held_by(down.iter().flat_map(|&key| {
            xkb.raw_syms_for_key_in_layout(key, layout).iter().copied()
        })))
    })
}

pub(super) fn cancel_gesture(state: &mut State) {
    gestures::cancel(state);
}

/// Takes the fingers on the touch screens back.
pub(super) fn cancel_touches(state: &mut State) {
    touch::cancel(state);
}

/// Takes back what touches the tablets and the touch screens, and what of it still waits for
/// the policy's answer: it may go up without a word, for the machine sleeps, or did.
pub(super) fn forget_contacts(state: &mut State) {
    state.input.contacts.forget();
    let touches =
        |event: &InputEvent| matches!(event, InputEvent::Tablet(_) | InputEvent::Touch(_));
    state.input.held.discard(touches);
    tablet::forget(state);
    touch::forget(state);
}

fn dispatch(state: &mut State, event: InputEvent, origin: Origin, aims: aim::Aims) {
    if control::intercept(state, &event, origin, control::Stage::Dispatch) {
        return;
    }
    if matches!(event, InputEvent::PointerReset | InputEvent::PointerLeft) {
        gestures::cancel(state);
        tablet::forget(state);
        touch::forget(state);
    }
    if matches!(
        event,
        InputEvent::PointerMotion { .. }
            | InputEvent::PointerRelative { .. }
            | InputEvent::PointerMotionAbsolute { .. }
            | InputEvent::PointerButton { .. }
            | InputEvent::VirtualButton { .. }
            | InputEvent::PointerAxis(_)
            | InputEvent::Gesture(_)
            | InputEvent::DeviceGesture(..)
    ) {
        tablet::mouse_used(state);
        let presses = matches!(
            event,
            InputEvent::PointerButton { pressed: true, .. }
                | InputEvent::VirtualButton { pressed: true, .. }
        );
        touch::mouse_used(state, presses);
        let moves = matches!(
            event,
            InputEvent::PointerMotion { .. }
                | InputEvent::PointerRelative { .. }
                | InputEvent::PointerMotionAbsolute { .. }
        );
        if moves && state.input.touches.hold_pointer() {
            return;
        }
    }
    match event {
        InputEvent::Key {
            code,
            pressed,
            time_us,
            source: KeySource::Physical,
        } => key(state, KeyboardSource::MAIN, code, pressed, time_us, None),
        InputEvent::Key {
            code,
            pressed,
            time_us,
            source: KeySource::Remote(id),
        } => {
            if state.remote_keyboard_lives(id) {
                key(
                    state,
                    KeyboardSource::Auxiliary(id),
                    code,
                    pressed,
                    time_us,
                    None,
                );
            }
        }
        InputEvent::Key {
            code,
            pressed,
            time_us,
            source: KeySource::Auxiliary(keyboard),
        } => virtual_key(state, keyboard, code, pressed, time_us),
        InputEvent::KeyboardReset { held } => reset_keyboard(state, &held),
        InputEvent::PointerMotion {
            delta,
            unaccel,
            time_us,
        } => pointer::motion(
            origin,
            state,
            Motion::By(RelativeMotion { delta, unaccel }),
            time_us,
        ),
        InputEvent::PointerRelative {
            delta,
            unaccel,
            time_us,
        } => pointer::motion(
            origin,
            state,
            Motion::Relative(RelativeMotion { delta, unaccel }),
            time_us,
        ),
        InputEvent::PointerMotionAbsolute {
            output,
            at,
            time_us,
        } => pointer::motion_absolute(origin, state, output, at, time_us),
        InputEvent::Gesture(event) => gestures::handle(state, None, event),
        InputEvent::DeviceGesture(device, event) => gestures::handle(state, Some(device), event),
        InputEvent::PointerButton {
            button,
            pressed,
            time_us,
        } => pointer::button(state, None, button, pressed, time_us),
        InputEvent::VirtualButton {
            pointer,
            button,
            pressed,
            time_us,
        } => pointer::button(state, Some(pointer), button, pressed, time_us),
        InputEvent::PointerAxis(mut frame) => {
            if frame.source == crate::input::AxisSource::Finger {
                let factor = state.config().input.gestures.scroll_factor;
                frame.value = frame.value.map(|v| v * factor);
            }
            pointer::axis(state, frame);
        }
        InputEvent::PointerLeft => pointer::left(state),
        InputEvent::PointerReset => pointer::reset(state),
        InputEvent::Tablet(event) => tablet::handle(state, &event, control::Stage::Dispatch),
        InputEvent::Touch(frame) => {
            touch::handle(state, &frame, aims, control::Stage::Dispatch);
        }
        // The backend sets its devices up; the app only logs them, and tells the clients of
        // the tablets and of the touch screens.
        InputEvent::DeviceAdded(info) => {
            tracing::info!(
                id = info.id.0,
                name = %info.name,
                keyboard = info.keyboard,
                pointer = info.pointer,
                touchpad = info.touchpad,
                tablet = info.tablet.is_some(),
                touch = info.touch,
                "input device added"
            );
            tablet::plugged(state, &info);
            touch::plugged(state, &info);
        }
        InputEvent::DeviceRemoved(id) => {
            if state
                .input
                .gesture
                .as_ref()
                .is_some_and(|stream| stream.source == Some(id))
            {
                gestures::cancel(state);
            }
            tablet::unplugged(state, id);
            touch::unplugged(state, id);
            tracing::info!(id = id.0, "input device removed");
        }
        InputEvent::Switch(turned) => tracing::info!(?turned, "a laptop's switch"),
    }
}

/// Hands key `code` to Smithay's keyboard, whose filter asks the router where it goes (and
/// sends it to the input method's grab if it goes there), then carries out the binding it
/// set off. While input waits, `held_mods` includes physical modifiers in the queue.
fn key(
    state: &mut State,
    source: KeyboardSource,
    code: Keycode,
    pressed: bool,
    time_us: u64,
    held_mods: Option<Mods>,
) {
    let keyboard = state.seat.keyboard.clone();
    let physical = source == KeyboardSource::MAIN;
    // The modifiers the user holds, for a key they press.
    let by_hand = (physical && pressed).then(|| {
        held_mods.unwrap_or_else(|| {
            let withheld = state.input.control.physical_keys();
            let down: Vec<_> = state.input.physical_keys().chain(withheld).collect();
            physical_mods(state, &down).unwrap_or_default()
        })
    });
    // Virtual modifiers must neither authorize nor disable physical emergencies.
    let physical_override = by_hand.filter(|_| {
        held_mods.is_some()
            || keyboard.pressed_keys().len() > state.input.physical_keys().count()
            || state.input.control.withholds_a_key()
    });
    if pressed {
        if state.input.keys.contains(&(source, code)) {
            return;
        }
        state.input.keys.push((source, code));
    } else {
        state.input.keys.retain(|&pair| pair != (source, code));
        if physical {
            state.input.shortcut_keys().release(code);
        }
    }
    let modifiers = keyboard.modifier_state();
    let held_modifiers = any_modifier(&modifiers);
    let time = state.clock.now();
    let cx = state.route_context();
    let key_state = if pressed {
        KeyState::Pressed
    } else {
        KeyState::Released
    };
    let serial = SERIAL_COUNTER.next_serial();
    let mut to_client = false;
    let mut to_mode = None;
    let mut opening = None;
    let mut cancels_drag = false;
    // Smithay skips the filter for a key held by another source. Check the physical
    // combination first and let the filter take it only if this is a new seat press.
    let mut emergency = physical_override.and_then(|mods| state.input.router.emergency(code, mods));
    let action = keyboard.input_from_source(
        source,
        state,
        code,
        key_state,
        serial,
        InputTime::from_micros(time_us),
        |state, mods, handle| {
            let syms = handle.modified_syms();
            let raw_syms = handle.raw_syms();
            let key = KeyInput {
                code,
                pressed,
                mods: physical_override
                    .filter(|_| cx.locked)
                    .unwrap_or_else(|| binding_mods(mods)),
                syms: &syms,
                raw_syms: &raw_syms,
                time,
            };
            let route = if !physical {
                state.input.router.route_remote(&key, &cx)
            } else if let Some(held) = physical_override {
                state
                    .input
                    .router
                    .route_physical(&key, &cx, held, emergency.take())
            } else {
                state.input.router.route(&key, &cx)
            };
            if pressed {
                state.activation_input_went_down();
            }
            if pressed && matches!(route, KeyRoute::Client | KeyRoute::InputMethod) {
                state.activation_key_typed(code, mods.ctrl || mods.alt || mods.logo);
            }
            if route == KeyRoute::InputMethod {
                state.send_grab_key(serial, time_us, code, pressed);
            }
            state.send_grab_modifiers(mods);
            to_client = route == KeyRoute::Client;
            // The mode owns the keys it is routed, and hears of every key let go meanwhile,
            // whoever took its press (the switcher's modifier: a client's, the input
            // method's, or the other Alt key's the mode took).
            let mode_key = || ModeKey {
                code,
                pressed,
                mods: key.mods,
                syms: syms.to_vec(),
                raw_syms: raw_syms.to_vec(),
                time,
            };
            if route == KeyRoute::Overview || (!pressed && cx.overview && !cx.locked) {
                to_mode = Some(mode_key());
            }
            // The key that sets a mode's action off: a declared mode takes it as one of its
            // keys once open (`app::overview::open::chain`).
            if pressed && matches!(route, KeyRoute::Action(_)) {
                opening = Some(mode_key());
            }
            cancels_drag = route == KeyRoute::CancelDrag;
            match route {
                KeyRoute::Client => FilterResult::Forward,
                KeyRoute::InputMethod
                | KeyRoute::Swallow
                | KeyRoute::Overview
                | KeyRoute::CancelDrag => FilterResult::Intercept(None),
                KeyRoute::Action(action)
                    if action.widens_a_share()
                        && !by_hand.is_some_and(|held| key.mods.within(held)) =>
                {
                    tracing::info!(
                        ?action,
                        "not done: it was not pressed on the user's keyboard"
                    );
                    FilterResult::Intercept(None)
                }
                KeyRoute::Action(action) => FilterResult::Intercept(Some(action)),
            }
        },
    );
    if physical {
        state.tell_shortcut_edges(time_us);
    }
    if to_client {
        note_key(&keyboard, pressed, serial);
    }
    if cancels_drag {
        state.cancel_toplevel_drag();
    }
    if let Some(mode_key) = to_mode {
        // A pick goes first: an overview mode open when it started closes meanwhile, and its
        // keys are the pick's (Escape cancels it then too: J-4654).
        if state.screenshot_owns_input() {
            state.screenshot_key(&mode_key);
        } else {
            state.overview_key(&mode_key);
        }
    }
    if action.is_some() && keyboard.modifier_state().serialized != modifiers.serialized {
        keyboard.advertise_modifier_state(state);
    }
    if let Some(Some(action)) = action {
        run_opening(state, action, opening);
    } else if let Some(emergency) = emergency {
        // The original seat press still owns the eventual merged release.
        run(state, Action::Emergency(emergency));
    }
    if held_modifiers && !any_modifier(&keyboard.modifier_state()) {
        state.modifiers_released();
    }
}

/// Hands key `code` of virtual keyboard `keyboard` to the client with the keyboard, past or
/// through Smithay's keyboard state, or nowhere, as the router places it (see the module
/// documentation). A key that waited for the policy's answer while its virtual keyboard
/// went goes nowhere.
fn virtual_key(state: &mut State, keyboard: u64, code: Keycode, pressed: bool, time_us: u64) {
    if !state.virtual_keyboard_lives(keyboard) {
        return;
    }
    let seat_keyboard = state.seat.keyboard.clone();
    let (key_state, route) = if pressed {
        let seat_holds = seat_keyboard.pressed_keys().contains(&code);
        let route = state.input.router.virtual_press(keyboard, code, seat_holds);
        (KeyState::Pressed, route)
    } else {
        let route = state.input.router.virtual_release(keyboard, code);
        (KeyState::Released, route)
    };
    let serial = SERIAL_COUNTER.next_serial();
    let time = InputTime::from_micros(time_us);
    match route {
        VirtualRoute::Forward => {
            seat_keyboard.input_forward(state, code, key_state, serial, time, false);
            note_key(&seat_keyboard, pressed, serial);
        }
        VirtualRoute::Source => {
            let source = KeyboardSource::Auxiliary(keyboard);
            seat_keyboard.input_from_source(
                source,
                state,
                code,
                key_state,
                serial,
                time,
                |state, mods, _| {
                    state.send_grab_modifiers(mods);
                    FilterResult::<()>::Forward
                },
            );
            note_key(&seat_keyboard, pressed, serial);
        }
        VirtualRoute::Drop => {}
    }
}

/// Notes that the client with the keyboard, if any, got the key numbered `serial`.
fn note_key(keyboard: &KeyboardHandle<State>, pressed: bool, serial: Serial) {
    if let Some(focus) = keyboard.current_focus() {
        client::note_user_action(&focus, UserAction::key(pressed), serial);
    }
}

/// Makes the keyboard's pressed keys exactly `held`: the others are released first (the
/// router swallows the releases of the presses it took), then `held` pressed as the seat's
/// own: a key the seat held already stays as it was, and one a virtual keyboard holds becomes
/// the seat's too, without an event (Smithay keeps who holds each key), so that it stays
/// down until the seat's release.
fn reset_keyboard(state: &mut State, held: &[Keycode]) {
    let time_us = micros(state.clock.now());
    let mut released: Vec<Keycode> = state
        .input
        .physical_keys()
        .filter(|code| !held.contains(code))
        .collect();
    released.sort_unstable_by_key(|code| code.raw());
    for code in released {
        key(state, KeyboardSource::MAIN, code, false, time_us, None);
    }
    for &code in held {
        if state.input.control.withheld(code) {
            continue;
        }
        if state.agent_keys_blocked() && !state.input.physical_keys().any(|k| k == code) {
            state.input.control.withhold(code);
            continue;
        }
        key(state, KeyboardSource::MAIN, code, true, time_us, None);
    }
}

/// Carries out `action`: the policy's, its handover, the configuration's reload and the
/// toggles of the shortcuts inhibitor and of the input method's bypass at once, the exit on
/// its second press, the others by the loop.
fn run(state: &mut State, action: Action) {
    run_opening(state, action, None);
}

/// [`run`], set off by `key`: an overview mode's action opens the declared mode it names, if
/// one, else nothing on the product path and today's Rust mode while kokeWM's built-ins stand
/// in (the entry binding chain, J-5398: `app::overview::open::chain`).
fn run_opening(state: &mut State, action: Action, key: Option<ModeKey>) {
    let declared = |state: &mut State, name: &str, key: Option<ModeKey>| {
        let toggle = key.as_ref().and_then(|key| {
            let table = &state.config_bindings().table;
            table.find(&key.input(), |_| true).map(|b| b.spec)
        });
        let opening = crate::app::overview::open::Opening {
            key,
            toggle,
            pointer: false,
        };
        state.open_declared_by_action(name, opening)
    };
    match action {
        Action::Policy(id) => state.run_policy_binding(id),
        Action::FastSwitcher { backward } => {
            let name = if backward {
                "fast-switcher-backward"
            } else {
                "fast-switcher"
            };
            if !declared(state, name, key) && state.built_in_mode_opens(name) {
                state.fast_switch(backward);
            }
        }
        Action::Expo => {
            if !declared(state, "expo", key) && state.built_in_mode_opens("expo") {
                state.open_expo();
            }
        }
        Action::Switcher { backward } => {
            let name = if backward {
                "switcher-backward"
            } else {
                "switcher"
            };
            if !declared(state, name, key) && state.built_in_mode_opens(name) {
                state.switch(backward);
            }
        }
        Action::Straighten { all } => state.straighten(all),
        Action::ClearAnnotations => state.clear_annotations(),
        Action::ToggleFisheye => state.toggle_fisheye(),
        Action::Share(shared) => state.share_on_a_binding(shared),
        Action::Cross(crossing) => state.cross_on_a_binding(crossing),
        Action::Emergency(EmergencyAction::TogglePolicyFallback) => {
            state.toggle_policy_fallback();
        }
        Action::Emergency(EmergencyAction::ToggleShortcutsInhibit) => {
            state.toggle_shortcuts_inhibit();
        }
        Action::Emergency(EmergencyAction::BypassIme) => state.toggle_ime_bypass(),
        Action::ReloadConfig => {
            // A configuration that cannot be used is logged, and the current one stays.
            let _ = state.reload_config();
        }
        Action::Exit => match state.input.exit.press(state.clock.now()) {
            ExitPress::Armed => {
                tracing::info!("press the exit binding again within 2 s to exit");
            }
            ExitPress::Confirmed => state.input.actions.push(Action::Exit),
        },
        action => state.input.actions.push(action),
    }
}

/// The modifiers bindings are written with, of Smithay's `mods`.
fn binding_mods(mods: &ModifiersState) -> Mods {
    Mods {
        ctrl: mods.ctrl,
        alt: mods.alt,
        shift: mods.shift,
        logo: mods.logo,
    }
}

fn any_modifier(mods: &ModifiersState) -> bool {
    mods.ctrl || mods.alt || mods.shift || mods.logo
}

/// `t` in microseconds, as Smithay's input times count (CLOCK_MONOTONIC).
pub(super) fn micros(t: MonoTime) -> u64 {
    u64::try_from(t.since_origin().as_micros()).unwrap_or(u64::MAX)
}

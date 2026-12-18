// SPDX-License-Identifier: GPL-3.0-or-later
//! xdg-activation: which window takes the keyboard when a client asks with a token (m2-plan
//! 3.7, 3.9, 4.6, row D6). The rules are WF's (plan 1.3): xdg-activation's 30 s timeout and
//! focus-steal-prevent.
//!
//! A client gets a token (Smithay keeps the tokens) and passes it on, through the
//! environment of a program it starts or over D-Bus; whoever holds it may ask for a window of
//! its own to be activated. kokeWM notes when each token was made and whether its client
//! held the keyboard then. A request with a token
//! - made [`TOKEN_LIFETIME`] or longer before does nothing;
//! - for a window that has not mapped yet waits until it maps, and while the session is
//!   locked waits until it is unlocked (only the latest request of each window waits; the
//!   deadline is looked at when the request comes, so one that waited goes on past it, with
//!   what its token claimed when it was made);
//! - while the user types into the focused window (a key went to a client less than
//!   [`TYPING_QUIET`] ago; Enter, which ends a command that opens a window, ends that, and
//!   so does a shortcut, a key pressed with Ctrl, Alt or Super held, as Ctrl+N) does
//!   nothing, so that a window that opens slowly does not take the keys typed elsewhere,
//!   unless it is a dialog of the focused window (its parent chain names that window: the
//!   keys typed into it opened the dialog, as Shift+Del opens dolphin's confirmation);
//! - else is the policy's to decide (`RequestKind::Activate`; FloatingPolicy allows the
//!   tokens of a client that held the keyboard). The window it allows is restored if it was
//!   minimized, shown if the policy hid it (as FloatingPolicy's Alt+Tab shows it: m2-plan
//!   3.12), raised and focused.
//!
//! The policy's answer may come later than the request (the policy host's within its
//! deadline, or FloatingPolicy's in its stead at the deadline): an allowed activation goes
//! through the same steps again then, without asking the policy again, so that a window
//! that unmapped meanwhile waits until it maps, one allowed while the session locked waits
//! until it is unlocked, and typing that began meanwhile holds it off (ADR-018: kokeWM's
//! typing rule wins over the policy's answer).
//!
//! From version 2 of the contract, the commands the policy decided along with its answer
//! (its workspace's switch, say: ADR-022 decision 20, m4-stage2-freeze 7.7) go with the
//! activation: they wait with it, and apply with it as one batch, checked against the world
//! as it is then (after the commands the policy sent meanwhile; one that no longer applies is
//! dropped alone); an activation that is held off, or replaced, or whose window goes, drops
//! them, and the policy host is told. A refusal applies them at once.
//!
//! The same typing holds off the focus of a new window (D6 note, WF's focus-steal-prevent):
//! one that maps while the user types into the focused window does not take the keyboard
//! although the policy said it does (`ManageReply.focus`); the focused window stays in front
//! with the keyboard, the new one right behind it (a dialog with its parent right behind it:
//! `wm::Stack`; the policy sees both in the world). A dialog of the focused window takes the
//! keyboard as the policy said (S6b).
//!
//! Tokens go when they are past their deadline (looked at whenever a token is made or used),
//! and not before: when the surface a token was asked for with goes, the token lets go of it
//! and stays, as wlroots keeps it (mako destroys its notification's surface a frame after the
//! click it asked a token with; judgment-log 148, KM1). So does a launcher's token when the
//! launcher closes its surface at the click: the window it starts opens from the click, and
//! its activation is the policy's to decide. The tokens of a client that went wait for that
//! look too, as tokens asked for without a surface always did.
//!
//! An activation of a window that does nothing (refused, held off by the typing, past its
//! token's deadline, or with a token kokeWM does not know) is told at INFO, with the
//! window's id, who asked and what its token claimed, never a title, an app id or the token
//! (docs/daily-use.md): up to eight of them after each click, then one notice, then DEBUG
//! until the next click (`told`; judgment-log 148, KM5). The eight are the seat's, shared by
//! every client's activations.
//!
//! A token made with the serial of a press the client got (a click on a launcher's icon:
//! [`press`]) carries where the press was; the window it activates opens from there
//! ([`launch`]: m7-plan 4.4's launch origin, taken once at the window's opening). A policy of
//! version 5 is told too whether that press was still the seat's latest press or key when
//! the token was made ([`TokenClaim::from_press`]: a notification or a panel the user just
//! clicked, judgment-log 148): every pointer press ends that, wherever it goes, and so does
//! every device key, wherever it is routed, both as they go down, also while they wait for
//! the policy's answer (FOCUS#1 of chapter 151); releases and motion do not.

#[cfg(all(test, feature = "testkit"))]
mod hotplug_tests;
mod launch;
mod press;
#[cfg(all(test, feature = "testkit"))]
mod tests;
mod told;

pub(crate) use launch::LaunchOrigin;
pub(crate) use press::{PressKind, PressPoint};

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use koke_time::{Clock, MonoTime};
use smithay::input::Seat;
use smithay::input::keyboard::Keycode;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::Serial;
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};

use super::State;
use super::overview::Picked;
use super::policy::Along;
use super::policy::bridge::{Change, Effect};
use crate::wm::WindowId;
use crate::wm::ops::WmOp;
use told::{Tell, Told};

/// How long a token activates after it was made (WF's `xdg-activation/timeout`).
pub(crate) const TOKEN_LIFETIME: Duration = Duration::from_secs(30);

/// How long after a key went to a client no other window takes the keyboard (WF's
/// `focus-steal-prevent/timeout`).
pub(crate) const TYPING_QUIET: Duration = Duration::from_secs(1);

/// The keys that end the typing at once (WF's `focus-steal-prevent/cancel_keys`): Enter
/// and the keypad's Enter (xkb keycodes: evdev + 8).
const TYPING_ENDS: [u32; 2] = [28 + 8, 96 + 8];

/// What became of a request to activate a window.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// It waits for its window to map.
    UntilMapped,
    /// It waits for the session to be unlocked.
    UntilUnlocked,
    /// Its token was past its deadline.
    Expired,
    /// The user was typing into the focused window.
    Typing,
    /// The policy refused it.
    Refused,
    /// The window was activated.
    Activated,
    /// The policy allowed it, but the window does not have the focus after it: the commands
    /// along the answer hid or minimized it or focused another window, or it unmapped.
    NotFocused,
}

/// What the policy is told of a client's token when it is asked to activate a window with
/// it (`RequestKind::Activate`), fixed when the token was made.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct TokenClaim {
    /// Its client held the keyboard.
    pub(crate) from_focused: bool,
    /// It was made with the serial of a press its client got (see [`press`]) that was the
    /// seat's latest press or key then: no other button and no device key went down between
    /// that press and the token's making (a notification or a panel the user just clicked).
    pub(crate) from_press: bool,
}

/// Who asked for a window to be activated, as the log tells an activation that does nothing.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Asker {
    /// A client, with a token of this claim.
    Client(TokenClaim),
    /// The user, who picked the window in a switcher or an overview.
    Picked(Picked),
}

impl Asker {
    /// The source the log names, and what the token claimed (nothing for a pick, which has
    /// no token).
    fn told(self) -> (&'static str, TokenClaim) {
        let none = TokenClaim {
            from_focused: false,
            from_press: false,
        };
        match self {
            Self::Client(claim) => ("client", claim),
            Self::Picked(Picked::Switcher) => ("switcher", none),
            Self::Picked(Picked::Overview) => ("overview", none),
        }
    }
}

/// How far a request to activate a window that waits has gone.
#[derive(Clone, Debug)]
enum Waiting {
    /// The policy is to be asked, about a token of `claim`.
    Ask { claim: TokenClaim },
    /// The policy allowed what `asker` asked, and decided `along` with it.
    Allowed { along: Along, asker: Asker },
}

impl Waiting {
    fn asker(&self) -> Asker {
        match *self {
            Self::Ask { claim } => Asker::Client(claim),
            Self::Allowed { asker, .. } => asker,
        }
    }
}

/// What kokeWM notes of a token when it is made.
#[derive(Copy, Clone, Debug)]
struct TokenFacts {
    made: MonoTime,
    /// What the policy is told of it.
    claim: TokenClaim,
    /// The press its serial named (see [`press`]).
    press: Option<(PressKind, PressPoint)>,
}

/// Whom a press went to: its seat and the client whose surface got it.
#[derive(Clone, Debug, PartialEq)]
struct PressedFor {
    seat: Seat<State>,
    client: ClientId,
}

/// The activations: what kokeWM noted of the tokens, the requests that wait, and when a key
/// last went to a client.
#[derive(Default)]
pub(crate) struct Activations {
    tokens: HashMap<XdgActivationToken, TokenFacts>,
    /// The latest request of each window that has not mapped.
    until_mapped: BTreeMap<WindowId, Waiting>,
    /// Likewise, while the session is locked, in the order they came.
    until_unlocked: Vec<(WindowId, Waiting)>,
    locked: bool,
    /// When the latest key went to a client, unless Enter or a shortcut ended the typing
    /// since.
    typed: Option<MonoTime>,
    /// The recent presses a token may name.
    presses: press::Presses<PressedFor>,
    /// The serial of the seat's latest press, while it went to a client's surface and no
    /// press or device key came since (a token made with it is from a press: [`TokenClaim`]).
    latest_press: Option<u32>,
    /// Where the windows open from.
    launches: launch::Launches,
    /// How many more activations that do nothing are told at INFO.
    told: Told,
    /// The activations' clock in the tests: the real clock's time at its first reading,
    /// moved on only by `skew`, so that no time passes between a test's steps however long
    /// its thread is held off (a deadline a millisecond away holds).
    #[cfg(test)]
    held: std::cell::OnceCell<MonoTime>,
    /// How far the tests moved the activations' clock on.
    #[cfg(test)]
    skew: Duration,
    #[cfg(test)]
    outcomes: Vec<(WindowId, Outcome)>,
}

impl Activations {
    fn typing(&self, now: MonoTime) -> bool {
        self.typed
            .is_some_and(|typed| now.saturating_duration_since(typed) < TYPING_QUIET)
    }

    fn record(&mut self, window: WindowId, outcome: Outcome) {
        tracing::debug!(?window, ?outcome, "activation");
        #[cfg(test)]
        self.outcomes.push((window, outcome));
    }

    /// `window`'s activation, which `asker` asked for, does nothing (`outcome`: refused, held
    /// off by typing, or past its token's deadline): told at INFO while [`Told`] lets it,
    /// with no client text (no title, app id or token string: docs/daily-use.md).
    fn record_held(&mut self, window: WindowId, outcome: Outcome, asker: Asker) {
        let (source, claim) = asker.told();
        let TokenClaim {
            from_focused,
            from_press,
        } = claim;
        if self.held_at_info() {
            tracing::info!(
                ?window,
                source,
                from_focused,
                from_press,
                ?outcome,
                "an activation does nothing"
            );
        } else {
            tracing::debug!(
                ?window,
                source,
                from_focused,
                from_press,
                ?outcome,
                "an activation does nothing"
            );
        }
        #[cfg(test)]
        self.outcomes.push((window, outcome));
    }

    /// Whether the next line of an activation that does nothing goes to INFO; the first one
    /// that finds the budget spent writes the notice that the next ones go to DEBUG.
    fn held_at_info(&mut self) -> bool {
        match self.told.take() {
            Tell::Info => true,
            Tell::InfoThenQuiet => {
                tracing::info!(
                    "activations that do nothing are logged at DEBUG until the next click"
                );
                false
            }
            Tell::Debug => false,
        }
    }
}

impl State {
    /// The session was locked or unlocked (`app::lock`, M2 D3): activations wait while it
    /// is locked, and those that waited go on once it is unlocked (m2-plan 3.7).
    pub(super) fn activation_lock_changed(&mut self, locked: bool) {
        self.activations.locked = locked;
        if locked {
            return;
        }
        let now = self.activation_now();
        for (window, waiting) in std::mem::take(&mut self.activations.until_unlocked) {
            self.go_on_with_activation(window, waiting, now);
        }
        self.taskbar_unlocked();
    }

    /// Whether activations wait for the unlock now (a taskbar's too: `policy::toplevel`).
    pub(super) fn activations_locked(&self) -> bool {
        self.activations.locked
    }

    /// Activates `window`, which the policy allowed with `along`, as an allowed activation
    /// of a client's is (a taskbar's activation or restore, which kokeWM's typing rule does
    /// not hold off: `policy::toplevel`).
    pub(super) fn activate_allowed(&mut self, window: WindowId, along: Along) {
        self.activate(window, along);
    }

    /// An activation that waited is dropped (its window went, or a newer request of the
    /// same window replaced it): so are the commands along its answer.
    fn drop_waiting(&mut self, waiting: Waiting) {
        if let Waiting::Allowed { along, .. } = waiting {
            self.answer_dropped(along.seq);
        }
    }

    /// Key `code` went to a client (or the input method) as the user typed (`app::input`),
    /// as a `shortcut` (pressed with Ctrl, Alt or Super held, or one of them) or not.
    pub(crate) fn activation_key_typed(&mut self, code: Keycode, shortcut: bool) {
        let now = self.activation_now();
        let typing = !shortcut && !TYPING_ENDS.contains(&code.raw());
        self.activations.typed = typing.then_some(now);
    }

    /// Focuses window `id`, which just mapped, as the policy decided, unless the user types
    /// into the focused window: that window is raised again instead, and keeps the keyboard
    /// (see the module documentation).
    pub(super) fn focus_new_window(&mut self, id: WindowId) {
        let now = self.activation_now();
        let typed_into = self
            .windows
            .focus()
            .filter(|&focused| focused != id && self.typing_holds_off(id, now));
        let op = match typed_into {
            Some(focused) => {
                tracing::info!(window = ?id, "a window maps without the focus: the user types");
                WmOp::Raise(focused)
            }
            None => WmOp::Focus(Some(id)),
        };
        let _shown = self.windows.apply(op);
    }

    /// Whether the user's typing holds off the focus of `window` at `now`: the user types
    /// into the focused window, and `window` is none of its dialogs (which the keys typed
    /// into it open, as Shift+Del opens a file manager's confirmation).
    fn typing_holds_off(&self, window: WindowId, now: MonoTime) -> bool {
        self.activations.typing(now)
            && !self
                .windows
                .focus()
                .is_some_and(|focused| self.windows.is_dialog_of(window, focused))
    }

    /// `surface` committed: an activation that waited for its window to map goes on.
    pub(super) fn activation_committed(&mut self, surface: &WlSurface) {
        if self.activations.until_mapped.is_empty() {
            return;
        }
        let Some(window) = self.window_of(surface) else {
            return;
        };
        if self.windows.is_mapped(window)
            && let Some(waiting) = self.activations.until_mapped.remove(&window)
        {
            let now = self.activation_now();
            self.go_on_with_activation(window, waiting, now);
        }
    }

    /// `surface` is gone: the tokens made with it let go of it and stay (see the module
    /// documentation), and the waiting activations of windows that are gone go.
    pub(super) fn activation_surface_destroyed(&mut self, surface: &WlSurface) {
        self.globals
            .activation
            .xdg_activation
            .forget_surface(surface);
        let windows = &self.windows;
        let (kept, gone): (BTreeMap<_, _>, BTreeMap<_, _>) =
            std::mem::take(&mut self.activations.until_mapped)
                .into_iter()
                .partition(|&(window, _)| windows.get(window).is_some());
        self.activations.until_mapped = kept;
        let (kept, gone_locked): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.activations.until_unlocked)
                .into_iter()
                .partition(|&(window, _)| windows.get(window).is_some());
        self.activations.until_unlocked = kept;
        self.activations
            .launches
            .retain(|window| windows.get(window).is_some());
        for waiting in gone
            .into_values()
            .chain(gone_locked.into_iter().map(|(_, w)| w))
        {
            self.drop_waiting(waiting);
        }
    }

    /// The policy answered the request to activate `window`, which `asker` asked for, and
    /// decided `along` with it: one it allows goes on as far as it goes now (see the module
    /// documentation); a refusal applies the commands along it at once.
    pub(super) fn activation_answered(
        &mut self,
        window: WindowId,
        allowed: bool,
        along: Along,
        asker: Asker,
    ) {
        if !allowed {
            self.apply_along(along);
            self.activations
                .record_held(window, Outcome::Refused, asker);
            self.decoration_activation_refused(window);
            return;
        }
        let now = self.activation_now();
        self.go_on_with_activation(window, Waiting::Allowed { along, asker }, now);
    }

    /// Activates `window`, which the policy allowed with `along`: after the commands along
    /// the answer, in the same batch, it is shown if it was minimized or hidden by the policy
    /// (one the C# host hid, now that FloatingPolicy answers in its stead; the host itself
    /// shows the window before it answers) or by its group (the window's output switches to
    /// its group, as the policy's Alt+Tab switches: m4-plan 3.28; a group of another
    /// connected monitor's is not switched to, the window joins the group its output shows:
    /// ADR-022 7.1's row of 2026-11-16), raised and focused, and the policy is told. It is
    /// recorded activated only if it has the focus then ([`Outcome::NotFocused`] else: the
    /// commands along hid it or focused another window, or it unmapped; FOCUS#3 of chapter
    /// 151).
    fn activate(&mut self, window: WindowId, along: Along) {
        let (minimized, hidden) = self
            .windows
            .world()
            .windows
            .iter()
            .find(|view| view.id == window)
            .map_or((false, false), |view| (view.minimized, view.hidden));
        let group_before = self.windows.group(window);
        let mut effects = Vec::new();
        if minimized {
            effects.push(Effect::Wm(WmOp::SetMinimized(window, false)));
        }
        if hidden {
            effects.push(Effect::Wm(WmOp::SetHidden(window, false)));
        }
        effects.push(Effect::Wm(WmOp::ShowGroupOf(window)));
        effects.extend([
            Effect::Wm(WmOp::Raise(window)),
            Effect::Wm(WmOp::Focus(Some(window))),
        ]);
        let Along {
            commands, version, ..
        } = along;
        self.apply_commands_then(commands, version, effects);
        let regrouped = self.windows.group(window) != group_before;
        if regrouped {
            tracing::debug!(
                ?window,
                "an activated window joins the group its output shows"
            );
        }
        if minimized || hidden || regrouped {
            self.tell_policy(Change::ClientChanged(window));
        }
        let outcome = if self.windows.focus() == Some(window) {
            Outcome::Activated
        } else {
            Outcome::NotFocused
        };
        self.activations.record(window, outcome);
    }

    /// A pointer button went down as `serial` (`app::input`), its press to `focus` or to no
    /// client's surface (the empty desktop, kokeWM's own): it is the seat's latest press,
    /// and a token may name one that went to a client ([`press`]). A press is noted still:
    /// kokeWM keeps no pointer velocity apart from the decorations' (J-6123).
    pub(crate) fn activation_pressed(&mut self, focus: Option<&WlSurface>, serial: Serial) {
        let client = focus
            .and_then(|focus| focus.client())
            .map(|client| client.id());
        self.activations.latest_press = client.is_some().then(|| u32::from(serial));
        self.activations.told.refill();
        let Some(client) = client else {
            return;
        };
        let now = self.activation_now();
        let point = PressPoint {
            at: self.pointer_location(),
            velocity: [0.0, 0.0],
        };
        let who = PressedFor {
            seat: self.seat.seat.clone(),
            client,
        };
        self.activations.presses.note(
            u32::from(serial),
            who,
            PressKind::Pointer,
            point,
            now,
            |a, b| a.seat == b.seat,
        );
    }

    /// A device key or a pointer button went down, wherever it goes (a client, the input
    /// method, a binding, a mode), also one that waits for the policy's answer: the seat's
    /// latest press is no longer its latest input (a press that goes to a client is noted
    /// anew as it goes on: [`Self::activation_pressed`]).
    pub(crate) fn activation_input_went_down(&mut self) {
        self.activations.latest_press = None;
    }

    /// The press `data`'s serial names at `now`: one of its seat that went to the client
    /// asking for the token, recent enough ([`press`]).
    fn press_named(
        &mut self,
        data: &XdgActivationTokenData,
        now: MonoTime,
    ) -> Option<(PressKind, PressPoint)> {
        let (serial, wl_seat) = data.serial.as_ref()?;
        let who = PressedFor {
            seat: Seat::<State>::from_resource(wl_seat)?,
            client: data.client_id.clone()?,
        };
        self.activations.presses.forget_expired(now);
        self.activations
            .presses
            .named(u32::from(*serial), &who, now)
    }

    /// Window `id` maps and opens: where its opening starts from, taken once for this map
    /// ([`launch`]): the press its activation's token named, else the middle of the rectangle a
    /// taskbar shows it in, else its own middle.
    pub(in crate::app) fn take_launch_origin(&mut self, id: WindowId) -> Option<LaunchOrigin> {
        let hint = self.taskbar_target(id);
        let middle = self.windows.rect(id);
        self.activations.launches.open(id, hint, middle)
    }

    /// Where window `id`'s opening started from, for its current map (`None`: it did not
    /// open since it mapped, or it is not mapped).
    pub(crate) fn launch_origin(&self, id: WindowId) -> Option<LaunchOrigin> {
        self.activations.launches.taken(id)
    }

    /// Window `id` unmapped: the next map takes a new launch origin.
    pub(in crate::app) fn launch_unmapped(&mut self, id: WindowId) {
        self.activations.launches.unmapped(id);
    }

    /// The activations that wait, for their windows to map or for the unlock.
    #[cfg(test)]
    pub(crate) fn activations_waiting(&self) -> usize {
        self.activations.until_mapped.len() + self.activations.until_unlocked.len()
    }

    /// What became of each request to activate a window, in order.
    #[cfg(test)]
    pub(crate) fn activation_outcomes(&self) -> &[(WindowId, Outcome)] {
        &self.activations.outcomes
    }

    /// Moves the activations' clock on by `by` (the tokens' ages and the time since the
    /// latest key).
    #[cfg(test)]
    pub(crate) fn age_activation(&mut self, by: Duration) {
        self.activations.skew += by;
    }

    /// The time on the activations' clock (in the tests, one that stands still until they
    /// age it).
    fn activation_now(&self) -> MonoTime {
        #[cfg(not(test))]
        let now = self.clock.now();
        #[cfg(test)]
        let now = {
            let held = *self.activations.held.get_or_init(|| self.clock.now());
            held.checked_add(self.activations.skew).unwrap_or(held)
        };
        now
    }

    /// Lets go of the tokens past their deadline at `now`.
    fn forget_expired_tokens(&mut self, now: MonoTime) {
        let tokens = &mut self.activations.tokens;
        tokens.retain(|_, facts| now.saturating_duration_since(facts.made) < TOKEN_LIFETIME);
        self.globals
            .activation
            .xdg_activation
            .retain_tokens(|token, _| tokens.contains_key(token));
    }

    /// The tokens let go of the surfaces they were asked for with that are destroyed (the
    /// token stays: KM1). [`Self::activation_surface_destroyed`] lets go of them as they go;
    /// this lets go of one destroyed before its token was committed, which Smithay notes
    /// only after [`XdgActivationHandler::token_created`] (FOCUS#5 of chapter 151).
    fn forget_destroyed_token_surfaces(&mut self) {
        let activation = &mut self.globals.activation.xdg_activation;
        let destroyed: Vec<WlSurface> = activation
            .tokens()
            .filter_map(|(_, data)| data.surface.clone())
            .filter(|surface| !surface.is_alive())
            .collect();
        for surface in &destroyed {
            activation.forget_surface(surface);
        }
    }

    /// A client asks for `surface`'s window to be activated with `token`.
    fn activation_requested(&mut self, token: &XdgActivationToken, surface: &WlSurface) {
        let now = self.activation_now();
        let Some(window) = self.window_of(surface) else {
            tracing::debug!("an activation of a surface that is no window");
            return;
        };
        let Some(facts) = self.activations.tokens.get(token).copied() else {
            tracing::debug!(
                ?window,
                "an activation with a token kokeWM noted nothing of"
            );
            return;
        };
        if now.saturating_duration_since(facts.made) >= TOKEN_LIFETIME {
            self.forget_expired_tokens(now);
            let asker = Asker::Client(facts.claim);
            self.activations
                .record_held(window, Outcome::Expired, asker);
            return;
        }
        if let Some(press) = facts.press {
            let mapped = self.windows.is_mapped(window);
            self.activations.launches.requested(window, press, mapped);
        }
        let waiting = Waiting::Ask { claim: facts.claim };
        self.go_on_with_activation(window, waiting, now);
    }

    /// A client asks for `surface`'s window to be activated with a token kokeWM does not know
    /// (swept after its deadline, of an earlier run, or never made): nothing is activated,
    /// and it is told as an activation that does nothing (see [`Activations::record_held`]);
    /// a surface that is no window has nothing to activate.
    fn activation_with_unknown_token(&mut self, surface: &WlSurface) {
        let Some(window) = self.window_of(surface) else {
            tracing::debug!("an activation of a surface that is no window, with an unknown token");
            return;
        };
        if self.activations.held_at_info() {
            tracing::info!(
                ?window,
                "an activation with a token kokeWM does not know does nothing"
            );
        } else {
            tracing::debug!(
                ?window,
                "an activation with a token kokeWM does not know does nothing"
            );
        }
    }

    /// Takes the request to activate `window` as far as it goes now: it waits, it is held
    /// off, or the policy decides (or, if it allowed it already, the window is activated).
    fn go_on_with_activation(&mut self, window: WindowId, waiting: Waiting, now: MonoTime) {
        if self.windows.get(window).is_none() {
            return;
        }
        if !self.windows.is_mapped(window) {
            if let Some(replaced) = self.activations.until_mapped.insert(window, waiting) {
                self.drop_waiting(replaced);
            }
            self.activations.record(window, Outcome::UntilMapped);
        } else if self.activations.locked {
            let until_unlocked = &mut self.activations.until_unlocked;
            let replaced: Vec<Waiting> = until_unlocked
                .extract_if(.., |(w, _)| *w == window)
                .map(|(_, waiting)| waiting)
                .collect();
            until_unlocked.push((window, waiting));
            for waiting in replaced {
                self.drop_waiting(waiting);
            }
            self.activations.record(window, Outcome::UntilUnlocked);
        } else if self.typing_holds_off(window, now) {
            let asker = waiting.asker();
            self.drop_waiting(waiting);
            self.activations.record_held(window, Outcome::Typing, asker);
            self.decoration_activation_refused(window);
        } else {
            match waiting {
                Waiting::Ask { claim } => self.ask_activation(window, claim),
                Waiting::Allowed { along, .. } => self.activate(window, along),
            }
        }
    }
}

impl XdgActivationHandler for State {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.globals.activation.xdg_activation
    }

    /// Notes when `token` was made, whether its client holds the keyboard and whether its
    /// serial names a press of its client that is still the seat's latest press or key.
    /// Only the user seat can supply an activation serial.
    fn token_created(&mut self, token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        if data.client_id.as_ref().is_some_and(|id| {
            self.agent_uses_client(id)
                && data.serial.as_ref().is_none_or(|(serial, _)| {
                    !super::client::user_serial(id, &self.display, *serial)
                })
        }) || data
            .serial
            .as_ref()
            .is_some_and(|(_, seat)| !self.seat.seat.owns(seat))
        {
            return false;
        }
        let now = self.activation_now();
        self.forget_expired_tokens(now);
        self.forget_destroyed_token_surfaces();
        let keyboard = self
            .seat
            .keyboard
            .current_focus()
            .and_then(|surface| surface.client())
            .map(|client| client.id());
        let from_focused = data.client_id.is_some() && data.client_id == keyboard;
        let press = self.press_named(&data, now);
        let named = data.serial.as_ref().map(|(serial, _)| u32::from(*serial));
        let claim = TokenClaim {
            from_focused,
            from_press: press.is_some() && named == self.activations.latest_press,
        };
        self.activations.tokens.insert(
            token,
            TokenFacts {
                made: now,
                claim,
                press,
            },
        );
        true
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        _data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        self.activation_requested(&token, &surface);
    }

    fn unknown_token_activation(&mut self, surface: WlSurface) {
        self.activation_with_unknown_token(&surface);
    }
}

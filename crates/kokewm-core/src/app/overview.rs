// SPDX-License-Identifier: GPL-3.0-or-later
//! The built-in overview modes in the compositor (m4-plan 3 の 36, 4.8, N5; ADR-027 decision
//! 9): the state machine (`machine`) wired to the input, the focus, the lock, the VT, the
//! outputs and the device; and the modes: Wayfire's expo (`expo`, E9), switcher (`switcher`,
//! E13) and fast-switcher (`fast_switcher`, E14).
//!
//! - **Input**: while a mode is open (from its opening to the end of its closing) it owns
//!   the keyboard and the pointer. The key router hands it every press but the emergency
//!   combinations', and swallows their releases, the release of the key that opened it
//!   included (ADR-017's M4 addendum); every key that goes up meanwhile is told to the mode
//!   too, whoever took its press (a client, the input method's grab, the mode itself). The
//!   keyboard's focus leaves the clients, and the text inputs with it (no
//!   input method's candidates show); the pointer is on no client (`State::hit` answers the
//!   cover), and its grab when the mode opens (a click, a move or resize, a popup's, a drag)
//!   ends there, as the lock ends it: a button held then goes up for no client. Once the
//!   mode is inactive, the keyboard enters the logical focus again and the pointer the
//!   surface under it. A client that inhibits the shortcuts keeps the modes' bindings off
//!   as it keeps every binding off. A declared mode of windows that closes after its motion
//!   gives the keyboard back before its closing ends, the pointer at the end (`open`'s
//!   documentation; judgment-log 142); the keys typed between a switcher's or an overview's
//!   pick of a window and the policy's answer wait for it (`app::input`'s hold).
//! - **Ends** (the machine's table): Escape or the mode's own key closes it without a choice;
//!   the lock ends it at once and before the lock takes the keyboard (nothing is asked; the
//!   lock shows first); leaving the VT (once the input held for the policy went on to it:
//!   `State::session_pausing`), a device loss and its output's going end it at once.
//!   A choice is asked of the policy as the mode closes (`Request::ActivateGroup` with the
//!   cause EXPO, or `Activate` with the source OVERVIEW or SWITCHER); a refusal closes it
//!   back where it was ([`State::overview_answered`]; the answer to that request only, not to
//!   a client's activation of the same window).
//! - **Motion**: a mode's opening and closing run on its own clock, sampled at each frame's
//!   target: the mode moves on to active, or to inactive, at the first frame (or the input
//!   timer, [`State::overview_deadline`], when no frame comes) at or past their ends. Its
//!   output needs frames while it moves ([`State::overview_needs_frame`]).
//! - **Hits**: what the mode shows is hit through its own maps, never the windows' logical
//!   rectangles. The windows' own effects hit their logical rectangles (ADR-012's M4
//!   addendum).
//! - **Scene**: a mode with windows to show (expo, the switcher) draws them small from their
//!   thumbnails ([`SceneOverview`]); the frame's preparation resolves the thumbnails
//!   (`app::thumbnails`).
//! - **Captures** (ADR-010's M4 addendum): an output's capture shows the screen as it is (the
//!   mode included; the lock while locked), a window's capture its own content, as with no
//!   mode.
//!
//! The cube (`cube`, E12) moves back as it opens and turns to a face as it closes: it is
//! active once its opening ended, and inactive once its closing did and the policy answered
//! its choice (`Request::ActivateGroup`, the cause CUBE). It draws its faces itself
//! (`SceneSnapshot::cube`), not from thumbnails.

mod cube;
pub(super) mod declared;
mod expo;
#[cfg(all(test, feature = "testkit"))]
mod expo_tests;
mod fast_switcher;
#[cfg(all(test, feature = "gpu-tests"))]
mod gpu_tests;
mod machine;
pub(super) mod modes;
pub(crate) mod open;
#[cfg(all(test, feature = "testkit"))]
pub(crate) mod parity;
#[cfg(all(test, feature = "testkit"))]
pub(crate) mod product_tests;
mod switcher;
#[cfg(all(test, feature = "testkit"))]
mod switcher_tests;
#[cfg(all(test, feature = "testkit"))]
mod tests;

use std::collections::HashMap;
use std::time::Duration;

use koke_geom::{GlobalLogical, Point};
use koke_time::{Clock as _, MonoTime};
use smithay::backend::renderer::Color32F;
use smithay::backend::renderer::element::Id;
use smithay::input::keyboard::{Keycode, Keysym};

pub(crate) use machine::{Closing, End, Mode, Phase};
use machine::{Machine, Opened, Out};

use super::State;
use super::effects::{Effect as HeavyEffect, PassKind};
use super::thumbnails::Resolved;
use crate::elements::scene::{SceneCover, SceneMiniature, SceneOverview};
use crate::input::binding::{BindingSpec, Mods};
use crate::input::table::matches;
use crate::input::{KeyInput, OutputId};
use crate::wm::WindowId;
use crate::wm::groups::GroupId;

/// How long past the end of a mode's opening or closing the input timer moves it on, when no
/// frame did: a frame at or past the end comes first while its output shows.
const LATE: Duration = Duration::from_millis(50);

/// What a mode's choice asks of the policy.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    /// Activate the window (`Request::Activate` from a switcher: SWITCHER; from an
    /// overview: OVERVIEW).
    Window { window: WindowId, picked: Picked },
    /// Show `group` on `output` (`Request::ActivateGroup`, the cause the mode's: EXPO from
    /// the expo, CUBE from the cube).
    Group { output: OutputId, group: GroupId },
}

/// What the policy answered, as a mode's choice asked it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// The activation of a window.
    Window(WindowId),
    /// The switch of an output's group.
    Group(OutputId, GroupId),
}

/// Where the user picked a window.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Picked {
    Switcher,
    Overview,
}

/// The overview modes of the session.
#[derive(Debug)]
pub(super) struct Overview {
    machine: Machine<Choice>,
    /// The binding that opened the mode: pressed again, it closes it.
    toggle: Option<BindingSpec>,
    /// The fast switcher's round, while it is open.
    round: Option<fast_switcher::Round>,
    /// The expo, while it is open.
    expo: Option<expo::Expo>,
    /// The switcher, while it is open.
    switcher: Option<Switcher>,
    /// The cube, while it shows.
    cube: Option<cube::Cube>,
    /// The gesture that owns this cube, through the end of its snap.
    pad_cube: Option<cube::PadCube>,
    /// The choice asked of the policy, until it answers or the mode is inactive.
    asked: Option<Choice>,
    /// The ids of the windows' thumbnails' elements while a mode shows them.
    ids: HashMap<WindowId, Id>,
    /// The backdrop's element id.
    backdrop: Id,
    /// The mode's output's latest frame drew it in motion.
    moving: bool,
    /// Some of the thumbnails of the mode's output's latest frame are still to draw.
    thumbnails_pending: bool,
    /// The target of the mode's output's latest frame: what the pointer hits is what it
    /// showed.
    drawn_at: Option<MonoTime>,
    /// The declared mode, while it shows (`open`).
    declared: Option<open::OpenDeclared>,
    /// The last open instance of a declared mode (0: none yet).
    instances: u32,
    /// The config actions that opened no mode, warned of once a session.
    unanswered: std::collections::BTreeSet<&'static str>,
    /// The declared modes (id, kokeWM's revision) with a key kokeWM cannot read, warned of once
    /// (AU-11).
    unreadable_keys: std::collections::BTreeSet<(u32, u64)>,
    /// The declared modes' sends of the session (m8-plan 3.3).
    sends: open::send::SendCounts,
    /// A send with `follow` of the focused window, until the policy answers its group.
    followed: Option<open::send::Followed>,
}

impl Default for Overview {
    fn default() -> Self {
        Self {
            machine: Machine::default(),
            toggle: None,
            round: None,
            expo: None,
            switcher: None,
            cube: None,
            pad_cube: None,
            asked: None,
            ids: HashMap::new(),
            backdrop: Id::new(),
            moving: false,
            thumbnails_pending: false,
            drawn_at: None,
            declared: None,
            instances: 0,
            unanswered: std::collections::BTreeSet::new(),
            unreadable_keys: std::collections::BTreeSet::new(),
            sends: open::send::SendCounts::default(),
            followed: None,
        }
    }
}

/// An open switcher: its round through the windows and its row.
#[derive(Debug)]
struct Switcher {
    round: fast_switcher::Round,
    row: switcher::Row,
}

/// A key the mode owns, as the router passed it.
#[derive(Clone, Debug)]
pub(crate) struct ModeKey {
    pub(crate) code: Keycode,
    pub(crate) pressed: bool,
    pub(crate) mods: Mods,
    pub(crate) syms: Vec<Keysym>,
    pub(crate) raw_syms: Vec<Keysym>,
    pub(crate) time: MonoTime,
}

impl ModeKey {
    /// The key as the bindings match keys.
    pub(crate) fn input(&self) -> KeyInput<'_> {
        KeyInput {
            code: self.code,
            pressed: self.pressed,
            mods: self.mods,
            syms: &self.syms,
            raw_syms: &self.raw_syms,
            time: self.time,
        }
    }
}

impl State {
    /// The declared modes' sends of the session: those that changed a window, and those the
    /// check just before did not send (`kokectl effects status`).
    pub(crate) fn overview_sends(&self) -> (u64, u64) {
        (self.overview.sends.sent, self.overview.sends.not_sent)
    }

    /// Whether an overview mode owns the keyboard: from its opening to the end of its
    /// closing, but a mode of windows that closes after its motion gives it back before
    /// (judgment-log 142).
    pub(crate) fn overview_owns_keyboard(&self) -> bool {
        self.overview.machine.owns_keyboard()
    }

    /// Whether an overview mode owns the pointer: from its opening to the end of its closing.
    pub(crate) fn overview_owns_pointer(&self) -> bool {
        self.overview.machine.owns_pointer()
    }

    /// The mode shown and its output, if one is.
    pub(crate) fn overview_shown(&self) -> Option<(Mode, OutputId)> {
        self.overview.machine.shown()
    }

    /// Where the modes are.
    pub(crate) fn overview_phase(&self) -> Phase {
        self.overview.machine.phase()
    }

    /// Whether a mode draws windows away from where they rest: one is shown (from its
    /// opening to the end of its closing), the cube turns, or a declared mode draws.
    pub(super) fn modes_draw_windows(&self) -> bool {
        self.overview.machine.shown().is_some()
            || self.overview.cube.is_some()
            || self.overview.declared.is_some()
    }

    /// Opens `mode` on `output`, set off by the binding `toggle` (which closes it when
    /// pressed again): nothing while the screen is locked, a pick owns the input
    /// (`app::screenshot`) or on an output that is not there; the same mode's key closes it,
    /// another mode's is swallowed. A mode without an opening of its own is active at once.
    pub(crate) fn open_overview(
        &mut self,
        mode: Mode,
        output: OutputId,
        toggle: Option<BindingSpec>,
    ) {
        if self.session_locked()
            || self.screenshot_owns_input()
            || self.outputs.get(output).is_none()
        {
            return;
        }
        let (mut opened, mut outs) = self.overview.machine.open(mode, output);
        if opened == Opened::Leaving {
            // A declared mode's closing draws with the keyboard given back: it ends at once
            // for this mode (only a declared mode turns back: `open`).
            self.end_overview(End::Superseded);
            (opened, outs) = self.overview.machine.open(mode, output);
        }
        match opened {
            Opened::Yes => {
                self.overview.toggle = toggle;
                tracing::debug!(?mode, ?output, "an overview mode opens");
                self.overview_did(outs);
                // The modes with an opening of their own move on to active (`overview_step`,
                // `cube`); the others, and a cube opened without its prism (the generic
                // tests'), are active at once.
                let own_opening = match mode {
                    Mode::Expo | Mode::Switcher => true,
                    Mode::Cube => self.overview.cube.is_some(),
                    Mode::FastSwitcher | Mode::Declared(_) => false,
                };
                if !own_opening {
                    self.overview.machine.opened();
                }
            }
            Opened::Again => self.cancel_overview(),
            Opened::Busy | Opened::Leaving => {}
        }
    }

    /// Closes the mode without a choice (Escape, its key again), unless it closes already:
    /// the expo zooms back into the group it showed, the cube turns back (it closes once it
    /// came forward); the others close at once.
    pub(crate) fn cancel_overview(&mut self) {
        if !matches!(self.overview_phase(), Phase::Opening | Phase::Active) {
            return;
        }
        if self.overview.declared.is_some() {
            self.cancel_declared();
            return;
        }
        if self.overview.cube.is_some() {
            self.cancel_cube();
            return;
        }
        self.overview.machine.cancel();
        let now = self.clock.now();
        if let Some(expo) = &mut self.overview.expo {
            let shown = expo.shown();
            expo.close_into(shown, now);
            self.redraw_moved();
            return;
        }
        let outs = self.overview.machine.closed();
        self.overview_did(outs);
    }

    /// `why` ends the mode at once.
    pub(crate) fn end_overview(&mut self, why: End) {
        let outs = self.overview.machine.end(why);
        self.overview_did(outs);
    }

    /// The budget sent `withdrawn` back to their defaults: the mode shown ends at once if it
    /// draws with one of them (CP-M4-R1 S2-2), without a choice, and a choice it asked is
    /// forgotten. The fast switcher draws with no heavy effect and goes on.
    pub(crate) fn overview_effects_withdrawn(&mut self, withdrawn: &[HeavyEffect]) {
        let ends = self
            .overview_shown()
            .and_then(|(mode, _)| mode_effect(mode))
            .is_some_and(|effect| withdrawn.contains(&effect))
            || self.declared_paths_withdrawn(withdrawn);
        if ends {
            self.overview.asked = None;
            self.end_overview(End::EffectWithdrawn);
        }
    }

    /// `output` went: a mode on it ends.
    pub(super) fn overview_output_gone(&mut self, output: OutputId) {
        let outs = self.overview.machine.output_gone(output);
        self.overview_did(outs);
    }

    /// `output` changed (its position, size, scale or transform): a mode laid out on its
    /// area (the expo, the switcher, the cube, a declared mode whose scene places a miniature
    /// or a face: CX2-9) ends at once (CP-M4-4 R3-2); the fast switcher, which lays nothing
    /// out, goes on.
    pub(super) fn overview_output_changed(&mut self, output: OutputId) {
        if matches!(
            self.overview_shown(),
            Some((Mode::Expo | Mode::Switcher | Mode::Cube, on)) if on == output
        ) || self.declared_ends_on_output_change(output)
        {
            self.end_overview(End::OutputChanged);
        } else {
            self.declared_output_changed(output);
        }
    }

    /// The groups changed (declared anew, or left by the first stage's host): the expo whose
    /// grid, or the cube whose row, is no longer its output's ends at once while the user
    /// may still choose in it (opening or active: CP-M4-4 R3-3). One that closes into a
    /// choice already turns back if its group went (J-1211).
    pub(super) fn overview_groups_changed(&mut self) {
        let Some((mode, output)) = self.overview_shown() else {
            return;
        };
        if !matches!(self.overview_phase(), Phase::Opening | Phase::Active) {
            return;
        }
        let gone = match mode {
            Mode::Expo => self.overview.expo.as_ref().is_some_and(|expo| {
                expo::Grid::new(self.windows.group_cells(output)).as_ref() != Some(expo.grid())
            }),
            Mode::Cube => self.overview.cube.as_ref().is_some_and(|cube| {
                self.windows
                    .group_row(output)
                    .map(|(groups, _)| groups)
                    .as_deref()
                    != Some(cube.groups())
            }),
            Mode::Declared(_) => self.declared_groups_gone(),
            Mode::Switcher | Mode::FastSwitcher => false,
        };
        if gone {
            self.end_overview(End::GroupsChanged);
        }
    }

    /// The mode is told of `key`: a press the router passed it, or any release while it owns
    /// the keyboard. Each mode its own keys; Escape and the mode's own binding close it.
    pub(super) fn overview_key(&mut self, key: &ModeKey) {
        if !self.overview_owns_keyboard() {
            return;
        }
        if self.overview.pad_cube.is_some() || self.pad_expo_held() {
            if key.pressed && key.syms.contains(&Keysym::Escape) {
                self.cancel_overview();
            }
            return;
        }
        if self.overview.declared.is_some() {
            self.declared_key(key);
            return;
        }
        if self.overview.round.is_some() {
            self.fast_switcher_key(key);
            return;
        }
        if self.overview.switcher.is_some() {
            self.switcher_key(key);
            return;
        }
        if !key.pressed {
            return;
        }
        let escape = key.syms.contains(&Keysym::Escape);
        let again = self
            .overview
            .toggle
            .as_ref()
            .is_some_and(|toggle| matches(toggle, &key.input()));
        if escape || again {
            self.cancel_overview();
            return;
        }
        if self.overview.expo.is_some() {
            self.expo_key(key);
        }
    }

    /// The pointer moved to `at` while a mode owns it: the expo selects under it, the cube
    /// turns with it while its button is down.
    pub(crate) fn overview_pointer_moved(&mut self, at: Point<f64, GlobalLogical>) {
        if self.overview.pad_cube.is_some() || self.pad_expo_held() {
            return;
        }
        if self.overview.declared.is_some() {
            if self.overview_owns_pointer() && !self.session_locked() {
                self.declared_pointer_moved(at);
            }
            return;
        }
        if self.overview.cube.is_some() {
            self.cube_pointer_moved(at);
            return;
        }
        if self.overview_owns_pointer() && !self.session_locked() && self.overview.expo.is_some() {
            self.expo_pointer_moved(at);
        }
    }

    /// A button went down at `at` while a mode owns the pointer.
    pub(super) fn overview_pressed(&mut self, at: Point<f64, GlobalLogical>) {
        if self.overview.pad_cube.is_some() || self.pad_expo_held() {
            return;
        }
        if self.overview_owns_pointer()
            && !self.session_locked()
            && self.overview.declared.is_some()
        {
            self.declared_pressed(at);
            return;
        }
        if self.overview_owns_pointer() && !self.session_locked() && self.overview.expo.is_some() {
            self.expo_clicked(at);
        }
    }

    /// The user chose `choice`: it is asked of the policy, and the mode closes (the expo
    /// zooms into what was chosen; the others close at once).
    fn choose_overview(&mut self, choice: Choice) {
        let outs = self.overview.machine.choose(choice);
        if outs.is_empty() {
            return;
        }
        self.overview.asked = Some(choice);
        if self.overview.expo.is_some() {
            self.expo_chose(choice);
            self.overview_did(outs);
            return;
        }
        let mut outs = outs;
        outs.extend(self.overview.machine.closed());
        self.overview_did(outs);
    }

    /// The policy answered whether `answered` may be (`allowed`), or kokeWM dropped its
    /// answer (not allowed): a refusal of the choice the mode asked while it closes turns it
    /// back where it was (the expo zooms back into the group it showed).
    pub(super) fn overview_answered(&mut self, answered: Asked, allowed: bool) {
        let asked = match self.overview.asked {
            Some(Choice::Window { window, .. }) => Asked::Window(window),
            Some(Choice::Group { output, group }) => Asked::Group(output, group),
            None => return,
        };
        if asked != answered {
            return;
        }
        self.overview.asked = None;
        if self.overview.declared.is_some() {
            if !allowed && self.overview_phase() == Phase::Closing(Closing::Chosen) {
                tracing::debug!(?answered, "the policy refused the declared mode's choice");
                self.declared_refused();
            } else {
                let now = self.clock.now();
                self.declared_step(now);
            }
            // A mode of windows closing over its motion gives the keyboard back at the answer,
            // whatever it is: the keys that waited for it go on after it.
            self.declared_lets_keyboard_go();
            return;
        }
        if allowed || self.overview_phase() != Phase::Closing(Closing::Chosen) {
            return;
        }
        tracing::debug!(?answered, "the policy refused the overview's choice");
        self.overview.machine.denied();
        let now = self.clock.now();
        if let Some(expo) = &mut self.overview.expo {
            let shown = expo.shown();
            expo.close_into(shown, now);
            self.redraw_moved();
        }
    }

    /// Window `id` went: a choice of it that awaits the policy's answer is as refused (its
    /// answer is dropped with the window: `PolicyLink::forget`), so that the closing goes back
    /// and a mode of windows gives the keyboard back.
    pub(super) fn overview_window_went(&mut self, id: WindowId) {
        if matches!(self.overview.asked, Some(Choice::Window { window, .. }) if window == id) {
            tracing::debug!(window = ?id, "the window a mode chose went before the answer");
            self.overview_answered(Asked::Window(id), false);
        }
    }

    /// When the input timer moves a mode on: past the end of its opening or closing, when no
    /// frame did ([`Self::overview_due`]).
    pub(crate) fn overview_deadline(&self) -> Option<MonoTime> {
        if self.overview.declared.is_some() {
            return self.declared_deadline();
        }
        if self.overview.cube.is_some() {
            return self.cube_deadline();
        }
        let expo = self.overview.expo.as_ref()?;
        matches!(self.overview_phase(), Phase::Opening | Phase::Closing(_))
            .then(|| expo.zoom_end()?.checked_add(LATE))
            .flatten()
    }

    /// Moves a mode on at `now` if its opening or closing ended (the input timer).
    pub(crate) fn overview_due(&mut self, now: MonoTime) {
        if self.overview.declared.is_some() {
            self.declared_step(now);
            return;
        }
        if self.overview.cube.is_some() {
            self.cube_due(now);
            return;
        }
        if let Some((_, output)) = self.overview_shown() {
            self.overview_step(output, now);
        }
    }

    /// Whether output `id` needs another frame for a mode: its latest frame drew it in
    /// motion, or some of its thumbnails are still to draw.
    pub(crate) fn overview_needs_frame(&self, id: OutputId) -> bool {
        (self.overview.moving || self.overview.thumbnails_pending)
            && self
                .overview_shown()
                .is_some_and(|(_, output)| output == id)
    }

    /// What the mode shown on output `id` draws for the frame of `target`, if one is: the
    /// mode first moves on if its opening or closing ended by `target` (a closed mode draws
    /// nothing).
    pub(crate) fn scene_overview(
        &mut self,
        id: OutputId,
        target: MonoTime,
    ) -> Option<SceneOverview> {
        let (_, output) = self.overview_shown()?;
        if output != id {
            return None;
        }
        if self.overview.declared.is_some() {
            // Drawn as the output's declared scene (`State::scene_declared_overview`), which
            // moves it on and evaluates it once.
            return None;
        }
        self.overview_step(id, target);
        self.overview_shown()?;
        let scene = if self.overview.expo.is_some() {
            self.expo_scene(target)
        } else if self.overview.switcher.is_some() {
            self.switcher_scene(target)
        } else {
            None
        };
        if let (Some(_), Some(effect)) = (&scene, self.overview_effect()) {
            self.effect_drawn(id, effect);
        }
        self.overview.moving = self.overview_moving(target);
        self.overview.drawn_at = Some(target);
        scene
    }

    /// The heavy effect the mode shown draws its windows' thumbnails for, if one does (the
    /// cube draws its faces for its own: [`mode_effect`]).
    fn overview_effect(&self) -> Option<HeavyEffect> {
        if self.overview.expo.is_some() {
            Some(HeavyEffect::Expo)
        } else if self.overview.switcher.is_some() {
            Some(HeavyEffect::Switcher)
        } else {
            None
        }
    }

    /// The frame's preparation resolved the thumbnails of output `id`'s overview as
    /// `resolved`: the passes of those it drew (the windows' raw layers they copy, the copies
    /// and their mips) ran for the mode's effect; while some are still to draw, the output
    /// needs frames.
    pub(crate) fn overview_thumbnails_resolved(&mut self, id: OutputId, resolved: Resolved) {
        if resolved.drew
            && let Some(effect) = self.overview_effect()
        {
            self.effect_pass_used(id, PassKind::Layer, effect);
            self.effect_pass_used(id, PassKind::MipGen, effect);
        }
        self.overview.thumbnails_pending = resolved.pending;
    }

    /// Moves the mode on output `id` on at `t`: active once its opening ended, inactive once
    /// its closing did.
    fn overview_step(&mut self, id: OutputId, t: MonoTime) {
        let Some(expo) = &self.overview.expo else {
            return;
        };
        if expo.output() != id || !expo.zoomed(t) {
            return;
        }
        match self.overview_phase() {
            Phase::Opening => self.overview.machine.opened(),
            Phase::Closing(_) => {
                let outs = self.overview.machine.closed();
                self.overview_did(outs);
            }
            Phase::Active | Phase::Inactive => {}
        }
    }

    /// The time of what the mode's output shows: its latest frame's target, or `now` before
    /// its first frame.
    fn overview_shown_at(&self) -> MonoTime {
        self.overview.drawn_at.unwrap_or_else(|| self.clock.now())
    }

    /// Whether the mode moves at `t`.
    fn overview_moving(&self, t: MonoTime) -> bool {
        self.overview
            .expo
            .as_ref()
            .is_some_and(|expo| expo.moving(t))
            || self
                .overview
                .switcher
                .as_ref()
                .is_some_and(|switcher| switcher.row.moving(t))
    }

    /// The id of window `id`'s thumbnail's element while the mode shows it.
    fn overview_id(&mut self, id: WindowId) -> Id {
        self.overview.ids.entry(id).or_insert_with(Id::new).clone()
    }

    /// The mode's backdrop of `color`.
    fn overview_backdrop(&self, color: [f32; 4]) -> SceneCover {
        let [r, g, b, a] = color;
        SceneCover {
            id: self.overview.backdrop.clone(),
            color: Color32F::new(r, g, b, a),
        }
    }

    /// A window the mode shows small: `id`, whose frame rests at `frame`, mapped by `map`,
    /// tinted by `tint`, in the mode's namespace `part`.
    fn miniature(
        &mut self,
        id: WindowId,
        frame: Point<f64, GlobalLogical>,
        map: expo::Mapping,
        tint: [f32; 4],
        part: usize,
    ) -> Option<SceneMiniature> {
        let window = self.windows.get(id)?.window().clone();
        let element = self.overview_id(id);
        Some(SceneMiniature {
            loc: self.geometry_corner(&window, frame),
            decoration: self.scene_decoration(id, &window),
            window,
            id: element,
            part,
            scale: map.scale,
            offset: map.offset,
            tint,
            thumbnail: None,
        })
    }

    /// Carries out what the machine asked.
    fn overview_did(&mut self, outs: Vec<Out<Choice>>) {
        for out in outs {
            match out {
                Out::TakeInput => {
                    self.agent_pause_input();
                    self.end_pointer_grab();
                    self.follow_focus();
                    self.repoint();
                }
                Out::LetKeyboardGo => self.follow_focus(),
                Out::GiveInputBack => {
                    // A choice asked is no longer awaited by any mode (an answer that comes
                    // later changes no mode; a mode closing after the answer does not wait
                    // for an earlier one's).
                    self.overview.asked = None;
                    self.overview.declared = None;
                    self.overview.toggle = None;
                    self.overview.expo = None;
                    self.overview.switcher = None;
                    self.overview.cube = None;
                    self.overview.pad_cube = None;
                    self.overview.ids.clear();
                    self.overview.moving = false;
                    self.overview.thumbnails_pending = false;
                    self.overview.drawn_at = None;
                    self.overview.round = None;
                    // The windows in place are the mode's (the fast switcher's round, a
                    // declared mode's frames drawn): they end with it (J-6993).
                    self.fx.set_in_place(None);
                    self.follow_focus();
                    self.refresh_pointer();
                    self.redraw_moved();
                }
                Out::Ask(Choice::Window { window, picked }) => {
                    let mode = self.declared_mode_shown();
                    self.ask_picked_activation(window, picked, mode);
                }
                Out::Ask(Choice::Group { output, group }) => {
                    // The expo, the cube and a declared mode choose a group: the declared
                    // one with its cause and its id (J-6696).
                    let declared = (self.overview.declared.as_ref())
                        .map(|open| (open.id, open.mode.properties.group_cause));
                    let cause = match declared {
                        Some((_, declared::mode::GroupCause::Cube)) => {
                            koke_policy::contract::GroupSwitchCause::Cube
                        }
                        Some((_, declared::mode::GroupCause::Expo)) => {
                            koke_policy::contract::GroupSwitchCause::Expo
                        }
                        None if self.overview.cube.is_some() => {
                            koke_policy::contract::GroupSwitchCause::Cube
                        }
                        None => koke_policy::contract::GroupSwitchCause::Expo,
                    };
                    let picked = self.declared_of_windows();
                    self.ask_group_switch_in(
                        output,
                        koke_policy::contract::GroupId(group.0),
                        cause,
                        declared.map(|(id, _)| id),
                        picked,
                    );
                }
            }
        }
    }
}

/// The heavy effect `mode` draws with, which the gate admits it by: none for the fast
/// switcher.
fn mode_effect(mode: Mode) -> Option<HeavyEffect> {
    match mode {
        Mode::Expo => Some(HeavyEffect::Expo),
        Mode::Cube => Some(HeavyEffect::Cube),
        Mode::Switcher => Some(HeavyEffect::Switcher),
        Mode::FastSwitcher | Mode::Declared(_) => None,
    }
}

impl State {
    /// Whether the mode shown on `output` shows its group switch itself, so that the switch
    /// does not slide there: the expo's zoom, the cube's turn (m4-plan E9, E12), a declared
    /// mode's `ShowsGroupSwitch`.
    pub(crate) fn overview_shows_group_switch(&self, output: OutputId) -> bool {
        self.overview_shown()
            .is_some_and(|(mode, on)| matches!(mode, Mode::Expo | Mode::Cube) && on == output)
            || self.declared_shows_group_switch(output)
    }
}

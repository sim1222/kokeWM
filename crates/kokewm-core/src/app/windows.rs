// SPDX-License-Identifier: GPL-3.0-or-later
//! The lifecycle of toplevel windows in the window manager, and where mapped windows are
//! shown.
//!
//! A window enters the window manager (`wm::Windows`) when its surface gets the
//! xdg_toplevel role and leaves it on the first of: the toplevel's destruction or the
//! surface's destruction. Both also happen when the client disconnects, so leaving is
//! idempotent. As xdg-shell's `set_parent` says, the dialogs of a window that unmaps or
//! leaves become dialogs of its parent (or of none), in the window manager and in their
//! roles.
//!
//! The policy decides where a window goes on its first commit; the initial configure waits
//! for its decision, or its deadline (`app::policy`). The window maps (its first buffer
//! commit) there, in front, and takes the policy's focus if the policy said so, unless the
//! user types into the focused window (`app::activation`: it then goes right behind that
//! window). The policy is told of what happens to the windows.
//!
//! A window's output (its primary output, m2-plan 3.32) is the one it overlaps most, kept
//! until another holds 1.5 times as much of it (`koke_geom::ScaleSelector`), and chosen
//! again at each step of a move. A fullscreen window covers its output (or the one its
//! client named), and follows its changes; its output's frames answer its surfaces' frame
//! callbacks (`app::frame_callbacks`).
//!
//! Each surface of a shown window (its subsurfaces and its popups) is on every output it
//! overlaps: it gets `wl_surface.enter` and `leave` as the window maps, unmaps, moves,
//! changes or is hidden and as the outputs change, the window's output last (`enter_order`:
//! a client that takes the output it entered last as its own, as mpv does for its display
//! rate, sees the output that paces it). Each surface of every window is told the scale of
//! the window's output then too, and before the initial configure (`app::preferred_scale`).
//! Each output's scene holds the windows drawn on it.
//!
//! The window manager places and sizes frames: a window's geometry with the decoration
//! kokeWM draws around it (`app::decoration`), or its geometry alone. Its surfaces are where
//! its geometry is inside the frame, and its client is asked for the size inside it.

pub(super) mod closing;
pub(super) mod crossfade;
mod enter_order;
#[cfg(all(test, feature = "gpu-tests"))]
pub(super) mod fx_gpu_tests;
mod group_switch;
mod surface_outputs;
mod visual;

use std::collections::BTreeSet;

use koke_geom::{GlobalLogical, Homography, OutputFrame, Point, Rect, ScaleSelector, Size};
use koke_policy::contract::AnimationTrigger;
use koke_resource::census::Tracked;
use koke_time::MonoTime;
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::desktop::{PopupManager, Window, WindowSurfaceType, space::SpaceElement};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Rectangle};
use smithay::wayland::compositor::{get_parent, is_sync_subsurface, with_states};
use smithay::wayland::shell::xdg::{SurfaceCachedState, ToplevelSurface, XdgToplevelSurfaceData};

use super::State;
use super::arrange::{Applied, Batch};
use super::census_keys::TOPLEVELS;
use super::client::ClientCaps;
use super::drawn_roots::DrawnWindows;
use super::focus::{FocusTarget, Hit};
use super::frame_callbacks::forget_window_pacing;
use super::policy::bridge::{Change, Effect, NewWindow, Placement};
use super::transitions::{TransitionChoice, TransitionTarget};
use crate::decor::Insets;
#[cfg(test)]
use crate::elements::scene::SceneWindow;
use crate::elements::scene::{EffectNamespace, SceneFade, SceneSnapshot};
use crate::fx::Trigger;
use crate::geom_bridge::{
    global_point_from_smithay, global_point_to_smithay_rounded, global_size_to_smithay,
    global_size_to_smithay_rounded,
};
use crate::input::OutputId;
use crate::input::binding::Action;
use crate::wm::export::WindowOutputs;
use crate::wm::groups::OutputSlot;
use crate::wm::ops::{WindowMode, WmOp};
use crate::wm::{ClientFacts, WindowId};
use enter_order::EnterOrder;

/// The window manager's record of one window. It counts the window in the census for as
/// long as the record lives, however long clones of its [`Window`] survive.
pub struct WindowRecord {
    window: Window,
    /// The policy was asked where the window goes (once, on its first commit).
    asked: bool,
    /// The window takes the focus when it maps, as the policy decided.
    focus_on_map: bool,
    /// Its output (its primary output).
    output: ScaleSelector<OutputId>,
    /// The outputs its surfaces are on, in the order they entered them.
    entered: EnterOrder<OutputId>,
    /// The output its client asked to be fullscreen on, until it is.
    fullscreen_output: Option<OutputId>,
    /// How far its frame reached past its geometry after its latest commit while mapped:
    /// where its surfaces were when it unmaps (that commit resets the state that says it).
    shown_insets: Insets,
    _tracked: Tracked,
}

impl WindowRecord {
    /// The window this record is about.
    pub fn window(&self) -> &Window {
        &self.window
    }

    /// Its frame reaches `insets` past its geometry from now on (its decoration's changed
    /// without a commit: `app::ui::drive`).
    pub(super) fn set_shown_insets(&mut self, insets: Insets) {
        self.shown_insets = insets;
    }
}

/// Up to two drawn rectangles of a window (its frame with shadow reach, and its surface tree
/// bounds) stored inline to avoid per-window heap allocations on every loop iteration and frame.
#[derive(Copy, Clone, Debug)]
struct DrawnParts {
    rects: [Rect<f64, GlobalLogical>; 2],
    len: usize,
}

impl DrawnParts {
    fn from_pair(
        first: Option<Rect<f64, GlobalLogical>>,
        second: Option<Rect<f64, GlobalLogical>>,
    ) -> Self {
        let zero = Rect::from_size(Size::new(0.0, 0.0).expect("a zero size is valid"));
        let mut rects = [zero; 2];
        let mut len = 0;
        if let Some(r) = first {
            rects[len] = r;
            len += 1;
        }
        if let Some(r) = second {
            rects[len] = r;
            len += 1;
        }
        Self { rects, len }
    }
}

impl std::ops::Deref for DrawnParts {
    type Target = [Rect<f64, GlobalLogical>];

    fn deref(&self) -> &[Rect<f64, GlobalLogical>] {
        &self.rects[..self.len]
    }
}

impl State {
    pub(super) fn register_toplevel(&mut self, toplevel: ToplevelSurface) {
        self.windows.insert(WindowRecord {
            window: Window::new_wayland_window(toplevel),
            asked: false,
            focus_on_map: false,
            output: ScaleSelector::new(),
            entered: EnterOrder::default(),
            fullscreen_output: None,
            shown_insets: Insets::NONE,
            _tracked: self.census.track(TOPLEVELS),
        });
    }

    /// Removes the window of toplevel `surface` from the window manager; its surfaces, which
    /// may live on without the role, leave every output.
    pub(super) fn forget_toplevel(&mut self, surface: &WlSurface) {
        let Some(id) = self.window_of(surface) else {
            return;
        };
        let focus = self.windows.focus();
        let mapped = self.windows.is_mapped(id);
        if mapped {
            self.close_animated(id);
        }
        self.dismiss_popups(surface);
        self.agent_window_gone(id);
        self.hand_dialogs_up(id, self.windows.parent(id).filter(|_| mapped));
        if let Some(record) = self.windows.remove(id) {
            for (_, entry) in self.outputs.iter() {
                record.window.output_leave(&entry.output);
            }
            forget_window_pacing(&record.window);
        }
        self.policy_window_went(id);
        self.ui_paint.icons.forget(id);
        self.decoration_unmapped(id);
        self.forget_shared_window(id);
        self.transitions.forget(id);
        self.forget_visual(id);
        self.screenshot_window_gone(id);
        self.forget_interactive(id);
        self.forget_batched(id);
        self.switchers_follow_windows();
        if mapped {
            self.tell_policy(Change::Unmapped(id));
        }
        self.tell_focus_change(focus);
        self.poll_policy();
    }

    /// Follows the applied commit of `surface`, if it is one of a window's surfaces. The
    /// toplevel's own commits configure, map, unmap and resize the window. A desynchronized
    /// subsurface's commits apply on their own and only change what the window shows. Both
    /// update the window's bounds and tell its surfaces which outputs they are on.
    pub(super) fn window_committed(&mut self, surface: &WlSurface) {
        if let Some(id) = self.window_of(surface) {
            self.toplevel_committed(id);
        } else if !is_sync_subsurface(surface)
            && let Some(id) = self.window_of(&root_surface(surface))
        {
            // A synchronized subsurface is applied with its parent, whose commit follows.
            self.subsurface_committed(id);
        }
    }

    /// On the first commit, asks the policy where the window goes and sends the initial
    /// configure, as xdg-shell requires, once the policy decided (or its deadline passed);
    /// follows the window's mapping and size, and tells its surfaces which outputs they are
    /// on.
    fn toplevel_committed(&mut self, id: WindowId) {
        let focus = self.windows.focus();
        let Some(record) = self.windows.get(id) else {
            return;
        };
        record.window.on_commit();
        let asked = record.asked;
        let Some(toplevel) = record.window.toplevel().cloned() else {
            return;
        };
        let facts = self.client_facts(&toplevel);
        // Smithay reset the role of a toplevel that unmaps, its parent too: the parent it had
        // is the window manager's.
        let former = self.windows.parent(id);
        let _known = self.windows.set_facts(id, facts.clone());
        if !toplevel.is_initial_configure_sent() {
            // Its decoration's insets size its first configure (`app::ui::drive`).
            self.decoration_mapped(id, &toplevel);
            if !asked {
                if let Some(record) = self.windows.get_mut(id) {
                    record.asked = true;
                }
                let requested = self.windows.mode(id).unwrap_or(WindowMode::Normal);
                self.ask_placement(id, &new_window(&toplevel, facts, requested));
            } else {
                self.keep_state_unmapped(id);
            }
            if !self.policy.awaits_placement(id) {
                self.send_initial_configure(id);
            }
        }
        let applied = self.follow_configure(id, &toplevel);
        self.decoration_follows_commit(id, &toplevel);
        self.follow_mapping(id, former, applied);
        if self.windows.is_mapped(id)
            && let Some(insets) = self.windows.get(id).map(|r| self.shown_insets(r.window()))
            && let Some(record) = self.windows.get_mut(id)
        {
            record.shown_insets = insets;
        }
        self.show_on_outputs(id);
        if !asked || self.windows.is_mapped(id) || self.ui_paint.icons.follows(id) {
            self.refresh_window_icon(id, &toplevel);
        }
        self.tell_focus_change(focus);
        self.poll_policy();
    }

    /// Window `id` was unmapped by its client (a null buffer), whose commit Smithay answers
    /// as an initial one, from a toplevel state it reset: the configure asks again for what
    /// the window keeps, its size mode and who decorates it.
    fn keep_state_unmapped(&mut self, id: WindowId) {
        self.renegotiate_window(id);
        let mode = self.windows.mode(id).unwrap_or(WindowMode::Normal);
        let _configured = self.change_mode(id, mode);
    }

    /// Maps, unmaps or resizes window `id` in the window manager as its committed buffer
    /// and geometry say, and tells the policy. The dialogs of a window that unmaps become
    /// dialogs of `former`, the parent it had while it was mapped. What the batches the commit
    /// applied left to do (`applied`) ends after a mapped window's new size is taken, before
    /// the policy hears of it, and before a mapping or unmapping.
    fn follow_mapping(&mut self, id: WindowId, former: Option<WindowId>, applied: Applied) {
        let resizes = self.windows.is_mapped(id) && self.windows.get(id).is_some_and(has_buffer);
        let applied = if resizes {
            Some(applied)
        } else {
            self.end_applied(applied);
            None
        };
        let Some(record) = self.windows.get(id) else {
            return;
        };
        let mapped = has_buffer(record);
        let size = self.frame_size(&record.window);
        let focus_on_map = record.focus_on_map;
        match (mapped, self.windows.is_mapped(id)) {
            (true, false) => {
                if self.windows.position(id).is_none() {
                    // The policy has not answered (or its answer was refused).
                    let corner = self
                        .outputs
                        .first()
                        .map_or(Point::new(0.0, 0.0), |entry| entry.usable.origin().to_f64());
                    let _known = self.windows.apply(WmOp::Place(id, at_size(corner, size)));
                }
                if self.windows.map(id, size).is_ok() {
                    self.join_shown_group(id);
                    let open = self.transitions.take(TransitionTarget::Open(id));
                    self.animate_shown(id, Trigger::Open, open.map(TransitionChoice::said));
                    if focus_on_map {
                        self.focus_new_window(id);
                    }
                    self.tell_policy(Change::Mapped(id));
                    self.decoration_seen(id);
                }
            }
            (false, true) => {
                self.ui_paint.icons.forget(id);
                if let Some(toplevel) = record.window.toplevel().cloned() {
                    self.dismiss_popups(toplevel.wl_surface());
                    // A new mapping's decoration, which the configure its unmap sent sizes.
                    self.decoration_unmapped(id);
                    self.forget_shared_window(id);
                    self.decoration_mapped(id, &toplevel);
                }
                self.agent_window_gone(id);
                let _known = self.windows.unmap(id);
                // A pick of it that awaits the policy's answer is as refused, as when it goes (a
                // client's activation of it still waits for its next mapping).
                if self.policy.forget_picked(id) {
                    self.overview_window_went(id);
                }
                self.forget_visual(id);
                self.screenshot_window_gone(id);
                self.hand_dialogs_up(id, former);
                self.switchers_follow_windows();
                self.tell_policy(Change::Unmapped(id));
            }
            (true, true) => {
                let resized = self.windows.resize(id, size) == Ok(true);
                if let Some(applied) = applied {
                    self.end_applied(applied);
                }
                if resized {
                    // The size may have moved it onto an output whose group hides it. The focus
                    // stays until it is next settled (a batch's end, the user's release): the
                    // policy, told `GeometryTaken`, may take it into the group shown there
                    // (chapter 151's CP2 review, ELH-R1: a user's resize across monitors; the
                    // user kept it, J-12670).
                    self.tell_policy(Change::Resized(id));
                }
            }
            (false, false) => {}
        }
    }

    /// Window `id` maps without a group: it goes into the group its output shows, if its
    /// output shows one (m4-stage2-freeze 7.1: a placement without a group).
    fn join_shown_group(&mut self, id: WindowId) {
        if self.windows.group(id).is_some() {
            return;
        }
        let shown = self
            .windows
            .output_of(id)
            .and_then(|output| self.windows.shown_group(output));
        if shown.is_some() {
            let _known = self.windows.apply(WmOp::SetGroup(id, shown));
        }
    }

    /// Window `id` unmapped or goes: as xdg-shell's `set_parent` says, its dialogs become
    /// dialogs of `to` (the parent it had while it was mapped, or none) in the window
    /// manager and in their toplevels' roles, where Smithay leaves them naming `id`'s
    /// surface (their next commit would name it again, and a loop through it is refused
    /// with `invalid_parent`). The policy is not told, as for a client's `set_parent`.
    fn hand_dialogs_up(&mut self, id: WindowId, to: Option<WindowId>) {
        let dialogs = self.windows.hand_dialogs_up(id, to);
        if dialogs.is_empty() {
            return;
        }
        let surface_of = |w: WindowId| {
            let toplevel = self.windows.get(w)?.window.toplevel()?;
            Some(toplevel.wl_surface().clone())
        };
        for dialog in dialogs {
            let parent = self.windows.parent(dialog).and_then(surface_of);
            let Some(surface) = surface_of(dialog) else {
                continue;
            };
            with_states(&surface, |states| {
                if let Some(mut role) = states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .and_then(|data| data.lock().ok())
                {
                    role.parent = parent;
                }
            });
        }
        self.redraw_scene();
    }

    /// Updates the bounds of window `id` after a commit of one of its desynchronized
    /// subsurfaces, and tells its surfaces (the subsurface's new buffer, say) which outputs
    /// they are on.
    fn subsurface_committed(&mut self, id: WindowId) {
        let Some(record) = self.windows.get(id) else {
            return;
        };
        record.window.on_commit();
        self.show_on_outputs(id);
    }

    /// Where window `id`, if it is fullscreen (its pending state), goes to cover the output
    /// its client asked for, else its own (see [`cover_output`]), whose size its pending
    /// state then asks for. The caller places it (`app::arrange`: with the commit of that
    /// size).
    pub(super) fn fullscreen_cover(&mut self, id: WindowId) -> Option<Rect<f64, GlobalLogical>> {
        let asked = self
            .windows
            .get_mut(id)
            .and_then(|record| record.fullscreen_output.take())
            .filter(|&output| self.outputs.get(output).is_some());
        let frame = asked
            .or_else(|| self.output_of_window(id))
            .and_then(|output| self.output_frame(output));
        self.windows
            .get(id)
            .and_then(|record| cover_output(&record.window, frame.as_ref()))
    }

    /// Window `id` is to be fullscreen on `output` (`None`: the one it is on), as a taskbar
    /// asked (`policy::toplevel`).
    pub(super) fn set_fullscreen_output(&mut self, id: WindowId, output: Option<OutputId>) {
        let output = output.filter(|&output| self.outputs.get(output).is_some());
        if let Some(record) = self.windows.get_mut(id) {
            record.fullscreen_output = output;
        }
    }

    /// The client of window `surface` asked to be fullscreen, on `output` if it named one:
    /// the window covers it once it is fullscreen (an output kokeWM does not show windows on
    /// is not taken).
    pub(super) fn ask_fullscreen_output(&mut self, surface: &WlSurface, output: Option<&WlOutput>) {
        let output = output.and_then(Output::from_resource);
        let asked = self
            .outputs
            .iter()
            .find(|(_, entry)| output.as_ref() == Some(&entry.output))
            .map(|(id, _)| id);
        if let Some(record) = self
            .window_of(surface)
            .and_then(|id| self.windows.get_mut(id))
        {
            record.fullscreen_output = asked;
        }
    }

    /// Makes every window's surfaces leave `output` for good: the windows forget that they
    /// were on it, so that their commits do not send them back.
    pub(super) fn leave_output(&self, output: &Output) {
        for (_, record) in self.windows.iter() {
            record.window.output_leave(output);
        }
    }

    /// The policy decided where new window `id` goes (`None`: its answer cannot be used,
    /// and the window maps where the first output's usable area starts): places it, then
    /// sends the initial configure that waited for the decision.
    pub(super) fn placement_decided(&mut self, id: WindowId, placement: Option<Placement>) {
        if let Some(placement) = placement {
            self.place_new(id, placement);
        }
        self.send_initial_configure(id);
    }

    /// Sends window `id` its initial configure, once, after telling its surfaces the scale
    /// to draw at (m2-plan A13).
    fn send_initial_configure(&self, id: WindowId) {
        let Some(toplevel) = self
            .windows
            .get(id)
            .and_then(|record| record.window.toplevel().cloned())
        else {
            return;
        };
        if toplevel.is_initial_configure_sent() {
            return;
        }
        self.tell_window_scale(id);
        toplevel.send_configure();
    }

    /// Places new window `id` as the policy decided, before its initial configure: where it
    /// maps, the size, state and tiled edges the configure asks for, and whether it takes
    /// the focus.
    /// Who decorates it is the policy's choice when its client states no wish.
    pub(super) fn place_new(&mut self, id: WindowId, placement: Placement) {
        let Placement {
            at,
            size,
            mode,
            focus,
            decoration,
            open,
            group,
            tiled,
        } = placement;
        self.transitions.choose(TransitionTarget::Open(id), open);
        let rect = at_size(
            at,
            size.unwrap_or(Size::new(0.0, 0.0).expect("a zero size")),
        );
        if self.windows.apply(WmOp::Place(id, rect)).is_err() {
            return;
        }
        if group.is_some() {
            let _known = self.windows.apply(WmOp::SetGroup(id, group));
        }
        self.windows.set_tiled(id, tiled);
        self.choose_decoration(id, decoration);
        // Its initial configure tells them, and its size is inside their decoration's insets.
        self.retile(id, self.mode_taken(id, mode));
        self.show_on_outputs(id);
        let Some(record) = self.windows.get(id) else {
            return;
        };
        if let (Some(toplevel), Some(size)) = (record.window.toplevel(), size) {
            let inside = self.client_size(&record.window, size);
            toplevel.with_pending_state(|state| state.size = Some(inside));
        }
        if let Some(record) = self.windows.get_mut(id) {
            record.focus_on_map = focus;
        }
        self.change_mode(id, mode);
    }

    /// Does what the policy asked for (a checked command), as a batch of its own
    /// (`app::arrange`).
    pub(super) fn apply_effect(&mut self, effect: Effect) {
        let mut batch = Batch::default();
        self.batch_effect(effect, &mut batch);
        self.commit_batch(batch);
    }

    /// Does what the policy asked for (a checked command) within `batch`: a window
    /// operation or cursor warp as `app::arrange` batches it, the rest at once.
    pub(super) fn batch_effect(&mut self, effect: Effect, batch: &mut Batch) {
        match effect {
            Effect::Wm(op) => {
                if let WmOp::Place(id, _) | WmOp::SetMode(id, _) = op
                    && self.forget_snapped(id)
                {
                    batch.retile(id);
                }
                if let WmOp::Place(id, _) = op {
                    // The edges the batch noted go out with the place's configure, its size
                    // inside their insets.
                    self.retile(id, self.windows.mode(id).unwrap_or(WindowMode::Normal));
                }
                self.batch_op(op, batch);
            }
            Effect::Close(id) => {
                if let Some(toplevel) = self.windows.get(id).and_then(|r| r.window.toplevel()) {
                    toplevel.send_close();
                }
            }
            Effect::CancelInteractive(id) => self.cancel_interactive(id),
            // The loop starts it after the dispatch, as it does a binding's.
            Effect::Spawn(argv) => self.ask_backend(Action::Spawn(argv)),
            Effect::SetBindings(declared) => self.set_policy_bindings(declared),
            // The world shows it from now on; nothing is drawn differently.
            Effect::Tag(id, tag) => {
                let _known = self.windows.set_tag(id, tag);
            }
            Effect::Transition(target, choice) => self.transitions.choose(target, choice),
            Effect::StateTransitionByRules(id) => {
                let choice = self.transition_by_rules(AnimationTrigger::State, id);
                self.transitions
                    .choose(TransitionTarget::Resize(id), choice);
            }
            Effect::WarpCursor(at) => batch.warp_cursor(at),
            Effect::Tiled(id, edges) => self.set_tiled(id, edges, batch),
            Effect::OverviewAnswer(answer) => self.overview_answer(answer),
        }
    }

    /// The size of `window`'s frame as it shows now: its geometry with its decoration.
    pub(super) fn frame_size(&self, window: &Window) -> Size<f64, GlobalLogical> {
        let geometry = geometry_size(window);
        let (w, h) = self.shown_insets(window).extent();
        Size::new(geometry.w() + w, geometry.h() + h).expect("a size not below 0")
    }

    /// The size the client of `window` is asked for to fill a frame of `frame`: the frame
    /// without the decoration of the state it is to be configured with next, each side
    /// rounded half away from zero. One past the logical coordinates (never a size the
    /// policy checked, `koke_policy::check::MAX_EXTENT`) is 0: the client chooses.
    pub(super) fn client_size(
        &self,
        window: &Window,
        frame: Size<f64, GlobalLogical>,
    ) -> smithay::utils::Size<i32, Logical> {
        global_size_to_smithay_rounded(inside(frame, self.configured_insets(window)))
            .unwrap_or_else(|e| {
                tracing::warn!(%e, "a window size past the logical coordinates; the client chooses");
                (0, 0).into()
            })
    }

    /// Where `window`'s geometry is when its frame is at `frame`.
    pub(super) fn geometry_corner(
        &self,
        window: &Window,
        frame: Point<f64, GlobalLogical>,
    ) -> Point<f64, GlobalLogical> {
        let insets = self.shown_insets(window);
        Point::new(frame.x() + insets.left, frame.y() + insets.top)
    }

    /// The scene of output `id`'s frame for `target` (its target presentation time, which
    /// the animations sample: ADR-006 decision 2): while the session is locked, its lock
    /// and nothing of the windows; otherwise the windows drawn on it (front to back, where
    /// their geometries are, with their decorations and their looks as fx draws them:
    /// `app::windows::visual`). Then its layer surfaces, the input method's popups on it,
    /// the preview of a move's snap to it, the cursor if the pointer is on it, and the icon
    /// of a drag. Empty for an output not in the table; a staged one (its first frame, W9#2)
    /// draws only the lock if the session is locked. Its surfaces are drawn in the
    /// colors of their plans (`app::color`), on SDR until who draws it sets the output's
    /// drawing color (`OutputRenderState::set_color`).
    pub(crate) fn scene_at(&mut self, id: OutputId, target: MonoTime) -> SceneSnapshot {
        let Some(area) = self
            .output_frame(id)
            .map(|frame| frame.logical_rect().to_f64())
        else {
            return SceneSnapshot::default();
        };
        if self.outputs.is_staged(id) {
            // Its first frame (W9#2): the groups, the layer surfaces and the policy follow it
            // only once it is published, so it draws none of the desktop (chapter 151's CP2
            // review, FGO-2: the windows of every group at once); a lock's cover all the same.
            return SceneSnapshot {
                lock: self.scene_lock(id),
                effects: EffectNamespace::of(id),
                surface_colors: Some(super::color::planned_surface_colors()),
                ..SceneSnapshot::default()
            };
        }
        self.follow_stacking();
        self.fx.begin_frame(id, target);
        self.animation_frame_begun(id, target);
        self.effect_uses.begin_scene(id);
        let lock = self.scene_lock(id);
        // First: a mode whose closing ended by `target` is inactive, and the windows show.
        let overview = if lock.is_none() {
            self.scene_overview(id, target)
        } else {
            None
        };
        // Before the windows: its windows in place are fx's (`app::overview_draw`; K6).
        let declared = self.scene_declared_overview(id, target, lock.is_none());
        let picked = if lock.is_some() {
            Vec::new()
        } else {
            self.windows_drawn_on(&area, target)
        };
        let picked_ids: BTreeSet<WindowId> = picked.iter().map(|&(window, ..)| window).collect();
        if lock.is_none() {
            self.await_windows_on(id, &area, &picked_ids, target);
        }
        let (windows, fullscreen) = if lock.is_some() {
            (Vec::new(), 0)
        } else {
            self.drawn_windows(id, picked, target)
        };
        let (ghosts, overlay_ghosts) = if lock.is_some() {
            (Vec::new(), Vec::new())
        } else {
            self.scene_ghosts(id, &area, target)
        };
        let mut snapshot = SceneSnapshot {
            windows,
            ghosts,
            overlay_ghosts,
            fullscreen,
            lock,
            drag_icon: self.drag_icon(),
            effects: EffectNamespace::of(id),
            surface_colors: Some(super::color::planned_surface_colors()),
            ..SceneSnapshot::default()
        };
        snapshot.layers = self.scene_layers(id, target);
        snapshot.overview = overview;
        snapshot.fade = self.fx.startup_cover(id, target).map(|alpha| SceneFade {
            id: self.startup_fade.clone(),
            alpha,
        });
        snapshot.ime_popups = self.scene_input_popups(id);
        snapshot.snap_preview = self.scene_snap_preview(id);
        snapshot.annotations = self.scene_annotations(id);
        snapshot.post = self.scene_post(id, target);
        snapshot.cube = self.scene_cube(id, target);
        snapshot.declared = declared;
        snapshot.cursor = self.scene_cursor(id);
        snapshot.indicator = self.scene_indicator(id);
        snapshot.scanout_panels = self.agent_panels(id);
        snapshot.scanout_shapes = self.screenshot_cover(id);
        snapshot.cursor_decoration = self.scene_cursor_decoration_at(id, target);
        snapshot.captures = self.capture_plan(id, &snapshot);
        // What the scene drew of the windows (`app::drawn_roots`): a mode, the cube or a
        // declared mode draws windows away from where they rest.
        let away =
            snapshot.overview.is_some() || snapshot.cube.is_some() || snapshot.declared.is_some();
        self.drawn_roots.built(
            id,
            if away {
                DrawnWindows::Any
            } else {
                DrawnWindows::Only(picked_ids)
            },
        );
        snapshot
    }

    /// The scene of output `id` for a frame now ([`Self::scene_at`]).
    #[cfg(any(test, feature = "gpu-tests"))]
    pub(crate) fn scene_for(&mut self, id: OutputId) -> SceneSnapshot {
        let now = koke_time::Clock::now(&self.clock);
        self.scene_at(id, now)
    }

    /// The scene of every output as the window manager has it: every shown window as it is
    /// (no animation), and the icon of a drag.
    #[cfg(test)]
    pub(crate) fn scene_snapshot(&self) -> SceneSnapshot {
        SceneSnapshot {
            windows: self
                .windows
                .shown()
                .map(|(id, record, frame)| SceneWindow {
                    window: record.window.clone(),
                    loc: self.geometry_corner(&record.window, frame),
                    decoration: self.scene_decoration(id, &record.window),
                    visual: None,
                    layer: None,
                    crossfade: None,
                })
                .collect(),
            drag_icon: self.drag_icon(),
            surface_colors: Some(super::color::planned_surface_colors()),
            ..SceneSnapshot::default()
        }
    }

    /// The fullscreen windows in front of every other window drawn in `area` (an output's),
    /// front to back: they are drawn above the top layer (m2-plan 3.16).
    pub(super) fn front_fullscreen(&self, area: &Rect<f64, GlobalLogical>) -> Vec<WindowId> {
        if !self.any_shown_fullscreen() {
            return Vec::new();
        }
        self.front_fullscreen_iter(area).collect()
    }

    /// Whether any fullscreen window is in front of every other window drawn in `area`.
    pub(super) fn has_front_fullscreen(&self, area: &Rect<f64, GlobalLogical>) -> bool {
        self.any_shown_fullscreen() && self.front_fullscreen_iter(area).next().is_some()
    }

    /// Pick the output by each window's bounds after its persistent turn, including
    /// windows that can cover a fullscreen window in the stack.
    fn front_fullscreen_iter(
        &self,
        area: &Rect<f64, GlobalLogical>,
    ) -> impl Iterator<Item = WindowId> {
        self.windows
            .shown()
            .filter(move |&(id, record, frame)| {
                let parts = self.drawn_at(id, &record.window, frame);
                let Some(map) = self.window_projection(id) else {
                    return parts.iter().any(|r| r.intersects(area));
                };
                parts.iter().any(|r| {
                    map.project(*r)
                        .is_ok_and(|quad| quad.bounds().intersects(area))
                })
            })
            .take_while(move |&(id, _, _)| self.windows.mode(id) == Some(WindowMode::Fullscreen))
            .map(|(id, _, _)| id)
    }

    /// Fast O(W) check for whether any shown window is currently fullscreen, avoiding
    /// `window.bbox_with_popups()` walks on every loop iteration and hit-test when none is.
    pub(super) fn any_shown_fullscreen(&self) -> bool {
        self.windows
            .shown()
            .any(|(id, _, _)| self.windows.mode(id) == Some(WindowMode::Fullscreen))
    }

    /// What `at` is on among the fullscreen windows in front on the output there (see
    /// [`Self::front_fullscreen`]).
    pub(super) fn fullscreen_hit(&self, at: Point<f64, GlobalLogical>) -> Option<Hit<WlSurface>> {
        let area = self
            .outputs
            .iter()
            .map(|(_, entry)| entry.frame.logical_rect().to_f64())
            .find(|area| area.contains_point(at))?;
        self.front_fullscreen(&area).into_iter().find_map(|id| {
            let (surface, origin) = self.surface_under(id, at)?;
            Some(Hit::Surface {
                target: FocusTarget::Window(id),
                surface,
                origin,
            })
        })
    }

    /// The outputs shown window `id` is drawn on as it rests (its frame with its shadow's
    /// reach, its surfaces and popups: [`Self::drawn_at`]); none for a hidden window.
    pub(in crate::app) fn outputs_drawing(&self, id: WindowId) -> BTreeSet<OutputId> {
        let Some((_, record, frame)) = self.windows.shown().find(|&(shown, ..)| shown == id) else {
            return BTreeSet::new();
        };
        let parts = self.drawn_at(id, record.window(), frame);
        self.outputs
            .iter()
            .filter(|(_, entry)| {
                let area = entry.frame.logical_rect().to_f64();
                parts.iter().any(|part| part.intersects(&area))
            })
            .map(|(o, _)| o)
            .collect()
    }

    /// Where shown window `id` (of `window`, its frame at `frame`) is drawn: its frame (with
    /// the reach of its shadow, if it casts one), and the bounds of its surfaces with their
    /// popups'.
    fn drawn_at(
        &self,
        id: WindowId,
        window: &Window,
        frame: Point<f64, GlobalLogical>,
    ) -> DrawnParts {
        let tree = surface_tree_origin(window, self.geometry_corner(window, frame));
        let bbox = window.bbox_with_popups();
        let surfaces = Size::new(f64::from(bbox.size.w), f64::from(bbox.size.h))
            .ok()
            .and_then(|size| {
                let at = Point::new(
                    tree.x() + f64::from(bbox.loc.x),
                    tree.y() + f64::from(bbox.loc.y),
                );
                Rect::new(at, size).ok()
            });
        let reach = self.shadow_reach(id, window);
        let frame = self
            .windows
            .rect(id)
            .map(|rect| rect.grown(reach).unwrap_or(rect));
        DrawnParts::from_pair(frame, surfaces)
    }

    /// Follows a change of the outputs (one added, removed, or with a new frame): every
    /// fullscreen window covers its output again (another one if its own went; one whose
    /// client did not take its cover yet, from that cover: `app::arrange`), and is
    /// configured with its new size once its initial configure is out (only when the size
    /// changed), and the surfaces of every window, the cursor's and the drag icon's are
    /// told which outputs they are on, as are the input method's popups (placed again). The
    /// policy is told of the outputs.
    pub(super) fn follow_outputs(&mut self) {
        self.sync_group_outputs();
        self.apply_held_fullscreen();
        let ids: Vec<WindowId> = self.windows.iter().map(|(id, _)| id).collect();
        for id in ids {
            let frame = self
                .output_of_window(id)
                .and_then(|output| self.output_frame(output));
            let Some(record) = self.windows.get(id) else {
                continue;
            };
            let cover = cover_output(&record.window, frame.as_ref());
            if cover.is_some()
                && let Some(toplevel) = record.window.toplevel()
                && toplevel.is_initial_configure_sent()
            {
                toplevel.send_pending_configure();
            }
            if let Some(rect) = cover {
                let _known = self.windows.apply(WmOp::Place(id, rect));
            }
            self.reconstrain_popups(id);
            self.show_on_outputs(id);
        }
        self.refit_maximized();
        self.follow_groups();
        self.windows.settle_focus();
        self.show_pointer_surfaces();
        self.place_input_popups();
        self.forget_gone_switches();
        self.tell_policy(Change::Outputs);
        self.poll_policy();
    }

    /// Tells the window manager the outputs as they are now, as its groups see them
    /// (`wm::groups`): the table of outputs changed.
    pub(super) fn sync_group_outputs(&mut self) {
        let outputs = self
            .outputs
            .iter()
            .map(|(id, entry)| OutputSlot {
                id,
                head: entry.identity.clone(),
                rect: entry.frame.logical_rect().to_f64(),
            })
            .collect();
        self.windows.set_outputs(outputs);
    }

    /// Tells the surfaces of window `id` (its popups' included) which outputs they are on:
    /// while the window is shown, each surface is on the outputs whose logical rectangle it
    /// overlaps (`surface_outputs`); otherwise, on none (Smithay's `Window::output_leave`).
    /// The commits of the window's surfaces call it again, as does a move of the user's
    /// (`app::interactive`) as the window goes. Chooses the window's output again, which
    /// paces its surfaces' frame callbacks, and tells them the scale they are drawn at. The
    /// window's output is the one they entered last (`enter_order`): entered after the
    /// others, or left and entered again.
    pub(super) fn show_on_outputs(&mut self, id: WindowId) {
        self.choose_window_output(id);
        let chosen = self.window_output(id);
        let Some(record) = self.windows.get(id) else {
            return;
        };
        let tree = self.windows.shown_at(id).map(|frame| {
            surface_tree_origin(&record.window, self.geometry_corner(&record.window, frame))
        });
        let bbox = record.window.bbox_with_popups();
        let mut outputs: Vec<_> = self.outputs.iter().collect();
        outputs.sort_by_key(|(output, _)| Some(*output) == chosen);
        let mut on = Vec::new();
        for (output, entry) in outputs {
            match tree.and_then(|tree| output_in_tree(&entry.frame, tree)) {
                Some(rect) if rect.overlaps(bbox) => {
                    surface_outputs::show_on(&record.window, &entry.output, rect);
                    on.push((output, &entry.output, rect));
                }
                _ => record.window.output_leave(&entry.output),
            }
        }
        let ids: Vec<OutputId> = on.iter().map(|(output, _, _)| *output).collect();
        let again = self
            .windows
            .get_mut(id)
            .is_some_and(|record| record.entered.update(&ids, chosen));
        if again
            && let Some(record) = self.windows.get(id)
            && let Some((_, output, rect)) = on.iter().find(|(o, _, _)| Some(*o) == chosen)
        {
            record.window.output_leave(output);
            surface_outputs::show_on(&record.window, output, *rect);
        }
        self.pace_window(id);
        self.tell_window_scale(id);
    }

    /// Chooses window `id`'s output again, from where its frame is now.
    fn choose_window_output(&mut self, id: WindowId) {
        let Some(rect) = self.windows.rect(id) else {
            return;
        };
        let outputs: Vec<(OutputId, Rect<i32, GlobalLogical>)> = self
            .outputs
            .iter()
            .map(|(output, entry)| (output, entry.frame.logical_rect()))
            .collect();
        if let Some(record) = self.windows.get_mut(id) {
            record.output.update(rect, outputs);
        }
    }

    /// Window `id`'s output (its primary output): the one it was on when it was last placed
    /// or shown, if that is still there.
    pub(super) fn window_output(&self, id: WindowId) -> Option<OutputId> {
        let output = self.windows.get(id)?.output.current()?;
        self.outputs.get(output).is_some().then_some(output)
    }

    /// Where window `id` is, for the toplevel list (`wm::export`): its primary output, and
    /// the outputs its surfaces are on while it is shown (`show_on_outputs`).
    pub(super) fn window_outputs(&self, id: WindowId) -> WindowOutputs {
        let drawn_on = self
            .windows
            .get(id)
            .filter(|_| self.windows.shown_at(id).is_some())
            .map(|record| {
                record
                    .entered
                    .outputs()
                    .filter(|&output| self.outputs.get(output).is_some())
                    .collect()
            })
            .unwrap_or_default();
        WindowOutputs {
            primary: self.window_output(id),
            drawn_on,
        }
    }

    /// The output window `id` is on, for its size modes: its own output, else the one its
    /// corner is on (a window not shown yet), else the first.
    pub(super) fn output_of_window(&self, id: WindowId) -> Option<OutputId> {
        let corner = self.windows.rect(id).map(|rect| rect.origin());
        self.window_output(id)
            .or_else(|| {
                self.outputs
                    .iter()
                    .find(|(_, entry)| {
                        corner
                            .is_some_and(|c| entry.frame.logical_rect().to_f64().contains_point(c))
                    })
                    .map(|(output, _)| output)
            })
            .or_else(|| self.outputs.iter().next().map(|(output, _)| output))
    }

    /// The persistent turn, independent of transient animation.
    pub(super) fn window_projection(
        &self,
        id: WindowId,
    ) -> Option<Homography<GlobalLogical, GlobalLogical>> {
        let turn = self.fx.window_turn(id);
        if turn == Default::default() {
            return None;
        }
        Some(turn.projection(self.windows.rect(id)?))
    }

    pub(super) fn window_input_point(
        &self,
        id: WindowId,
        at: Point<f64, GlobalLogical>,
    ) -> Option<Point<f64, GlobalLogical>> {
        match self.window_projection(id) {
            None => Some(at),
            Some(plane) => plane.inverse()?.map(at).ok(),
        }
    }

    /// The surface of shown window `id` under `at` on the desktop (by the surfaces' input
    /// regions), and where that surface's (0, 0) is.
    pub(super) fn surface_under(
        &self,
        id: WindowId,
        at: Point<f64, GlobalLogical>,
    ) -> Option<(WlSurface, Point<f64, GlobalLogical>)> {
        let record = self.windows.get(id)?;
        let geometry = self.geometry_corner(&record.window, self.windows.shown_at(id)?);
        let tree = surface_tree_origin(&record.window, geometry);
        // Popups are drawn above the turned plane, in desktop coordinates.
        let (surface, offset) = record
            .window
            .surface_under(
                (at.x() - tree.x(), at.y() - tree.y()),
                WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE,
            )
            .or_else(|| {
                if self.client_cutout_at(id, &record.window, at) {
                    return None;
                }
                let point = self.window_input_point(id, at)?;
                let local = (point.x() - tree.x(), point.y() - tree.y());
                if !self.fx.tilt(id).is_flat()
                    && let Some(plane) = self.window_projection(id)
                    && let Some(out) = self
                        .outputs
                        .lit()
                        .map(|(_, entry)| &entry.frame)
                        .find(|out| out.logical_rect().to_f64().contains_point(at))
                    && !projects(&plane, out, tree, record.window.bbox())
                    && self.input_clip_at(id, &record.window, at).is_none()
                {
                    let window = &record.window;
                    let color = super::color::planned_colors().window(window);
                    if !super::window_layers::needs_tilted_client_layer(window, &color) {
                        let root = window.toplevel()?.wl_surface();
                        return projected_surface_under(root, local.into(), tree, out, &plane);
                    }
                    // A composited layer is cropped to the client before projection.
                    if !window.geometry().to_f64().contains(local) {
                        return None;
                    }
                }
                record.window.surface_under(
                    local,
                    WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE,
                )
            })?;
        let offset = global_point_from_smithay(offset).to_f64();
        Some((
            surface,
            Point::new(tree.x() + offset.x(), tree.y() + offset.y()),
        ))
    }

    /// Where `surface`'s (0, 0) is on the desktop, if it is the toplevel surface or a popup
    /// surface of a shown window, or a layer surface or one of its popups' surface.
    pub(super) fn surface_origin(&self, surface: &WlSurface) -> Option<Point<f64, GlobalLogical>> {
        self.window_surface_origin(surface)
            .or_else(|| self.layer_surface_origin(surface))
    }

    /// Where `surface`'s (0, 0) is on the desktop, if it is the toplevel surface or a popup
    /// surface of a shown window.
    fn window_surface_origin(&self, surface: &WlSurface) -> Option<Point<f64, GlobalLogical>> {
        self.windows.shown().find_map(|(_, record, frame)| {
            let window = &record.window;
            let toplevel = window.toplevel()?.wl_surface();
            let tree = surface_tree_origin(window, self.geometry_corner(window, frame));
            if toplevel == surface {
                return Some(tree);
            }
            PopupManager::popups_for_surface(toplevel).find_map(|(popup, location)| {
                let offset = window.geometry().loc + location - popup.geometry().loc;
                (popup.wl_surface() == surface).then(|| {
                    Point::new(
                        tree.x() + f64::from(offset.x),
                        tree.y() + f64::from(offset.y),
                    )
                })
            })
        })
    }

    /// The window the policy focused.
    #[cfg(test)]
    pub(crate) fn window_focus(&self) -> Option<WindowId> {
        self.windows.focus()
    }

    /// What the client of `toplevel` says about it.
    pub(super) fn client_facts(&self, toplevel: &ToplevelSurface) -> ClientFacts {
        let (app_id, title) = with_states(toplevel.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|data| data.lock().ok())
                .map(|data| {
                    (
                        data.app_id.clone().unwrap_or_default(),
                        data.title.clone().unwrap_or_default(),
                    )
                })
                .unwrap_or_default()
        });
        let parent = toplevel.parent().and_then(|parent| self.window_of(&parent));
        let above = smithay::reexports::wayland_server::Resource::client(toplevel.wl_surface())
            .is_some_and(|client| ClientCaps::of(&client).contains(ClientCaps::PORTAL_DIALOG));
        ClientFacts {
            app_id,
            title,
            parent,
            above,
        }
    }

    pub(super) fn window_of(&self, surface: &WlSurface) -> Option<WindowId> {
        self.windows.iter().find_map(|(id, record)| {
            let toplevel = record.window.toplevel()?;
            (toplevel.wl_surface() == surface).then_some(id)
        })
    }
}

/// What kokeWM knows of `toplevel` on its first commit: what its client says, the size
/// it set (its window geometry), its minimum and maximum sizes (each only when set both
/// ways), and the size mode it asked for.
fn new_window(toplevel: &ToplevelSurface, facts: ClientFacts, requested: WindowMode) -> NewWindow {
    let cached = with_states(toplevel.wl_surface(), |states| {
        *states.cached_state.get::<SurfaceCachedState>().current()
    });
    let set = |size: smithay::utils::Size<i32, Logical>| {
        (size.w > 0 && size.h > 0)
            .then(|| Size::new(f64::from(size.w), f64::from(size.h)).ok())
            .flatten()
    };
    NewWindow {
        facts,
        size: cached.geometry.and_then(|geometry| set(geometry.size)),
        min_size: set(cached.min_size),
        max_size: set(cached.max_size),
        requested,
    }
}

/// The size of the window's geometry.
pub(super) fn geometry_size(window: &Window) -> Size<f64, GlobalLogical> {
    let size = window.geometry().size;
    Size::new(f64::from(size.w.max(0)), f64::from(size.h.max(0))).expect("a size not below 0")
}

/// The rectangle of `size` at `at`; at `at` alone if they make no rectangle.
fn at_size(
    at: Point<f64, GlobalLogical>,
    size: Size<f64, GlobalLogical>,
) -> Rect<f64, GlobalLogical> {
    Rect::new(at, size).unwrap_or_else(|_| {
        Rect::new(at, Size::new(0.0, 0.0).expect("a zero size")).expect("a finite point")
    })
}

/// The size inside a frame of `size` with `insets`: what its client is asked for (0, for the
/// client to choose, where the decoration takes it all).
fn inside(size: Size<f64, GlobalLogical>, insets: Insets) -> Size<f64, GlobalLogical> {
    let (w, h) = insets.extent();
    Size::new((size.w() - w).max(0.0), (size.h() - h).max(0.0)).expect("a size not below 0")
}

/// If the window is fullscreen, makes it cover the output of `frame`: its pending size
/// becomes the output's logical size. Returns the output's logical rectangle (its origin
/// without an output), where the window's geometry goes, if it is fullscreen.
fn cover_output(window: &Window, frame: Option<&OutputFrame>) -> Option<Rect<f64, GlobalLogical>> {
    let toplevel = window.toplevel()?;
    let size = frame.map(|frame| global_size_to_smithay(frame.logical_rect().size()));
    let fullscreen = toplevel.with_pending_state(|state| {
        let fullscreen = state.states.contains(xdg_toplevel::State::Fullscreen);
        if fullscreen {
            state.size = size;
        }
        fullscreen
    });
    fullscreen.then(|| {
        frame.map_or(
            at_size(
                Point::new(0.0, 0.0),
                Size::new(0.0, 0.0).expect("a zero size"),
            ),
            |frame| frame.logical_rect().to_f64(),
        )
    })
}

/// The logical rectangle of the output of `frame` in the coordinates of a surface tree that
/// starts at `tree` on the desktop. None if it cannot be expressed in Smithay's coordinates
/// (a window that far away is on no output).
fn output_in_tree(
    frame: &OutputFrame,
    tree: Point<f64, GlobalLogical>,
) -> Option<Rectangle<i32, Logical>> {
    let corner = frame.origin().to_f64();
    let at =
        global_point_to_smithay_rounded(Point::new(corner.x() - tree.x(), corner.y() - tree.y()))
            .ok()?;
    let size = global_size_to_smithay(frame.logical_rect().size());
    Some(Rectangle::new(at, size))
}

/// Where the window's surface tree starts on the desktop: its geometry's corner is at
/// `loc`.
fn surface_tree_origin(
    window: &Window,
    loc: Point<f64, GlobalLogical>,
) -> Point<f64, GlobalLogical> {
    let geometry = global_point_from_smithay(window.geometry().loc).to_f64();
    Point::new(loc.x() - geometry.x(), loc.y() - geometry.y())
}

fn projects(
    plane: &Homography<GlobalLogical, GlobalLogical>,
    out: &OutputFrame,
    tree: Point<f64, GlobalLogical>,
    bounds: Rectangle<i32, Logical>,
) -> bool {
    use crate::geom_bridge::{point_from_smithay, point_to_smithay, render_scale_to_smithay};

    // Smithay snaps both edges relative to the same physical tree origin.
    let Ok(base) = out.snap(tree) else {
        return false;
    };
    let scale = render_scale_to_smithay(out.scale());
    let start = point_to_smithay(base).to_f64() + bounds.loc.to_f64().to_physical(scale);
    let end = start + bounds.size.to_f64().to_physical(scale).to_point();
    let a = out.physical_to_global(point_from_smithay(start.to_i32_round()));
    let b = out.physical_to_global(point_from_smithay(end.to_i32_round()));
    Rect::from_edges(a.x(), a.y(), b.x(), b.y()).is_ok_and(|rect| plane.project(rect).is_ok())
}

/// If a tree crosses the near plane, the renderer skips individual surfaces whose
/// corners cannot project. Ask Smithay about the remaining input regions in paint order.
fn projected_surface_under(
    root: &WlSurface,
    point: smithay::utils::Point<f64, Logical>,
    tree: Point<f64, GlobalLogical>,
    out: &OutputFrame,
    plane: &Homography<GlobalLogical, GlobalLogical>,
) -> Option<(WlSurface, smithay::utils::Point<i32, Logical>)> {
    use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
    use smithay::desktop::utils::under_from_surface_tree;
    use smithay::wayland::compositor::{SurfaceData, TraversalAction, with_surface_tree_downward};

    let view = |states: &SurfaceData| {
        states
            .data_map
            .get::<RendererSurfaceStateUserData>()?
            .lock()
            .ok()?
            .view()
    };
    let mut candidates = Vec::new();
    with_surface_tree_downward(
        root,
        smithay::utils::Point::<i32, Logical>::default(),
        |_, states, &parent| match view(states) {
            Some(view) => TraversalAction::DoChildren(parent + view.offset),
            None => TraversalAction::SkipChildren,
        },
        |surface, states, &parent| {
            if let Some(view) = view(states) {
                let bounds = Rectangle::new(parent + view.offset, view.dst);
                if bounds.to_f64().contains(point) && projects(plane, out, tree, bounds) {
                    candidates.push((surface.clone(), parent));
                }
            }
        },
        |_, _, _| true,
    );
    candidates.into_iter().find_map(|(surface, parent)| {
        under_from_surface_tree(&surface, point, parent, WindowSurfaceType::TOPLEVEL)
    })
}

/// The surface at the root of `surface`'s subsurface tree.
pub(super) fn root_surface(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    root
}

pub(super) fn has_buffer(record: &WindowRecord) -> bool {
    record.window.toplevel().is_some_and(|toplevel| {
        with_renderer_surface_state(toplevel.wl_surface(), |state| state.buffer().is_some())
            .unwrap_or(false)
    })
}

#[cfg(all(test, feature = "testkit"))]
mod tests {
    use koke_geom::{GlobalLogical, OutputFrame, Point, Rect, Scale120, Size, Transform};
    use smithay::utils::Rectangle;

    use crate::app::policy::bridge::Effect;
    use crate::testkit::client::{ClientToplevel, ShmContents, TestClient};
    use crate::testkit::fixture::Fixture;
    use crate::wm::WindowId;
    use crate::wm::ops::WmOp;

    /// The wl_output names of the outputs of `Fixture::two_outputs`: the left one at 1.5
    /// (1280x800 logical at the origin) and the right one at 1 (from x = 1280).
    const LEFT: &str = "fixture-1";
    const RIGHT: &str = "fixture-2";

    /// A buffer wider than the left output: a window mapped at the origin with it reaches
    /// into the right one.
    const WIDE: ShmContents = ShmContents::SizedPattern {
        width: 1400,
        height: 48,
    };

    /// The frame of an untransformed `mode` output at `scale` (a wire value) at the origin.
    fn frame(mode: (i32, i32), scale: u32) -> OutputFrame {
        frame_at((0, 0), mode, scale)
    }

    /// Like [`frame`], with the output's corner at `origin`.
    fn frame_at(origin: (i32, i32), mode: (i32, i32), scale: u32) -> OutputFrame {
        OutputFrame::new(
            Point::new(origin.0, origin.1),
            Size::new(mode.0, mode.1).expect("a valid size"),
            Scale120::from_wire(scale).expect("a valid scale"),
            Transform::Normal,
        )
        .expect("a valid frame")
    }

    /// The fixture's only window.
    fn only_window(fixture: &Fixture) -> WindowId {
        let windows = fixture.state().windows();
        assert_eq!(windows.len(), 1, "one window");
        windows.iter().map(|(id, _)| id).next().expect("one window")
    }

    /// Maps a toplevel with a [`WIDE`] buffer: at the origin, on the border of the two
    /// outputs of `Fixture::two_outputs`.
    fn map_wide(fixture: &mut Fixture, client: &mut TestClient) -> ClientToplevel {
        fixture
            .map_toplevel_with(client, WIDE, |_, _| Ok(()))
            .expect("a mapped toplevel")
    }

    /// Moves the fixture's only window to `loc` at its size, as a policy's place command
    /// does, and lets its client see what follows.
    fn move_only_window(fixture: &mut Fixture, client: &mut TestClient, loc: (f64, f64)) {
        let id = only_window(fixture);
        let size = fixture.state().windows().world().windows[0].rect.size();
        let rect = Rect::new(Point::new(loc.0, loc.1), size).expect("a rect");
        fixture
            .state_mut()
            .apply_effect(Effect::Wm(WmOp::Place(id, rect)));
        fixture.roundtrip(client).expect("a roundtrip");
    }

    /// Where the mapped windows are, front to back.
    fn shown_at(fixture: &Fixture) -> Vec<Point<f64, GlobalLogical>> {
        let snapshot = fixture.state().scene_snapshot();
        snapshot.windows.iter().map(|w| w.loc).collect()
    }

    /// The ids of the windows, in the order they were added (none was removed before).
    fn window_ids(fixture: &Fixture) -> Vec<WindowId> {
        fixture.state().windows().iter().map(|(id, _)| id).collect()
    }

    /// Maps a dialog of `parent`, named before its first commit as toolkits do.
    fn map_dialog(
        fixture: &mut Fixture,
        client: &mut TestClient,
        parent: ClientToplevel,
    ) -> ClientToplevel {
        let dialog = client.create_toplevel_without_commit().expect("a toplevel");
        client.set_parent(dialog, parent).expect("a request");
        client.commit(dialog).expect("the initial commit");
        fixture.roundtrip(client).expect("a roundtrip");
        client.ack_configure_and_attach(dialog).expect("mapped");
        fixture.roundtrip(client).expect("a roundtrip");
        dialog
    }

    /// The parent the window manager knows of mapped window `id`.
    fn known_parent(fixture: &Fixture, id: WindowId) -> Option<WindowId> {
        let world = fixture.state().windows().world();
        let view = world.windows.iter().find(|w| w.id == id).expect("mapped");
        view.facts.parent
    }

    /// The policy places a new window at the first free step of its cascade: a window that
    /// closed leaves its step to the next new one.
    #[test]
    fn a_new_window_takes_the_first_free_step_of_the_cascade() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let first = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        client.destroy_toplevel(first).expect("destroyed");
        fixture.roundtrip(&mut client).expect("a roundtrip");

        fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");

        assert_eq!(
            shown_at(&fixture),
            [Point::new(0.0, 0.0), Point::new(32.0, 32.0)],
            "the new window in front, at the step the closed one left"
        );
    }

    /// The cascade starts at the top left of the output (here moved off the origin).
    #[test]
    fn a_new_window_goes_to_the_top_left_of_its_output() {
        let mut fixture = Fixture::new().expect("a fixture");
        let moved = OutputFrame::new(
            Point::new(100, 50),
            Size::new(1280, 800).expect("a valid size"),
            Scale120::ONE,
            Transform::Normal,
        )
        .expect("a valid frame");
        fixture.change_output(moved);
        let mut client = fixture.connect().expect("a client");

        fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");

        assert_eq!(shown_at(&fixture), [Point::new(100.0, 50.0)]);
    }

    /// A dialog goes over its parent (a step into it, before it has a size), not onto the
    /// next step of the cascade, and in front with its parent right behind it (S6b).
    #[test]
    fn a_dialog_opens_over_its_parent() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let parent = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");

        let dialog = client.create_toplevel_without_commit().expect("a toplevel");
        client.set_parent(dialog, parent).expect("a request");
        client.commit(dialog).expect("the initial commit");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        client.ack_configure_and_attach(dialog).expect("mapped");
        fixture.roundtrip(&mut client).expect("a roundtrip");

        assert_eq!(
            shown_at(&fixture),
            [
                Point::new(32.0, 32.0),
                Point::new(0.0, 0.0),
                Point::new(32.0, 32.0)
            ],
            "the dialog a step into its parent at the origin, not at the free step (64, 64)"
        );
    }

    /// A window that becomes a dialog once it is shown (`set_parent` without a commit)
    /// joins its parent's family in the stack at once (`wm::Stack`: where the family's
    /// front-most member is), and the outputs draw it so.
    #[test]
    fn a_window_that_becomes_a_dialog_goes_right_in_front_of_its_parent() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let dialog = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let parent = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let [d, x, p] = window_ids(&fixture)[..] else {
            panic!("three windows");
        };
        assert_eq!(fixture.state().windows().world().stack, [p, x, d]);
        fixture.state_mut().take_redraw();

        client.set_parent(dialog, parent).expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");

        assert_eq!(fixture.state().windows().world().stack, [d, p, x]);
        assert!(
            fixture
                .state_mut()
                .take_redraw()
                .iteration_damage()
                .is_some()
        );
    }

    /// B6-02, xdg-shell's set_parent: the dialogs of a window that unmaps become dialogs of
    /// its parent (of G's dialog P, C becomes G's), also for their client's later commits;
    /// P mapped again is no parent of C, and goes in front of G's family.
    #[test]
    fn a_dialog_of_an_unmapped_window_becomes_a_dialog_of_its_parent() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let g = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let p = map_dialog(&mut fixture, &mut client, g);
        let c = map_dialog(&mut fixture, &mut client, p);
        let [idg, idp, idc] = window_ids(&fixture)[..] else {
            panic!("three windows");
        };

        client.unmap(p).expect("unmapped");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(known_parent(&fixture, idc), Some(idg));
        assert!(fixture.state().windows().is_dialog_of(idc, idg));

        client.commit(c).expect("a commit");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(
            known_parent(&fixture, idc),
            Some(idg),
            "the client's role names G too"
        );

        client.ack_configure_and_attach(p).expect("mapped again");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert!(!fixture.state().windows().is_dialog_of(idc, idp));
        assert_eq!(fixture.state().windows().world().stack, [idp, idc, idg]);
    }

    /// B6-02: the dialogs of a window that is destroyed become dialogs of its parent too,
    /// also for their client's later commits.
    #[test]
    fn a_dialog_of_a_destroyed_window_becomes_a_dialog_of_its_parent() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let g = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let p = map_dialog(&mut fixture, &mut client, g);
        let c = map_dialog(&mut fixture, &mut client, p);
        let [idg, _, idc] = window_ids(&fixture)[..] else {
            panic!("three windows");
        };

        client.destroy_toplevel(p).expect("destroyed");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(known_parent(&fixture, idc), Some(idg));
        assert!(fixture.state().windows().is_dialog_of(idc, idg));

        client.commit(c).expect("a commit");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(
            known_parent(&fixture, idc),
            Some(idg),
            "the client's role names G too"
        );
        assert_eq!(fixture.state().windows().world().stack, [idc, idg]);
    }

    /// B6-02: a client with dialogs of dialogs goes, its toplevels and surfaces destroyed in
    /// whatever order Smithay takes them while the dialogs are handed up: its windows leave
    /// cleanly, and another client's stays.
    #[test]
    fn a_client_with_dialogs_of_dialogs_disconnects() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut other = fixture.connect().expect("a client");
        fixture.map_toplevel(&mut other).expect("a mapped toplevel");
        let mut client = fixture.connect().expect("a client");
        let g = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let p = map_dialog(&mut fixture, &mut client, g);
        map_dialog(&mut fixture, &mut client, p);

        fixture.disconnect(client).expect("disconnected");

        let windows = fixture.state().windows();
        assert_eq!(windows.len(), 1);
        windows.verify_invariants().expect("the invariants hold");
    }

    /// B6-02: a window that unmapped is no parent of its former dialogs, so its client may
    /// make it a dialog of one of them (Smithay saw a loop through the former link and cut
    /// the client with `invalid_parent`).
    #[test]
    fn an_unmapped_window_may_become_a_dialog_of_its_former_dialog() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let p = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let c = map_dialog(&mut fixture, &mut client, p);
        let [idp, idc] = window_ids(&fixture)[..] else {
            panic!("two windows");
        };
        client.unmap(p).expect("unmapped");
        fixture.roundtrip(&mut client).expect("a roundtrip");

        client.set_parent(p, c).expect("a request");
        fixture
            .roundtrip(&mut client)
            .expect("no protocol error: a roundtrip");

        assert_eq!(known_parent(&fixture, idc), None);
        assert!(fixture.state().windows().is_dialog_of(idp, idc));
    }

    /// A new window takes the policy's focus; when it goes, the focus goes back to the
    /// window focused before, and to none when no mapped window is left.
    #[test]
    fn a_new_window_takes_the_focus_which_goes_back_when_it_goes() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let first = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let second = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let ids = window_ids(&fixture);
        assert_eq!(fixture.state().window_focus(), Some(ids[1]));

        client.destroy_toplevel(second).expect("destroyed");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(fixture.state().window_focus(), Some(ids[0]));

        client.unmap(first).expect("unmapped");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(fixture.state().window_focus(), None);
    }

    #[test]
    fn mapped_windows_go_where_the_policy_puts_them_and_later_ones_are_in_front() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let first = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let unmapped = client.create_toplevel().expect("a toplevel");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        let second = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");

        let snapshot = fixture.state().scene_snapshot();
        let locs: Vec<Point<f64, _>> = snapshot.windows.iter().map(|w| w.loc).collect();
        assert_eq!(
            locs,
            [Point::new(32.0, 32.0), Point::new(0.0, 0.0)],
            "front to back; the unmapped window is not shown"
        );

        client.unmap(first).expect("unmapped");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(fixture.state().scene_snapshot().windows.len(), 1);

        assert!(
            client.is_configured(first),
            "an unmapped toplevel is configured again"
        );
        client
            .ack_configure_and_attach_shm(first, ShmContents::Zero)
            .expect("mapped again");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        let snapshot = fixture.state().scene_snapshot();
        let locs: Vec<Point<f64, _>> = snapshot.windows.iter().map(|w| w.loc).collect();
        assert_eq!(
            locs,
            [Point::new(0.0, 0.0), Point::new(32.0, 32.0)],
            "a remapped window keeps its place and comes to the front"
        );
        let _ = (unmapped, second);
    }

    #[test]
    fn a_window_is_its_buffer_over_its_buffer_scale() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        fixture
            .map_toplevel_with(&mut client, ShmContents::Pattern, |c, t| {
                c.set_buffer_scale(t, 2)
            })
            .expect("a mapped toplevel");

        let windows = fixture.state().windows();
        let (_, record) = windows.iter().next().expect("one window");
        let size = record.window().geometry().size;
        assert_eq!((size.w, size.h), (32, 24), "the 64x48 buffer at scale 2");
    }

    /// A client picks its buffer scale from the outputs its surface is on: the surface
    /// enters the output when it maps, and stays on it when the output's scale changes.
    #[test]
    fn a_mapped_surface_is_on_the_output_and_sees_its_scale_change() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = client.create_toplevel().expect("a toplevel");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert!(
            client.entered_output_scales(toplevel).is_empty(),
            "not before the map"
        );

        client.ack_configure_and_attach(toplevel).expect("mapped");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(client.entered_output_scales(toplevel), [1]);

        fixture.change_output(frame((1280, 800), 180));
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(
            client.entered_output_scales(toplevel),
            [2],
            "1.5 rounded up"
        );
    }

    /// The surfaces of mapped windows follow the outputs' changes: they leave an output that
    /// no longer overlaps them, and enter it again when it does. (A window stays on its own
    /// output, which an output change never leaves it off: m2-plan O2b.)
    #[test]
    fn surfaces_leave_and_enter_the_output_as_it_changes() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let id = only_window(&fixture);
        let size = fixture.state().windows().rect(id).expect("placed").size();
        let across = Rect::new(Point::new(1240.0, 100.0), size).expect("a rect");
        fixture
            .state_mut()
            .apply_effect(Effect::Wm(WmOp::Place(id, across)));
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(
            client.entered_output_names(toplevel),
            ["fixture-1", "fixture-2"],
            "across the seam"
        );
        let right = fixture.output_ids()[1];

        fixture.change_output_of(right, frame_at((1320, 0), (1280, 800), 120));
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(
            client.entered_output_names(toplevel),
            ["fixture-1"],
            "the right output no longer overlaps it"
        );

        fixture.change_output_of(right, frame_at((1280, 0), (1280, 800), 120));
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(
            client.entered_output_names(toplevel),
            ["fixture-1", "fixture-2"]
        );
    }

    /// The commits of a desynchronized subsurface apply on their own: the window's bounds
    /// grow to cover the subsurface's new buffer, and the subsurface enters the output.
    #[test]
    fn a_desynchronized_subsurface_commit_updates_its_window() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let subsurface = client
            .create_subsurface(toplevel, (64, 0))
            .expect("a subsurface");
        client.commit(toplevel).expect("committed");
        fixture.roundtrip(&mut client).expect("a roundtrip");

        client
            .attach_subsurface_shm(subsurface, ShmContents::Zero)
            .expect("committed");
        fixture.roundtrip(&mut client).expect("a roundtrip");

        assert_eq!(client.subsurface_output_scales(subsurface), [1]);
        let windows = fixture.state().windows();
        let (_, record) = windows.iter().next().expect("one window");
        assert_eq!(
            record.window().bbox(),
            Rectangle::new((0, 0).into(), (128, 48).into()),
            "the 64x48 toplevel and the 64x48 subsurface right of it"
        );
    }

    /// A window on the border of two outputs is on both: its surface enters each, and its
    /// client sees both scales (1 and 1.5 rounded up: the window's output, the left one it is
    /// mostly on, entered last).
    #[test]
    fn a_window_on_the_border_enters_both_outputs() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");

        let toplevel = map_wide(&mut fixture, &mut client);

        assert_eq!(client.entered_output_names(toplevel), [LEFT, RIGHT]);
        assert_eq!(client.entered_output_scales(toplevel), [1, 2]);
        assert_eq!(
            client.last_entered_output_name(toplevel).as_deref(),
            Some(LEFT)
        );
    }

    /// A window moved onto the border enters the output it reaches; moved fully onto one
    /// output, it leaves the other. Touching an output's edge is not being on it.
    #[test]
    fn a_window_moved_fully_onto_one_output_leaves_the_other() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        assert_eq!(client.entered_output_names(toplevel), [LEFT]);

        move_only_window(&mut fixture, &mut client, (1250.0, 100.0));
        assert_eq!(
            client.entered_output_names(toplevel),
            [LEFT, RIGHT],
            "64 wide from x = 1250"
        );

        move_only_window(&mut fixture, &mut client, (1280.0, 100.0));
        assert_eq!(client.entered_output_names(toplevel), [RIGHT]);

        move_only_window(&mut fixture, &mut client, (1216.0, 100.0));
        assert_eq!(
            client.entered_output_names(toplevel),
            [LEFT],
            "1216 + 64 ends at the border"
        );
    }

    /// S6a's s6-media: mpv takes the output its surface entered last as its own (that
    /// output's refresh is its display rate), while the window's output paces it (frame
    /// callbacks, fifo, presentation feedback) and gives its scale. Where the two differed, on
    /// the border, mpv played 2.4 times too fast or too slowly and missed a frame several
    /// times a second. At each step of a sweep across the border and back, the window's
    /// output is the one its surface entered last.
    #[test]
    fn the_windows_output_is_the_one_its_surface_entered_last() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let narrow = ShmContents::SizedPattern {
            width: 400,
            height: 48,
        };
        let toplevel = fixture
            .map_toplevel_with(&mut client, narrow, |_, _| Ok(()))
            .expect("a mapped toplevel");
        let id = only_window(&fixture);
        let right: Vec<f64> = (0..=18).map(|k| 900.0 + 25.0 * f64::from(k)).collect();
        let sweep = right.iter().chain(right.iter().rev());

        for &x in sweep {
            move_only_window(&mut fixture, &mut client, (x, 100.0));
            let state = fixture.state();
            let output = state.window_output(id).expect("the window's output");
            let name = state.outputs.get(output).expect("an output").output.name();
            assert_eq!(
                client.last_entered_output_name(toplevel),
                Some(name),
                "at x = {x}, on {:?}",
                client.entered_output_names(toplevel)
            );
        }
    }

    /// A fullscreen window covers its output: made fullscreen on the border (more of it on
    /// the right, but not enough to leave the left output it was on), it covers the left one
    /// and leaves the other once its client took the output's size (Note 4, 2026-11-16).
    #[test]
    fn a_window_made_fullscreen_leaves_the_other_output() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        move_only_window(&mut fixture, &mut client, (1250.0, 100.0));
        assert_eq!(client.entered_output_names(toplevel), [LEFT, RIGHT]);

        client.set_fullscreen(toplevel).expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(
            client.entered_output_names(toplevel),
            [LEFT, RIGHT],
            "where it was until its client takes the size"
        );
        take_fullscreen(&mut fixture, &mut client, toplevel);

        assert_eq!(client.entered_output_names(toplevel), [LEFT]);
    }

    /// Acknowledges `toplevel`'s fullscreen configure with a commit: the window covers its
    /// output then.
    fn take_fullscreen(fixture: &mut Fixture, client: &mut TestClient, toplevel: ClientToplevel) {
        client.ack_configure_and_attach(toplevel).expect("acked");
        fixture.roundtrip(client).expect("a roundtrip");
    }

    /// The last configure of `toplevel`: whether fullscreen, and its size.
    fn fullscreen_size(client: &TestClient, toplevel: ClientToplevel) -> (bool, (i32, i32)) {
        let configure = client.last_configure(toplevel).expect("a configure");
        (configure.fullscreen, configure.size)
    }

    /// A window made fullscreen on the second output covers that output (B1), not the
    /// first.
    #[test]
    fn a_window_made_fullscreen_on_the_second_output_covers_it() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        move_only_window(&mut fixture, &mut client, (1300.0, 100.0));

        client.set_fullscreen(toplevel).expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(fullscreen_size(&client, toplevel), (true, (1280, 800)));
        take_fullscreen(&mut fixture, &mut client, toplevel);

        assert_eq!(shown_at(&fixture), [Point::new(1280.0, 0.0)]);
        assert_eq!(client.entered_output_names(toplevel), [RIGHT]);
    }

    /// A client may name the output to be fullscreen on: the window covers it, wherever it
    /// was.
    #[test]
    fn a_window_made_fullscreen_on_a_named_output_covers_it() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        assert_eq!(client.entered_output_names(toplevel), [LEFT]);

        client
            .set_fullscreen_on(toplevel, RIGHT)
            .expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(fullscreen_size(&client, toplevel), (true, (1280, 800)));
        take_fullscreen(&mut fixture, &mut client, toplevel);

        assert_eq!(shown_at(&fixture), [Point::new(1280.0, 0.0)]);
        assert_eq!(client.entered_output_names(toplevel), [RIGHT]);
    }

    #[test]
    fn an_unprojectable_child_does_not_hide_the_surface_under_it_from_clicks() {
        let mut fixture = Fixture::two_outputs().unwrap();
        let mut client = fixture.connect().unwrap();
        let top = fixture.map_toplevel(&mut client).unwrap();
        client.set_window_geometry(top, [0, 0, 64, 48]).unwrap();
        let child = client.create_subsurface(top, (-561, 0)).unwrap();
        client
            .attach_subsurface_shm(
                child,
                ShmContents::White {
                    width: 650,
                    height: 48,
                },
            )
            .unwrap();
        client.commit(top).unwrap();
        fixture.roundtrip(&mut client).unwrap();
        fixture.pointer_at(32.0, 24.0);
        fixture.roundtrip(&mut client).unwrap();
        assert_eq!(client.pointer_focus(), Some(child.into()));

        let id = only_window(&fixture);
        // At scale 1.5 the left edge snaps to -561 1/3, past the near plane at -561.2.
        let tilt = crate::fx::Tilt::default().rotated((512.0_f64 / 593.2).asin(), 0.0);
        fixture.state_mut().fx_mut().set_tilt(id, tilt);
        fixture.click(32.0, 24.0);
        fixture.roundtrip(&mut client).unwrap();
        assert_eq!(client.pointer_focus(), Some(top.into()));
    }

    #[test]
    fn a_turned_fullscreen_window_takes_input_above_the_next_outputs_panel() {
        use crate::app::focus::{FocusTarget, Hit};
        use crate::testkit::client::LayerSpec;
        use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;

        let mut fixture = Fixture::two_outputs().unwrap();
        let right = fixture.output_ids()[1];
        let area = fixture
            .state()
            .output_frame(right)
            .unwrap()
            .logical_rect()
            .to_f64();
        let mut shell = fixture.connect().unwrap();
        let panel = shell
            .create_layer_surface(&LayerSpec::top_panel(Layer::Top, 100).on(RIGHT))
            .unwrap();
        fixture.roundtrip(&mut shell).unwrap();
        shell.ack_layer_and_attach(panel).unwrap();
        fixture.roundtrip(&mut shell).unwrap();
        let mut client = fixture.connect().unwrap();
        let video = fixture.map_toplevel(&mut client).unwrap();
        client.set_fullscreen_on(video, LEFT).unwrap();
        fixture.roundtrip(&mut client).unwrap();
        client
            .ack_configure_and_attach_shm(
                video,
                ShmContents::White {
                    width: 1280,
                    height: 800,
                },
            )
            .unwrap();
        fixture.roundtrip(&mut client).unwrap();
        let id = only_window(&fixture);
        let state = fixture.state_mut();
        let covered = Point::new(1290.0, 90.0);
        assert!(!state.has_front_fullscreen(&area));
        assert!(matches!(
            state.hit(covered),
            Some(Hit::Surface {
                target: FocusTarget::Layer(_),
                ..
            })
        ));

        state.fx_mut().set_rotation(id, 0.1);
        assert_eq!(state.scene_for(right).fullscreen, 1);
        assert_eq!(state.front_fullscreen(&area), [id]);
        assert!(state.has_front_fullscreen(&area));
        assert!(matches!(
            state.hit(covered),
            Some(Hit::Surface { target: FocusTarget::Window(w), .. }) if w == id
        ));
        assert!(matches!(
            state.hit(Point::new(1290.0, 10.0)),
            Some(Hit::Surface {
                target: FocusTarget::Layer(_),
                ..
            })
        ));
    }

    /// A fullscreen window follows the changes of its own output.
    #[test]
    fn a_fullscreen_window_follows_its_own_output() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        client
            .set_fullscreen_on(toplevel, RIGHT)
            .expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        take_fullscreen(&mut fixture, &mut client, toplevel);
        let right = fixture.output_ids()[1];

        fixture.change_output_of(right, frame_at((1280, 0), (1920, 1080), 120));
        fixture.roundtrip(&mut client).expect("a roundtrip");

        assert_eq!(fullscreen_size(&client, toplevel), (true, (1920, 1080)));
        assert_eq!(shown_at(&fixture), [Point::new(1280.0, 0.0)]);
    }

    /// When its output goes, a fullscreen window covers the remaining one.
    #[test]
    fn a_fullscreen_window_whose_output_goes_covers_the_remaining_one() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        client
            .set_fullscreen_on(toplevel, RIGHT)
            .expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        take_fullscreen(&mut fixture, &mut client, toplevel);
        let right = fixture.output_ids()[1];

        fixture.remove_output(right);
        fixture.roundtrip(&mut client).expect("a roundtrip");

        assert_eq!(fullscreen_size(&client, toplevel), (true, (1280, 800)));
        assert_eq!(shown_at(&fixture), [Point::new(0.0, 0.0)]);
        assert_eq!(client.entered_output_names(toplevel), [LEFT]);
    }

    /// A window made fullscreen on another output goes back to its own place, on its own
    /// output, when it leaves fullscreen.
    #[test]
    fn a_window_fullscreen_on_another_output_goes_back_to_its_own() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        move_only_window(&mut fixture, &mut client, (100.0, 100.0));
        client
            .set_fullscreen_on(toplevel, RIGHT)
            .expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        take_fullscreen(&mut fixture, &mut client, toplevel);
        assert_eq!(shown_at(&fixture), [Point::new(1280.0, 0.0)]);

        client.unset_fullscreen(toplevel).expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        take_fullscreen(&mut fixture, &mut client, toplevel);

        assert_eq!(shown_at(&fixture), [Point::new(100.0, 100.0)]);
        assert_eq!(client.entered_output_names(toplevel), [LEFT]);
    }

    /// The output a window was made fullscreen on goes before its client took the size: the
    /// window covers the remaining output (the cover it waited to take is not where it goes).
    #[test]
    fn a_fullscreen_window_whose_output_goes_before_it_took_the_size_covers_the_remaining_one() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        client
            .set_fullscreen_on(toplevel, RIGHT)
            .expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        let right = fixture.output_ids()[1];

        fixture.remove_output(right);
        fixture.roundtrip(&mut client).expect("a roundtrip");
        take_fullscreen(&mut fixture, &mut client, toplevel);

        assert_eq!(fullscreen_size(&client, toplevel), (true, (1280, 800)));
        assert_eq!(shown_at(&fixture), [Point::new(0.0, 0.0)]);
        assert_eq!(client.entered_output_names(toplevel), [LEFT]);
    }

    /// The output a window was made fullscreen on changes before its client took the size:
    /// the window covers that output as it is now.
    #[test]
    fn a_fullscreen_window_whose_output_changes_before_it_took_the_size_covers_it() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        client
            .set_fullscreen_on(toplevel, RIGHT)
            .expect("a request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        let right = fixture.output_ids()[1];

        fixture.change_output_of(right, frame_at((1280, 0), (1920, 1080), 120));
        fixture.roundtrip(&mut client).expect("a roundtrip");
        take_fullscreen(&mut fixture, &mut client, toplevel);

        assert_eq!(fullscreen_size(&client, toplevel), (true, (1920, 1080)));
        assert_eq!(shown_at(&fixture), [Point::new(1280.0, 0.0)]);
        assert_eq!(client.entered_output_names(toplevel), [RIGHT]);
    }

    /// Each output's scene holds the windows shown on it, a window on the border in both,
    /// and the cursor where the pointer is.
    #[test]
    fn each_outputs_scene_holds_the_windows_on_it() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        map_wide(&mut fixture, &mut client);
        fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let small = window_ids(&fixture)[1];
        let rect = Rect::new(
            Point::new(1400.0, 300.0),
            Size::new(64.0, 48.0).expect("a size"),
        )
        .expect("a rect");
        fixture
            .state_mut()
            .apply_effect(Effect::Wm(WmOp::Place(small, rect)));
        fixture.roundtrip(&mut client).expect("a roundtrip");
        let [left, right] = fixture.output_ids()[..] else {
            panic!("two outputs");
        };
        fixture.pointer_at(1500.0, 600.0);

        let scene = |fixture: &mut Fixture, id| {
            let scene = fixture.state_mut().scene_for(id);
            let locs: Vec<Point<f64, GlobalLogical>> =
                scene.windows.iter().map(|w| w.loc).collect();
            (locs, scene.cursor.is_some())
        };
        assert_eq!(
            scene(&mut fixture, left),
            (vec![Point::new(0.0, 0.0)], false),
            "the wide window, not the small one; no cursor"
        );
        assert_eq!(
            scene(&mut fixture, right),
            (vec![Point::new(1400.0, 300.0), Point::new(0.0, 0.0)], true),
            "both, front to back, and the cursor"
        );
    }

    /// An unmapped window is on no output; mapped again, it is on the outputs it overlaps.
    #[test]
    fn an_unmapped_window_leaves_every_output() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = map_wide(&mut fixture, &mut client);

        client.unmap(toplevel).expect("unmapped");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert!(client.entered_output_names(toplevel).is_empty());

        client
            .ack_configure_and_attach_shm(toplevel, WIDE)
            .expect("mapped again");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(client.entered_output_names(toplevel), [LEFT, RIGHT]);
    }

    /// A window the policy minimizes is not drawn, so it is on no output; restored, it is on
    /// the outputs it overlaps again.
    #[test]
    fn a_minimized_window_leaves_every_output() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = map_wide(&mut fixture, &mut client);
        let id = only_window(&fixture);

        fixture
            .state_mut()
            .apply_effect(Effect::Wm(WmOp::SetMinimized(id, true)));
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert!(client.entered_output_names(toplevel).is_empty());

        fixture
            .state_mut()
            .apply_effect(Effect::Wm(WmOp::SetMinimized(id, false)));
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(client.entered_output_names(toplevel), [LEFT, RIGHT]);
    }

    /// A surface whose toplevel role goes is no longer a window's: it lives on, on no
    /// output.
    #[test]
    fn a_surface_whose_toplevel_role_goes_leaves_every_output() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = map_wide(&mut fixture, &mut client);

        client.destroy_role(toplevel).expect("the role destroyed");
        fixture.roundtrip(&mut client).expect("a roundtrip");

        assert!(client.entered_output_names(toplevel).is_empty());
    }

    /// When an output goes, the surfaces on it leave it, and do not enter it again when
    /// their window changes.
    #[test]
    fn a_removed_output_is_left_and_not_entered_again() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = map_wide(&mut fixture, &mut client);
        assert_eq!(client.entered_output_names(toplevel), [LEFT, RIGHT]);

        let right = fixture.output_ids()[1];
        fixture.remove_output(right);
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(client.entered_output_names(toplevel), [LEFT]);

        client.attach_shm(toplevel, WIDE).expect("a new buffer");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(client.entered_output_names(toplevel), [LEFT]);
    }

    /// The surfaces follow every output's changes: they leave an output moved away from
    /// them, and enter it again when it comes back.
    #[test]
    fn an_output_moved_away_from_a_window_is_left() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = map_wide(&mut fixture, &mut client);
        let right = fixture.output_ids()[1];

        fixture.change_output_of(right, frame_at((2000, 0), (1280, 800), 120));
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(client.entered_output_names(toplevel), [LEFT]);

        fixture.change_output_of(right, frame_at((1280, 0), (1280, 800), 120));
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(client.entered_output_names(toplevel), [LEFT, RIGHT]);
    }

    /// Each surface of a window is on the outputs it overlaps: a subsurface that reaches
    /// over the border is on both outputs while its toplevel is on the left one only.
    #[test]
    fn each_surface_of_a_window_is_on_the_outputs_it_overlaps() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        move_only_window(&mut fixture, &mut client, (1200.0, 100.0));
        let subsurface = client
            .create_subsurface(toplevel, (64, 0))
            .expect("a subsurface");
        client.commit(toplevel).expect("committed");
        fixture.roundtrip(&mut client).expect("a roundtrip");

        client
            .attach_subsurface_shm(subsurface, ShmContents::Zero)
            .expect("committed");
        fixture.roundtrip(&mut client).expect("a roundtrip");

        assert_eq!(
            client.entered_output_names(toplevel),
            [LEFT],
            "from x = 1200 to 1264"
        );
        assert_eq!(
            client.subsurface_output_names(subsurface),
            [LEFT, RIGHT],
            "from x = 1264 to 1328"
        );
    }

    /// New windows go to the first output: once the left output goes, to the right one.
    #[test]
    fn new_windows_are_placed_on_the_first_output() {
        let mut fixture = Fixture::two_outputs().expect("a fixture");
        let left = fixture.output_ids()[0];
        fixture.remove_output(left);
        let mut client = fixture.connect().expect("a client");

        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");

        let snapshot = fixture.state().scene_snapshot();
        assert_eq!(snapshot.windows[0].loc, Point::new(1280.0, 0.0));
        assert_eq!(client.entered_output_names(toplevel), [RIGHT]);
    }

    #[test]
    fn frame_callbacks_are_answered() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        let toplevel = fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        client.request_frame(toplevel).expect("a frame request");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        assert_eq!(client.frames_done(toplevel), 0);

        let id = fixture.output_id();
        let now = koke_time::Clock::now(&crate::app::clock::MonotonicClock);
        fixture.state_mut().send_frame_callbacks(id, now, None);
        fixture.roundtrip(&mut client).expect("a roundtrip");

        assert_eq!(client.frames_done(toplevel), 1);
    }
}

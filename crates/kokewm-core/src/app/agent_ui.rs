// SPDX-License-Identifier: GPL-3.0-or-later
//! Trusted controls on the final scanout. Hit testing reads the same layout that
//! produced the submitted elements, including their output origin and scale.

mod cursor;
mod facts;
mod layout;
mod markers;
mod motion;
mod paint;
#[cfg(test)]
mod preview;
mod rich;
mod ring;
mod rows;
#[cfg(test)]
mod samples;
mod template;
#[cfg(test)]
mod tests;
pub(super) mod typography;
mod words;

use crate::output::FrameId;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use koke_geom::{GlobalLogical, OutputFrame, Point, Rect};
use koke_time::{Clock, MonoTime};

use super::State;
use super::agent::{Cue, Decision, Panel, Scope};
use crate::elements::scanout::{ScanoutItem, ScanoutShapeElement};
use crate::input::OutputId;
use crate::wm::{Desk, WindowId};
use layout::Layout;
use motion::{ButtonMotions, ButtonPaints};
use rich::Rich;
use ring::Rings;
use typography::{Reader, SetLine, TextSet, Typeset, Typography};
use words::Language;

/// How many frames may keep an earlier panel while the texts of the next are made.
const HELD_FRAMES: u32 = 12;

type Area = Rect<f64, GlobalLogical>;
type Location = Point<f64, GlobalLogical>;

/// Each output has its own copy. Allow belongs to its request across panel revisions.
pub(super) type PresentedButton = (OutputId, Decision, Option<u64>);

/// When a frame is made, and when it is to show.
#[derive(Debug, Clone, Copy)]
struct FrameTime {
    now: MonoTime,
    target: MonoTime,
}

#[derive(Debug, Clone, PartialEq)]
struct View {
    frame: OutputFrame,
    panel: Panel,
    windows: BTreeMap<WindowId, (String, Option<Area>)>,
    occluders: BTreeMap<WindowId, Vec<Area>>,
    /// The control under the physical pointer.
    cue: Option<Cue>,
    /// Whether an answer is held down, on any output.
    pressed: bool,
}

impl View {
    fn new(
        frame: OutputFrame,
        panel: Panel,
        label: impl Fn(Scope) -> String,
        shown: impl Fn(WindowId) -> Option<Area>,
    ) -> Self {
        let mut windows = BTreeMap::new();
        for grant in panel.active.iter().chain(&panel.pending) {
            if let Scope::Window(id) = grant.scope {
                windows
                    .entry(id)
                    .or_insert_with(|| (label(grant.scope), shown(id)));
            }
        }
        Self {
            frame,
            panel,
            windows,
            occluders: BTreeMap::new(),
            cue: None,
            pressed: false,
        }
    }

    fn is_empty(&self) -> bool {
        let panel = &self.panel;
        panel.pending.is_none() && panel.active.is_empty() && panel.notice.is_none()
    }

    fn target(&self, scope: Scope) -> String {
        match scope {
            Scope::Desktop => "Entire desktop · all outputs".into(),
            Scope::Window(id) => format!("Window {id} · {}", self.windows[&id].0),
        }
    }
}

/// The controls of one frame, as they are hit.
#[derive(Debug)]
struct Controls {
    /// The panel's revision they are of.
    revision: u64,
    request: Option<u64>,
    face: Face,
}

#[derive(Debug)]
enum Face {
    /// Nothing was drawn, so nothing is hit.
    Nothing,
    /// In the built-in font.
    Bitmap(Layout),
    Rich(Rich),
}

impl Controls {
    fn badge_at(&self, at: Location) -> Option<WindowId> {
        if self.decision(at).is_some() {
            return None;
        }
        match &self.face {
            Face::Nothing => None,
            Face::Bitmap(layout) => {
                layout
                    .cards
                    .iter()
                    .find(|c| c.rect.contains_point(at))?
                    .badge
            }
            Face::Rich(rich) => rich.badge_at(at),
        }
    }

    fn contains(&self, at: Location) -> bool {
        match &self.face {
            Face::Nothing => false,
            Face::Bitmap(layout) => layout.contains(at),
            Face::Rich(rich) => rich.contains(at),
        }
    }

    fn decision(&self, at: Location) -> Option<Decision> {
        match &self.face {
            Face::Nothing => None,
            Face::Bitmap(layout) => layout.decision(at),
            Face::Rich(rich) => rich.decision(at),
        }
    }

    fn buttons(&self) -> Vec<(Decision, Area)> {
        match &self.face {
            Face::Nothing => Vec::new(),
            Face::Bitmap(layout) => (layout.cards.iter())
                .flat_map(|card| &card.buttons)
                .map(|button| (button.decision, button.rect))
                .collect(),
            Face::Rich(rich) => rich.buttons().collect(),
        }
    }

    fn is_nothing(&self) -> bool {
        matches!(self.face, Face::Nothing)
    }
}

/// The texts a rich panel was painted with.
#[derive(Debug)]
struct Texts {
    set: TextSet,
    lines: Vec<Rc<SetLine>>,
}

/// One element and what it paints, to keep it while that stays.
#[derive(Debug)]
struct Layer {
    items: Vec<ScanoutItem>,
    element: ScanoutShapeElement,
}

impl Layer {
    /// Elements for `items`, back to front; a layer that paints as its own in `kept` keeps
    /// its element.
    fn painted(items: Vec<Vec<ScanoutItem>>, kept: &[Self]) -> Option<Vec<Self>> {
        (items.into_iter().enumerate())
            .map(|(i, items)| {
                let same = kept
                    .get(i)
                    .filter(|layer| paints_alike(&layer.items, &items));
                let element = match same {
                    Some(layer) => layer.element.clone(),
                    None => ScanoutShapeElement::mixed(items.clone())?,
                };
                Some(Self { items, element })
            })
            .collect()
    }
}

fn front_to_back(layers: &[Layer]) -> Vec<ScanoutShapeElement> {
    layers.iter().rev().map(|l| l.element.clone()).collect()
}

#[derive(Debug)]
struct Prepared {
    view: View,
    layout: Rc<Controls>,
    /// Front to back.
    elements: Vec<ScanoutShapeElement>,
    /// Of a rich panel, back to front.
    layers: Vec<Layer>,
    texts: Option<Texts>,
    /// The buttons' colors it is painted in, where they move.
    paints: ButtonPaints,
    /// A later view was refused, so its frame does not draw these controls.
    stale: bool,
    /// It stands in for a panel whose texts are being made: it confirms nothing.
    interim: bool,
}

impl Prepared {
    fn new(view: View, face: Face) -> Self {
        Self {
            layout: Rc::new(Controls {
                revision: view.panel.revision,
                request: view.panel.pending.as_ref().map(|g| g.id),
                face,
            }),
            view,
            elements: Vec::new(),
            layers: Vec::new(),
            texts: None,
            paints: ButtonPaints::default(),
            stale: false,
            interim: false,
        }
    }

    fn bitmap(view: View) -> Option<Self> {
        if view.is_empty() {
            return Some(Self::new(view, Face::Nothing));
        }
        let layout = Layout::new(&view)?;
        let elements = layout.paint(view.frame)?;
        Some(Self {
            elements,
            ..Self::new(view, Face::Bitmap(layout))
        })
    }

    /// `rich` painted with `lines` and `paints`; what `previous` painted alike keeps its
    /// elements.
    fn rich(
        view: View,
        rich: Rich,
        lines: Vec<Rc<SetLine>>,
        paints: ButtonPaints,
        previous: Option<&Self>,
    ) -> Option<Self> {
        let kept = previous.map(|p| &p.layers[..]).unwrap_or_default();
        let layers = Layer::painted(rich.items(view.frame, &lines, &paints)?, kept)?;
        Some(Self {
            elements: front_to_back(&layers),
            layers,
            texts: Some(Texts {
                set: rich.set().clone(),
                lines,
            }),
            paints,
            ..Self::new(view, Face::Rich(rich))
        })
    }

    /// The same controls with their buttons in `paints`: the layout and the texts stay.
    fn repaint(&mut self, paints: ButtonPaints) {
        if self.paints == paints {
            return;
        }
        let (Face::Rich(rich), Some(texts)) = (&self.layout.face, &self.texts) else {
            return;
        };
        let layers = (rich.items(self.view.frame, &texts.lines, &paints))
            .and_then(|items| Layer::painted(items, &self.layers));
        // Whatever refused it, the controls drawn before are whole.
        if let Some(layers) = layers {
            self.elements = front_to_back(&layers);
            self.layers = layers;
            self.paints = paints;
        }
    }

    /// Whether the frame shows these controls and nothing of them is missing.
    fn is_drawn(&self) -> bool {
        !self.stale && !self.upload_failed()
    }

    fn upload_failed(&self) -> bool {
        self.elements.iter().any(ScanoutShapeElement::upload_failed)
    }

    fn is_rich(&self) -> bool {
        matches!(self.layout.face, Face::Rich(_))
    }
}

fn paints_alike(a: &[ScanoutItem], b: &[ScanoutItem]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|items| match items {
            (ScanoutItem::Shape(a), ScanoutItem::Shape(b)) => a == b,
            (
                ScanoutItem::Texture { texture, at, tint },
                ScanoutItem::Texture {
                    texture: other,
                    at: other_at,
                    tint: other_tint,
                },
            ) => {
                Arc::ptr_eq(texture.raster(), other.raster())
                    && at == other_at
                    && tint == other_tint
            }
            _ => false,
        })
}

#[derive(Debug)]
struct Submitted {
    layout: Rc<Controls>,
    /// Whether presenting it confirms the current revision. An outdated frame still
    /// decides where the controls on screen are.
    confirms: bool,
}

/// Keep the hit regions of the actual scanout across window moves and late feedback.
#[derive(Default, Debug)]
struct PanelFrames {
    pending: BTreeMap<FrameId, Submitted>,
    screen: Option<Rc<Controls>>,
}

impl PanelFrames {
    fn submit(&mut self, frame: FrameId, submitted: Submitted) {
        self.pending.insert(frame, submitted);
        if self.pending.len() > 64 {
            self.pending.pop_first();
        }
    }
    /// Whether the frame, now on screen, confirms the current revision.
    fn show(&mut self, frame: FrameId) -> bool {
        let Some(shown) = self.pending.remove(&frame) else {
            return false;
        };
        self.pending.retain(|&id, _| id > frame);
        self.screen = Some(shown.layout);
        shown.confirms
    }
}

#[derive(Default, Debug)]
pub(crate) struct AgentUi {
    frames: BTreeMap<OutputId, PanelFrames>,
    outputs: BTreeMap<OutputId, Prepared>,
    pointer: Option<(OutputId, Location, OutputFrame, ScanoutShapeElement)>,
    markers: BTreeMap<(OutputId, u64), markers::Marker>,
    rings: Rings,
    pub(super) typography: Typography,
    /// Set once, with the first panel.
    language: Option<Language>,
    /// A text could not be uploaded: this session's panels stay in the built-in font.
    plain: bool,
    /// The frames in a row that waited for texts.
    held: BTreeMap<OutputId, u32>,
    motions: BTreeMap<OutputId, ButtonMotions>,
    /// Whether the buttons' colors move and the agents' rings fade; at once otherwise.
    animated: bool,
}

impl AgentUi {
    fn has_regions(&self) -> bool {
        !self.frames.is_empty() || !self.outputs.is_empty()
    }

    pub(super) fn revision_changed(&mut self) {
        self.markers.clear();
        self.rings.interrupt_all();
        for frames in self.frames.values_mut() {
            for submitted in frames.pending.values_mut() {
                submitted.confirms = false;
            }
        }
    }

    pub(super) fn submitted(&mut self, id: OutputId, frame: FrameId, confirms: bool) {
        if let Some(prepared) = self.outputs.get(&id) {
            let layout = prepared.layout.clone();
            self.frames
                .entry(id)
                .or_default()
                .submit(frame, Submitted { layout, confirms });
        }
    }

    /// Where Deny and Allow are on screen; `None` without a prompt.
    pub(super) fn consent_rects(&self, id: OutputId) -> Option<[Area; 2]> {
        let buttons = self.frames.get(&id)?.screen.as_ref()?.buttons();
        let rect = |decision| Some(buttons.iter().find(|(d, _)| *d == decision)?.1);
        Some([rect(Decision::Deny)?, rect(Decision::Allow)?])
    }

    /// Forgets every panel, with the controls gone.
    fn clear(&mut self) {
        self.note_failures();
        self.outputs.clear();
        self.markers.clear();
        self.rings.clear();
        self.frames.clear();
        self.held.clear();
        self.motions.clear();
        self.typography.retain(|_| false);
    }

    fn retain(&mut self, live: impl Fn(OutputId) -> bool) {
        self.outputs.retain(|&id, _| live(id));
        self.markers.retain(|&(id, _), _| live(id));
        self.rings.retain(&live);
        self.frames.retain(|&id, _| live(id));
        self.held.retain(|&id, _| live(id));
        self.motions.retain(|&id, _| live(id));
        self.typography.retain(|reader| live(reader.output()));
    }

    /// A panel with a text missing must not come back in the same way.
    fn note_failures(&mut self) {
        self.plain |= self.outputs.values().any(Prepared::upload_failed);
    }

    /// Whether the last frame of `id` has a pointer painted for a name that could not be
    /// uploaded: near an edge the number then has a gap to the arrowhead. The next has not.
    pub(super) fn pointer_lacks_name(&self, id: OutputId) -> bool {
        (self.markers.iter()).any(|(&(output, _), marker)| output == id && marker.lacks_name())
    }

    /// Whether the user wants anything to animate.
    pub(super) fn set_animated(&mut self, animated: bool) {
        self.animated = animated;
        if !animated {
            self.rings.interrupt_all();
        }
    }

    /// The agent of `grant` let its button go where its pointer is. Whether that shows.
    pub(super) fn agent_released(&mut self, grant: u64, now: MonoTime) -> bool {
        if self.animated {
            (self.rings).release(grant, &template::PANEL.cursor.ring.release, now);
        }
        self.animated
    }

    /// The agent's pointer went on or away, or presses again.
    pub(super) fn agent_went_on(&mut self, grant: u64) {
        self.rings.interrupt(grant);
    }

    /// Whether output `id` needs a frame after the one shown at `t`.
    fn moves(&self, id: OutputId, t: MonoTime) -> bool {
        self.motions.get(&id).is_some_and(|m| m.moves(t)) || self.rings.moves(id, t)
    }

    /// The colors of `rich`'s buttons in the frame of `time`.
    fn paints(
        &mut self,
        id: OutputId,
        revision: u64,
        rich: &Rich,
        time: FrameTime,
    ) -> ButtonPaints {
        let motion = self.animated.then_some(&template::PANEL.motion);
        let motions = self.motions.entry(id).or_default();
        motions.follow(motion, revision, rich.button_looks(), time.now);
        motions.paints(time.target)
    }

    pub(super) fn shown(&mut self, id: OutputId, frame: FrameId) -> bool {
        self.frames.get_mut(&id).is_some_and(|f| f.show(frame))
    }

    fn prepare(&mut self, id: OutputId, view: View, time: FrameTime) -> Option<&Prepared> {
        self.note_failures();
        let mut previous = self.outputs.remove(&id);
        // An app can change its own ID without changing the grant revision.
        // A pending confirmation must never silently inherit the new identity.
        if let Some(previous) = &mut previous {
            // What stands in for a panel named nothing yet.
            previous.stale = !previous.interim
                && previous.view.panel.revision == view.panel.revision
                && view.panel.pending.is_some()
                && view.windows.iter().any(|(window, (label, _))| {
                    (previous.view.windows.get(window)).is_some_and(|(old, _)| old != label)
                });
        }
        let next = match previous {
            Some(stale) if stale.stale => {
                self.motions.remove(&id);
                Some(stale)
            }
            previous => self.next(id, view, time, previous),
        };
        if !next.as_ref().is_some_and(Prepared::is_rich) {
            self.motions.remove(&id);
        }
        self.outputs.insert(id, next?);
        self.outputs.get(&id).filter(|prepared| !prepared.stale)
    }

    fn next(
        &mut self,
        id: OutputId,
        view: View,
        time: FrameTime,
        previous: Option<Prepared>,
    ) -> Option<Prepared> {
        // A failed upload is not tried again.
        let mut previous = previous.filter(|p| !p.upload_failed());
        let known = previous
            .as_ref()
            .filter(|p| p.view == view && !p.interim)
            .and_then(|p| p.texts.as_ref());
        if let Some(texts) = known
            && let Typeset::Fonts(lines) = self.typography.typeset(Reader::Controls(id), &texts.set)
            && lines.len() == texts.lines.len()
            && lines
                .iter()
                .zip(&texts.lines)
                .all(|(a, b)| Rc::ptr_eq(a, b))
        {
            self.held.remove(&id);
            if let Some(p) = &mut previous
                && let Face::Rich(rich) = &p.layout.face
            {
                let paints = self.paints(id, view.panel.revision, rich, time);
                p.repaint(paints);
            }
            return previous;
        }
        let rich = if self.plain || view.is_empty() {
            None
        } else {
            let language =
                *(self.language).get_or_insert_with(|| Language::of(&typography::ui_locale()));
            Rich::new(&view, language)
        };
        let typeset = rich.map(|rich| {
            let typeset = self.typography.typeset(Reader::Controls(id), rich.set());
            (rich, typeset)
        });
        let ready = matches!(typeset, Some((_, Typeset::Fonts(_))));
        // The controls do not move under a press, on its output or another: a move anywhere
        // would end it. The release asks for the next frame.
        if view.pressed
            && let Some(p) = &previous
            && p.view.panel.revision == view.panel.revision
            && p.view.frame == view.frame
            && !p.interim
            && p.is_rich() != ready
        {
            return previous.map(|p| self.kept(id, p));
        }
        if typeset.is_some() && !ready && self.typography.settling() {
            let held = self.held.entry(id).or_default();
            *held += 1;
            let waits = *held <= HELD_FRAMES;
            let active = !view.panel.active.is_empty();
            if waits
                && let Some(p) = &previous
                && p.view.frame == view.frame
                && (!active || p.view.panel.active == view.panel.active)
            {
                return previous.map(|p| self.kept(id, p));
            }
            // Nothing to take back: a frame or two later the panel comes at once in its fonts.
            if waits && previous.is_none() && !active {
                return Some(Prepared {
                    interim: true,
                    ..Prepared::new(view, Face::Nothing)
                });
            }
        } else {
            self.held.remove(&id);
        }
        if let Some((rich, Typeset::Fonts(lines))) = typeset {
            let paints = self.paints(id, view.panel.revision, &rich, time);
            let prepared = Prepared::rich(view.clone(), rich, lines, paints, previous.as_ref());
            if prepared.is_some() {
                return prepared;
            }
        }
        match previous {
            Some(p) if p.view == view && !p.is_rich() && !p.interim => Some(p),
            _ => Prepared::bitmap(view),
        }
    }

    /// `panel`, which stays while the next one cannot be drawn. Its buttons rest: a motion
    /// would ask for frames that it is not repainted in, and count them as waited.
    fn kept(&mut self, id: OutputId, mut panel: Prepared) -> Prepared {
        self.motions.remove(&id);
        panel.repaint(ButtonPaints::default());
        panel
    }

    fn elements(
        &mut self,
        id: OutputId,
        view: View,
        time: FrameTime,
        at: Option<Location>,
    ) -> Vec<ScanoutShapeElement> {
        let frame = view.frame;
        let Some(prepared) = self.prepare(id, view, time) else {
            return Vec::new();
        };
        let mut elements = prepared.elements.clone();
        // The cursor lies under the panels. Keep its hotspot visible over the opaque
        // controls even when the client supplies a hidden cursor.
        if let Some(at) = at.filter(|at| prepared.layout.contains(*at))
            && let Some(pointer) = self.user_pointer(id, frame, at)
        {
            elements.insert(0, pointer);
        }
        elements
    }

    fn user_pointer(
        &mut self,
        id: OutputId,
        frame: OutputFrame,
        at: Location,
    ) -> Option<ScanoutShapeElement> {
        if !matches!(&self.pointer, Some((output, pos, f, _)) if (*output, *pos, *f) == (id, at, frame))
        {
            self.pointer = paint::pointer(frame, at).map(|e| (id, at, frame, e));
        }
        self.pointer
            .as_ref()
            .map(|(_, _, _, pointer)| pointer.clone())
    }
}

impl State {
    pub(crate) fn agent_ui_present(&self) -> bool {
        self.agent_ui.has_regions()
    }

    /// [`Self::agent_panels_at`] for a frame now.
    #[cfg(test)]
    pub(super) fn agent_panels(&mut self, id: OutputId) -> Vec<ScanoutShapeElement> {
        self.agent_panels_at(id, self.clock.now())
    }

    /// Whether output `id`'s panel, drawn for `t`, needs another frame: a button's colors
    /// are not yet the declared ones, or an agent's ring still fades.
    pub(super) fn agent_ui_moves(&self, id: OutputId, t: MonoTime) -> bool {
        !self.session_locked() && self.agent_ui.moves(id, t)
    }

    /// The controls of output `id` for its frame shown at `target`; none on a virtual output,
    /// where neither the user nor who the output is shared with would see them.
    pub(super) fn agent_panels_at(
        &mut self,
        id: OutputId,
        target: MonoTime,
    ) -> Vec<ScanoutShapeElement> {
        self.agent_ui.rings.begin(id);
        // First, since it can end the last request and with it the panel.
        self.agent_follow_names();
        if !self.agent_controls() || self.session_locked() {
            self.agent_ui.clear();
            return Vec::new();
        }
        let Some(frame) = self.output_frame(id).filter(|_| self.is_monitor(id)) else {
            return Vec::new();
        };
        let mut view = View::new(
            frame,
            self.agent_panel(),
            |scope| self.agent_target_label(scope),
            |window| {
                self.windows.shown_at(window)?;
                let there = self.windows.desk(window) == Desk::Monitors;
                self.windows.rect(window).filter(|_| there)
            },
        );
        for (&window, (_, rect)) in &view.windows {
            let Some(rect) = rect.and_then(|r| r.intersection(&frame.logical_rect().to_f64()))
            else {
                continue;
            };
            let above = self
                .windows
                .shown()
                .take_while(|(id, ..)| *id != window)
                .filter(|(id, ..)| self.windows.desk(*id) == Desk::Monitors)
                .filter_map(|(id, ..)| self.windows.rect(id)?.intersection(&rect))
                .collect();
            view.occluders.insert(window, above);
        }
        view.cue = self.agent_cue(id);
        view.pressed = self.agent_cued().is_some_and(|(_, cue)| cue.pressed);
        let hovers = self.input.pointer_inside() && !self.cursor.is_touched();
        let at = hovers.then(|| self.pointer_location());
        self.agent_ui.retain(|id| self.outputs.get(id).is_some());
        let time = FrameTime {
            now: self.clock.now(),
            target,
        };
        self.agent_ui.elements(id, view, time, at)
    }

    /// Whether the frame assembled for this output carries all current controls.
    /// Actual presentation is tracked separately by the backend.
    pub(crate) fn agent_ui_ready(&self, id: OutputId) -> bool {
        !self.session_locked()
            && !self.outputs.is_staged(id)
            && self.agent_ui.outputs.get(&id).is_some_and(|prepared| {
                prepared.is_drawn()
                    && !prepared.interim
                    && prepared.view.panel.revision == self.agent_revision()
                    && Some(prepared.view.frame) == self.output_frame(id)
                    && prepared.view.windows.iter().all(|(&window, (label, _))| {
                        *label == self.agent_target_label(Scope::Window(window))
                    })
            })
    }

    /// Whether the frame assembled for this output carries the controls as they were, before
    /// a change that another frame is to show.
    pub(super) fn agent_ui_outdated(&self, id: OutputId) -> bool {
        !self.session_locked()
            && !self.outputs.is_staged(id)
            && (self.agent_ui.outputs.get(&id)).is_some_and(|prepared| {
                prepared.is_drawn()
                    // A frame with no controls is never enough while a grant lives.
                    && !(prepared.layout.is_nothing() && !self.agent_panel().active.is_empty())
                    && Some(prepared.view.frame) == self.output_frame(id)
            })
    }

    /// The windows whose app goes by another name than the current panel says.
    pub(super) fn agent_ui_renamed(&self) -> BTreeSet<WindowId> {
        (self.agent_ui.outputs.values())
            .filter(|prepared| {
                !prepared.interim && prepared.view.panel.revision == self.agent_revision()
            })
            .flat_map(|prepared| &prepared.view.windows)
            .filter(|&(&window, (label, _))| {
                *label != self.agent_target_label(Scope::Window(window))
            })
            .map(|(&window, _)| window)
            .collect()
    }

    fn agent_controls_at(&self, at: Location) -> Option<(OutputId, &Controls)> {
        if self.session_locked() {
            return None;
        }
        self.outputs.lit().find_map(|(id, output)| {
            let layout = self.agent_ui.frames.get(&id)?.screen.as_deref()?;
            (output.frame.logical_rect().to_f64().contains_point(at) && layout.contains(at))
                .then_some((id, layout))
        })
    }

    pub(crate) fn agent_panel_at(&self, at: Location) -> bool {
        if !self.agent_ui_present() {
            return false;
        }
        self.agent_controls_at(at).is_some()
            || (!self.session_locked()
                && self
                    .agent_ui
                    .outputs
                    .values()
                    .any(|p| p.layout.contains(at)))
    }

    pub(super) fn agent_badge_at(&self, at: Location) -> Option<WindowId> {
        let (output, controls) = self.agent_controls_at(at)?;
        if controls.revision != self.agent_revision() || !self.agent_visible(output) {
            return None;
        }
        controls.badge_at(at)
    }

    /// The actual button on screen, even when its answer is not live anymore.
    pub(super) fn agent_presented_button(&self, at: Location) -> Option<PresentedButton> {
        let (output, layout) = self.agent_controls_at(at)?;
        let action = layout.decision(at)?;
        let request = match action {
            Decision::Allow | Decision::Deny => layout.request,
            _ => None,
        };
        Some((output, action, request))
    }

    /// The control at `at` of the frame on screen, with the revision that frame shows. An
    /// answer counts only on the current panel; a way back does on any.
    pub(crate) fn agent_button_at(&self, at: Location) -> Option<(u64, Decision)> {
        let (id, layout) = self.agent_controls_at(at)?;
        let decision = layout.decision(at)?;
        let live = match decision {
            Decision::Take(_) | Decision::TakeAll | Decision::Extend(_) => true,
            Decision::ToggleList => layout.revision == self.agent_revision(),
            Decision::Allow | Decision::Deny => self.agent_visible(id) && self.agent_ui_ready(id),
        };
        live.then_some((layout.revision, decision))
    }
}

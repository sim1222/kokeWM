// SPDX-License-Identifier: GPL-3.0-or-later
//! Trusted controls on the final scanout. Hit testing reads the same layout that
//! produced the submitted elements, including their output origin and scale.

mod layout;
mod paint;
#[cfg(test)]
mod tests;

use crate::output::FrameId;
use std::collections::BTreeMap;
use std::rc::Rc;

use koke_geom::{GlobalLogical, OutputFrame, Point, Rect};

use super::State;
use super::agent::{Decision, Panel, Scope};
use crate::elements::scanout::ScanoutShapeElement;
use crate::input::OutputId;
use crate::wm::WindowId;
use layout::Layout;

type Area = Rect<f64, GlobalLogical>;
type Location = Point<f64, GlobalLogical>;

#[derive(Debug, Clone, PartialEq)]
struct View {
    frame: OutputFrame,
    panel: Panel,
    windows: BTreeMap<WindowId, (String, Option<Area>)>,
    occluders: BTreeMap<WindowId, Vec<Area>>,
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
        }
    }

    fn target(&self, scope: Scope) -> String {
        match scope {
            Scope::Desktop => "Entire desktop · all outputs".into(),
            Scope::Window(id) => format!("Window {id} · {}", self.windows[&id].0),
        }
    }
}

#[derive(Debug)]
struct Prepared {
    view: View,
    layout: Rc<Layout>,
    elements: Vec<ScanoutShapeElement>,
}

/// Keep the hit regions of the actual scanout across window moves and late feedback.
#[derive(Default, Debug)]
struct PanelFrames {
    pending: BTreeMap<FrameId, Rc<Layout>>,
    screen: Option<Rc<Layout>>,
}

impl PanelFrames {
    fn submit(&mut self, frame: FrameId, layout: Rc<Layout>) {
        self.pending.insert(frame, layout);
        if self.pending.len() > 64 {
            self.pending.pop_first();
        }
    }
    fn show(&mut self, frame: FrameId) -> bool {
        let Some(layout) = self.pending.remove(&frame) else {
            return false;
        };
        self.pending.retain(|&id, _| id > frame);
        self.screen = Some(layout);
        true
    }
}

#[derive(Default, Debug)]
pub(crate) struct AgentUi {
    frames: BTreeMap<OutputId, PanelFrames>,
    outputs: BTreeMap<OutputId, Prepared>,
    pointer: Option<(OutputId, Location, OutputFrame, ScanoutShapeElement)>,
}

impl AgentUi {
    fn has_regions(&self) -> bool {
        !self.frames.is_empty() || !self.outputs.is_empty()
    }

    pub(super) fn revision_changed(&mut self) {
        for frames in self.frames.values_mut() {
            frames.pending.clear();
        }
    }

    pub(super) fn submitted(&mut self, id: OutputId, frame: FrameId) {
        if let Some(prepared) = self.outputs.get(&id) {
            self.frames
                .entry(id)
                .or_default()
                .submit(frame, prepared.layout.clone());
        }
    }

    pub(super) fn shown(&mut self, id: OutputId, frame: FrameId) -> bool {
        self.frames.get_mut(&id).is_some_and(|f| f.show(frame))
    }

    fn prepare(&mut self, id: OutputId, view: View) -> Option<&Prepared> {
        let previous = self.outputs.get(&id);
        // An app can change its own ID without changing the grant revision.
        // A pending confirmation must never silently inherit the new identity.
        if let Some(previous) = previous
            && previous.view.panel.revision == view.panel.revision
            && view.panel.pending.is_some()
            && view.windows.iter().any(|(window, (label, _))| {
                previous
                    .view
                    .windows
                    .get(window)
                    .is_some_and(|(old, _)| old != label)
            })
        {
            return None;
        }
        if previous.is_none_or(|p| p.view != view) {
            self.outputs.remove(&id);
            let layout = Layout::new(&view)?;
            let elements = layout.paint(view.frame)?;
            self.outputs.insert(
                id,
                Prepared {
                    view,
                    layout: Rc::new(layout),
                    elements,
                },
            );
        }
        self.outputs.get(&id)
    }

    fn elements(
        &mut self,
        id: OutputId,
        view: View,
        at: Option<Location>,
    ) -> Vec<ScanoutShapeElement> {
        let frame = view.frame;
        let Some(prepared) = self.prepare(id, view) else {
            return Vec::new();
        };
        let mut elements = prepared.elements.clone();
        // The software cursor is below the scanout pass. Keep its hotspot visible
        // over the opaque controls even when the client supplies a hidden cursor.
        if let Some(at) = at.filter(|at| prepared.layout.contains(*at)) {
            if !matches!(&self.pointer, Some((output, pos, f, _)) if (*output, *pos, *f) == (id, at, frame))
            {
                self.pointer = paint::pointer(frame, at).map(|e| (id, at, frame, e));
            }
            if let Some((_, _, _, pointer)) = &self.pointer {
                elements.insert(0, pointer.clone());
            }
        }
        elements
    }
}

impl State {
    pub(crate) fn agent_ui_present(&self) -> bool {
        self.agent_ui.has_regions()
    }

    pub(super) fn agent_panels(&mut self, id: OutputId) -> Vec<ScanoutShapeElement> {
        if !self.agent_controls() || self.session_locked() {
            self.agent_ui.outputs.clear();
            self.agent_ui.frames.clear();
            return Vec::new();
        }
        let Some(frame) = self.output_frame(id) else {
            return Vec::new();
        };
        let mut view = View::new(
            frame,
            self.agent_panel(),
            |scope| self.agent_target_label(scope),
            |window| {
                self.windows.shown_at(window)?;
                self.windows.rect(window)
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
                .filter_map(|(id, ..)| self.windows.rect(id)?.intersection(&rect))
                .collect();
            view.occluders.insert(window, above);
        }
        let at = self.input.pointer_inside().then(|| self.pointer_location());
        self.agent_ui
            .outputs
            .retain(|id, _| self.outputs.get(*id).is_some());
        self.agent_ui
            .frames
            .retain(|id, _| self.outputs.get(*id).is_some());
        self.agent_ui.elements(id, view, at)
    }

    /// Whether the frame assembled for this output carries all current controls.
    /// Actual presentation is tracked separately by the backend.
    pub(crate) fn agent_ui_ready(&self, id: OutputId) -> bool {
        !self.session_locked()
            && !self.outputs.is_staged(id)
            && self.agent_ui.outputs.get(&id).is_some_and(|prepared| {
                prepared.view.panel.revision == self.agent_revision()
                    && Some(prepared.view.frame) == self.output_frame(id)
                    && prepared.view.windows.iter().all(|(&window, (label, _))| {
                        *label == self.agent_target_label(Scope::Window(window))
                    })
            })
    }

    fn agent_controls_at(&self, at: Location) -> Option<(OutputId, &Layout)> {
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

    pub(crate) fn agent_button_at(&self, at: Location) -> Option<(u64, Decision)> {
        let (id, layout) = self.agent_controls_at(at)?;
        let visible = self.agent_visible(id) && self.agent_ui_ready(id);
        Some((self.agent_revision(), layout.decision(at, visible)?))
    }
}

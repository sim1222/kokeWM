// SPDX-License-Identifier: GPL-3.0-or-later
//! Control geometry, in global logical coordinates. A card owns its entire hit region.

use super::{Area, Decision, Location, Scope, View};
use crate::app::agent::Grant;
use smithay::backend::renderer::Color32F as Color;

pub(super) const GOLD: Color = Color::new(1., 0.64, 0.09, 1.);
pub(super) const TEAL: Color = Color::new(0.03, 0.83, 0.70, 1.);
const WHITE: Color = Color::new(0.94, 0.97, 1., 1.);
const WIDTH: f64 = 540.;
const ROW: f64 = 42.;

#[derive(Debug)]
pub(super) struct Layout {
    pub(super) cards: Vec<Card>,
    pub(super) borders: Vec<(Area, Color)>,
    pub(super) edges: Vec<Area>,
}

#[derive(Debug)]
pub(super) struct Card {
    pub(super) rect: Area,
    pub(super) accent: Color,
    pub(super) labels: Vec<Label>,
    pub(super) buttons: Vec<Button>,
    pub(super) scale: f64,
}

#[derive(Debug)]
pub(super) struct Label {
    pub(super) at: Location,
    pub(super) text: String,
    pub(super) color: Color,
}

#[derive(Debug)]
pub(super) struct Button {
    pub(super) rect: Area,
    pub(super) decision: Decision,
    pub(super) text: &'static str,
}

fn accent(scope: Scope) -> Color {
    match scope {
        Scope::Window(_) => TEAL,
        Scope::Desktop => GOLD,
    }
}

fn ends(grant: &Grant, pending: &Grant) -> bool {
    grant.peer == pending.peer
        || grant.scope == pending.scope
        || grant.scope == Scope::Desktop
        || pending.scope == Scope::Desktop
}

impl Layout {
    pub(super) fn new(view: &View) -> Option<Self> {
        let area = view.frame.logical_rect().to_f64();
        let panel = &view.panel;
        let desktop = panel.active.iter().any(|g| g.scope == Scope::Desktop);
        let target = panel
            .pending
            .as_ref()
            .map(|g| view.target(g.scope))
            .unwrap_or_default();
        let target: Vec<char> = target.chars().collect();
        let extra = 20. * target.len().div_ceil(49).saturating_sub(1) as f64;
        let height =
            12. + if panel.active.is_empty() {
                0.
            } else if desktop {
                ROW
            } else {
                36. + ROW * panel.active.len() as f64
            } + if panel.pending.is_some() {
                104. + extra
            } else {
                0.
            } + if panel.notice.is_some() { 24. } else { 0. };
        if height == 12. {
            return None;
        }
        // Leave the capture badge's corner free, including on narrow outputs.
        let scale = ((area.width() - 56.) / WIDTH)
            .min((area.height() - 16.) / height)
            .min(1.);
        if scale < 0.6 || scale * view.frame.scale().as_f64() < 0.6 {
            return None;
        }
        let x = area.left()
            + ((area.width() - WIDTH * scale) / 2.).min(area.width() - 44. - WIDTH * scale);
        let y = area.top() + 8.;
        let rect = Area::from_edges(x, y, x + WIDTH * scale, y + height * scale).ok()?;
        let whole = desktop
            || panel
                .pending
                .as_ref()
                .is_some_and(|g| g.scope == Scope::Desktop);
        let mut card = Card::new(rect, scale, if whole { GOLD } else { TEAL });
        let mut top = 6.;
        if !panel.active.is_empty() && !desktop {
            let count = panel.active.len();
            let unit = if count == 1 { "window" } else { "windows" };
            card.label(
                40.,
                top + 10.,
                330.,
                format!("{count} {unit} under agent control"),
                TEAL,
            );
            card.button(386., top + 2., 144., "Take all back", Decision::TakeAll);
            top += 36.;
        }
        for grant in &panel.active {
            let conflict = panel.pending.as_ref().is_some_and(|p| ends(grant, p));
            let prefix = if conflict { "Ends · " } else { "" };
            card.label(
                40.,
                top + 4.,
                357.,
                format!("{prefix}{}", grant.label),
                if conflict { GOLD } else { WHITE },
            );
            card.label(
                40.,
                top + 21.,
                357.,
                view.target(grant.scope),
                accent(grant.scope),
            );
            card.button(
                404.,
                top + 5.,
                126.,
                "Take back",
                if desktop {
                    Decision::TakeAll
                } else {
                    Decision::Take(grant.peer)
                },
            );
            top += ROW;
        }
        if let Some(request) = &panel.pending {
            let change = panel.active.iter().any(|g| ends(g, request));
            let color = accent(request.scope);
            card.label(40., top + 5., 490., request.label.clone(), WHITE);
            for (line, text) in target.chunks(49).enumerate() {
                card.label(
                    40.,
                    top + 25. + 20. * line as f64,
                    490.,
                    text.iter().collect(),
                    color,
                );
            }
            top += extra;
            card.label(
                40.,
                top + 45.,
                490.,
                "30s to decide · Allow input control for 300s?".into(),
                WHITE,
            );
            card.button(40., top + 67., 148., "Deny", Decision::Deny);
            card.button(
                204.,
                top + 67.,
                326.,
                if change {
                    "End marked grants and switch"
                } else {
                    "Allow"
                },
                Decision::Allow,
            );
            top += 104.;
        }
        if let Some(notice) = &panel.notice {
            card.label(40., top + 6., 490., notice.clone(), WHITE);
        }

        let mut layout = Self {
            cards: vec![card],
            borders: Vec::new(),
            edges: Vec::new(),
        };
        for grant in &panel.active {
            match grant.scope {
                Scope::Desktop => layout.borders.push((area, GOLD)),
                Scope::Window(id) => {
                    let Some(window) = view.windows[&id].1.and_then(|r| r.intersection(&area))
                    else {
                        continue;
                    };
                    let above = view
                        .occluders
                        .get(&id)
                        .map(Vec::as_slice)
                        .unwrap_or_default();
                    if above.is_empty() {
                        layout.borders.push((window, TEAL));
                    } else {
                        layout.edges.extend(visible_edges(window, above));
                    }
                    if window.width() < 316. || window.height() < 40. {
                        continue;
                    }
                    let x = window.left() + 3.;
                    let y = window.top() + 3.;
                    let banner = Area::from_edges(x, y, x + 310., y + 34.).ok()?;
                    if above.iter().any(|r| r.intersects(&banner))
                        || layout
                            .cards
                            .iter()
                            .any(|card| card.rect.intersects(&banner))
                    {
                        continue;
                    }
                    let mut title = Card::new(banner, 1., TEAL);
                    title.label(38., 11., 154., format!("Agent #{}", grant.peer), WHITE);
                    title.button(194., 2., 112., "Take back", Decision::Take(grant.peer));
                    layout.cards.push(title);
                }
            }
        }
        Some(layout)
    }

    pub(super) fn contains(&self, at: Location) -> bool {
        self.cards.iter().any(|card| card.rect.contains_point(at))
    }

    pub(super) fn decision(&self, at: Location, visible: bool) -> Option<Decision> {
        let card = self.cards.iter().find(|c| c.rect.contains_point(at))?;
        let button = card.buttons.iter().find(|b| b.rect.contains_point(at))?;
        visible.then_some(button.decision)
    }
}

/// Clip the four bands before drawing them on the scanout, so the frame
/// cannot mark a different, overlapping window as delegated.
fn visible_edges(window: Area, above: &[Area]) -> Vec<Area> {
    let Some(outer) = window.round_in() else {
        return Vec::new();
    };
    let mut pieces = match window.grown(-4.).and_then(|r| r.round_out()) {
        Ok(inner) => outer.subtract(&inner),
        Err(_) => vec![outer],
    };
    for rect in above {
        let Ok(hole) = rect.round_out() else {
            return Vec::new();
        };
        pieces = pieces.into_iter().flat_map(|p| p.subtract(&hole)).collect();
        if pieces.is_empty() || pieces.len() > 256 {
            return Vec::new();
        }
    }
    pieces.iter().map(|r| r.to_f64()).collect()
}

impl Card {
    fn new(rect: Area, scale: f64, accent: Color) -> Self {
        Self {
            rect,
            scale,
            accent,
            labels: vec![],
            buttons: vec![],
        }
    }

    pub(super) fn point(&self, x: f64, y: f64) -> Location {
        Location::new(
            self.rect.left() + self.scale * x,
            self.rect.top() + self.scale * y,
        )
    }

    fn label(&mut self, x: f64, y: f64, width: f64, mut text: String, color: Color) {
        let limit = (width / 10.) as usize;
        if let Some((end, _)) = text.char_indices().nth(limit) {
            text.truncate(end);
            text.pop();
            text.pop();
            text.pop();
            text.push_str("...");
        }
        self.labels.push(Label {
            at: self.point(x, y),
            text,
            color,
        });
    }

    fn button(&mut self, x: f64, y: f64, width: f64, text: &'static str, decision: Decision) {
        let start = self.point(x, y);
        let end = self.point(x + width, y + 30.);
        let rect =
            Area::from_edges(start.x(), start.y(), end.x(), end.y()).expect("fixed button bounds");
        self.buttons.push(Button {
            rect,
            text,
            decision,
        });
    }
}

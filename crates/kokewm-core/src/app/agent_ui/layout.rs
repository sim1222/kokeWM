// SPDX-License-Identifier: GPL-3.0-or-later
//! Control geometry, in global logical coordinates. A card owns its entire hit region.

use super::rows::{Conflict, Counts, rows};
use super::template::PANEL;
use super::{Area, Decision, Location, Scope, View};
use crate::app::agent::{EndsBy, Terms};
use crate::wm::WindowId;
use smithay::backend::renderer::Color32F as Color;

const GOLD: Color = Color::new(1., 0.64, 0.09, 1.);
const TEAL: Color = Color::new(0.03, 0.83, 0.70, 1.);
const WHITE: Color = Color::new(0.94, 0.97, 1., 1.);
const WIDTH: f64 = 540.;
const ROW: f64 = 40.;

#[derive(Debug)]
pub(super) struct Layout {
    pub(super) cards: Vec<Card>,
    pub(super) marks: Marks,
}

/// The frames around what agents control, whatever font the cards are in.
#[derive(Debug, Default)]
pub(super) struct Marks {
    /// Each with whether it is around the whole desktop.
    pub(super) borders: Vec<(Area, bool)>,
    pub(super) edges: Vec<Area>,
    /// The controlled windows on the output, each with room for a banner of its own.
    pub(super) spots: Vec<Spot>,
}

#[derive(Debug)]
pub(super) struct Spot {
    pub(super) id: WindowId,
    pub(super) grant: u64,
    peer: u64,
    /// The window's part on the output.
    pub(super) window: Area,
    /// What covers it.
    pub(super) above: Vec<Area>,
}

impl Marks {
    pub(super) fn new(view: &View) -> Self {
        let area = view.frame.logical_rect().to_f64();
        let mut marks = Self::default();
        for grant in view.panel.active.iter().filter(|g| g.controls()) {
            let Scope::Window(id) = grant.scope else {
                marks.borders.push((area, true));
                continue;
            };
            let Some(window) = view.windows[&id].1.and_then(|r| r.intersection(&area)) else {
                continue;
            };
            let above = view.occluders.get(&id).cloned().unwrap_or_default();
            if above.is_empty() {
                marks.borders.push((window, false));
            } else {
                marks.edges.extend(visible_edges(window, &above));
            }
            marks.spots.push(Spot {
                id,
                grant: grant.id,
                peer: grant.peer,
                window,
                above,
            });
        }
        marks
    }
}

#[derive(Debug)]
pub(super) struct Card {
    pub(super) badge: Option<WindowId>,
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
    pub(super) look: Look,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Look {
    Rest,
    Hover,
    Pressed,
    /// Allow while it takes no click yet.
    Asleep,
}

impl Look {
    fn of(view: &View, decision: Decision) -> Self {
        match view.cue.filter(|c| c.decision == decision) {
            _ if decision == Decision::Allow && !view.panel.armed => Self::Asleep,
            Some(cue) if cue.pressed => Self::Pressed,
            Some(_) => Self::Hover,
            None => Self::Rest,
        }
    }
}

fn accent(scope: Scope) -> Color {
    match scope {
        Scope::Window(_) => TEAL,
        Scope::Desktop => GOLD,
    }
}

fn terms(terms: Terms) -> String {
    let mut parts = vec![format!("Unused {} min", terms.unused.as_secs() / 60)];
    if let Some(away) = terms.away {
        parts.push(format!("Away {} min", away.as_secs() / 60));
    }
    if let Some(limit) = terms.limit {
        parts.push(format!("Limit {} min", limit.as_secs() / 60));
    }
    parts.join(" · ")
}

impl Layout {
    pub(super) fn new(view: &View) -> Option<Self> {
        let area = view.frame.logical_rect().to_f64();
        let panel = &view.panel;
        // A single desktop control row needs no header. Its button ends just that row.
        let entries: Vec<_> = rows(panel).collect();
        let desktop = matches!(&entries[..], [row] if row.grant.controls() && row.grant.scope == Scope::Desktop);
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
                36. + ROW * entries.len() as f64
            } + if panel.pending.is_some() {
                124. + extra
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
        let whole = panel
            .active
            .iter()
            .chain(&panel.pending)
            .any(|g| g.scope == Scope::Desktop);
        let mut card = Card::new(rect, scale, if whole { GOLD } else { TEAL });
        let mut top = 6.;
        if !panel.active.is_empty() && !desktop {
            let summary = Counts::of(entries.iter().copied()).english();
            card.label(40., top + 10., 390., summary, TEAL);
            card.button(436., top + 2., 94., "Stop all", Decision::TakeAll);
            top += 36.;
        }
        for row in &entries {
            let grant = row.grant;
            let conflict = row.conflict(panel.pending.as_ref());
            let kind = match conflict {
                Some(Conflict::Control) => "Control ends",
                Some(Conflict::Viewing) => "View ends",
                Some(Conflict::All) => "Ends",
                None if row.screen.is_some() => "View + control",
                None if grant.controls() => "Control",
                None => "View",
            };
            let closing = panel.closing.get(&grant.id);
            let extend = closing.is_some_and(|c| c.extendable);
            let width = if extend { 270. } else { 350. };
            let label = format!("{kind} · Agent #{}", grant.peer);
            card.label(
                40.,
                top + 3.,
                width,
                label,
                if conflict.is_some() { GOLD } else { WHITE },
            );
            let target = view.target(grant.scope);
            if let Some(c) = closing {
                let reason = match c.by {
                    EndsBy::Unused => "Unused",
                    EndsBy::Away => "Away",
                    EndsBy::Limit => "Limit",
                };
                let secs = c.left.secs;
                card.label(
                    40.,
                    top + 21.,
                    120.,
                    format!("{reason} {}:{:02}", secs / 60, secs % 60),
                    GOLD,
                );
                card.label(
                    164.,
                    top + 21.,
                    width - 124.,
                    if grant.scope == Scope::Desktop {
                        "Desktop".into()
                    } else {
                        target
                    },
                    accent(grant.scope),
                );
            } else {
                card.label(40., top + 21., width, target, accent(grant.scope));
            }
            if extend {
                card.button(316., top + 5., 80., "Extend", Decision::Extend(grant.id));
            }
            card.button(404., top + 5., 126., "Take back", Decision::Take(grant.id));
            top += ROW;
        }
        if let Some(request) = &panel.pending {
            let change = panel.active.iter().any(|g| g.ended_by_request(request));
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
            let left = panel.left.get(&request.id).map_or(30, |left| left.secs);
            let what = if request.pair.is_some() {
                "viewing and control"
            } else if request.controls() {
                "input control"
            } else {
                "viewing it"
            };
            let question = format!("{left}s to decide · Allow {what}?");
            card.label(40., top + 45., 490., question, WHITE);
            card.label(40., top + 65., 490., terms(request.terms), WHITE);
            card.button(40., top + 87., 148., "Deny", Decision::Deny);
            card.button(
                204.,
                top + 87.,
                326.,
                if change {
                    "End marked grants and switch"
                } else if request.pair.is_some() {
                    "Allow viewing and control"
                } else if request.controls() {
                    "Allow control"
                } else {
                    "Allow screen access"
                },
                Decision::Allow,
            );
            top += 124.;
        }
        if let Some(notice) = &panel.notice {
            let text = match notice.expiry {
                Some((EndsBy::Unused, n)) => format!("Access ended after {n} min unused"),
                Some((EndsBy::Away, n)) => format!("Access ended after {n} min without user input"),
                Some((EndsBy::Limit, n)) => format!("Reached the {n} min limit"),
                None => notice.text.to_owned(),
            };
            card.label(40., top + 6., 490., text, WHITE);
        }

        let mut layout = Self {
            cards: vec![card],
            marks: Marks::new(view),
        };
        for spot in &layout.marks.spots {
            let window = spot.window;
            if window.width() < 316. || window.height() < 40. {
                continue;
            }
            let x = window.left() + 3.;
            let y = window.top() + 3.;
            let banner = Area::from_edges(x, y, x + 310., y + 34.).ok()?;
            let cards = layout.cards.iter().map(|card| &card.rect);
            if spot
                .above
                .iter()
                .chain(cards)
                .any(|r| r.intersects(&banner))
            {
                continue;
            }
            let mut title = Card::new(banner, 1., TEAL);
            title.badge = Some(spot.id);
            title.label(38., 11., 154., format!("Agent #{}", spot.peer), WHITE);
            title.button(194., 2., 112., "Take back", Decision::Take(spot.grant));
            layout.cards.push(title);
        }
        for button in layout.cards.iter_mut().flat_map(|c| &mut c.buttons) {
            button.look = Look::of(view, button.decision);
        }
        Some(layout)
    }

    pub(super) fn contains(&self, at: Location) -> bool {
        self.cards.iter().any(|card| card.rect.contains_point(at))
    }

    pub(super) fn decision(&self, at: Location) -> Option<Decision> {
        let card = self.cards.iter().find(|c| c.rect.contains_point(at))?;
        let button = card.buttons.iter().find(|b| b.rect.contains_point(at))?;
        Some(button.decision)
    }
}

/// Clip the four bands before drawing them on the scanout, so the frame
/// cannot mark a different, overlapping window as delegated.
fn visible_edges(window: Area, above: &[Area]) -> Vec<Area> {
    let Some(outer) = window.round_in() else {
        return Vec::new();
    };
    let mut pieces = match window.grown(-PANEL.frame_width).and_then(|r| r.round_out()) {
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
            badge: None,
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
            look: Look::Rest,
        });
    }
}

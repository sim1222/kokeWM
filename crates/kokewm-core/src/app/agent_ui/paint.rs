// SPDX-License-Identifier: GPL-3.0-or-later
//! A small fixed font keeps confirmation independent of the asynchronous text
//! worker, font availability and client-controlled decoration policies.

mod font;

use koke_geom::{OutputFrame, OutputPhysical, Point, Rect};
use smithay::backend::renderer::Color32F as Color;

use super::layout::{Card, Layout, Look, Marks};
use super::template::PANEL;
use super::{Area, Decision, Location};
use crate::app::ui::paint::premultiplied;
use crate::elements::effect::{Radii, RoundedArea, SdfShape};
use crate::elements::scanout::ScanoutShapeElement;

const INK: Color = Color::new(0.009, 0.018, 0.034, 1.);
const WHITE: Color = Color::new(1., 1., 1., 1.);
const SLATE: Color = Color::new(0.08, 0.13, 0.18, 1.);

impl Layout {
    pub(super) fn paint(&self, frame: OutputFrame) -> Option<Vec<ScanoutShapeElement>> {
        let mut elements = Vec::new();
        for card in &self.cards {
            let mut paint = Paint::new(frame);
            paint.card(card)?;
            elements.push(ScanoutShapeElement::group(paint.shapes)?);
        }
        for group in self.marks.shapes(frame)? {
            elements.push(ScanoutShapeElement::group(group)?);
        }
        Some(elements)
    }
}

impl Marks {
    /// The frames' shapes, in groups that are repainted apart.
    pub(super) fn shapes(&self, frame: OutputFrame) -> Option<Vec<Vec<SdfShape>>> {
        let mut groups = Vec::new();
        for &(rect, desktop) in &self.borders {
            groups.push(vec![SdfShape::Border {
                area: Paint::new(frame).area(rect, 0.)?,
                width: PANEL.frame_width * frame.scale().as_f64(),
                color: accent(desktop),
            }]);
        }
        if !self.edges.is_empty() {
            let mut paint = Paint::new(frame);
            for &rect in &self.edges {
                paint.fill(rect, 0., accent(false))?;
            }
            groups.push(paint.shapes);
        }
        Some(groups)
    }
}

pub(super) fn pointer(frame: OutputFrame, at: Location) -> Option<ScanoutShapeElement> {
    let mut paint = Paint::new(frame);
    for disc in PANEL.pointer {
        let r = disc.radius;
        let rect = Area::from_edges(at.x() - r, at.y() - r, at.x() + r, at.y() + r).ok()?;
        paint.fill(rect, r, opaque(disc.color))?;
    }
    ScanoutShapeElement::group(paint.shapes)
}

/// The declared color of control over a window, or over the whole `desktop`.
pub(super) fn accent(desktop: bool) -> Color {
    let accents = &PANEL.accents;
    let color = if desktop {
        accents.desktop
    } else {
        accents.control
    };
    premultiplied(color, 1., koke_ui::Color::WHITE)
}

pub(super) fn opaque([r, g, b]: [f32; 3]) -> Color {
    Color::new(r, g, b, 1.)
}

/// `color`, opaque, moved by `part` toward `gray`.
fn toward(color: Color, gray: f32, part: f32) -> Color {
    let mix = |v: f32| v + (gray - v) * part;
    Color::new(mix(color.r()), mix(color.g()), mix(color.b()), 1.)
}

pub(super) struct Paint {
    frame: OutputFrame,
    pub(super) shapes: Vec<SdfShape>,
}

impl Paint {
    pub(super) fn new(frame: OutputFrame) -> Self {
        Self {
            frame,
            shapes: vec![],
        }
    }

    fn point(&self, at: Location) -> Point<f64, OutputPhysical> {
        let scale = self.frame.scale().as_f64();
        let origin = self.frame.origin();
        Point::new(
            (at.x() - f64::from(origin.x())) * scale,
            (at.y() - f64::from(origin.y())) * scale,
        )
    }

    fn area(&self, rect: Area, radius: f64) -> Option<RoundedArea> {
        let from = self.point(Location::new(rect.left(), rect.top()));
        let to = self.point(Location::new(rect.right(), rect.bottom()));
        Some(RoundedArea {
            rect: Rect::from_edges(from.x(), from.y(), to.x(), to.y()).ok()?,
            radii: Radii([radius * self.frame.scale().as_f64(); 4]),
        })
    }

    /// A line with round ends.
    pub(super) fn line(&mut self, from: Location, to: Location, width: f64, color: Color) {
        self.shapes.push(SdfShape::Segment {
            from: self.point(from),
            to: self.point(to),
            width: width * self.frame.scale().as_f64(),
            color,
        });
    }

    /// The band `width` wide inside `rect`'s edge.
    pub(super) fn border(
        &mut self,
        rect: Area,
        radius: f64,
        width: f64,
        color: Color,
    ) -> Option<()> {
        self.shapes.push(SdfShape::Border {
            area: self.area(rect, radius)?,
            width: width * self.frame.scale().as_f64(),
            color,
        });
        Some(())
    }

    pub(super) fn fill(&mut self, rect: Area, radius: f64, color: Color) -> Option<()> {
        self.shapes.push(SdfShape::Fill {
            area: self.area(rect, radius)?,
            color,
        });
        Some(())
    }

    pub(super) fn card(&mut self, card: &Card) -> Option<()> {
        let s = card.scale;
        self.fill(card.rect, 6. * s, INK)?;
        self.shapes.push(SdfShape::Border {
            area: self.area(card.rect, 6. * s)?,
            width: 2. * s * self.frame.scale().as_f64(),
            color: card.accent,
        });
        let robot = card.point(8., 8.);
        self.bitmap(
            robot,
            2. * s,
            &[
                0x010, 0x010, 0x0fe, 0x082, 0x1ab, 0x182, 0x0ba, 0x082, 0x0fe,
            ],
            9,
            card.accent,
        )?;
        for label in &card.labels {
            self.text(label.at, s, &label.text, label.color)?;
        }
        for button in &card.buttons {
            let (bg, fg) = if button.decision == Decision::Deny || button.look == Look::Asleep {
                (SLATE, WHITE)
            } else {
                (card.accent, INK)
            };
            let bg = match button.look {
                Look::Rest | Look::Asleep => bg,
                Look::Hover => toward(bg, 1., 0.2),
                Look::Pressed => toward(bg, 0., 0.3),
            };
            self.fill(button.rect, 0., bg)?;
            let x = button.rect.left()
                + (button.rect.width() - 10. * s * button.text.len() as f64) / 2.;
            self.text(
                Location::new(x, button.rect.top() + 9. * s),
                s,
                button.text,
                fg,
            )?;
        }
        Some(())
    }

    fn text(&mut self, at: Location, scale: f64, text: &str, color: Color) -> Option<()> {
        self.glyphs(at, 10. * scale, scale * 10. / 6., text, color)
    }

    /// `text` in the bitmap font, its dots `dot` wide.
    pub(super) fn dots(&mut self, at: Location, dot: f64, text: &str, color: Color) -> Option<()> {
        self.glyphs(at, font::ADVANCE * dot, dot, text, color)
    }

    /// The width and height [`Self::dots`] takes.
    pub(super) fn dots_size(text: &str, dot: f64) -> [f64; 2] {
        let gap = font::ADVANCE - f64::from(font::COLUMNS);
        let columns = text.chars().count() as f64 * font::ADVANCE - gap;
        [columns * dot, font::ROWS as f64 * dot]
    }

    fn glyphs(
        &mut self,
        at: Location,
        advance: f64,
        dot: f64,
        text: &str,
        color: Color,
    ) -> Option<()> {
        for (i, c) in text.chars().enumerate() {
            let p = Location::new(at.x() + advance * i as f64, at.y());
            self.bitmap(p, dot, &font::glyph(c), font::COLUMNS, color)?;
        }
        Some(())
    }

    fn bitmap(
        &mut self,
        at: Location,
        unit: f64,
        rows: &[u16],
        width: u32,
        color: Color,
    ) -> Option<()> {
        let origin = self.frame.snap(at).ok()?;
        let step = unit * self.frame.scale().as_f64();
        // Rounded, a dot smaller than a pixel could be nothing.
        let pixel = |n: u32| {
            let at = f64::from(n) * step;
            if step < 1. { at } else { at.round() }
        };
        for (y, &row) in rows.iter().enumerate() {
            let mut x = 0;
            while x < width {
                let lit = |x| row & (1u16 << (width - 1 - x)) != 0;
                if !lit(x) {
                    x += 1;
                    continue;
                }
                let start = x;
                while x < width && lit(x) {
                    x += 1;
                }
                let y = y as u32;
                let at =
                    Point::<f64, OutputPhysical>::new(f64::from(origin.x()), f64::from(origin.y()));
                let rect = Rect::from_edges(
                    at.x() + pixel(start),
                    at.y() + pixel(y),
                    at.x() + pixel(x),
                    at.y() + pixel(y + 1),
                )
                .ok()?;
                self.shapes.push(SdfShape::Fill {
                    area: RoundedArea {
                        rect,
                        radii: Radii::SQUARE,
                    },
                    color,
                });
            }
        }
        Some(())
    }
}

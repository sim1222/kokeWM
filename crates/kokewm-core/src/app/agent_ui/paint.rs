// SPDX-License-Identifier: GPL-3.0-or-later
//! A small fixed font keeps confirmation independent of the asynchronous text
//! worker, font availability and client-controlled decoration policies.

mod font;

use koke_geom::{OutputFrame, OutputPhysical, Point, Rect};
use smithay::backend::renderer::Color32F as Color;

use super::layout::{Card, Layout, TEAL};
use super::{Area, Decision, Location};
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
        for &(rect, color) in &self.borders {
            let paint = Paint::new(frame);
            elements.push(ScanoutShapeElement::group(vec![SdfShape::Border {
                area: paint.area(rect, 0.)?,
                width: 4. * frame.scale().as_f64(),
                color,
            }])?);
        }
        if !self.edges.is_empty() {
            let mut paint = Paint::new(frame);
            for &rect in &self.edges {
                paint.fill(rect, 0., TEAL)?;
            }
            elements.push(ScanoutShapeElement::group(paint.shapes)?);
        }
        Some(elements)
    }
}

pub(super) fn pointer(frame: OutputFrame, at: Location) -> Option<ScanoutShapeElement> {
    let mut paint = Paint::new(frame);
    for (r, color) in [(5., INK), (3., WHITE)] {
        let rect = Area::from_edges(at.x() - r, at.y() - r, at.x() + r, at.y() + r).ok()?;
        paint.fill(rect, r, color)?;
    }
    ScanoutShapeElement::group(paint.shapes)
}

struct Paint {
    frame: OutputFrame,
    shapes: Vec<SdfShape>,
}

impl Paint {
    fn new(frame: OutputFrame) -> Self {
        Self {
            frame,
            shapes: vec![],
        }
    }

    fn area(&self, rect: Area, radius: f64) -> Option<RoundedArea> {
        let scale = self.frame.scale().as_f64();
        let origin = self.frame.origin();
        let x = |x: f64| (x - f64::from(origin.x())) * scale;
        let y = |y: f64| (y - f64::from(origin.y())) * scale;
        Some(RoundedArea {
            rect: Rect::from_edges(
                x(rect.left()),
                y(rect.top()),
                x(rect.right()),
                y(rect.bottom()),
            )
            .ok()?,
            radii: Radii([radius * scale; 4]),
        })
    }

    fn fill(&mut self, rect: Area, radius: f64, color: Color) -> Option<()> {
        self.shapes.push(SdfShape::Fill {
            area: self.area(rect, radius)?,
            color,
        });
        Some(())
    }

    fn card(&mut self, card: &Card) -> Option<()> {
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
            let (bg, fg) = if button.decision == Decision::Deny {
                (SLATE, WHITE)
            } else {
                (card.accent, INK)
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
        for (i, c) in text.chars().enumerate() {
            let p = Location::new(at.x() + 10. * scale * i as f64, at.y());
            self.bitmap(p, scale * 10. / 6., &font::glyph(c), 5, color)?;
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
        let pixel = |n: u32| (f64::from(n) * step).round();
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

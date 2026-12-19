// SPDX-License-Identifier: GPL-3.0-or-later
//! What an output shows on its scanout alone (m6-plan 4.6 and 3 の 41; ADR-010's M6
//! addendum): shapes drawn on the output's own buffer after its encode, which no capture
//! shows (the capture indicator, `app::capture::indicator`). Like the cursor, such a shape is
//! never in the persistent scene: to Smithay's damage tracker it is a rectangle without an
//! opaque region, damaged when it comes, changes or goes, so that the scene under it is drawn
//! and encoded again there, and the shape is then drawn over what the encode wrote.

use std::rc::Rc;

use smithay::backend::renderer::element::{Element, Id, RenderElement};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::utils::user_data::UserDataMap;
use smithay::utils::{Buffer, Physical, Rectangle, Scale};

use super::effect::{EffectRenderer, SdfShape};

/// The scanout's operations recorded into an in-progress frame.
///
/// Rectangles are in the frame's output Physical space, the same space as
/// `Frame::draw_solid`'s `dst`, before `Frame::transformation` is applied.
pub(crate) trait ScanoutOps {
    type Error;

    /// Draws `shape` (where it lies), blended, on the output's own buffer after the frame's
    /// encode, limited to `damage` (relative to `dst`, the element's geometry) and to what
    /// the encode wrote: nothing of it goes to the scene, nor to a capture's encode. A frame
    /// that is no output's (a window's layer) draws nothing.
    fn draw_on_scanout(
        &mut self,
        shape: &SdfShape,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
    ) -> Result<(), Self::Error>;
}

/// A shape on the output's scanout alone ([`ScanoutOps`]). Its geometry is the shape's reach
/// ([`SdfShape::reach`]); it has no opaque region, so the damage tracker draws what lies under
/// it wherever it is damaged.
///
/// Its commit must advance whenever the shape changes other than by its geometry.
#[derive(Debug, Clone)]
pub(crate) struct ScanoutShapeElement {
    id: Id,
    commit: CommitCounter,
    draw: Draw,
    reach: Rectangle<i32, Physical>,
}

#[derive(Debug, Clone)]
enum Draw {
    Shape(SdfShape),
    Group(Rc<[SdfShape]>),
}

impl ScanoutShapeElement {
    /// An element that draws `shape` on the scanout; `None` if it draws nothing.
    pub(crate) fn new(id: Id, commit: CommitCounter, shape: SdfShape) -> Option<Self> {
        Some(Self {
            id,
            commit,
            reach: shape.reach()?,
            draw: Draw::Shape(shape),
        })
    }

    /// An immutable group, painted back to front. Track one damage rectangle for a
    /// complete panel instead of tracking each stroke of its text independently.
    pub(crate) fn group(shapes: Vec<SdfShape>) -> Option<Self> {
        let mut reach = shapes.first()?.reach()?;
        for shape in &shapes[1..] {
            reach = reach.merge(shape.reach()?);
        }
        Some(Self {
            id: Id::new(),
            commit: CommitCounter::default(),
            reach,
            draw: Draw::Group(shapes.into()),
        })
    }
}

impl Element for ScanoutShapeElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size((f64::from(self.reach.size.w), f64::from(self.reach.size.h)).into())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.reach
    }
}

impl<R: EffectRenderer> RenderElement<R> for ScanoutShapeElement {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        _src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
        _cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        match &self.draw {
            Draw::Shape(shape) => R::effects(frame).draw_on_scanout(shape, dst, damage),
            Draw::Group(shapes) => {
                for shape in shapes.iter() {
                    let Some(reach) = shape.reach() else { continue };
                    if damage
                        .iter()
                        .any(|r| reach.overlaps(Rectangle::new(r.loc + dst.loc, r.size)))
                    {
                        R::effects(frame).draw_on_scanout(shape, dst, damage)?;
                    }
                }
                Ok(())
            }
        }
    }
}

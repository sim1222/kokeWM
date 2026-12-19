// SPDX-License-Identifier: GPL-3.0-or-later
//! The elements of one output front to back (its cursor and the drag's icon, its overlays,
//! the input method's popups, then its layer-shell surfaces around its windows), and what
//! the cursor and overlays keep across frames. The cursor is one element
//! (`elements::cursor`) that draws into the output's cursor tile, not into the scene.

use std::any::Any;
use std::collections::HashMap;
use std::rc::Rc;

use koke_color::{AdaptTarget, TargetGamut};
use koke_geom::{
    GeomError, GlobalLogical, Homography, OutputFrame, OutputPhysical, Point, Rect, Size,
};
use koke_render::ops::TextureColor;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::{Element as _, Id, Kind};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{Color32F, ImportAll, ImportMem};
use smithay::utils::Rectangle;
use smithay::utils::Transform;

use super::backdrop::BackdropElement;
use super::color::{ColorSurfaceElement, RootColor, SceneColor};
use super::commit::commit_of;
use super::cube::cube_elements;
use super::cursor::{CursorIdentity, CursorPiece};
use super::declared::declared_elements;
use super::effect::{BackdropEffect, EffectRenderer, PlaneEffect, Radii, RoundedArea, SdfShape};
use super::image::ImageElement;
use super::overview::overview_elements;
use super::plane::{PlaneElement, ShapeElement};
use super::scanout::ScanoutShapeElement;
use super::scene::{
    CaptureContent, EffectNamespace, OutputElement, OverlayKey, ScanoutShape, SceneAnnotations,
    SceneBackdrop, SceneCover, SceneCursor, SceneCursorDecoration, SceneElements, SceneFade,
    SceneImage, SceneIndicator, SceneLayer, SceneOverlay, ScenePost, SceneScanoutShape,
    SceneSnapPreview, SceneSnapshot, SceneSolid, SceneWindow, SurfaceElement, fullscreen_elements,
    layer_elements, lock_surface_elements, surface_elements, surface_tree_elements,
    surface_tree_surfaces, window_elements,
};
use crate::geom_bridge::{
    buffer_size_to_smithay, point_to_smithay, rect_to_smithay, render_scale_to_smithay,
};

/// What the cursor and the overlays of one output keep across frames: their element ids and
/// commits, and the textures of their images. An overlay missing from a frame is forgotten.
#[derive(Debug, Default)]
pub(crate) struct OverlayCache {
    entries: HashMap<OverlayKey, Entry>,
    cursor: CursorIdentity,
    /// The identity of the element of a cursor of the policy's (m6-plan 4.8): never offered
    /// to the cursor plane.
    policy_cursor: CursorIdentity,
    /// Which of the two cursors the last elements showed: the plain one, the policy's.
    cursors_shown: (bool, bool),
}

/// The element of one overlay: its identity, and what it was made from.
#[derive(Debug)]
struct Entry {
    id: Id,
    commit: CommitCounter,
    contents: Contents,
}

#[derive(Debug)]
enum Contents {
    Solid(Color32F),
    Backdrop(BackdropEffect),
    /// The pixels the texture was imported from, and the texture (the renderer's
    /// `TextureId`, which the cache does not name).
    Image {
        pixels: Rc<[u8]>,
        texture: Box<dyn Any>,
    },
}

impl OverlayCache {
    /// An empty cache.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The captures of the backdrops are stale (the render state was invalidated): each
    /// backdrop takes a new element id, so that Smithay captures it again.
    pub(crate) fn invalidate(&mut self) {
        for entry in self.entries.values_mut() {
            if let Contents::Backdrop(_) = entry.contents {
                entry.id = Id::new();
            }
        }
    }

    /// The images' textures are of a renderer that is gone (a device rebuild): each image
    /// is imported again at its next frame, as a new element.
    pub(crate) fn forget_images(&mut self) {
        self.entries
            .retain(|_, entry| !matches!(entry.contents, Contents::Image { .. }));
    }

    /// Offers the cursor to the cursor plane from the next frame on, or stops (m5a-plan
    /// 4.4): the cursor's element is then a `Kind::Cursor` element with its pixels as its
    /// storage (`elements::cursor`).
    pub(crate) fn offer_cursor_plane(&mut self, offer: bool) {
        self.cursor.offer_plane(offer);
    }

    /// The id of the cursor's element.
    #[cfg(all(test, feature = "gpu-tests"))]
    pub(crate) fn cursor_id(&self) -> &Id {
        self.cursor.id()
    }

    /// The overlays the cache keeps something of.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// The element identity of the solid `key` of `color`: the same id, and a new commit
    /// when the color changed.
    fn solid(&mut self, key: OverlayKey, color: Color32F) -> (Id, CommitCounter) {
        let entry = self.entry(
            key,
            |c| matches!(c, Contents::Solid(_)),
            || Contents::Solid(color),
        );
        if let Contents::Solid(old) = &mut entry.contents
            && *old != color
        {
            *old = color;
            entry.commit.increment();
        }
        (entry.id.clone(), entry.commit)
    }

    /// The element identity of the backdrop `key` of `effect`: a new id when the effect
    /// changed (its capture is of another effect).
    fn backdrop(&mut self, key: OverlayKey, effect: BackdropEffect) -> (Id, CommitCounter) {
        let entry = self.entry(
            key,
            |c| matches!(c, Contents::Backdrop(e) if *e == effect),
            || Contents::Backdrop(effect),
        );
        (entry.id.clone(), entry.commit)
    }

    /// The element identity and texture of the image `image`: imported with `import` when
    /// the key is new or its pixels changed (a new id then), kept otherwise.
    fn image<T: Clone + 'static, E>(
        &mut self,
        image: &SceneImage,
        import: impl FnOnce() -> Result<T, E>,
    ) -> Result<(Id, CommitCounter, T), E> {
        let current = self
            .entries
            .get(&image.key)
            .and_then(|entry| match &entry.contents {
                Contents::Image { pixels, texture } if Rc::ptr_eq(pixels, &image.pixels) => texture
                    .downcast_ref::<T>()
                    .map(|t| (entry.id.clone(), entry.commit, t.clone())),
                _ => None,
            });
        if let Some(found) = current {
            return Ok(found);
        }
        let texture = import()?;
        let entry = Entry {
            id: Id::new(),
            commit: CommitCounter::default(),
            contents: Contents::Image {
                pixels: Rc::clone(&image.pixels),
                texture: Box::new(texture.clone()),
            },
        };
        let found = (entry.id.clone(), entry.commit, texture);
        self.entries.insert(image.key, entry);
        Ok(found)
    }

    /// The entry of `key`, made anew with `make` unless its contents are `same` kind.
    fn entry(
        &mut self,
        key: OverlayKey,
        same: impl FnOnce(&Contents) -> bool,
        make: impl FnOnce() -> Contents,
    ) -> &mut Entry {
        let keep = self.entries.get(&key).is_some_and(|e| same(&e.contents));
        if !keep {
            self.entries.insert(
                key,
                Entry {
                    id: Id::new(),
                    commit: CommitCounter::default(),
                    contents: make(),
                },
            );
        }
        self.entries.get_mut(&key).expect("just inserted or kept")
    }

    /// Forgets the overlays that are not in `kept`.
    fn retain(&mut self, kept: &[OverlayKey]) {
        self.entries.retain(|key, _| kept.contains(key));
    }
}

/// The elements of `scene` on `out`, front to back: the capture indicator's badge while it
/// shows and a pick's cover (drawn on the scanout alone: `elements::scanout`), then by
/// [`SceneLayer::FRONT_TO_BACK`]: the cursor (one `CursorElement` of an image, or of a
/// client's surface tree: [`surface_tree_surfaces`]; drawn into the cursor tile, not the
/// scene), the drag's icon
/// (a surface tree: [`surface_tree_elements`]), the overlays, the input method's popups
/// (surface trees), then the layer-shell surfaces of the overlay layer, the cube while it
/// shows ([`cube_elements`]: nothing behind its opaque background), the fullscreen
/// windows in front ([`fullscreen_elements`]), the top layer's, the snap preview, the other
/// windows' surfaces ([`surface_elements`]) and the layer-shell surfaces of the bottom and
/// background layers ([`layer_elements`]); while the session is locked, the lock surface
/// and the cover instead of anything behind them. An overlay (or window, layer surface,
/// popup, cursor or icon) whose position does not fit the output's physical coordinates is
/// left out and reported in `unplaced`. Fails if an image cannot be imported.
///
/// The surfaces are drawn in their colors (`scene.surface_colors`) for an SDR output; on
/// another output, with [`output_elements_at`].
#[cfg(test)]
pub(crate) fn output_elements<R>(
    r: &mut R,
    scene: &SceneSnapshot,
    out: &OutputFrame,
    cache: &mut OverlayCache,
) -> Result<SceneElements<R>, R::Error>
where
    R: EffectRenderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    output_elements_at(r, scene, out, cache, AdaptTarget::sdr())
}

/// As [`output_elements`], the surfaces adapted to `target`: what the output asks of the
/// windows it shows in its drawing color (its render state's, from the first frame of a
/// color on: CP-M5b-0's D-4).
pub(crate) fn output_elements_at<R>(
    r: &mut R,
    scene: &SceneSnapshot,
    out: &OutputFrame,
    cache: &mut OverlayCache,
    target: AdaptTarget,
) -> Result<SceneElements<R>, R::Error>
where
    R: EffectRenderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    let color = SceneColor {
        surfaces: scene.surface_colors.clone(),
        target,
    };
    let cursor_image = scene
        .cursor
        .iter()
        .filter_map(|cursor| match cursor {
            SceneCursor::Image(image) => Some(image.key),
            SceneCursor::Surface(_) => None,
        })
        .chain(scene.cursor_decoration.iter().map(|d| d.picture.key));
    let overlays = || scene.overlays.iter().map(OverlayRef::from);
    let kept: Vec<OverlayKey> = cursor_image.chain(overlays().map(|o| o.key())).collect();
    cache.retain(&kept);
    let mut elements = Vec::new();
    let mut unplaced = Vec::new();
    if let Some(indicator) = &scene.indicator {
        elements.extend(indicator_element(indicator, out).map(OutputElement::Scanout));
    }
    elements.extend(
        scene
            .scanout_panels
            .iter()
            .cloned()
            .map(OutputElement::Scanout),
    );
    elements.extend(
        scene
            .scanout_shapes
            .iter()
            .filter_map(|shape| scanout_shape_element(shape, out))
            .map(OutputElement::Scanout),
    );
    if let Some(post) = &scene.post {
        elements.push(OutputElement::Solid(post_marker(post, out)));
    }
    for layer in SceneLayer::FRONT_TO_BACK {
        let shown: Vec<OverlayRef<'_>> = match layer {
            SceneLayer::Cursor => {
                cache.cursor.hdr_pixels(scene.hdr_cursor.as_ref());
                let pieces = match &scene.cursor {
                    None => Vec::new(),
                    Some(SceneCursor::Image(image)) => match image_element(r, image, out, cache)? {
                        Ok(element) => {
                            let memory = if scene.hdr_cursor.is_some() {
                                None
                            } else {
                                cache.cursor.memory(image)
                            };
                            vec![CursorPiece::Image(element.with_memory(memory))]
                        }
                        Err(e) => {
                            unplaced.push(e);
                            Vec::new()
                        }
                    },
                    Some(SceneCursor::Surface(tree)) => match surface_tree_surfaces(r, tree, out) {
                        Ok(surfaces) => cursor_pieces(surfaces, &color.tree(&tree.surface)),
                        Err(e) => {
                            unplaced.push(e);
                            Vec::new()
                        }
                    },
                };
                let scale = render_scale_to_smithay(out.scale());
                let plain_was = cache.cursor.commit();
                let policy_was = cache.policy_cursor.commit();
                // A cursor of the policy's: in the tile under the plain cursor (which may be
                // on its plane), or instead of it (m6-plan 4.8, 12 の 27).
                let mut picture = None;
                if let Some(decoration) = &scene.cursor_decoration {
                    let hdr = target.gamut() == TargetGamut::Bt2020;
                    match policy_cursor_plane(r, decoration, out, cache, hdr)? {
                        Ok(plane) => picture = plane.map(CursorPiece::Picture),
                        Err(e) => unplaced.push(e),
                    }
                }
                // Composited, the two are one element, the plain cursor's pieces in front:
                // Smithay draws an element only where the frame's damage touches it, and the
                // tile is composited anew from the elements a frame draws, so damage under
                // one of two elements would leave the other out of the tile (and of the
                // captures that embed it). Offered to the cursor plane, the plain cursor is
                // its own element, and the policy's, never offered, is alone in the tile.
                let (mut plain, mut policy) = if cache.cursor.offers() {
                    let plain = cache.cursor.element(pieces, scale);
                    let policy = cache
                        .policy_cursor
                        .element(picture.into_iter().collect(), scale);
                    (plain, policy)
                } else {
                    let mut pieces = pieces;
                    pieces.extend(picture);
                    (cache.cursor.element(pieces, scale), None)
                };
                // The tile is composited anew from the cursors a frame draws: when one
                // changes, comes or goes, the others are drawn again.
                let plain_changed = plain.is_some() && cache.cursor.commit() != plain_was;
                let policy_changed = policy.is_some() && cache.policy_cursor.commit() != policy_was;
                let shown = (plain.is_some(), policy.is_some());
                if plain_changed || policy_changed || shown != cache.cursors_shown {
                    if let Some(p) = plain.as_mut().filter(|_| !plain_changed) {
                        cache.cursor.redraw(p);
                    }
                    if let Some(d) = policy.as_mut().filter(|_| !policy_changed) {
                        cache.policy_cursor.redraw(d);
                    }
                }
                cache.cursors_shown = shown;
                elements.extend(plain.map(OutputElement::Cursor));
                elements.extend(policy.map(OutputElement::Cursor));
                if let Some(icon) = &scene.drag_icon {
                    let icon = surface_tree_elements(r, icon, out, &color);
                    elements.extend(icon.elements);
                    unplaced.extend(icon.unplaced);
                }
                continue;
            }
            SceneLayer::Fade => {
                if let Some(fade) = &scene.fade {
                    elements.push(fade_element(fade, out));
                }
                continue;
            }
            SceneLayer::DebugOverlays => overlays().collect(),
            SceneLayer::Lock => {
                let Some(lock) = &scene.lock else {
                    continue;
                };
                if let Some(tree) = &lock.surface {
                    let surface =
                        lock_surface_elements(r, tree, out, scene.scanout.as_ref(), &color);
                    elements.extend(surface.elements);
                    unplaced.extend(surface.unplaced);
                }
                elements.push(cover_element(&lock.cover, out));
                // Nothing behind the cover is drawn, so that no client buffer of the
                // desktop is part of a locked frame.
                break;
            }
            SceneLayer::Overview => {
                // One mode shows at a time: the expo or the switcher from thumbnails, the
                // cube drawing its faces itself, or a declared mode's nodes (O2).
                let mut opaque = false;
                if let Some(overview) = &scene.overview {
                    let drawn = overview_elements(r, overview, out, scene.effects, &color);
                    elements.extend(drawn.elements);
                    unplaced.extend(drawn.unplaced);
                    opaque |= overview.hides_behind();
                }
                if let Some(cube) = &scene.cube {
                    let drawn = cube_elements(r, cube, scene, out, scene.effects, &color);
                    elements.extend(drawn.elements);
                    unplaced.extend(drawn.unplaced);
                    opaque |= cube.background.color.a() >= 1.0;
                }
                if let Some(declared) = &scene.declared {
                    let drawn = declared_elements(r, declared, scene, out, scene.effects, &color);
                    elements.extend(drawn.elements);
                    unplaced.extend(drawn.unplaced);
                    opaque |= declared.hides_behind();
                }
                if opaque {
                    // Nothing behind an opaque backdrop is drawn, nor sampled.
                    break;
                }
                continue;
            }
            SceneLayer::Windows => {
                let windows = surface_elements(r, scene, out, &color);
                elements.extend(windows.elements);
                unplaced.extend(windows.unplaced);
                continue;
            }
            SceneLayer::Fullscreen => {
                let windows = fullscreen_elements(r, scene, out, &color);
                elements.extend(windows.elements);
                unplaced.extend(windows.unplaced);
                continue;
            }
            SceneLayer::Overlay | SceneLayer::Top | SceneLayer::Bottom | SceneLayer::Background => {
                let panels = layer_elements(r, scene, layer, out, &color);
                elements.extend(panels.elements);
                unplaced.extend(panels.unplaced);
                continue;
            }
            SceneLayer::Annotations => {
                if let Some(lines) = &scene.annotations {
                    elements.extend(
                        annotation_elements(lines, out)
                            .into_iter()
                            .map(OutputElement::Shape),
                    );
                }
                continue;
            }
            SceneLayer::SnapPreview => {
                if let Some(preview) = &scene.snap_preview {
                    match snap_preview_elements(preview, out) {
                        Ok(shapes) => elements.extend(shapes.into_iter().map(OutputElement::Shape)),
                        Err(e) => unplaced.push(e),
                    }
                }
                continue;
            }
            SceneLayer::ImePopup => {
                for tree in &scene.ime_popups {
                    let popup = surface_tree_elements(r, tree, out, &color);
                    elements.extend(popup.elements);
                    unplaced.extend(popup.unplaced);
                }
                continue;
            }
        };
        for overlay in shown {
            match overlay_element(r, overlay, out, cache)? {
                Ok(element) => elements.push(element),
                Err(e) => unplaced.push(e),
            }
        }
    }
    Ok(SceneElements { elements, unplaced })
}

/// The pieces of a client's cursor surface tree (`surfaces`, front to back) in their colors
/// (`root`): Smithay's plain element for a surface drawn as it is (which the cursor plane can
/// take), else a [`ColorSurfaceElement`] (composited into the cursor tile: J-2918).
fn cursor_pieces<R>(surfaces: Vec<SurfaceElement<R>>, root: &RootColor) -> Vec<CursorPiece<R>>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    surfaces
        .into_iter()
        .map(|e| match root.surface_draw(e.id()) {
            Some((id, color)) => {
                CursorPiece::ColorSurface(ColorSurfaceElement::new(e.0, id, color))
            }
            None => CursorPiece::Surface(e),
        })
        .collect()
}

/// The elements of a capture's offscreen `out` (its corner at the global origin) showing
/// `content`, front to back: a window's surfaces (its popups included) with its geometry's
/// corner at the offscreen's, without kokeWM's decoration; or the cursor's own image (its
/// theme image, or its surface tree) drawn into the scene, not into a cursor tile; or the
/// picture of a cursor of the policy's stretched over its rectangle as the tile stretches it
/// (its colors as declared: a capture's cursor is SDR content), the plain cursor's image in
/// front of it if it has one (judgment-log 140). The surfaces are drawn in their colors as an
/// output of `color`'s target shows them (J-2918; a window's capture in the app encodes its
/// raw layer instead). What cannot be placed is reported in `unplaced`; fails if an image
/// cannot be imported.
pub(crate) fn capture_elements<R>(
    r: &mut R,
    content: &CaptureContent,
    out: &OutputFrame,
    cache: &mut OverlayCache,
    color: &SceneColor,
) -> Result<SceneElements<R>, R::Error>
where
    R: EffectRenderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    let plain_key = |cursor: &SceneCursor| match cursor {
        SceneCursor::Image(image) => Some(image.key),
        SceneCursor::Surface(_) => None,
    };
    let kept: Vec<OverlayKey> = match content {
        CaptureContent::Window(_) => Vec::new(),
        CaptureContent::Cursor(cursor) => plain_key(cursor).into_iter().collect(),
        CaptureContent::PolicyCursor { picture, plain } => std::iter::once(picture.picture.key)
            .chain(plain.as_ref().and_then(plain_key))
            .collect(),
    };
    cache.retain(&kept);
    Ok(match content {
        CaptureContent::Window(window) => {
            let window = SceneWindow {
                window: window.clone(),
                loc: koke_geom::Point::new(0.0, 0.0),
                decoration: None,
                visual: None,
                layer: None,
                crossfade: None,
            };
            window_elements(
                r,
                std::slice::from_ref(&window),
                out,
                EffectNamespace::default(),
                None,
                color,
            )
        }
        CaptureContent::Cursor(cursor) => own_cursor_elements(r, cursor, out, cache, color)?,
        CaptureContent::PolicyCursor { picture, plain } => {
            let mut placed = match plain {
                Some(cursor) => own_cursor_elements(r, cursor, out, cache, color)?,
                None => SceneElements {
                    elements: Vec::new(),
                    unplaced: Vec::new(),
                },
            };
            match policy_cursor_plane(r, picture, out, cache, false)? {
                Ok(plane) => placed.elements.extend(plane.map(OutputElement::Picture)),
                Err(e) => placed.unplaced.push(e),
            }
            placed
        }
    })
}

/// The elements of the plain cursor's own image `cursor` in a capture's offscreen `out`:
/// its theme image, or its surface tree in its colors as `color`'s target shows it.
fn own_cursor_elements<R>(
    r: &mut R,
    cursor: &SceneCursor,
    out: &OutputFrame,
    cache: &mut OverlayCache,
    color: &SceneColor,
) -> Result<SceneElements<R>, R::Error>
where
    R: EffectRenderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    Ok(match cursor {
        SceneCursor::Image(image) => match image_element(r, image, out, cache)? {
            Ok(image) => SceneElements {
                elements: vec![OutputElement::Image(image)],
                unplaced: Vec::new(),
            },
            Err(e) => SceneElements {
                elements: Vec::new(),
                unplaced: vec![e],
            },
        },
        SceneCursor::Surface(tree) => surface_tree_elements(r, tree, out, color),
    })
}

/// The element of `cover`: all of `out`'s pixels.
fn cover_element<R>(cover: &SceneCover, out: &OutputFrame) -> OutputElement<R>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    SolidColorRenderElement::new(
        cover.id.clone(),
        rect_to_smithay(Rect::from_size(out.physical_size())),
        CommitCounter::default(),
        cover.color,
        Kind::Unspecified,
    )
    .into()
}

/// The element of the start's `fade` on `out`: black over the whole output at its alpha
/// (premultiplied). Its commit follows the alpha, which its color carries.
fn fade_element<R>(fade: &SceneFade, out: &OutputFrame) -> OutputElement<R>
where
    R: EffectRenderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let alpha = fade.alpha.clamp(0.0, 1.0) as f32;
    SolidColorRenderElement::new(
        fade.id.clone(),
        rect_to_smithay(Rect::from_size(out.physical_size())),
        CommitCounter::from(alpha.to_bits() as usize),
        Color32F::new(0.0, 0.0, 0.0, alpha),
        Kind::Unspecified,
    )
    .into()
}

/// The elements of `preview` on `out`, front to back: its border (none of no width), then
/// its fill, as shapes over the output's physical pixels of its rectangle, the border's
/// width scaled.
fn snap_preview_elements(
    preview: &SceneSnapPreview,
    out: &OutputFrame,
) -> Result<Vec<ShapeElement>, GeomError> {
    let area = RoundedArea {
        rect: out.rect_to_physical(preview.rect)?.to_f64(),
        radii: Radii([0.0; 4]),
    };
    let width = preview.border_width * out.scale().as_f64();
    let border = (width > 0.0).then_some((
        preview.border_id.clone(),
        SdfShape::Border {
            area,
            width,
            color: preview.border,
        },
    ));
    let fill = (
        preview.id.clone(),
        SdfShape::Fill {
            area,
            color: preview.color,
        },
    );
    Ok(border
        .into_iter()
        .chain([fill])
        .filter_map(|(id, shape)| ShapeElement::new(id, CommitCounter::default(), shape))
        .collect())
}

/// The marker of an output's post-processing ([`ScenePost`]): transparent, over all of the
/// output, whose every pixel a warped frame's encodes rewrite.
fn post_marker(post: &ScenePost, out: &OutputFrame) -> SolidColorRenderElement {
    let size = out.physical_size();
    SolidColorRenderElement::new(
        post.marker.clone(),
        Rectangle::from_size((size.w(), size.h()).into()),
        post.commit,
        Color32F::TRANSPARENT,
        Kind::Unspecified,
    )
}

/// The capture indicator's badge on `out` (m6-plan 4.6): its circle over the output's
/// physical pixels, its radius scaled, drawn on the scanout alone. Its commit changes with the
/// shape (another scale or place).
fn indicator_element(indicator: &SceneIndicator, out: &OutputFrame) -> Option<ScanoutShapeElement> {
    let k = out.scale().as_f64();
    let origin = out.origin();
    let x = (indicator.center.x() - f64::from(origin.x())) * k;
    let y = (indicator.center.y() - f64::from(origin.y())) * k;
    let r = indicator.radius * k;
    let shape = SdfShape::Fill {
        area: RoundedArea {
            rect: Rect::from_edges(x - r, y - r, x + r, y + r).ok()?,
            radii: Radii([r; 4]),
        },
        color: indicator.color,
    };
    ScanoutShapeElement::new(indicator.id.clone(), commit_of(&shape), shape)
}

/// A shape of the scanout alone on `out` (m6-plan 4.6: a pick's cover): over the output's
/// physical pixels, its radius and width scaled. Its commit changes with the shape.
fn scanout_shape_element(
    shape: &SceneScanoutShape,
    out: &OutputFrame,
) -> Option<ScanoutShapeElement> {
    let k = out.scale().as_f64();
    let origin = out.origin();
    let physical = |p: Point<f64, GlobalLogical>| {
        Point::<f64, OutputPhysical>::new(
            (p.x() - f64::from(origin.x())) * k,
            (p.y() - f64::from(origin.y())) * k,
        )
    };
    let area = |rect: Rect<f64, GlobalLogical>, radius: f64| {
        let (a, b) = (
            physical(rect.origin()),
            physical(Point::new(rect.right(), rect.bottom())),
        );
        Some(RoundedArea {
            rect: Rect::from_edges(a.x(), a.y(), b.x(), b.y()).ok()?,
            radii: Radii([radius * k; 4]),
        })
    };
    let sdf = match shape.shape {
        ScanoutShape::Fill {
            rect,
            radius,
            color,
        } => SdfShape::Fill {
            area: area(rect, radius)?,
            color,
        },
        ScanoutShape::Border {
            rect,
            radius,
            width,
            color,
        } => SdfShape::Border {
            area: area(rect, radius)?,
            width: width * k,
            color,
        },
        ScanoutShape::Segment {
            from,
            to,
            width,
            color,
        } => SdfShape::Segment {
            from: physical(from),
            to: physical(to),
            width: width * k,
            color,
        },
    };
    ScanoutShapeElement::new(shape.id.clone(), commit_of(&sdf), sdf)
}

/// annotate's lines on `out` (m4-plan E19), newest first: each piece a segment over the
/// output's physical pixels, its width scaled.
fn annotation_elements(lines: &SceneAnnotations, out: &OutputFrame) -> Vec<ShapeElement> {
    let k = out.scale().as_f64();
    let origin = out.origin();
    let physical = |p: Point<f64, GlobalLogical>| {
        Point::<f64, OutputPhysical>::new(
            (p.x() - f64::from(origin.x())) * k,
            (p.y() - f64::from(origin.y())) * k,
        )
    };
    lines
        .marks
        .iter()
        .rev()
        .filter_map(|mark| {
            let shape = SdfShape::Segment {
                from: physical(mark.from),
                to: physical(mark.to),
                width: lines.width * k,
                color: lines.color,
            };
            // Its color or width alone may change (the configuration read anew: CP-M4-4
            // R4-3).
            ShapeElement::new(mark.id.clone(), commit_of(&shape), shape)
        })
        .collect()
}

/// The cursor or one overlay of a snapshot.
#[derive(Copy, Clone)]
enum OverlayRef<'a> {
    Image(&'a SceneImage),
    Solid(&'a SceneSolid),
    Backdrop(&'a SceneBackdrop),
}

impl<'a> From<&'a SceneOverlay> for OverlayRef<'a> {
    fn from(overlay: &'a SceneOverlay) -> Self {
        match overlay {
            SceneOverlay::Image(i) => Self::Image(i),
            SceneOverlay::Solid(s) => Self::Solid(s),
            SceneOverlay::Backdrop(b) => Self::Backdrop(b),
        }
    }
}

impl OverlayRef<'_> {
    fn key(&self) -> OverlayKey {
        match self {
            Self::Image(i) => i.key,
            Self::Solid(s) => s.key,
            Self::Backdrop(b) => b.key,
        }
    }
}

/// The element of one overlay: `Ok(Err)` if it cannot be placed on `out`, `Err` if its
/// image cannot be imported.
fn overlay_element<R>(
    r: &mut R,
    overlay: OverlayRef<'_>,
    out: &OutputFrame,
    cache: &mut OverlayCache,
) -> Result<Result<OutputElement<R>, GeomError>, R::Error>
where
    R: EffectRenderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    let element = match overlay {
        OverlayRef::Image(image) => match image_element(r, image, out, cache)? {
            Ok(image) => image.into(),
            Err(e) => return Ok(Err(e)),
        },
        OverlayRef::Solid(solid) => {
            let geometry = match out.rect_to_physical(solid.rect) {
                Ok(rect) => rect_to_smithay(rect),
                Err(e) => return Ok(Err(e)),
            };
            let (id, commit) = cache.solid(solid.key, solid.color);
            SolidColorRenderElement::new(id, geometry, commit, solid.color, Kind::Unspecified)
                .into()
        }
        OverlayRef::Backdrop(backdrop) => {
            let geometry = match out.rect_to_physical(backdrop.rect) {
                Ok(rect) => rect_to_smithay(rect),
                Err(e) => return Ok(Err(e)),
            };
            let (id, commit) = cache.backdrop(backdrop.key, backdrop.effect);
            BackdropElement::new(id, geometry, commit, backdrop.effect).into()
        }
    };
    Ok(Ok(element))
}

/// The plane of a cursor of the policy's on `out` (m6-plan 4.8; the cursor tile's piece, or a
/// capture's own image of it): its picture's texture stretched over its rectangle at the
/// output's scale, its corner on the output's pixel grid, at least a pixel a side (a
/// replacement never hides the plain cursor with nothing drawn), its colors multiplied by its
/// brightness on an HDR output (`hdr`); `None` if its place cannot be made. Fails if the
/// picture cannot be imported.
fn policy_cursor_plane<R>(
    r: &mut R,
    decoration: &SceneCursorDecoration,
    out: &OutputFrame,
    cache: &mut OverlayCache,
    hdr: bool,
) -> Result<Result<Option<PlaneElement<R>>, GeomError>, R::Error>
where
    R: EffectRenderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    let corner = match out.snap(decoration.rect.origin()) {
        Ok(corner) => corner,
        Err(e) => return Ok(Err(e)),
    };
    let scale = out.scale().as_f64();
    let size = Size::new(
        (decoration.rect.width() * scale).round().max(1.0),
        (decoration.rect.height() * scale).round().max(1.0),
    );
    let Some(area) = size
        .ok()
        .filter(|s| !s.is_empty())
        .and_then(|s| Rect::new(corner.to_f64(), s).ok())
    else {
        return Ok(Ok(None));
    };
    let picture = &decoration.picture;
    let (id, commit, texture) = cache.image(picture, || {
        r.import_memory(
            &picture.pixels,
            Fourcc::Argb8888,
            buffer_size_to_smithay(picture.size),
            false,
        )
    })?;
    let b = if hdr {
        decoration.brightness as f32
    } else {
        1.0
    };
    let src =
        Rectangle::from_size((f64::from(picture.size.w()), f64::from(picture.size.h())).into());
    let effect = PlaneEffect {
        area: RoundedArea {
            rect: area,
            radii: Radii::SQUARE,
        },
        transform: Homography::identity(),
        tint: [b, b, b, 1.0],
        color: TextureColor::BLEND_SPACE,
    };
    Ok(Ok(PlaneElement::new(
        id,
        commit,
        texture,
        src,
        Transform::Normal,
        effect,
    )))
}

/// The element of the image `image` (an overlay's or the cursor's) at its snapped place:
/// `Ok(Err)` if it cannot be placed on `out`, `Err` if it cannot be imported.
fn image_element<R>(
    r: &mut R,
    image: &SceneImage,
    out: &OutputFrame,
    cache: &mut OverlayCache,
) -> Result<Result<ImageElement<R::TextureId>, GeomError>, R::Error>
where
    R: EffectRenderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    let loc = match out.snap(image.loc) {
        Ok(loc) => point_to_smithay(loc),
        Err(e) => return Ok(Err(e)),
    };
    let (id, commit, texture) = cache.image(image, || {
        r.import_memory(
            &image.pixels,
            Fourcc::Argb8888,
            buffer_size_to_smithay(image.size),
            false,
        )
    })?;
    Ok(Ok(ImageElement::new(id, commit, texture, loc)))
}

#[cfg(all(test, feature = "testkit"))]
mod tests {
    use std::rc::Rc;

    use koke_geom::{OutputFrame, Point, Rect, Scale120, Size, Transform};
    use smithay::backend::renderer::Color32F;
    use smithay::backend::renderer::element::{Element, Id};
    use smithay::backend::renderer::utils::{CommitCounter, with_renderer_surface_state};
    use smithay::desktop::Window;
    use smithay::utils::{Physical, Rectangle};

    use super::{OverlayCache, capture_elements, output_elements};
    use crate::elements::color::SceneColor;
    use crate::elements::cursor::CursorPiece;
    use crate::elements::effect::{BackdropEffect, Radii, RoundedArea, SdfShape};
    use crate::elements::scene::{
        CaptureContent, OutputElement, OverlayKey, PostWarp, SceneBackdrop, SceneCover,
        SceneCursor, SceneImage, SceneLock, SceneOverlay, ScenePost, SceneSnapPreview,
        SceneSnapshot, SceneSolid, SceneSurface, SceneWindow,
    };
    use crate::testkit::client::{ClientSurface, TestClient};
    use crate::testkit::fixture::Fixture;
    use crate::testkit::recording::{RecordedOp, RecordingRenderer};

    type Elements = Vec<OutputElement<RecordingRenderer>>;

    fn frame(wire: u32) -> OutputFrame {
        OutputFrame::new(
            Point::new(0, 0),
            Size::new(640, 480).expect("a valid size"),
            Scale120::from_wire(wire).expect("a valid scale"),
            Transform::Normal,
        )
        .expect("a valid output frame")
    }

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect<f64, koke_geom::GlobalLogical> {
        Rect::new(Point::new(x, y), Size::new(w, h).expect("a valid size")).expect("a rect")
    }

    fn phys(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Physical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    /// A `w`x`h` image of premultiplied half-transparent gray.
    fn pixels(w: i32, h: i32) -> Rc<[u8]> {
        vec![64; (w * h * 4) as usize].into()
    }

    fn image(key: u64, pixels: &Rc<[u8]>, (w, h): (i32, i32), (x, y): (f64, f64)) -> SceneImage {
        SceneImage {
            key: OverlayKey(key),
            pixels: Rc::clone(pixels),
            size: Size::new(w, h).expect("a valid size"),
            loc: Point::new(x, y),
        }
    }

    fn solid(key: u64, at: Rect<f64, koke_geom::GlobalLogical>, c: f32) -> SceneOverlay {
        SceneOverlay::Solid(SceneSolid {
            key: OverlayKey(key),
            rect: at,
            color: Color32F::new(c, c, c, 1.0),
        })
    }

    fn backdrop(
        key: u64,
        at: Rect<f64, koke_geom::GlobalLogical>,
        effect: BackdropEffect,
    ) -> SceneOverlay {
        SceneOverlay::Backdrop(SceneBackdrop {
            key: OverlayKey(key),
            rect: at,
            effect,
        })
    }

    fn elements(
        renderer: &mut RecordingRenderer,
        scene: &SceneSnapshot,
        out: &OutputFrame,
        cache: &mut OverlayCache,
    ) -> Elements {
        let placed = output_elements(renderer, scene, out, cache).expect("the elements");
        assert!(placed.unplaced.is_empty(), "{:?}", placed.unplaced);
        placed.elements
    }

    fn ids(elements: &Elements) -> Vec<Id> {
        elements.iter().map(|e| e.id().clone()).collect()
    }

    fn commits(elements: &Elements) -> Vec<CommitCounter> {
        elements.iter().map(Element::current_commit).collect()
    }

    /// The ids of the pieces of the cursor `cursor`.
    fn piece_ids(cursor: &OutputElement<RecordingRenderer>) -> Vec<Id> {
        let OutputElement::Cursor(cursor) = cursor else {
            panic!("not the cursor: {cursor:?}");
        };
        cursor.pieces().iter().map(|p| p.id().clone()).collect()
    }

    fn imports(renderer: &RecordingRenderer) -> usize {
        renderer
            .resource_ops()
            .iter()
            .filter(|op| matches!(op, RecordedOp::ImportMemory { .. }))
            .count()
    }

    /// One mapped toplevel of a fixture client.
    fn mapped_window() -> (Fixture, TestClient, Window) {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        fixture
            .map_toplevel(&mut client)
            .expect("a mapped toplevel");
        let window = fixture
            .state()
            .windows()
            .iter()
            .map(|(_, record)| record.window().clone())
            .next()
            .expect("one window");
        (fixture, client, window)
    }

    /// CP-M4-4 R4-3 (`ShapeElement`'s contract): annotate's lines drawn again in another
    /// color only (the configuration read anew) are told to have changed, and so is the
    /// cube's background: their commits follow their colors.
    #[test]
    fn a_change_of_color_alone_changes_the_lines_and_the_cubes_background() {
        use crate::elements::scene::{SceneAnnotations, SceneCube, SceneMark};
        let mark = Id::new();
        let lines = |color: Color32F| SceneSnapshot {
            annotations: Some(SceneAnnotations {
                marks: vec![SceneMark {
                    id: mark.clone(),
                    from: Point::new(10.0, 10.0),
                    to: Point::new(60.0, 40.0),
                }],
                width: 4.0,
                color,
            }),
            ..SceneSnapshot::default()
        };
        let background = Id::new();
        let cube = |color: Color32F| SceneSnapshot {
            cube: Some(SceneCube {
                background: SceneCover {
                    id: background.clone(),
                    color,
                },
                faces: Vec::new(),
            }),
            ..SceneSnapshot::default()
        };
        let out = frame(120);
        let red = Color32F::new(1.0, 0.0, 0.0, 1.0);
        let blue = Color32F::new(0.0, 0.0, 1.0, 1.0);
        for (what, scene) in [
            ("lines", &lines as &dyn Fn(Color32F) -> SceneSnapshot),
            ("cube", &cube),
        ] {
            let mut renderer = RecordingRenderer::new();
            let mut cache = OverlayCache::new();
            let first = elements(&mut renderer, &scene(red), &out, &mut cache);
            let same = elements(&mut renderer, &scene(red), &out, &mut cache);
            let other = elements(&mut renderer, &scene(blue), &out, &mut cache);
            assert_eq!(ids(&first), ids(&other), "{what}: the same elements");
            assert_eq!(commits(&first), commits(&same), "{what}: unchanged");
            assert_ne!(commits(&first), commits(&other), "{what}: recolored");
        }
    }

    /// Plan 4.5: front to back, the cursor, the overlays in their order, then the windows.
    #[test]
    fn elements_are_the_cursor_then_the_overlays_then_the_windows() {
        let (_fixture, _client, window) = mapped_window();
        let cursor = pixels(4, 4);
        let picture = pixels(8, 8);
        let scene = SceneSnapshot {
            indicator: None,
            scanout_panels: Vec::new(),
            scanout_shapes: Vec::new(),
            annotations: None,
            cursor_decoration: None,
            post: None,
            cube: None,
            declared: None,
            scanout: None,
            hdr_cursor: None,
            surface_colors: None,
            ghosts: Vec::new(),
            overlay_ghosts: Vec::new(),
            windows: vec![SceneWindow {
                window,
                loc: Point::new(300.0, 300.0),
                decoration: None,
                visual: None,
                layer: None,
                crossfade: None,
            }],
            layers: Vec::new(),
            fullscreen: 0,
            overlays: vec![
                solid(1, rect(10.0, 10.0, 20.0, 20.0), 0.5),
                backdrop(2, rect(40.0, 10.0, 20.0, 20.0), BackdropEffect::Invert),
                SceneOverlay::Image(image(3, &picture, (8, 8), (70.0, 10.0))),
            ],
            cursor: Some(SceneCursor::Image(image(4, &cursor, (4, 4), (5.0, 5.0)))),
            lock: None,
            drag_icon: None,
            ime_popups: Vec::new(),
            snap_preview: None,
            captures: Vec::new(),
            effects: Default::default(),
            fade: None,
            overview: None,
        };
        let mut renderer = RecordingRenderer::new();

        let elements = elements(&mut renderer, &scene, &frame(120), &mut OverlayCache::new());

        let kinds: Vec<&str> = elements
            .iter()
            .map(|e| match e {
                OutputElement::Image(_) => "image",
                OutputElement::Solid(_) => "solid",
                OutputElement::Backdrop(_) => "backdrop",
                OutputElement::Surface(_) => "surface",
                OutputElement::Cursor(_) => "cursor",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["cursor", "solid", "backdrop", "image", "surface"]);
        let geometry: Vec<_> = elements.iter().map(|e| e.geometry(1.0.into())).collect();
        assert_eq!(geometry[0], phys(5, 5, 4, 4), "the cursor");
        assert_eq!(geometry[1], phys(10, 10, 20, 20));
        assert_eq!(geometry[2], phys(40, 10, 20, 20));
        assert_eq!(geometry[3], phys(70, 10, 8, 8));
        assert_eq!(geometry[4].loc, (300, 300).into(), "the window");
    }

    /// The snap preview is a translucent fill and a border inside its edge, as
    /// shapes over the windows (the border in front), in the output's physical pixels (the
    /// border's width scaled), that keep their identities from frame to frame. A border of
    /// no width is not drawn.
    #[test]
    fn the_snap_preview_is_drawn_over_the_windows() {
        let (_fixture, _client, window) = mapped_window();
        let (id, border_id) = (Id::new(), Id::new());
        let color = Color32F::new(0.25, 0.25, 0.5, 0.5);
        let border = Color32F::new(0.2, 0.2, 0.4, 0.8);
        let preview = |border_width| SceneSnapPreview {
            id: id.clone(),
            border_id: border_id.clone(),
            rect: rect(0.0, 20.0, 400.0, 300.0),
            color,
            border,
            border_width,
        };
        let scene = |border_width| SceneSnapshot {
            windows: vec![SceneWindow {
                window: window.clone(),
                loc: Point::new(300.0, 300.0),
                decoration: None,
                visual: None,
                layer: None,
                crossfade: None,
            }],
            snap_preview: Some(preview(border_width)),
            ..SceneSnapshot::default()
        };
        let mut renderer = RecordingRenderer::new();
        let mut cache = OverlayCache::new();

        let first = elements(&mut renderer, &scene(3.0), &frame(180), &mut cache);
        let again = elements(&mut renderer, &scene(3.0), &frame(180), &mut cache);

        let [
            OutputElement::Shape(edge),
            OutputElement::Shape(fill),
            OutputElement::Surface(_),
        ] = &first[..]
        else {
            panic!("the preview's border and fill, then the window: {first:?}");
        };
        let area = RoundedArea {
            rect: Rect::from_edges(0.0, 30.0, 600.0, 480.0).expect("a rect"),
            radii: Radii([0.0; 4]),
        };
        assert_eq!(fill.id(), &id);
        assert_eq!(fill.shape(), &SdfShape::Fill { area, color });
        assert_eq!(edge.id(), &border_id);
        assert_eq!(
            edge.shape(),
            &SdfShape::Border {
                area,
                width: 4.5,
                color: border
            }
        );
        // A pixel around for the edges' coverage.
        assert_eq!(fill.geometry(1.5.into()), phys(-1, 29, 602, 452));
        assert!(
            fill.opaque_regions(1.5.into()).is_empty()
                && edge.opaque_regions(1.5.into()).is_empty(),
            "the windows show through"
        );
        assert_eq!(ids(&again), ids(&first));
        assert_eq!(commits(&again), commits(&first));

        let borderless = elements(&mut renderer, &scene(0.0), &frame(180), &mut cache);
        let [OutputElement::Shape(fill), OutputElement::Surface(_)] = &borderless[..] else {
            panic!("the fill alone: {borderless:?}");
        };
        assert_eq!(fill.id(), &id);
    }

    /// A client's cursor surface is drawn first too (m2-plan A6): its surface tree at the
    /// output scale, its origin snapped to the pixel grid, in front of the windows.
    #[test]
    fn a_cursor_surface_is_drawn_in_front_at_its_snapped_place() {
        let (mut fixture, mut client, window) = mapped_window();
        fixture.pointer_at(10.0, 10.0);
        fixture.roundtrip(&mut client).expect("a roundtrip");
        client
            .set_cursor_surface((16, 8), (0, 0))
            .expect("a cursor surface");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        let id = fixture.output_id();
        let Some(SceneCursor::Surface(mut tree)) = fixture.state_mut().scene_cursor(id) else {
            panic!("the client's cursor surface");
        };

        for (wire, at, loc, size) in [
            (120, (20.4, 30.6), (20, 31), (16, 8)),
            (180, (20.4, 30.6), (31, 46), (24, 12)),
        ] {
            tree.loc = Point::new(at.0, at.1);
            let scene = SceneSnapshot {
                windows: vec![SceneWindow {
                    window: window.clone(),
                    loc: Point::new(0.0, 0.0),
                    decoration: None,
                    visual: None,
                    layer: None,
                    crossfade: None,
                }],
                cursor: Some(SceneCursor::Surface(tree.clone())),
                ..SceneSnapshot::default()
            };
            let mut renderer = RecordingRenderer::new();

            let elements = elements(
                &mut renderer,
                &scene,
                &frame(wire),
                &mut OverlayCache::new(),
            );

            let scale = f64::from(wire) / 120.0;
            let geometry: Vec<_> = elements.iter().map(|e| e.geometry(scale.into())).collect();
            let [OutputElement::Cursor(cursor), OutputElement::Surface(_)] = &elements[..] else {
                panic!("the cursor, then the window: {elements:?}");
            };
            assert!(
                matches!(cursor.pieces(), [CursorPiece::Surface(_)]),
                "{cursor:?}"
            );
            assert_eq!(cursor.client_buffers().count(), 1, "its surface's buffer");
            assert_eq!(geometry[0], phys(loc.0, loc.1, size.0, size.1), "{wire}");
            assert_eq!(geometry[1].loc, (0, 0).into(), "{wire}: the window");
        }
    }

    /// CP-M3-1a D1-1: a cursor surface committed with only another viewport source (no new
    /// buffer, so no damage, and the same size) keeps its piece's id, commit and place; the
    /// cursor gets a new commit all the same, so that the damage tracker draws it again.
    #[test]
    fn a_cursor_surface_showing_another_part_of_its_buffer_is_drawn_again() {
        let (mut fixture, mut client, _window) = mapped_window();
        fixture.pointer_at(10.0, 10.0);
        fixture.roundtrip(&mut client).expect("a roundtrip");
        client
            .set_cursor_surface((16, 8), (0, 0))
            .expect("a cursor surface");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        let mut renderer = RecordingRenderer::new();
        let mut cache = OverlayCache::new();
        let out = frame(120);
        let mut cursor = |fixture: &mut Fixture| {
            let id = fixture.output_id();
            let Some(tree) = fixture.state_mut().scene_cursor(id) else {
                panic!("the client's cursor surface");
            };
            let scene = SceneSnapshot {
                cursor: Some(tree),
                ..SceneSnapshot::default()
            };
            let elements = elements(&mut renderer, &scene, &out, &mut cache);
            let [OutputElement::Cursor(cursor)] = &elements[..] else {
                panic!("the cursor alone: {elements:?}");
            };
            let [piece] = cursor.pieces() else {
                panic!("one piece: {cursor:?}");
            };
            let piece = (
                piece.id().clone(),
                piece.current_commit(),
                piece.geometry(1.0.into()),
                piece.src(),
            );
            (cursor.id().clone(), cursor.current_commit(), piece)
        };

        let before = cursor(&mut fixture);
        client
            .set_viewport(
                ClientSurface::Cursor,
                Some([0.0, 0.0, 8.0, 8.0]),
                Some((16, 8)),
            )
            .expect("the cursor surface's viewport");
        client.commit_cursor_surface().expect("a commit");
        fixture.roundtrip(&mut client).expect("a roundtrip");
        let after = cursor(&mut fixture);

        let ((id, commit, piece), (id_after, commit_after, piece_after)) = (before, after);
        assert_eq!(piece_after.0, piece.0, "the piece's id");
        assert_eq!(piece_after.1, piece.1, "no new damage on the piece");
        assert_eq!(piece_after.2, piece.2, "the piece's place");
        assert_ne!(piece_after.3, piece.3, "another part of the buffer");
        assert_eq!(id_after, id);
        assert!(commit_after > commit, "the cursor is drawn again");
    }

    /// The icon of a drag is a client's surface right under the cursor, above the overlays
    /// (m2-plan 3.16), at its snapped position.
    #[test]
    fn the_drag_icon_is_under_the_cursor() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        for _ in 0..2 {
            fixture
                .map_toplevel(&mut client)
                .expect("a mapped toplevel");
        }
        let windows: Vec<Window> = fixture
            .state()
            .windows()
            .iter()
            .map(|(_, record)| record.window().clone())
            .collect();
        let icon = windows[1]
            .toplevel()
            .expect("an xdg toplevel")
            .wl_surface()
            .clone();
        let cursor = pixels(4, 4);
        let scene = SceneSnapshot {
            indicator: None,
            scanout_panels: Vec::new(),
            scanout_shapes: Vec::new(),
            annotations: None,
            cursor_decoration: None,
            post: None,
            cube: None,
            declared: None,
            scanout: None,
            hdr_cursor: None,
            surface_colors: None,
            ghosts: Vec::new(),
            overlay_ghosts: Vec::new(),
            windows: vec![SceneWindow {
                window: windows[0].clone(),
                loc: Point::new(300.0, 300.0),
                decoration: None,
                visual: None,
                layer: None,
                crossfade: None,
            }],
            layers: Vec::new(),
            fullscreen: 0,
            overlays: vec![solid(1, rect(10.0, 10.0, 20.0, 20.0), 0.5)],
            cursor: Some(SceneCursor::Image(image(2, &cursor, (4, 4), (5.0, 5.0)))),
            lock: None,
            drag_icon: Some(SceneSurface {
                surface: icon,
                loc: Point::new(100.4, 50.0),
            }),
            ime_popups: Vec::new(),
            snap_preview: None,
            captures: Vec::new(),
            effects: Default::default(),
            fade: None,
            overview: None,
        };
        let mut renderer = RecordingRenderer::new();

        let elements = elements(&mut renderer, &scene, &frame(180), &mut OverlayCache::new());

        let kinds: Vec<&str> = elements
            .iter()
            .map(|e| match e {
                OutputElement::Image(_) => "image",
                OutputElement::Solid(_) => "solid",
                OutputElement::Surface(_) => "surface",
                OutputElement::Cursor(_) => "cursor",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["cursor", "surface", "solid", "surface"]);
        assert_eq!(
            elements[1].geometry(1.5.into()),
            phys(151, 75, 96, 72),
            "the icon"
        );
    }

    /// m2-plan 3.16 and I6: the input method's candidate window is drawn under the cursor and
    /// above the windows, its surface's origin snapped to the output's pixel grid and drawn
    /// at the output's scale.
    #[test]
    fn the_input_methods_popup_is_above_the_windows_at_its_snapped_place() {
        let mut fixture = Fixture::new().expect("a fixture");
        let mut client = fixture.connect().expect("a client");
        for _ in 0..2 {
            fixture
                .map_toplevel(&mut client)
                .expect("a mapped toplevel");
        }
        let windows: Vec<Window> = fixture
            .state()
            .windows()
            .iter()
            .map(|(_, record)| record.window().clone())
            .collect();
        let popup = windows[1]
            .toplevel()
            .expect("an xdg toplevel")
            .wl_surface()
            .clone();
        let cursor = pixels(4, 4);
        let scene = SceneSnapshot {
            windows: vec![SceneWindow {
                window: windows[0].clone(),
                loc: Point::new(300.0, 300.0),
                decoration: None,
                visual: None,
                layer: None,
                crossfade: None,
            }],
            cursor: Some(SceneCursor::Image(image(2, &cursor, (4, 4), (5.0, 5.0)))),
            ime_popups: vec![SceneSurface {
                surface: popup,
                loc: Point::new(100.4, 50.0),
            }],
            ..SceneSnapshot::default()
        };
        let mut renderer = RecordingRenderer::new();

        let elements = elements(&mut renderer, &scene, &frame(180), &mut OverlayCache::new());

        let kinds: Vec<&str> = elements
            .iter()
            .map(|e| match e {
                OutputElement::Image(_) => "image",
                OutputElement::Surface(_) => "surface",
                OutputElement::Cursor(_) => "cursor",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["cursor", "surface", "surface"]);
        assert_eq!(
            elements[1].geometry(1.5.into()),
            phys(151, 75, 96, 72),
            "the popup"
        );
        assert_eq!(elements[2].geometry(1.5.into()).loc, (450, 450).into());
    }

    /// An image is drawn one pixel per physical pixel at its snapped position; solids and
    /// backdrops cover their rectangle snapped to the pixel grid, at every scale.
    #[test]
    fn images_are_unscaled_and_rectangles_follow_the_scale() {
        // (scale, image position snapped, the rectangle (10, 10, 20, 20) snapped)
        let cases = [
            (120, (10, 4), phys(10, 10, 20, 20)),
            (180, (15, 6), phys(15, 15, 30, 30)),
            (240, (20, 8), phys(20, 20, 40, 40)),
        ];
        let picture = pixels(10, 6);
        for (wire, loc, rectangle) in cases {
            let scene = SceneSnapshot {
                overlays: vec![
                    SceneOverlay::Image(image(1, &picture, (10, 6), (10.0, 4.0))),
                    solid(2, rect(10.0, 10.0, 20.0, 20.0), 0.5),
                    backdrop(3, rect(10.0, 10.0, 20.0, 20.0), BackdropEffect::Copy),
                ],
                ..SceneSnapshot::default()
            };
            let scale = Scale120::from_wire(wire).expect("a scale").as_f64().into();

            let elements = elements(
                &mut RecordingRenderer::new(),
                &scene,
                &frame(wire),
                &mut OverlayCache::new(),
            );

            let geometry: Vec<_> = elements.iter().map(|e| e.geometry(scale)).collect();
            assert_eq!(
                geometry,
                [phys(loc.0, loc.1, 10, 6), rectangle, rectangle],
                "scale {wire}"
            );
        }
    }

    /// An overlay keeps its element (id and commit) and its texture while it only moves,
    /// so Smithay redraws just where it was and where it goes.
    #[test]
    fn an_overlay_keeps_its_element_while_it_moves() {
        let picture = pixels(8, 8);
        let scene = |x: f64| SceneSnapshot {
            overlays: vec![
                solid(1, rect(x, 10.0, 20.0, 20.0), 0.5),
                backdrop(2, rect(x, 40.0, 20.0, 20.0), BackdropEffect::Invert),
            ],
            cursor: Some(SceneCursor::Image(image(3, &picture, (8, 8), (x, 70.0)))),
            ..SceneSnapshot::default()
        };
        let mut renderer = RecordingRenderer::new();
        let mut cache = OverlayCache::new();
        let out = frame(120);

        let first = elements(&mut renderer, &scene(10.0), &out, &mut cache);
        let moved = elements(&mut renderer, &scene(30.0), &out, &mut cache);

        assert_eq!(ids(&first), ids(&moved));
        assert_eq!(commits(&first), commits(&moved));
        assert_eq!(moved[0].geometry(1.0.into()).loc, (30, 70).into());
        assert_eq!(imports(&renderer), 1, "the image is imported once");
    }

    /// A solid of another color keeps its id with a new commit; an image of other pixels and
    /// a backdrop of another effect are new elements (the image imported again); a key
    /// that changes kind takes a new element.
    #[test]
    fn a_changed_overlay_shows_its_new_contents() {
        let (a, b) = (pixels(8, 8), pixels(8, 8));
        let scene = |c: f32, picture: &Rc<[u8]>, effect| SceneSnapshot {
            overlays: vec![
                solid(1, rect(10.0, 10.0, 20.0, 20.0), c),
                SceneOverlay::Image(image(2, picture, (8, 8), (40.0, 10.0))),
                backdrop(3, rect(70.0, 10.0, 20.0, 20.0), effect),
            ],
            ..SceneSnapshot::default()
        };
        let mut renderer = RecordingRenderer::new();
        let mut cache = OverlayCache::new();
        let out = frame(120);
        let first = elements(
            &mut renderer,
            &scene(0.5, &a, BackdropEffect::Invert),
            &out,
            &mut cache,
        );

        let recolored = elements(
            &mut renderer,
            &scene(0.25, &a, BackdropEffect::Invert),
            &out,
            &mut cache,
        );
        assert_eq!(ids(&recolored), ids(&first), "only the color changed");
        assert!(recolored[0].current_commit() > first[0].current_commit());
        assert_eq!(commits(&recolored)[1..], commits(&first)[1..]);
        assert_eq!(imports(&renderer), 1);

        let repainted = elements(
            &mut renderer,
            &scene(0.25, &b, BackdropEffect::Copy),
            &out,
            &mut cache,
        );
        assert_eq!(repainted[0].id(), recolored[0].id());
        assert_ne!(repainted[1].id(), recolored[1].id(), "other pixels");
        assert_ne!(repainted[2].id(), recolored[2].id(), "another effect");
        assert_eq!(imports(&renderer), 2, "the new pixels are imported");

        let swapped = SceneSnapshot {
            overlays: vec![solid(2, rect(40.0, 10.0, 8.0, 8.0), 0.5)],
            ..SceneSnapshot::default()
        };
        let solid = elements(&mut renderer, &swapped, &out, &mut cache);
        assert_ne!(solid[0].id(), repainted[1].id(), "the image became a solid");
    }

    /// ADR-011 decision 6: after an invalidation each backdrop is a new element, so Smithay
    /// captures it again; solids and images keep theirs (and their textures).
    #[test]
    fn invalidating_renews_only_the_backdrops() {
        let picture = pixels(8, 8);
        let scene = SceneSnapshot {
            overlays: vec![
                solid(1, rect(10.0, 10.0, 20.0, 20.0), 0.5),
                backdrop(2, rect(40.0, 10.0, 20.0, 20.0), BackdropEffect::Invert),
            ],
            cursor: Some(SceneCursor::Image(image(3, &picture, (8, 8), (70.0, 10.0)))),
            ..SceneSnapshot::default()
        };
        let mut renderer = RecordingRenderer::new();
        let mut cache = OverlayCache::new();
        let out = frame(120);
        let before = elements(&mut renderer, &scene, &out, &mut cache);

        cache.invalidate();
        let after = elements(&mut renderer, &scene, &out, &mut cache);

        assert_eq!(after[0].id(), before[0].id(), "the cursor");
        assert_eq!(after[1].id(), before[1].id(), "the solid");
        assert_ne!(after[2].id(), before[2].id(), "the backdrop");
        assert_eq!(imports(&renderer), 1);
        let again = elements(&mut renderer, &scene, &out, &mut cache);
        assert_eq!(ids(&again), ids(&after), "one new id per invalidation");
    }

    /// B6 (ADR-021): after a device rebuild the images' textures are of the old renderer.
    /// Forgotten, each image is imported again on the new renderer as a new element; the
    /// solids and backdrops keep theirs (the invalidation renews the backdrops).
    #[test]
    fn forgotten_images_are_imported_again_with_new_ids() {
        let picture = pixels(8, 8);
        let scene = SceneSnapshot {
            overlays: vec![
                solid(1, rect(10.0, 10.0, 20.0, 20.0), 0.5),
                SceneOverlay::Image(image(2, &picture, (8, 8), (40.0, 10.0))),
                backdrop(3, rect(70.0, 10.0, 20.0, 20.0), BackdropEffect::Invert),
            ],
            cursor: Some(SceneCursor::Image(image(
                4,
                &picture,
                (8, 8),
                (100.0, 10.0),
            ))),
            ..SceneSnapshot::default()
        };
        let mut old = RecordingRenderer::new();
        let mut cache = OverlayCache::new();
        let out = frame(120);
        let before = elements(&mut old, &scene, &out, &mut cache);
        assert_eq!(imports(&old), 2);

        cache.forget_images();
        let mut new = RecordingRenderer::new();
        let after = elements(&mut new, &scene, &out, &mut cache);

        assert_eq!(after[0].id(), before[0].id(), "the cursor");
        assert_ne!(
            piece_ids(&after[0]),
            piece_ids(&before[0]),
            "the cursor's image"
        );
        assert!(
            after[0].current_commit() > before[0].current_commit(),
            "the cursor is drawn again"
        );
        assert_eq!(after[1].id(), before[1].id(), "the solid");
        assert_ne!(after[2].id(), before[2].id(), "the overlay image");
        assert_eq!(after[3].id(), before[3].id(), "the backdrop");
        assert_eq!(imports(&new), 2, "both images on the new renderer");
        assert_eq!(imports(&old), 2, "nothing more on the old one");
        assert_eq!(cache.len(), 4);
        let again = elements(&mut new, &scene, &out, &mut cache);
        assert_eq!(ids(&again), ids(&after), "imported once");
        assert_eq!(imports(&new), 2);
    }

    /// An overlay left out of a frame is forgotten (its texture dropped); when it comes
    /// back, it is a new element.
    #[test]
    fn an_overlay_gone_is_forgotten() {
        let picture = pixels(8, 8);
        let with = SceneSnapshot {
            overlays: vec![SceneOverlay::Image(image(
                1,
                &picture,
                (8, 8),
                (10.0, 10.0),
            ))],
            ..SceneSnapshot::default()
        };
        let mut renderer = RecordingRenderer::new();
        let mut cache = OverlayCache::new();
        let out = frame(120);
        let first = elements(&mut renderer, &with, &out, &mut cache);
        assert_eq!(cache.len(), 1);

        let none = elements(&mut renderer, &SceneSnapshot::default(), &out, &mut cache);
        assert!(none.is_empty());
        assert_eq!(cache.len(), 0, "the image's texture is dropped");

        let back = elements(&mut renderer, &with, &out, &mut cache);
        assert_ne!(back[0].id(), first[0].id());
        assert_eq!(imports(&renderer), 2);
    }

    /// An overlay whose position does not fit the output is left out, like a window
    /// (CT-7); the others are still drawn.
    #[test]
    fn an_overlay_that_cannot_be_placed_is_left_out() {
        let scene = SceneSnapshot {
            overlays: vec![
                solid(1, rect(1e12, 10.0, 20.0, 20.0), 0.5),
                solid(2, rect(10.0, 10.0, 20.0, 20.0), 0.5),
            ],
            ..SceneSnapshot::default()
        };
        let mut cache = OverlayCache::new();

        let placed = output_elements(
            &mut RecordingRenderer::new(),
            &scene,
            &frame(120),
            &mut cache,
        )
        .expect("the elements");

        assert_eq!(placed.unplaced.len(), 1, "{:?}", placed.unplaced);
        assert_eq!(placed.elements.len(), 1);
        assert_eq!(
            placed.elements[0].geometry(1.0.into()),
            phys(10, 10, 20, 20)
        );
    }

    /// The client buffer of a frame is the one of a window's surface: no other element
    /// samples one.
    #[test]
    fn only_window_elements_have_a_client_buffer() {
        let (_fixture, _client, window) = mapped_window();
        let committed = with_renderer_surface_state(
            window.toplevel().expect("an xdg toplevel").wl_surface(),
            |state| state.buffer().cloned(),
        )
        .flatten()
        .expect("the toplevel's committed buffer");
        let picture = pixels(4, 4);
        let scene = SceneSnapshot {
            indicator: None,
            scanout_panels: Vec::new(),
            scanout_shapes: Vec::new(),
            annotations: None,
            cursor_decoration: None,
            post: None,
            cube: None,
            declared: None,
            scanout: None,
            hdr_cursor: None,
            surface_colors: None,
            ghosts: Vec::new(),
            overlay_ghosts: Vec::new(),
            windows: vec![SceneWindow {
                window,
                loc: Point::new(0.0, 0.0),
                decoration: None,
                visual: None,
                layer: None,
                crossfade: None,
            }],
            layers: Vec::new(),
            fullscreen: 0,
            overlays: vec![
                solid(1, rect(10.0, 10.0, 20.0, 20.0), 0.5),
                backdrop(2, rect(40.0, 10.0, 20.0, 20.0), BackdropEffect::Invert),
                SceneOverlay::Image(image(3, &picture, (4, 4), (70.0, 10.0))),
            ],
            cursor: Some(SceneCursor::Image(image(4, &picture, (4, 4), (5.0, 5.0)))),
            lock: None,
            drag_icon: None,
            ime_popups: Vec::new(),
            snap_preview: None,
            captures: Vec::new(),
            effects: Default::default(),
            fade: None,
            overview: None,
        };

        let elements = elements(
            &mut RecordingRenderer::new(),
            &scene,
            &frame(120),
            &mut OverlayCache::new(),
        );

        let buffers: Vec<bool> = elements
            .iter()
            .map(|e| e.client_buffers().any(|b| **b == *committed))
            .collect();
        assert_eq!(buffers, [false, false, false, false, true]);
        assert!(
            elements[..4]
                .iter()
                .all(|e| e.client_buffers().next().is_none()),
            "{elements:?}"
        );
    }

    /// m2-plan 3.16 and D3: while the session is locked, the output shows its lock surface
    /// over an opaque cover of all of it, under the cursor and the overlays, and nothing
    /// behind the cover is drawn: no window, no client buffer of one.
    #[test]
    fn a_lock_covers_the_whole_output_and_hides_everything_behind_it() {
        let (_fixture, _client, window) = mapped_window();
        let cursor = pixels(4, 4);
        let cover = SceneCover {
            id: Id::new(),
            color: Color32F::new(0.0, 0.0, 0.0, 1.0),
        };
        let scene = SceneSnapshot {
            indicator: None,
            scanout_panels: Vec::new(),
            scanout_shapes: Vec::new(),
            annotations: None,
            cursor_decoration: None,
            post: None,
            cube: None,
            declared: None,
            scanout: None,
            hdr_cursor: None,
            surface_colors: None,
            ghosts: Vec::new(),
            overlay_ghosts: Vec::new(),
            windows: vec![SceneWindow {
                window,
                loc: Point::new(0.0, 0.0),
                decoration: None,
                visual: None,
                layer: None,
                crossfade: None,
            }],
            layers: Vec::new(),
            fullscreen: 0,
            lock: Some(SceneLock {
                surface: None,
                cover: cover.clone(),
            }),
            overlays: vec![solid(1, rect(10.0, 10.0, 20.0, 20.0), 0.5)],
            cursor: Some(SceneCursor::Image(image(2, &cursor, (4, 4), (5.0, 5.0)))),
            drag_icon: None,
            ime_popups: Vec::new(),
            snap_preview: None,
            captures: Vec::new(),
            effects: Default::default(),
            fade: None,
            overview: None,
        };

        for wire in [120, 180] {
            let elements = elements(
                &mut RecordingRenderer::new(),
                &scene,
                &frame(wire),
                &mut OverlayCache::new(),
            );

            let [cursor, overlay, covered] = &elements[..] else {
                panic!("{wire}: the cursor, the overlay and the cover: {elements:?}");
            };
            assert!(matches!(cursor, OutputElement::Cursor(_)));
            assert!(matches!(overlay, OutputElement::Solid(_)));
            let OutputElement::Solid(covered) = covered else {
                panic!("{wire}: a solid cover: {covered:?}");
            };
            assert_eq!(covered.id(), &cover.id, "{wire}: the cover keeps its id");
            assert_eq!(
                covered.geometry((f64::from(wire) / 120.0).into()),
                phys(0, 0, 640, 480),
                "{wire}: all of the output's pixels"
            );
            assert!(elements.iter().all(|e| e.client_buffers().next().is_none()));
        }
    }

    /// m4-plan E17, E18: an output's post-processing marker covers all of its pixels while
    /// its frames warp (their encodes rewrite every pixel) and after, transparent, in front
    /// of everything, keeping its id and commit.
    #[test]
    fn the_post_processing_marker_covers_the_whole_output() {
        let marker = Id::new();
        for warp in [
            Some(PostWarp::Fisheye {
                center: Point::new(100.0, 100.0),
                radius: 450.0,
                zoom: 7.0,
            }),
            None,
        ] {
            let scene = SceneSnapshot {
                post: Some(ScenePost {
                    warp,
                    marker: marker.clone(),
                    commit: CommitCounter::from(7),
                }),
                ..SceneSnapshot::default()
            };
            for wire in [120, 180] {
                let elements = elements(
                    &mut RecordingRenderer::new(),
                    &scene,
                    &frame(wire),
                    &mut OverlayCache::new(),
                );
                let [OutputElement::Solid(marked)] = &elements[..] else {
                    panic!("{warp:?}, {wire}: the marker alone: {elements:?}");
                };
                assert_eq!(marked.id(), &marker);
                assert_eq!(marked.current_commit(), CommitCounter::from(7));
                assert_eq!(
                    marked.geometry((f64::from(wire) / 120.0).into()),
                    phys(0, 0, 640, 480),
                    "{warp:?}, {wire}: all of the output's pixels"
                );
            }
        }
    }

    /// ADR-010 decision 7: the cursor is one element in front, its image a piece of it. It
    /// keeps its id and commit while it only moves (the damage tracker draws where it was
    /// and where it goes); new pixels give it a new commit under the same id, so that it is
    /// drawn again where it is.
    #[test]
    fn the_cursor_is_one_element_whose_commit_follows_its_pieces() {
        let (a, b) = (pixels(4, 4), pixels(4, 4));
        let scene = |picture: &Rc<[u8]>, x: f64| SceneSnapshot {
            cursor: Some(SceneCursor::Image(image(1, picture, (4, 4), (x, 6.0)))),
            ..SceneSnapshot::default()
        };
        let mut renderer = RecordingRenderer::new();
        let mut cache = OverlayCache::new();
        let out = frame(120);

        let first = elements(&mut renderer, &scene(&a, 5.0), &out, &mut cache);
        let moved = elements(&mut renderer, &scene(&a, 9.0), &out, &mut cache);
        let repainted = elements(&mut renderer, &scene(&b, 9.0), &out, &mut cache);

        let [OutputElement::Cursor(cursor)] = &first[..] else {
            panic!("the cursor alone: {first:?}");
        };
        let [CursorPiece::Image(piece)] = cursor.pieces() else {
            panic!("the cursor's image: {cursor:?}");
        };
        assert_eq!(piece.geometry(1.0.into()), phys(5, 6, 4, 4));
        assert_eq!(first[0].geometry(1.0.into()), phys(5, 6, 4, 4));
        assert_eq!(cursor.client_buffers().count(), 0);
        assert_eq!(moved[0].geometry(1.0.into()), phys(9, 6, 4, 4));
        assert_eq!(ids(&moved), ids(&first));
        assert_eq!(commits(&moved), commits(&first), "a move alone");
        assert_eq!(ids(&repainted), ids(&first));
        assert!(repainted[0].current_commit() > moved[0].current_commit());
        assert_ne!(piece_ids(&repainted[0]), piece_ids(&moved[0]));
        assert!(
            first[0].opaque_regions(1.0.into()).is_empty(),
            "the scene under the cursor is drawn wherever it is damaged"
        );
    }

    /// ADR-010 decision 5 (m3-plan C3): a window's capture draws its surfaces (its popups
    /// included) with its geometry's corner at the offscreen's, at the offscreen's scale,
    /// and nothing of kokeWM's (no decoration, no cursor).
    #[test]
    fn a_windows_capture_is_its_surfaces_at_the_offscreens_corner() {
        let (_fixture, _client, window) = mapped_window();
        let content = CaptureContent::Window(window);
        let mut renderer = RecordingRenderer::new();
        let out = frame(180);

        let placed = capture_elements(
            &mut renderer,
            &content,
            &out,
            &mut OverlayCache::new(),
            &SceneColor::default(),
        )
        .expect("the elements");

        assert!(placed.unplaced.is_empty(), "{:?}", placed.unplaced);
        let [OutputElement::Surface(surface)] = &placed.elements[..] else {
            panic!("the window's surface alone: {:?}", placed.elements);
        };
        assert_eq!(surface.geometry(1.5.into()), phys(0, 0, 96, 72));
        assert_eq!(placed.elements[0].client_buffers().count(), 1);
    }

    /// The cursor's own image (a cursor session; ADR-010 decision 10): the theme's image at
    /// the offscreen's corner, drawn into the scene (not into a cursor tile), imported once
    /// while its pixels stay.
    #[test]
    fn the_cursors_capture_is_its_image_at_the_offscreens_corner() {
        let pixels = pixels(6, 6);
        let content =
            CaptureContent::Cursor(SceneCursor::Image(image(0, &pixels, (6, 6), (0.0, 0.0))));
        let mut renderer = RecordingRenderer::new();
        let mut cache = OverlayCache::new();
        let out = frame(120);

        let first = capture_elements(
            &mut renderer,
            &content,
            &out,
            &mut cache,
            &SceneColor::default(),
        )
        .expect("the elements")
        .elements;
        let again = capture_elements(
            &mut renderer,
            &content,
            &out,
            &mut cache,
            &SceneColor::default(),
        )
        .expect("the elements")
        .elements;

        let [OutputElement::Image(image)] = &first[..] else {
            panic!("the cursor's image alone: {first:?}");
        };
        assert_eq!(image.geometry(1.0.into()), phys(0, 0, 6, 6));
        assert_eq!(ids(&again), ids(&first));
        assert_eq!(imports(&renderer), 1, "imported once");
    }

    /// Judgment-log 140 (S4: `[capture] policy_cursor = "image"`, D13, D14): a cursor of the
    /// policy's in a capture's own image is its picture stretched over its rectangle at the
    /// offscreen's scale (as the cursor tile stretches it), into the scene, with the plain
    /// cursor's image in front of it where it is placed; both imported once while their
    /// pixels stay.
    #[test]
    fn a_policy_cursors_capture_is_its_picture_behind_the_plain_cursor() {
        use crate::elements::scene::SceneCursorDecoration;

        let plain = pixels(6, 6);
        let picture = pixels(8, 8);
        let content = CaptureContent::PolicyCursor {
            picture: SceneCursorDecoration {
                rect: rect(0.0, 0.0, 16.0, 16.0),
                replaces: false,
                brightness: 2.0,
                picture: image(u64::MAX, &picture, (8, 8), (0.0, 0.0)),
            },
            plain: Some(SceneCursor::Image(image(0, &plain, (6, 6), (2.0, 0.0)))),
        };
        let mut renderer = RecordingRenderer::new();
        let mut cache = OverlayCache::new();
        let out = frame(180);
        let mut placed = || {
            let placed = capture_elements(
                &mut renderer,
                &content,
                &out,
                &mut cache,
                &SceneColor::default(),
            )
            .expect("the elements");
            assert!(placed.unplaced.is_empty(), "{:?}", placed.unplaced);
            placed.elements
        };
        let first = placed();
        let again = placed();

        let [OutputElement::Image(front), OutputElement::Picture(back)] = &first[..] else {
            panic!("the plain cursor in front of the picture: {first:?}");
        };
        assert_eq!(front.geometry(1.5.into()), phys(3, 0, 6, 6));
        // The plane reaches a pixel past its 24-pixel area (its edge's ramp).
        assert_eq!(back.geometry(1.5.into()), phys(-1, -1, 26, 26));
        assert_eq!(ids(&again), ids(&first));
        assert_eq!(imports(&renderer), 2, "each imported once");
    }
}
